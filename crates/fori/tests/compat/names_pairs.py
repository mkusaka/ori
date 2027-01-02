"""Daily cross-client pairs: pause each side in turn and verify both receipts."""
import argparse
from itertools import product
import os
from pathlib import Path
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, Repo, build_trace, check, require_dynamic


INDEX = 'commit update-index restore checkout reset rm mv apply switch'.split()
BRANCH_CHECKOUT = ('fetch', 'branch', 'gc', 'maintenance', 'push', 'remote', 'tag')
# Append only: positions are the case numbers in the overlap report.
PAIRS = (
    ('status', 'add'),
    ('status', 'commit'),
    ('status', 'update-index'),
    ('status', 'restore'),
    ('status', 'checkout'),
    ('status', 'reset'),
    ('status', 'rm'),
    ('status', 'mv'),
    ('status', 'apply'),
    ('status', 'switch'),
    ('status', 'diff'),
    ('status', 'stage'),
    ('fetch', 'commit'),
    ('fetch', 'switch'),
    ('fetch', 'checkout'),
    ('fetch', 'reset'),
    ('fetch', 'notes'),
    ('add', 'commit'),
    ('commit', 'update-index'),
    ('commit', 'restore'),
    ('commit', 'checkout'),
    ('commit', 'reset'),
    ('commit', 'rm'),
    ('commit', 'mv'),
    ('commit', 'apply'),
    ('commit', 'switch'),
    ('update-index', 'restore'),
    ('update-index', 'checkout'),
    ('update-index', 'reset'),
    ('update-index', 'rm'),
    ('update-index', 'mv'),
    ('update-index', 'apply'),
    ('update-index', 'switch'),
    ('restore', 'checkout'),
    ('restore', 'reset'),
    ('restore', 'rm'),
    ('restore', 'mv'),
    ('restore', 'apply'),
    ('restore', 'switch'),
    ('checkout', 'reset'),
    ('checkout', 'rm'),
    ('checkout', 'mv'),
    ('checkout', 'apply'),
    ('checkout', 'switch'),
    ('reset', 'rm'),
    ('reset', 'mv'),
    ('reset', 'apply'),
    ('reset', 'switch'),
    ('rm', 'mv'),
    ('rm', 'apply'),
    ('rm', 'switch'),
    ('mv', 'apply'),
    ('mv', 'switch'),
    ('apply', 'switch'),
    ('config', 'branch'),
    ('config', 'remote'),
    ('tag', 'update-ref'),
    ('tag', 'symbolic-ref'),
    ('tag', 'reflog'),
    ('tag', 'remote'),
    ('add', 'pull'),
    ('add', 'switch'),
    ('checkout', 'checkout'),
    ('checkout', 'diff'),
    ('checkout', 'pull'),
    ('checkout', 'stage'),
    ('commit', 'commit'),
    ('commit', 'diff'),
    ('commit', 'pull'),
    ('commit', 'stage'),
    ('diff', 'diff'),
    ('diff', 'pull'),
    ('diff', 'reset'),
    ('diff', 'restore'),
    ('diff', 'stage'),
    ('diff', 'switch'),
    ('diff', 'update-index'),
    ('pull', 'pull'),
    ('pull', 'reset'),
    ('pull', 'restore'),
    ('pull', 'stage'),
    ('pull', 'status'),
    ('pull', 'switch'),
    ('pull', 'update-index'),
    ('reset', 'reset'),
    ('reset', 'stage'),
    ('restore', 'restore'),
    ('restore', 'stage'),
    ('stage', 'stage'),
    ('stage', 'switch'),
    ('stage', 'update-index'),
    ('status', 'status'),
    ('switch', 'switch'),
    ('update-index', 'update-index'),
    ('fetch', 'pull'),
    ('add', 'fetch'),
    ('fetch', 'stage'),
    ('fetch', 'update-index'),
    ('add', 'rebase'),
    ('add', 'worktree'),
    ('apply', 'diff'),
    ('apply', 'pull'),
    ('apply', 'stage'),
    ('checkout', 'cherry-pick'),
    ('checkout', 'merge'),
    ('checkout', 'rebase'),
    ('checkout', 'revert'),
    ('checkout', 'stash'),
    ('checkout', 'worktree'),
    ('cherry-pick', 'commit'),
    ('cherry-pick', 'diff'),
    ('cherry-pick', 'pull'),
    ('cherry-pick', 'reset'),
    ('cherry-pick', 'restore'),
    ('cherry-pick', 'stage'),
    ('cherry-pick', 'status'),
    ('cherry-pick', 'switch'),
    ('cherry-pick', 'update-index'),
    ('commit', 'rebase'),
    ('commit', 'revert'),
    ('commit', 'stash'),
    ('diff', 'merge'),
    ('diff', 'mv'),
    ('diff', 'rebase'),
    ('diff', 'revert'),
    ('diff', 'rm'),
    ('diff', 'stash'),
    ('diff', 'worktree'),
    ('merge', 'pull'),
    ('merge', 'reset'),
    ('merge', 'restore'),
    ('merge', 'stage'),
    ('merge', 'status'),
    ('merge', 'switch'),
    ('merge', 'update-index'),
    ('mv', 'pull'),
    ('mv', 'stage'),
    ('pull', 'rebase'),
    ('pull', 'revert'),
    ('pull', 'rm'),
    ('pull', 'stash'),
    ('pull', 'worktree'),
    ('rebase', 'reset'),
    ('rebase', 'restore'),
    ('rebase', 'stage'),
    ('rebase', 'status'),
    ('rebase', 'switch'),
    ('rebase', 'update-index'),
    ('reset', 'revert'),
    ('reset', 'stash'),
    ('reset', 'worktree'),
    ('restore', 'revert'),
    ('restore', 'stash'),
    ('restore', 'worktree'),
    ('revert', 'stage'),
    ('revert', 'status'),
    ('revert', 'switch'),
    ('revert', 'update-index'),
    ('rm', 'stage'),
    ('stage', 'stash'),
    ('stage', 'worktree'),
    ('stash', 'status'),
    ('stash', 'switch'),
    ('stash', 'update-index'),
    ('status', 'worktree'),
    ('switch', 'worktree'),
    ('update-index', 'worktree'),
    ('branch', 'checkout'),
    ('branch', 'reset'),
    ('checkout', 'gc'),
    ('checkout', 'maintenance'),
    ('checkout', 'push'),
    ('checkout', 'remote'),
    ('checkout', 'tag'),
    ('cherry-pick', 'fetch'),
    ('commit', 'push'),
    ('fetch', 'merge'),
    ('fetch', 'push'),
    ('fetch', 'rebase'),
    ('fetch', 'revert'),
    ('fetch', 'stash'),
    ('gc', 'pull'),
    ('gc', 'reset'),
    ('gc', 'switch'),
    ('maintenance', 'pull'),
    ('maintenance', 'reset'),
    ('maintenance', 'switch'),
    ('pull', 'push'),
    ('pull', 'remote'),
    ('pull', 'tag'),
    ('push', 'reset'),
    ('push', 'switch'),
    ('remote', 'reset'),
    ('remote', 'switch'),
    ('reset', 'tag'),
    ('switch', 'tag'),
    ('add', 'tag'),
    ('apply', 'fetch'),
    ('checkout', 'config'),
    ('config', 'pull'),
    ('config', 'switch'),
    ('fetch', 'mv'),
    ('fetch', 'rm'),
    ('gc', 'stage'),
    ('gc', 'update-index'),
    ('maintenance', 'stage'),
    ('maintenance', 'update-index'),
    ('stage', 'tag'),
    ('tag', 'update-index'),
    ('add', 'clone'),
    ('apply', 'apply'),
    ('apply', 'cherry-pick'),
    ('apply', 'merge'),
    ('apply', 'rebase'),
    ('apply', 'revert'),
    ('apply', 'stash'),
    ('apply', 'worktree'),
    ('checkout', 'checkout-index'),
    ('checkout', 'clone'),
    ('checkout', 'read-tree'),
    ('checkout', 'sparse-checkout'),
    ('checkout', 'submodule'),
    ('checkout', 'write-tree'),
    ('checkout-index', 'commit'),
    ('checkout-index', 'diff'),
    ('checkout-index', 'pull'),
    ('checkout-index', 'reset'),
    ('checkout-index', 'restore'),
    ('checkout-index', 'stage'),
    ('checkout-index', 'status'),
    ('checkout-index', 'switch'),
    ('checkout-index', 'update-index'),
    ('cherry-pick', 'cherry-pick'),
    ('cherry-pick', 'merge'),
    ('cherry-pick', 'mv'),
    ('cherry-pick', 'rebase'),
    ('cherry-pick', 'revert'),
    ('cherry-pick', 'rm'),
    ('cherry-pick', 'stash'),
    ('cherry-pick', 'worktree'),
    ('clone', 'commit'),
    ('clone', 'diff'),
    ('clone', 'pull'),
    ('clone', 'reset'),
    ('clone', 'restore'),
    ('clone', 'stage'),
    ('clone', 'status'),
    ('clone', 'switch'),
    ('clone', 'update-index'),
    ('commit', 'read-tree'),
    ('commit', 'sparse-checkout'),
    ('commit', 'submodule'),
    ('commit', 'write-tree'),
    ('diff', 'read-tree'),
    ('diff', 'sparse-checkout'),
    ('diff', 'submodule'),
    ('diff', 'write-tree'),
    ('merge', 'merge'),
    ('merge', 'mv'),
    ('merge', 'rebase'),
    ('merge', 'revert'),
    ('merge', 'rm'),
    ('merge', 'stash'),
    ('merge', 'worktree'),
    ('mv', 'mv'),
    ('mv', 'rebase'),
    ('mv', 'revert'),
    ('mv', 'stash'),
    ('mv', 'worktree'),
    ('pull', 'read-tree'),
    ('pull', 'sparse-checkout'),
    ('pull', 'submodule'),
    ('pull', 'write-tree'),
    ('read-tree', 'reset'),
    ('read-tree', 'restore'),
    ('read-tree', 'stage'),
    ('read-tree', 'status'),
    ('read-tree', 'switch'),
    ('read-tree', 'update-index'),
    ('rebase', 'revert'),
    ('rebase', 'rm'),
    ('rebase', 'stash'),
    ('rebase', 'worktree'),
    ('reset', 'sparse-checkout'),
    ('reset', 'submodule'),
    ('reset', 'write-tree'),
    ('restore', 'sparse-checkout'),
    ('restore', 'submodule'),
    ('restore', 'write-tree'),
    ('revert', 'revert'),
    ('revert', 'rm'),
    ('revert', 'stash'),
    ('revert', 'worktree'),
    ('rm', 'rm'),
    ('rm', 'stash'),
    ('rm', 'worktree'),
    ('sparse-checkout', 'stage'),
    ('sparse-checkout', 'status'),
    ('sparse-checkout', 'switch'),
    ('sparse-checkout', 'update-index'),
    ('stage', 'submodule'),
    ('stage', 'write-tree'),
    ('stash', 'worktree'),
    ('status', 'submodule'),
    ('status', 'write-tree'),
    ('submodule', 'switch'),
    ('submodule', 'update-index'),
    ('switch', 'write-tree'),
    ('update-index', 'write-tree'),
    ('branch', 'cherry-pick'),
    ('branch', 'maintenance'),
    ('branch', 'merge'),
    ('branch', 'revert'),
    ('branch', 'stash'),
    ('branch', 'worktree'),
    ('checkout', 'notes'),
    ('checkout', 'pack-refs'),
    ('checkout', 'reflog'),
    ('checkout', 'symbolic-ref'),
    ('checkout', 'update-ref'),
    ('cherry-pick', 'gc'),
    ('cherry-pick', 'maintenance'),
    ('cherry-pick', 'push'),
    ('cherry-pick', 'remote'),
    ('cherry-pick', 'tag'),
    ('clone', 'fetch'),
    ('commit', 'notes'),
    ('commit', 'pack-refs'),
    ('fetch', 'pack-refs'),
    ('fetch', 'submodule'),
    ('gc', 'maintenance'),
    ('gc', 'merge'),
    ('gc', 'push'),
    ('gc', 'revert'),
    ('maintenance', 'push'),
    ('maintenance', 'remote'),
    ('maintenance', 'revert'),
    ('maintenance', 'tag'),
    ('maintenance', 'worktree'),
    ('merge', 'push'),
)


