"""Reference lock failures and branch decisions under contention."""
import errno
import os
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

import linked_drafts
import writers
from overlap import FORI, Repo, build_trace, check, require_dynamic


def fail_close(r, command, lock, error, **extra):
    # Index refreshes can change the global close ordinal before the stash locks.
    with TemporaryDirectory(dir=r.base) as tmp:
        events, hit = Path(tmp) / 'events', Path(tmp) / 'hit'
        events.touch()
        with patch.dict(r.env, r.trace, OV_IO_LOG=str(events), OV_IO_OP='close', OV_IO_LEAF=str(lock),
                        OV_IO_NTH='1', OV_IO_ERR=str(error), OV_IO_HIT=str(hit), **extra):
            result = r.run(command, exe=FORI)
        check(hit.is_dir() and result.returncode and b'close' in result.stderr, result)
    check(not list(r.dot.rglob('*.lock')), result)
    return result


def rewrite_fixture(base, trace, algorithm, logs):
    r = Repo(base, FORI, trace, False, algorithm=algorithm)
    command, data = writers.prepare(r, 'filter-branch')
    r.git('branch keep-tip')
    if logs == 'always':
        r.git('config core.logAllRefUpdates always')
    elif logs == 'existing':
        # The empty namespace predates the transaction and must survive rollback.
        (r.dot / 'refs/original/refs').mkdir(parents=True)
        backup = r.dot / 'logs/refs/original/refs/heads/topic'
        backup.parent.mkdir(parents=True)
        backup.write_bytes((r.dot / 'logs/refs/heads/topic').read_bytes())
    elif logs == 'packed':
        r.git('pack-refs --all')
    return r, command, data


def rewrite_retry(base, trace, algorithm, logs):
    from io_errors import physical_tree

    # Compare the entire first failure separately from a fresh retry. A visible
    # backup, even at the correct old ID, prevents an ordinary retry.
    branch = 'refs/heads/topic'
    backup = 'refs/original/' + branch
    clean, command, data = rewrite_fixture(base / 'clean', trace, algorithm, logs)
    old = clean.oid('topic')
    actor = clean.git('var GIT_COMMITTER_IDENT')
    main_log, saved_log = (clean.dot / 'logs' / name for name in (branch, backup))
    prefix = main_log.read_bytes()
    clean.run(command, data, exe=FORI).check_returncode()
    check(clean.oid(backup) == old and clean.oid('topic') == clean.b, logs)
    check(main_log.read_bytes() == prefix + f'{old} {clean.b} '.encode() + actor + b'\tfilter-branch: rewrite\n', logs)
    if logs in ('always', 'existing'):
        entry = ('0' * len(old) + ' ' + old + ' ').encode() + actor + b'\tfilter-branch: backup\n'
        check(saved_log.read_bytes() == (prefix if logs == 'existing' else b'') + entry, logs)
    else:
        check(not saved_log.exists(), logs)
    expected = writers.retry_state(clean, algorithm)
    sites = [('write', 'logs/' + branch), ('close', 'logs/' + branch), ('link', backup), ('rename', branch)]
    if logs in ('always', 'existing'):
        sites.extend([('write', 'logs/' + backup), ('close', 'logs/' + backup)])
    for index, (op, path) in enumerate(sites):
        r, cmd, data = rewrite_fixture(base / str(index), trace, algorithm, logs)
        before = writers.retry_state(r, algorithm)
        files = physical_tree(r.root)
        events, hit = r.base / 'io.log', r.base / 'injected'
        events.touch()
        with patch.dict(r.env, trace, OV_IO_LOG=str(events), OV_IO_OP=op, OV_IO_LEAF=str(r.dot / path),
                        OV_IO_NTH='1', OV_IO_ERR=str(errno.ENOSPC if op == 'write' else errno.EIO),
                        OV_IO_HIT=str(hit)):
            p = r.run(cmd, data, exe=FORI)
        check(hit.is_dir() and p.returncode == 128 and os.fsencode(path) in p.stderr, (logs, op, path, p))
        check(b'rollback failed' not in p.stderr, p)
        after = physical_tree(r.root)
        check(after == files, (logs, op, path, 'physical', [k for k in after.keys() | files.keys()
                                                          if after.get(k) != files.get(k)]))
        for phase, want in [('first', before), ('retry', expected)]:
            if phase == 'retry':
                r.run(cmd, data, exe=FORI).check_returncode()
            actual = writers.retry_state(r, algorithm)
            check(actual == want, (logs, op, path, phase, [k for k in actual.keys() | want.keys()
                                                          if actual.get(k) != want.get(k)]))
            r.git('fsck --full --strict')


def rewrite_peer(base, trace, algorithm, change):
    r, command, data = rewrite_fixture(base, trace, algorithm, 'always')
    branch = r.dot / 'refs/heads/topic'
    backup = r.dot / 'refs/original/refs/heads/topic'
    guard = backup.with_suffix('.lock')
    target = branch.with_suffix('.lock')
    branch_log = r.dot / 'logs/refs/heads/topic'
    backup_log = r.dot / 'logs/refs/original/refs/heads/topic'
    old, before = r.oid('topic'), branch_log.read_bytes()
    peer = base / 'foreign'
    paths = {'guard': guard, 'target': target, 'source': branch, 'backup': backup,
             'branch-log': branch_log, 'backup-log': backup_log}
    observed = {}
    held = [p.relative_to(r.dot) for p in (guard, target)]
    point = 'after-link refs/original/refs/heads/topic'
    if change == 'contend':
        def blocked(p):
            check(b'cannot lock ref' in p.stderr and b'original/refs/heads/topic.lock' in p.stderr, p)
            check(backup.samefile(guard) and branch.read_text().strip() == old, change)

        status = r.overlap(command, point, f'update-ref -d refs/original/refs/heads/topic {old}',
                           pause_candidate=True, stdin=data, held=held, success=(True, False), failed_peer=blocked)
        check(status == (0, 1) and not r.errors, (status, r.errors))
        check(r.oid('topic') == r.b and backup.read_text().strip() == old, change)
        check(not list(r.dot.rglob('*.lock')), change)
        r.git('fsck --full --strict')
        return

    def takeover():
        check(backup.samefile(guard) and backup.read_text().strip() == old, change)
        check(branch.read_text().strip() == old and target.read_text().strip() == r.b, change)
        check(branch_log.read_bytes().startswith(before) and backup_log.exists(), change)
        if change == 'directory':
            backup_log.parent.rename(peer)
            backup_log.parent.mkdir()
            observed[peer / 'topic'] = (peer / 'topic').read_bytes()
        elif change == 'packed':
            r.git('pack-refs --all --no-prune')
            observed[r.dot / 'packed-refs'] = (r.dot / 'packed-refs').read_bytes()
        else:
            path = paths[change]
            stamp = path.stat()
            peer.write_bytes(path.read_bytes())
            os.utime(peer, ns=(stamp.st_atime_ns, stamp.st_mtime_ns))
            path.unlink()
            path.hardlink_to(peer)
            observed[path] = peer.read_bytes()

    status = r.overlap(command, point, 'rev-parse HEAD', pause_candidate=True, stdin=data,
                       receipt=takeover, success=(False, True), held=held)
    check(status == (128, 0) and not r.errors and b'rollback failed' in r.gated_stderr,
          (change, status, r.errors, r.gated_stderr))
    for path, content in observed.items():
        check(path.read_bytes() == content and (change in ('packed', 'directory') or path.samefile(peer)), change)
    if change == 'directory':
        check(backup_log.parent.is_dir() and not list(backup_log.parent.iterdir()), change)
    check(r.oid('topic') == old and backup.read_text().strip() == old, change)
    if change not in ('target', 'branch-log'):
        check(branch_log.read_bytes() == before, change)
    if change in ('guard', 'target'):
        paths[change].unlink()  # The fixture still owns this exact replacement.
    check(not list(r.dot.rglob('*.lock')), change)
    r.git('fsck --full --strict')


def append_retry(base, trace, algorithm, writer):
    op = {'push': 'close', 'history': 'write', 'commit-amend': 'close', 'commit-staged': 'rename'}[writer]
    faults = [(op, errno.EIO), (op, errno.ENOSPC)]
    if writer == 'push':
        faults.append(('write', errno.ENOSPC))
    for op, error in [('clean', None), *faults]:
        r = Repo(base / f'{op}-{error}', FORI, trace, False, algorithm=algorithm)
        command, data = writers.prepare(r, writer)
        r.git('branch keep-tip')
        tip = r.oid()
        head = r.dot / 'logs/HEAD'
        main = r.dot / 'logs/refs/heads/main'
        tracking = r.dot / 'logs/refs/remotes/origin/published'

        def original():
            return [(p.stat().st_mode, p.read_bytes()) for p in (r.dot / 'HEAD', r.dot / 'refs/heads/main', head, main)]

        before = original()
        if error is None:
            r.run(command, data, exe=FORI).check_returncode()
            expected = writers.retry_state(r, algorithm)
            continue
        path = tracking if writer == 'push' else main
        if op == 'rename':
            path = r.dot / 'refs/heads/main'
        events, hit = r.base / 'io.log', r.base / 'injected'
        events.touch()
        with patch.dict(r.env, trace, OV_IO_LOG=str(events), OV_IO_OP=op, OV_IO_LEAF=str(path),
                        OV_IO_NTH='1', OV_IO_ERR=str(error), OV_IO_HIT=str(hit)):
            p = r.run(command, data, exe=FORI)
        check(hit.is_dir() and p.returncode == 128 and os.fsencode(path) in p.stderr, p)
        check(r.oid() == tip and r.oid('keep-tip') == tip and not list(r.dot.rglob('*.lock')), p)
        check(original() == before, (writer, op, error))
        if writer == 'push':
            check(r.git('rev-parse published', cwd=r.base / 'source') == tip.encode(), 'missing receiver tip')
            check(not tracking.exists() and not r.git('for-each-ref refs/remotes/origin/published'), p)
        r.git('fsck --full --strict')
        r.run(command, data, exe=FORI).check_returncode()
        actual = writers.retry_state(r, algorithm)
        check(actual == expected, (writer, error, [k for k in actual.keys() | expected.keys()
                                                   if actual.get(k) != expected.get(k)]))
        r.git('fsck --full --strict')


def append_chain(base, trace):
    r = Repo(base, FORI, trace, False)
    main = r.dot / 'logs/refs/heads/main'
    head = r.dot / 'logs/HEAD'
    # A failed append must also undo its separator, not silently repair an old fragment.
    head.write_bytes(head.read_bytes().rstrip(b'\n'))
    before = head.read_bytes(), main.read_bytes()
    for i, (op, path) in enumerate((('close', head), ('close', main), ('rename', r.dot / 'refs/heads/main'))):
        events, hit = base / f'events{i}', base / f'hit{i}'
        events.touch()
        data = f'create refs/heads/earlier{i} {r.b}\nupdate HEAD {r.a}\n'.encode()
        with patch.dict(r.env, trace, OV_IO_LOG=str(events), OV_IO_OP=op, OV_IO_LEAF=str(path),
                        OV_IO_NTH='1', OV_IO_ERR=str(errno.EIO), OV_IO_HIT=str(hit)):
            p = r.run('update-ref --stdin', data, exe=FORI)
        check(hit.is_dir() and p.returncode and os.fsencode(path) in p.stderr, (op, p))
        check((head.read_bytes(), main.read_bytes()) == before and r.oid() == r.b, (op, p))
        check(r.oid(f'earlier{i}') == r.b and r.git(f'reflog show --format=%H earlier{i}') == r.b.encode(), p)
        check(not list(r.dot.rglob('*.lock')), op)
    r.run('update-ref HEAD HEAD~', exe=FORI).check_returncode()
    check(r.oid() == r.a and head.read_bytes().startswith(before[0] + b'\n'), 'missing repaired tail')
    # A direct main update publishes the tip before the implicit HEAD log. Keep both records.
    late = fail_close(r, f'update-ref refs/heads/main {r.b}', head, errno.EIO)
    check(r.oid() == r.b and r.oid('HEAD@{1}') == r.a and r.oid('main@{1}') == r.a, late)
    r.git('fsck --full --strict')


def append_lost_guard(base, trace):
    r = Repo(base, FORI, trace, False)
    head, main = r.dot / 'logs/HEAD', r.dot / 'logs/refs/heads/main'
    before = head.read_bytes(), main.read_bytes()
    lock, peer = r.dot / 'HEAD.lock', base / 'peer'

    def replace():
        peer.write_bytes(lock.read_bytes())
        lock.unlink()
        lock.hardlink_to(peer)

    # Lose the closed alias guard before any append, not just before rollback.
    r.overlap('update-ref HEAD HEAD~', 'create refs/heads/main.lock', 'rev-parse HEAD',
              pause_candidate=True, receipt=replace, success=(False, True))
    check(not r.errors and lock.samefile(peer) and r.oid() == r.b, r.errors)
    check((head.read_bytes(), main.read_bytes()) == before, 'wrote through replacement guard')
    lock.unlink()
    r.git('fsck --full --strict')


def append_peer(base, trace, target):
    r = Repo(base, FORI, trace, False)
    head, main = r.dot / 'logs/HEAD', r.dot / 'logs/refs/heads/main'
    original = head.read_bytes()
    branch = main.read_bytes()
    events, hit = base / 'events', base / 'injected'
    events.touch()
    if target != 'before-publish':
        r.env.update(OV_IO_LOG=str(events), OV_IO_OP='write', OV_IO_LEAF=str(main), OV_IO_NTH='1',
                     OV_IO_ERR=str(errno.EIO), OV_IO_HIT=str(hit))
    peer = base / 'peer'
    saved = []

    def replace():
        check(head.read_bytes().startswith(original) and head.read_bytes() != original, 'no speculative append')
        if target in ('suffix', 'before-publish'):
            with head.open('ab') as f:
                f.write(original.splitlines(keepends=True)[-1])
        else:
            path = r.dot / 'HEAD.lock' if target == 'guard' else head
            stat = path.stat()
            peer.write_bytes(path.read_bytes())
            os.utime(peer, ns=(stat.st_atime_ns, stat.st_mtime_ns))
            path.unlink()
            path.hardlink_to(peer)
        saved.append((head.stat().st_ino, head.read_bytes()))

    r.overlap('update-ref HEAD HEAD~', 'append logs/refs/heads/main', 'rev-parse HEAD',
              pause_candidate=True, held=['refs/heads/main.lock'], receipt=replace, success=(False, True))
    check(hit.is_dir() == (target != 'before-publish'), target)
    check(not r.errors and r.oid() == r.b and main.read_bytes() == branch, (target, r.errors))
    check(saved == [(head.stat().st_ino, head.read_bytes())], target)
    if target == 'guard':
        check((r.dot / 'HEAD.lock').samefile(peer), target)
    else:
        check(not list(r.dot.rglob('*.lock')), target)
    r.git('fsck --full --strict')


def packed_deletion(base, trace, algorithm):
    r = Repo(base, FORI, trace, False, algorithm=algorithm)
    r.git('branch old HEAD^')
    r.git('branch nested/topic')
    r.git('pack-refs --all')
    r.git('branch -f old HEAD')
    packed = r.dot / 'packed-refs'
    logs = [r.dot / 'logs/refs/heads' / name for name in ('old', 'nested/topic')]
    data = b'delete refs/heads/old\ndelete refs/heads/nested/topic\n'
    command = 'update-ref --stdin'

    def state():
        return (packed.read_bytes(), r.git('show-ref'), *(log.read_bytes() for log in logs))

    before = state()
    for op, path in [('close', r.dot / 'packed-refs.new'), ('rename', packed)]:
        events, hit = base / f'{op}-events', base / f'{op}-hit'
        events.touch()
        with patch.dict(r.env, trace, OV_IO_LOG=str(events), OV_IO_OP=op, OV_IO_LEAF=str(path),
                        OV_IO_NTH='1', OV_IO_ERR=str(errno.EIO), OV_IO_HIT=str(hit)):
            p = r.run(command, data, exe=FORI)
        check(hit.is_dir() and p.returncode and b'packed-refs' in p.stderr, (op, p))
        check(state() == before and not list(r.dot.rglob('*.lock')), op)
        check(not (r.dot / 'packed-refs.new').exists(), op)
    # Obstruction on the second log must restore the first without touching the peer.
    peer = logs[1].with_name('topic.lock')
    peer.write_bytes(b'held')
    inode = peer.stat().st_ino
    p = r.run(command, data, exe=FORI)
    check(p.returncode and state() == before and peer.read_bytes() == b'held' and peer.stat().st_ino == inode, p)
    peer.unlink()
    r.run(command, data, exe=FORI).check_returncode()
    check(not any(log.exists() for log in logs) and not logs[1].parent.exists(), logs)
    check(r.git('for-each-ref --format=%(refname)') == b'refs/heads/main', command)
    check(not list(r.dot.rglob('*.lock')), command)
    r.git('fsck --full --strict')


def prune_generation(base, trace, algorithm):
    for case in ('draft', 'replace', 'advance', 'same-in-place', 'link', 'guard', 'parent', 'root'):
        r = Repo(base / case, FORI, trace, False, algorithm=algorithm)
        r.git('branch box/topic')
        path = r.dot / 'refs/heads/box/topic'
        lock = path.with_suffix('.lock')
        log = r.dot / 'logs/refs/heads/box/topic'
        history = log.read_bytes()
        peer = r.base / 'peer'
        saved = r.base / 'saved'
        peer.mkdir()
        other = peer / 'topic'
        other.write_bytes((r.a if case == 'advance' else r.b).encode() + b'\n')
        captured = []

        def state():
            return path.lstat().st_ino, path.read_bytes(), log.read_bytes()

        displaced = []

        def replace():
            if case in ('parent', 'root'):
                displaced.append(lock.lstat().st_ino)
            if case == 'guard':
                lock.rename(saved)
                lock.write_bytes(b'peer')
            elif case == 'parent':
                path.parent.rename(saved)
                path.parent.symlink_to(peer)
            elif case == 'root':
                (r.dot / 'refs').rename(saved)
                (peer / 'heads/box').mkdir(parents=True)
                other.rename(peer / 'heads/box/topic')
                (r.dot / 'refs').symlink_to(peer)
            elif case == 'link':
                path.unlink()
                path.symlink_to(other)
            elif case == 'same-in-place':
                path.write_bytes(path.read_bytes() + b'\n')
            else:
                other.replace(path)
            if case in ('parent', 'root'):
                lock.write_bytes(b'foreign guard')
            captured.append(state())

        gate = 'after-create ' + ('packed-refs.new' if case == 'draft' else 'refs/heads/box/topic.lock')
        lost = case in ('parent', 'root', 'guard')
        result = r.overlap('pack-refs --all', gate, 'rev-parse HEAD', pause_candidate=True,
                           receipt=replace, success=(not lost, True))
        check(not r.errors and captured == [state()] and log.read_bytes() == history, (case, result, r.errors))
        check(r.b.encode() + b' refs/heads/box/topic\n' in (r.dot / 'packed-refs').read_bytes(), case)
        if case == 'guard':
            check(lock.read_bytes() == b'peer', case)
            lock.unlink()
        elif case in ('parent', 'root'):
            check(lock.read_bytes() == b'foreign guard', case)
            directory = path.parent if case == 'parent' else r.dot / 'refs'
            directory.unlink()
            saved.rename(directory)
            # Pinned-parent cleanup can unlink the original guard even after the move.
            if lock.exists():
                check(displaced == [lock.lstat().st_ino] and lock.read_bytes() == b'', case)
                lock.unlink()
        elif case == 'link':
            check(path.is_symlink() and path.samefile(other), case)
            path.unlink()
        check(r.oid('box/topic') == (r.a if case == 'advance' else r.b), case)
        check(not list(r.dot.rglob('*.lock')), case)
        r.git('fsck --full --strict')

    # Reverse pruning can remove the referent before a relative storage link.
    r = Repo(base / 'relative', FORI, trace, False, algorithm=algorithm)
    heads = r.dot / 'refs/heads'
    for name in ('a', 'z'):
        (heads / name).symlink_to('main')
    result = r.run('pack-refs --all', exe=FORI)
    check(result.returncode == 0 and b"unable to resolve reference 'refs/heads/a'" in result.stderr, result)
    check((heads / 'a').is_symlink() and not (heads / 'z').is_symlink() and not (heads / 'main').exists(), result)
    (heads / 'a').unlink()
    check(r.oid('a') == r.oid('z') == r.b, 'missing packed link target')
    r.git('fsck --full --strict')


def prune_hook_peer(base, trace, algorithm):
    for case in ('replace', 'guard', 'packed'):
        r = Repo(base / case, FORI, trace, False, algorithm=algorithm)
        r.git('branch topic')
        r.git('pack-refs --all')
        packed = r.dot / 'packed-refs'
        original = packed.read_bytes()
        r.git('branch loose')
        path = r.dot / 'refs/heads/loose'
        lock = path.with_suffix('.lock')
        peer = r.root / 'peer'
        peer.write_bytes({'replace': path.read_bytes(), 'guard': b'peer', 'packed': original}[case])
        inode = peer.stat().st_ino
        target = {'replace': path, 'guard': lock, 'packed': packed}[case]
        hook = r.dot / 'hooks/reference-transaction'
        hook.write_text('#!/bin/sh\ncat >>trace\nif test "$1" = prepared && test -e .git/refs/heads/loose.lock; '
                        'then mv peer ' + str(target.relative_to(r.root)) + '; fi\n')
        hook.chmod(0o755)
        result = r.run('pack-refs --all', exe=FORI)
        check(result.returncode == (128 if case == 'guard' else 0), result)
        check(target.stat().st_ino == inode and path.read_bytes() == r.b.encode() + b'\n', case)
        if case == 'guard':
            check(lock.read_bytes() == b'peer', case)
            lock.unlink()
        if case == 'packed':
            check(packed.read_bytes() == original, case)
        check(not list(r.dot.rglob('*.lock')), case)
        r.git('fsck --full --strict')

    r = Repo(base / 'referent', FORI, trace, False, algorithm=algorithm)
    link = r.dot / 'refs/heads/z'
    link.symlink_to('main')
    hook = r.dot / 'hooks/reference-transaction'
    hook.write_text('#!/bin/sh\ncat >/dev/null\nif test "$1" = prepared && test -f .git/refs/heads/z.lock; '
                    'then echo ' + r.a + ' >.git/refs/heads/main; fi\n')
    hook.chmod(0o755)
    r.run('pack-refs --all', exe=FORI).check_returncode()
    check(link.is_symlink() and r.oid('z') == r.oid('main') == r.a, 'lost changed storage link target')
    check(not list(r.dot.rglob('*.lock')), 'storage link guard residue')
    link.unlink()
    r.git('fsck --full --strict')

    # A committed hook edits the installed file without changing inode, size or mtime.
    r = Repo(base / 'committed', FORI, trace, False, algorithm=algorithm)
    r.git('branch topic')
    hook = r.dot / 'hooks/reference-transaction'
    hook.write_text('''#!/usr/bin/env python3
import os, sys
from pathlib import Path
sys.stdin.buffer.read()
if sys.argv[1] == 'committed' and Path('.git/packed-refs.lock').exists():
    path = Path('.git/packed-refs')
    st = path.stat()
    path.write_bytes(path.read_bytes().replace(b'%s refs/heads/topic', b'%s refs/heads/topic'))
    os.utime(path, ns=(st.st_atime_ns, st.st_mtime_ns))
''' % (r.b, r.a))
    hook.chmod(0o755)
    r.run('pack-refs --all', exe=FORI).check_returncode()
    check(r.a.encode() + b' refs/heads/topic\n' in (r.dot / 'packed-refs').read_bytes(), 'peer not published')
    check((r.dot / 'refs/heads/topic').read_bytes() == r.b.encode() + b'\n' and r.oid('topic') == r.b,
          'pruned against modified packed image')
    check(not list(r.dot.rglob('*.lock')), 'committed hook residue')
    r.git('fsck --full --strict')


def listing_boundary(base, algorithm):
    r = Repo(base, FORI, {}, False, algorithm=algorithm)
    # main plus these packed rows fill one page. Diagnostics before the
    # next resolved name must not be repeated on the next page.
    names = [f'refs/heads/p{i:03}' for i in range(511)]
    (r.dot / 'packed-refs').write_bytes(b'# pack-refs with: sorted\n' + b''.join(
        f'{r.a} {name}\n'.encode() for name in names))
    broken = r.dot / 'refs/heads/q'
    broken.write_bytes(b'invalid\n')
    (r.dot / 'refs/heads/z').write_bytes(f'{r.b}\n'.encode())
    command = 'for-each-ref --format=%(refname)'
    expected = ''.join(name + '\n' for name in ['refs/heads/main', *names, 'refs/heads/z']).encode()
    for exe in (r.upstream, FORI):
        p = r.run(command, exe=exe)
        check((p.returncode, p.stdout, p.stderr) == (0, expected, b'warning: ignoring broken ref refs/heads/q\n'),
              (p.returncode, len(p.stdout), p.stderr))
    broken.unlink()
    r.git('fsck --full --strict')


def packed_verify_peer(base, trace, algorithm):
    for repack in (False, True):
        r = Repo(base / str(repack), FORI, trace, False, algorithm=algorithm)
        r.git('branch probe HEAD~')
        r.git('pack-refs --all')
        r.git('symbolic-ref refs/heads/link refs/heads/probe')
        # Resolve the same packed key again through a loose link after a peer move.
        expected = f'{r.a} refs/heads/probe\n{r.b} refs/heads/link\n{r.b} refs/heads/probe\n'.encode()
        status = r.overlap('show-ref --verify refs/heads/probe refs/heads/link refs/heads/probe',
                           'open refs/heads/link', 'update-ref refs/heads/probe HEAD', pause_candidate=True,
                           receipt=(lambda: r.git('pack-refs --all')) if repack else None, expected_stdout=expected)
        check(status == (0, 0) and not r.errors and not r.gated_stderr, (status, r.errors, r.gated_stderr))
        check(r.oid('probe') == r.b and not list(r.dot.rglob('*.lock')), repack)
        r.git('fsck --full --strict')


