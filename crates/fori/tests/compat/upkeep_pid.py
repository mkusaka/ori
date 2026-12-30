"""Check collector exclusion and the PID draft during the lock-protected owner read."""
import argparse
import errno
import os
from pathlib import Path
import signal
import subprocess
from tempfile import TemporaryDirectory
import time

from overlap import FORI, GIT, Repo, argv, build_trace, check, require_dynamic
from upkeep_busy import packs
from upkeep_faults import locks, private_stamp, receipts, verify
from upkeep_gc_publication import generation
from upkeep_gc_then_graph import fixture


GC = ['gc', '--no-detach', '--quiet']
TASK = ['maintenance', 'run', '--no-detach', '--quiet', '--task=gc']


def owner(r, tool, case, record, command, status, names, initial):
    path = r.dot / 'gc.pid'
    path.write_bytes(record)
    if case == 'expired':
        os.utime(path, (1, 1))
    before = private_stamp(path), packs(r)
    p = r.run(command, exe=tool)
    check(p.returncode == status and not p.stdout and bool(p.stderr) == bool(status),
          (case, tool.name, 'collector status', p.returncode))
    if case in ('expired', 'incomplete', 'malformed'):
        check(not path.exists() and len(list(r.packs.glob('*.idx'))) == 1, 'stale PID prevented collection')
    else:
        check((private_stamp(path), packs(r)) == before, (case, 'overwrote a collector'))
        if status:
            check(b'peer-host' in p.stderr, (case, 'missing owner diagnostic'))
    check(not locks(r), 'leaked lock')
    verify(r, names, initial)
    r.git('fsck --strict --full')


def inject(r, trace, op, nth):
    events = r.base / 'events'
    events.touch()
    hit = r.base / 'fault'
    env = dict(r.env, **trace, OV_IO_LOG=str(events), OV_IO_OP=op, OV_IO_NTH=str(nth), OV_IO_ERR=str(errno.EIO),
               OV_IO_HIT=str(hit), OV_IO_LEAF=str(r.dot / 'gc.pid.lock'))
    return env, hit


def failed_write(r, trace, nth, names, initial):
    path = r.dot / 'gc.pid'
    path.write_bytes(b'old record')
    before = private_stamp(path), packs(r)
    env, fault = inject(r, trace, 'write', nth)
    p = subprocess.run(argv(FORI, GC), cwd=r.root, env=env, capture_output=True, timeout=20)
    check(fault.is_dir() and p.returncode == 128 and not p.stdout and b'gc.pid' in p.stderr, ('missed PID EIO', nth))
    check(not locks(r) and (private_stamp(path), packs(r)) == before, 'left or published partial PID')
    verify(r, names, initial)
    r.git('fsck --strict --full')
    print('PASS PID private write EIO', nth, flush=True)