def seed(base, trace, table, algorithm='sha1'):
    r = Repo(base, FORI, trace, table, algorithm=algorithm)
    for name in ('add', 'refresh', *INDEX):
        (r.root / name).write_bytes(b'old\n')
    r.git('add .')
    r.git('commit -qm base')
    r.a, r.b = r.b, r.oid()
    r.git('branch topic')
    r.git('branch log HEAD~')
    r.git('update-ref -m advance refs/heads/log HEAD')
    r.git('remote add legacy ../unused')
    r.git('update-ref refs/remotes/legacy/main HEAD')
    r.commit('picked')
    r.git('branch change')
    r.git('reset -q --hard HEAD~')
    r.git('clone -q . ../source')
    (base / 'source/incoming').write_bytes(b'incoming\n')
    r.git('-C ../source add incoming')
    r.git('-C ../source commit -qm incoming')
    r.git(['remote', 'add', 'origin', str(base / 'source')])
    return r


def prepare(r, name, other):
    if name in ('status', 'diff'):
        os.utime(r.root / 'refresh', (1700000000, 1700000000))
        return name + (' --porcelain' if name == 'status' else ' -- refresh')
    if name == 'fetch':
        return 'fetch -q origin'
    if name == 'clone':
        return 'clone -q --branch topic . ../copy'
    if name == 'checkout-index':
        (r.root / 'two').unlink()
        return 'checkout-index -u -- two'
    if name == 'read-tree':
        r.git('update-index --force-remove two')
        return 'read-tree HEAD'
    if name == 'write-tree':
        r.git('update-index --force-remove two')
        return 'write-tree'
    if name == 'submodule':
        (r.root / '.gitmodules').write_text('[submodule "child"]\n path = child\n url = ../before\n')
        return 'submodule set-url child ../after'
    if name == 'sparse-checkout':
        return 'sparse-checkout set --cone inside'
    if name == 'pack-refs':
        return 'pack-refs --all'
    if name == 'stash' and other == 'rebase':
        (r.root / 'extra').write_bytes(b'stashed\n')
        return 'stash push -q -u'
    if name == 'stash':
        (r.root / 'one').write_bytes(b'stashed\n')
        return 'stash push -q -- one'
    if name == 'push':
        r.git('remote add local .')
        return 'push -q local topic:refs/heads/pushed'
    if name in ('pull', 'merge', 'rebase', 'cherry-pick', 'revert', 'worktree', 'gc', 'maintenance'):
        return {'pull': 'pull -q --ff-only origin main', 'merge': 'merge --ff-only change',
                'rebase': 'rebase change', 'cherry-pick': 'cherry-pick change', 'revert': 'revert --no-edit ' + r.a,
                'worktree': 'worktree add -q --detach ../linked topic', 'gc': 'gc --no-detach --quiet',
                'maintenance': 'maintenance run --task=pack-refs'}[name]
    if name == 'switch' or (name == 'checkout' and other in BRANCH_CHECKOUT):
        return name + ' -q topic'
    if name == 'branch' and other != 'config':
        return 'branch copy topic'
    if name == 'reset' and other in ('fetch', 'branch'):
        return 'reset -q --soft HEAD~'
    if name == 'reset' and other in ('cherry-pick', 'revert', 'rebase'):
        return 'reset -q --hard HEAD'
    if name == 'apply':
        (r.base / 'edit').write_bytes(b'diff --git a/apply b/apply\n--- a/apply\n+++ b/apply\n@@ -1 +1 @@\n-old\n+new\n')
        return 'apply --cached ../edit'
    if other == 'rebase':
        # A rebase must start with a clean tracked tree.
        if name in ('add', 'stage', 'update-index'):
            (r.root / 'extra').write_bytes(b'new\n')
            return name + (' --add' if name == 'update-index' else '') + ' -- extra'
        if name == 'commit':
            return 'commit --allow-empty -qm saved'
        if name in ('checkout', 'restore'):
            os.utime(r.root / name, (1700000000, 1700000000))
            return name + ' -- ' + name
    if name in ('add', 'stage', 'commit', 'update-index', 'restore', 'checkout', 'reset'):
        path = 'add' if name == 'stage' else name
        (r.root / path).write_bytes(b'new\n')
        if name == 'reset':
            r.git('add reset')
        if name == 'commit':
            return 'commit -qm saved --only -- commit'
        return name + ' -- ' + path
    return {'mv': 'mv mv moved', 'rm': 'rm -q rm', 'notes': 'notes add -m saved topic',
            'config': 'config set demo.key saved', 'branch': 'branch --set-upstream-to=legacy/main main',
            'remote': 'remote rename legacy renamed', 'tag': 'tag mark topic', 'update-ref': 'update-ref refs/heads/new HEAD',
            'symbolic-ref': 'symbolic-ref refs/heads/alias refs/heads/main', 'reflog': 'reflog delete log@{1}'}[name]


