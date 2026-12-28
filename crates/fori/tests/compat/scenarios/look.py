import random

from . import seed, step


def fork(r):
    seed(r)
    r.setup('branch', 'topic')
    r.setup('mv', 'a', 'odd\tfile')
    r.setup('commit', '-qm', 'rename')
    r.setup('switch', '-q', 'topic')
    r.write('binary', b'\0binary\r\n')
    r.setup('add', 'binary')
    r.setup('commit', '-qm', 'side')
    r.setup('switch', '-q', 'main')
    r.setup('merge', '--no-ff', 'topic', '-qm', 'merge')
    r.setup('tag', '-am', 'inner', 'inner', 'HEAD^1')
    r.setup('tag', '-am', 'outer', 'outer', 'inner')
    r.setup('pack-refs', '--all')
    r.setup('branch', 'loose', 'HEAD^2')


def revisions(r):
    fork(r)
    for flag in ('--date-order', '--author-date-order', '--topo-order', '--first-parent',
                 '--reverse', '--merges', '--no-merges', '--max-parents=0', '--min-parents=2',
                 '--since=@1699999999', '--until=@1699999999'):
        yield step('rev-list', flag, 'HEAD')
    for args in [('--all',), ('--branches', '--not', 'topic'), ('--tags',),
                 ('--branches=t*',), ('--tags=out*',), ('--branches=main',),
                 ('HEAD^1..',), ('HEAD', '^topic'), ('HEAD^!',), ('HEAD^@',),
                 ('--left-right', 'outer...topic'), ('--left-right', '--count', 'topic...outer'),
                 ('--ancestry-path', 'HEAD~2..HEAD'), ('--skip=1', '-n', '2', 'HEAD'),
                 ('--max-count=1', '--count', 'HEAD'), ('-2', 'HEAD'), (':/side',),
                 ('HEAD', '--', 'binary'), ('--full-history', 'HEAD', '--', 'odd\tfile'),
                 ('--simplify-merges', 'HEAD', '--', 'a')]:
        yield step('rev-list', *args)
    r.setup('switch', '--detach', '-q')
    r.setup('commit', '--allow-empty', '-qm', 'detached')
    yield step('rev-list', '--all')


def implicit_paths(r):
    seed(r)
    r.write('subdir/file', b'one\n')
    r.setup('add', 'subdir')
    r.setup('commit', '-qm', 'directory')
    r.setup('commit', '--allow-empty', '-qm', 'empty')
    for paths in [('subdir',), ('subdir/',), ('./subdir/file',), ('a', 'subdir'), ('.',), ('--', '.')]:
        yield step('rev-list', 'HEAD', *paths)
    r.cwd = r.root/'subdir'
    yield step('rev-list', 'HEAD', '.')
    yield step('rev-list', 'HEAD', 'file')


def empty(r):
    yield step('rev-list', '--all')
    yield step('rev-list', '--count', '--branches')


def bases(r):
    fork(r)
    for args in [('HEAD', 'topic'), ('--all', 'outer', 'topic'),
                 ('--is-ancestor', 'topic', 'HEAD'), ('--is-ancestor', 'HEAD', 'topic'),
                 ('--octopus', 'main', 'outer', 'topic'), ('-a', 'topic', 'outer', 'main'),
                 ('--fork-point', 'main', 'topic'), ('--fork-point', 'topic')]:
        yield step('merge-base', *args)
    sibling = r.setup('commit-tree', 'HEAD^{tree}', '-p', 'topic', '-p', 'outer^{}',
                      '-m', 'other merge').strip().decode()
    yield step('merge-base', 'HEAD', sibling)
    yield step('merge-base', '--all', 'HEAD', sibling)
    r.setup('branch', '-f', 'topic', 'HEAD^1')
    yield step('merge-base', '--fork-point', 'topic', 'loose')
    root = r.setup('commit-tree', 'HEAD^{tree}', '-m', 'unrelated').strip().decode()
    yield step('merge-base', 'main', root)


def tracking(r):
    fork(r)
    r.setup('update-ref', 'refs/remotes/origin/main', 'topic')
    r.setup('symbolic-ref', 'refs/remotes/origin/HEAD', 'refs/remotes/origin/main')
    r.setup('config', 'remote.origin.url', '.')
    r.setup('config', 'remote.origin.fetch', '+refs/heads/*:refs/remotes/origin/*')
    r.setup('branch', '--set-upstream-to=origin/main', 'main')