def race(r, trace, case, mode, names, initial):
    path = r.dot / 'gc.pid'
    path.write_bytes(b'invalid old record')
    draft = r.dot / 'gc.pid.lock'
    saved = r.base / 'saved'
    old = private_stamp(path)
    sources = packs(r)
    # First open is advisory. Only the second read has a live PID reservation.
    hit, go, hit2, go2 = (r.base / s for s in ('hit', 'go', 'hit2', 'go2'))
    env, fault = inject(r, trace, 'close', 1) if mode == 'eio' else (dict(r.env, **trace), None)
    if mode == 'eio' and case == 'link':
        # F_GETPATH can return either hard link. Require the exact descriptor event below.
        del env['OV_IO_LEAF']
    env.update(OV_OP='open', OV_PATH='gc.pid', OV_NEXT_PATH='gc.pid', OV_HIT=str(hit), OV_GO=str(go),
               OV_HIT2=str(hit2), OV_GO2=str(go2))
    cmd = TASK if mode == 'maintenance' else GC
    if mode == 'worker':
        cmd = ['gc', f'--fori-upkeep-child={os.getpid()}', '--detach', '--quiet']
    with subprocess.Popen(argv(FORI, cmd), cwd=r.root, env=env, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE) as child:
        try:
            for gate in (hit, hit2):
                deadline = time.monotonic() + 15
                while not gate.exists():
                    check(child.poll() is None and time.monotonic() < deadline, ('missed PID read', gate.name))
                    time.sleep(.01)
                if gate == hit:
                    check(not draft.exists(), 'advisory read acquired a lock')
                    go.touch()
            check(private_stamp(path) == old and private_stamp(draft)[-1] == b'', 'wrong PID gate')
            if case in ('short', 'long', 'target'):
                draft.write_bytes(b'peer' * (80 if case == 'long' else 1))
                if case == 'target':
                    path.write_bytes(b'1 peer-host')
            elif case == 'link':
                os.link(draft, saved)
            elif case == 'retime':
                os.utime(draft, (1, 1))
            elif case == 'clean':
                check(mode == 'signal', 'unexpected clean control')
            elif case in ('replace', 'symlink', 'move'):
                draft.rename(saved)
                if case == 'replace':
                    draft.touch()
                elif case == 'symlink':
                    draft.symlink_to(saved)
            else:
                raise AssertionError(case)
            peer = {p: generation(p) if os.path.lexists(p) else None for p in (draft, saved, path)}
            if mode == 'signal':
                # Interrupt before the second open returns, not after dispute detection.
                child.terminate()
                out, _ = child.communicate(timeout=10)
                check(child.returncode == -signal.SIGTERM and not out, ('missed SIGTERM', case, child.returncode))
                if case == 'clean':
                    peer[draft] = None
            else:
                go2.touch()
                out, err = child.communicate(timeout=20)
                check(child.returncode == 128 and not out and b'gc.pid' in err,
                      (mode, case, 'accepted PID', child.returncode))
        finally:
            go.touch()
            go2.touch()
            if child.poll() is None:
                child.kill()
    if fault is not None:
        event = (r.base / 'events').read_bytes()
        paths = (draft, saved) if case == 'link' else (draft,)
        check(fault.is_dir() and event in [(b'close ' + os.fsencode(p)).ljust(1024, b'\0') for p in paths],
              'disputed close did not report EIO')
    for p, state in peer.items():
        check((generation(p) if os.path.lexists(p) else None) == state, (case, 'changed peer', p.name))
    check(packs(r) == sources and not (r.dot / 'gc.log').exists(), 'ran collector after losing PID draft')
    check(set(r.dot.rglob('*.lock')) == ({draft} if peer[draft] else set()), 'unexpected reservation')
    verify(r, names, initial)
    r.git('fsck --strict --full')
    print('PASS PID locked read', mode, case, flush=True)


def run(base, kind, native):
    table = kind.endswith('reftable')
    source = fixture(base / 'seed', kind, GIT, {})
    names = source.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    initial = receipts(source, GIT, names)

    def copy(name, tool):
        r = Repo(base / name, tool, {}, table, seed=source)
        r.env['GIT_CONFIG_COUNT'] = '0'
        check(len(list(r.packs.glob('*.idx'))) == 2, 'missing pack pressure')
        return r

    for case, record, cmd, status in (
        ('signed-limit', b'2147483647 peer-host', GC, 128),
        ('wide', b'2147483648 peer-host', GC, 128),
        ('wide-auto', b'4294967300 peer-host', [*GC, '--auto'], 0),
        ('wide-task', b'4294967300 peer-host', TASK, 1),
        ('wide-task-auto', b'4294967300 peer-host', [*TASK, '--auto'], 0),
        ('maximum', b'18446744073709551615 peer-host', GC, 128),
        ('overflow', b'9' * 64 + b' peer-host', GC, 128),
        ('zero', b'0 peer-host', GC, 128),
        ('negative', b'-1 peer-host', GC, 128),
        ('adjacent', b'123peer-host', GC, 128),
        ('plus', b'\v+42\tpeer-host\n', GC, 128),
        ('expired', b'2147483648 peer-host', GC, 0),
        ('incomplete', b'2147483648\n', GC, 0),
        ('malformed', b'no-number peer-host', GC, 0),
    ):
        for i, tool in enumerate((GIT, FORI)):
            owner(copy(f'{case}-{i}', tool), tool, case, record, cmd, status, names, initial)
        print('PASS PID owner', case, flush=True)
    if native:
        trace = build_trace(base, io_errors=True)
        require_dynamic(FORI, trace, base)
        for mode in ('direct', 'worker', 'maintenance', 'eio'):
            cases = ('short', 'link', 'target') if mode in ('maintenance', 'eio') else (
                'short', 'long', 'link', 'retime', 'replace', 'symlink', 'move', 'target')
            for case in cases:
                race(copy(mode + '-' + case, FORI), trace, case, mode, names, initial)
        for case in ('clean', 'short', 'long', 'retime', 'link', 'replace'):
            race(copy('signal-' + case, FORI), trace, case, 'signal', names, initial)
        for nth in (1, 2, 3):
            failed_write(copy(f'write-{nth}', FORI), trace, nth, names, initial)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable'])
    parser.add_argument('--native', action='store_true')
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        run(Path(tmp).resolve(), args.kind, args.native)
