"""Protect the redirected diagnostic while a detached collector is running."""
import argparse
import errno
import hashlib
import os
from pathlib import Path
import signal
import subprocess
from tempfile import TemporaryDirectory
import time

from overlap import FORI, GIT, Repo, argv, build_trace, check, require_dynamic
from upkeep_faults import private_stamp, receipts, verify
from upkeep_gc_publication import generation
from upkeep_gc_state import lifecycle, stopped


DRAFT = 'gc.log.lock'
GRAPH = 'objects/info/commit-graph.lock'


def interfere(r, change):
    path = r.dot / DRAFT
    saved = r.base / 'saved'
    check(private_stamp(path)[-1] == b'', 'expected fresh diagnostic')
    if change == 'append':
        path.write_bytes(b'peer diagnostic\n' * 40)
    elif change == 'short':
        path.write_bytes(b'!')
    elif change == 'retime':
        os.utime(path, (1, 1))
    elif change == 'link':
        os.link(path, saved)
    elif change == 'replace':
        path.rename(saved)
        path.touch()
    elif change == 'symlink':
        path.rename(saved)
        path.symlink_to(saved)
    elif change == 'remove':
        path.rename(saved)
    else:
        raise AssertionError(change)
    return {p: generation(p) if os.path.lexists(p) else None for p in (path, saved)}


WARNING = b"warning: There are too many unreachable loose objects; run 'git prune' to remove them.\n"


def loose_pressure(r, algorithm):
    r.env['GIT_CONFIG_COUNT'] = '0'
    r.git('config gc.auto 1')
    r.git('config gc.pruneExpire never')
    found = 0
    for i in range(5000):
        body = f'sample-{i}'.encode()
        oid = hashlib.new(algorithm, b'blob %d\0' % len(body) + body).hexdigest()
        if oid.startswith('17'):
            check(r.git('hash-object -w --stdin', body) == oid.encode(), 'wrong sample')
            found += 1
            if found == 2:
                return
    raise AssertionError('missing loose pressure')


def checked_close(r, env, mode, change):
    # The graph close follows the automatic warning, before final diagnostic handling.
    # The second gate catches interruption after dispute detection.
    hit, go, hit2, go2 = (r.base / name for name in ('hit', 'go', 'hit2', 'go2'))
    env = dict(r.env, **env, OV_INDEX_CLOSE='1', OV_OP='index-close', OV_PATH=GRAPH,
               OV_HIT=str(hit), OV_GO=str(go), OV_NEXT_PATH=DRAFT, OV_HIT2=str(hit2), OV_GO2=str(go2))
    cmd = ['gc', f'--fori-upkeep-child={os.getpid()}', '--detach']
    if mode == 'warning':
        cmd.extend(['--auto', '--quiet', '--no-cruft'])
    with subprocess.Popen(argv(FORI, cmd), cwd=r.root, env=env, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE) as child:
        try:
            for gate in ((hit, hit2) if mode == 'signal' else (hit,)):
                deadline = time.monotonic() + 20
                while not gate.exists():
                    check(child.poll() is None and time.monotonic() < deadline, ('missed close', gate.name))
                    time.sleep(.01)
                if gate == hit:
                    draft = r.dot / DRAFT
                    check(private_stamp(draft)[-1] == b'', 'worker exposed diagnostic before final check')
                    if change == 'clean':
                        peer = {draft: None}
                    elif change == 'same-length':
                        draft.write_bytes(b'P' * len(WARNING))
                        peer = {draft: generation(draft)}
                    else:
                        peer = interfere(r, change)
                    pid = private_stamp(r.dot / 'gc.pid')
                    check(pid[-1].split()[0] == str(child.pid).encode(), 'wrong collector marker')
                    if mode == 'signal':
                        go.touch()
            if mode == 'warning':
                go2.touch()
                go.touch()
                status = 0 if change == 'clean' else 128
            else:
                child.terminate()
                status = -signal.SIGTERM
            out, err = child.communicate(timeout=10)
            check(child.returncode == status and out == b'\x01' and not err, (mode, change, child.returncode))
        finally:
            go.touch()
            go2.touch()
            if child.poll() is None:
                child.kill()
    allowed = (None,) if mode == 'warning' else (None, pid)
    check(private_stamp(r.dot / 'gc.pid', optional=True) in allowed, 'unexpected collector PID')
    return peer


