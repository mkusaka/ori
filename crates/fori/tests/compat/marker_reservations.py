"""A failed marker retirement must not discard the peer that stopped it."""
from contextlib import ExitStack
import errno
import os

import graft_retirement as grafts
import io_errors
import writers
from index_preimages import trace_close
from overlap import FORI, GIT, Repo, check
from pending_merge import NAMES


QUIT = 'merge --quit'
COMMIT = 'commit -qm merged'


def generation(path):
    stamp = path.lstat()
    return (stamp.st_dev, stamp.st_ino, stamp.st_mode, stamp.st_nlink, stamp.st_mtime_ns,
            stamp.st_ctime_ns, path.read_bytes())


def image(r):
    tree = {p.name: p.read_bytes() for p in r.root.iterdir() if p.is_file()}
    return r.snapshot(), r.git('reflog --format=%H%x20%gs HEAD'), r.git('reflog --format=%H%x20%gs main'), tree


def interrupt(r, command, path, action, error):
    trace_close(r)
    log, hit, alias = (r.base/name for name in ('events', 'injected', 'alias'))
    if error:
        r.trace = dict(r.trace, OV_IO_HIT=str(hit), OV_IO_OP='close', OV_IO_LEAF=str(path),
                       OV_IO_NTH='1', OV_IO_ERR=str(error))
    gate = 'after-create MERGE_MODE.lock' if action == 'later' else 'index-close /'+path.name
    blocker = r.dot/'MERGE_MODE.lock'
    expected = {}
    with ExitStack() as stack:
        def dispute():
            stamp = os.fstat(stack.enter_context(path.open('rb')).fileno())
            check(stamp.st_size == 0 and stamp.st_nlink == 1, ('not an empty reservation', path.name))
            if action == 'link':
                os.link(path, alias)
            else:
                path.write_bytes(b'peer\n')
            expected[path] = generation(path)
            if action == 'blocked':
                with blocker.open('xb') as peer:
                    peer.write(b'blocked\n')
                expected[blocker] = generation(blocker)

        status = r.overlap(command, gate, 'rev-parse HEAD', pause_candidate=True,
                           receipt=dispute, success=(False, True))
        check(status == (128, 0) and not r.errors, (command, status, r.errors, r.gated_stderr))
        check(expected and set(r.dot.rglob('*.lock')) == expected.keys()
              and all(generation(p) == stamp for p, stamp in expected.items()),
              ('lost peer reservation', command, action, error))
        if action == 'link':
            check(os.path.samestat(alias.lstat(), path.lstat()), 'lost reservation alias')
        check(b'file changed after editing; leaving it in place' in r.gated_stderr,
              ('missing disputed cleanup warning', action, r.gated_stderr))
        if error:
            check(hit.is_dir() and not hit.is_symlink() and os.strerror(error).encode() in r.gated_stderr
                  and list(io_errors.sites(log, r.root)) == [('close', 1, str(path.relative_to(r.root)))],
                  ('missed reservation close', command, error, r.gated_stderr))
        elif action == 'blocked':
            check(b'MERGE_MODE.lock' in r.gated_stderr and b'File exists' in r.gated_stderr, r.gated_stderr)
        elif command != grafts.COMMAND:
            check(b'operation lock changed' in r.gated_stderr, ('wrong refusal', command, r.gated_stderr))


def merge_case(base, trace, table, seed, command, action, error, expected):
    r = Repo(base, FORI, trace, table, seed=seed)
    before = image(r)
    markers = {name: generation(r.dot/name) for name in NAMES}
    index = (r.dot/'index').read_bytes()
    path = r.dot/'MERGE_MSG.lock'
    interrupt(r, command, path, action, error)
    check(markers == {name: generation(r.dot/name) for name in NAMES}, 'partial marker retirement')
    warnings = [line for line in r.gated_stderr.splitlines() if line.startswith(b'warning: HEAD was updated')]
    if command == COMMIT:
        wanted = f'warning: HEAD was updated to {r.oid()} (previously {seed.oid()}); do not retry'.encode()
        check(warnings == [wanted] and image(r) == expected, ('incorrect published result', warnings))
    else:
        check(not warnings and image(r) == before and (r.dot/'index').read_bytes() == index,
              'quit changed repository state')
    # Only the fixture releases the disputed reservations. Never repeat a published commit.
    if action == 'blocked':
        (r.dot/'MERGE_MODE.lock').unlink()
    path.unlink()
    retry = r.run(QUIT, exe=FORI)
    check(not retry.returncode and not any((r.dot/name).exists() for name in NAMES), retry.stderr)
    check(image(r) == expected and not r.errors, ('wrong recovery', command, action, error, r.errors))
    writers.check_locks(r)


def graft_case(base, trace, table, action, error):
    r, source, replacements = grafts.fixture(base, trace, FORI, table)
    before = generation(source), image(r), (r.dot/'index').read_bytes()
    path = source.with_suffix('.lock')
    interrupt(r, grafts.COMMAND, path, action, error)
    check(grafts.WARNING not in r.gated_stderr and before == (generation(source), image(r), (r.dot/'index').read_bytes())
          and not r.errors, ('changed graft input or refs', action, error, r.errors))
    path.unlink()
    retry = r.run(grafts.COMMAND, exe=FORI)
    check(not retry.returncode and not source.exists(), retry.stderr)
    grafts.verify(r, replacements, True)
    writers.check_locks(r)


def check_reservations(base, trace):
    for table in (False, True):
        kind = 'sha256-reftable' if table else 'sha1-files'
        root = base/kind
        seed = Repo(root/'pending', GIT, trace, table, algorithm=kind.split('-')[0])
        seed.git(writers.prepare(seed, 'merge-pending')[0])
        cases = [('edit', None), ('link', None), ('edit', errno.EIO), ('link', errno.ENOSPC)]
        batch = cases + [('later', None), ('blocked', None)]
        for command, label in [(QUIT, 'quit'), (COMMIT, 'commit')]:
            clean = Repo(root/label/'git', GIT, trace, table, seed=seed)
            clean.git(command)
            expected = image(clean)
            check(not clean.errors and not any((clean.dot/name).exists() for name in NAMES), clean.errors)
            if FORI != GIT:
                for action, error in batch:
                    merge_case(root/label/f'{action}-{error}', trace, table, seed, command, action, error, expected)
        if FORI == GIT:
            print('PASS marker reservations', kind, 'Git only quit 1 commit 1')
            continue
        for action, error in cases:
            graft_case(root/'grafts'/f'{action}-{error}', trace, table, action, error)
        print('PASS marker reservations', kind, 'quit', len(batch), 'commit', len(batch), 'graft', len(cases))