def packed_peer(base, trace, command, target):
    r = Repo(base, FORI, trace, False)
    r.git('branch topic')
    r.git('pack-refs --all')
    r.git('branch loose')
    packed = r.dot / 'packed-refs'
    log = r.dot / 'logs/refs/heads/topic'
    history, old = log.read_bytes(), packed.read_bytes()
    peer = base / 'peer'
    peer.write_bytes(old.replace(r.b.encode() + b' refs/heads/topic', r.a.encode() + b' refs/heads/topic'))
    path = r.dot / target
    gate = 'after-create packed-refs.new'
    if target == 'prune':
        # Overwrite the installed file in place while the pruner holds the loose lock.
        gate = 'after-create refs/heads/loose.lock'
    elif target == 'redirect':
        packed.rename(r.dot / 'original')
        packed.symlink_to('original')
        gate = 'after-create original.new'

    def replace():
        if target == 'prune':
            packed.write_bytes(old)
        elif target == 'redirect':
            packed.unlink()
            packed.symlink_to(peer)
        else:
            path.unlink()
            path.hardlink_to(peer)

    r.overlap(command, gate, 'rev-parse HEAD', receipt=replace, pause_candidate=True,
              success=(target == 'prune', True))
    check(not r.errors and r.oid('loose') == r.b and log.read_bytes() == history, (target, r.errors))
    if target == 'prune':
        check(packed.read_bytes() == old, target)
    elif target == 'redirect':
        check(packed.samefile(peer) and (r.dot / 'original').read_bytes() == old, target)
    else:
        check(path.samefile(peer) and (path == packed or packed.read_bytes() == old), target)
    check(r.oid('topic') == (r.a if target in ('packed-refs', 'redirect') else r.b), target)
    check(list(r.dot.rglob('*.lock')) == ([path] if target == 'packed-refs.lock' else []), target)
    if target == 'redirect':
        # The fixture owns the deliberately invalid storage link; fsck requires a regular file.
        result = r.run('fsck --full --strict')
        check(result.returncode and b'badRefFiletype' in result.stderr, result)
        packed.unlink()
        (r.dot / 'original').rename(packed)
    r.git('fsck --full --strict')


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
        # One failed close is retried against the verified entry, so this one lasts.
        result = fail_close(r, command, r.dot / lock, errno.ENOSPC, OV_IO_FULL='1')
        check(result.returncode == 128 and b'Dropped' not in result.stdout, result)
        writers.check_first_failure(r, 'pop-untracked', result)
        check(getattr(r, 'first_stash', None) == r.selected.encode() and log.read_bytes() == before, result)
        # The worktree was already restored. Drop only the verified entry, never replay the pop.
        check(not writers.recovery(r, 'pop-untracked') and r.oid(':two') == r.oid('HEAD:two'), lock)
        r.run('stash drop', exe=FORI).check_returncode()
        writers.check_publication(r, 'pop-untracked')
        check(not log.exists() and not list(r.dot.rglob('*.lock')), lock)
        r.git('fsck --full --strict')


def linked_publication(base, trace, branch_first):
    r = Repo(base, FORI, trace, True)
    r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION'] = 'false'
    r.git('worktree add -qb topic ../linked')
    shared = r.dot / 'reftable'
    private = r.dot / 'worktrees/linked/reftable'
    first, second = (shared, private) if branch_first else (private, shared)
    name = 'refs/heads/topic' if branch_first else 'HEAD'
    command = f'-C ../linked update-ref -m paired {name} HEAD~'
    locks = [str((d / 'tables.list.lock').relative_to(r.dot)) for d in (first, second)]

    def image():
        return {p: p.read_bytes() for d in (first, second) for p in d.iterdir()}

    def receipt():
        return (r.oid('topic'), r.git('-C ../linked rev-parse HEAD'),
                r.git('-C ../linked reflog show --all --format=%gD:%H:%gs'))

    before, old = image(), receipt()
    # At the second immutable install both lists must still be unchanged. A
    # replacement of the first table must abort both publications but survive.
    peer = base / 'peer'
    replacement = []

    def replace():
        for d in (first, second):
            check((d / 'tables.list').read_bytes() == before[d / 'tables.list'], name)
        table, = set(first.glob('*.ref')) - before.keys()
        stamp = table.stat()
        peer.write_bytes(table.read_bytes())
        os.utime(peer, ns=(stamp.st_atime_ns, stamp.st_mtime_ns))
        table.unlink()
        table.hardlink_to(peer)
        replacement.append(table)

    r.overlap(command, 'after-link ref', '-C ../linked rev-parse HEAD', pause_candidate=True,
              held=locks, next_gate=('ref', replace), success=(False, True))
    table, = replacement
    check(not r.errors and table.samefile(peer) and receipt() == old, (name, r.errors))
    check(image() == {**before, table: peer.read_bytes()}, name)
    table.unlink()

    # A same-size edit to the closed candidate can preserve its inode and mtime.
    def corrupt():
        draft = first / 'tables.list.new'
        stat = draft.stat()
        draft.write_bytes(b'X' + draft.read_bytes()[1:])
        os.utime(draft, ns=(stat.st_atime_ns, stat.st_mtime_ns))

    (base / 'hit').rmdir()
    (base / 'go').unlink()
    r.overlap(command, 'after-link tables.list.prev', 'rev-parse HEAD', pause_candidate=True,
              held=locks, receipt=corrupt, success=(False, True))
    check(not r.errors and image() == before and receipt() == old, (name, r.errors))

    # The second rename used to leave a log-only or tip-only update. Compare
    # both raw stacks, not just the new IDs shown by a reflog reader.
    listing = first / 'tables.list'
    stamp = listing.stat()
    for i, (op, path) in enumerate((('rename', listing), ('rename', second / 'tables.list'),
                                    ('write', first / 'tables.list.new'), ('close', first / 'tables.list.new'),
                                    ('link', first / 'tables.list.prev'))):
        events, hit = base / f'events-{i}', base / f'hit-{i}'
        events.touch()
        with patch.dict(r.env, trace, OV_IO_LOG=str(events), OV_IO_OP=op, OV_IO_NTH='1',
                        OV_IO_LEAF=str(path), OV_IO_ERR=str(errno.EIO), OV_IO_HIT=str(hit)):
            p = r.run(command, exe=FORI)
        check(hit.is_dir() and p.returncode == 128 and image() == before and receipt() == old, (op, path, p))
        check(os.path.samestat(listing.stat(), stamp) and listing.stat().st_mode == stamp.st_mode, path)
    for leaf in ('tables.list.new', 'tables.list.prev'):
        obstruction = first / leaf
        obstruction.hardlink_to(peer)
        p = r.run(command, exe=FORI)
        check(p.returncode and obstruction.samefile(peer) and receipt() == old, p)
        check(image() == {**before, obstruction: peer.read_bytes()}, leaf)
        obstruction.unlink()
    r.run(command, exe=FORI).check_returncode()
    check(receipt()[:2] == (r.a, r.a.encode()), name)
    for ref in ('HEAD', 'refs/heads/topic'):
        rows = r.git(f'-C ../linked reflog show --format=%H:%gs {ref}').splitlines()
        check(rows[0] == r.a.encode() + b':paired' and rows.count(rows[0]) == 1, rows)
    for d in (first, second):
        listed = (d / 'tables.list').read_text().splitlines()
        check({p.name for p in d.iterdir()} == {'tables.list', *listed}, name)
    r.git('fsck --full --strict')
    r.git('-C ../linked fsck --full --strict')


def paired_peer(base, trace, target):
    r = Repo(base, FORI, trace, True)
    r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION'] = 'false'
    r.git('worktree add -qb topic ../linked')
    private = r.dot / 'worktrees/linked/reftable'
    common = r.dot / 'reftable'
    listing, saved = private / 'tables.list', private / 'tables.list.prev'
    path = private / target
    old = listing.read_bytes()
    before = {p: p.read_bytes() for p in common.iterdir()}
    peer = base / 'replacement'
    held = ['worktrees/linked/reftable/tables.list.lock', 'reftable/tables.list.lock']

    def replace():
        check(listing.read_bytes() != old and saved.read_bytes() == old, target)
        stat = path.stat()
        peer.write_bytes(path.read_bytes())
        os.utime(peer, ns=(stat.st_atime_ns, stat.st_mtime_ns))
        path.unlink()
        path.hardlink_to(peer)

    # A same-byte substitution after the first rename must not be overwritten
    # or cleaned up, even if it leaves a visible split for manual recovery.
    r.overlap('-C ../linked update-ref HEAD HEAD~', 'after-rename reftable/tables.list',
              'rev-parse HEAD', pause_candidate=True, held=held, receipt=replace, success=(False, True))
    check(not r.errors and path.samefile(peer) and path.read_bytes() == peer.read_bytes(), (target, r.errors))
    check(saved.read_bytes() == old and listing.read_bytes() != old, target)
    check({p: p.read_bytes() for p in common.iterdir()} == before and r.oid('topic') == r.b, target)
    check(set(private.glob('*.ref')) == {private / n for n in listing.read_text().splitlines()}, target)


def verified_stack_peer(base, trace, algorithm, case, shared):
    r = Repo(base, FORI, trace, True, algorithm=algorithm)
    if FORI == r.upstream and case != 'clean':
        return  # Displaced guards and native install boundaries.
    r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION'] = 'false'
    r.git('worktree add -qb topic ../linked')
    common = r.dot / 'reftable'
    private = r.dot / 'worktrees/linked/reftable'
    source, destination = (common, private) if shared else (private, common)
    listing, guard = source / 'tables.list', source / 'tables.list.lock'
    verify, create = ('refs/heads/check', 'refs/bisect/new') if shared else ('refs/bisect/check', 'refs/heads/new')
    if case == 'same-stack':
        create = verify.replace('/check', '/new')
    command = '-C ../linked update-ref --stdin'
    data = f'start\nverify {verify}\ncreate {create} HEAD\nprepare\ncommit\n'.encode()
    hook = r.dot / 'hooks/reference-transaction'
    hook.parent.mkdir(exist_ok=True)
    hook.write_bytes(b'#!/bin/sh\nset -e\ncat >/dev/null\necho "$1" >>phases\n'
                     b'if test "$1" = prepared && test -n "$REPLACE_LIST"; then mv "$PEER" "$REPLACE_LIST"; fi\n')
    hook.chmod(0o755)

    def image(directory):
        return {p.name: (p.stat().st_ino, p.read_bytes()) for p in directory.iterdir() if p != guard}

    before = image(destination)
    expected = image(source)
    peer = base / 'peer'

    def copy_peer(path):
        stamp = path.stat()
        peer.write_bytes(path.read_bytes())
        os.utime(peer, ns=(stamp.st_atime_ns, stamp.st_mtime_ns))
        expected[path.name] = (peer.stat().st_ino, peer.read_bytes())

    if case in ('staged', 'member', 'same-stack'):
        def move():
            if case != 'staged':
                member = source / listing.read_text().splitlines()[0]
                copy_peer(member)
                peer.replace(member)
                return
            # The verified stack is unlocked only for the controlled peer.
            guard.rename(peer)
            try:
                r.git(f'-C ../linked -c core.hooksPath=/dev/null update-ref -m peer {verify} HEAD^')
                expected.update(image(source))
            finally:
                peer.rename(guard)

        status = r.overlap(command, 'after-link ref', 'rev-parse HEAD', pause_candidate=True, stdin=data,
                           held=(str(guard.relative_to(r.dot)),), receipt=move, success=(False, True))
        check(status == (128, 0) and not r.errors, (status, r.errors, r.gated_stderr))
        if case == 'staged':
            check(r.git(f'-C ../linked rev-parse {verify}') == r.a.encode(), verify)
    else:
        if case == 'prepared':
            copy_peer(listing)
            r.env.update(PEER=str(peer), REPLACE_LIST=str(listing))
        result = r.run(command, data=data, exe=FORI)
        if case == 'prepared':
            check(result.returncode == 128 and result.stdout == b'start: ok\n', result)
        else:
            check(result.returncode == 0 and result.stdout == b'start: ok\nprepare: ok\ncommit: ok\n', result)
            check(r.git(f'-C ../linked rev-parse {create}') == r.b.encode(), create)
    phases = (base / 'linked/phases').read_bytes().splitlines()
    end = {'clean': [b'committed'], 'prepared': [b'aborted']}.get(case, [])
    check(phases == [b'preparing', b'prepared'] + end, (case, shared, phases))
    check(image(source) == expected and not guard.exists(), (case, shared))
    if case != 'clean':
        check(image(destination) == before, (case, shared, image(destination).keys()))
    r.git('fsck --full --strict')


def paired_recovery(base, trace, algorithm, branch_first):
    import io_errors
    from linked_sites import COMMON, PRIVATE
    from overlap import argv

    r = Repo(base, FORI, trace, True, algorithm=algorithm)
    if FORI == r.upstream:
        return  # Only the native paired writer saves a recovery manifest.
    r.git('worktree add -q -b linked ../linked main')
    linked = '-C ../linked '
    target = 'refs/heads/linked' if branch_first else 'HEAD'
    first, second = (COMMON, PRIVATE) if branch_first else (PRIVATE, COMMON)
    old = [r.git(linked + 'reflog --format=%H:%gs ' + ref) for ref in ('HEAD', 'refs/heads/linked')]
    original = io_errors.physical_tree(base)
    command = linked + 'update-ref -m inspected ' + target + ' HEAD~'
    result, _ = io_errors.paired_rename(trace, r.root, argv(FORI, command), r.env,
                                        ('rename', 1, first + 'tables.list'), ('rename', 2, second + 'tables.list'))
    check(result.returncode == 128 and not result.stdout, result)
    split = io_errors.physical_tree(base)
    member, = io_errors.linked_prefix(r, original, Path(first), Path(second), 'split', current=split)
    paths = (r.root / first / 'tables.list.prev', r.root / first / 'tables.list',
             r.root / second / 'tables.list', member)
    io_errors.linked_receipts(result.stderr, paths)
    # This is still a split, not a successful rollback. Even unrelated single-stack
    # writers can destroy the saved generation through automatic compaction.
    prefix = '' if branch_first else linked
    fresh = 'refs/heads/new' if branch_first else 'refs/bisect/new'
    for action in ('pack-refs --all', 'refs optimize', 'update-ref ' + fresh + ' HEAD',
                   'reflog expire --expire=all ' + target, 'reflog drop ' + target,
                   f'reflog write {target} {r.a} {r.b} blocked'):
        p = r.run(prefix + action, exe=FORI)
        check(p.returncode == 128 and not p.stdout and b'check linked stack recovery' in p.stderr, (action, p))
        check(io_errors.physical_tree(base) == split, ('changed recovery input', action))
    check(r.run(linked + 'rev-parse HEAD', exe=FORI).stdout.strip() ==
          (r.a if branch_first else r.b).encode(), target)
    io_errors.offline_linked_copy(r, original, split, paths, old)


def recovery_during_publication(base, trace, algorithm, case):
    r = Repo(base, FORI, trace, True, algorithm=algorithm)
    if FORI == r.upstream:
        return
    r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION'] = 'false'
    r.git('branch topic')
    directory = r.dot / 'reftable'
    listing = directory / 'tables.list'
    saved = directory / 'tables.list.prev'
    before = {p: (p.stat().st_ino, p.read_bytes()) for p in directory.iterdir()}
    check(len(before) >= 3, case)
    command = {'append': 'update-ref refs/heads/topic HEAD~', 'expire': 'reflog expire --expire=all topic',
               'relock': 'pack-refs --all', 'compact': 'pack-refs --all'}[case]
    gate = 'after-unlink tables.list.lock' if case == 'relock' else 'after-link ref'

    def save():
        saved.write_bytes(listing.read_bytes())
        before[saved] = (saved.stat().st_ino, saved.read_bytes())

    status = r.overlap(command, gate, 'rev-parse HEAD', pause_candidate=True, receipt=save, success=(False, True))
    check(status == (128, 0) and not r.errors and b'check linked stack recovery' in r.gated_stderr,
          (case, status, r.errors, r.gated_stderr))
    check({p: (p.stat().st_ino, p.read_bytes()) for p in directory.iterdir()} == before, case)
    saved.unlink()
    r.run(command, exe=FORI).check_returncode()
    writers.check_locks(r)
    writers.check_listed_tables(r)
    r.git('fsck --full --strict')


def paired_cleanup(base, trace, automatic=False):
    r = Repo(base, FORI, trace, True)
    if automatic and FORI == r.upstream:
        return
    r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION'] = 'false'
    r.git('worktree add -qb topic ../linked')
    if automatic:
        del r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION']
        r.git('config reftable.geometricFactor 255')
    directory = r.dot / 'worktrees/linked/reftable'
    saved = directory / 'tables.list.prev'
    old = (directory / 'tables.list').read_bytes()
    lists = [d / 'tables.list' for d in (directory, r.dot / 'reftable')]
    originals = {p: p.read_bytes() for p in lists}
    members = {p: (p.stat().st_ino, p.read_bytes()) for d in lists for p in d.parent.glob('*.ref')}
    hook = r.dot / 'hooks/reference-transaction'
    hook.parent.mkdir(exist_ok=True)
    hook.write_bytes(b'#!/bin/sh\necho "$1" >>trace\ncat >/dev/null\n')
    hook.chmod(0o755)
    events, hit = base / 'events', base / 'hit'
    events.touch()
    with patch.dict(r.env, trace, OV_IO_LOG=str(events), OV_IO_OP='unlink', OV_IO_UNLINK='1', OV_IO_NTH='1',
                    OV_IO_LEAF=str(saved), OV_IO_ERR=str(errno.EIO), OV_IO_HIT=str(hit)):
        p = r.run('-C ../linked update-ref HEAD HEAD~', exe=FORI)
    check(hit.is_dir() and p.returncode == 128 and os.fsencode(saved) in p.stderr, p)
    check(b'do not repeat' in p.stderr and saved.read_bytes() == old and r.oid('topic') == r.a, p)
    for path, before in originals.items():
        after = path.read_bytes()
        check(after.startswith(before) and len(after.splitlines()) == len(before.splitlines()) + 1, path)
    for path, generation in members.items():
        check((path.stat().st_ino, path.read_bytes()) == generation, path)
    check((base / 'linked/trace').read_bytes() == b'preparing\nprepared\n', p)
    for ref in ('HEAD', 'refs/heads/topic'):
        check(r.git(f'-C ../linked rev-parse {ref}@{{0}}') == r.a.encode(), ref)
        check(r.git(f'-C ../linked rev-parse {ref}@{{1}}') == r.b.encode(), ref)
    check(not list(r.dot.rglob('*.lock')), 'left list lock')
    saved.unlink()
    r.git('fsck --full --strict')


def late_operation(base, trace, algorithm, writer):
    # Find the final AUTO_MERGE transaction in a clean run of each client.
    # Fault fresh fixtures, never rerun a command on the published repository.
    import io_errors
    from overlap import GIT, argv
    merge = writer.startswith('merge-')
    for client, exe in [('git', GIT), ('candidate', FORI)]:
        site = None
        trials = ['clean', 'late']
        if exe != GIT and writer == 'merge-driver':
            trials.extend(['peer-file', 'peer-index'])
        if exe != GIT and merge:
            trials.append('full')
        for trial in trials:
            r = Repo(base / client / trial, exe, trace, True, algorithm=algorithm)
            cmd, data = writers.prepare(r, writer)
            if merge or writer == 'pull':
                for path in ('one', 'two'):
                    os.utime(r.root / path, (1000000000,) * 2)
                r.git('update-index --refresh')
            r.git('branch keep-tip')
            before = r.git('ls-files -s')
            hook = r.dot / 'hooks/reference-transaction'
            hook.parent.mkdir(exist_ok=True)
            hook.write_bytes(b'#!/bin/sh\nset -e\nwhile read old new ref; do\n'
                             b'  test "$ref" = AUTO_MERGE || continue\n  echo "$1" >>../phases\n'
                             b'  if test "$1" = prepared && test -n "$SWAP"; then\n'
                             b'    unset OV_IO_LOG\n    cp -p "$SWAP" ../peer\n    rm "$SWAP"\n'
                             b'    ln ../peer "$SWAP"\n  fi\ndone\n')
            if trial.startswith('peer-'):
                r.env['SWAP'] = 'two' if trial == 'peer-file' else '.git/index'
            hook.chmod(0o755)
            if trial == 'full':
                site = (*reset_fault, errno.ENOSPC)
            result, events = io_errors.run(trace, r.base, r.root, argv(exe, cmd), r.env, data, site, writer,
                                           full=trial == 'full')
            phases = (r.base / 'phases').read_bytes().splitlines()
            if site is None:
                result.check_returncode()
                check(phases == [b'preparing', b'prepared', b'committed'], (writer, phases))
                clean = r.snapshot()
                check(not r.errors, r.errors)
                key = ('rename', '.git/reftable/tables.list') if merge else ('close', '.git/reftable/tables.list.lock')
                event = next(e for e in reversed(events) if e[::2] == key)
                site = (*event, errno.EIO)
                if exe != GIT and merge:
                    reset_fault = next(e for e in reversed(events) if e[::2] == ('write', '.git/reftable/tables.list.lock'))
                continue
            if merge:
                status = 128 if trial in ('peer-index', 'full') else 2
                if trial == 'full':
                    check(events[-1][::2] == ('write', '.git/index.lock'), events)
                check(result.returncode == status and phases == [b'preparing', b'prepared'], (site, result, phases))
                check(r.git('ls-files -s') == before and r.oid('ORIG_HEAD') == r.oid('HEAD'), site)
                check(not any((r.dot / name).exists() for name in ('MERGE_HEAD', 'MERGE_MODE', 'MERGE_MSG')), site)
                if trial.startswith('peer-'):
                    check((r.root / r.env['SWAP']).samefile(r.base / 'peer'), trial)
                    check((r.root / 'two').read_bytes() == b'resolved\n', trial)
                elif writer == 'merge-pending':
                    # Candidate rollback also removes the file that this merge added; its bytes stay in AUTO_MERGE.
                    added = r.root / 'three'
                    check(not added.exists() if exe != GIT and trial == 'late' else added.read_bytes() == b'three\n', site)
                    check(r.oid('AUTO_MERGE:three') == r.oid('side:three'), site)
                else:
                    # A failed reset must not truncate the checked-out driver output.
                    expected = b'resolved\n' if trial == 'full' else b'main\n'
                    check((r.root / 'two').read_bytes() == expected and r.git('show AUTO_MERGE:two') == b'resolved', site)
                if exe != GIT:
                    check(result.stderr.count(b'do not repeat the update') == 1, result)
            else:
                check(result.returncode == 0 and phases == [b'preparing', b'prepared', b'committed'], (site, result, phases))
                check(r.snapshot() == clean and not r.errors, (site, r.errors))
                if exe != GIT:
                    check(b'AUTO_MERGE was already absent: cannot close' in result.stderr, result)
            writers.check_listed_tables(r)
            writers.check_locks(r)
            r.git('fsck --full --strict')


def verify_guard_hooks(base, trace, algorithm):
    # A no-op deletion (including commit's AUTO_MERGE cleanup) or verification
    # finishes without publishing a table. Keep the native close error visible.
    r = Repo(base, FORI, trace, True, algorithm=algorithm)
    r.git('worktree add -qb topic ../linked')
    common = r.dot / 'reftable'
    private = r.dot / 'worktrees/linked/reftable'
    hook = r.dot / 'hooks/reference-transaction'
    hook.parent.mkdir(exist_ok=True)
    hook.write_bytes(b'#!/bin/sh\necho "$1" >>trace\ncat >>trace\n')
    hook.chmod(0o755)
    zero = '0' * len(r.b)

    def image():
        return {p: (p.stat().st_ino, p.read_bytes()) for d in (common, private) for p in d.iterdir()}

    def inject(exe, command, data, lock):
        events, hit = base / 'events', base / 'hit'
        events.write_bytes(b'')
        with patch.dict(r.env, trace, OV_IO_LOG=str(events), OV_IO_OP='close', OV_IO_LEAF=str(lock),
                        OV_IO_NTH='1', OV_IO_ERR=str(errno.EIO), OV_IO_HIT=str(hit)):
            result = r.run(command, data=data, exe=exe)
        check(hit.is_dir() and not result.stdout and image() == original, (command, result))
        hit.rmdir()
        if exe != r.upstream:
            check(b'cannot close' in result.stderr and b'published' not in result.stderr, result)
        return result

    original = image()
    for command, data, row, status in (
            ('update-ref --no-deref -d AUTO_MERGE', b'', f'{zero} {zero} AUTO_MERGE\n', 1),
            ('update-ref --stdin', f'verify refs/heads/main {r.b}\n'.encode(), f'{r.b} {zero} refs/heads/main\n', 128)):
        for exe in (r.upstream, FORI):
            result = inject(exe, command, data, common / 'tables.list.lock')
            check(result.returncode == (0 if exe == r.upstream else status), result)
            record = r.root / 'trace'
            expected = ''.join(phase + '\n' + row for phase in ('preparing', 'prepared', 'committed'))
            check(record.read_bytes() == expected.encode(), (command, record.read_bytes()))
            record.unlink()
    if FORI != r.upstream:
        # Even a staged write on the other stack must not commit on guard failure.
        edits = [b'create refs/heads/new HEAD\n', b'verify refs/bisect/absent\n']
        for order in (edits, edits[::-1]):
            result = inject(FORI, '-C ../linked update-ref --stdin', b''.join(order), private / 'tables.list.lock')
            record = base / 'linked/trace'
            phases = [line for line in record.read_bytes().splitlines() if b' ' not in line]
            check(result.returncode == 128 and phases == [b'preparing', b'prepared'], (result, phases))
            record.unlink()
    r.git('fsck --full --strict')


def compaction_hooks(base, trace, algorithm):
    # A visible append is not enough for Git to run the committed hook.
    seed = Repo(base / 'seed', FORI, trace, True, algorithm=algorithm)
    seed.git('pack-refs --all')
    seed.git('config reftable.geometricFactor 255')
    hook = seed.dot / 'hooks/reference-transaction'
    hook.parent.mkdir(exist_ok=True)
    hook.write_bytes(b'#!/bin/sh\necho "$1" >>trace\ncat >>trace\n')
    hook.chmod(0o755)
    command = f'update-ref -m moved HEAD {seed.a} {seed.b}'
    original = (seed.dot / 'reftable/tables.list').read_bytes()
    old, = original.decode().splitlines()
    row = f'{seed.b} {seed.a} '.encode()
    resolved = row + b'refs/heads/main\n'
    prepared = b'preparing\n' + row + b'HEAD\nprepared\n' + resolved
    success = prepared + b'committed\n' + resolved
    warning = f'warning: HEAD was updated to {seed.a} (previously {seed.b}); do not retry'.encode()

    def image(r):
        directory = r.dot / 'reftable'
        names = (directory / 'tables.list').read_text().splitlines()
        check(set(directory.iterdir()) == {directory / name for name in ['tables.list', *names]}, names)
        return [(name.rsplit('-', 1)[0], (directory / name).read_bytes()) for name in names]

    def receipt(r):
        logs = [r.git('reflog show --format=%H:%gs ' + name) for name in ('HEAD', 'refs/heads/main')]
        state = r.snapshot()
        check(not r.errors, r.errors)
        return state, logs

    def inject(r, exe, op, leaf, nth):
        hit, events = r.base / 'hit', r.base / 'events'
        events.touch()
        with patch.dict(r.env, trace, OV_IO_LOG=str(events), OV_IO_OP=op, OV_IO_LEAF=str(r.dot / 'reftable' / leaf),
                        OV_IO_NTH=str(nth), OV_IO_ERR=str(errno.EIO), OV_IO_HIT=str(hit)):
            result = r.run(command, exe=exe)
        check(hit.is_dir() and result.returncode == 128 and not result.stdout, (op, nth, result))
        return result

    before, initial = image(seed), receipt(seed)
    expected = None
    for client, exe in [('git', seed.upstream), ('candidate', FORI)]:
        for case in ('clean', 'append', 'busy', 'early', 'merge-close', 'late'):
            r = Repo(base / client / case, exe, trace, True, seed=seed)
            listing = r.dot / 'reftable/tables.list'
            if case == 'append':
                r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION'] = 'false'
            if case == 'busy':
                lock = listing.with_name(old + '.lock')
                lock.write_bytes(b'peer')
                inode = lock.stat().st_ino
            failure = case in ('early', 'merge-close', 'late')
            if case == 'merge-close':
                result = inject(r, exe, 'close', 'tables.list.lock', 2)
            elif failure:
                result = inject(r, exe, 'rename', 'tables.list', 1 if case == 'early' else 2)
            else:
                result = r.run(command, exe=exe)
                result.check_returncode()
            if case == 'busy':
                check(lock.stat().st_ino == inode and lock.read_bytes() == b'peer', result)
                lock.unlink()
            hooks = (r.root / 'trace').read_bytes()
            check(hooks == (prepared if failure else success), (client, case, hooks))
            if exe != seed.upstream:
                lines = result.stderr.splitlines()
                check([s for s in lines if s.startswith(b'warning: HEAD was updated')] ==
                      ([warning] if case in ('merge-close', 'late') else []), (case, lines))
            if case == 'early':
                check(listing.read_bytes() == original and image(r) == before and receipt(r) == initial, client)
                continue
            if expected is None:
                expected = receipt(r)
            check(r.oid() == seed.a and receipt(r) == expected, (client, case))
            if case == 'clean':
                compacted = image(r)
                check(len(compacted) == 1, compacted)
            elif case == 'append':
                appended = image(r)
                check(len(appended) == 2 and appended[:1] == before, appended)
            else:
                check(image(r) == appended and listing.read_bytes().startswith(original), (client, case))
                r.run('pack-refs --auto', exe=exe).check_returncode()
                check(image(r) == compacted and receipt(r) == expected, (client, case))
                check((r.root / 'trace').read_bytes() == hooks, (client, case, 'maintenance ran hooks'))

    # Same second list close, but no merge selected. Git takes no extra guard here.
    seed.git('config reftable.geometricFactor 2')
    rows = ''.join(f'create refs/heads/older-{i} {seed.b}\n' for i in range(16))
    seed.git('-c core.hooksPath=/dev/null update-ref --stdin', rows.encode())
    seed.git('pack-refs --all')
    idle = Repo(base / 'idle', FORI, trace, True, seed=seed)
    idle.run(command, exe=FORI).check_returncode()
    expected = receipt(idle)
    check(len(image(idle)) == 2 and (idle.root / 'trace').read_bytes() == success, 'idle finish')
    oracle = Repo(base / 'idle-git', seed.upstream, trace, True, seed=seed)
    oracle.git(command)
    check(len(image(oracle)) == 2 and receipt(oracle) == expected, 'idle Git state')
    check((oracle.root / 'trace').read_bytes() == success, 'idle Git hooks')
    if FORI != seed.upstream:
        failed = Repo(base / 'idle-close', FORI, trace, True, seed=seed)
        result = inject(failed, FORI, 'close', 'tables.list.lock', 2)
        check(result.stderr.splitlines().count(warning) == 1, result)
        check(image(failed) == image(idle) and receipt(failed) == expected, 'idle close state')
        check((failed.root / 'trace').read_bytes() == success, 'idle close lost committed hook')