def trial(r, trace, change, blocked, mode, names, initial):
    path = r.dot / 'gc.log'
    if mode != 'absent':
        path.write_bytes(b'previous diagnostic\n')
        os.utime(path, (1, 1))
    old = private_stamp(path, optional=True)
    blocker = r.dot / GRAPH
    if blocked:
        blocker.write_bytes(b'other graph writer')
    held = private_stamp(blocker, optional=True)
    events = r.base / 'events'
    events.touch()
    env = dict(trace, OV_IO_LOG=str(events))
    if mode in ('signal', 'early-signal', 'warning'):
        peer = checked_close(r, env, mode, change)
    else:
        hit = r.base / 'failed'
        if mode == 'eio':
            env.update(OV_IO_OP='close', OV_IO_NTH='1', OV_IO_ERR=str(errno.EIO), OV_IO_HIT=str(hit),
                       OV_IO_LEAF=str(r.dot / DRAFT))
        peer = {}
        code, out, err = stopped(r, env, 'rename objects/info/packs', lambda: peer.update(interfere(r, change)))
        check(code == 128 and out == b'\x01' and not err, ('accepted disputed diagnostic', mode, change, code))
        check(hit.is_dir() == (mode == 'eio'), 'wrong disputed close injection')
        check(not (r.dot / 'gc.pid').exists(), 'left collector PID')
    if mode == 'warning' and change == 'clean':
        check(private_stamp(path)[-1] == WARNING, 'missing or duplicated warning')
    else:
        check(peer and private_stamp(path, optional=True) == old, 'changed previous diagnostic')
    for p, stamp in peer.items():
        check((generation(p) if os.path.lexists(p) else None) == stamp, ('changed peer', change, p.name))
    check(private_stamp(blocker, optional=True) == held, 'changed graph blocker')
    expected = {p for p, stamp in peer.items() if stamp and p.name == DRAFT}
    if blocked:
        expected.add(blocker)
    check(set(r.dot.rglob('*.lock')) == expected, 'wrong residual locks')
    verify(r, names, initial)
    r.git('fsck --strict --full')
    print('PASS GC draft', mode, change, 'blocked' if blocked else 'clean', flush=True)


def warning_failure(r, trace, nth, names, initial):
    # The warning precedes a graph failure. Even the last write must be checked.
    log = r.dot / 'gc.log'
    log.write_bytes(b'previous diagnostic\n')
    os.utime(log, (1, 1))
    old = private_stamp(log)
    blocker = r.dot / GRAPH
    blocker.write_bytes(b'peer')
    held = private_stamp(blocker)
    events = r.base / 'events'
    events.touch()
    hit = r.base / 'fault'
    env = dict(r.env, **trace, GIT_CONFIG_COUNT='0', OV_IO_LOG=str(events), OV_IO_OP='write', OV_IO_NTH=str(nth),
               OV_IO_ERR=str(errno.EIO), OV_IO_HIT=str(hit), OV_IO_LEAF=str(r.dot / DRAFT))
    cmd = ['gc', f'--fori-upkeep-child={os.getpid()}', '--detach', '--auto', '--quiet', '--no-cruft']
    p = subprocess.run(argv(FORI, cmd), cwd=r.root, env=env, capture_output=True, timeout=20)
    check(p.returncode == (128 if nth else 1) and p.stdout == b'\x01' and not p.stderr, ('diagnostic status', nth))
    count, extra = divmod(events.stat().st_size, 1024)
    check(not extra and hit.is_dir() == bool(nth), 'wrong warning injection')
    if nth:
        check(count == nth and private_stamp(log) == old, ('published partial diagnostic', nth))
    else:
        data = private_stamp(log)[-1]
        check(count >= 3 and data.startswith(WARNING + b'fatal: ') and b'commit-graph.lock' in data
              and data.count(b'\n') == 2, 'wrong warning and fatal output')
    check(private_stamp(blocker) == held and set(r.dot.rglob('*.lock')) == {blocker}, 'changed diagnostic locks')
    check(not (r.dot / 'gc.pid').exists(), 'left diagnostic PID')
    verify(r, names, initial)
    r.git('fsck --strict --full')
    print('PASS GC warning and fatal', 'EIO' if nth else 'control', count, flush=True)
    return count


def run(base, kind, native):
    for i, tool in enumerate((GIT, FORI)):
        lifecycle(base / str(i), kind, tool)
    if not native:
        return
    trace = build_trace(base, io_errors=True)
    require_dynamic(FORI, trace, base)
    seed = Repo(base / 'seed', GIT, {}, kind.endswith('reftable'), algorithm=kind.split('-')[0])
    seed.git('config gc.reflogExpire never')
    seed.git('config gc.reflogExpireUnreachable never')
    seed.git('config gc.writeCommitGraph true')
    names = seed.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    initial = receipts(seed, GIT, names)
    cases = [(change, blocked, 'existing') for blocked in (False, True)
             for change in ('append', 'short', 'retime', 'link', 'replace', 'symlink', 'remove')]
    cases += [('append', blocked, mode) for blocked in (False, True) for mode in ('absent', 'eio')]
    cases.append(('append', False, 'signal'))
    cases.extend((change, False, 'early-signal') for change in
                 ('clean', 'append', 'short', 'retime', 'link', 'replace', 'symlink', 'remove'))
    for i, (change, blocked, mode) in enumerate(cases):
        r = Repo(base / f'trial-{i}', FORI, {}, False, seed=seed)
        trial(r, trace, change, blocked, mode, names, initial)
    loose_pressure(seed, kind.split('-')[0])
    names = seed.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    initial = receipts(seed, GIT, names)
    for change in ('clean', 'same-length', 'replace', 'link'):
        r = Repo(base / f'warning-{change}', FORI, {}, False, seed=seed)
        r.env['GIT_CONFIG_COUNT'] = '0'
        trial(r, trace, change, False, 'warning', names, initial)
    count = warning_failure(Repo(base / 'combined', FORI, {}, False, seed=seed), trace, 0, names, initial)
    for nth in range(1, count + 1):
        warning_failure(Repo(base / f'combined-{nth}', FORI, {}, False, seed=seed), trace, nth, names, initial)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable'])
    parser.add_argument('--native', action='store_true')
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        run(Path(tmp).resolve(), args.kind, args.native)
