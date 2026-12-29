from . import seed, step


def aliases(r):
    seed(r)
    yield step('version')
    yield step('version', '--build-options', '--no-build-options')
    yield step('pickaxe', '--line-porcelain', 'HEAD', '--', 'a')
    r.write('a', b'second\n')
    yield step('stage', '--', 'a')
    yield step('fsck-objects', '--full')
    yield step('init-db', '--quiet')


def commit_tree(r):
    seed(r)
    r.write('msg', b'from file')
    tree = 'HEAD^{tree}'
    yield step('commit-tree', tree, data=b'no final newline')
    yield step('commit-tree', '-pHEAD', tree, '-mfirst', '-F', 'msg', '-m', 'last')
    yield step('commit-tree', '-p', 'HEAD', '-p', 'HEAD', tree, '-F-', data=b'raw\xff\n')
    yield step('commit-tree', tree, data=b'bad\0message')
    yield step('commit-tree', 'HEAD', '-m', 'wrong type')


def ls_tree(r):
    for name in ('a', 'd/one', 'd/sub/two', 'd/sub/quote"', 'd/sub/tab\t', 'd[a]/three'):
        r.write(name, name.encode())
    r.setup('add', '.')
    r.setup('commit', '-qm', 'tree')
    r.setup('tag', '-a', 'tip', '-m', 'annotated')
    yield step('ls-tree', 'tip')
    yield step('ls-tree', '-rlt', '--abbrev=5', 'HEAD')
    yield step('ls-tree', '-rd', 'HEAD')
    yield step('ls-tree', '--object-only', '--abbrev', 'HEAD', 'd/')
    yield step('ls-tree', '--name-status', '-rz', 'HEAD', 'd[a]')
    yield step('ls-tree', '-rtz', '--format=%(path)%x00%(objecttype) %(objectsize) %%', 'HEAD')
    yield step('ls-tree', 'HEAD', '--', 'd/sub/', 'a')
    yield step('-C', 'd', 'ls-tree', 'HEAD')
    yield step('-C', 'd', 'ls-tree', '-r', 'HEAD', '../d[a]', 'sub')
    yield step('-C', 'd', 'ls-tree', '--full-tree', '--name-only', '-r', 'HEAD')


def show_index(r):
    seed(r)
    algo = r.setup('rev-parse', '--show-object-format').strip().decode()
    r.setup('repack', '-ad')
    idx, = (r.root / '.git/objects/pack').glob('*.idx')
    yield step('show-index', data=idx.read_bytes())
    oid = bytes.fromhex(r.setup('rev-parse', 'HEAD').decode())
    word = lambda n: n.to_bytes(4, 'big')
    fanout = word(0) * oid[0] + word(1) * (256 - oid[0])
    yield step('show-index', '--object-format', algo, data=fanout + word(42) + oid)
    v2 = b'\xfftOc' + word(2) + fanout + oid + word(0x1234) + word(1 << 31)
    yield step('show-index', '--object-format=' + algo, data=v2 + word(1) + word(12))
    yield step('show-index', data=v2)


cases = {'rest.aliases': aliases, 'rest.commit-tree': commit_tree,
         'rest.ls-tree': ls_tree, 'rest.show-index': show_index}
