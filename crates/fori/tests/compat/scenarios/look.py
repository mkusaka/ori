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


def tree_diff(r):
    fork(r)
    for args in [('-r', 'HEAD~2', 'HEAD'), ('-r', '--name-only', '-z', 'HEAD^'),
                 ('-r', '-M', '--name-status', 'HEAD~2', 'HEAD'), ('-p', 'HEAD~2', 'HEAD'),
                 ('-p', '-M', '--stat', '--numstat', '--shortstat', 'HEAD~2', 'HEAD'),
                 ('--root', '-r', 'HEAD~2'), ('-r', '--quiet', 'HEAD^'),
                 ('-r', '--exit-code', 'HEAD^'), ('-p', '-z', '--raw', 'HEAD~2', 'HEAD'),
                 ('-r', '--no-commit-id', '--abbrev=9', 'outer'), ('--name-status', 'HEAD'),
                 ('-r', '--exit-code', 'HEAD', 'HEAD'), ('-M', '--numstat', '-z', 'HEAD~2', 'HEAD')]:
        yield step('diff-tree', *args)
    for name, data in [('foo bar', b'abc'), ('dir/a', b'\n'), ('dir/z', b'123\n456\n'),
                       ('empty', b''), ('crlf', b'a\r\nb\r\n'), ('line\nbreak', b'old\n')]:
        r.write(name, data)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'new')
    for args in [('-p',), ('--name-only',), ('--stat',), ('--raw', '--stat'), ('--shortstat',),
                 ('--no-commit-id', '--numstat', '-z'), ('--abbrev', '-r', '-z')]:
        yield step('diff-tree', *args, 'HEAD')
    r.write('dir/z', b'123\nnew\n456\n')
    r.write('crlf', b'a\nb\n')
    r.write('binary', b'\0binary2')
    r.write('foo bar', b'abc xyz\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'change')
    for args in [(), ('--name-only',), ('--name-status', '-z'), ('--raw',), ('-p', '-U0'),
                 ('-w',), ('-b',), ('--ignore-cr-at-eol',), ('--stat', '--numstat'), ('--quiet',)]:
        yield step('diff', *args, 'HEAD^', 'HEAD')
    yield step('diff', 'HEAD^', 'HEAD', '--', 'dir')
    yield step('diff-tree', '--name-only', 'HEAD^', 'HEAD')


def index_diff(r):
    fork(r)
    r.setup('mv', 'odd\tfile', 'new name')
    r.write('binary', b'\0content\n')
    r.write('empty', b'')
    r.setup('add', '.')
    for args in [(), ('--name-only',), ('--raw', '-z'), ('--stat', '--numstat'), ('-p',),
                 ('-M', '--name-status'), ('-C', '-p'), ('--quiet',), ('--exit-code',)]:
        yield step('diff-index', '--cached', *args, 'HEAD')
    yield step('diff', '--cached')
    yield step('diff', '--cached', '-p', '--', 'binary')


def work_diff(r):
    fork(r)
    r.write('odd\tfile', b'new\n')
    r.write('new', b'new\n')
    r.setup('add', 'new')
    r.write('file', b'ita')
    r.setup('add', '-N', 'file')
    (r.root / 'binary').unlink()
    for cmd, rev in [('diff-files', ()), ('diff', ()), ('diff-index', ('HEAD',)), ('diff', ('HEAD',))]:
        for flags in [(), ('--raw',), ('--name-status', '-z'), ('--name-only',), ('--stat', '--shortstat'),
                      ('--numstat',), ('-p',), ('--quiet',), ('--exit-code',), ('-U0', '--full-index')]:
            yield step(cmd, *flags, *rev)
        yield step(cmd, '-p', *rev, '--', 'odd\tfile')
    r.setup('rm', '--cached', 'odd\tfile')
    yield step('diff-index', 'HEAD')
    yield step('diff', 'HEAD')


def files(r):
    yield step('ls-files', '-sz')
    fork(r)
    r.write('dir/crlf', b'a\r\nb\r\n')
    r.write('dir/café', b'text\n')
    r.write('line\nbreak', b'two\n')
    r.write('.gitignore', b'ignored*\n')
    r.setup('add', '.')
    tip = r.setup('rev-parse', 'HEAD').strip().decode()
    r.setup('update-index', '--add', '--cacheinfo', '160000,'+tip+',sub')
    r.setup('update-index', '--assume-unchanged', 'binary')
    r.setup('update-index', '--skip-worktree', 'dir/crlf')
    r.setup('update-index', '--index-version=4')
    r.write('odd\tfile', b'new\n')
    r.write('ignored.txt', b'ignored\n')
    r.write('dir/other', b'untracked\n')
    (r.root/'binary').unlink()
    for args in [(), ('-s',), ('-ct',), ('-v',), ('-dz',), ('-m',), ('-dmctv',),
                 ('-s', '--abbrev=8'), ('-o', '--exclude-standard'),
                 ('-coz', '--exclude-standard'), ('-c', '--', 'dir'),
                 ('--error-unmatch', '--', 'binary', 'missing'),
                 ('--format=%(objectmode) %(objecttype) %(objectname) %(stage)%x09%(path)',),
                 ('-z', '--format=%(objectsize:padded)%x00%(objectsize)%x00%(path)%%')]:
        yield step('ls-files', *args)
    r.cwd = r.root/'dir'
    yield step('ls-files', '-s')
    yield step('ls-files', '--full-name')
    yield step('ls-files', '--', '../binary', '../odd\tfile', 'crlf')


def unmerged(r):
    seed(r)
    ids = [r.setup('hash-object', '-w', '--stdin', data=body).strip().decode()
           for body in (b'base\n', b'ours\n', b'theirs\n')]
    records = ''.join(f'100644 {oid} {stage}\tconflict\n' for stage, oid in enumerate(ids, 1))
    r.setup('update-index', '--index-info', data=records.encode())
    r.write('conflict', b'ours\n')
    for args in [('-u',), ('-sz',), ('-tv',), ('-m',), ('--format=%(stage) %(path)',)]:
        yield step('ls-files', *args)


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


def log_show(r):
    fork(r)
    for args in [(), ('-10',), ('--oneline', '--decorate'), ('--oneline', '--all', '--decorate'),
                 ('--abbrev-commit', '--date=iso'), ('--pretty=raw',), ('--pretty=full',),
                 ('--pretty=fuller',), ('--pretty=short',), ('--pretty=reference',), ('--pretty=email', '-1'),
                 ('--pretty=oneline',), ('--format=%H%x00%h %P %p %T %t%n%s',),
                 ('--format=%an <%ae> %at %aD %ai %aI %as %cn %ce %cd %ct %cs',),
                 ('--pretty=format:%h %d %s %D',), ('--format=%B', '-z'), ('--oneline', '--', 'binary'),
                 ('-p',), ('--stat',), ('--oneline', '--stat'), ('--format=%s', '-p'),
                 ('--oneline', '--first-parent', '-2'), ('--format=%s', '--reverse', 'HEAD~2..HEAD')]:
        yield step('log', *args)
    for args in [('HEAD^',), ('--stat', 'HEAD^'), ('--oneline', 'HEAD^'), ('-s', 'HEAD'),
                 ('outer',), ('HEAD:binary',), ('HEAD:',), ('--format=%h%x00%s', 'HEAD^')]:
        yield step('show', *args)
    r.setup('notes', 'add', '-m', 'one note', 'HEAD')
    yield step('log', '-2')
    yield step('log', '--format=%s%n%N', '-2')
    yield step('log', '--no-notes', '-2')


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
         'branch.list': branches, 'rev-list.implicit-paths': implicit_paths,
         'ls-files.list': files, 'ls-files.conflicts': unmerged,
         'log.show.look': log_show, 'diff-tree.look': tree_diff, 'diff-index.look': index_diff, 'diff-files.look': work_diff}
