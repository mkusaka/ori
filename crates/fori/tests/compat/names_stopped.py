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
    events, hit = base / 'events', base / 'hit'
    events.touch()
    with patch.dict(r.env, trace, OV_IO_LOG=str(events), OV_IO_OP='write',
                    OV_IO_LEAF=str(directory / 'tables.list.lock'), OV_IO_NTH='1',
                    OV_IO_ERR=str(errno.ENOSPC), OV_IO_HIT=str(hit)):
        result = r.run(command, exe=FORI)
    check(hit.is_dir() and result.returncode and stack() == before, (command, result, stack().keys()))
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
        deletion_close(root / 'stash', injection, 'stash drop')
        deletion_close(root / 'log', injection, 'reflog drop refs/stash')
        failed_list(root / 'update', injection, 'update-ref refs/heads/new HEAD')
        failed_list(root / 'drop', injection, 'stash drop')
        failed_list(root / 'compact', injection, 'pack-refs --all')
        trace = build_trace(root)
        require_dynamic(FORI, trace, root)
        for algo in ('sha1', 'sha256'):
            pop_close(root / f'pop-{algo}', injection, algo)
            for tables in (False, True):
                branch_races(root / f'{algo}-{tables}', trace, tables, algo)
        print('Stopped branch changes passed in all four formats')
