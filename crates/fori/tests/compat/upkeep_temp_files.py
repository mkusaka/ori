"""Protect peer files at the public name and across interrupted temporary cleanup."""
import argparse
import errno
import os
from pathlib import Path
import signal
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, Repo, build_trace, check, require_dynamic
from upkeep_faults import private_stamp
from upkeep_staging import COMMANDS, PRUNE, finish


CLAIM = '.fori-*-prune-*'
OLD = b'a' * 16384 + b'old'
NEW = b'a' * 16384 + b'new'


def put(path, data, when=100):
    path.write_bytes(data)
    os.utime(path, (when, when))
    return private_stamp(path)


def ordinary(r, tool, command):
    root = r.dot / 'objects'
    old, equal, fresh = [root / f'tmp_{name}' for name in ('old', 'equal', 'fresh')]
    put(old, OLD)
    put(equal, b'', 1700000000)
    saved = put(fresh, NEW, 1700000001)
    p = r.run(command, exe=tool)
    check(not p.returncode and not p.stdout and not p.stderr, (command, tool.name, p.returncode))
    check(not old.exists() and not equal.exists() and private_stamp(fresh) == saved, 'wrong expiry boundary')
    finish(r)


def protected(r):
    root = r.dot / 'objects'
    outside = r.base / 'outside'
    put(outside, OLD)
    link, alias, fifo = [root / f'tmp_{kind}' for kind in ('link', 'alias', 'fifo')]
    link.symlink_to(outside)
    os.link(outside, alias)
    os.mkfifo(fifo)
    for path in (link, fifo):
        os.utime(path, (100, 100), follow_symlinks=False)

    def image():
        return [(st.st_dev, st.st_ino, st.st_ctime_ns, st.st_nlink) for st in
                (path.lstat() for path in (outside, link, alias, fifo))]

    before = image()
    for command in (PRUNE + ' -n', PRUNE + ' -v', COMMANDS['gc']):
        p = r.run(command, exe=FORI)
        check(not p.returncode and not p.stdout and not p.stderr, (command, 'selected unsafe temporary'))
        check(image() == before and outside.read_bytes() == OLD, 'changed unowned temporary')
    finish(r)
    print('PASS temporary file protected links and FIFO', flush=True)


def recover(r, path, oid):
    destination = r.dot / 'objects' / oid[:2] / oid[2:]
    check(not destination.exists(), 'peer had another loose copy')
    destination.parent.mkdir(exist_ok=True)
    path.rename(destination)
    r.git('update-ref refs/pending ' + oid)
    for tool in (GIT, FORI):
        p = r.run('cat-file blob refs/pending', exe=tool)
        check(not p.returncode and p.stdout == NEW, 'lost peer blob')


def preserved(r):
    path, = (r.dot / 'objects').glob(CLAIM)
    saved = private_stamp(path)
    for tool in (FORI, GIT):
        check(not r.run(PRUNE, exe=tool).returncode and private_stamp(path) == saved, 'retry lost claim')
    return path


def contested(r, command, case):
    path = r.dot / 'objects/tmp_peer'
    original = put(path, OLD)
    tail = '-prune-' + str(original[1])
    other = r.base / 'other'
    put(other, NEW)
    before = case in ('replace', 'rewrite', 'link', 'directory', 'fifo', 'alias', 'collision', 'stable')
    point = ('before-exclusive ' if before else 'after-exclusive ') + tail
    if case == 'reuse-unlink':
        point = 'unlink ' + tail
    receipt = None
    oid = None

    def peer():
        nonlocal receipt, oid
        if before:
            check(private_stamp(path) == original, 'wrong pre-claim file')
        else:
            claimed, = path.parent.glob(CLAIM)
            check(not path.exists() and claimed.stat().st_ino == original[1], 'wrong claim')
        if case == 'stable':
            return
        if case in ('reuse', 'reuse-unlink'):
            receipt = put(path, NEW)
        elif case in ('rewrite', 'rewrite-claimed'):
            receipt = put(path if before else claimed, NEW)
            check(receipt[1] == original[1], 'not an in-place rewrite')
        elif case in ('alias', 'alias-claimed'):
            other.unlink()
            os.link(path if before else claimed, other)
        elif case == 'mode':
            claimed.chmod(0o600 if claimed.stat().st_mode & 0o077 else 0o640)
            receipt = claimed.stat().st_mode
        elif case in ('directory', 'link', 'fifo'):
            path.unlink()
            if case == 'directory':
                path.mkdir()
                receipt = put(path / 'peer', NEW)
            elif case == 'fifo':
                os.mkfifo(path)
                receipt = path.lstat().st_ino
            else:
                path.symlink_to(other)
                receipt = private_stamp(other)
        elif case == 'blob':
            # Reuse the public name for the only copy of an actual compressed object.
            oid = r.git('hash-object -w --stdin', NEW).decode()
            source = path.parent / oid[:2] / oid[2:]
            source.rename(path)
            receipt = private_stamp(path)
        else:
            check(case in ('replace', 'collision'), case)
            other.replace(path)
            receipt = private_stamp(path)

    def reuse():
        check(not path.exists(), 'missed restore gate')
        put(path, b'new owner', 1700000001)

    conflict = case == 'collision'
    status = r.overlap(command, point, 'rev-parse HEAD', pause_candidate=True, receipt=peer,
                       next_gate=('tmp_peer', reuse) if conflict else None, expected_stdout=b'',
                       expected_status=128 if conflict else 0, success=(not conflict, True))
    check(not r.errors and status == (128 if conflict else 0, 0), (case, status, r.errors))
    if not conflict:
        check(not r.gated_stderr, (case, 'unexpected diagnostic'))
    if conflict:
        check(path.read_bytes() == b'new owner', 'overwrote a reused public name')
        path = preserved(r)
        check(path.name.encode() in r.gated_stderr and b'restore temporary file' in r.gated_stderr,
              'missing recovery path')
    if case == 'stable':
        check(not path.exists(), 'stable file retained')
    elif case == 'directory':
        check(private_stamp(path / 'peer') == receipt, 'lost peer directory')
    elif case == 'link':
        check(path.is_symlink() and path.readlink() == other and private_stamp(other) == receipt, 'followed peer link')
    elif case == 'fifo':
        check(path.is_fifo() and path.lstat().st_ino == receipt, 'changed peer fifo')
    elif case == 'mode':
        check(path.stat().st_mode == receipt and path.read_bytes() == OLD, 'lost permission change')
    elif case in ('alias', 'alias-claimed'):
        check(path.samefile(other) and path.read_bytes() == OLD and path.stat().st_nlink == 2, 'removed peer alias')
    elif case in ('reuse', 'reuse-unlink', 'blob'):
        check(private_stamp(path) == receipt, 'changed new public file')
        if oid:
            recover(r, path, oid)
    else:
        # Moving a file changes ctime but must preserve the inode, mtime and bytes.
        saved = private_stamp(path)
        check(saved[:2] == receipt[:2] and saved[-1] == NEW and path.stat().st_mtime == 100, 'lost disputed file')
        if conflict:
            path.rename(r.base / 'recovered')
    finish(r)
    print('PASS temporary file gate', case, command, flush=True)


