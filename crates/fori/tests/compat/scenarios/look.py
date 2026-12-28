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


def empty(r):
    yield step('rev-list', '--all')
    yield step('rev-list', '--count', '--branches')


cases = {'rev-list.walk': revisions, 'rev-list.empty': empty}
