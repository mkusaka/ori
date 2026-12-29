"""Reference lock failures and branch decisions under contention."""
import errno
import os
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

import writers
from overlap import FORI, Repo, build_trace, check, require_dynamic


def fail_close(r, command, lock, error):
    # Index refreshes can change the global close ordinal before the stash locks.
    with TemporaryDirectory(dir=r.base) as tmp:
        events, hit = Path(tmp) / 'events', Path(tmp) / 'hit'
        events.touch()
        with patch.dict(r.env, r.trace, OV_IO_LOG=str(events), OV_IO_OP='close', OV_IO_LEAF=str(lock),
                        OV_IO_NTH='1', OV_IO_ERR=str(error), OV_IO_HIT=str(hit)):
            result = r.run(command, exe=FORI)
        check(hit.is_dir() and result.returncode and b'close' in result.stderr, result)
    check(not list(r.dot.rglob('*.lock')), result)
    return result


def deletion_close(base, trace, command):
    r = Repo(base, FORI, trace, False)
    (r.root / 'two').write_bytes(b'saved\n')
    r.git('stash push -qm saved')
    tip = r.oid('refs/stash')
    r.git('pack-refs --all')
    log = r.dot / 'logs/refs/stash'
    packed = r.dot / 'packed-refs'
    before = log.read_bytes(), packed.read_bytes()
    locks = ('refs/stash.lock', 'logs/refs/stash.lock')
    for lock in locks:
        result = fail_close(r, command, r.dot / lock, errno.EIO)
        check(not result.stdout, result)
        check((log.read_bytes(), packed.read_bytes()) == before and r.oid('refs/stash') == tip, lock)
    r.overlap(command, 'unlink logs/refs/stash', 'update-ref refs/stash HEAD',
              pause_candidate=True, held=locks, success=(True, False))
    check(not r.errors and not log.exists() and not list(r.dot.rglob('*.lock')), (command, r.errors))
    if command == 'stash drop':
        check(r.run('show-ref --verify --quiet refs/stash').returncode == 1, command)
    else:
        check(r.oid('refs/stash') == tip, command)


def pop_close(base, trace, algorithm):
    for i, lock in enumerate(('refs/stash.lock', 'logs/refs/stash.lock')):
        r = Repo(base / str(i), FORI, trace, False, algorithm=algorithm)
        command, _ = writers.prepare(r, 'pop-untracked')
        log = r.dot / 'logs/refs/stash'
        before = log.read_bytes()
        result = fail_close(r, command, r.dot / lock, errno.ENOSPC)
        check(result.returncode == 128 and b'Dropped' not in result.stdout, result)
        writers.check_first_failure(r, 'pop-untracked', result)
        check(getattr(r, 'first_stash', None) == r.selected.encode() and log.read_bytes() == before, result)
        # The worktree was already restored. Drop only the verified entry, never replay the pop.
        check(not writers.recovery(r, 'pop-untracked') and r.oid(':two') == r.oid('HEAD:two'), lock)
        r.run('stash drop', exe=FORI).check_returncode()
        writers.check_publication(r, 'pop-untracked')
        check(not log.exists() and not list(r.dot.rglob('*.lock')), lock)
        r.git('fsck --full --strict')


def failed_list(base, trace, command):
    r = Repo(base, FORI, trace, True)
    r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION'] = 'false'
    (r.root / 'two').write_bytes(b'saved\n')
    r.git('stash push -qm saved')
    directory = r.dot / 'reftable'

    def stack():
        return {p.name: p.read_bytes() for p in directory.iterdir()}

    before = stack()
    tip = r.oid('refs/stash')
    for op, leaf, error in (('write', 'tables.list.lock', errno.ENOSPC), ('rename', 'tables.list', errno.EIO)):
        events, hit = base / f'{op}-events', base / f'{op}-hit'
        events.touch()
        with patch.dict(r.env, trace, OV_IO_LOG=str(events), OV_IO_OP=op,
                        OV_IO_LEAF=str(directory / leaf), OV_IO_NTH='1',
                        OV_IO_ERR=str(error), OV_IO_HIT=str(hit)):
            result = r.run(command, exe=FORI)
        check(hit.is_dir() and result.returncode and stack() == before, (command, op, result, stack().keys()))
    r.run(command, exe=FORI).check_returncode()
    listed = (directory / 'tables.list').read_text().splitlines()
    check(set(stack()) == {'tables.list', *listed}, command)
    if command == 'stash drop':
        check(r.run('show-ref --verify --quiet refs/stash').returncode == 1 and not r.git('stash list'), command)
    else:
        check(r.oid('refs/stash') == tip and r.git('stash list --format=%H') == tip.encode(), command)
        if command == 'pack-refs --all':
            check(len(listed) == 1, listed)
        else:
            check(r.oid('new') == r.b, command)
    r.git('fsck --full --strict')