def verify(r, name, other, incoming):
    if name in ('add', 'stage', 'apply', 'update-index'):
        path = 'add' if name == 'stage' else name
        check(r.git('show :' + ('extra' if other == 'rebase' and name != 'apply' else path)) == b'new', name)
    elif name == 'commit':
        check(r.git('log -1 --format=%s') == b'saved' and r.oid('HEAD~') == r.b, name)
        if other != 'rebase':
            check(r.git('show HEAD:commit') == b'new', name)
    elif name in ('fetch', 'pull'):
        check(r.oid('refs/remotes/origin/main') == incoming, name)
        if name == 'pull':
            check(r.oid() == incoming and r.git('show :incoming') == b'incoming', name)
    elif name in ('merge', 'rebase', 'cherry-pick'):
        check(r.oid('HEAD~') == r.b and r.git('show HEAD:picked') == b'picked' and r.git('show :picked') == b'picked', name)
    elif name == 'revert':
        check(not r.git('ls-files -- two') and not r.git('ls-tree HEAD -- two') and r.oid('HEAD~') == r.b, name)
    elif name == 'stash' and other == 'rebase':
        check(r.git('show refs/stash^3:extra') == b'stashed' and not (r.root / 'extra').exists(), name)
    elif name == 'stash':
        check(r.git('show refs/stash:one') == b'stashed' and (r.root / 'one').read_bytes() == b'one\n', name)
    elif name == 'worktree':
        check(r.git('-C ../linked rev-parse HEAD').decode() == r.b, name)
    elif name == 'push':
        check(r.oid('pushed') == r.b and r.oid('refs/remotes/local/pushed') == r.b, name)
    elif name == 'clone':
        check(r.git('-C ../copy rev-parse HEAD').decode() == r.b and (r.base / 'copy/one').read_bytes() == b'one\n', name)
    elif name == 'checkout-index':
        check((r.root / 'two').read_bytes() == b'two\n', name)
    elif name == 'read-tree':
        check(r.git('show :two') == b'two', name)
    elif name == 'write-tree':
        r.git(['cat-file', '-e', r.expected_tree])
    elif name == 'submodule':
        check(r.git('config -f .gitmodules submodule.child.url') == b'../after', name)
    elif name == 'sparse-checkout':
        check(r.git('sparse-checkout list') == b'inside', name)
    elif name in ('gc', 'maintenance', 'pack-refs'):
        check((r.dot / 'packed-refs').exists() and not (r.dot / 'gc.pid').exists(), name)
        r.git('fsck --connectivity-only --no-dangling')
    elif name == 'branch' and other != 'config':
        check(r.oid('copy') == r.b, name)
    elif name == 'switch' or (name == 'checkout' and other in BRANCH_CHECKOUT):
        check(r.git('symbolic-ref HEAD') == b'refs/heads/topic', name)
    elif name in ('checkout', 'restore'):
        check((r.root / name).read_bytes() == b'old\n', name)
    elif name == 'reset':
        check(r.oid() == r.a if other in ('fetch', 'branch') else r.git('show :reset') == b'old', name)
    elif name in ('rm', 'mv'):
        check(not (r.root / name).exists() and not r.git('ls-files -- ' + name), name)
        if name == 'mv':
            check(r.git('show :moved') == b'old', name)
    elif name not in ('status', 'diff'):
        cmd, expected = {'config': ('config get demo.key', 'saved'), 'branch': ('config get branch.main.remote', 'legacy'),
                         'remote': ('remote get-url renamed', '../unused'), 'notes': ('notes show topic', 'saved'),
                         'tag': ('rev-parse mark', r.b), 'update-ref': ('rev-parse new', r.b),
                         'symbolic-ref': ('symbolic-ref refs/heads/alias', 'refs/heads/main'),
                         'reflog': ('reflog show --format=%H log', r.b)}[name]
        check(r.git(cmd) == expected.encode(), name)


