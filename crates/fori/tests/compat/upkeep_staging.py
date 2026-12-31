"""Exercise stale staging tree cleanup across the exclusive directory claim."""
import argparse
import errno
import os
from pathlib import Path
import signal
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, Repo, build_trace, check, require_dynamic
from upkeep_faults import locks, private_stamp


PRUNE = 'prune --expire=1700000000'
COMMANDS = {
    'prune': PRUNE,
    'gc': 'gc --quiet --no-detach --prune=1700000000',
    'task': '-c gc.pruneExpire=1700000000 maintenance run --quiet --no-detach --task=gc',
}
DATA = b'pending publication in an existing fanout'


def stage(r):
    root = r.dot / 'objects/tmp_objdir-other'
    oid = r.git('hash-object --stdin', DATA).decode()
    (root / oid[:2]).mkdir(parents=True)
    (root / '00-first').write_bytes(b'old')
    (root / 'zz-last').write_bytes(b'last')
    os.utime(root, (100, 100))
    return root, oid


def finish(r):
    check(not locks(r) and not (r.dot / 'gc.pid').exists(), 'leaked reservation')
    check(not list((r.dot / 'objects').glob('.fori-*-prune-*')), 'leaked staging claim')
    r.git('fsck --strict --full')


def ordinary(r, tool, command):
    root, _ = stage(r)
    outside = r.base / 'outside'
    outside.mkdir()
    peer = outside / 'keep'
    peer.write_bytes(b'peer')
    saved = private_stamp(peer)
    (root / 'sub').mkdir()
    (root / 'sub/link').symlink_to(outside)
    os.utime(root, (100, 100))
    recent = root.with_name('tmp_objdir-recent')
    recent.mkdir()
    (recent / 'stage').write_bytes(b'new')
    os.utime(recent, (1700000001, 1700000001))
    p = r.run(command, exe=tool)
    check(not p.returncode and not p.stderr and not p.stdout, (command, tool.name, p.returncode))
    check(not root.exists() and private_stamp(peer) == saved, 'stale tree or symlink target changed')
    check((recent / 'stage').read_bytes() == b'new', 'young directory lost')
    finish(r)