def replaced_table(base, trace, target):
    r = Repo(base, FORI, trace, True)
    (r.root / 'two').write_bytes(b'saved\n')
    r.git('stash push -qm saved')
    tip = r.oid('refs/stash')
    directory = r.dot / 'reftable'
    lock = directory / 'tables.list.lock'
    listing = directory / 'tables.list'
    original = listing.read_bytes()
    before = set(directory.glob('*.ref'))
    peer = base / 'peer'

    def replace():
        table, = set(directory.glob('*.ref')) - before
        path = lock if target == 'lock' else table
        stat = path.stat()
        peer.write_bytes(b'x' * stat.st_size)
        os.utime(peer, ns=(stat.st_atime_ns, stat.st_mtime_ns))
        path.unlink()
        path.hardlink_to(peer)

    # A replacement must stop publication before rename. Also exercise rollback on a failed second link.
    events, hit = base / 'events', base / 'injected'
    events.touch()
    op, leaf, nth = ('link', '*.ref', '2') if target == 'rollback' else ('rename', 'tables.list', '1')
    r.env.update(OV_IO_LOG=str(events), OV_IO_OP=op, OV_IO_LEAF=str(directory / leaf),
                 OV_IO_NTH=nth, OV_IO_ERR=str(errno.EIO), OV_IO_HIT=str(hit))
    command = 'update-ref refs/heads/new HEAD' if target == 'update' else 'stash drop'
    r.overlap(command, 'after-link ref', 'show-ref --verify refs/heads/main',
              pause_candidate=True, held=('reftable/tables.list.lock',), receipt=replace, success=(False, True))
    check(not r.errors and listing.read_bytes() == original, (target, r.errors))
    check(hit.is_dir() == (target == 'rollback'), target)
    check(not r.git('for-each-ref refs/heads/new'), target)
    if target == 'lock':
        check(lock.samefile(peer), target)
    else:
        table, = set(directory.glob('*.ref')) - before
        check(table.samefile(peer) and not list(directory.glob('*.lock')), table)
    check(r.oid('refs/stash') == tip and r.git('show stash:two') == b'saved', target)
    r.git('fsck --full --strict')


def changed_stack(base, trace, command, *, adopt=False):
    r = Repo(base, FORI, trace, True)
    r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION'] = 'false'
    r.git('branch topic')
    directory = r.dot / 'reftable'
    listing = directory / 'tables.list'
    lock = directory / 'tables.list.lock'
    original = listing.read_bytes()
    before = set(directory.glob('*.ref'))
    saved = base / 'held'
    expected = base / 'peer-list'

    def publish_peer():
        # Simulate a displaced lock restored with its original inode and bytes.
        lock.rename(saved)
        try:
            if adopt:
                table, = set(directory.glob('*.ref')) - before
                peer = base / 'peer'
                peer.write_bytes(original + os.fsencode(table.name) + b'\n')
                peer.replace(listing)
            else:
                r.git('update-ref refs/heads/peer HEAD')
            expected.write_bytes(listing.read_bytes())
        finally:
            saved.rename(lock)

    r.overlap(command, 'after-link ref', 'show-ref --verify refs/heads/main', pause_candidate=True,
              held=('reftable/tables.list.lock',), receipt=publish_peer, success=(False, True))
    check(not r.errors and listing.read_bytes() == expected.read_bytes(), (command, r.errors))
    check(r.oid('topic') == r.b and r.oid('new' if adopt else 'peer') == r.b, command)
    if not adopt:
        check(not r.git('for-each-ref refs/heads/new'), command)
    check({p.name for p in directory.glob('*.ref')} == set(listing.read_text().splitlines()), command)
    check(not list(directory.glob('*.lock')), command)
    r.git('fsck --full --strict')