class RebaseReceipt:
    """A failed Git fast-forward still writes ORIG_HEAD before trying index.lock."""

    def __init__(self, r, number, incoming):
        self.r = r
        self.number = number
        self.incoming = incoming
        self.base = r.b.encode()
        self.change = r.oid('change').encode()
        self.refs = self.ref_image()
        self.index = (r.dot / 'index').read_bytes()
        self.head = self.log('HEAD')
        self.main = self.log('refs/heads/main')
        self.fetch = None
        self.peer = None
        check(self.orig() == self.change != self.base, (number, 'missing ORIG_HEAD transition'))
        check(not os.path.lexists(r.dot / 'FETCH_HEAD'), (number, 'unexpected FETCH_HEAD'))
        check(self.refs[b'refs/heads/main'] == (self.base, b''), (number, 'unexpected main'))
        if incoming:
            check(b'refs/remotes/origin/main' not in self.refs, (number, 'existing pull tracking ref'))
            self.refs[b'refs/remotes/origin/main'] = (incoming.encode(), b'')

    def ref_image(self):
        rows = self.r.git('for-each-ref --format=%(refname):%(objectname):%(symref)')
        return {name: (oid, sym) for name, oid, sym in (row.split(b':') for row in rows.splitlines())}

    def log(self, name):
        return self.r.git(['reflog', 'show', '--format=%H:%gs', name]).splitlines()

    def orig(self):
        sym = self.r.run('symbolic-ref --no-recurse -q ORIG_HEAD')
        if sym.returncode == 0:
            return ('symbolic', sym.stdout.strip())
        check(sym.returncode == 1 and not sym.stdout, (self.number, 'cannot observe ORIG_HEAD', sym))
        return self.r.oid('ORIG_HEAD').encode()

    def checkout(self, tip):
        # Compare staged modes, IDs and stages as well as the actual flat fixture files.
        # Status alone can report a clean tree when HEAD moved to the wrong commit.
        r = self.r
        expected = r.git(['ls-tree', '-rz', tip.decode()]).removesuffix(b'\0').split(b'\0')
        index = b''.join(row.replace(b' blob ', b' ').replace(b'\t', b' 0\t') + b'\0' for row in expected)
        entries = [p for p in sorted(r.root.iterdir()) if p.name != '.git']
        check(all(p.is_file() and not p.is_symlink() for p in entries), (self.number, 'unexpected worktree entry'))
        ids = r.git(['hash-object', '--no-filters', '--', *(p.name for p in entries)]).splitlines()
        check(len(entries) == len(ids), (self.number, 'wrong worktree hash count'))
        disk = [(b'100755' if p.stat().st_mode & 0o111 else b'100644') + b' blob ' + oid + b'\t' + os.fsencode(p.name)
                for p, oid in zip(entries, ids)]
        return {'HEAD': r.oid().encode(), 'symbolic': r.git('symbolic-ref --no-recurse HEAD'), 'ORIG_HEAD': self.orig(),
                'index': r.git('ls-files -s -z') == index, 'worktree': disk == expected,
                'locks': sorted(str(p.relative_to(r.dot)) for p in r.dot.rglob('*.lock'))}

    def failed_peer(self, result):
        check(result.returncode == 1 and b'index.lock' in result.stderr, (self.number, result))
        lock = self.r.dot / 'index.lock'
        check(not lock.is_symlink() and lock.is_file() and lock.stat().st_size == 0, (self.number, 'damaged index lock'))
        check((self.r.dot / 'index').read_bytes() == self.index, (self.number, 'published index while locked'))
        self.peer = self.checkout(self.base)
        self.verify(None)

    def verify(self, status):
        finished = status is not None
        r = self.r
        tip = self.change if finished else self.base
        state = self.checkout(tip) if finished else self.peer
        expected = {'HEAD': tip, 'symbolic': b'refs/heads/main', 'ORIG_HEAD': self.base,
                    'index': True, 'worktree': True, 'locks': [] if finished else ['index.lock']}
        refs = dict(self.refs)
        refs[b'refs/heads/main'] = (tip, b'')
        head, main = self.head, self.main
        if finished:
            head = [tip + b':rebase (finish): returning to refs/heads/main',
                    tip + b':rebase (start): checkout change', *head]
            main = [tip + b':rebase (finish): refs/heads/main onto ' + tip, *main]
        observed = self.ref_image()
        checks = {key: state[key] == value for key, value in expected.items()}
        checks.update({'refs': observed == refs, 'HEAD log': self.log('HEAD') == head,
                       'main log': self.log('refs/heads/main') == main, 'peer observed': self.peer is not None})
        path = r.dot / 'FETCH_HEAD'
        if self.incoming:
            check(path.is_file() and not path.is_symlink(), (self.number, 'missing or redirected FETCH_HEAD'))
            data = path.read_bytes()
            if not finished:
                self.fetch = data
            checks['FETCH_HEAD'] = (data == self.fetch and len(data.splitlines()) == 1
                                    and data.startswith(self.incoming.encode() + b"\t\tbranch 'main' of "))
            checks['tracking log'] = (b'refs/remotes/origin/main' in observed
                                      and self.log('refs/remotes/origin/main') == [
                                          self.incoming.encode() + b':pull -q --ff-only origin main: storing head'])
        else:
            checks['no fetch'] = not os.path.lexists(path)
        if finished:
            checks['status'] = status == (0, 1)
            journals = ('rebase-merge', 'rebase-apply', 'MERGE_HEAD', 'REBASE_HEAD')
            checks['no journal'] = not any(os.path.lexists(r.dot / name) for name in journals)
            checks['fsck'] = not r.run('fsck --full --strict').returncode
        failed = [key for key, ok in checks.items() if not ok]
        check(not failed, ('rebase receipt', failed, self.number, status, r.errors, 'peer', self.peer,
                           'observed', state, 'expected', expected, 'index/worktree target', tip, 'refs', observed))


