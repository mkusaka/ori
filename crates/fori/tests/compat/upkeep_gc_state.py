"""Stop the native GC worker while another process changes its PID or log file."""
import argparse
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import time

from overlap import FORI, GIT, Repo, argv, build_trace, check, require_dynamic
from upkeep_faults import private_stamp, receipts, verify


def lifecycle(base, kind, tool):
    repo = Repo(base, tool, {}, kind.endswith('reftable'), algorithm=kind.split('-')[0])
    repo.git('config gc.reflogExpire never')
    repo.git('config gc.reflogExpireUnreachable never')
    names = repo.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    initial = receipts(repo, GIT, names)
    pid = repo.dot / 'gc.pid'
    log = repo.dot / 'gc.log'
    pid.write_bytes(b'1 peer-host')
    log.write_bytes(b'previous diagnostic\n')
    active, previous = private_stamp(pid), private_stamp(log)
    busy = repo.run('gc --no-detach', exe=tool)
    check(busy.returncode == 128 and b'peer-host' in busy.stderr, ('ignored collector', busy))
    check(private_stamp(pid) == active and private_stamp(log) == previous, 'changed busy collector state')
    pid.unlink()
    warned = repo.run('gc --detach', exe=tool)
    check(not warned.returncode and previous[-1] in warned.stderr and private_stamp(log) == previous,
          ('missing previous diagnostic', warned))
    check(not pid.exists(), 'detached despite recent log')
    clean = repo.run('gc --no-detach', exe=tool)
    check(not clean.returncode and not log.exists() and not pid.exists(), ('failed cleanup', clean))
    verify(repo, names, initial)
    repo.git('fsck --strict --full')
    print('PASS GC lifecycle', kind, tool.name, flush=True)


def stopped(repo, trace, point, change):
    op, suffix = point.split()
    hit, go = repo.base / 'hit', repo.base / 'go'
    env = dict(repo.env, **trace, OV_OP=op, OV_PATH=suffix, OV_HIT=str(hit), OV_GO=str(go))
    # Act as the foreground parent so we can wait for the detached worker's actual exit.
    command = ['gc', f'--fori-upkeep-child={os.getpid()}', '--detach']
    with subprocess.Popen(argv(FORI, command), cwd=repo.root, env=env, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE) as child:
        try:
            deadline = time.monotonic() + 15
            while not hit.exists():
                check(child.poll() is None and time.monotonic() < deadline, ('missed GC stop', point))
                time.sleep(.01)
            change()
            go.touch()
            out, err = child.communicate(timeout=20)
        finally:
            if child.poll() is None:
                child.kill()
    return child.returncode, out, err


def scenario(base, trace, kind, case):
    repo = Repo(base, FORI, {}, kind.endswith('reftable'), algorithm=kind.split('-')[0])
    names = repo.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    initial = receipts(repo, GIT, names)
    repo.git('config gc.reflogExpire never')
    repo.git('config gc.reflogExpireUnreachable never')
    pid = repo.dot / 'gc.pid'
    log = repo.dot / 'gc.log'
    graph = repo.dot / 'objects/info/commit-graph.lock'
    if case in ('pid-read', 'log-read', 'log-fifo'):
        path = pid if case == 'pid-read' else log
        path.write_bytes(b'stale')
        target = base / 'outside'
        target.write_bytes(b'1 peer-host')

        def substitute():
            path.unlink()
            if case == 'log-fifo':
                os.mkfifo(path)
            else:
                path.symlink_to(target)

        code, out, err = stopped(repo, trace, 'open ' + path.name, substitute)
        intact = path.is_fifo() if case == 'log-fifo' else path.is_symlink()
        check(code == 128 and not out and b'peer-host' not in err and intact,
              ('followed a changed GC file', case, code, out, err))
    elif case == 'pid-edit':
        def edit():
            pid.write_bytes(b'1 another-collector')

        code, out, err = stopped(repo, trace, 'after-rename gc.pid', edit)
        check(code == 128 and not out and b'gc.pid changed' in err and pid.read_bytes() == b'1 another-collector',
              ('claimed changed PID', code, out, err))
    else:
        if case != 'log-success':
            graph.write_bytes(b'busy')
            busy = private_stamp(graph)
        if case != 'log-create':
            log.write_bytes(b'previous log')
            os.utime(log, (1, 1))
        peer = None

        def publish():
            nonlocal peer
            if case == 'log-owned':
                check(log.read_bytes() == b'previous log', 'removed log before replacement')
            elif case == 'log-replace':
                log.rename(base / 'saved')
                log.write_bytes(b'previous log')
                os.utime(log, (1, 1))
            else:
                log.write_bytes(b'new log')
            peer = private_stamp(log)

        point = 'after-create gc.log.lock' if case == 'log-early' else 'rename objects/info/packs'
        code, out, err = stopped(repo, trace, point, publish)
        if case != 'log-success':
            check(private_stamp(graph) == busy, 'changed graph lock')
        if case == 'log-owned':
            check(b'commit-graph.lock' in log.read_bytes(), 'lost worker diagnostic')
        else:
            check(private_stamp(log) == peer, ('overwrote peer', case, code, out, err))
        expected = {'log-success': 0, 'log-owned': 1}.get(case, 128)
        check(code == expected and out == (b'' if case == 'log-early' else b'\x01'),
              ('GC worker status', case, code, out, err))
        check(not pid.exists(), 'left own PID')
    check(not (repo.dot / 'gc.pid.lock').exists() and not (repo.dot / 'gc.log.lock').exists(), 'left draft')
    verify(repo, names, initial)
    repo.git('fsck --strict --full')
    print('PASS GC state', kind, case, flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable'])
    parser.add_argument('--worker', action='store_true', help='also exercise the native detached worker protocol')
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        lifecycle(root / 'reference', args.kind, GIT)
        lifecycle(root / 'candidate', args.kind, FORI)
        if not args.worker:
            raise SystemExit(0)
        trace = build_trace(root)
        require_dynamic(FORI, trace, root)
        for name in ('pid-read', 'log-read', 'log-fifo', 'pid-edit', 'log-early', 'log-create', 'log-edit',
                     'log-replace', 'log-success', 'log-owned'):
            scenario(root / name, trace, args.kind, name)
