"""Exercise clean GC diagnostic retirement under a competing writer or interruption."""
import argparse
import errno
import os
from pathlib import Path
import signal
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, Repo, build_trace, check, require_dynamic
from upkeep_faults import locks, private_stamp, receipts, verify
from upkeep_temp_files import NEW, OLD, put


CLAIM = '.fori-*-gc-log-*'
DIRECT = 'gc --quiet --no-detach'
TASK = 'maintenance run --quiet --no-detach --task=gc'
WORKER = f'gc --fori-upkeep-child={os.getpid()} --quiet --detach'


def ordinary(r, exe, command):
    path = r.dot / 'gc.log'
    put(path, OLD)
    p = r.run(command, exe=exe)
    check(not p.returncode and not p.stdout and not p.stderr and not path.exists(), 'old diagnostic not removed')
    clean(r)


def clean(r):
    check(not locks(r) and not (r.dot / 'gc.pid').exists() and not list(r.dot.glob(CLAIM)), 'left GC state')
    r.git('fsck --strict --full')


def intact(path, receipt):
    saved = private_stamp(path)
    check(saved[:2] == receipt[:2] and saved[-1] == receipt[-1] and path.stat().st_mtime == 100,
          'wrong restored diagnostic')


def recover(r):
    claim, = r.dot.glob(CLAIM)
    saved = private_stamp(claim)
    for exe in (GIT, FORI):
        p = r.run(DIRECT, exe=exe)
        check(not p.returncode and private_stamp(claim) == saved, 'retry lost recovery file')
    return claim.rename(r.base / 'recovered')


def race(r, name, command, case):
    log, pid = r.dot / 'gc.log', r.dot / 'gc.pid'
    original = put(log, OLD)
    other = r.base / 'peer'
    receipt = put(other, NEW)
    suffix = f'-gc-log-{original[1]}'
    op = 'before-exclusive'
    if case in ('reuse', 'claimed', 'pid-after', 'draft', 'permit'):
        op = 'after-exclusive'
    elif case == 'reuse-unlink':
        op = 'unlink'
    elif case in ('pid-read', 'pid-verify'):
        op = 'open'
        if case == 'pid-read':
            suffix = 'gc.log'
    owner = {'pid': pid, 'pid-read': pid, 'pid-after': pid, 'pid-verify': pid, 'draft': r.dot / 'gc.log.lock',
             'permit': r.dot / 'objects/maintenance.lock'}.get(case)

    def peer():
        nonlocal receipt
        if owner:
            check(owner.is_file(), ('missing reservation', case))
            receipt = put(owner, b'1 peer-host')
        elif case in ('replace', 'collision'):
            other.replace(log)
        elif case == 'rewrite':
            receipt = put(log, NEW)
        elif case == 'link':
            log.unlink()
            log.symlink_to(other)
        elif case == 'fifo':
            log.unlink()
            os.mkfifo(log)
        elif case == 'claimed':
            claim, = r.dot.glob(CLAIM)
            receipt = put(claim, NEW)
        elif case.startswith('reuse'):
            check(not log.exists(), 'not claimed')
            receipt = put(log, NEW)
        else:
            check(case == 'stable', 'unknown gate')

    def reuse():
        check(not log.exists(), 'restored too soon')
        put(log, b'new public owner')

    failure = bool(owner) or case == 'collision'
    expected = 128 if failure else 0
    status = r.overlap(command, f'{op} {suffix}', 'rev-parse HEAD', pause_candidate=True, receipt=peer,
                       next_gate=('gc.log', reuse) if case == 'collision' else None,
                       expected_stdout=b'\x01' if name == 'worker' else b'', expected_status=expected,
                       success=(not failure, True))
    check(status == (expected, 0) and not r.errors, (name, case, status, r.errors))
    if owner:
        check(private_stamp(owner) == receipt, ('changed competing owner', case))
        if case == 'pid-read':
            check(private_stamp(log) == original, 'claimed log after losing reservation')
        else:
            intact(log, original)
        owner.unlink()
    elif case == 'stable':
        check(not log.exists(), 'kept stable diagnostic')
    elif case == 'collision':
        check(log.read_bytes() == b'new public owner', 'overwrote new owner')
        claim, = r.dot.glob(CLAIM)
        if name != 'worker':
            check(claim.name.encode() in r.gated_stderr, 'missing recovery path')
        log.rename(r.base / 'saved')
        intact(recover(r), receipt)
    elif case == 'link':
        check(log.is_symlink() and log.readlink() == other and private_stamp(other) == receipt, 'followed symlink')
    elif case == 'fifo':
        check(log.is_fifo(), 'lost fifo')
    elif case.startswith('reuse'):
        check(private_stamp(log) == receipt, 'touched reused log')
    else:
        intact(log, receipt)
    clean(r)
    print('PASS GC retirement gate', name, case, flush=True)