def fault(r, trace, case):
    path = r.dot / 'objects/tmp_peer'
    before = put(path, OLD)
    log, hit, again = r.base / 'log', r.base / 'hit', r.base / 'again'
    log.touch()
    claim = case in ('claim', 'unsupported', 'kill-claim')
    code = errno.ENOTSUP if case == 'unsupported' else errno.EIO
    r.env.update(**trace, OV_IO_OP='rename' if claim else 'unlink', OV_IO_LEAF=CLAIM, OV_IO_UNLINK='1',
                 OV_IO_NTH='1', OV_IO_LOG=str(log), OV_IO_HIT=str(hit), OV_IO_ERR=str(code))
    if case == 'restore':
        r.env.update(OV_IO_FOLLOW='rename', OV_IO_FOLLOW_LEAF=path.name, OV_IO_FOLLOW_ERR=str(errno.EACCES),
                     OV_IO_AGAIN=str(hit), OV_IO_FOLLOW_HIT=str(again))
    if case.startswith('kill-'):
        r.env['OV_IO_KILL'] = '1'
    p = r.run(PRUNE, exe=FORI)
    for key in [*trace, *(k for k in r.env if k.startswith('OV_IO_'))]:
        r.env.pop(key, None)
    check(hit.is_dir() and not p.stdout, (case, 'missed fault'))
    if case.startswith('kill-'):
        check(p.returncode == -signal.SIGKILL, 'missed kill')
    elif case == 'unsupported':
        check(not p.returncode and not p.stderr, 'unsafe fallback')
    else:
        check(p.returncode == 128 and b'temporary file' in p.stderr, (case, 'missed failure', p.returncode))
    if claim:
        check(private_stamp(path) == before, 'changed public file on failed move')
    if case in ('restore', 'kill-unlink'):
        check(not path.exists(), 'unexpected restoration')
        path = preserved(r)
        if case == 'restore':
            check(again.is_dir() and path.name.encode() in p.stderr, 'missing second fault or recovery name')
        path = path.rename(r.base / 'recovered')
    now = private_stamp(path)
    check(now[:2] == before[:2] and now[-1] == OLD, 'lost original on interruption')
    finish(r)
    print('PASS temporary file fault', case, flush=True)


def run(base, kind, native):
    table = kind.endswith('reftable')
    seed = Repo(base / 'seed', GIT, {}, table, algorithm=kind.split('-')[0])
    for name, command in COMMANDS.items():
        for i, tool in enumerate((GIT, FORI)):
            ordinary(Repo(base / f'{name}-{i}', tool, {}, table, seed=seed), tool, command)
        print('PASS temporary file pair', name, flush=True)
    if not native:
        return
    protected(Repo(base / 'protected', FORI, {}, table, seed=seed))
    trace = build_trace(base, io_errors=True)
    require_dynamic(FORI, trace, base)
    for name, command in COMMANDS.items():
        for case in ('stable', 'replace', 'rewrite', 'link', 'fifo', 'directory', 'alias', 'collision',
                     'rewrite-claimed', 'alias-claimed', 'mode', 'reuse', 'reuse-unlink', 'blob'):
            contested(Repo(base / f'{name}-{case}', FORI, trace, table, seed=seed), command, case)
    for case in ('claim', 'unsupported', 'unlink', 'restore', 'kill-claim', 'kill-unlink'):
        fault(Repo(base / case, FORI, {}, table, seed=seed), trace, case)


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--kind', required=True, choices=['sha1-files', 'sha1-reftable', 'sha256-files', 'sha256-reftable'])
    parser.add_argument('--native', action='store_true')
    args = parser.parse_args()
    with TemporaryDirectory() as temp:
        run(Path(temp).resolve(), args.kind, args.native)