def run(base, trace, number, pair, first_candidate, reverse, original, incoming):
    r = Repo(base, FORI, trace, (original.dot / 'reftable').exists(), seed=original)
    if 'sparse-checkout' in pair:
        # A concurrent reader needs a published pattern file before the rule change.
        r.git('sparse-checkout set --cone outside')
    first, second = reversed(pair) if reverse else pair
    commands = [prepare(r, first, second), prepare(r, second, first)]
    if first == 'submodule' and not first_candidate:
        # The system shell strips the tracer before Git's script execs this helper.
        commands[0] = commands[0].replace('submodule ', 'submodule--helper ')
    if 'write-tree' in pair:
        # Hash the flat fixture index without storing the expected tree.
        tree = bytearray()
        for row in r.git('ls-files --stage').splitlines():
            mode, oid, _, path = row.split()
            tree.extend(mode + b' ' + path + b'\0' + bytes.fromhex(oid.decode()))
        r.expected_tree = r.git('hash-object -t tree --stdin', tree).decode()
    # Exercise both the optimistic check before locking and a held foreign lock.
    if number <= 60:
        held = not first_candidate and first in INDEX + ['add', 'stage'] and 'fetch' not in pair
    else:
        writers = INDEX + 'add stage pull merge rebase cherry-pick revert stash checkout-index read-tree write-tree'.split()
        held = first in writers and not commands[0].startswith('reset -q --soft')
        if first == 'sparse-checkout':
            held = not first_candidate
    gate = 'after-create index.lock' if held else 'create lock'
    if first == 'worktree':
        gate = 'create worktrees/linked/locked' if not first_candidate else 'before-exclusive worktrees/linked/locked'
    receipt = None
    if first_candidate and first == 'rebase' and second in ('pull', 'merge'):
        receipt = RebaseReceipt(r, number, incoming if second == 'pull' else None)
    status = r.overlap(commands[0], gate, commands[1], pause_candidate=first_candidate,
                       held=['index.lock'] if held else [], failed_peer=receipt.failed_peer if receipt else None)
    if receipt:
        receipt.verify(status)
    if r.errors:
        check(len(r.errors) == 1 and (
            (held and status in ((0, 1), (0, 128)) and 'index.lock' in r.errors[0])
            or (held and second == 'gc' and status == (0, 128)
                and 'cannot prune while an index is locked' in r.errors[0])
            or (first == 'fetch' and second == 'pull' and status == (128, 0)
                and "refs/remotes/origin/main" in r.errors[0] and 'reference already exists' in r.errors[0])
            or (first_candidate and status == (128, 0) and f'index changed during {first} preflight' in r.errors[0])),
            (number, first_candidate, commands, status, r.errors))
    for code, name, other in zip(status, (first, second), (second, first)):
        if not code:
            verify(r, name, other, incoming)
    check(not list(r.dot.rglob('*.lock')), 'stale lock')
    state = r.run('status --porcelain', exe=FORI)
    check(not state.returncode and state.stdout.rstrip(b'\n') == r.git('status --porcelain'), 'status')
    return status


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('cases', nargs='*', type=int)
    parser.add_argument('--shard', type=int, choices=range(1, 5), help='one of four 40-pair shards for 181–340')
    args = parser.parse_args()
    selected = args.cases
    if args.shard:
        if selected:
            parser.error('choose case numbers or a shard')
        start = 181 + (args.shard - 1) * 40
        selected = range(start, start + 40)
    if any(n < 1 or n > len(PAIRS) for n in selected):
        parser.error(f'case numbers must be in 1..{len(PAIRS)}')
    with TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        trace = build_trace(root)
        for tool in (GIT, FORI):
            require_dynamic(tool, trace, root)
        seeds = [seed(root / str(table), trace, table) for table in (False, True)]
        for number, pair in enumerate(PAIRS, 1):
            if selected and number not in selected:
                continue
            original = seeds[('fetch' in pair or 'tag' in pair) and not {'maintenance', 'pack-refs'} & set(pair)]
            incoming = original.git('-C ../source rev-parse HEAD').decode()
            results = []
            for candidate, reverse in product((False, True), repeat=2):
                with TemporaryDirectory(dir=root) as case:
                    results.append(run(Path(case), trace, number, pair, candidate, reverse, original, incoming))
            print(number, *pair, results, flush=True)
