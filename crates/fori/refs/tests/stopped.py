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
    r.overlap('hash-object -w --stdin', 'rename ' + oid, 'prune --expire=2.weeks.ago',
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
            packed_cleanup(Repo(base / f'packed-{tool.name}', tool, trace, False))
            for log in (False, True):
                pruned_ref(Repo(base / f'{tool.name}-{log}', tool, trace, False), log)
        for log in (False, True):
            pruned_ref(Repo(base / f'replaced-{log}', FORI, trace, False), log, replace=True)
        if sys.platform == 'darwin':
            immutable_object(Repo(base / 'immutable', FORI, trace, False))
        interrupted_log(Repo(base / 'torn', FORI, trace, False))
        pruned_object(Repo(base / 'object', FORI, trace, False))
        expired_stash(Repo(base / 'expiry', FORI, trace, True))
        print('Stopped ref, log, object and expiry writers passed')
