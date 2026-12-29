"""Daily cross-client pairs: pause each side in turn and verify both receipts."""
from itertools import product
import os
from pathlib import Path
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, Repo, build_trace, check, require_dynamic


INDEX = 'commit update-index restore checkout reset rm mv apply switch'.split()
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
    r.git('clone -q . ../source')
    r.git('-C ../source commit -qm incoming --allow-empty')
    r.git(['remote', 'add', 'origin', str(base / 'source')])
    return r


def prepare(r, name, other):
    if name in ('status', 'diff'):
        os.utime(r.root / 'refresh', (1700000000, 1700000000))
        return name + (' --porcelain' if name == 'status' else ' -- refresh')
    if name == 'fetch':
        return 'fetch -q origin'
    if name == 'switch' or (name == 'checkout' and other == 'fetch'):
        return name + ' -q topic'
    if name == 'reset' and other == 'fetch':
        return 'reset -q --soft HEAD~'
    if name == 'apply':
        (r.base / 'edit').write_bytes(b'diff --git a/apply b/apply\n--- a/apply\n+++ b/apply\n@@ -1 +1 @@\n-old\n+new\n')
        return 'apply --cached ../edit'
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
        check(r.git('show :' + path) == b'new', name)
    elif name == 'commit':
        check(r.git('show HEAD:commit') == b'new' and r.oid('HEAD~') == r.b, name)
    elif name == 'fetch':
        check(r.oid('refs/remotes/origin/main') == incoming, name)
    elif name == 'switch' or (name == 'checkout' and other == 'fetch'):
        check(r.git('symbolic-ref HEAD') == b'refs/heads/topic', name)
    elif name in ('checkout', 'restore'):
        check((r.root / name).read_bytes() == b'old\n', name)
    elif name == 'reset':
        check(r.oid() == r.a if other == 'fetch' else r.git('show :reset') == b'old', name)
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
    held = not first_candidate and first in INDEX + ['add', 'stage'] and 'fetch' not in pair
    gate = 'after-create index.lock' if held else 'create lock'
    status = r.overlap(commands[0], gate, commands[1], pause_candidate=first_candidate,
                       held=['index.lock'] if held else [])
    if r.errors:
        check(len(r.errors) == 1 and (
            (held and status[1] and not status[0] and 'index.lock' in r.errors[0])
            or (first_candidate and status == (128, 0) and 'index changed during add preflight' in r.errors[0])),
            (number, first_candidate, commands, status, r.errors))
    for code, name, other in zip(status, (first, second), (second, first)):
        if not code:
            verify(r, name, other, incoming)
    check(not list(r.dot.rglob('*.lock')), 'stale lock')
    state = r.run('status --porcelain', exe=FORI)
    check(not state.returncode and state.stdout.rstrip(b'\n') == r.git('status --porcelain'), 'status')
    return status


if __name__ == '__main__':
    with TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        trace = build_trace(root)
        for tool in (GIT, FORI):
            require_dynamic(tool, trace, root)
        seeds = [seed(root / str(table), trace, table) for table in (False, True)]
        for number, pair in enumerate(PAIRS, 1):
            original = seeds['fetch' in pair or 'tag' in pair]
            incoming = original.git('-C ../source rev-parse HEAD').decode()
            results = []
            for candidate, reverse in product((False, True), repeat=2):
                with TemporaryDirectory(dir=root) as case:
                    results.append(run(Path(case), trace, number, pair, candidate, reverse, original, incoming))
            print(number, *pair, results, flush=True)
