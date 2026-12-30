"""Protect the redirected diagnostic while a detached collector is running."""
import argparse
import errno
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


def checked_close(r, env):
    # Stop on the graph writer first. By the second close the disputed draft
    # must no longer be eligible for signal cleanup.
    hit, go, hit2, go2 = (r.base / name for name in ('hit', 'go', 'hit2', 'go2'))
    env = dict(r.env, **env, OV_INDEX_CLOSE='1', OV_OP='index-close', OV_PATH=GRAPH,
               OV_HIT=str(hit), OV_GO=str(go), OV_NEXT_PATH=DRAFT, OV_HIT2=str(hit2), OV_GO2=str(go2))
    cmd = ['gc', f'--fori-upkeep-child={os.getpid()}', '--detach']
    with subprocess.Popen(argv(FORI, cmd), cwd=r.root, env=env, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE) as child:
        try:
            for gate in (hit, hit2):
                deadline = time.monotonic() + 20
                while not gate.exists():
                    check(child.poll() is None and time.monotonic() < deadline, ('missed close', gate.name))
                    time.sleep(.01)
                if gate == hit:
                    peer = interfere(r, 'append')
                    pid = private_stamp(r.dot / 'gc.pid')
                    check(pid[-1].split()[0] == str(child.pid).encode(), 'wrong collector marker')
                    go.touch()
            child.terminate()
            out, err = child.communicate(timeout=10)
            check(child.returncode == -signal.SIGTERM and out == b'\x01' and not err, 'wrong signal outcome')
        finally:
            go.touch()
            go2.touch()
            if child.poll() is None:
                child.kill()
    check(private_stamp(r.dot / 'gc.pid', optional=True) in (None, pid), 'unexpected PID after signal')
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
    if mode == 'signal':
        peer = checked_close(r, env)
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
    for i, (change, blocked, mode) in enumerate(cases):
        r = Repo(base / f'trial-{i}', FORI, {}, False, seed=seed)
        trial(r, trace, change, blocked, mode, names, initial)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable'])
    parser.add_argument('--native', action='store_true')
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        run(Path(tmp).resolve(), args.kind, args.native)
