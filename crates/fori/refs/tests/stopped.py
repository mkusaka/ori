"""Run with FORI and FORI_GIT pointing at dynamic builds, as for overlap.py."""
import os
from pathlib import Path
import stat
import sys
import tempfile
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / 'tests/compat'))
import overlap
from overlap import FORI, GIT, Repo, build_trace, check


def pruned_ref(r, log, replace=False):
    r.git('branch dir/peer')
    path = 'logs/refs/heads/dir/new' if log else 'refs/heads/dir/new.lock'
    if log and r.exe == FORI:
        path += '.lock'
    parent = (r.dot / path).parent
    outside = r.base / 'outside'

    def pruned():
        check(not parent.exists(), 'peer did not prune ' + path)
        if replace:
            outside.mkdir()
            parent.symlink_to(outside)

    r.overlap('update-ref refs/heads/dir/new HEAD', 'create ' + path,
              'update-ref -d refs/heads/dir/peer', pause_candidate=True,
              receipt=pruned, success=(not replace, True))
    check(not r.errors, r.errors)
    if replace:
        check(not list(outside.iterdir()), 'redirected write')
        return
    check(r.oid('refs/heads/dir/new') == r.b, 'wrong tip')
    check(r.git('reflog show --format=%H refs/heads/dir/new') == r.b.encode(), 'wrong log')


def pruned_object(r):
    data = b'fresh object\n'
    oid = r.git('hash-object --stdin', data).decode()
    parent = r.dot / 'objects' / oid[:2]
    parent.mkdir()
    r.overlap('hash-object -w --stdin', 'link ' + oid[2:], 'prune --expire=2.weeks.ago',
              pause_candidate=True, stdin=data, expected_stdout=oid.encode() + b'\n',
              receipt=lambda: check(not parent.exists(), 'fanout still present'))
    check(not r.errors, r.errors)
    check(r.git('cat-file blob ' + oid) == data.rstrip(b'\n'), 'wrong loose object')


def linked_rerere(r, peer, pruning, *, inspect=False):
    r.git('config rerere.enabled true')
    r.git('worktree add -q -b linked ../linked')
    r.git('switch -qc diverge')
    for branch in ('diverge', 'main'):
        r.git('switch -q ' + branch)
        (r.root / 'one').write_text(branch + '\n')
        r.git('commit -qam ' + branch)
    check(r.run('merge diverge').returncode == 1, 'expected conflict')
    pre, = (r.dot / 'rr-cache').glob('*/preimage')
    post = pre.with_name('postimage')
    saved = pre.read_bytes()
    inode = pre.stat().st_ino
    os.utime(pre, (1000000000, 1000000000))
    (r.root / 'one').write_bytes(b'resolved\n')
    gc = '-C ../linked rerere gc'
    with patch.object(overlap, 'GIT', peer):
        if pruning:
            point = 'unlink /preimage' if r.exe == FORI else 'after-create MERGE_RR.lock'
            r.overlap(gc, 'open /preimage' if inspect else point, 'rerere', pause_candidate=True,
                      held=['worktrees/linked/MERGE_RR.lock'],
                      receipt=lambda: check(post.read_bytes() == b'resolved\n', 'not recorded'))
        elif r.exe == GIT:
            r.overlap('rerere', 'after-create /postimage', gc, pause_candidate=True, held=['MERGE_RR.lock'],
                      receipt=lambda: check(pre.exists() and post.exists(), 'fresh variant missing'))
        else:
            r.overlap('rerere', 'create rr-temp', gc, pause_candidate=True, held=['MERGE_RR.lock'],
                      receipt=lambda: check(not pre.parent.exists(), 'not pruned'))
    check(not r.errors, r.errors)
    if inspect:
        check(pre.stat().st_ino == inode, 'removed a changed variant')
    check(pre.read_bytes() == saved and post.read_bytes() == b'resolved\n', 'wrong resolution')
    check(not (r.dot / 'MERGE_RR').read_bytes(), 'still pending')
    r.git('checkout --conflict=merge one')
    r.git('rerere')
    check((r.root / 'one').read_bytes() == b'resolved\n', 'not reusable')