def disputed(r, command, case):
    root, oid = stage(r)
    initial = root.stat()
    saved = private_stamp(root / 'zz-last')
    claimed = None
    receipt = None
    late = case in ('add-late', 'replace-late')
    after = late or case in ('after', 'collision', 'stable', 'reuse')
    if case == 'planned':
        if command == PRUNE:
            loose = r.git('hash-object -w --stdin', b'unreferenced').decode()
            os.utime(root.parent / loose[:2] / loose[2:], (100, 100))
            gate = 'unlink ' + loose[2:]
        else:
            gate = 'after-create gc.pid.lock'
    elif late:
        gate = 'after-unlink 00-first'
    else:
        gate = ('after' if after else 'before') + '-exclusive -prune-' + str(initial.st_ino)

    def publish():
        nonlocal claimed, receipt
        if after:
            claimed, = root.parent.glob('.fori-*-prune-*')
            check(not root.exists() and claimed.stat().st_ino == initial.st_ino, 'wrong claim')
        directory = claimed if after else root
        if case in ('collision', 'reuse'):
            root.mkdir()
            (root / 'peer').write_bytes(b'reused')
        if case in ('stable', 'reuse'):
            return
        before = directory.stat()
        if case in ('replace-late', 'replace'):
            path = directory / 'zz-last'
            # Preserve length and mtime but replace the file generation.
            replacement = r.base / 'replacement'
            replacement.write_bytes(b'peer')
            mtime = path.stat().st_mtime_ns
            os.utime(replacement, ns=(mtime, mtime))
            replacement.replace(path)
        elif case == 'rewrite':
            path = directory / 'zz-last'
            mtime = path.stat().st_mtime_ns
            path.write_bytes(b'peer')
            os.utime(path, ns=(mtime, mtime))
            check(path.stat().st_ctime_ns != saved[2], 'rewrite did not advance ctime')
        else:
            path = directory / oid[:2] / oid[2:]
            r.env['GIT_OBJECT_DIRECTORY'] = str(directory)
            check(r.git('hash-object -w --stdin', DATA).decode() == oid, 'peer publication failed')
            check(r.git('cat-file blob ' + oid) == DATA, 'missing publication receipt')
            del r.env['GIT_OBJECT_DIRECTORY']
        if case not in ('replace-late', 'replace'):
            current = directory.stat()
            check((before.st_mtime_ns, before.st_ctime_ns) == (current.st_mtime_ns, current.st_ctime_ns),
                  'root stamp would detect this writer')
        receipt = path.relative_to(directory), private_stamp(path)

    fail = late or case == 'collision'
    status = r.overlap(command, gate, 'rev-parse HEAD', pause_candidate=True, receipt=publish,
                       success=(not fail, True), expected_status=128 if fail else 0, expected_stdout=b'')
    check(not r.errors and status == (128 if fail else 0, 0), (command, case, status, r.errors))
    if case in ('collision', 'reuse'):
        check((root / 'peer').read_bytes() == b'reused', 'overwrote reused original name')
    if case in ('stable', 'reuse'):
        check(not claimed.exists() and (case == 'reuse' or not root.exists()), 'unchanged tree survived')
    else:
        directory = claimed if case == 'collision' else root
        relative, peer = receipt
        check(directory.stat().st_ino == initial.st_ino and private_stamp(directory / relative) == peer,
              (command, case, 'lost peer generation'))
        check((directory / '00-first').exists() != late, 'wrong cleanup prefix')
        if case == 'planned':
            check(directory.stat().st_ctime_ns == initial.st_ctime_ns, 'claimed an already disputed tree')
        if late:
            check(b'prune temporary directory' in r.gated_stderr, 'missing partial cleanup failure')
        if case == 'collision':
            check(b'restore temporary directory' in r.gated_stderr and claimed.name.encode() in r.gated_stderr,
                  'missing recovery name')
            for tool in (FORI, GIT):
                check(not r.run(PRUNE, exe=tool).returncode and private_stamp(directory / relative) == peer,
                      'retry removed the disputed claim')
            directory.rename(r.base / 'recovered')
            directory = r.base / 'recovered'
        if relative.name == oid[2:]:
            check(private_stamp(directory / 'zz-last') == saved, 'changed unrelated entry')
            r.env['GIT_OBJECT_DIRECTORY'] = str(directory)
            data = r.git('cat-file blob ' + oid)
            del r.env['GIT_OBJECT_DIRECTORY']
            check(data == DATA and r.git('hash-object -w --stdin', data).decode() == oid, 'cannot recover peer')
            r.git('update-ref refs/pending ' + oid)
            for tool in (GIT, FORI):
                p = r.run('cat-file blob refs/pending', exe=tool)
                check(not p.returncode and p.stdout == DATA, 'wrong recovered object')
    finish(r)
    print('PASS staging gate', case, command, flush=True)


def displaced(r, nested):
    root, _ = stage(r)
    original = root
    if nested:
        original = root / '00-inner'
        original.mkdir()
        for name in ('00-first', 'zz-last'):
            (root / name).rename(original / name)
        os.utime(root, (100, 100))
    last = private_stamp(original / 'zz-last')
    moved = r.base / 'moved'
    replacement = None
    saved = None

    def replace():
        nonlocal replacement, saved
        claimed, = root.parent.glob('.fori-*-prune-*')
        replacement = claimed / '00-inner' if nested else claimed
        replacement.rename(moved)
        replacement.mkdir()
        (replacement / 'peer').write_bytes(b'other writer')
        saved = private_stamp(replacement / 'peer')

    status = r.overlap(PRUNE, 'after-unlink 00-first', 'rev-parse HEAD', pause_candidate=True,
                       receipt=replace, success=(False, True), expected_status=128, expected_stdout=b'')
    check(status == (128, 0) and not r.errors and r.gated_stderr, 'missed displaced directory')
    check(private_stamp(moved / 'zz-last') == last, 'kept deleting through a moved directory handle')
    current = root / '00-inner' if nested else replacement
    check(private_stamp(current / 'peer') == saved, 'lost replacement')
    if not nested:
        check(not root.exists() and b'claim changed' in r.gated_stderr, 'restored a foreign claim')
        current.rename(r.base / 'peer')
    finish(r)
    print('PASS staging displaced', 'nested' if nested else 'root', flush=True)