def compaction_input(base, trace, target):
    r = Repo(base, FORI, trace, True)
    r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION'] = 'false'
    r.git('branch topic')
    directory = r.dot / 'reftable'
    listing = directory / 'tables.list'
    original = listing.read_bytes()
    member = directory / original.decode().splitlines()[-1]
    path = member if target == 'member' else member.with_name(member.name + '.lock')
    peer = base / 'peer'

    def replace():
        stat = path.stat()
        peer.write_bytes(path.read_bytes())
        os.utime(peer, ns=(stat.st_atime_ns, stat.st_mtime_ns))
        path.unlink()
        path.hardlink_to(peer)

    r.overlap('pack-refs --all', 'after-link ref', 'show-ref --verify refs/heads/main',
              pause_candidate=True, held=('reftable/tables.list.lock',), receipt=replace, success=(False, True))
    check(not r.errors and listing.read_bytes() == original and path.samefile(peer), (target, r.errors))
    check({p.name for p in directory.glob('*.ref')} == set(listing.read_text().splitlines()), target)
    if target == 'lock':
        path.unlink()  # Our fixture owns the replacement, not the compactor.
    check(not list(directory.glob('*.lock')) and r.oid('topic') == r.b, target)
    r.run('pack-refs --all', exe=FORI).check_returncode()
    r.git('fsck --full --strict')


def compaction_suffix(base, trace, duplicate):
    r = Repo(base, FORI, trace, True)
    r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION'] = 'false'
    r.git('branch topic')
    directory = r.dot / 'reftable'
    listing = directory / 'tables.list'
    original = listing.read_bytes()
    last = original.splitlines(keepends=True)[-1]

    def repeat():
        listing.write_bytes(original + last)

    # A real append while the list is unlocked must remain eligible for compaction.
    r.overlap('pack-refs --all', 'after-unlink tables.list.lock',
              'show-ref --verify refs/heads/main' if duplicate else 'update-ref refs/heads/peer HEAD',
              pause_candidate=True, receipt=repeat if duplicate else None, success=(not duplicate, True))
    check(not r.errors, r.errors)
    if duplicate:
        check(listing.read_bytes() == original + last, 'compacted a repeated member')
        listing.write_bytes(original)
    else:
        check(r.oid('peer') == r.b and len(listing.read_bytes().splitlines()) == 2, 'lost appended table')
    check({p.name for p in directory.glob('*.ref')} == set(listing.read_text().splitlines()), 'stale tables')
    check(not list(directory.glob('*.lock')) and r.oid('topic') == r.b, 'lost compaction input')
    r.git('fsck --full --strict')


def nested_failure(base, trace, source, dest, *, packed=False):
    r = Repo(base, FORI, trace, False)
    r.git(f'branch {source}')
    r.git(f'config branch.{source}.description original')
    if packed:
        r.git('pack-refs --all')
    ref = 'refs/heads/' + dest
    log = 'logs/' + ref
    command = f'branch -m {source} {dest}'
    old_log = r.dot / 'logs/refs/heads' / source
    original = old_log.read_bytes()
    config = (r.dot / 'config').read_bytes()
    sites = [('close', ref + '.lock', 1), ('close', log + '.lock', 1),
             ('close', 'tmp_fori_*', 1), ('close', 'tmp_fori_*', 2), ('link', log, 1), ('link', ref, 1)]
    for i, (op, leaf, nth) in enumerate(sites):
        events, hit = base / f'events{i}', base / f'hit{i}'
        events.touch()
        with patch.dict(r.env, trace, OV_IO_LOG=str(events), OV_IO_OP=op, OV_IO_LEAF=str(r.dot / leaf),
                        OV_IO_NTH=str(nth), OV_IO_ERR=str(errno.EIO), OV_IO_HIT=str(hit)):
            result = r.run(command, exe=FORI)
        check(hit.is_dir() and result.returncode == 128 and op.encode() in result.stderr, (i, result))
        check(r.oid(source) == r.b and old_log.read_bytes() == original, i)
        check(r.run(f'show-ref --verify --quiet {ref}').returncode == 1, i)
        check((r.dot / 'config').read_bytes() == config and not (r.dot / 'logs/refs/.tmp-renamed-log').exists(), i)
        check(not list(r.dot.rglob('*.lock')) and not list(r.dot.glob('tmp_fori_*')), i)
    r.run(command, exe=FORI).check_returncode()
    check(r.oid(dest) == r.b and (r.dot / log).read_bytes().startswith(original), command)
    check(r.git(f'config branch.{dest}.description') == b'original', command)
    r.git('fsck --full --strict')