def late_compaction(base, trace, algorithm):
    warning = b'warning: reference transaction was published; automatic reftable compaction failed; do not repeat the update'
    seed = Repo(base / 'seed', FORI, trace, True, algorithm=algorithm)
    seed.git('config branch.main.description saved')
    seed.git('config reftable.geometricFactor 255')
    (seed.root / 'trace').touch()
    hook = seed.dot / 'hooks/reference-transaction'
    hook.parent.mkdir(exist_ok=True)
    hook.write_bytes(b'#!/bin/sh\necho "$1" >>trace\ncat >>trace\n')
    hook.chmod(0o755)

    def members(r):
        directory = r.dot / 'reftable'
        listed = (directory / 'tables.list').read_text().splitlines()
        check(set(p.name for p in directory.iterdir()) == {'tables.list', *listed}, listed)
        return [(directory / name).read_bytes() for name in listed]

    def receipt(r):
        state = r.snapshot()
        check(not r.errors and not list(r.dot.rglob('*.lock')), r.errors)
        return state, r.git('reflog show --format=%H:%gs HEAD'), (r.dot / 'config').read_bytes()

    def inject(r, command, op, nth, error):
        leaf = 'tables.list' if op == 'rename' else 'tmp_fori_*'
        events, hit = r.base / 'events', r.base / 'hit'
        events.write_bytes(b'')
        with patch.dict(r.env, trace, OV_IO_LOG=str(events), OV_IO_OP=op, OV_IO_NTH=str(nth),
                        OV_IO_LEAF=str(r.dot / 'reftable' / leaf), OV_IO_ERR=str(error), OV_IO_HIT=str(hit)):
            result = r.run(command, exe=FORI)
        check(hit.is_dir() and result.returncode == 128 and os.strerror(error).encode() in result.stderr,
              (command, op, nth, result))
        hit.rmdir()
        return result.stderr

    for label, command in (('move', 'branch -m main moved'), ('copy', 'branch -c main copied'),
                           ('update', 'update-ref -m changed refs/heads/main HEAD~'),
                           ('expire', 'reflog expire --expire=all refs/heads/main')):
        clean = Repo(base / label / 'clean', FORI, trace, True, seed=seed)
        clean.run(command, exe=FORI).check_returncode()
        expected, compacted = receipt(clean), members(clean)
        check(len(compacted) == 1, label)
        hooks = (clean.root / 'trace').read_bytes()
        # Relocation itself and expiry do not run transaction hooks; the HEAD move does.
        check(hooks.count(b'committed\n') == int(label in ('move', 'update')), label)

        # Fail the first manifest rename: the update did not happen.
        early = Repo(base / label / 'early', FORI, trace, True, seed=seed)
        original = receipt(early), members(early)
        err = inject(early, command, 'rename', 1, errno.EIO)
        check(warning not in err and original == (receipt(early), members(early)), label)
        check(b'committed\n' not in (early.root / 'trace').read_bytes(), label)

        if label == 'move':
            blocked = Repo(base / label / 'blocked', FORI, trace, True, seed=seed)
            blocked.git('config core.configLockTimeout 0')
            config = (blocked.dot / 'config').read_bytes()
            lock = blocked.dot / 'config.lock'
            lock.write_bytes(b'peer')
            inode = lock.stat().st_ino
            err = inject(blocked, command, 'rename', 2, errno.EIO)
            check(warning in err and b'config' in err and b'is not updated' not in err, err)
            check(lock.stat().st_ino == inode and lock.read_bytes() == b'peer', err)
            check((blocked.dot / 'config').read_bytes() == config, err)
            check(blocked.git('symbolic-ref HEAD') == b'refs/heads/moved' and blocked.oid() == blocked.b, err)
            lock.unlink()
            blocked.git('fsck --full --strict')

        # The second manifest is maintenance. A rename also updates HEAD separately.
        for nth in ((2, 4) if label == 'move' else (2,)):
            for op, error in (('write', errno.ENOSPC), ('rename', errno.EIO)):
                r = Repo(base / label / f'{nth}-{op}', FORI, trace, True, seed=seed)
                err = inject(r, command, op, nth, error)
                check(err.splitlines().count(warning) == 1 and b'pack-refs --auto' in err, err)
                check(b'is not updated' not in err, err)
                head = [s for s in err.splitlines() if s.startswith(b'warning: HEAD was updated')]
                check(head == ([b'warning: HEAD was updated to refs/heads/moved; do not retry'] if nth == 4 else []), err)
                # A failed HEAD finish omits committed. A separate successful HEAD
                # move after a failed branch compaction still runs all its hooks.
                expected_hooks = hooks.partition(b'committed\n')[0] if label == 'update' or nth == 4 else hooks
                check(receipt(r) == expected and (r.root / 'trace').read_bytes() == expected_hooks, (command, nth))
                before = members(r)
                if label != 'move' or nth == 4:
                    check(len(before) == 2, (label, nth))
                    # A manual failure is not another committed reference transaction.
                    err = inject(r, 'pack-refs --auto', 'rename', 1, errno.EIO)
                    check(warning not in err and members(r) == before and receipt(r) == expected, err)
                r.run('pack-refs --auto', exe=FORI).check_returncode()
                check(members(r) == compacted and receipt(r) == expected, (command, nth))
                check((r.root / 'trace').read_bytes() == expected_hooks, 'maintenance repeated the transaction')