def immutable_object(r):
    data = b'unused\n'
    oid = r.git('hash-object -w --stdin', data).decode()
    path = r.dot / 'objects' / oid[:2] / oid[2:]
    os.utime(path, (1000000000, 1000000000))
    os.chflags(path, stat.UF_IMMUTABLE)
    try:
        p = r.run('hash-object -w --stdin', data, exe=FORI)
        check(p.returncode != 0 and not p.stdout, 'acknowledged stale object')
    finally:
        os.chflags(path, 0)
    p = r.run('hash-object -w --stdin', data, exe=FORI)
    check(not p.returncode and p.stdout.strip() == oid.encode() and path.stat().st_mtime > 1000000000,
          'object not renewed')


def interrupted_log(r):
    del r.env['GIT_COMMITTER_DATE']
    name = 'refs/heads/torn'
    r.git('branch torn HEAD~')
    path = r.dot / 'logs' / name
    prefix = path.read_bytes() + b'01234'
    path.write_bytes(prefix)
    p = r.run('update-ref -m next ' + name + ' HEAD', exe=FORI)
    check(not p.returncode, p.stderr)
    check(path.read_bytes().startswith(prefix + f'\n{r.a} {r.b} '.encode()), 'joined log entries')
    for command in ('reflog expire --all --expire=never --expire-unreachable=never', 'gc --no-detach'):
        p = r.run(command, exe=FORI)
        check(not p.returncode, p.stderr)
        check(b'01234\n' in path.read_bytes(), 'lost fragment')
        for reader in ('rev-parse ' + name + '@{0}', 'log -g -1 --format=%H ' + name):
            p = r.run(reader, exe=FORI)
            check(not p.returncode and p.stdout.strip() == r.b.encode(), 'lost log tip')
    path.write_bytes(path.read_bytes() + r.a.encode() + b'\n')
    before = path.read_bytes()
    p = r.run('reflog expire --all', exe=FORI)
    check(p.returncode != 0 and path.read_bytes() == before, 'discarded possible root')


def linked_head(r, peer, table):
    r.git('worktree add -qb topic linked')
    r.git('branch other')
    r.upstream = peer
    gate = 'reftable/tables.list.lock' if table else 'HEAD.lock'
    r.overlap('branch -m topic moved', 'create worktrees/linked/' + gate,
              '-C linked symbolic-ref HEAD refs/heads/other', pause_candidate=True, success=(False, True),
              receipt=lambda: check(r.git('-C linked symbolic-ref HEAD') == b'refs/heads/other', 'peer HEAD'))
    check(not r.errors, r.errors)
    check(r.git('-C linked symbolic-ref HEAD') == b'refs/heads/other' and r.oid('moved') == r.b, 'lost linked HEAD')


def switch_head(r, table):
    r.git('branch topic')
    r.git('branch other')
    gate = 'reftable/tables.list.lock' if table else 'HEAD.lock'
    r.overlap('switch topic', 'create ' + gate, 'symbolic-ref HEAD refs/heads/other',
              pause_candidate=True, success=(False, True),
              receipt=lambda: check(r.git('symbolic-ref HEAD') == b'refs/heads/other', 'peer HEAD'))
    check(not r.errors, r.errors)
    check(r.git('symbolic-ref HEAD') == b'refs/heads/other', 'lost switch HEAD')


def orphan_head(r, table):
    r.git('branch other')
    gate = 'worktrees/blank/' + ('reftable/tables.list.lock' if table else 'HEAD.lock')

    def move_head():
        check(r.git('-C ../blank symbolic-ref HEAD') == b'refs/heads/blank', 'initial orphan HEAD')
        r.git('-C ../blank symbolic-ref HEAD refs/heads/other')
        check(r.git('-C ../blank symbolic-ref HEAD') == b'refs/heads/other', 'peer HEAD')

    # The first publication creates HEAD. Move it before the second takes its lock.
    r.overlap('worktree add --orphan -q ../blank', 'create ' + gate, 'rev-parse HEAD',
              pause_candidate=True, success=(False, True), next_gate=(gate, move_head))
    check(not r.errors, r.errors)
    check(r.git('-C ../blank symbolic-ref HEAD') == b'refs/heads/other', 'lost orphan HEAD')
    check((r.dot / 'worktrees/blank/locked').is_file(), 'incomplete registration unlocked')