def fault(r, trace, case):
    path = r.dot / 'gc.log'
    old = put(path, OLD)
    hit, events = r.base / 'hit', r.base / 'events'
    events.touch()
    moving = case in ('move', 'unsupported', 'kill-move')
    code = errno.ENOTSUP if case == 'unsupported' else errno.EIO
    r.env.update(**trace, OV_IO_OP='rename' if moving else 'unlink', OV_IO_LEAF=CLAIM, OV_IO_UNLINK='1',
                 OV_IO_NTH='1', OV_IO_LOG=str(events), OV_IO_HIT=str(hit), OV_IO_ERR=str(code))
    if case.startswith('kill-'):
        r.env['OV_IO_KILL'] = '1'
    p = r.run(DIRECT, exe=FORI)
    for key in [*trace, *(k for k in r.env if k.startswith('OV_IO_'))]:
        r.env.pop(key, None)
    check(hit.is_dir() and not p.stdout, ('missing fault', case))
    pid = r.dot / 'gc.pid'
    if case.startswith('kill-'):
        check(p.returncode == -signal.SIGKILL and pid.exists(), 'missed interruption')
        pid.rename(r.base / 'interrupted-pid')
    elif case == 'unsupported':
        check(not p.returncode and not p.stderr, 'unsafe fallback')
    else:
        check(p.returncode == 128 and b'gc.log' in p.stderr, ('missing failure', case))
    if moving:
        check(private_stamp(path) == old, 'changed unclaimed diagnostic')
    elif case == 'kill-unlink':
        check(not path.exists(), 'expected interrupted claim')
        intact(recover(r), old)
    else:
        intact(path, old)
    clean(r)
    print('PASS GC retirement fault', case, flush=True)


def run(base, kind, native):
    table = kind.endswith('reftable')
    seed = Repo(base / 'seed', GIT, {}, table, algorithm=kind.split('-')[0])
    seed.git('config gc.reflogExpire never')
    seed.git('config gc.reflogExpireUnreachable never')
    names = seed.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    initial = receipts(seed, GIT, names)
    for name, cmd in [('direct', DIRECT), ('task', TASK)]:
        for i, tool in enumerate((GIT, FORI)):
            r = Repo(base / f'{name}-{i}', tool, {}, table, seed=seed)
            ordinary(r, tool, cmd)
            verify(r, names, initial)
        print('PASS GC retirement pair', name, flush=True)
    if not native:
        return
    trace = build_trace(base, io_errors=True)
    require_dynamic(FORI, trace, base)
    for name, cmd in [('direct', DIRECT), ('task', TASK), ('worker', WORKER)]:
        r = Repo(base / f'{name}-shared', FORI, {}, table, seed=seed)
        path, alias = r.dot / 'gc.log', r.base / 'alias'
        put(path, OLD)
        os.link(path, alias)
        before = path.stat().st_ctime_ns
        p = r.run(cmd, exe=FORI)
        check(not p.returncode and path.samefile(alias) and path.stat().st_ctime_ns == before
              and path.read_bytes() == OLD, 'retired shared diagnostic')
        clean(r)
        print('PASS GC retirement shared', name, flush=True)
        cases = ['stable', 'replace', 'rewrite', 'link', 'fifo', 'collision', 'claimed', 'reuse', 'reuse-unlink',
                 'pid', 'pid-read', 'pid-after', 'pid-verify']
        if name == 'task':
            cases.append('permit')
        if name == 'worker':
            cases.append('draft')
        for case in cases:
            r = Repo(base / f'{name}-{case}', FORI, trace, table, seed=seed)
            race(r, name, cmd, case)
            verify(r, names, initial)
    for case in ('move', 'unsupported', 'unlink', 'kill-move', 'kill-unlink'):
        r = Repo(base / case, FORI, {}, table, seed=seed)
        fault(r, trace, case)
        verify(r, names, initial)


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--kind', required=True)
    parser.add_argument('--native', action='store_true')
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        run(Path(tmp).resolve(), args.kind, args.native)