def expansion_replacement(base, trace):
    r = Repo(base, FORI, trace, False)
    r.git('branch topic')
    original = (r.dot / 'logs/refs/heads/topic').read_bytes()
    log = r.dot / 'logs/refs/heads/topic/new'
    peer = base / 'peer'

    def replace():
        peer.write_bytes(log.read_bytes())
        log.unlink()
        log.hardlink_to(peer)

    r.overlap('branch -m topic topic/new', 'after-link logs/refs/heads/topic/new',
              'show-ref --verify refs/heads/main', pause_candidate=True, receipt=replace,
              held=('refs/heads/topic.lock', 'refs/heads/topic/new.lock', 'logs/refs/heads/topic/new.lock'),
              success=(False, True))
    check(not r.errors and log.samefile(peer), r.errors)
    check(r.oid('topic') == r.b and not list(r.dot.rglob('*.lock')), 'lost source or leaked lock')
    check((r.dot / 'logs/refs/.tmp-renamed-log').read_bytes() == original, 'lost original log')


def expansion_obstruction(base, trace):
    r = Repo(base, FORI, trace, False)
    r.git('branch topic')
    original = (r.dot / 'logs/refs/heads/topic').read_bytes()
    peer = r.dot / 'refs/heads/topic/new'

    def obstruct():
        with peer.open('x') as f:
            f.write(r.a + '\n')

    leader, _ = r.overlap('branch -m topic topic/new', 'after-link logs/refs/heads/topic/new',
                          'show-ref --verify refs/heads/main', pause_candidate=True, receipt=obstruct,
                          held=('refs/heads/topic.lock', 'refs/heads/topic/new.lock'), success=(False, True))
    check(not r.errors and r.oid('topic/new') == r.a, r.errors)
    drafts = list(r.dot.glob('tmp_fori_*'))
    check(leader == 128 and len(drafts) == 1 and drafts[0].read_text().strip() == r.b, (drafts, leader))
    check((r.dot / 'logs/refs/.tmp-renamed-log').read_bytes() == original, 'lost obstructed log')


def compaction_lock(base, trace):
    r = Repo(base, FORI, trace, True)
    r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION'] = 'false'
    r.git('branch topic')
    directory = r.dot / 'reftable'
    listing = directory / 'tables.list'
    before = listing.read_bytes()
    for target in (listing, directory / before.decode().splitlines()[-1]):
        lock = target.with_name(target.name + '.lock')
        with lock.open('xb') as peer:
            peer.write(b'busy')
            peer.flush()
            p = r.run('pack-refs --all', exe=FORI)
            check(p.returncode == 255 and os.fsencode(lock) in p.stderr, p)
            check(os.path.samestat(lock.lstat(), os.fstat(peer.fileno())) and lock.read_bytes() == b'busy', p)
            check(listing.read_bytes() == before and r.oid('topic') == r.b, p)
        lock.unlink()
    r.run('pack-refs --all', exe=FORI).check_returncode()
    check(len(listing.read_bytes().splitlines()) == 1 and r.oid('topic') == r.b, 'bad compaction retry')
    r.git('fsck --full --strict')


def collapse_replacement(base, trace):
    r = Repo(base, FORI, trace, False)
    r.git('branch topic/old')
    log = r.dot / 'logs/refs/heads/topic'
    original = (log / 'old').read_bytes()
    peer = base / 'peer'

    def replace():
        # A new sibling prevents the final reference link after the log was installed.
        directory = r.dot / 'refs/heads/topic'
        directory.mkdir()
        (directory / 'sibling').write_text(r.a + '\n')
        peer.write_bytes(log.read_bytes())
        log.unlink()
        log.hardlink_to(peer)

    r.overlap('branch -m topic/old topic', 'after-link logs/refs/heads/topic', 'show-ref --verify refs/heads/main',
              pause_candidate=True, held=('refs/heads/topic.lock', 'logs/refs/heads/topic.lock'),
              receipt=replace, success=(False, True))
    check(not r.errors and log.samefile(peer), r.errors)
    check(r.oid('topic/old') == r.b and r.oid('topic/sibling') == r.a, 'lost branch')
    check((r.dot / 'logs/refs/.tmp-renamed-log').read_bytes() == original, 'lost original log')