def delayed_pack(r, peer, point):
    (r.root / 'one').write_text('A\n')
    r.git('stash push -qm A')
    first = r.oid('refs/stash')
    (r.root / 'one').write_text('B\n')
    for name in ('alias', 'reborn', 'topic'):
        r.git('branch ' + name)

    def run(command):
        p = r.run(command, exe=peer)
        check(not p.returncode, (command, p.stderr))

    def changed():
        second = r.oid('refs/stash')
        check(second != first, 'stash did not advance')
        run('update-ref refs/heads/topic HEAD~')
        run('pack-refs --all')
        run('stash pop -q')
        run('update-ref refs/heads/topic HEAD')
        run('update-ref -d refs/heads/reborn')
        run('update-ref refs/heads/reborn HEAD')
        run('symbolic-ref refs/heads/alias refs/heads/main')
        packed = (r.dot / 'packed-refs').read_bytes()
        check(f'{second} refs/stash\n'.encode() in packed and f'{r.a} refs/heads/topic\n'.encode() in packed,
              'missing intervening values')
        check(b' refs/heads/reborn\n' not in packed, 'packed deletion missing')
        check(r.oid('refs/stash') == first and r.oid('topic') == r.oid('reborn') == r.b, 'peer failed')

    r.upstream = peer
    r.overlap('pack-refs --all --prune', point + ' packed-refs.lock', 'stash push -q -m B',
              pause_candidate=True, receipt=changed)
    check(not r.errors, r.errors)
    check(r.oid('refs/stash') == first and r.git('stash list --format=%H') == first.encode(), 'lost pop')
    check(r.oid('topic') == r.oid('reborn') == r.b, 'lost branch update')
    check(r.git('symbolic-ref refs/heads/alias') == b'refs/heads/main', 'lost alias')
    for name, expected in [('refs/stash', first), ('refs/heads/topic', r.b), ('refs/heads/reborn', r.b)]:
        p = r.run('rev-parse --verify ' + name, exe=FORI)
        check(not p.returncode and p.stdout.strip() == expected.encode(), (name, p.stderr))
        check((r.dot / name).exists() == (point == 'after-unlink'), 'unexpected pruning: ' + name)
    check(not list(r.dot.rglob('*.lock')), 'leaked lock')


def pending_pack(r):
    lock = r.dot / 'packed-refs.lock'
    # A second packer may have sampled HEAD~ but not installed its replacement yet.
    def pending():
        check(r.oid('main') == r.a, 'missing intervening update')
        with lock.open('xb') as f:
            f.write(b'pending')
        r.git('update-ref refs/heads/main ' + r.b)

    r.overlap('pack-refs --all', 'after-unlink packed-refs.lock', 'update-ref refs/heads/main HEAD~',
              pause_candidate=True, receipt=pending)
    check(not r.errors, r.errors)
    check(lock.read_bytes() == b'pending', 'changed foreign lock')
    check((r.dot / 'refs/heads/main').read_text().strip() == r.b, 'pruned during pending pack')


def rename_log(r, peer):
    r.git('branch original')
    log = r.dot / 'logs/refs/heads/original'
    original = log.read_bytes()
    r.upstream = peer
    r.overlap('branch -m original moved', 'unlink logs/refs/heads/original',
              'reflog expire --expire=all refs/heads/original', pause_candidate=True,
              held=['refs/heads/original.lock'], success=(True, False))
    check(not r.errors, r.errors)
    check(not log.exists() and log.with_name('moved').read_bytes().startswith(original), 'lost source log')


