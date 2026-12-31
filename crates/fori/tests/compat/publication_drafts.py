"""Check direct temporary publications at close and around the final hard link."""
import errno
import os

from faults import migration_state
from index_preimages import trace_close
from io_errors import physical_tree, records
from marker_reservations import generation
from overlap import FORI, GIT, Repo, check
from writers import prepare


def recover(r, writer, action):
    command, _ = prepare(r, writer)
    target = r.dot/'lost-found/other'/r.dangling
    alias = r.base/'alias'
    trace_close(r)
    r.trace = dict(r.trace, OV_IO_UNLINK='1', OV_IO_UNLINK_AT='1')
    hit = r.base/'injected'
    collision = action in ('match', 'cleanup')
    linked = action.startswith('linked-')
    fault = {'cleanup': 'unlink', 'error': 'close'}.get(action)
    if fault:
        r.trace.update(OV_IO_OP=fault, OV_IO_NTH='1', OV_IO_ERR=str(errno.EIO), OV_IO_HIT=str(hit))
    gate = 'index-close _0'
    if collision or linked:
        gate = ('link /' if collision else 'after-link /') + r.dangling
    snapshot = {}
    observed = []

    def dispute():
        draft, = target.parent.glob('tmp_fori_*')
        check(draft.read_bytes() == b'lost\n' and draft.stat().st_nlink == 1+linked
              and (draft.samefile(target) if linked else not target.exists()), ('wrong recovery boundary', action))
        if collision:
            target.write_bytes(b'lost\n')
        elif action in ('edit', 'error', 'linked-edit'):
            draft.write_bytes(b'peer edit\n')
        elif action in ('alias', 'linked-alias'):
            os.link(draft, alias)
        elif action == 'mode':
            draft.chmod(draft.stat().st_mode ^ 0o100)
        elif action == 'linked-replace':
            target.rename(alias)
            target.write_bytes(b'lost\n')
        else:
            raise AssertionError(action)
        snapshot.update(physical_tree(r.root))
        if action == 'match':
            del snapshot[draft.relative_to(r.root)]
        observed.append((draft, {p: generation(p) for p in (target, alias) if p.exists()}))

    status = 0 if action == 'match' else 128
    result = r.overlap(command, gate, '--version', pause_candidate=True, receipt=dispute,
                       success=(not status, True), expected_status=status,
                       expected_stdout=f'dangling blob {r.dangling}\n'.encode())
    check(result == (status, 0) and not r.errors, (writer, action, result, r.errors, r.gated_stderr))
    (draft, peers), = observed
    check(physical_tree(r.root) == snapshot and all(generation(p) == g for p, g in peers.items()),
          ('changed recovery or disputed draft', action))
    path = str(draft.relative_to(r.root))
    events = [('write', path), ('close', path)]
    if collision or linked:
        events.append(('link', str(target.relative_to(r.root))))
    if action == 'match':
        events.append(('unlink', path))
    if fault:
        events = [(fault, path)]
    actual = list(records(r.base/'events', r.root))
    check(actual == events and hit.is_dir() == bool(fault), ('wrong recovery trace', action, actual))
    message = r.gated_stderr
    if collision:
        expected = b''
        if fault:
            expected = (f"fatal: cannot unlink '{draft}': {os.strerror(errno.EIO)} (os error {errno.EIO}); "
                        f"cannot link '{target}': {os.strerror(errno.EEXIST)} (os error {errno.EEXIST})\n").encode()
        check(message == expected, ('wrong collision diagnostic', message))
    elif linked:
        check(message == f'fatal: {target} changed during link publication\n'.encode(), message)
    else:
        detail = b'cannot close' if fault else b'cannot check draft'
        check(detail in message and os.fsencode(draft) in message and b'leaving it in place' in message
              and (not fault or os.strerror(errno.EIO).encode() in message), message)
    check(r.git('cat-file blob '+r.dangling) == b'lost', 'damaged source blob')
    r.git('fsck --full --strict')


def packed(r, action):
    r.git('pack-refs --all')
    r.git('branch extra')
    before = migration_state(r)
    initial = physical_tree(r.root)
    draft = r.dot/'packed-refs.new'
    alias = r.base/'alias'
    trace_close(r)
    hit = r.base/'injected'
    if action == 'error':
        r.trace = dict(r.trace, OV_IO_OP='close', OV_IO_LEAF=str(draft), OV_IO_NTH='1',
                       OV_IO_ERR=str(errno.EIO), OV_IO_HIT=str(hit))
    expected = {}

    def dispute():
        check(b'refs/heads/extra\n' in draft.read_bytes(), 'unwritten packed draft')
        if action == 'alias':
            os.link(draft, alias)
            expected[alias] = generation(alias)
        else:
            draft.write_bytes(b'peer edit\n')
        expected[draft] = generation(draft)

    result = r.overlap('pack-refs --all', 'index-close /packed-refs.new', '--version', pause_candidate=True,
                       receipt=dispute, success=(False, True), expected_status=128, expected_stdout=b'')
    check(result == (128, 0) and not r.errors and hit.is_dir() == (action == 'error'), (action, result, r.errors))
    check(all(generation(p) == g for p, g in expected.items()), ('lost packed draft', action))
    current = physical_tree(r.root)
    del current[draft.relative_to(r.root)]
    check(current == initial and migration_state(r) == before, ('changed live references', action))
    check(os.fsencode(draft) in r.gated_stderr and b'leaving it in place' in r.gated_stderr, r.gated_stderr)
    if action == 'error':
        check(b'cannot close' in r.gated_stderr and os.strerror(errno.EIO).encode() in r.gated_stderr, r.gated_stderr)
    r.git('fsck --full --strict')


def check_publication_drafts(base, trace):
    for table, algo in ((False, 'sha1'), (True, 'sha256')):
        root = base/algo
        seed = Repo(root/'seed', GIT, {}, table, algorithm=algo)
        for writer in ('fsck', 'fsck-objects'):
            for exe in dict.fromkeys((GIT, FORI)):
                r = Repo(root/writer/exe.name, exe, trace, table, seed=seed)
                command, _ = prepare(r, writer)
                result = r.run(command, exe=exe)
                check(result.returncode == 0 and result.stdout == f'dangling blob {r.dangling}\n'.encode()
                      and not result.stderr and (r.dot/'lost-found/other'/r.dangling).read_bytes() == b'lost\n', result)
            if FORI != GIT:
                for action in ('match', 'cleanup', 'edit', 'error', 'alias', 'mode',
                               'linked-edit', 'linked-alias', 'linked-replace'):
                    recover(Repo(root/writer/action, FORI, trace, table, seed=seed), writer, action)
        if FORI != GIT:
            print('PASS recovery drafts', algo, 'collision 4 close 8 linked 6', flush=True)
    if FORI != GIT:
        for action in ('edit', 'alias', 'error'):
            packed(Repo(base/action, FORI, trace, False, algorithm='sha1'), action)
        print('PASS packed draft close 3', flush=True)
