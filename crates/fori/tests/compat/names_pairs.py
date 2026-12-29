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
)


def seed(base, trace, table):
    r = Repo(base, FORI, trace, table, algorithm='sha1')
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
    return {'mv': 'mv mv moved', 'rm': 'rm -q rm', 'notes': 'notes add -m saved HEAD',
            'config': 'config set demo.key saved', 'branch': 'branch --set-upstream-to=legacy/main main',
            'remote': 'remote rename legacy renamed', 'tag': 'tag mark', 'update-ref': 'update-ref refs/heads/new HEAD',
            'symbolic-ref': 'symbolic-ref refs/heads/alias refs/heads/main', 'reflog': 'reflog delete log@{1}'}[name]


def verify(r, name, other, incoming):
    if name in ('add', 'stage', 'apply', 'update-index'):
        path = 'add' if name == 'stage' else name
        check(r.git('show :' + ('extra' if other == 'rebase' else path)) == b'new', name)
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
    elif name == 'stash':
        check(r.git('show refs/stash:one') == b'stashed' and (r.root / 'one').read_bytes() == b'one\n', name)
    elif name == 'worktree':
        check(r.git('-C ../linked rev-parse HEAD').decode() == r.b, name)
    elif name == 'push':
        check(r.oid('pushed') == r.b and r.oid('refs/remotes/local/pushed') == r.b, name)
    elif name in ('gc', 'maintenance'):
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
                         'remote': ('remote get-url renamed', '../unused'), 'notes': ('notes show HEAD', 'saved'),
                         'tag': ('rev-parse mark', r.b), 'update-ref': ('rev-parse new', r.b),
                         'symbolic-ref': ('symbolic-ref refs/heads/alias', 'refs/heads/main'),
                         'reflog': ('reflog show --format=%H log', r.b)}[name]
        check(r.git(cmd) == expected.encode(), name)


def run(base, trace, number, pair, first_candidate, reverse, original, incoming):
    r = Repo(base, FORI, trace, (original.dot / 'reftable').exists(), seed=original)
    first, second = reversed(pair) if reverse else pair
    commands = [prepare(r, first, second), prepare(r, second, first)]
    # Exercise both the optimistic check before locking and a held foreign lock.
    if number <= 60:
        held = not first_candidate and first in INDEX + ['add', 'stage'] and 'fetch' not in pair
    else:
        held = (first in INDEX + 'add stage pull merge rebase cherry-pick revert stash'.split()
                and not commands[0].startswith('reset -q --soft'))
    gate = 'after-create index.lock' if held else 'create lock'
    if first == 'worktree':
        gate = 'create worktrees/linked/locked' if not first_candidate else 'link worktrees/linked/locked'
    status = r.overlap(commands[0], gate, commands[1], pause_candidate=first_candidate,
                       held=['index.lock'] if held else [])
    if r.errors:
        check(len(r.errors) == 1 and (
            (held and status in ((0, 1), (0, 128)) and 'index.lock' in r.errors[0])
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
    selected = parser.parse_args().cases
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
            original = seeds['fetch' in pair or 'tag' in pair]
            incoming = original.git('-C ../source rev-parse HEAD').decode()
            results = []
            for candidate, reverse in product((False, True), repeat=2):
                with TemporaryDirectory(dir=root) as case:
                    results.append(run(Path(case), trace, number, pair, candidate, reverse, original, incoming))
            print(number, *pair, results, flush=True)