def branches(r):
    yield step('branch', '--show-current')
    yield step('branch', '--list')
    tracking(r)
    for args in [(), ('--show-current',), ('--list', '*o*'), ('-a',), ('-r',), ('-v',), ('-vv',),
                 ('-avv',), ('-rvv',), ('-a', '--list', 'origin/*'), ('--sort=-refname',),
                 ('--merged', 'topic'), ('--contains=HEAD',), ('--points-at', 'topic'),
                 ('--format=%(HEAD)%(refname:short)%00%(upstream:short)%(upstream:track)',),
                 ('-a', '--format=%(refname) %(symref) %(objectname:short) %(subject)')]:
        yield step('branch', *args)
    r.setup('switch', '--detach', '-q', 'topic')
    yield step('branch', '--show-current')
    yield step('branch', '-avv')
    yield step('branch', '--format=%(HEAD)%(refname) %(subject)')
    r.setup('commit', '--allow-empty', '-qm', 'detached')
    yield step('branch', '--list')
    r.setup('switch', '--detach', '-q', 'HEAD~1')
    yield step('branch', '-v')


def ref_pages(r):
    seed(r)
    updates = ''.join(f'create refs/heads/page/{i:04} HEAD\n' for i in range(520))
    r.setup('update-ref', '--stdin', data=updates.encode())
    r.setup('pack-refs', '--all')
    r.setup('symbolic-ref', 'refs/heads/alias', 'refs/heads/page/0519')
    yield step('for-each-ref', '--format=%(refname)%00%(symref)%00%(objectname)')
    yield step('for-each-ref', '--sort=-refname', '--count=10', '--format=%(refname:short)')
    yield step('rev-list', '--branches=page/*', '--count')


def references(r):
    yield step('for-each-ref')
    tracking(r)
    yield step('for-each-ref')
    for fmt in ['%(refname)%00%(symref)%00%(objectname)%00%(*objectname)',
                '%(HEAD) %(refname:short) %(symref:short) %(objectname:short) %(*objectname:short=9)',
                '%(refname:lstrip=2) %(refname:rstrip=-2) %(objecttype) %(objectsize) %(*objecttype)',
                '%(authorname) %(authoremail:trim) %(committeremail) %(authordate:unix) %(creator)',
                '%(taggername) %(taggerdate:raw) %(tag) %(type) %(object) %(*subject)',
                '%(creatordate) %(committerdate:short) %(authordate:iso) %(taggerdate:iso-strict)',
                '%(upstream) %(upstream:short) %(upstream:track) %(upstream:trackshort)',
                '%(upstream:remotename) %(upstream:remoteref) %(worktreepath)',
                '%(tree) %(parent:short) %(subject) %(body) %(contents:size) %(contents)',
                '%(if)%(HEAD)%(then)current%(else)%(refname:short)%(end)%%',
                '%(if:equals=tag)%(objecttype)%(then)%(tag)%(else)%(refname:strip=1)%(end)']:
        yield step('for-each-ref', '--format='+fmt)
    for args in [('--sort=-refname', '--count=3'), ('--sort=objectsize', 'refs/heads/'),
                 ('--sort=-refname', '--sort=-committerdate'), ('--sort=creatordate', 'refs/tags'),
                 ('--points-at', 'HEAD^1'), ('--points-at=inner',), ('--merged=topic',),
                 ('--contains', 'topic'), ('--no-contains=HEAD',), ('--no-merged', 'topic'),
                 ('--contains=HEAD', 'refs/heads/*'), ('--omit-empty', '--format=%(symref)')]:
        yield step('for-each-ref', *args)
    r.setup('switch', '--detach', '-q')
    yield step('for-each-ref', '--format=%(HEAD)%(refname)', 'refs/heads')


def random_walk(r):
    rng = random.Random(17301)
    stream = []
    for i in range(1, 33):
        stream.extend([f'commit refs/heads/r{i}', f'mark :{i}',
                       f'committer Test <test@example.org> {1700000000+i} +0000',
                       'data 1', 'x'])
        if i > 1:
            parent = rng.randrange(max(1, i-4), i)
            stream.append(f'from :{parent}')
            if i > 3 and rng.randrange(2):
                other = rng.randrange(1, i)
                if other != parent:
                    stream.append(f'merge :{other}')
        stream.extend([f'M 100644 inline f{rng.randrange(3)}', 'data 1', chr(65+i%26), ''])
    r.setup('fast-import', '--quiet', data=('\n'.join(stream)+'\n').encode())
    for _ in range(8):
        a, b = rng.sample(range(10, 33), 2)
        order = rng.choice(['--date-order', '--topo-order', '--author-date-order', '--reverse'])
        select = rng.choice(['--first-parent', '--count', '--left-right', '--no-merges', '--merges'])
        yield step('rev-list', order, select, f'-{rng.randrange(1, 15)}', f'r{a}...r{b}')


cases = {'rev-list.walk': revisions, 'rev-list.empty': empty, 'rev-list.random': random_walk,
         'merge-base.bases': bases, 'for-each-ref.list': references, 'for-each-ref.pages': ref_pages,
         'branch.list': branches, 'rev-list.implicit-paths': implicit_paths}