def packed_cleanup(r):
    r.git('branch packed')
    r.git('pack-refs --all')
    r.git('branch loose')
    r.git('symbolic-ref refs/heads/sym refs/heads/main')
    edits = (b'update refs/heads/loose HEAD~\ndelete refs/heads/packed\noption no-deref\n'
             b'symref-update refs/heads/sym refs/heads/loose ref refs/heads/main\n')

    def published():
        check(not (r.dot / 'packed-refs.new').exists(), 'packed deletion not published')
        for tool in (GIT, FORI):
            p = r.run('for-each-ref --format=%(refname):%(objectname):%(symref) refs/heads', exe=tool)
            check(not p.returncode and p.stdout == (
                f'refs/heads/loose:{r.a}:\nrefs/heads/main:{r.b}:\nrefs/heads/sym:{r.a}:refs/heads/loose\n'
            ).encode(), (p.stdout, p.stderr))

    r.overlap('update-ref --stdin', 'after-unlink refs/heads/packed.lock', 'rev-parse HEAD',
              pause_candidate=True, stdin=edits, held=['packed-refs.lock'], receipt=published)
    check(not r.errors and not list(r.dot.rglob('*.lock')), r.errors)


def expired_stash(r):
    r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION'] = '0'
    (r.root / 'one').write_text('edit')
    r.git('stash push -qm original')

    def absent():
        for cmd in ('show-ref --quiet --verify refs/stash', 'reflog exists refs/stash'):
            check(r.run(cmd).returncode == 1, cmd)

    r.overlap('reflog expire --all --expire=never --expire-unreachable=never',
              'create tables.list.lock', 'stash pop -q', pause_candidate=True, receipt=absent)
    check(not r.errors, r.errors)
    absent()
    r.git('stash push -qm later')
    check(r.git('stash list --format=%H') == r.oid('refs/stash').encode(), 'unexpected stash history')


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        base = Path(tmp).resolve()
        overlap.TRACE = overlap.TRACE.replace('gate("create",p);',
            'if (strstr(p,"/rr-cache/") && strstr(p,"tmp_fori_")) gate("create","rr-temp"); gate("create",p);')
        trace = build_trace(base)
        for tool in (GIT, FORI):
            for peer in (GIT, FORI):
                for pruning in (False, True):
                    root = base / f'rr-{tool.name}-{peer.name}-{pruning}'
                    linked_rerere(Repo(root, tool, trace, False), peer, pruning)
        for peer in (GIT, FORI):
            linked_rerere(Repo(base / f'inspect-{peer.name}', FORI, trace, False), peer, True, inspect=True)
        print('Stopped linked rerere recorders and pruners passed')
        for tool in (GIT, FORI):
            for packer in (GIT, FORI):
                delayed_pack(Repo(base / f'early-{packer.name}-{tool.name}', packer, trace, False), tool, 'create')
            delayed_pack(Repo(base / f'delayed-{tool.name}', FORI, trace, False), tool, 'after-unlink')
            rename_log(Repo(base / f'rename-{tool.name}', FORI, trace, False), tool)
            for table in (False, True):
                linked_head(Repo(base / f'head-{tool.name}-{table}', FORI, trace, table), tool, table)
            packed_cleanup(Repo(base / f'packed-{tool.name}', tool, trace, False))
            for log in (False, True):
                pruned_ref(Repo(base / f'{tool.name}-{log}', tool, trace, False), log)
        for table in (False, True):
            switch_head(Repo(base / f'switch-head-{table}', FORI, trace, table), table)
            orphan_head(Repo(base / f'orphan-head-{table}', FORI, trace, table), table)
        print('Stopped linked HEAD writers passed')
        pending_pack(Repo(base / 'pending', FORI, trace, False))
        print('Stopped packers and branch log transfers passed')
        for log in (False, True):
            pruned_ref(Repo(base / f'replaced-{log}', FORI, trace, False), log, replace=True)
        if sys.platform == 'darwin':
            immutable_object(Repo(base / 'immutable', FORI, trace, False))
        interrupted_log(Repo(base / 'torn', FORI, trace, False))
        pruned_object(Repo(base / 'object', FORI, trace, False))
        expired_stash(Repo(base / 'expiry', FORI, trace, True))
        print('Stopped ref, log, object and expiry writers passed')