def refusal(r, case):
    root, _ = stage(r)
    path = root / 'protected'
    if case == 'linked':
        os.link(root / 'zz-last', path)
    elif case == 'fifo':
        os.mkfifo(path)
    else:
        path = root.joinpath(*(['level'] * 17))
        path.mkdir(parents=True)
    os.utime(root, (100, 100))
    before = path.lstat(), private_stamp(root / '00-first')
    p = r.run(PRUNE, exe=FORI)
    check(not p.returncode and not p.stderr and not p.stdout, case)
    check(path.lstat().st_ino == before[0].st_ino and private_stamp(root / '00-first') == before[1], case)
    finish(r)
    print('PASS staging retained', case, flush=True)


def failed_unlink(r, trace, kill):
    root, _ = stage(r)
    before = private_stamp(root / 'zz-last')
    log, hit = r.base / 'events', r.base / 'fault'
    log.touch()
    r.env.update(**trace, OV_IO_UNLINK='1', OV_IO_OP='unlink', OV_IO_LEAF='zz-last', OV_IO_NTH='1',
                 OV_IO_LOG=str(log), OV_IO_HIT=str(hit), OV_IO_ERR=str(errno.EIO))
    if kill:
        r.env['OV_IO_KILL'] = '1'
    p = r.run(PRUNE, exe=FORI)
    check(hit.is_dir(), 'missed unlink')
    for key in [*trace, *(key for key in r.env if key.startswith('OV_IO_'))]:
        r.env.pop(key, None)
    if kill:
        check(p.returncode == -signal.SIGKILL and not root.exists(), 'missed interruption')
        claimed, = root.parent.glob('.fori-*-prune-*')
        for tool in (FORI, GIT):
            check(not r.run(PRUNE, exe=tool).returncode and private_stamp(claimed / 'zz-last') == before,
                  'lost interrupted claim')
        claimed.rename(root)
    else:
        check(p.returncode == 128 and b'prune temporary directory' in p.stderr, 'missed unlink EIO')
    check(not (root / '00-first').exists() and private_stamp(root / 'zz-last') == before, 'wrong unlink prefix')
    finish(r)
    print('PASS staging', 'interrupted claim retained' if kill else 'restored after unlink EIO', flush=True)


def run(base, kind, native):
    table = kind.endswith('reftable')
    seed = Repo(base / 'seed', GIT, {}, table, algorithm=kind.split('-')[0])
    for name, command in COMMANDS.items():
        for i, tool in enumerate((GIT, FORI)):
            ordinary(Repo(base / f'{name}-{i}', tool, {}, table, seed=seed), tool, command)
        print('PASS staging pair', name, flush=True)
    if not native:
        return
    trace = build_trace(base, io_errors=True)
    require_dynamic(FORI, trace, base)
    for name, command in COMMANDS.items():
        for case in ('planned', 'before', 'after', 'stable', 'reuse', 'collision', 'rewrite', 'replace',
                     'add-late', 'replace-late'):
            disputed(Repo(base / f'{name}-{case}', FORI, trace, table, seed=seed), command, case)
    for nested in (False, True):
        displaced(Repo(base / f'moved-{nested}', FORI, trace, table, seed=seed), nested)
    for case in ('linked', 'fifo', 'deep'):
        refusal(Repo(base / case, FORI, {}, table, seed=seed), case)
    for kill in (False, True):
        failed_unlink(Repo(base / f'fault-{kill}', FORI, {}, table, seed=seed), trace, kill)


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--kind', required=True, choices=['sha1-files', 'sha1-reftable', 'sha256-files', 'sha256-reftable'])
    parser.add_argument('--native', action='store_true')
    args = parser.parse_args()
    with TemporaryDirectory() as temp:
        run(Path(temp).resolve(), args.kind, args.native)