def cleanup_error(base, trace):
    r = Repo(base, FORI, trace, False)
    lock = r.dot / 'refs/heads/main.lock'
    log, hit = base / 'log', base / 'hit'
    log.touch()
    r.env.update(trace, OV_IO_LOG=str(log), OV_IO_OP='unlink', OV_IO_LEAF=str(lock), OV_IO_NTH='1',
                 OV_IO_UNLINK='1', OV_IO_ERR=str(errno.EIO), OV_IO_HIT=str(hit))
    result = r.run(f'update-ref refs/heads/main {r.a} {r.a}', exe=FORI)
    check(hit.is_dir() and lock.is_file() and result.returncode == 128, result)
    check(result.stderr.count(os.fsencode(lock)) == 1 and b'warning:' in result.stderr, result.stderr)
    check(b'but expected' in result.stderr and r.oid() == r.b, 'lost original failure or tip')


def branch_races(base, trace, table, algorithm):
    gate = 'create ' + ('tables.list.lock' if table else 'refs/heads/topic.lock')
    for name, command, peer in (
        ('rename', 'branch -m topic moved', 'checkout -q topic'),
        ('delete', 'branch -D topic', 'checkout -q topic'),
        ('advance', 'branch -d topic', 'update-ref refs/heads/topic HEAD'),
    ):
        r = Repo(base / name, FORI, trace, table, algorithm=algorithm)
        r.git('branch topic HEAD~' if name == 'advance' else 'branch topic')
        r.overlap(command, gate, peer, pause_candidate=True, success=(False, True))
        check(not r.errors, r.errors)
        check(r.oid('topic') == r.b, 'lost peer branch')
        if name != 'advance':
            check(r.git('symbolic-ref HEAD') == b'refs/heads/topic' and r.oid() == r.b, 'lost checkout')
        check(r.run('show-ref --verify --quiet refs/heads/moved').returncode == 1, 'published stale rename')

    # Even when both names point at the same commit, the checkout destination can disappear.
    for name, command in (('move', 'branch -m topic moved'), ('drop', 'branch -D topic')):
        r = Repo(base / name, FORI, trace, table, algorithm=algorithm)
        r.git('branch topic')
        r.overlap('checkout -q topic', 'create index.lock', command, pause_candidate=True, success=(False, True))
        check(not r.errors, r.errors)
        check(r.git('symbolic-ref HEAD') == b'refs/heads/main' and r.oid() == r.b, 'stale checkout')
        check(r.run('show-ref --verify --quiet refs/heads/topic').returncode == 1, 'topic survived')
        if name == 'move':
            check(r.oid('moved') == r.b, 'lost peer rename')


if __name__ == '__main__':
    with TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        faults = root / 'faults'
        faults.mkdir()
        injection = build_trace(faults, io_errors=True)
        cleanup_error(root / 'cleanup', injection)
        nested_failure(root / 'collapse', injection, 'topic/old', 'topic')
        nested_failure(root / 'expand', injection, 'topic', 'topic/new')
        nested_failure(root / 'packed', injection, 'topic', 'topic/deep/new', packed=True)
        compaction_lock(root / 'compaction-lock', injection)
        deletion_close(root / 'stash', injection, 'stash drop')
        deletion_close(root / 'log', injection, 'reflog drop refs/stash')
        failed_list(root / 'update', injection, 'update-ref refs/heads/new HEAD')
        failed_list(root / 'drop', injection, 'stash drop')
        failed_list(root / 'compact', injection, 'pack-refs --all')
        for target in ('update', 'table', 'lock', 'rollback'):
            replaced_table(root / 'replacement' / target, injection, target)
        trace = build_trace(root)
        require_dynamic(FORI, trace, root)
        update = 'update-ref refs/heads/new HEAD'
        changed_stack(root / 'append-peer', trace, update)
        changed_stack(root / 'adopt-peer', trace, update, adopt=True)
        changed_stack(root / 'compact-peer', trace, 'pack-refs --all')
        for target in ('member', 'lock'):
            compaction_input(root / 'input' / target, trace, target)
        for duplicate in (False, True):
            compaction_suffix(root / f'suffix-{duplicate}', trace, duplicate)
        collapse_replacement(root / 'collapse-peer', trace)
        expansion_replacement(root / 'expand-peer', trace)
        expansion_obstruction(root / 'obstruct', trace)
        for algo in ('sha1', 'sha256'):
            pop_close(root / f'pop-{algo}', injection, algo)
            for tables in (False, True):
                branch_races(root / f'{algo}-{tables}', trace, tables, algo)
        print('Stopped branch changes passed in all four formats')