def late_compaction_peer(base, trace, algorithm):
    for change in ('reborn', 'switched', 'moved'):
        # The Git peer appends while the original writer is between publication and compaction.
        r = Repo(base / change, FORI, dict(trace, GIT_TEST_REFTABLE_AUTOCOMPACTION='true'),
                 True, algorithm=algorithm)
        r.git('config branch.main.description saved')
        r.git('config reftable.geometricFactor 255')
        r.git('branch other HEAD~')
        r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION'] = 'false'
        peer = {'reborn': f'update-ref refs/heads/main {r.a}',
                'switched': 'symbolic-ref HEAD refs/heads/other',
                'moved': f'update-ref refs/heads/moved {r.a}'}[change]
        events, hit = r.base / 'events', r.base / 'fault'
        events.touch()
        directory = r.dot / 'reftable'
        saved = []

        def state():
            return r.snapshot(), (r.dot / 'config').read_bytes()

        def save():
            if change == 'moved':
                r.git('symbolic-ref HEAD refs/heads/other')
            saved.append((state(), {p.name: p.read_bytes() for p in directory.iterdir()}))

        with patch.dict(r.env, OV_IO_LOG=str(events), OV_IO_OP='rename', OV_IO_NTH='2',
                        OV_IO_LEAF=str(directory / 'tables.list'), OV_IO_ERR=str(errno.EIO), OV_IO_HIT=str(hit)):
            status = r.overlap('branch -m main moved', 'after-rename reftable/tables.list', peer,
                               pause_candidate=True, success=(False, True), receipt=save)
        check(status == (128, 0) and hit.is_dir() and not r.errors, (change, status, r.errors))
        check(saved == [(state(), {p.name: p.read_bytes() for p in directory.iterdir()})], change)
        r.run('pack-refs --auto', exe=FORI).check_returncode()
        check(state() == saved[0][0] and not r.errors and not list(r.dot.rglob('*.lock')), (change, r.errors))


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
    for op, leaf, error in (('write', 'tables.list.lock', errno.ENOSPC), ('rename', 'tables.list', errno.EIO),
                            ('unlink', 'tmp_fori_*', errno.EIO)):
        events, hit = base / f'{op}-events', base / f'{op}-hit'
        events.touch()
        with patch.dict(r.env, trace, OV_IO_LOG=str(events), OV_IO_OP=op, OV_IO_UNLINK='1',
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


def partial_link(base, trace, target):
    r = Repo(base, FORI, trace, True)
    directory = r.dot / 'reftable'
    listing = directory / 'tables.list'
    original = listing.read_bytes()
    before = set(directory.glob('*.ref'))
    peer = base / 'peer'
    events, hit = base / 'events', base / 'injected'
    events.touch()
    r.env.update(OV_IO_LOG=str(events), OV_IO_UNLINK='1', OV_IO_OP='unlink',
                 OV_IO_LEAF=str(directory / 'tmp_fori_*'), OV_IO_NTH='1',
                 OV_IO_ERR=str(errno.EIO), OV_IO_HIT=str(hit))

    def replace():
        table, = set(directory.glob('*.ref')) - before
        draft, = directory.glob('tmp_fori_*')
        check(draft.samefile(table), target)
        if target == 'adopt':
            listing.write_bytes(original + os.fsencode(table.name) + b'\n')
            return
        path = draft if target == 'draft' else table
        stat = path.stat()
        peer.write_bytes(path.read_bytes())
        os.utime(peer, ns=(stat.st_atime_ns, stat.st_mtime_ns))
        path.unlink()
        path.hardlink_to(peer)

    # Stop after link succeeds and unlink fails, but before the error reaches rollback.
    r.overlap('update-ref refs/heads/new HEAD', 'failed-unlink ', 'rev-parse HEAD', pause_candidate=True,
              held=('reftable/tables.list.lock',), receipt=replace, success=(False, True))
    check(hit.is_dir() and not r.errors and not list(directory.glob('*.lock')), (target, r.errors))
    remaining = set(directory.iterdir()) - before - {listing}
    path, = remaining
    if target == 'adopt':
        check(r.oid('new') == r.b and listing.read_bytes() == original + os.fsencode(path.name) + b'\n', target)
    else:
        check(path.samefile(peer) and listing.read_bytes() == original and not r.git('for-each-ref refs/heads/new'), target)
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
        if rollback:
            check(table.stat().st_nlink == 1 and not hit.exists(), (target, table))
            if target == 'clean-rollback':
                return
        path = lock if target == 'lock' else table
        stat = path.stat()
        peer.write_bytes(b'x' * stat.st_size)
        os.utime(peer, ns=(stat.st_atime_ns, stat.st_mtime_ns))
        path.unlink()
        path.hardlink_to(peer)

    # After link, the private draft still checks its destination. For rollback,
    # wait until the first staging name is gone so the second link can fail.
    rollback = target in ('rollback', 'clean-rollback')
    gate = 'after-unlink ' if rollback else 'after-link ref'
    events, hit = base / 'events', base / 'injected'
    events.touch()
    op, leaf, nth = ('link', '*.ref', '2') if rollback else ('rename', 'tables.list', '1')
    r.env.update(OV_IO_LOG=str(events), OV_IO_OP=op, OV_IO_LEAF=str(directory / leaf),
                 OV_IO_NTH=nth, OV_IO_ERR=str(errno.EIO), OV_IO_HIT=str(hit))
    command = 'update-ref refs/heads/new HEAD' if target == 'update' else 'stash drop'
    status = r.overlap(command, gate, 'show-ref --verify refs/heads/main',
                       pause_candidate=True, held=('reftable/tables.list.lock',), receipt=replace, success=(False, True))
    check(status == (128, 0) and not r.errors and listing.read_bytes() == original, (target, status, r.errors))
    check(hit.is_dir() == rollback, (target, r.gated_stderr))
    if target in ('update', 'table'):
        check(b'changed during link publication' in r.gated_stderr, (target, r.gated_stderr))
    check(not r.git('for-each-ref refs/heads/new'), target)
    if target == 'lock':
        check(lock.samefile(peer), target)
    elif target == 'clean-rollback':
        check(set(directory.iterdir()) == before | {listing}, target)
    else:
        table, = set(directory.glob('*.ref')) - before
        check(table.samefile(peer) and not list(directory.glob('*.lock')), table)
    check(r.oid('refs/stash') == tip and r.git('show stash:two') == b'saved', target)
    r.git('fsck --full --strict')


def writer_generation(base, trace, algorithm, operation, phase):
    r = Repo(base, FORI, trace, True, algorithm=algorithm)
    if FORI == r.upstream and phase != 'clean':
        return  # Native draft boundary and displaced-input refusals.
    r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION'] = 'false'
    r.git('branch topic')
    r.git('config branch.topic.description keep')
    directory = r.dot / 'reftable'
    listing = directory / 'tables.list'
    member = directory / listing.read_text().splitlines()[0]
    command, data = {
        'update': ('update-ref --stdin', f'start\nupdate refs/heads/topic {r.a} {r.b}\nprepare\ncommit\n'.encode()),
        'rename': ('branch -m topic moved', b''),
        'copy': ('branch -c topic moved', b''),
        'log': (f'reflog write refs/heads/topic {r.a} {r.b} receipt', b''),
    }[operation]
    hook = r.dot / 'hooks/reference-transaction'
    hook.parent.mkdir(exist_ok=True)
    hook.write_bytes(b'#!/bin/sh\nset -e\ncat >/dev/null\necho "$1" >>../phases\n'
                     b'if test "$1" = prepared && test -n "$REPLACE_LIST"; then mv ../peer "$REPLACE_LIST"; fi\n')
    hook.chmod(0o755)

    def image():
        return {p: (p.stat().st_ino, p.read_bytes()) for p in directory.iterdir()}

    expected = image()
    config = (r.dot / 'config').read_bytes()
    peer = base / 'peer'
    if phase != 'clean':
        path = listing if phase == 'prepared' else member
        stamp = path.stat()
        peer.write_bytes(path.read_bytes())
        os.utime(peer, ns=(stamp.st_atime_ns, stamp.st_mtime_ns))
        expected[path] = (peer.stat().st_ino, peer.read_bytes())
    if phase == 'staged':
        status = r.overlap(command, 'after-link ref', 'rev-parse HEAD', pause_candidate=True, stdin=data,
                           held=('reftable/tables.list.lock',), receipt=lambda: peer.replace(member), success=(False, True))
        check(status[0] != 0 and not r.errors, (status, r.errors, r.gated_stderr))
    else:
        if phase == 'prepared':
            r.env['REPLACE_LIST'] = str(listing)
        result = r.run(command, data=data, exe=FORI)
        if phase == 'prepared':
            check(result.returncode == 128 and result.stdout == (b'start: ok\n' if data else b''), result)
        else:
            result.check_returncode()
            if operation in ('rename', 'copy'):
                check(r.oid('moved') == r.b and r.git('config branch.moved.description') == b'keep', operation)
                check(bool(r.git('for-each-ref refs/heads/topic')) == (operation == 'copy'), operation)
            elif operation == 'log':
                check(r.git('reflog show -1 --format=%gs topic') == b'receipt', operation)
            else:
                check(r.oid('topic') == r.a and result.stdout == b'start: ok\nprepare: ok\ncommit: ok\n', result)
    if phase != 'clean':
        check(image() == expected and (r.dot / 'config').read_bytes() == config, (operation, phase))
        check(r.oid('topic') == r.b and not r.git('for-each-ref refs/heads/moved'), operation)
    if operation in ('update', 'log'):
        end = {'clean': [b'committed'], 'prepared': [b'aborted'], 'staged': []}[phase]
        check((base / 'phases').read_bytes().splitlines() == [b'preparing', b'prepared'] + end, (operation, phase))
    writers.check_locks(r)
    writers.check_listed_tables(r)
    r.git('fsck --full --strict')


def direct_writer_generation(base, trace, algorithm, operation, replace):
    r = Repo(base, FORI, trace, True, algorithm=algorithm)
    if FORI == r.upstream and replace:
        return  # Only the native writer stages a pair under one manifest.
    r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION'] = 'false'
    if operation == 'rewrite':
        command, data = writers.prepare(r, 'filter-branch')
        old = r.oid('topic')
    elif operation == 'stash':
        (r.root / 'two').write_bytes(b'saved\n')
        r.git('stash push -qm saved')
        command, data = 'stash drop', b''
        old = r.oid('refs/stash')
    else:
        r.git('branch topic')
        command = {'expire': 'reflog expire --expire=all refs/heads/topic',
                   'drop': 'reflog drop refs/heads/topic'}[operation]
        data = b''
        old = r.oid('topic')
        check(r.git('reflog show topic'), operation)
    directory = r.dot / 'reftable'
    listing = directory / 'tables.list'
    before = listing.read_text().splitlines()
    paired = operation in ('rewrite', 'stash')
    if replace:
        path = listing if replace == 'list' else directory / before[-1]
        peer = base / 'peer'
        stamp = path.stat()
        peer.write_bytes(path.read_bytes())
        os.utime(peer, ns=(stamp.st_atime_ns, stamp.st_mtime_ns))

        def image():
            return {p: (p.stat().st_ino, p.read_bytes()) for p in directory.iterdir()}

        expected = image()
        expected[path] = (peer.stat().st_ino, peer.read_bytes())
        check(expected[path][0] != stamp.st_ino and peer.stat().st_mtime_ns == stamp.st_mtime_ns, replace)
        status = r.overlap(command, 'after-link ref', 'rev-parse HEAD', pause_candidate=True, stdin=data,
                           held=('reftable/tables.list.lock',), receipt=lambda: peer.replace(path), success=(False, True))
        check(status[0] != 0 and not r.errors, (operation, replace, status, r.errors, r.gated_stderr))
        check(image() == expected, (operation, replace, image().keys(), expected.keys()))
        check(r.oid('refs/stash' if operation == 'stash' else 'topic') == old, operation)
        writers.check_locks(r)
        writers.check_listed_tables(r)
        r.git('fsck --full --strict')

    # A new command must reload the peer's stack and publish exactly once.
    r.run(command, data=data, exe=FORI).check_returncode()
    after = listing.read_text().splitlines()
    check(after[:len(before)] == before and len(after) == len(before) + (2 if paired else 1), (before, after))
    if operation == 'rewrite':
        check(r.oid('topic') == r.b and r.oid('refs/original/refs/heads/topic') == old, operation)
    elif operation == 'stash':
        check(r.run('show-ref --verify --quiet refs/stash').returncode == 1 and not r.git('stash list'), operation)
    else:
        check(r.oid('topic') == old and not r.git('reflog show topic'), operation)
        check(r.run('reflog exists refs/heads/topic').returncode == int(operation == 'drop'), operation)
    writers.check_locks(r)
    writers.check_listed_tables(r)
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
    actual = {p.name for p in directory.glob('*.ref')}
    listed = set(listing.read_text().splitlines())
    check(actual == listed, (command, actual - listed, listed - actual, r.gated_stderr))
    check(not list(directory.glob('*.lock')), command)
    r.git('fsck --full --strict')


def grown_stack(base, trace, algorithm, adopt, replacement=None):
    r = Repo(base, FORI, trace, True, algorithm=algorithm)
    r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION'] = 'false'
    r.git('branch topic')
    directory = r.dot / 'reftable'
    listing = directory / 'tables.list'
    lock = directory / 'tables.list.lock'
    original = listing.read_bytes()
    before = set(directory.glob('*.ref'))
    expected = {}
    foreign = base / 'foreign'
    retained = {}

    def image():
        return {p.name: (p.stat().st_ino, p.read_bytes()) for p in directory.iterdir()
                if p == listing or p.suffix == '.ref'}

    def append():
        # Let Git append multiple updates, optionally on top of the new compacted
        # table. Neither a longer list nor the old input locks prove adoption.
        draft, = set(directory.glob('*.ref')) - before
        if replacement == 'early-table':
            staging, = directory.glob('tmp_fori_*')
            check(staging.samefile(draft) and draft.stat().st_nlink == 2, draft)
            retained[staging] = staging.stat().st_ino, staging.read_bytes()
        elif replacement == 'table':
            check(draft.stat().st_nlink == 1 and not list(directory.glob('tmp_fori_*')), draft)
        saved = base / 'guard'
        owner = lock.stat().st_ino
        lock.rename(saved)
        try:
            if adopt:
                peer = base / 'list'
                peer.write_bytes(os.fsencode(draft.name) + b'\n')
                peer.replace(listing)
            for tip in (r.a, r.b, r.a):
                r.git('update-ref -m peer refs/heads/peer ' + tip)
            check(listing.stat().st_size > len(original), listing.read_bytes())
            check((draft.name in listing.read_text().splitlines()) == adopt, draft)
            # Matching bytes and timestamps cannot authorize removing a peer's
            # table or cleaning up under a replaced guard.
            if replacement:
                path = saved if replacement == 'lock' else draft
                stamp = path.stat()
                foreign.write_bytes(path.read_bytes())
                os.utime(foreign, ns=(stamp.st_atime_ns, stamp.st_mtime_ns))
                path.unlink()
                path.hardlink_to(foreign)
            expected.update(image())
            if not adopt and not replacement:
                del expected[draft.name]
        finally:
            saved.rename(lock)

        if replacement != 'lock':
            check(lock.stat().st_ino == owner, replacement)

    # Compaction drops the initial list lock before staging. Only the next
    # unlink, with a new list lock and a single-link table, reaches rollback.
    late = replacement == 'table'
    gate = 'after-unlink tables.list.lock' if late else 'after-link ref'
    status = r.overlap('pack-refs --all', gate, 'rev-parse HEAD', pause_candidate=True,
                       held=() if late else ('reftable/tables.list.lock',), success=(False, True),
                       receipt=None if late else append, next_gate=('', append) if late else None)
    check(status == (128, 0) and not r.errors, (status, r.errors))
    check(image() == expected, (adopt, replacement, r.gated_stderr))
    if replacement == 'lock':
        check(lock.samefile(foreign) and b'rollback failed' in r.gated_stderr, r.gated_stderr)
        lock.unlink()  # Release only the test peer's guard.
    else:
        check(b'rollback failed' not in r.gated_stderr, r.gated_stderr)
    if replacement in ('early-table', 'table'):
        check(any(p.samefile(foreign) for p in directory.glob('*.ref')), replacement)
        check((b'changed during link publication' in r.gated_stderr) == (not late), r.gated_stderr)
        check((b'leaving unpublished table' in r.gated_stderr) == late, r.gated_stderr)
    for path, stamp in retained.items():
        check(path.stat().st_nlink == 1 and (path.stat().st_ino, path.read_bytes()) == stamp, path)
    check(set(directory.iterdir()) == {directory / name for name in expected} | set(retained), replacement)
    check(r.oid('topic') == r.b and r.oid('peer') == r.a, adopt)
    check(r.git('reflog show --format=%H:%gs peer').splitlines() ==
          [(tip + ':peer').encode() for tip in (r.a, r.b, r.a)], adopt)
    r.git('fsck --full --strict')


def disputed_list(base, trace, case):
    r = Repo(base, FORI, trace, True)
    r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION'] = 'false'
    r.git('branch topic')
    directory = r.dot / 'reftable'
    listing = directory / 'tables.list'
    original = listing.read_bytes()
    before = set(directory.glob('*.ref'))
    peer = base / 'peer'
    expected = {}

    def image():
        state = {p: (p.stat().st_ino, p.read_bytes()) for p in directory.glob('*.ref')}
        stamp = listing.lstat()
        data = None if case == 'fifo' else listing.read_bytes()
        state[listing] = stamp.st_ino, stamp.st_mode, data
        return state

    def replace():
        draft, = set(directory.glob('*.ref')) - before
        if case == 'same-size':
            peer.write_bytes(original.replace(original.splitlines()[-1], os.fsencode(draft.name)))
            check(peer.stat().st_size == len(original) and peer.read_bytes() != original, case)
        elif case == 'fifo':
            os.mkfifo(peer)
        elif case == 'symlink':
            target = base / 'target'
            target.write_bytes(original)
            peer.symlink_to(target)
        else:
            # Check the tail beyond the first read buffer, not just a prefix.
            padding = b''.join(f'{i:040x}.ref\n'.encode() for i in range(200))
            tail = {'partial': b'missing.ref', 'invalid': b'../bad.ref\n', 'empty': b'\n',
                    'oversized': b'x' * 4096 + b'.ref\n',
                    'adopt': os.fsencode(draft.name) + b'\n',
                    'alias': os.fsencode(draft.name.replace('0x', '0X')) + b'\n',
                    'ignorable': os.fsencode(draft.name.replace('0x', '0\u200cx')) + b'\n'}[case]
            peer.write_bytes(original + padding + tail)
        peer.replace(listing)
        expected.update(image())

    status = r.overlap('pack-refs --all', 'after-link ref', 'rev-parse HEAD', pause_candidate=True,
                       held=('reftable/tables.list.lock',), receipt=replace, success=(False, True))
    check(status == (128, 0) and not r.errors, (case, status, r.errors))
    check(image() == expected, (case, r.gated_stderr))
    check(set(directory.iterdir()) == set(expected), case)
    adopted = case in ('same-size', 'adopt', 'alias', 'ignorable')
    check((b'rollback failed' in r.gated_stderr) == (not adopted), (case, r.gated_stderr))
    if case == 'symlink':
        check(listing.is_symlink() and listing.read_bytes() == original, case)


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


def stream_hook_peer(base, table, algorithm):
    from select import select
    import subprocess as sp
    from overlap import TIMEOUT

    r = Repo(base, FORI, {}, table, algorithm=algorithm)
    r.git('branch topic')
    hook = r.dot / 'hooks/reference-transaction'
    hook.parent.mkdir(exist_ok=True)
    hook.write_bytes(b'#!/bin/sh\necho "$1" >>trace\ncat >>trace\n')
    hook.chmod(0o755)
    trace = r.root / 'trace'
    zero = '0' * len(r.a)
    rows = f'{r.a} {zero} refs/heads/topic\n{zero} {r.b} refs/heads/sibling\n'.encode()
    prepared = b'preparing\n' + rows + b'prepared\n' + rows
    for close, phase in ((b'bad\n', b''), (b'abort\n', b'aborted'), (b'', b'aborted'), (b'commit\n', b'committed')):
        trace.unlink(missing_ok=True)
        with sp.Popen([FORI, 'update-ref', '--stdin', '--batch-updates'], cwd=r.root, env=r.env,
                      stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.PIPE, bufsize=0) as p:
            try:
                p.stdin.write(b'verify refs/heads/topic HEAD~\ncreate refs/heads/sibling HEAD\nprepare\n')
                check(select([p.stdout], [], [], TIMEOUT)[0] and p.stdout.readline() == b'prepare: ok\n', close)
                check(trace.read_bytes() == prepared and not select([p.stderr], [], [], 0)[0], close)
                peer = r.run('-c core.hooksPath=/dev/null update-ref refs/heads/sibling HEAD~')
                check(peer.returncode == 128 and r.run('show-ref --exists refs/heads/sibling').returncode == 2, close)
                out, err = p.communicate(close, timeout=TIMEOUT)
            finally:
                if p.poll() is None:
                    p.kill()
        check(trace.read_bytes() == prepared + (phase + b'\n' + rows if phase else b''), close)
        check(p.returncode == (0 if phase else 128) and not list(r.dot.rglob('*.lock')), (close, out, err))
        check(r.oid('topic') == r.b, close)
        if phase == b'committed':
            check(r.oid('sibling') == r.b and out.startswith(b'rejected refs/heads/topic '), close)
        else:
            check(r.run('show-ref --exists refs/heads/sibling').returncode == 2, close)
    r.git('fsck --full --strict')


def stream_destination_error(base, table, algorithm):
    import subprocess as sp
    from overlap import TIMEOUT

    r = Repo(base, FORI, {}, table, algorithm=algorithm)
    r.git('branch victim')
    hook = r.dot / 'hooks/reference-transaction'
    hook.parent.mkdir(exist_ok=True)
    hook.write_bytes(b'#!/bin/sh\necho "$1" >>../phases\ncat >/dev/null\n')
    hook.chmod(0o755)
    before = r.git('reflog show --format=%H:%gs victim')
    for flags in ([], ['--batch-updates']):
        for row, reason in [(b'verify lower\n', b"ref with bad name 'lower'"),
                            (b'symref-create lower refs/heads/main\n', b"ref with bad name 'lower'"),
                            (b'update FETCH_HEAD\0HEAD\0\0', b"pseudoref 'FETCH_HEAD'")]:
            binary = b'\0' in row
            args = [FORI, 'update-ref', '--stdin', *flags] + (['-z'] if binary else [])
            with sp.Popen(args, cwd=r.root, env=r.env, stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.PIPE) as p:
                try:
                    p.stdin.write((b'delete refs/heads/victim\0HEAD\0' if binary else b'delete refs/heads/victim HEAD\n') + row)
                    p.stdin.flush()
                    # A fatal row must terminate without EOF or a second control record.
                    status = p.wait(timeout=TIMEOUT)
                    out, err = p.communicate()
                finally:
                    if p.poll() is None:
                        p.kill()
            check((status, out, err) == (128, b'', b'fatal: refusing to update ' + reason + b'\n'),
                  (row, flags, status, out, err))
            check(not (base / 'phases').exists() and not list(r.dot.rglob('*.lock')), row)
            check(r.oid('victim') == r.b and r.git('reflog show --format=%H:%gs victim') == before, row)
    r.git('fsck --full --strict')


def stream_rejection_phase(base, table, algorithm):
    from select import select
    import subprocess as sp
    from overlap import TIMEOUT

    r = Repo(base, FORI, {}, table, algorithm=algorithm)
    r.git('branch topic')
    for close in (b'abort\n', b'', b'commit\n'):
        with sp.Popen([FORI, 'update-ref', '--stdin', '--batch-updates'], cwd=r.root, env=r.env,
                      stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.PIPE, bufsize=0) as p:
            try:
                p.stdin.write(b'verify refs/heads/topic HEAD~\ncreate refs/heads/sibling HEAD\nprepare\n')
                check(select([p.stdout], [], [], TIMEOUT)[0] and p.stdout.readline() == b'prepare: ok\n', close)
                check(not select([p.stderr], [], [], 0)[0], 'premature rejection')
                check(r.run('show-ref --exists refs/heads/sibling').returncode == 2, close)
                out, err = p.communicate(close, timeout=TIMEOUT)
            finally:
                if p.poll() is None:
                    p.kill()
        check(p.returncode == 0 and r.oid('topic') == r.b and not list(r.dot.rglob('*.lock')), close)
        if close == b'commit\n':
            check(out == f'rejected refs/heads/topic (null) {r.a} incorrect old value provided\ncommit: ok\n'.encode(), out)
            check(err == f"error: cannot lock ref 'refs/heads/topic': is at {r.b} but expected {r.a}\n".encode(), err)
            check(r.oid('sibling') == r.b, close)
        else:
            check(not err and out == (b'abort: ok\n' if close else b''), (out, err))
            check(r.run('show-ref --exists refs/heads/sibling').returncode == 2, close)
    r.git('fsck --full --strict')


def loose_transaction_state(r):
    return {p.relative_to(r.dot): p.read_bytes() for p in r.dot.rglob('*')
            if p.is_file() and not p.name.endswith('.lock')
            and p.relative_to(r.dot).parts[0] in ('HEAD', 'refs', 'packed-refs', 'logs')}


def deferred_log_close(base, trace, algorithm):
    for case in ('tip', 'log', 'last', 'drop', 'rollback', 'restore'):
        r = Repo(base / case, FORI, trace, False, algorithm=algorithm)
        if FORI == r.upstream:
            return  # Native deferred close boundaries.
        for label in (['old'] if case == 'last' else ['old', 'new']):
            (r.root / 'tracked').write_text(label)
            r.git('add tracked')
            r.git('stash push -q')
        ref = r.dot / 'refs/stash'
        log = r.dot / 'logs/refs/stash'
        original = ref.read_bytes(), log.read_bytes()
        rollback = case in ('rollback', 'restore')
        lock = (ref if case in ('tip', 'last') else log).with_suffix('.lock')
        hit = r.base / 'failure'
        events = r.base / 'events'
        events.touch()
        r.env.update(OV_IO_LOG=str(events), OV_INDEX_CLOSE='1')
        if rollback:
            r.env.update(OV_IO_OP='rename', OV_IO_LEAF=str(ref), OV_IO_ERR=str(errno.EIO),
                         OV_IO_NTH='1', OV_IO_HIT=str(hit))
        gate = '/' + str(lock.relative_to(r.root))
        command = 'reflog drop refs/stash' if case == 'drop' else 'stash drop'

        def peer():
            if case != 'restore':
                lock.write_bytes(b'peer\n')

        # The second log close belongs to compensation after the failed tip rename.
        status = r.overlap(command, 'index-close ' + gate, 'rev-parse HEAD', pause_candidate=True,
                           receipt=None if rollback else peer, next_gate=(gate, peer) if rollback else None,
                           success=(False, True))
        check(status == (128, 0) and not r.errors and hit.exists() == rollback,
              (case, status, r.errors, r.gated_stderr))
        if case == 'rollback':
            check(b'rollback failed' in r.gated_stderr and ref.read_bytes() == original[0], case)
            check(log.read_bytes() == original[1].splitlines(keepends=True)[0], case)
        else:
            check((ref.read_bytes(), log.read_bytes()) == original, case)
        if case != 'restore':
            check(lock.read_bytes() == b'peer\n', case)
            lock.unlink()
        check(not list(r.dot.rglob('*.lock')), case)
        r.git('fsck --full --strict')


def reservation_hooks(base, algorithm):
    for case in ('move', 'collapse', 'hold', 'pack', 'prune', 'late'):
        r = Repo(base / case, FORI, {}, False, algorithm=algorithm)
        if FORI == r.upstream:
            return  # Native protection of disputed drafts and reservations.
        source = 'victim/child' if case == 'collapse' else 'victim'
        dest = 'victim' if case == 'collapse' else 'target'
        r.git(f'branch {source} HEAD~')
        command = f'branch -m {source} {dest}'
        key = 'refs/heads/' + dest
        if case == 'hold':
            r.git('branch target HEAD~')
            command = 'branch -M victim target'
        if case in ('pack', 'prune'):
            command = 'pack-refs --all'
            key = 'packed-refs' if case == 'pack' else 'refs/heads/victim'
        if case == 'late':
            # The packed commit notification runs before the loose unlink.
            r.git('pack-refs --all')
            r.git('update-ref refs/heads/victim HEAD')
            command = 'update-ref -d refs/heads/victim HEAD'
            key = 'refs/heads/victim'
        path = r.dot / key
        lock = r.dot / (key + '.lock')
        phase = 'committed' if case == 'late' else 'prepared'
        action = (f'mv .git/{key}.lock parked && echo {r.a} >.git/{key}' if case == 'late'
                  else f'echo {r.b} >.git/{key}.lock')
        hook = r.dot / 'hooks/reference-transaction'
        hook.write_text(f'#!/bin/sh\ncat >/dev/null\nif test "$1" = {phase} && test -f .git/{key}.lock; '
                        f'then {action}; fi\n')
        hook.chmod(0o755)
        before = loose_transaction_state(r)
        p = r.run(command, exe=FORI)
        if case == 'late':
            check(p.returncode == 1 and (r.root / 'parked').is_file(), (case, p))
            check(path.read_bytes() == r.a.encode() + b'\n', case)
        else:
            check(p.returncode == 128 and lock.read_bytes() == r.b.encode() + b'\n', (case, p))
            lock.unlink()
            if case != 'prune':
                check(loose_transaction_state(r) == before, (case, 'changed source or log'))
            else:
                check(path.read_bytes() == r.a.encode() + b'\n', case)
        check(r.oid(source) == r.a and not list(r.dot.rglob('*.lock')), case)
        r.git('fsck --full --strict')


def reservation_peer(base, algorithm):
    from select import select
    import subprocess as sp
    from overlap import TIMEOUT

    # Removing an apparently stale lock can let a second writer in during prepare.
    for case in ('delete', 'verify', 'same', 'update', 'alias', 'implicit', 'packed',
                 'edit', 'replace', 'link', 'abort', 'unrelated'):
        r = Repo(base / case, FORI, {}, False, algorithm=algorithm)
        if FORI == r.upstream:
            return  # Displaced-lock handling is a native guarantee.
        r.git('branch victim HEAD~')
        if case == 'packed':
            r.git('pack-refs --all')
        if case == 'alias':
            r.git('symbolic-ref refs/heads/alias refs/heads/victim')
        edit = {'delete': 'delete refs/heads/victim HEAD~',
                'packed': 'delete refs/heads/victim HEAD~',
                'verify': 'verify refs/heads/victim HEAD~',
                'same': 'update refs/heads/victim HEAD~ HEAD~',
                'alias': 'update refs/heads/alias HEAD HEAD~',
                'implicit': 'update refs/heads/main HEAD~ HEAD'}.get(case, 'update refs/heads/victim HEAD HEAD~')
        target = {'alias': 'refs/heads/alias', 'implicit': 'HEAD'}.get(case, 'refs/heads/victim')
        lock = r.dot / (target + '.lock')
        parked = r.root / 'parked'
        keep = case in ('edit', 'replace', 'link', 'abort')

        with sp.Popen([FORI, 'update-ref', '--stdin'], cwd=r.root, env=r.env,
                      stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.PIPE, bufsize=0) as p:
            try:
                p.stdin.write(f'create refs/heads/first HEAD\n{edit}\nprepare\n'.encode())
                check(select([p.stdout], [], [], TIMEOUT)[0] and p.stdout.readline() == b'prepare: ok\n', case)
                check(lock.is_file(), case)
                if case in ('edit', 'abort'):
                    lock.write_bytes(r.a.encode() + b'\n')
                elif case == 'link':
                    os.link(lock, parked)
                elif case == 'unrelated':
                    r.git('branch other HEAD~')
                else:
                    lock.rename(parked)
                    if case == 'replace':
                        lock.write_bytes(parked.read_bytes())
                    elif case == 'alias':
                        r.git('symbolic-ref refs/heads/alias refs/heads/main')
                    elif case == 'implicit':
                        r.git('symbolic-ref HEAD refs/heads/victim')
                    else:
                        r.git('update-ref refs/heads/victim HEAD')
                if keep:
                    receipt = lock.stat().st_ino, lock.read_bytes(), lock.stat().st_nlink
                saved = loose_transaction_state(r)
                out, err = p.communicate(b'abort\n' if case == 'abort' else b'commit\n', timeout=TIMEOUT)
            finally:
                if p.poll() is None:
                    p.kill()
        if case == 'unrelated':
            check((p.returncode, out, err) == (0, b'commit: ok\n', b''), (case, out, err))
            check(r.oid('first') == r.oid('victim') == r.b and r.oid('other') == r.a, case)
        else:
            if case == 'abort':
                check((p.returncode, out) == (0, b'abort: ok\n'), (case, out, err))
            else:
                check(p.returncode == 128 and not out and b'fatal:' in err, (case, p.returncode, out, err))
            check(loose_transaction_state(r) == saved, (case, 'changed peer or sibling'))
        if keep:
            check((lock.stat().st_ino, lock.read_bytes(), lock.stat().st_nlink) == receipt, case)
            lock.unlink()
        check(not list(r.dot.rglob('*.lock')) and not (r.dot / 'packed-refs.new').exists(), case)
        r.git('fsck --full --strict')


def namespace_peer(base, algorithm):
    from select import select
    import subprocess as sp
    from overlap import TIMEOUT

    for case in ('loose', 'packed', 'single', 'probe', 'unrelated'):
        r = Repo(base / case, FORI, {}, False, algorithm=algorithm)
        if FORI == r.upstream:
            continue  # Refusal before publishing any sibling is a native guarantee.
        args = [FORI, 'update-ref', '--stdin', '--batch-updates']
        data = b'create refs/heads/first HEAD\ncreate refs/heads/base HEAD\n'
        if case == 'probe':
            data += b'verify refs/heads/base/nested/absent HEAD\n'
        data += b'create refs/heads/last HEAD\nprepare\n'
        if case == 'single':
            data = b'create refs/heads/base HEAD\nprepare\n'

        with sp.Popen(args, cwd=r.root, env=r.env, stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.PIPE, bufsize=0) as p:
            try:
                p.stdin.write(data)
                check(select([p.stdout], [], [], TIMEOUT)[0] and p.stdout.readline() == b'prepare: ok\n', case)
                check((r.dot / 'refs/heads/base.lock').is_file(), case)
                peer = 'other' if case == 'unrelated' else 'base/child'
                r.git(f'-c core.logAllRefUpdates=false update-ref refs/heads/{peer} HEAD~')
                if case in ('packed', 'single', 'unrelated'):
                    r.git('pack-refs --all')
                    check(not (r.dot / 'refs/heads' / peer).exists(), case)
                    check(not (r.dot / 'refs/heads/base').exists(), case)
                    check(not (r.dot / 'logs/refs/heads/base').exists(), case)
                saved = loose_transaction_state(r)
                out, err = p.communicate(b'commit\n', timeout=TIMEOUT)
            finally:
                if p.poll() is None:
                    p.kill()
        if case == 'unrelated':
            check((p.returncode, out, err) == (0, b'commit: ok\n', b''), (case, out, err))
            check(all(r.oid(key) == r.b for key in ('first', 'base', 'last')), case)
        else:
            check(p.returncode == 128 and not out and err.startswith(b'fatal:'), (case, out, err))
            check(loose_transaction_state(r) == saved, (case, 'partial publication'))
        check(r.oid(peer) == r.a and not list(r.dot.rglob('*.lock')), case)
        r.git('fsck --full --strict')


def stream_destination_peer(base, table, algorithm):
    from select import select
    import subprocess as sp
    from overlap import TIMEOUT

    seed = Repo(base / 'seed', FORI, {}, table, algorithm=algorithm)
    for branch in ('twin', 'victim', 'topic'):
        seed.git('branch ' + branch)
    seed.git('symbolic-ref refs/heads/mid refs/heads/topic')
    seed.git('symbolic-ref refs/heads/link refs/heads/mid')
    seed.git('pack-refs --all')
    redirect = 'symbolic-ref refs/heads/link refs/heads/twin'
    move = 'update-ref -m peer refs/heads/topic HEAD~'
    raw = b'option no-deref\nsymref-delete refs/heads/link\n'
    cases = [
        ('head', b'delete HEAD HEAD\n', 'checkout -q twin'),
        ('verify', b'verify HEAD HEAD\n', 'checkout -q twin'),
        ('alias', b'update refs/heads/link HEAD~ HEAD\n', redirect),
        ('hop', b'delete refs/heads/link HEAD\n', 'symbolic-ref refs/heads/link refs/heads/topic'),
        ('binary', b'delete refs/heads/link\0HEAD\0', redirect),
        ('raw', raw, redirect),
        ('batch', raw, 'update-ref --no-deref refs/heads/link HEAD'),
        ('direct', b'delete refs/heads/topic\n', move),
        ('packed', b'update refs/heads/topic HEAD\n', move),
        ('absent', b'delete refs/heads/new\n', 'branch new'),
        ('rejected', b'create refs/heads/topic HEAD\n', move),
        ('unrelated', b'verify refs/heads/link HEAD\n', 'branch new'),
        ('no-follow', b'option no-deref\nsymref-verify refs/heads/link refs/heads/mid\n', move),
        ('abort', raw, redirect),
    ]
    if not table:
        cases.append(('prepared', b'delete refs/heads/link HEAD\n', None))
    for case, row, peer in cases:
        positive = case in ('rejected', 'unrelated', 'no-follow', 'abort')
        if FORI == seed.upstream and not positive:
            continue  # Native protection against switching destinations mid-stream.
        r = Repo(base / case, FORI, {}, table, seed=seed)
        binary = case == 'binary'
        end = b'\0' if binary else b'\n'
        sibling = b'delete refs/heads/victim' + (b'\0' if binary else b' ') + b'HEAD' + end
        args = [FORI, 'update-ref', '--stdin']
        if binary:
            args.append('-z')
        if case in ('batch', 'rejected'):
            args.append('--batch-updates')
        if not positive:
            hook = r.dot / 'hooks/reference-transaction'
            hook.parent.mkdir(exist_ok=True)
            hook.write_bytes(b'#!/bin/sh\ncat >/dev/null\necho "$1" >>phases\n')
            hook.chmod(0o755)

        def state():
            return (r.git('for-each-ref --format=%(refname):%(objectname):%(symref)'),
                    r.git('symbolic-ref HEAD'), r.run('symbolic-ref -q --no-recurse refs/heads/link').stdout,
                    r.git('reflog show --all --format=%gD:%H:%gs'))

        with sp.Popen(args, cwd=r.root, env=r.env, stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.PIPE, bufsize=0) as p:
            try:
                marker = b'prepare' if case == 'prepared' else b'start'
                p.stdin.write(sibling + row + marker + end)
                check(select([p.stdout], [], [], TIMEOUT)[0] and p.stdout.readline() == marker + b': ok\n', case)
                if peer:
                    r.git('-c core.hooksPath=/dev/null ' + peer)
                else:
                    check((r.dot / 'refs/heads/link.lock').is_file(), case)
                    (r.dot / 'refs/heads/link').write_bytes(b'ref: refs/heads/twin\n')
                if case == 'packed':
                    r.git('-c core.hooksPath=/dev/null pack-refs --all')
                saved = state()
                close = b'abort' if case == 'abort' else b'prepare' if case == 'alias' else b'commit'
                out, err = p.communicate(close + end, timeout=TIMEOUT)
            finally:
                if p.poll() is None:
                    p.kill()
        if not positive:
            check(p.returncode == 128 and not out and b'reference changed during update-ref input' in err,
                  (case, p.returncode, out, err))
            phases = (r.root / 'phases').read_bytes().splitlines()
            check(b'prepared' in phases and phases[-1] == b'aborted' and b'committed' not in phases, (case, phases))
            check(state() == saved and r.oid('victim') == r.b, case)
        elif case == 'abort':
            check((p.returncode, out, err) == (0, b'abort: ok\n', b'') and state() == saved, case)
        else:
            check(p.returncode == 0 and out.endswith(b'commit: ok\n'), (case, out, err))
            check(r.run('show-ref --exists refs/heads/victim').returncode == 2, case)
            if case == 'rejected':
                check(out.startswith(b'rejected refs/heads/topic ') and r.oid('topic') == r.a, case)
            elif case == 'unrelated':
                check(r.oid('new') == r.b, case)
            else:
                check(r.oid('topic') == r.a, case)
        check(not list(r.dot.rglob('*.lock')), case)
        r.git('fsck --full --strict')


def stream_revision_peer(base, table, algorithm):
    import select
    import subprocess as sp
    from overlap import TIMEOUT

    for case, edit in [('delete', b'delete refs/heads/victim source\n'),
                       ('symbolic', b'symref-update refs/heads/victim\0refs/heads/main\0oid\0source\0'),
                       ('create', b'create refs/heads/frozen "source"\n'),
                       ('binary', b'create refs/heads/frozen\0source\0')]:
        r = Repo(base / case, FORI, {}, table, algorithm=algorithm)
        r.git('branch source HEAD~')
        r.git('branch victim')
        binary = b'\0' in edit
        end = b'\0' if binary else b'\n'
        command = [FORI, 'update-ref', '--stdin'] + (['-z'] if binary else [])
        with sp.Popen(command, cwd=r.root, env=r.env, stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.PIPE) as p:
            try:
                # The acknowledgement separates two reads of the same moving revision.
                p.stdin.write(edit + b'start' + end)
                p.stdin.flush()
                check(select.select([p.stdout], [], [], TIMEOUT)[0], case)
                check(p.stdout.readline() == b'start: ok\n', case)
                r.git('update-ref -m peer refs/heads/source HEAD')
                log = r.git('reflog show --format=%H:%gs source')
                out, err = p.communicate(b'create refs/heads/fresh' + (b'\0' if binary else b' ') +
                                         b'source' + end + b'commit' + end, timeout=TIMEOUT)
            finally:
                if p.poll() is None:
                    p.kill()
        if case in ('delete', 'symbolic'):
            expected = f"fatal: commit: cannot lock ref 'refs/heads/victim': is at {r.b} but expected {r.a}\n"
            check((p.returncode, out, err) == (128, b'', expected.encode()), (case, p.returncode, out, err))
            check(r.run('show-ref --exists refs/heads/fresh').returncode == 2, case)
        else:
            check((p.returncode, out, err) == (0, b'commit: ok\n', b''), (case, p.returncode, out, err))
            check(r.oid('frozen') == r.a and r.oid('fresh') == r.b, case)
        check(r.oid('victim') == r.b and r.run('symbolic-ref -q refs/heads/victim').returncode == 1, case)
        check(r.oid('source') == r.b and r.git('reflog show --format=%H:%gs source') == log, case)
        check(not list(r.dot.rglob('*.lock')), case)
        r.git('fsck --full --strict')


def symbolic_log_peer(base, algorithm):
    from select import select
    import subprocess as sp
    from overlap import TIMEOUT

    for case in ('move', 'redirect', 'delete', 'create', 'abort'):
        r = Repo(base / case, FORI, {}, False, algorithm=algorithm)
        if case != 'create':
            r.git('branch peer HEAD~')
        r.git('branch original HEAD~')
        r.git('symbolic-ref refs/heads/link refs/heads/original')
        r.git('pack-refs --all')
        log = r.dot / 'logs/refs/heads/link'
        before = log.read_bytes()
        with sp.Popen([FORI, 'update-ref', '--stdin', '-m', 'observed'], cwd=r.root, env=r.env,
                      stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.PIPE, bufsize=0) as p:
            try:
                p.stdin.write(b'option no-deref\nsymref-update refs/heads/link refs/heads/peer\nprepare\n')
                check(select([p.stdout], [], [], TIMEOUT)[0] and p.stdout.readline() == b'prepare: ok\n', case)
                check(log.read_bytes() == before and r.oid('link') == r.a, case)
                if case == 'delete':
                    r.git('update-ref -d refs/heads/peer')
                elif case == 'redirect':
                    r.git('symbolic-ref refs/heads/peer refs/heads/main')
                else:
                    r.git('update-ref refs/heads/peer HEAD')
                    r.git('pack-refs --all')
                close = b'abort' if case == 'abort' else b'commit'
                out, err = p.communicate(close + b'\n', timeout=TIMEOUT)
            finally:
                if p.poll() is None:
                    p.kill()
        check((p.returncode, out, err) == (0, close + b': ok\n', b''), (case, out, err))
        dest = b'original' if case == 'abort' else b'peer'
        check(r.git('symbolic-ref --no-recurse refs/heads/link') == b'refs/heads/' + dest, case)
        if case not in ('abort', 'delete'):
            before += f'{r.a} {r.b} Overlap <test@example.org> 1750000000 +0000\tobserved\n'.encode()
        check(log.read_bytes() == before and not list(r.dot.rglob('*.lock')), case)
        if case == 'delete':
            r.git('branch peer')
        check(r.oid('peer') == r.b, case)
        r.git('fsck --full --strict')


def single_destination_peer(base, trace, table, algorithm):
    # Equal tip IDs do not authorize a write through a different checkout or alias.
    link = 'refs/heads/link'
    redirect = 'symbolic-ref refs/heads/link refs/heads/twin'
    checkout = 'checkout -q twin'
    replace = 'update-ref --no-deref refs/heads/link HEAD~'
    pack = 'pack-refs --all'
    cases = [
        ('checkout-delete', 'update-ref -d HEAD HEAD', checkout, 1),
        ('checkout-set', 'update-ref HEAD HEAD~ HEAD', checkout, 128),
        ('checkout-link', 'symbolic-ref HEAD refs/heads/other', checkout, 1),
        ('alias-delete', 'update-ref -d refs/heads/link HEAD', redirect, 1),
        ('alias-update', 'refs update refs/heads/link HEAD~ HEAD', redirect, 1),
        ('refs-delete', 'refs delete refs/heads/link HEAD', redirect, 1),
        ('intermediate', 'update-ref -d refs/heads/link', 'symbolic-ref refs/heads/mid refs/heads/main', 1),
        ('raw', 'update-ref --no-deref refs/heads/link HEAD~ HEAD', redirect, 128),
        ('raw-delete', 'refs delete --no-deref refs/heads/link', replace, 1),
        ('link-set', 'symbolic-ref refs/heads/link refs/heads/other', replace, 1),
        ('link-new', 'symbolic-ref refs/heads/link refs/heads/other', redirect, 1),
        ('direct', 'update-ref refs/heads/link HEAD', replace, 128),
        ('absent', 'update-ref -d refs/heads/link', replace, 1),
        ('new-hop', 'refs create refs/heads/link HEAD', 'symbolic-ref refs/heads/link refs/heads/missing', 1),
        ('terminal', 'refs delete refs/heads/link', 'update-ref refs/heads/twin HEAD~', 1),
        ('pack', 'update-ref refs/heads/link HEAD~ HEAD', pack, 0),
        ('pack-link', 'symbolic-ref refs/heads/link refs/heads/other', pack, 0),
        ('unrelated', 'refs update refs/heads/link HEAD~ HEAD', 'branch unrelated', 0),
        ('raw-terminal', 'update-ref --no-deref refs/heads/link HEAD~', 'update-ref refs/heads/twin HEAD~', 0),
    ]
    if not table:
        cases.extend([('operand', 'update-ref -d HEAD source', checkout, 1),
                      ('refs-operand', 'refs delete HEAD source', checkout, 1)])
    seed = Repo(base / 'seed', FORI, trace, table, algorithm=algorithm)
    seed.git('branch twin')
    seed.git('branch other HEAD~')
    for case, cmd, peer, status in cases:
        if FORI == seed.upstream and status:
            continue  # Additional native protection, not a Git parity assertion.
        r = Repo(base / case, FORI, trace, table, seed=seed)
        if case in ('direct', 'pack', 'pack-link'):
            r.git('branch link')
        elif case == 'intermediate':
            r.git('symbolic-ref refs/heads/inner refs/heads/main')
            r.git('symbolic-ref refs/heads/mid refs/heads/inner')
            r.git('symbolic-ref refs/heads/link refs/heads/mid')
        elif case in ('terminal', 'raw-terminal'):
            r.git(redirect)
        elif case not in ('link-new', 'absent', 'new-hop'):
            r.git('symbolic-ref refs/heads/link refs/heads/main')
        name = 'HEAD' if peer == checkout else link
        gate = 'create ' + ('tables.list.lock' if table else name + '.lock')
        if case.endswith('operand'):
            r.git('branch source')
            gate = 'open refs/heads/source'

        def state():
            raw = r.run('symbolic-ref -q --no-recurse ' + name)
            return (r.git('for-each-ref --format=%(refname):%(objectname):%(symref)'),
                    r.git('reflog show --all --format=%gD:%H:%gs'), r.git('symbolic-ref HEAD'),
                    raw.returncode, raw.stdout)

        saved = []
        result = r.overlap(cmd, gate, peer, pause_candidate=True, success=(not status, True),
                           expected_stdout=b'', receipt=lambda: saved.append(state()))
        check(result == (status, 0) and not r.errors, (case, result, r.errors, r.gated_stderr))
        if status:
            check(b'reference changed during operation' in r.gated_stderr, (case, r.gated_stderr))
            check(saved == [state()], case)
            if case == 'new-hop':
                check(r.git('symbolic-ref ' + link) == b'refs/heads/missing', case)
                r.git('branch missing')
        elif case == 'pack-link':
            check(r.git('symbolic-ref ' + link) == b'refs/heads/other', case)
        else:
            check(r.oid(link) == r.a, case)
            if case == 'raw-terminal':
                check(r.run('symbolic-ref -q ' + link).returncode == 1 and r.oid('twin') == r.a, case)
            if case == 'unrelated':
                check(r.oid('unrelated') == r.b and r.oid('main') == r.a, case)
        check(not list(r.dot.rglob('*.lock')), case)
        r.git('fsck --full --strict')


def symbolic_delete_peer(base, table, algorithm):
    for case, command in [('clean', 'rev-parse --verify HEAD >/dev/null'),
                          ('direct', 'update-ref --no-deref refs/heads/alias HEAD'),
                          ('redirect', 'symbolic-ref refs/heads/alias refs/heads/other')]:
        r = Repo(base / case, FORI, {}, table, algorithm=algorithm)
        if FORI == r.upstream and case != 'clean':
            continue  # The under-lock comparison is a native safety guarantee.
        r.git('branch other')
        r.git('symbolic-ref refs/heads/alias refs/heads/main')
        r.env['PEER'] = str(r.upstream)
        hook = r.dot / 'hooks/reference-transaction'
        hook.parent.mkdir(exist_ok=True)
        hook.write_text('''#!/bin/sh
set -e
cat >"$1.input"
if test "$1" = preparing; then
    "$PEER" -c core.hooksPath=/dev/null ''' + command + '''
    "$PEER" reflog show --format=%H:%gs refs/heads/alias >peer.log
fi
''')
        hook.chmod(0o755)
        result = r.run('symbolic-ref -d refs/heads/alias', exe=FORI)
        zero = '0' * len(r.b)
        check((r.root / 'preparing.input').read_text() == f'{zero} {zero} refs/heads/alias\n', result)
        if case == 'clean':
            check(result.returncode == 0 and (r.root / 'committed.input').is_file(), result)
            check(r.run('show-ref --exists refs/heads/alias').returncode == 2, result)
            r.git('fsck --full --strict')
            continue
        check(result.returncode != 0 and b'reference changed during operation' in result.stderr, result)
        check(not (r.root / 'committed.input').exists(), result)
        check(r.oid('refs/heads/alias') == r.b, result)
        raw = r.run('symbolic-ref -q --no-recurse refs/heads/alias')
        expected = (1, b'') if case == 'direct' else (0, b'refs/heads/other\n')
        check((raw.returncode, raw.stdout) == expected, raw)
        check(r.git('reflog show --format=%H:%gs refs/heads/alias') == (r.root / 'peer.log').read_bytes().rstrip(b'\n'), result)
        check(not list(r.dot.rglob('*.lock')), result)
        r.git('fsck --full --strict')


def exclude_during_input(base, table, algorithm):
    import select
    import subprocess as sp
    from overlap import TIMEOUT

    r = Repo(base, FORI, {}, table, algorithm=algorithm)
    r.git('update-ref refs/tags/old HEAD')
    r.git('pack-refs --all')
    rows = b'refs/tags/old\nrefs/tags/new\n'
    with sp.Popen([FORI, 'show-ref', '--exclude-existing'], cwd=r.root, env=r.env,
                  stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.PIPE) as p:
        try:
            # An invalid name is acknowledged on stderr even when stdout is buffered.
            p.stdin.write(rows + b'marker\n')
            p.stdin.flush()
            check(select.select([p.stderr], [], [], TIMEOUT)[0], 'missing show-ref input gate')
            gate = os.read(p.stderr.fileno(), 128)
            check(gate.startswith(b'warning:'), gate)
            r.git('update-ref --stdin', b'delete refs/tags/old\ncreate refs/tags/new HEAD\n')
            out, err = p.communicate(rows, timeout=TIMEOUT)
            check(p.returncode == 0 and out == b'refs/tags/new\n' * 2, (p.returncode, out, err))
            check(gate + err == b"warning: ref 'marker' ignored\n", (gate, err))
        finally:
            if p.poll() is None:
                p.kill()
    check(r.git('show-ref --exclude-existing', rows) == b'refs/tags/old', 'missing peer update')
    r.git('fsck --full --strict')


def filter_during_input(base, table, algorithm):
    import select
    import subprocess as sp
    import time
    from overlap import TIMEOUT

    r = Repo(base, FORI, {}, table, algorithm=algorithm)
    r.git('update-ref refs/tags/old HEAD')
    r.git('update-ref refs/tags/filter HEAD')
    r.git('commit --allow-empty -qm next')
    r.git('pack-refs --all')
    read, write = os.pipe()
    with os.fdopen(read, 'rb') as reader, os.fdopen(write, 'wb') as writer, sp.Popen(
            [FORI, 'for-each-ref', '--stdin', '--points-at=filter', '--format=%(refname)'],
            cwd=r.root, env=r.env, stdin=reader, stdout=sp.PIPE, stderr=sp.PIPE) as p:
        try:
            writer.write(b'refs/tags\n')
            writer.flush()
            # Keep stdin open until the command has consumed the first pattern.
            deadline = time.monotonic() + TIMEOUT
            while select.select([reader], [], [], 0)[0]:
                check(p.poll() is None and time.monotonic() < deadline, 'missing filter input gate')
                time.sleep(0.01)
            r.git('update-ref --stdin', b'update refs/tags/filter HEAD\ncreate refs/tags/new HEAD\n')
            writer.close()
            out, err = p.communicate(timeout=TIMEOUT)
            check(p.returncode == 0 and out == b'refs/tags/old\n' and not err, (p.returncode, out, err))
        finally:
            if p.poll() is None:
                p.kill()
    r.git('fsck --full --strict')


def deep_stack_display(base, algorithm):
    import resource

    r = Repo(base, FORI, {}, True, algorithm=algorithm)
    r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION'] = 'false'
    r.git('worktree add --detach -q ../linked HEAD')
    # Interleave more than one page of names across many small layers.
    updates = []
    for layer in range(56):
        updates.append('start')
        for i in range(layer, 601, 56):
            updates.append(f'create refs/heads/p{i:03} {r.a}')
        updates.append('commit')
    r.git('update-ref --stdin', ('\n'.join(updates) + '\n').encode())
    r.git('update-ref refs/heads/p511 HEAD')
    r.git('update-ref -d refs/heads/p512')
    r.git('symbolic-ref refs/heads/alias refs/heads/p511')
    r.git(f'reflog write refs/heads/p511 {r.a} {r.b} receipt')
    for i in range(12):
        r.git(f'-C ../linked update-ref refs/worktree/local{i:02} HEAD')
    r.git('-C ../linked update-ref -d refs/worktree/local00')
    r.git('update-ref refs/worktree/local00 HEAD')
    check(len((r.dot / 'reftable/tables.list').read_text().splitlines()) > 40, algorithm)
    commands = ['for-each-ref --format=%(refname):%(objectname):%(symref)',
                '-C ../linked for-each-ref --format=%(refname):%(objectname):%(symref)',
                '-C ../linked for-each-ref --format=%(refname) refs/heads/p51*']
    expected = [r.run(command) for command in commands]
    for result in expected:
        result.check_returncode()
    main, linked = (result.stdout for result in expected[:2])
    check(main.count(b'refs/heads/p') >= 600 and b'refs/heads/p512' not in main, algorithm)
    check(f'refs/heads/alias:{r.b}:refs/heads/p511'.encode() in main, algorithm)
    check(b'refs/worktree/local00' in main and b'refs/worktree/local00' not in linked, algorithm)
    check(b'refs/worktree/local11' in linked and b'refs/worktree/local11' not in main, algorithm)
    limit = resource.getrlimit(resource.RLIMIT_NOFILE)
    try:
        resource.setrlimit(resource.RLIMIT_NOFILE, (min(40, limit[1]) if limit[1] != resource.RLIM_INFINITY else 40,
                                                    limit[1]))
        for command, reference in zip(commands, expected):
            result = r.run(command, exe=FORI)
            check((result.returncode, result.stdout, result.stderr) == (0, reference.stdout, reference.stderr),
                  (algorithm, command, result.returncode, len(result.stdout), result.stderr[:300]))
    finally:
        resource.setrlimit(resource.RLIMIT_NOFILE, limit)
    writers.check_locks(r)
    writers.check_listed_tables(r)
    r.git('fsck --full --strict')


def compaction_generation(base, trace, algorithm, case):
    r = Repo(base, FORI, trace, True, algorithm=algorithm)
    r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION'] = 'false'
    r.git('branch topic')
    carried = case in ('prefix', 'suffix')
    if carried:
        r.git('pack-refs --all')
        # A large base before two small tags, or a small tag after the merging segment.
        for tag in (('p', 'q') if case == 'prefix' else ('p' * 180, 'q' * 180, 'z')):
            r.git('update-ref refs/tags/' + tag + ' HEAD')
    command = 'pack-refs --auto' if carried else 'pack-refs --all'
    directory = r.dot / 'reftable'
    listing = directory / 'tables.list'
    members = [directory / name for name in listing.read_text().splitlines()]
    check(len(members) >= 2, members)
    early = case.startswith('selected')
    path = listing if case == 'relocked-list' else members[0 if case in ('selected-first', 'prefix') else -1]

    def image():
        return {p: (p.stat().st_ino, p.read_bytes()) for p in directory.iterdir()}

    expected = image()
    if FORI != r.upstream:  # Native lock-release and immutable installation boundaries.
        peer = base / 'peer'
        stamp = path.stat()
        peer.write_bytes(path.read_bytes())
        os.utime(peer, ns=(stamp.st_atime_ns, stamp.st_mtime_ns))
        check(peer.stat().st_ino != stamp.st_ino and peer.stat().st_mtime_ns == stamp.st_mtime_ns, case)
        expected[path] = (peer.stat().st_ino, peer.read_bytes())
        gate = 'after-unlink tables.list.lock' if early else 'after-link ref'
        held = tuple('reftable/' + p.name + '.lock' for p in members) if early else ('reftable/tables.list.lock',)

        def replace():
            if carried:
                check(not path.with_name(path.name + '.lock').exists(), (case, 'unexpected segment'))
            peer.replace(path)

        status = r.overlap(command, gate, 'show-ref --verify refs/heads/topic', pause_candidate=True,
                           held=held, receipt=replace, success=(False, True))
        check(status[0] != 0 and not r.errors, (case, status, r.errors, r.gated_stderr))
        check(image() == expected, (case, image().keys(), expected.keys()))
        writers.check_locks(r)
        writers.check_listed_tables(r)
        check(r.oid('topic') == r.b, case)
        r.git('fsck --full --strict')
    r.run(command, exe=FORI).check_returncode()
    after = listing.read_text().splitlines()
    check(len(after) == (2 if carried else 1) and r.oid('topic') == r.b, case)
    if carried:
        check(path.name == after[0 if case == 'prefix' else -1] and image()[path] == expected[path], case)
    writers.check_locks(r)
    writers.check_listed_tables(r)
    r.git('fsck --full --strict')


def compaction_ranges(base, trace, algorithm, case):
    r = Repo(base, FORI, trace, True, algorithm=algorithm)
    r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION'] = 'false'
    # Keep the base outside the geometric merge even after a third tag arrives.
    r.git('update-ref --stdin', ''.join(f'create refs/tags/base{i} {r.b}\n' for i in range(16)).encode())
    r.git('pack-refs --all')
    for tag in ('p', 'q'):
        r.git('update-ref refs/tags/' + tag + ' HEAD')
    directory = r.dot / 'reftable'
    listing = directory / 'tables.list'
    bottom, left, right = [directory / name for name in listing.read_text().splitlines()]
    command = 'pack-refs --auto'
    peer = 'update-ref refs/tags/peer HEAD~' if case == 'suffix' else 'show-ref --verify refs/heads/main'

    def image():
        return {p: (p.stat().st_ino, p.read_bytes()) for p in directory.iterdir() if not p.name.endswith('.lock')}

    if FORI == r.upstream:
        r.git(peer)
    else:
        saved = base / 'saved'
        expected = {}

        def replace_neighbor():
            # Keep the live path and a plausible filename, but give an unlocked
            # neighbor a separate copy of a selected table's embedded range.
            path = bottom if case == 'prefix' else directory / listing.read_text().splitlines()[-1]
            check(path not in (left, right) and not path.with_name(path.name + '.lock').exists(), case)
            path.rename(saved)
            source = left if case == 'prefix' else right
            path.write_bytes(source.read_bytes())
            check(not path.samefile(source), case)
            expected.update(image())

        status = r.overlap(command, 'after-unlink tables.list.lock', peer, pause_candidate=True,
                           held=tuple(f'reftable/{p.name}.lock' for p in (left, right)),
                           receipt=replace_neighbor, success=(False, True))
        check(status[0] and not r.errors and b'reftable update ranges' in r.gated_stderr,
              (algorithm, case, status, r.errors, r.gated_stderr))
        check(expected and image() == expected, (algorithm, case, 'lost disputed generation'))
        writers.check_locks(r)
        writers.check_listed_tables(r)
        saved.replace(bottom if case == 'prefix' else directory / listing.read_text().splitlines()[-1])

    # A fresh invocation may compact the repaired stack, including a real suffix.
    before = r.git('for-each-ref --format=%(refname):%(objectname)')
    if case == 'suffix':
        check(f'refs/tags/peer:{r.a}'.encode() in before, case)
    r.run(command, exe=FORI).check_returncode()
    check(len(listing.read_text().splitlines()) == 2, (algorithm, case, listing.read_bytes()))
    check(r.git('for-each-ref --format=%(refname):%(objectname)') == before, case)
    writers.check_locks(r)
    writers.check_listed_tables(r)
    r.git('fsck --full --strict')


def compaction_retirement(base, trace, algorithm, case):
    r = Repo(base, FORI, trace.copy(), True, algorithm=algorithm)
    if FORI == r.upstream:
        return  # Native retirement and retry boundaries.
    r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION'] = 'false'
    r.git('pack-refs --all')
    r.git('branch topic HEAD^')
    directory = r.dot / 'reftable'
    listing = directory / 'tables.list'
    original = listing.read_bytes()
    first, last = [directory / name for name in original.decode().splitlines()]
    saved = first.read_bytes()
    if case == 'automatic':
        del r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION']
        r.git('config reftable.geometricFactor 255')

    def remember_append():
        nonlocal original
        appended = listing.read_bytes()
        check(appended.startswith(original) and len(appended.splitlines()) == 3, appended)
        original = appended
        r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION'] = 'false'

    foreign = base / 'foreign'
    expected = {}
    point = 'after-rename tables.list'
    hit = base / 'fault'
    if case.startswith('retry-'):
        events = base / 'events'
        events.touch()
        r.trace.update(OV_IO_UNLINK='1', OV_IO_OP='unlink', OV_IO_NTH='1', OV_IO_LEAF=str(first),
                       OV_IO_LOG=str(events), OV_IO_ERR=str(errno.EIO), OV_IO_HIT=str(hit))
        point = 'failed-unlink ' + first.name
    elif case == 'between':
        point = 'after-unlink ' + first.name

    def image():
        return {p.name: (p.lstat().st_ino, p.lstat().st_mode,
                         None if case == 'fifo' and p == listing else p.read_bytes())
                for p in directory.iterdir() if not p.name.endswith('.lock')}

    def peer():
        compacted, = listing.read_text().splitlines()
        check(compacted not in (first.name, last.name), compacted)
        if case in ('restore', 'between', 'retry-restore', 'automatic'):
            if case == 'between':
                check(not first.exists(), first)
                first.write_bytes(saved)
            foreign.write_bytes(original)
            foreign.replace(listing)
            r.git('update-ref -m peer refs/heads/peer HEAD')
        elif case in ('recovery', 'retry-recovery'):
            (directory / 'tables.list.prev').write_bytes(original)
        elif case in ('member', 'guard'):
            path = last if case == 'member' else last.with_name(last.name + '.lock')
            stamp = path.stat()
            foreign.write_bytes(path.read_bytes())
            os.utime(foreign, ns=(stamp.st_atime_ns, stamp.st_mtime_ns))
            path.unlink()
            path.hardlink_to(foreign)
        elif case == 'append':
            r.git('update-ref -m peer refs/heads/peer HEAD')
        elif case != 'retry-clean':
            if case == 'fifo':
                os.mkfifo(foreign)
            elif case == 'symlink':
                target = base / 'target'
                target.write_bytes(listing.read_bytes())
                foreign.symlink_to(target)
            else:
                tail = {'partial': b'partial.ref', 'retry-partial': b'partial.ref', 'missing': b'missing.ref\n',
                        'blank': b'\n', 'oversized': b'x' * 4096 + b'.ref\n'}
                foreign.write_bytes(b'' if case == 'empty' else listing.read_bytes() + tail[case])
            foreign.replace(listing)
        expected.update(image())
        if case in ('append', 'retry-clean', 'member', 'guard'):
            del expected[first.name]
            if case not in ('member', 'guard'):
                del expected[last.name]

    if case == 'automatic':
        status = r.overlap('update-ref -m writer refs/heads/writer HEAD', point, 'rev-parse HEAD',
                           pause_candidate=True, receipt=remember_append, next_gate=('tables.list', peer))
        check(r.oid('writer') == r.b and r.git('reflog show --format=%gs writer').strip() == b'writer', case)
    else:
        status = r.overlap('pack-refs --all', point, 'rev-parse HEAD', pause_candidate=True, receipt=peer,
                           held=('reftable/' + last.name + '.lock',))
    check(status == (0, 0) and not r.errors, (case, status, r.errors, r.gated_stderr))
    check(hit.is_dir() == case.startswith('retry-'), case)
    actual = image()
    check(actual == expected, (case, expected.keys() - actual.keys(), actual.keys() - expected.keys(), r.gated_stderr))
    if case == 'guard':
        guard = last.with_name(last.name + '.lock')
        check(guard.samefile(foreign) and b'retaining compaction input' in r.gated_stderr, case)
        guard.unlink()
    check(not list(directory.glob('*.lock')), case)
    if case in ('restore', 'between', 'retry-restore', 'append', 'automatic'):
        check(r.oid('peer') == r.b and r.git('reflog show --format=%gs peer').strip() == b'peer', case)
    elif case not in ('member', 'guard', 'retry-clean'):
        check(b'retaining compaction inputs' in r.gated_stderr, (case, r.gated_stderr))
        listing.unlink()
        listing.write_bytes(original)
    check(r.oid('topic') == r.a and r.oid('main') == r.b, case)
    r.git('fsck --full --strict')


def compaction_suffix(base, trace, duplicate):
    r = Repo(base, FORI, trace, True)
    r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION'] = 'false'
    r.git('branch topic')
    directory = r.dot / 'reftable'
    listing = directory / 'tables.list'
    original = listing.read_bytes()
    last = original.splitlines(keepends=True)[-1]
    member = directory / os.fsdecode(last[:-1])
    alias = directory / 'peer.ref'
    extra = b'peer.ref\n' if duplicate == 'alias' else last

    def repeat():
        if duplicate == 'alias':
            alias.hardlink_to(member)
        listing.write_bytes(original + extra)

    # A real append while the list is unlocked must remain eligible for compaction.
    r.overlap('pack-refs --all', 'after-unlink tables.list.lock',
              'show-ref --verify refs/heads/main' if duplicate else 'update-ref refs/heads/peer HEAD',
              pause_candidate=True, receipt=repeat if duplicate else None, success=(not duplicate, True))
    check(not r.errors, r.errors)
    if duplicate:
        check(listing.read_bytes() == original + extra, 'compacted a repeated member')
        listing.write_bytes(original)
        if duplicate == 'alias':
            check(alias.samefile(member), 'replaced peer table')
            alias.unlink()
    else:
        check(r.oid('peer') == r.b and len(listing.read_bytes().splitlines()) == 2, 'lost appended table')
    check({p.name for p in directory.glob('*.ref')} == set(listing.read_text().splitlines()), 'stale tables')
    check(not list(directory.glob('*.lock')) and r.oid('topic') == r.b, 'lost compaction input')
    r.git('fsck --full --strict')


def relocation_failure(base, trace, case):
    r = Repo(base, FORI, trace, False)
    source = 'main' if case == 'checked' else 'old'
    dest = source if case == 'same' else 'new'
    if source != 'main':
        r.git('branch old')
    r.git(f'config branch.{source}.description original')
    option = '-m'
    if case in ('force', 'copy', 'equal', 'force-packed', 'copy-packed'):
        r.git('branch new ' + (r.b if case == 'equal' else r.a))
        option = '-C' if case.startswith('copy') else '-M'
    if case.endswith('packed'):
        r.git('pack-refs --all')
    command = f'branch {option} {source} {dest}'
    logs = r.dot / 'logs/refs'

    def state():
        return (r.git('for-each-ref --format=%(refname):%(objectname)'), (r.dot / 'HEAD').read_bytes(),
                (r.dot / 'config').read_bytes(), {p: p.read_bytes() for p in logs.rglob('*') if p.is_file()})

    before = state()
    for i, prefix in enumerate(('logs/', '')):
        events, hit = base / f'events{i}', base / f'hit{i}'
        events.touch()
        path = r.dot / f'{prefix}refs/heads/{dest}'
        with patch.dict(r.env, trace, OV_IO_LOG=str(events), OV_IO_OP='rename', OV_IO_LEAF=str(path),
                        OV_IO_NTH='1', OV_IO_ERR=str(errno.EIO), OV_IO_HIT=str(hit)):
            p = r.run(command, exe=FORI)
        check(hit.is_dir() and p.returncode == 128 and os.fsencode(path) in p.stderr, (case, p))
        check(state() == before and r.oid(source) == r.b and r.oid() == r.b, (case, prefix))
        check(not list(r.dot.rglob('*.lock')) and not list(r.dot.glob('tmp_fori_*')), case)
    r.run(command, exe=FORI).check_returncode()
    check(r.oid(dest) == r.b and r.git(f'config branch.{dest}.description') == b'original', case)
    check((logs / 'heads' / dest).read_bytes().startswith(before[3][logs / 'heads' / source]), case)
    if case in ('force-packed', 'copy-packed'):
        check((b' refs/heads/new\n' in (r.dot / 'packed-refs').read_bytes()) == (option == '-C'), case)
    r.git('fsck --full --strict')


def relocation_shadow(base, trace, algorithm):
    for case in ('loose', 'packed', 'cleanup'):
        r = Repo(base / case, FORI, trace, False, algorithm=algorithm)
        if FORI == r.upstream:
            return
        r.git('branch target HEAD~')
        r.git('pack-refs --all')
        packed = r.dot / 'packed-refs'
        if case == 'cleanup':
            r.git('config branch.main.description keep')
            events, hit = r.base / 'events', r.base / 'injected'
            events.touch()
            with patch.dict(r.env, trace, OV_IO_LOG=str(events), OV_IO_OP='rename', OV_IO_LEAF=str(packed),
                            OV_IO_NTH='2', OV_IO_ERR=str(errno.EIO), OV_IO_HIT=str(hit)):
                p = r.run('branch -M main target', exe=FORI)
            check(hit.is_dir() and p.returncode == 128 and os.fsencode(packed) in p.stderr, p)
            check(r.git('symbolic-ref HEAD') == b'refs/heads/target' and r.oid() == r.b, case)
            check(r.git('config branch.target.description') == b'keep', case)
            check(r.run('show-ref --exists refs/heads/main').returncode == 2, case)
            check(b' refs/heads/target\n' in packed.read_bytes(), case)
        else:
            r.git('branch source')
            peer = 'update-ref refs/heads/target HEAD~' if case == 'loose' else 'pack-refs --all --no-prune'
            original = []

            def state():
                return (r.oid('target'), packed.stat().st_ino, packed.read_bytes(),
                        (r.dot / 'logs/refs/heads/target').read_bytes())

            gate = 'after-rename ' + str(r.dot / 'refs/heads/target')
            status = r.overlap('branch -M source target', gate, peer,
                               pause_candidate=True, success=(False, True), receipt=lambda: original.append(state()))
            check(status == (128, 0) and not r.errors, (case, status, r.errors, r.gated_stderr))
            check(original == [state()] and r.oid('target') == (r.a if case == 'loose' else r.b), case)
        check(not list(r.dot.rglob('*.lock')) and not (r.dot / 'packed-refs.new').exists(), case)
        r.git('fsck --full --strict')


def relocation_peer(base, trace, target):
    r = Repo(base, FORI, trace, False)
    r.git('branch old')
    r.git('branch new HEAD' if target == 'equal' else 'branch new HEAD^')
    logs = r.dot / 'logs/refs'
    old, new = logs / 'heads/old', logs / 'heads/new'
    original, previous = old.read_bytes(), new.read_bytes()
    peer = base / 'peer'
    peer.write_bytes(previous)
    gate = 'after-unlink logs/refs/heads/old'
    path = old
    if target in ('destination', 'equal', 'lock'):
        gate = 'after-rename logs/refs/heads/new'
        path = r.dot / 'refs/heads/new.lock' if target == 'lock' else new
    elif target == 'backup':
        path = logs / '.tmp-renamed-log'

    def replace():
        if path.exists():
            peer.write_bytes(path.read_bytes())
            path.unlink()
        path.hardlink_to(peer)

    held = ['refs/heads/old.lock']
    if target in ('destination', 'equal'):
        held.append('refs/heads/new.lock')
    r.overlap('branch -M old new', gate, 'show-ref --verify refs/heads/main', pause_candidate=True,
              held=held, receipt=replace, success=(False, True))
    check(not r.errors and path.samefile(peer), (target, r.errors))
    check(r.oid('old') == r.b and r.oid('new') == (r.b if target == 'equal' else r.a), target)
    check(list(r.dot.rglob('*.lock')) == ([path] if target == 'lock' else []), target)
    if target in ('destination', 'equal'):
        check(old.read_bytes() == original and new.read_bytes().startswith(original), target)
        check((logs / '.tmp-replaced-log').read_bytes() == previous, target)
    elif target == 'lock':
        check(old.read_bytes() == original and new.read_bytes() == previous, target)
    elif target == 'source':
        check((logs / '.tmp-renamed-log').read_bytes() == original, target)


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
    # One failed removal is retried; only a lasting failure leaves the lock.
    r.env.update(trace, OV_IO_LOG=str(log), OV_IO_OP='unlink', OV_IO_LEAF=str(lock), OV_IO_NTH='1', OV_IO_FULL='1',
                 OV_IO_UNLINK='1', OV_IO_ERR=str(errno.EIO), OV_IO_HIT=str(hit))
    result = r.run(f'update-ref refs/heads/main {r.a} {r.a}', exe=FORI)
    check(hit.is_dir() and lock.is_file() and result.returncode == 128, result)
    check(result.stderr.count(os.fsencode(lock)) == 1 and b'warning:' in result.stderr, result.stderr)
    check(b'but expected' in result.stderr and r.oid() == r.b, 'lost original failure or tip')


def occupied_aliases(base, trace, table, algorithm):
    r = Repo(base, FORI, trace, table, algorithm=algorithm)
    heads = r.dot / 'refs/heads'
    folding = not table and (heads / 'MAIN').exists()
    if folding:
        check((heads / 'MAIN').samefile(heads / 'main'), 'unexpected second loose branch')
    r.git('config core.ignoreCase ' + ('false' if folding else 'true'))
    if not folding:
        # Tables and case-sensitive files may store both spellings, even with ignoreCase set.
        r.git('branch MAIN HEAD~')
        check(r.oid('MAIN') == r.a and r.oid('main') == r.b, 'distinct names required')
        for cmd in ('branch -d MAIN', 'branch -D MAIN', 'branch -m MAIN moved', 'update-ref -d refs/heads/MAIN'):
            r.run(cmd, exe=FORI).check_returncode()
            check(r.oid() == r.b and not r.git('for-each-ref refs/heads/MAIN'), (cmd, 'deleted the wrong branch'))
            if 'moved' in cmd:
                check(r.oid('moved') == r.a, 'wrong rename source')
            r.git('branch MAIN HEAD~')
        r.git('branch free')
        r.run('update-ref --stdin', b'delete refs/heads/free\ndelete refs/heads/MAIN\n', exe=FORI).check_returncode()
        check(r.oid() == r.b and not r.git('for-each-ref refs/heads/MAIN refs/heads/free'), 'wrong batch result')
        r.git('fsck --full --strict')
        print('occupied aliases', algorithm, 'reftable' if table else 'files', 'distinct names', flush=True)
        return

    log = r.dot / 'logs/refs/heads/main'
    history = log.read_bytes()
    for cmd in ('branch -d MAIN', 'branch -D MAIN', 'branch -f MAIN HEAD~', 'branch -m MAIN moved',
                'update-ref -d refs/heads/MAIN'):
        p = r.run(cmd, exe=FORI)
        check(p.returncode and r.oid() == r.b and log.read_bytes() == history, (cmd, p))
    check(not r.git('for-each-ref refs/heads/moved'), 'published alias rename')
    r.git('worktree add -qb topic ../linked HEAD~')
    r.git('branch free')
    topic_log = r.dot / 'logs/refs/heads/topic'
    before = topic_log.read_bytes()
    for cmd in ('branch -m TOPIC moved', 'update-ref -d refs/heads/TOPIC', 'update-ref --stdin'):
        data = b'delete refs/heads/free\ndelete refs/heads/TOPIC\n' if '--stdin' in cmd else b''
        p = r.run(cmd, data, exe=FORI)
        check(p.returncode and r.oid('free') == r.b and topic_log.read_bytes() == before, (cmd, p))
    r.git('branch Dir/Leaf')
    p = r.run('update-ref -d refs/heads/dir/Leaf', exe=FORI)
    check(p.returncode and r.oid('Dir/Leaf') == r.b, p)
    p = r.run('branch -D free TOPIC', exe=FORI)
    check(p.returncode == 1 and not r.git('for-each-ref refs/heads/free'), p)
    check(r.git('-C ../linked rev-parse HEAD') == r.a.encode() and r.oid('topic') == r.a, p)
    r.git('-C ../linked switch -q --detach')
    linked = r.dot / 'worktrees/linked'
    for name, value in [('BISECT_START', b'TOPIC'), ('rebase-merge/head-name', b'refs/heads/TOPIC'),
                        ('rebase-merge/update-refs', b'refs/heads/TOPIC\n' + r.a.encode())]:
        path = linked / name
        path.parent.mkdir(exist_ok=True)
        path.write_bytes(value + b'\n')
        if name == 'BISECT_START':
            (linked / 'BISECT_LOG').touch()
        p = r.run('branch -D topic', exe=FORI)
        check(p.returncode == 1 and r.oid('topic') == r.a and b'linked' in p.stderr, (name, p))
        path.unlink()
        if name == 'BISECT_START':
            (linked / 'BISECT_LOG').unlink()
        else:
            path.parent.rmdir()

    # The linked HEAD may acquire an alias after discovery but before locked validation.
    r.overlap('branch -D topic', 'create refs/heads/topic.lock',
              '-C ../linked symbolic-ref HEAD refs/heads/TOPIC', pause_candidate=True, success=(False, True))
    check(not r.errors and r.git('-C ../linked rev-parse HEAD') == r.a.encode(), r.errors)
    r.git('-C ../linked symbolic-ref HEAD refs/heads/topic')
    r.run('branch -M main MAIN', exe=FORI).check_returncode()
    check(r.git('symbolic-ref HEAD') == b'refs/heads/MAIN' and r.oid() == r.b, 'case-only move')
    check(not list(r.dot.rglob('*.lock')), 'stale branch locks')
    r.git('fsck --full --strict')
    print('occupied aliases', algorithm, 'files folding protected', flush=True)


def unborn_creation(base, trace, table, algorithm):
    for case, peer in (
        ('current', 'checkout -q --orphan topic'),
        ('linked', 'worktree add -q --orphan -b topic ../linked'),
        ('alias', 'checkout -q --orphan TOPIC'),
        ('other', 'checkout -q --orphan other'),
        ('leave', 'checkout -q main'),
    ):
        r = Repo(base / case, FORI, trace, table, algorithm=algorithm)
        if FORI == r.upstream:
            return  # Native publication guard; Git performs the concurrent checkout.
        if case == 'leave':
            r.git('checkout -q --orphan topic')
        if case == 'linked':
            r.git('mktree')  # The empty worktree index references this tree during strict fsck.
        folding = not table and (r.dot / 'refs/heads/MAIN').exists()
        r.git('config core.ignoreCase ' + ('false' if folding else 'true'))
        clean = case == 'other' or (case == 'alias' and not folding)
        gate = 'create ' + ('tables.list.lock' if table else 'refs/heads/topic.lock')
        worktree = '-C ../linked ' if case == 'linked' else ''
        observed = []

        def checkout():
            return (r.git(worktree + 'symbolic-ref HEAD'), r.git(worktree + 'ls-files --stage'),
                    r.run(worktree + 'rev-parse --verify HEAD').stdout, (r.dot / 'config').read_bytes())

        status = r.overlap('branch topic main~', gate, peer, pause_candidate=True, success=(clean, True),
                           receipt=lambda: observed.append(checkout()), expected_stdout=b'')
        check(status == (0 if clean else 128, 0) and not r.errors, (case, status, r.errors, r.gated_stderr))
        check(observed == [checkout()] and not list(r.dot.rglob('*.lock')), case)
        if clean:
            check(r.oid('topic') == r.a, case)
        else:
            reason = (b'HEAD changed during update' if case == 'leave' and not table
                      else b'checkout changed during branch creation')
            check(reason in r.gated_stderr, (case, r.gated_stderr))
            check(r.run('show-ref --exists refs/heads/topic').returncode == 2, case)
            check(r.run('reflog exists refs/heads/topic').returncode == 1, case)
        r.git('fsck --full --strict')


def recursive_preparation(base, trace, table, algorithm):
    # The parent and beta are already prepared when alpha starts taking locks.
    for case, peer in (
        ('parent', 'checkout -q topic'),
        ('unborn', 'checkout -q --orphan topic'),
        ('inherit', 'config --add branch.main.merge refs/heads/peer'),
        ('sibling', '-C beta config --add branch.main.merge refs/heads/peer'),
        ('child', '-C beta checkout -q topic'),
        ('deinit', 'submodule deinit -q -f beta'),
        ('unrelated', 'config other.key keep'),
    ):
        if table and case in ('parent', 'unborn'):
            continue  # The parent stack lock excludes the peer HEAD writer.
        r = Repo(base / case, FORI, trace, table, algorithm=algorithm)
        if FORI == r.upstream:
            return
        # Only a files child allows a concurrent checkout under its branch lock.
        child_table = table and case != 'child'
        fmt = 'reftable' if child_table else 'files'
        r.env['GIT_DEFAULT_REF_FORMAT'] = fmt
        for sub in ('alpha', 'beta'):
            r.git('-c protocol.file.allow=always submodule add -q ./ ' + sub)
            check(r.git(f'-C {sub} rev-parse --show-ref-format') == fmt.encode(), sub)
        r.git('commit -qm register')
        r.git('config submodule.propagateBranches true')
        for prefix in ('', '-C alpha ', '-C beta '):
            if case != 'unborn' or prefix:
                r.git(prefix + 'branch topic HEAD~')
            r.git(prefix + 'config branch.main.remote .')
            r.git(prefix + 'config branch.main.merge refs/heads/other')
        slot = 'refs/heads/topic.lock'
        child_lock = 'reftable/tables.list.lock' if child_table else slot
        gate = 'create ' + str(r.dot / 'modules/alpha' / child_lock)
        held = ('reftable/tables.list.lock' if table else slot, 'modules/beta/' + child_lock)
        clean = case == 'unrelated'
        observed = []

        def state():
            image = []
            for directory in ('.git', '.git/modules/alpha', '.git/modules/beta'):
                git = '--git-dir=' + directory + ' '
                image.append((r.git(git + 'show-ref'), r.git(git + 'symbolic-ref HEAD'),
                              r.git(git + 'reflog show --all --format=%gD:%H:%gs'),
                              (r.root / directory / 'config').read_bytes()))
            return image

        status = r.overlap('branch --recurse-submodules -ftinherit topic main', gate, peer, held=held,
                           pause_candidate=True, success=(clean, True), receipt=lambda: observed.append(state()))
        check(status == (0 if clean else 128, 0) and not r.errors, (case, status, r.errors, r.gated_stderr))
        if clean:
            check(r.oid('topic') == r.oid('main') and r.git('config other.key') == b'keep', case)
            for sub in ('alpha', 'beta'):
                check(r.git(f'-C {sub} rev-parse topic') == r.git(f'rev-parse main:{sub}'), sub)
        else:
            reasons = {'parent': b'cannot force update', 'unborn': b'checkout changed during branch creation',
                       'child': b'submodule branch became occupied', 'deinit': b'submodule changed during branch creation'}
            check(reasons.get(case, b'branch configuration changed during inheritance') in r.gated_stderr,
                  (case, r.gated_stderr))
            check(observed == [state()], (case, 'published stale branch or tracking config'))
        check(not list(r.dot.rglob('*.lock')), case)
        r.git('fsck --full --strict')


def origin_races(base, trace, table, algorithm):
    # Keep the destination fixed while changing only the selected source.
    for case, command, peer in (
        ('head', 'tag -f release', 'checkout -q other'),
        ('same-tip', 'tag -f release HEAD', 'checkout -q twin'),
        ('annotated', 'tag -fm replace release main', 'update-ref refs/heads/main HEAD~'),
        ('ambiguous', 'tag -f release main', 'tag main HEAD~'),
        ('alias', 'tag -f release alias', 'symbolic-ref refs/heads/alias refs/heads/twin'),
        ('ancestor', 'tag -f release main~', 'update-ref refs/heads/main HEAD~'),
        ('tree', 'tag -f release main^{tree}', 'update-ref refs/heads/main HEAD~'),
        ('path', 'tag -f release main:one', 'update-ref refs/heads/main HEAD~'),
        ('same-blob', 'tag -f release main:two', 'update-ref refs/heads/main HEAD~'),
        ('removed', 'tag -f release twin', 'branch -D twin'),
        ('push', 'tag -f release main@{p}', 'config push.default nothing'),
        ('previous', 'tag -f release @{-1}', 'checkout -q other'),
        ('log', 'tag -f release main@{1}', 'update-ref -m peer refs/heads/main HEAD~'),
        ('tracking', 'tag -f release @{u}', 'config branch.main.merge refs/heads/other'),
        ('link', 'tag -f link main', 'update-ref refs/heads/main HEAD~'),
        ('force', 'branch -f release main~', 'update-ref refs/heads/main HEAD~'),
        ('peeled', 'branch -f release main^{commit}', 'update-ref refs/heads/main HEAD~'),
        ('left', 'branch -f release twin...main', 'branch -f twin HEAD~'),
        ('right', 'branch -f release main...twin', 'branch -f twin HEAD~'),
        ('implicit', 'branch -f release ...twin', 'checkout -q other'),
        ('upstream', 'branch -f release @{u}', 'config branch.main.merge refs/heads/other'),
        ('literal', 'tag -f release OID', 'checkout -q other'),
        ('unrelated', 'tag -f release main', 'branch -f twin HEAD~'),
        ('stable', 'branch -f release main~', 'branch -f twin HEAD~'),
    ):
        r = Repo(base / case, FORI, trace, table, algorithm=algorithm)
        if FORI == r.upstream:
            return
        r.git('branch other')
        (r.root / 'one').write_bytes(b'changed\n')
        r.git('commit -qam third')
        tip = r.oid()
        r.git('branch twin')
        r.git('symbolic-ref refs/heads/alias refs/heads/main')
        r.git('config branch.main.remote .')
        r.git('config branch.main.merge refs/heads/twin')
        if case == 'push':
            r.git('config push.default upstream')
        if case == 'previous':
            r.git('checkout -q twin')
            r.git('checkout -q main')
        tag = command.startswith('tag ')
        if tag:
            r.git('tag --create-reflog release HEAD~2')
            r.git('symbolic-ref refs/tags/link refs/tags/release')
        else:
            r.git('branch release HEAD~2')
        ref = 'refs/tags/release' if tag else 'refs/heads/release'
        gate = 'create ' + ('tables.list.lock' if table else ref + '.lock')
        success = case in ('literal', 'unrelated', 'stable')
        observed = []

        def state():
            return (r.git('for-each-ref --format=%(refname):%(objectname):%(symref)'),
                    r.git('symbolic-ref HEAD'), r.git('reflog show --format=%H:%gs ' + ref),
                    (r.dot / 'config').read_bytes())

        status = r.overlap(command.replace('OID', tip), gate, peer, pause_candidate=True,
                           success=(success, True), receipt=lambda: observed.append(state()),
                           expected_stdout=None if success else b'')
        check(status == (0 if success else 128, 0) and not r.errors, (case, status, r.errors, r.gated_stderr))
        if success:
            check(r.oid(ref) == (r.b if case == 'stable' else tip), case)
        else:
            reason = b'tag target changed' if tag else b'branch starting point changed'
            check(reason in r.gated_stderr, (case, r.gated_stderr))
            check(observed == [state()] and r.oid(ref) == r.a, case)
        check(not list(r.dot.rglob('*.lock')), case)
        r.git('fsck --full --strict')


def tag_editor_origin(base, table, algorithm):
    from select import select
    import subprocess as sp
    from overlap import argv

    r = Repo(base, FORI, {}, table, algorithm=algorithm)
    if FORI == r.upstream:
        return
    r.git('tag --create-reflog release HEAD~')
    r.git('branch other HEAD~')
    r.env['GIT_EDITOR'] = 'printf ready; read answer; printf "release notes\\n" >"$1"; :'
    with sp.Popen(argv(FORI, 'tag -fa release'), cwd=r.root, env=r.env, bufsize=0,
                  stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.PIPE) as p:
        try:
            check(select([p.stdout], [], [], 10)[0] and p.stdout.read(5) == b'ready', 'tag editor')
            r.git('checkout -q other')
            before = r.git('show-ref --head'), r.git('reflog show --format=%H:%gs refs/tags/release')
            out, err = p.communicate(b'ok\n', timeout=10)
        finally:
            if p.poll() is None:
                p.kill()
    check(p.returncode == 128 and not out and b'tag target changed' in err, (p.returncode, out, err))
    check(before == (r.git('show-ref --head'), r.git('reflog show --format=%H:%gs refs/tags/release')), 'tag changed')
    check((r.dot / 'TAG_EDITMSG').read_bytes() == b'release notes\n', 'lost edited notes')
    check(not list(r.dot.rglob('*.lock')), 'tag lock leaked')
    r.git('fsck --full --strict')


def overwrite_races(base, trace, table, algorithm):
    for case, command, peer in (
        ('start-shadow', 'branch -f topic source', 'tag source'),
        ('start-new', 'branch topic source', 'tag source HEAD~'),
        ('start-id', 'branch -f topic source', 'update-ref refs/heads/source HEAD'),
        ('start-link', 'branch -ft topic alias', 'symbolic-ref refs/heads/alias refs/heads/other'),
        ('start-head', 'branch -f topic', 'checkout -q other'),
        ('checkout', 'branch -f topic HEAD~', 'checkout -q topic'),
        ('advance', 'branch -f topic HEAD~', 'update-ref -m advance refs/heads/topic HEAD'),
        ('removed', 'branch -f topic HEAD~', 'branch -D topic'),
        ('redirect', 'branch -f topic HEAD~', 'symbolic-ref refs/heads/topic refs/heads/main'),
        ('chain', 'branch -f topic HEAD~', 'symbolic-ref refs/heads/mid refs/heads/other'),
        ('holder', 'branch -f topic HEAD~', 'checkout -q dest'),
        ('dangling', 'branch topic HEAD~', 'symbolic-ref refs/heads/topic refs/heads/absent'),
        ('mark-reset', 'branch -f main@{u} HEAD~', 'tag topic'),
        ('mark-delete', 'branch -D main@{u}', 'tag topic'),
        ('mark-config', 'branch -f main@{u} HEAD~', 'config branch.main.merge refs/heads/other'),
        ('mark-via', 'branch -f @{u} HEAD~', 'symbolic-ref refs/heads/alias refs/heads/other'),
        ('mark-drop', 'branch -D @{u} twin', 'symbolic-ref refs/heads/alias refs/heads/other'),
        ('mark-push', 'branch -f @{p} HEAD~', 'config push.default nothing'),
        ('mark-publish', 'branch -f HEAD@{push} HEAD~', 'config branch.main.pushRemote other'),
        ('mark-suffix', 'branch -f @{u}pic HEAD~', 'config branch.main.merge refs/heads/other'),
        ('mark-history', 'branch -f @{-1}@{u} HEAD~', 'checkout -q other'),
        ('mark-head', 'branch -f @{u} HEAD~', 'checkout -q other'),
        ('mark-head-delete', 'branch -D HEAD@{u}', 'checkout -q other'),
        ('prior-delete', 'branch -D @{-+1}', 'checkout -q other'),
        ('suffix-delete', 'branch -D main@{u}pic', 'config branch.main.merge refs/heads/other'),
        ('tag-reset', 'tag -f topic HEAD~', 'symbolic-ref refs/tags/topic refs/heads/main'),
        ('tag-drop', 'tag -d topic twin', 'update-ref -m moved refs/tags/topic HEAD~'),
        ('tag-alias', 'tag -d topic twin', 'symbolic-ref refs/tags/topic refs/heads/main'),
        ('tag-link-direct', 'tag -d topic twin', 'update-ref --no-deref refs/tags/topic HEAD'),
        ('tag-link-redirect', 'tag -d topic twin', 'symbolic-ref refs/tags/topic refs/tags/other'),
        ('tag-link-middle', 'tag -d topic twin', 'symbolic-ref refs/tags/mid refs/tags/other'),
        ('tag-link-tip', 'tag -d topic twin', 'update-ref -m moved refs/tags/base HEAD~'),
        ('tag-link-force', 'tag -f topic HEAD~', 'update-ref --no-deref refs/tags/topic HEAD'),
        ('tag-link-via', 'tag -f topic HEAD~', 'symbolic-ref refs/tags/mid refs/tags/other'),
        ('tag-link-branch', 'tag -f topic HEAD~', 'symbolic-ref refs/tags/mid refs/heads/main'),
        ('tag-link-advance', 'tag -f topic HEAD~', 'update-ref -m moved refs/tags/base HEAD~'),
        ('tag-link-fill', 'tag topic HEAD~', 'tag --create-reflog base'),
        ('child-checkout', 'branch --recurse-submodules -f topic HEAD', '-C sub checkout -q topic'),
        ('child-alias', 'branch --recurse-submodules -f topic HEAD',
         '-C sub symbolic-ref refs/heads/topic refs/heads/other'),
        ('child-inherit', 'branch --recurse-submodules -ftinherit topic main',
         '-C sub config --add branch.main.merge refs/heads/peer'),
    ):
        r = Repo(base / case, FORI, trace, table, algorithm=algorithm)
        child = case.startswith('child-')
        tag = case.startswith('tag-')
        if child:
            r.git('-c protocol.file.allow=always submodule add -q ./ sub')
            r.git('commit -qm register')
            r.git('config submodule.propagateBranches true')
            r.git('-C sub branch topic HEAD~')
            r.git('-C sub branch other HEAD~')
            r.git('branch topic HEAD~')
        elif tag:
            for name in ('topic', 'twin'):
                r.git('tag --create-reflog ' + name)
            if case.startswith('tag-link-'):
                if case != 'tag-link-fill':
                    r.git('tag --create-reflog base')
                r.git('symbolic-ref refs/tags/other refs/tags/base')
                r.git('symbolic-ref refs/tags/mid refs/tags/base')
                r.git('symbolic-ref refs/tags/topic refs/tags/mid')
        elif case.startswith('start-'):
            if case != 'start-new':
                r.git('branch topic')
            r.git('branch source HEAD~')
            r.git('branch other HEAD' if case == 'start-head' else 'branch other HEAD~')
            if case == 'start-link':
                r.git('symbolic-ref refs/heads/alias refs/heads/source')
        elif case in ('chain', 'holder'):
            r.git('branch other')
            r.git('branch dest')
            r.git('symbolic-ref refs/heads/mid refs/heads/dest')
            r.git('symbolic-ref refs/heads/topic refs/heads/mid')
        elif case != 'dangling':
            r.git('branch topic HEAD~' if case == 'advance' else 'branch topic')
            if case == 'prior-delete':
                r.git('branch other')
                r.git('checkout -q topic')
                r.git('checkout -q main')
            if case == 'suffix-delete':
                r.git('branch to')
                r.git('config branch.main.remote .')
                r.git('config branch.main.merge refs/heads/to')
            if case.startswith('mark-'):
                r.git('config branch.main.remote .')
                r.git('config branch.main.merge refs/heads/topic')
                if case in ('mark-via', 'mark-drop'):
                    r.git('branch other')
                    r.git('branch twin')
                    r.git('symbolic-ref refs/heads/alias refs/heads/topic')
                    r.git('config branch.main.merge refs/heads/alias')
                if case in ('mark-push', 'mark-publish'):
                    r.git('config push.default current')
                    r.git('config remote...fetch refs/heads/main:refs/heads/topic')
                if case == 'mark-suffix':
                    r.git('branch to')
                    r.git('config branch.main.merge refs/heads/to')
                if case in ('mark-head', 'mark-head-delete'):
                    r.git('branch --track other topic')
                if case == 'mark-history':
                    r.git('branch other')
                    r.git('config branch.main.merge refs/heads/other')
                    r.git('checkout -qb source --track topic')
                    r.git('checkout -q main')
        slot = 'refs/tags/topic' if tag else 'refs/heads/topic'
        gate = 'create ' + ('tables.list.lock' if table else slot + '.lock')

        def state():
            if case == 'dangling':
                # The peer deliberately leaves a missing referent. Compare its exact diagnostic too.
                report = r.run('fsck --full --strict')
                check(report.returncode == 2 and b'refs/heads/topic' in report.stderr, report.stderr)
                return (r.git('symbolic-ref --no-recurse ' + slot), r.git('show-ref'),
                        r.git('reflog show --all --format=%gD:%H:%gs'), report.stdout, report.stderr)
            result = [r.snapshot(), (r.dot / 'config').read_bytes()]
            if child:
                result.append(r.snapshot(r.root / 'sub'))
                result.append((r.dot / 'modules/sub/config').read_bytes())
            result.append({p.relative_to(r.dot): p.read_bytes()
                           for directory in ('logs', 'refs', 'reftable', 'modules/sub/logs', 'modules/sub/refs')
                           for p in (r.dot / directory).rglob('*') if p.is_file() and not p.name.endswith('.lock')})
            return result

        saved = []
        r.overlap(command, gate, peer, pause_candidate=True, success=(False, True),
                  receipt=lambda: saved.append(state()), expected_stdout=b'')
        after = state()
        check(not r.errors and saved == [after], (case, r.errors))
        if case == 'mark-push':
            # A fetch mapping can point at a branch alias that escapes into tags.
            r.git('tag --create-reflog keep')
            r.git('symbolic-ref refs/heads/topic refs/tags/keep')
            before = state()
            p = r.run('-c push.default=current branch -f @{p} HEAD~', exe=FORI)
            check(p.returncode == 128 and not p.stdout and b'outside refs/heads' in p.stderr, p)
            check(state() == before and not r.errors, (case, r.errors))
        if case == 'tag-link-branch':
            # Refuse an existing cross-namespace chain before writing even a tag object.
            p = r.run('tag -fm blocked topic HEAD~', exe=FORI)
            check(p.returncode == 128 and not p.stdout and b'outside refs/tags' in p.stderr, p)
            check(state() == after and not r.errors, (case, r.errors))
        if case == 'dangling':
            check(after[0] == b'refs/heads/absent', case)
            r.git('update-ref refs/heads/absent HEAD')
            r.git('fsck --full --strict')
        check(not list(r.dot.rglob('*.lock')), case)


def destination_hooks(base, trace, algorithm):
    for packed in (False, True):
        phases = (['preparing', 'preparing', 'prepared', 'prepared'] if packed
                  else ['preparing', 'aborted', 'prepared'])
        cases = ['allow', 'source', 'target', 'late', 'install', 'new-prepared', 'new-committed']
        if packed:
            cases.append('cleanup')
        cases.extend(i for i, phase in enumerate(phases, 1) if phase != 'aborted')
        for case in cases:
            r = Repo(base / str(packed) / str(case), FORI, trace, False, algorithm=algorithm)
            if FORI == r.upstream:
                return  # Native prepublication and rollback guarantees.
            fresh = case in ('new-prepared', 'new-committed')
            r.git('branch source')
            if not fresh:
                r.git('branch target HEAD~')
            third = r.commit('third')
            r.git('config branch.source.description preserve')
            if packed:
                r.git('pack-refs --all')
            hook = r.dot / 'hooks/reference-transaction'
            hook.write_text('''#!/bin/sh
read old new ref || exit 1
echo "$1 $old $new $ref" >>events
if test "$ref" = refs/heads/target; then
    echo "$1" >>dest
    test "$(wc -l <dest)" -ne "$VETO" || exit 1
    if test "$1" = prepared && test ! -e written; then
        case "$PEER" in
            source|target) echo "$TIP" >.git/refs/heads/"$PEER"; touch written ;;
        esac
    fi
elif test "$ref" = refs/heads/source; then
    case "$PEER:$1" in
        late:committed|new-prepared:prepared|new-committed:committed) echo "$TIP" >.git/refs/heads/target ;;
    esac
fi
exit 0
''')
            hook.chmod(0o755)
            r.env.update(VETO=str(case if isinstance(case, int) else 0), PEER=str(case), TIP=third)
            before = r.snapshot()
            logs = r.dot / 'logs/refs/heads'
            history = {p.name: p.read_bytes() for p in logs.iterdir()}
            config = (r.dot / 'config').read_bytes()
            command = 'branch -M source target'
            if case in ('install', 'cleanup'):
                events, hit = r.base / 'io', r.base / 'hit'
                events.touch()
                path = r.dot / ('packed-refs' if case == 'cleanup' else 'refs/heads/target')
                with patch.dict(r.env, trace, OV_IO_LOG=str(events), OV_IO_OP='rename', OV_IO_LEAF=str(path),
                                OV_IO_NTH='2' if case == 'cleanup' else '1', OV_IO_ERR=str(errno.EIO),
                                OV_IO_HIT=str(hit)):
                    p = r.run(command, exe=FORI)
                check(hit.is_dir(), (case, p))
            else:
                p = r.run(command, exe=FORI)
            check(p.returncode == (0 if case == 'allow' else 128) and not p.stdout, (case, p))
            rows = [line.split() for line in (r.root / 'events').read_text().splitlines()]
            zero = '0' * len(r.a)
            target = [row for row in rows if row[-1] == 'refs/heads/target']
            if fresh:
                expected = []
            elif isinstance(case, int):
                expected = phases[:case] + ['aborted'] * (2 if packed and case == 4 else 1)
                check(f"in '{phases[case - 1]}' phase".encode() in p.stderr, (case, p))
            elif case == 'cleanup':
                expected = phases + ['aborted', 'committed']
            else:
                expected = phases + ['committed' if case == 'allow' else 'aborted'] * (2 if packed else 1)
            check(target == [[phase, zero, zero, 'refs/heads/target'] for phase in expected], (case, rows))
            if case in ('allow', 'cleanup'):
                check(r.oid('target') == r.b and not r.git('branch --list source'), case)
                check(r.git('config branch.target.description') == b'preserve', case)
            else:
                check({p.name: p.read_bytes() for p in logs.iterdir()} == history, case)
                check((r.dot / 'config').read_bytes() == config, case)
                if fresh or case in ('source', 'target', 'late'):
                    check(r.oid('source') == (third if case == 'source' else r.b), case)
                    check(r.oid('target') == (r.a if case == 'source' else third), case)
                else:
                    check(before == r.snapshot(), (case, 'changed repository'))
                if isinstance(case, int) or case in ('source', 'target'):
                    check(all(row[0] != 'committed' for row in rows), (case, rows))
            check(not list(r.dot.rglob('*.lock')) and not list(logs.parent.glob('.tmp-*-log')), case)
            check(not (r.dot / 'packed-refs.new').exists() and not r.errors, (case, r.errors))
            r.git('fsck --full --strict')


def source_veto(base, trace, algorithm):
    for phase in ('preparing', 'prepared'):
        r = Repo(base / phase, FORI, trace, False, algorithm=algorithm)
        hook = r.dot / 'hooks/reference-transaction'
        hook.write_text('#!/bin/sh\ncat >>trace\ntest "$1" != ' + phase + '\n')
        hook.chmod(0o755)
        log = r.dot / 'logs/refs/heads/main'
        before = r.snapshot(), log.read_bytes()
        p = r.run('branch -m main moved', exe=FORI)
        error = f"fatal: in '{phase}' phase, update aborted by the reference-transaction hook\n"
        check(p.returncode == 128 and p.stderr == error.encode(), p)
        check(b' HEAD\n' not in (r.root / 'trace').read_bytes(), phase)
        check(before == (r.snapshot(), log.read_bytes()) and not r.errors, (phase, r.errors))
        check(not list(r.dot.rglob('*.lock')) and not (r.dot / 'logs/refs/.tmp-renamed-log').exists(), phase)


def deletion_config(base, trace, table, algorithm):
    gate = 'create ' + ('tables.list.lock' if table else 'refs/heads/topic.lock')
    ordinary = 'branch -d topic twin'
    bulk = 'branch --delete-merged main'
    push = 'branch --delete-merged=@{p}'
    direct = 'branch -D @{push} twin'
    for case, command, peer in (
        ('merge', ordinary, 'config branch.topic.merge refs/heads/older'),
        ('remote', ordinary, 'config branch.topic.remote team'),
        ('mapping', ordinary, 'config remote.team.fetch refs/heads/main:refs/remotes/team/older'),
        ('local-mapping', ordinary, 'config remote...fetch refs/heads/main:refs/heads/older'),
        ('local-publish', bulk, 'config remote...push refs/heads/topic:refs/heads/main'),
        ('include', ordinary, 'config --file ../upstream branch.topic.merge refs/heads/older'),
        ('worktree', ordinary, 'config --worktree branch.topic.merge refs/heads/older'),
        ('force', 'branch -D topic twin', 'config branch.topic.description peer'),
        ('veto', bulk, 'config branch.topic.deleteMerged false'),
        ('push-default', push, 'config push.default nothing'),
        ('push-implicit', push, 'config remote.second.url ../second'),
        ('push-branch', push, 'config branch.main.pushRemote second'),
        ('push-head', push, 'symbolic-ref HEAD refs/heads/survivor'),
        ('direct-policy', direct, 'config push.default nothing'),
        ('direct-implicit', direct, 'config remote.second.url ../second'),
        ('direct-map', direct, 'config remote.team.fetch refs/heads/main:refs/heads/survivor'),
        ('direct-branch', direct, 'config branch.main.pushRemote second'),
        ('direct-head', direct, 'symbolic-ref HEAD refs/heads/survivor'),
        ('direct-shadow', direct, 'tag topic'),
        ('direct-order', 'branch -d absent @{p} twin', 'update-ref refs/heads/absent HEAD'),
        ('mark-namespace', 'branch -D topic twin main@{u}@{u}', 'config branch.main.remote team'),
        ('direct-url', direct, 'config --unset url.../team.insteadOf'),
        ('direct-legacy', direct, 'config --file .git/remotes/team remote.team.url ../other'),
        ('dependent', bulk, 'config branch.survivor.merge refs/heads/topic'),
        ('unset', bulk, 'config --unset branch.twin.merge'),
        ('unrelated', ordinary, 'config branch.survivor.description peer'),
        ('late-key', ordinary, 'config branch.twin.description peer'),
        ('late-value', bulk, 'config --add branch.topic.merge refs/heads/main'),
        ('late-reborn', ordinary, 'branch topic HEAD~'),
        ('late-other', bulk, 'config branch.survivor.description peer'),
    ):
        r = Repo(base / case, FORI, trace, table, algorithm=algorithm)
        r.git('branch older HEAD~')
        r.git('branch survivor')
        r.git('branch --track topic main')
        r.git('branch --track twin main')
        if case == 'local-publish':
            r.git('config remote...fetch refs/heads/*:refs/heads/*')
        if case in ('remote', 'mapping'):
            r.git('update-ref refs/remotes/team/older HEAD~')
            r.git('update-ref refs/remotes/team/main ' + ('HEAD' if case == 'mapping' else 'HEAD~'))
            r.git('config remote.team.fetch refs/heads/*:refs/remotes/team/*')
            if case == 'mapping':
                r.git('config branch.topic.remote team')
        if case in ('include', 'worktree'):
            r.git('config --unset branch.topic.merge')
            if case == 'include':
                r.git('config include.path ../../upstream')
                r.git('config --file ../upstream branch.topic.merge refs/heads/main')
            else:
                r.git('config extensions.worktreeConfig true')
                r.git('config --worktree branch.topic.merge refs/heads/main')
        if case == 'mark-namespace':
            # A local first mark consumes the suffix. A remote one exposes the fatal second mark.
            r.git('config branch.main.remote .')
            r.git('config branch.main.merge refs/heads/survivor')
            r.git('config remote.team.fetch refs/heads/*:refs/remotes/team/*')
        if case == 'direct-legacy':
            (r.dot / 'remotes').mkdir(exist_ok=True)
        if case == 'direct-order':
            r.git('config branch.absent.remote .')
            r.git('config branch.absent.merge refs/heads/main')
        if case == 'direct-url':
            r.git('config remote.team.url ../team')
            r.git('config branch.main.pushRemote publish')
            r.git('config url.../team.insteadOf publish')
        if case.startswith('direct-'):
            r.git('config push.default current')
            r.git('config remote.team.fetch refs/heads/main:refs/heads/topic')
        if command == push:
            r.git('config push.default current')
            r.git('config remote.team.fetch refs/heads/main:refs/heads/main')
        if case == 'dependent':
            r.git('config branch.survivor.remote .')
        late = case.startswith('late-')
        success = case in ('unrelated', 'late-other')
        saved = []

        def state():
            files = [r.dot / 'config', r.dot / 'config.worktree', r.base / 'upstream', r.dot / 'remotes/team']
            for directory in ('logs', 'refs', 'reftable'):
                files.extend((r.dot / directory).rglob('*'))
            return {p: p.read_bytes() for p in files if p.is_file() and not p.name.endswith('.lock')}

        status = r.overlap(command, 'create config.lock' if late else gate, peer, pause_candidate=True,
                           success=(success, True), receipt=lambda: saved.append(state()))
        check(status == (0 if success else 128, 0) and not r.errors, (case, status, r.errors))
        if case in ('push-head', 'direct-head'):
            check(r.git('symbolic-ref HEAD') == b'refs/heads/survivor', case)
        if success:
            check(r.git('config branch.survivor.description') == b'peer', case)
            check(r.run('config --get-regexp ^branch[.](topic|twin)[.]').returncode == 1, case)
        else:
            check(saved == [state()], case)
        for branch in ('topic', 'twin'):
            if case == 'late-reborn' and branch == 'topic':
                check(r.oid(branch) == r.a, case)
            elif late or success:
                check(r.run('show-ref --verify --quiet refs/heads/' + branch).returncode == 1, case)
            else:
                check(r.oid(branch) == r.b, case)
        check(not list(r.dot.rglob('*.lock')), case)
        r.git('fsck --full --strict')


    # Keep all sections if the committed hook rewrites even one multivalued key.
    for change, replacement in (('empty', b'flag =\nflag = second\n'),
                                ('order', b'flag = second\nflag\n'),
                                ('remove', b'flag\n')):
        r = Repo(base / change, FORI, trace, table, algorithm=algorithm)
        r.git('branch --track topic main')
        r.git('branch --track twin main')
        config = r.dot / 'config'
        prefix = config.read_bytes() + b'[branch "twin"]\n'
        config.write_bytes(prefix + b'flag\nflag = second\n')
        peer = prefix + replacement
        (r.root / 'peer').write_bytes(peer)
        hook = r.dot / 'hooks/reference-transaction'
        hook.write_bytes(b'#!/bin/sh\ncat >/dev/null\nif test "$1" = committed; then mv peer .git/config; fi\n')
        hook.chmod(0o755)
        p = r.run(ordinary, exe=FORI)
        check(p.returncode == 128 and not p.stdout and b'branch deletion was published' in p.stderr, p)
        check(b'branch configuration changed during cleanup' in p.stderr, p)
        check(config.read_bytes() == peer and not list(r.dot.rglob('*.lock')), change)
        check(r.git('for-each-ref --format=%(refname) refs/heads') == b'refs/heads/main', change)
        r.git('fsck --full --strict')


def current_reservations(base, table, algorithm):
    for case in ('self', 'checkout', 'peer', 'bisect'):
        r = Repo(base / case, FORI, {}, table, algorithm=algorithm)
        r.git('branch mid')
        r.commit('third')
        r.git('checkout -qb topic ' + r.a)
        r.commit('other')
        r.git('checkout -q main')
        r.env['GIT_SEQUENCE_EDITOR'] = 'printf "break\\n" >>"$1"; :'
        r.run('rebase -i --update-refs topic', exe=FORI).check_returncode()
        saved = (r.dot / 'rebase-merge/update-refs').read_bytes()
        name, old, new = saved.splitlines()
        check(name == b'refs/heads/mid' and old.decode() == r.b and new != old, case)
        if case == 'checkout':
            r.git('worktree add -q -f ../peer mid')
        elif case == 'peer':
            r.git('worktree add -q --detach ../peer')
            journal = r.dot / 'worktrees/peer/rebase-merge'
            journal.mkdir()
            (journal / 'update-refs').write_bytes(saved)
        elif case == 'bisect':
            (r.dot / 'BISECT_LOG').touch()
            (r.dot / 'BISECT_START').write_bytes(b'mid\n')
        log = 'reflog show --format=%H:%gs mid'
        before = r.git(log)
        result = r.run('rebase --continue', exe=FORI)
        if case == 'self':
            check(not result.returncode and r.oid('mid') == new.decode(), result)
        else:
            check(result.returncode and r.oid('mid') == r.b and r.git(log) == before, (case, result))
            if case == 'peer':
                check((journal / 'update-refs').read_bytes() == saved, case)
        r.git('fsck --full --strict')


def description_peer(base, table, algorithm):
    from select import select
    import subprocess as sp
    from overlap import argv

    for case, operand, peer in (
        ('moved', 'topic', 'branch -m topic moved'),
        ('checkout', '', 'checkout -q other'),
        ('previous', '@{-1}', 'checkout -q other'),
        ('tracking', '@{u}', 'config branch.main.merge refs/heads/other'),
        ('push', 'main@{p}', 'config push.default nothing'),
        ('redirect', 'alias', 'symbolic-ref refs/heads/alias refs/heads/other'),
        ('tip', 'topic', 'update-ref refs/heads/topic HEAD~'),
        ('conflict', 'topic', 'config branch.topic.description peer'),
        ('unrelated', 'topic', 'config branch.other.description peer'),
    ):
        r = Repo(base / case, FORI, {}, table, algorithm=algorithm)
        r.git('checkout -qb topic')
        r.git('checkout -q main')
        r.git('branch other')
        if case == 'redirect':
            r.git('symbolic-ref refs/heads/alias refs/heads/topic')
        r.git('config branch.main.remote .')
        r.git('config branch.main.merge refs/heads/topic')
        r.git('config push.default upstream')
        r.env['GIT_EDITOR'] = 'printf ready; read answer; printf "edited\\n" >"$1"; :'
        command = ('branch --edit-description ' + operand).rstrip()
        with sp.Popen(argv(FORI, command), cwd=r.root, env=r.env, bufsize=0,
                      stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.PIPE) as p:
            try:
                check(select([p.stdout], [], [], 10)[0] and p.stdout.read(5) == b'ready', case)
                r.git(peer)
                config = (r.dot / 'config').read_bytes()
                refs = r.git('show-ref --head')
                out, err = p.communicate(b'ok\n', timeout=10)
            finally:
                if p.poll() is None:
                    p.kill()
        check(not out and r.git('show-ref --head') == refs, case)
        if case == 'redirect':
            check(r.git('symbolic-ref refs/heads/alias') == b'refs/heads/other', case)
        if case in ('checkout', 'previous'):
            check(r.git('symbolic-ref HEAD') == b'refs/heads/other', case)
        if case == 'unrelated':
            check(not p.returncode and not err, case)
            check(r.git('config branch.topic.description') == b'edited', case)
            check(r.git('config branch.other.description') == b'peer', case)
        else:
            check(p.returncode == 128 and b'changed' in err, (case, p.returncode, err))
            check((r.dot / 'config').read_bytes() == config, case)
        check(not list(r.dot.rglob('*.lock')), case)
        r.git('fsck --full --strict')


def inheritance_races(base, trace, table, algorithm):
    gate = 'create ' + ('tables.list.lock' if table else 'refs/heads/child.lock')
    for case, peer in (
        ('source', 'config --add branch.parent.merge refs/heads/peer'),
        ('include', 'config --file .git/tracking branch.parent.merge refs/heads/peer'),
        ('policy', 'config branch.autoSetupRebase always'),
        ('destination', 'config branch.child.remote peer'),
        ('late-source', 'config --add branch.parent.merge refs/heads/peer'),
        ('late-remote', 'config branch.parent.remote peer'),
        ('late-policy', 'config branch.autoSetupMerge false'),
        ('late-destination', 'config branch.child.merge refs/heads/peer'),
        ('other', 'config branch.parent.description peer'),
    ):
        r = Repo(base / case, FORI, trace, table, algorithm=algorithm)
        r.git('branch parent HEAD~')
        r.git('branch child HEAD')
        r.git('config branch.autoSetupMerge inherit')
        r.git('config branch.parent.remote .')
        r.git('config branch.parent.merge refs/heads/main')
        r.git('config --file .git/tracking branch.parent.merge refs/heads/second')
        r.git('config include.path tracking')
        late = case.startswith('late-')
        success = case == 'other'
        saved = []

        def state():
            files = [r.dot / 'config', r.dot / 'tracking']
            for directory in ('logs', 'refs', 'reftable'):
                files.extend((r.dot / directory).rglob('*'))
            return {p: p.read_bytes() for p in files if p.is_file() and not p.name.endswith('.lock')}

        status = r.overlap('branch -qf child parent', 'create config.lock' if late else gate, peer,
                           pause_candidate=True, success=(success, True), expected_stdout=b'',
                           receipt=lambda: saved.append(state()))
        check(status == (0 if success else 128, 0) and not r.errors, (case, status, r.errors))
        if success:
            check(r.git('config branch.parent.description') == b'peer', case)
            check(r.git('config --get-all branch.child.merge') == b'refs/heads/main\nrefs/heads/second', case)
        else:
            check(saved == [state()], case)
        # A late conflict preserves both the already committed reset and the peer's config.
        check(r.oid('child') == (r.a if late or success else r.b), case)
        check(not list(r.dot.rglob('*.lock')), case)
        r.git('fsck --full --strict')


def literal_upstream_races(base, trace, table, algorithm):
    branch = 'refs/heads/victim'
    gate = 'create ' + ('tables.list.lock' if table else branch + '.lock')

    def fixture(case, label):
        r = Repo(base / case, FORI, trace, table, algorithm=algorithm)
        r.git('branch victim')
        r.git(['branch', label])
        r.git('config branch.victim.remote .')
        r.git(['config', 'branch.victim.merge', label])
        r.git('config core.warnAmbiguousRefs false')
        return r

    def state(r):
        return (r.git('show-ref --head'), r.git('reflog show --format=%H:%gs ' + branch),
                (r.dot / 'config').read_bytes())

    # The branch alone justifies deletion at planning time. A new higher-priority
    # literal must invalidate both ordinary and bulk plans before publication.
    for kind, label in [('root', 'résumé'), ('nested', '\u5730\u57df/base'), ('dot', 'area./base'),
                        ('at', '@/base'), ('symbol', '\U0001f332')]:
        for bulk in (False, True):
            r = fixture(f'{kind}-{bulk}', label)
            before = state(r)
            cmd = ['branch', '--delete-merged=refs/heads/' + label] if bulk else ['branch', '-d', 'victim']
            status = r.overlap(cmd, gate, ['update-ref', label, 'HEAD~'], pause_candidate=True, success=(False, True))
            check(status == (128, 0) and not r.errors, (kind, bulk, status, r.errors))
            check(state(r) == before and r.oid(label) == r.a, (kind, bulk, 'lost peer or victim'))
            check(not list(r.dot.rglob('*.lock')), (kind, bulk, 'leftover lock'))
            r.git('fsck --full --strict')

    # The selected name itself can remain unchanged while its raw tip moves.
    for warn in ('true', 'false'):
        label = 'café'
        r = fixture('move-' + warn, label)
        r.git(['update-ref', label, 'HEAD'])
        r.git(['config', 'core.warnAmbiguousRefs', warn])
        before = state(r)
        status = r.overlap('branch -d victim', gate, ['update-ref', label, 'HEAD~', 'HEAD'],
                           pause_candidate=True, success=(False, True))
        check(status == (128, 0) and not r.errors, (warn, status, r.errors))
        check(state(r) == before and r.oid(label) == r.a, (warn, 'changed upstream accepted'))
        check(not list(r.dot.rglob('*.lock')), warn)
        r.git('fsck --full --strict')

    # A spelling excluded from literal lookup cannot fall through to a branch
    # at HEAD. The ordinary form refuses and bulk selection must skip it.
    for i, label in enumerate(('con\u200cfig', 'config.é', 'pac\u212aed-refs')):
        r = fixture(f'reserved-{i}', label)
        before = state(r)
        for cmd, code in ((['branch', '-d', 'victim'], 128),
                          (['branch', '--delete-merged=refs/heads/' + label], 0)):
            result = r.run(cmd, exe=FORI)
            check(result.returncode == code and state(r) == before, (label, result))
        check(not list(r.dot.rglob('*.lock')), label)

    if not table:
        for kind, label in [('root', 'résumé'), ('parent', '\u5730\u57df/base'), ('leaf', 'area./base')]:
            r = fixture('redirect-' + kind, label)
            peer = r.base / 'peer'
            peer.mkdir()
            target = peer / 'base'
            target.write_text(r.b + '\n')
            path = r.dot / label
            if kind == 'parent':
                path = path.parent
                path.symlink_to(peer)
            else:
                path.parent.mkdir(exist_ok=True)
                path.symlink_to(target)
            before = state(r)
            result = r.run('branch -d victim', exe=FORI)
            check(result.returncode == 128 and b'symlink' in result.stderr, (kind, result))
            check(state(r) == before and path.is_symlink() and target.read_text() == r.b + '\n', kind)
            check(not list(r.dot.rglob('*.lock')), kind)


def head_branch_races(base, trace, table, algorithm):
    branch = 'refs/heads/HEAD'
    gate = 'create ' + ('tables.list.lock' if table else branch + '.lock')
    for action in ('ordinary', 'bulk'):
        for change, peer in (
            ('owner', 'symbolic-ref HEAD refs/heads/other'),
            ('detach', 'update-ref --no-deref HEAD refs/heads/main'),
            ('config', 'config branch.main.merge refs/heads/older'),
            ('base', 'update-ref refs/heads/base refs/heads/older'),
        ):
            r = Repo(base / action / change, FORI, trace, table, algorithm=algorithm)
            r.git('branch older HEAD~')
            r.git('branch other')
            r.git('branch base')
            r.git('config branch.main.remote .')
            r.git('config branch.main.merge refs/heads/base')
            r.git('config branch.other.remote .')
            r.git('config branch.other.merge refs/heads/older')
            r.git('update-ref --create-reflog ' + branch + ' refs/heads/main')
            cmd = 'branch -d HEAD' if action == 'ordinary' else 'branch --delete-merged=base'
            observed = []

            def state():
                return (r.git('show-ref --head'), r.run('symbolic-ref -q HEAD').stdout,
                        r.git('reflog show --format=%H:%gs ' + branch), (r.dot / 'config').read_bytes())

            status = r.overlap(cmd, gate, peer, pause_candidate=True, success=(False, True),
                               receipt=lambda: observed.append(state()))
            check(status == (128, 0) and not r.errors, (action, change, status, r.errors))
            check(observed == [state()] and r.oid(branch) == r.b, (action, change))
            check(not list(r.dot.rglob('*.lock')), (action, change))
            r.git('fsck --full --strict')

    r = Repo(base / 'literal', FORI, trace, table, algorithm=algorithm)
    r.git('branch area/base')
    r.git('branch topic')
    r.git('config branch.topic.remote .')
    r.git('config branch.topic.merge area/base')
    gate = 'create ' + ('tables.list.lock' if table else 'refs/heads/topic.lock')
    status = r.overlap('branch -d topic', gate, 'update-ref area/base HEAD~',
                       pause_candidate=True, success=(False, True))
    check(status == (128, 0) and not r.errors, (status, r.errors))
    check(r.oid('topic') == r.b and r.oid('refs/heads/area/base') == r.b, 'lost literal shadow')
    check(r.oid('area/base') == r.a, 'changed literal upstream')
    r.git('fsck --full --strict')

    if not table:
        for case in ('parent', 'leaf'):
            r = Repo(base / case, FORI, trace, False, algorithm=algorithm)
            r.git('branch topic')
            r.git('config branch.topic.remote .')
            r.git('config branch.topic.merge area/base')
            peer = r.base / 'peer'
            peer.mkdir()
            (peer / 'base').write_text(r.b + '\n')
            if case == 'parent':
                (r.dot / 'area').symlink_to(peer)
            else:
                (r.dot / 'area').mkdir()
                (r.dot / 'area/base').symlink_to(peer / 'base')
            config = (r.dot / 'config').read_bytes()
            result = r.run('branch -d topic', exe=FORI)
            check(result.returncode == 128 and b'symlink' in result.stderr, (case, result))
            check(r.oid('topic') == r.b and config == (r.dot / 'config').read_bytes(), case)
            check((peer / 'base').read_text() == r.b + '\n', case)

    # A different tag object can still peel to the same commit.
    r = Repo(base / 'tag', FORI, trace, table, algorithm=algorithm)
    r.git('branch topic')
    r.git('tag -am original tracked')
    r.git('config branch.topic.remote .')
    r.git('config branch.topic.merge refs/tags/tracked')
    old = r.oid('refs/tags/tracked')
    status = r.overlap('branch -d topic', gate, 'tag -fam replacement tracked',
                       pause_candidate=True, success=(False, True))
    check(status == (128, 0) and not r.errors, (status, r.errors))
    check(r.oid('refs/tags/tracked') != old and r.oid('topic') == r.b, 'lost changed upstream tag')
    r.git('fsck --full --strict')


def relocation_destination(base, trace, table, algorithm):
    # Native pre-publication guards. The upstream client performs the peer edit.
    for case, mode, peer in (
        ('move', '-M', 'symbolic-ref refs/heads/target refs/heads/main'),
        ('copy', '-C', 'symbolic-ref refs/heads/target refs/heads/main'),
        ('packed', '-M', 'symbolic-ref refs/heads/target refs/heads/main'),
        ('filled', '-m', 'branch filled'),
        ('redirect', '-c', 'symbolic-ref refs/heads/mid refs/heads/elsewhere'),
        ('alias', '-C', 'symbolic-ref HEAD refs/heads/target'),
        ('orphan', '-m', 'checkout -q --orphan target'),
        ('orphan-copy', '-c', 'checkout -q --orphan target'),
        ('depart', '-m', 'checkout -q main'),
    ):
        r = Repo(base / case, FORI, trace, table, algorithm=algorithm)
        if FORI == r.upstream:
            return
        r.git('branch source HEAD~')
        r.git('config branch.source.description preserved')
        if case in ('move', 'copy', 'packed'):
            r.git('branch target')
            if case == 'packed':
                r.git('pack-refs --all')
        elif case in ('filled', 'redirect', 'alias'):
            r.git('symbolic-ref refs/heads/target refs/heads/mid')
            r.git('symbolic-ref refs/heads/mid refs/heads/filled')
        elif case == 'depart':
            r.git('checkout -q source')
        # The files writer hides the source log during a rename. Compare it
        # across the whole attempt, not against the intermediate state.
        log = r.git('reflog show --format=%H:%gs refs/heads/source')
        observed = []

        def state():
            links = [r.run('symbolic-ref --no-recurse -q ' + name).stdout
                     for name in ('HEAD', 'refs/heads/target', 'refs/heads/mid')]
            return (r.git('show-ref'), links, (r.dot / 'config').read_bytes())

        locked = 'source' if case == 'depart' else 'target'
        gate = 'create ' + ('tables.list.lock' if table else f'refs/heads/{locked}.lock')
        status = r.overlap(f'branch {mode} source target', gate, peer, pause_candidate=True,
                           success=(False, True), expected_stdout=b'', receipt=lambda: observed.append(state()))
        check(status == (128, 0) and not r.errors, (case, status, r.errors, r.gated_stderr))
        check(observed == [state()] and r.oid('source') == r.a, case)
        check(log == r.git('reflog show --format=%H:%gs refs/heads/source'), case)
        check(not list(r.dot.rglob('*.lock')) and not (r.dot / 'logs/refs/.tmp-renamed-log').exists(), case)
        # After verifying the peer image, give the deliberately dangling chain
        # a tip so strict fsck can validate the original links as well.
        if case in ('redirect', 'alias'):
            tail = 'elsewhere' if case == 'redirect' else 'filled'
            r.git(f'update-ref refs/heads/{tail} refs/heads/main')
            check(r.oid('target') == r.b, case)
        r.git('fsck --full --strict')


def relocation_config(base, trace, table, algorithm):
    for case, mode, peer in (
        ('early-source', '-m', 'config branch.topic.description peer'),
        ('early-target', '-c', 'config branch.moved.remote peer'),
        ('early-merge', '-c', 'config --add branch.topic.merge refs/heads/peer'),
        ('early-unrelated', '-m', 'config branch.topic.extra.description peer'),
        ('late-source', '-c', 'config branch.topic.description peer'),
        ('late-target', '-m', 'config branch.moved.description peer'),
        ('late-merge', '-m', 'config --add branch.topic.merge refs/heads/peer'),
        ('late-unrelated', '-c', 'config branch.other.description peer'),
        ('recreated', '-m', 'branch topic HEAD~'),
        ('copy-source', '-c', 'branch -f topic HEAD~'),
        ('copy-alias', '-c', 'symbolic-ref refs/heads/topic refs/heads/main'),
        ('target-tip', '-m', 'branch -f moved HEAD~'),
        ('target-alias', '-c', 'symbolic-ref refs/heads/moved refs/heads/main'),
    ):
        r = Repo(base / case, FORI, trace, table, algorithm=algorithm)
        if FORI == r.upstream:
            return  # Native publication guards; Git performs the peer edit.
        r.git('branch topic')
        r.git('config branch.topic.description original')
        r.git('config branch.topic.remote .')
        r.git('config branch.topic.merge refs/heads/main')
        command = f'branch {mode} topic moved'
        early = case.startswith('early-')
        unrelated = case.endswith('-unrelated')
        gate = 'create config.lock'
        if early:
            gate = 'create ' + ('tables.list.lock' if table else 'refs/heads/topic.lock')
        history = r.git('reflog show --format=%H:%gs topic')
        observed = []

        def state():
            return (r.git('for-each-ref --format=%(refname):%(objectname):%(symref)'),
                    r.git('symbolic-ref HEAD'), (r.dot / 'config').read_bytes())

        status = r.overlap(command, gate, peer, pause_candidate=True, success=(unrelated, True),
                           receipt=lambda: observed.append(state()), expected_stdout=b'')
        check(status == (0 if unrelated else 128, 0) and not r.errors, (case, status, r.errors, r.gated_stderr))
        if unrelated:
            key = 'topic.extra' if early else 'other'
            check(r.git(f'config branch.{key}.description') == b'peer', case)
            check(r.git('config branch.moved.description') == b'original' and r.oid('moved') == r.b, case)
        else:
            check(observed == [state()], (case, 'lost peer update'))
            if early:
                check(b'branch configuration changed during relocation' in r.gated_stderr, case)
                check(not r.git('branch --list moved') and history == r.git('reflog show --format=%H:%gs topic'), case)
                # No reference was published. A fresh command must use the new configuration.
                r.run(command, exe=FORI).check_returncode()
                check(r.oid('moved') == r.b, case)
                if case == 'early-source':
                    check(r.git('config branch.moved.description') == b'peer', case)
                elif case == 'early-merge':
                    check(r.git('config --get-all branch.moved.merge') == b'refs/heads/main\nrefs/heads/peer', case)
                else:
                    check(b'peer' in r.git('config --get-all branch.moved.remote').splitlines(), case)
            else:
                reason = (b'branch configuration changed during cleanup' if case.startswith('late-') else
                          b'branch source recreated during rename' if case == 'recreated' else
                          b'branch source changed during copy' if case.startswith('copy-') else
                          b'branch destination changed during relocation')
                check(r.git('branch --list moved') and reason in r.gated_stderr, (case, r.gated_stderr))
                if case == 'late-source':
                    r.run('branch -C topic moved', exe=FORI).check_returncode()
                    check(r.git('config branch.moved.description') == b'peer', case)
        check(not list(r.dot.rglob('*.lock')) and not (r.dot / 'logs/refs/.tmp-renamed-log').exists(), case)
        r.git('fsck --full --strict')


def relocation_checkout(base, trace, table, algorithm):
    for case, peer in (('tip', 'update-ref refs/heads/moved TIP'),
                       ('alias', 'symbolic-ref refs/heads/moved refs/heads/other'),
                       ('removed', 'update-ref -d refs/heads/moved')):
        r = Repo(base / case, FORI, trace, table, algorithm=algorithm)
        if FORI == r.upstream:
            return
        r.git('branch other')
        r.git('config branch.main.description original')
        gate = 'after-rename ' + str(r.dot / ('reftable/tables.list' if table else 'refs/heads/moved'))
        observed = []

        def state():
            return (r.git('for-each-ref --format=%(refname):%(objectname):%(symref)'),
                    r.git('symbolic-ref --no-recurse HEAD'), (r.dot / 'config').read_bytes(),
                    r.git('reflog show --all --format=%gD:%H:%gs'))

        status = r.overlap('branch -m main moved', gate, peer.replace('TIP', r.a), pause_candidate=True,
                           success=(False, True), receipt=lambda: observed.append(state()), expected_stdout=b'')
        check(status == (128, 0) and not r.errors, (case, status, r.errors, r.gated_stderr))
        check(b'branch destination changed during relocation' in r.gated_stderr, (case, r.gated_stderr))
        check(observed == [state()] and r.git('symbolic-ref HEAD') == b'refs/heads/main', case)
        check(not r.git('branch --list main') and not list(r.dot.rglob('*.lock')), case)
        r.git('fsck --full --strict')


def relocation_selection(base, trace, table, algorithm):
    for case, command, peer in (
        ('previous', 'branch -m @{-1} moved', 'checkout -q other'),
        ('current', 'branch -c moved', 'checkout -q other'),
        ('source', 'branch -m @{u} moved', 'config branch.main.merge refs/heads/other'),
        ('target', 'branch -C other main@{p}', 'config branch.main.merge refs/heads/elsewhere'),
    ):
        r = Repo(base / case, FORI, trace, table, algorithm=algorithm)
        r.git('checkout -qb topic')
        r.git('checkout -q main')
        r.git('branch other')
        r.git('branch elsewhere')
        r.git('config branch.main.remote .')
        r.git('config branch.main.merge refs/heads/topic')
        r.git('config branch.topic.description preserved')
        r.git('config push.default upstream')
        locked = 'main' if case == 'current' else 'topic'
        gate = 'create ' + ('tables.list.lock' if table else f'refs/heads/{locked}.lock')
        observed = []

        def state():
            return (r.git('show-ref --head'), r.git('symbolic-ref HEAD'), (r.dot / 'config').read_bytes(),
                    *(r.git('reflog show --format=%H:%gs ' + name) for name in ('topic', 'other', 'HEAD')))

        status = r.overlap(command, gate, peer, pause_candidate=True, success=(False, True),
                           receipt=lambda: observed.append(state()), expected_stdout=b'')
        check(status == (128, 0) and not r.errors, (case, status, r.errors))
        check(observed == [state()] and not list(r.dot.rglob('*.lock')), case)
        r.git('fsck --full --strict')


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

    # The branch tip can stay fixed while the evidence that it was merged changes.
    for name in ('upstream', 'appears', 'fallback', 'shorthand', 'literal'):
        r = Repo(base / name, FORI, trace, table, algorithm=algorithm)
        r.git('branch topic')
        r.git('branch sibling')
        remote = 'refs/remotes/team/main'
        if name in ('shorthand', 'literal'):
            remote = 'refs/tags/late' if name == 'shorthand' else 'late'
            if name == 'literal':
                r.git('branch late')
            r.git('config branch.topic.remote .')
            r.git('config branch.topic.merge late')
        elif name != 'fallback':
            r.git('config remote.team.fetch refs/heads/*:refs/remotes/team/*')
            r.git('config branch.topic.remote team')
            r.git('config branch.topic.merge refs/heads/main')
        if name == 'upstream':
            r.git(f'update-ref {remote} HEAD')
        peer = 'refs/heads/main' if name == 'fallback' else remote
        config = (r.dot / 'config').read_bytes()
        logs = 'reflog show --format=%H:%gs '
        before = [r.git(logs + branch) for branch in ('topic', 'sibling')]
        r.overlap('branch -d topic sibling', gate, f'update-ref {peer} {r.a}',
                  pause_candidate=True, success=(False, True))
        check(not r.errors and r.oid(peer) == r.a, (name, r.errors))
        check(r.oid('topic') == r.oid('sibling') == r.b, name)
        check([r.git(logs + branch) for branch in ('topic', 'sibling')] == before, name)
        check((r.dot / 'config').read_bytes() == config, name)
        r.git('fsck --full --strict')

    # A qualified local upstream can gain a nested match or move through an alias
    # without changing the commit ID. Recheck the sibling and the dependent too.
    for name, command, peer in (
        ('nested', 'branch -d topic twin', 'tag refs/heads/missing HEAD~'),
        ('direct', 'branch -d topic twin', 'symbolic-ref refs/heads/link refs/heads/other'),
        ('fork', 'branch --delete-merged=base', 'symbolic-ref refs/heads/link refs/heads/other'),
        ('shadow', 'branch --delete-merged=base', 'tag refs/heads/link'),
        ('stack', 'branch --delete-merged=base topic twin', 'symbolic-ref refs/heads/link refs/heads/topic'),
        ('delete-cycle', 'branch -d topic twin', 'update-ref --no-deref refs/heads/link HEAD~'),
        ('delete-short', 'branch -d topic twin', 'update-ref --no-deref refs/heads/link HEAD~'),
        ('delete-dangling', 'branch -d topic twin', 'update-ref refs/heads/missing HEAD~'),
        ('cycle', 'branch --delete-merged=* topic twin', 'symbolic-ref refs/heads/link refs/heads/topic'),
        ('dangling', 'branch --delete-merged=* topic twin', 'symbolic-ref refs/heads/link refs/heads/topic'),
    ):
        r = Repo(base / ('local-' + name), FORI, trace, table, algorithm=algorithm)
        r.git('branch base')
        r.git('branch other')
        r.git('branch --track topic base')
        r.git('branch --track twin base')
        target = {'cycle': 'link', 'dangling': 'missing', 'short': 'link'}.get(name.removeprefix('delete-'), 'base')
        r.git('symbolic-ref refs/heads/link refs/heads/' + target)
        if name in ('stack', 'cycle', 'dangling'):
            r.git('branch child')
            r.git('config branch.child.remote .')
            r.git('config branch.child.merge refs/heads/link')
        elif name.startswith('delete-'):
            r.git('config branch.topic.merge ' + ('link' if name == 'delete-short' else 'refs/heads/link'))
            r.git('config --add branch.topic.merge refs/heads/main')
        else:
            r.git('config branch.topic.merge refs/heads/' + ('missing' if name == 'nested' else 'link'))
        r.git('pack-refs --all')

        def state():
            return {p.relative_to(r.dot): p.read_bytes() for p in r.dot.rglob('*')
                    if p.is_file() and not p.name.endswith('.lock')
                    and p.relative_to(r.dot).parts[0] in ('config', 'HEAD', 'logs', 'refs', 'reftable', 'packed-refs')}

        saved = []
        status = r.overlap(command, gate, peer, pause_candidate=True, success=(False, True),
                           receipt=lambda: saved.append(state()), expected_stdout=b'')
        check(status == (128, 0) and not r.errors and saved == [state()], (name, status, r.errors))
        if name in ('cycle', 'dangling') or name.startswith('delete-'):
            check(r.gated_stderr.count(b'warning: ignoring dangling symref refs/heads/link\n') == 1, name)
        check(not list(r.dot.rglob('*.lock')), name)
        r.git('fsck --full --strict')

    # Bulk deletion must revalidate the entire selection, including an unchanged sibling.
    for name, peer in (
        ('checkout', 'checkout -q topic'),
        ('upstream', 'update-ref refs/heads/base HEAD~'),
        ('symbolic', 'symbolic-ref refs/heads/topic refs/heads/main'),
        ('changed', 'update-ref -m peer refs/heads/topic HEAD~'),
        ('ambiguous', 'tag base'),
        ('retarget', 'symbolic-ref HEAD refs/heads/main'),
        ('dependent', 'update-ref refs/heads/late HEAD'),
    ):
        r = Repo(base / ('merged-' + name), FORI, trace, table, algorithm=algorithm)
        r.git('branch base')
        r.git('branch --track topic base')
        r.git('branch --track twin base')
        r.git('config branch.late.remote .')
        r.git('config branch.late.merge refs/heads/topic')
        config = (r.dot / 'config').read_bytes()
        log = 'reflog show --format=%H:%gs refs/heads/'
        before = r.git(log + 'twin')
        saved = []
        command = 'branch --delete-merged base'
        if name == 'retarget':
            r.git('checkout -q base')
            command = 'branch -r --delete-merged @'
        r.overlap(command, gate, peer, pause_candidate=True, success=(False, True),
                  receipt=lambda: saved.append(r.git(log + 'topic')))
        check(not r.errors, (name, r.errors))
        check(r.oid() == r.oid('twin') == r.b and saved == [r.git(log + 'topic')], name)
        check(r.oid('topic') == (r.a if name == 'changed' else r.b), name)
        check(r.git(log + 'twin') == before and (r.dot / 'config').read_bytes() == config, name)
        if name == 'checkout':
            check(r.git('symbolic-ref HEAD') == b'refs/heads/topic', name)
        elif name == 'symbolic':
            check(r.git('symbolic-ref refs/heads/topic') == b'refs/heads/main', name)
        elif name == 'upstream':
            check(r.oid('base') == r.a, name)
        elif name == 'ambiguous':
            check(r.oid('refs/tags/base') == r.b, name)
        elif name == 'retarget':
            check(r.git('symbolic-ref HEAD') == b'refs/heads/main', name)
        elif name == 'dependent':
            check(r.oid('late') == r.b, name)
        r.git('fsck --full --strict')

    # With warnings disabled the tag wins, even when the same-named branch would allow deletion.
    for name, peer in (('checkout', 'checkout -q topic'), ('rewind', 'update-ref refs/tags/base HEAD~')):
        r = Repo(base / ('first-' + name), FORI, trace, table, algorithm=algorithm)
        r.git('branch base')
        r.git('tag base')
        r.git('branch topic')
        r.git('config branch.topic.remote .')
        r.git('config branch.topic.merge base')
        r.git('config core.warnAmbiguousRefs false')
        log = 'reflog show --format=%H:%gs refs/heads/topic'
        before = r.git(log)
        config = (r.dot / 'config').read_bytes()
        r.overlap('branch -d topic', gate, peer, pause_candidate=True, success=(False, True))
        check(not r.errors, (name, r.errors))
        for attempt in range(2):
            if attempt:
                check(r.run('branch -d topic', exe=FORI).returncode == 1, name)
            check(r.oid('topic') == r.b and r.git(log) == before, name)
            check((r.dot / 'config').read_bytes() == config, name)
            if name == 'checkout':
                check(r.git('symbolic-ref HEAD') == b'refs/heads/topic', name)
            else:
                check(r.oid('refs/tags/base') == r.a, name)
        r.git('fsck --full --strict')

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
        for algorithm in ('sha1', 'sha256'):
            deferred_log_close(root / 'deferred-log' / algorithm, injection, algorithm)
        for target in ('tables.list', 'tables.list.lock', 'tables.list.prev'):
            paired_peer(root / 'paired-peer' / target, injection, target)
        paired_cleanup(root / 'paired-cleanup', injection)
        paired_cleanup(root / 'paired-auto-cleanup', injection, automatic=True)
        linked_drafts.run(root / 'linked-drafts', injection)
        for branch_first in (False, True):
            linked_publication(root / f'linked-{branch_first}', injection, branch_first)
        append_chain(root / 'append-chain', injection)
        append_lost_guard(root / 'append-lost-guard', injection)
        for target in ('suffix', 'log', 'guard', 'before-publish'):
            append_peer(root / 'append-peer' / target, injection, target)
        for algo in ('sha1', 'sha256'):
            for branch_first in (False, True):
                paired_recovery(root / 'recovery' / algo / str(branch_first), injection, algo, branch_first)
            for case in ('append', 'expire', 'relock', 'compact'):
                recovery_during_publication(root / 'saved' / algo / case, injection, algo, case)
            destination_hooks(root / 'destination-hooks' / algo, injection, algo)
            source_veto(root / 'source-veto' / algo, injection, algo)
            for policy in ('normal', 'always', 'existing', 'packed'):
                rewrite_retry(root / 'rewrite' / algo / policy, injection, algo, policy)
            for change in ('contend', 'guard', 'target', 'source', 'backup', 'branch-log', 'backup-log',
                           'packed', 'directory'):
                rewrite_peer(root / 'rewrite-peer' / algo / change, injection, algo, change)
            for case in ('restore', 'between', 'retry-restore', 'automatic', 'append', 'retry-clean', 'member', 'guard',
                         'recovery', 'retry-recovery',
                         'fifo', 'symlink', 'partial', 'retry-partial', 'empty', 'missing', 'blank', 'oversized'):
                compaction_retirement(root / 'retire' / algo / case, injection, algo, case)
            for writer in ('merge-pending', 'merge-driver', 'commit-amend', 'pull'):
                late_operation(root / 'late-operation' / algo / writer, injection, algo, writer)
            verify_guard_hooks(root / 'verify-guard' / algo, injection, algo)
            compaction_hooks(root / 'compact-hooks' / algo, injection, algo)
            late_compaction(root / 'late-compact' / algo, injection, algo)
            for case in ('clean', 'prepared', 'staged', 'member', 'same-stack'):
                for shared in (False, True):
                    verified_stack_peer(root / 'verified' / algo / f'{case}-{shared}', injection, algo, case, shared)
            late_compaction_peer(root / 'late-peer' / algo, injection, algo)
            for writer in ('push', 'history', 'commit-amend', 'commit-staged'):
                append_retry(root / 'append' / algo / writer, injection, algo, writer)
            packed_deletion(root / 'delete' / algo, injection, algo)
            relocation_shadow(root / 'shadow' / algo, injection, algo)
        for case in ('rename', 'force', 'packed', 'copy', 'same', 'equal', 'checked', 'force-packed', 'copy-packed'):
            relocation_failure(root / 'relocate' / case, injection, case)
        for target in ('source', 'backup', 'destination', 'equal', 'lock'):
            relocation_peer(root / 'relocate-peer' / target, injection, target)
        nested_failure(root / 'collapse', injection, 'topic/old', 'topic')
        nested_failure(root / 'expand', injection, 'topic', 'topic/new')
        nested_failure(root / 'packed', injection, 'topic', 'topic/deep/new', packed=True)
        compaction_lock(root / 'compaction-lock', injection)
        deletion_close(root / 'stash', injection, 'stash drop')
        deletion_close(root / 'log', injection, 'reflog drop refs/stash')
        failed_list(root / 'update', injection, 'update-ref refs/heads/new HEAD')
        failed_list(root / 'drop', injection, 'stash drop')
        failed_list(root / 'compact', injection, 'pack-refs --all')
        for target in ('draft', 'table', 'adopt'):
            partial_link(root / 'partial' / target, injection, target)
        for target in ('update', 'table', 'lock', 'rollback', 'clean-rollback'):
            replaced_table(root / 'replacement' / target, injection, target)
        print('table replacement: early refusal, manifest guard, second-link EIO with peer and clean rollback', flush=True)
        trace = build_trace(root)
        for algo in ('sha1', 'sha256'):
            prune_generation(root / 'prune-generation' / algo, trace, algo)
            prune_hook_peer(root / 'prune-hook' / algo, trace, algo)
        require_dynamic(FORI, trace, root)
        for algo in ('sha1', 'sha256'):
            for tables in (False, True):
                stream_hook_peer(root / f'stream-hook-{tables}' / algo, tables, algo)
                stream_destination_error(root / f'stream-destination-{tables}' / algo, tables, algo)
                stream_rejection_phase(root / f'stream-rejection-{tables}' / algo, tables, algo)
                if not tables:
                    reservation_hooks(root / 'reservation-hooks' / algo, algo)
                    reservation_peer(root / 'reservation-peer' / algo, algo)
                    namespace_peer(root / 'namespace-peer' / algo, algo)
                stream_destination_peer(root / f'stream-destination-peer-{tables}' / algo, tables, algo)
                stream_revision_peer(root / f'stream-revision-{tables}' / algo, tables, algo)
                description_peer(root / f'description-{tables}' / algo, tables, algo)
                if not tables:
                    symbolic_log_peer(root / 'symbolic-log' / algo, algo)
                single_destination_peer(root / f'single-{tables}' / algo, trace, tables, algo)
                symbolic_delete_peer(root / f'symbolic-delete-{tables}' / algo, tables, algo)
                exclude_during_input(root / f'exclude-{tables}' / algo, tables, algo)
                filter_during_input(root / f'filter-{tables}' / algo, tables, algo)
                occupied_aliases(root / f'occupied-{tables}' / algo, trace, tables, algo)
        for cmd in ('pack-refs --all', 'update-ref -d refs/heads/topic'):
            for target in ('packed-refs', 'packed-refs.lock', 'packed-refs.new', 'redirect'):
                packed_peer(root / cmd / target, trace, cmd, target)
        packed_peer(root / 'prune', trace, 'pack-refs --all', 'prune')
        for algo in ('sha1', 'sha256'):
            listing_boundary(root / 'listing-boundary' / algo, algo)
            packed_verify_peer(root / 'packed-verify' / algo, trace, algo)
        update = 'update-ref refs/heads/new HEAD'
        changed_stack(root / 'append-peer', trace, update)
        changed_stack(root / 'adopt-peer', trace, update, adopt=True)
        changed_stack(root / 'compact-peer', trace, 'pack-refs --all')
        for algo in ('sha1', 'sha256'):
            for op in ('expire', 'drop', 'stash', 'rewrite'):
                for replace in (None, 'list', 'member'):
                    direct_writer_generation(root / 'direct' / algo / op / (replace or 'clean'), trace, algo, op, replace)
            for op in ('update', 'log', 'copy', 'rename'):
                phases = ('clean', 'prepared', 'staged') if op in ('update', 'log') else ('clean', 'staged')
                for phase in phases:
                    writer_generation(root / 'writer-generation' / algo / op / phase, trace, algo, op, phase)
        for algo in ('sha1', 'sha256'):
            for adopt in (False, True):
                grown_stack(root / f'grown-{algo}-{adopt}', trace, algo, adopt)
            for replacement in ('lock', 'early-table', 'table'):
                grown_stack(root / f'grown-{algo}-{replacement}', trace, algo, False, replacement)
        for case in ('partial', 'invalid', 'empty', 'oversized', 'same-size', 'adopt', 'alias', 'ignorable',
                     'fifo', 'symlink'):
            disputed_list(root / 'disputed' / case, trace, case)
        for target in ('member', 'lock'):
            compaction_input(root / 'input' / target, trace, target)
        for algo in ('sha1', 'sha256'):
            deep_stack_display(root / 'deep-stack' / algo, algo)
            for case in ('prefix', 'suffix'):
                compaction_ranges(root / 'compaction-ranges' / algo / case, trace, algo, case)
            for case in ('selected-first', 'selected-last', 'relocked-list', 'prefix', 'suffix'):
                compaction_generation(root / 'generation' / algo / case, trace, algo, case)
        for duplicate in (False, True, 'alias'):
            compaction_suffix(root / f'suffix-{duplicate}', trace, duplicate)
        collapse_replacement(root / 'collapse-peer', trace)
        expansion_replacement(root / 'expand-peer', trace)
        expansion_obstruction(root / 'obstruct', trace)
        for algo in ('sha1', 'sha256'):
            pop_close(root / f'pop-{algo}', injection, algo)
            for tables in (False, True):
                deletion_config(root / f'delete-config-{algo}-{tables}', trace, tables, algo)
                current_reservations(root / f'reserve-{algo}-{tables}', tables, algo)
                inheritance_races(root / f'inherit-{algo}-{tables}', trace, tables, algo)
                literal_upstream_races(root / f'literal-{algo}-{tables}', trace, tables, algo)
                relocation_destination(root / f'destination-{algo}-{tables}', trace, tables, algo)
                relocation_selection(root / f'relocate-{algo}-{tables}', trace, tables, algo)
                relocation_config(root / f'relocate-config-{algo}-{tables}', trace, tables, algo)
                relocation_checkout(root / f'relocate-checkout-{algo}-{tables}', trace, tables, algo)
                head_branch_races(root / f'head-{algo}-{tables}', trace, tables, algo)
                branch_races(root / f'{algo}-{tables}', trace, tables, algo)
                unborn_creation(root / f'unborn-{algo}-{tables}', trace, tables, algo)
                recursive_preparation(root / f'propagate-{algo}-{tables}', trace, tables, algo)
                tag_editor_origin(root / f'tag-editor-{algo}-{tables}', tables, algo)
                origin_races(root / f'origins-{algo}-{tables}', trace, tables, algo)
                overwrite_races(root / f'overwrite-{algo}-{tables}', trace, tables, algo)
        print('Stopped branch changes passed in all four formats')
