"""Compare plumbing output and both checkout destinations."""
from . import seed, step


def read_tree(r):
    seed(r)
    r.write('next', b'new tree\n')
    r.setup('add', 'next')
    r.setup('commit', '-qm', 'next')
    r.setup('reset', '-q', '--hard', 'HEAD^')
    tree = r.setup('rev-parse', 'HEAD@{1}').strip().decode()
    yield step('read-tree', '-mun', 'HEAD', tree)
    assert not (r.root/'next').exists()
    yield step('read-tree', '--prefix', 'staged/', tree)
    assert not (r.root/'staged').exists()
    r.setup('read-tree', 'HEAD')
    r.write('next', b'untracked\n')
    yield step('read-tree', '-m', '-u', 'HEAD', tree)
    assert (r.root/'next').read_bytes() == b'untracked\n'
    yield step('read-tree', '--reset', '-u', 'HEAD', tree)
    assert (r.root/'next').read_bytes() == b'new tree\n'


def checkout_index(r):
    seed(r)
    r.write('a', b'keep local contents\n')
    yield step('checkout-index', '-fu', '--prefix=export/', '-z', '--stdin', data=b'a\0')
    assert (r.root/'a').read_bytes() == b'keep local contents\n'
    assert (r.root/'export/a').read_bytes() == b'first\n'


def update_index(r):
    seed(r)
    r.write('local', b'not stored yet\n')
    yield step('update-index', '--info-only', '--add', 'local')
    oid = r.setup('ls-files', '--stage', 'local').split()[1].decode()
    yield step('cat-file', '-e', oid)
    blob = r.setup('rev-parse', 'HEAD:a').strip().decode()
    yield step('update-index', '--add', '--cacheinfo', f'100644,{blob},entry',
               '--assume-unchanged', 'entry', '--no-assume-unchanged', 'a')
    r.write('z', b'written by the mixed operation\n')
    yield step('update-index', '--add', 'z', '--force-remove', 'local')
    (r.root/'z').chmod(0o755)
    yield step('update-index', '--chmod=+x', 'a', '--chmod=-x', 'z')
    yield step('ls-files', '-v', '--stage', 'a', 'entry', 'local', 'z')


def sparse_index(r):
    r.write('inside/a', b'present\n')
    r.write('outside/b', b'excluded\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('sparse-checkout', 'set', '--sparse-index', 'inside')
    yield step('read-tree', '--reset', '-u', 'HEAD')
    oid = r.setup('rev-parse', 'HEAD:inside/a').strip().decode()
    yield step('update-index', '--cacheinfo', f'100644,{oid},outside/b')
    assert not (r.root/'outside').exists()
    r.setup('config', 'advice.sparseIndexExpanded', 'false')
    yield step('update-index', '--force-remove', 'outside/b')
    yield step('ls-files', '-v')


def sparse_merge(r):
    r.write('in/a', b'present\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('branch', 'base')
    r.write('out/b', b'from tree\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'change')
    r.setup('sparse-checkout', 'set', 'in')
    yield step('read-tree', '-mu', 'base')
    r.write('out/b', b'keep private\n')
    yield step('read-tree', '-mu', 'HEAD')
    assert (r.root/'out/b').read_bytes() == b'keep private\n'
    yield step('ls-files', '-v', 'out/b')


def legacy_merge_tree(r):
    seed(r)
    r.setup('branch', 'other')
    r.write('a', b'main text\n')
    r.setup('commit', '-qam', 'main side')
    r.setup('checkout', '-q', 'other')
    r.write('a', b'other text\n')
    r.setup('commit', '-qam', 'other side')
    yield step('merge-tree', 'main^', 'main', 'other')
    yield step('merge-tree', '--trivial-merge', 'main^', 'main', 'other')


cases = {'plumbing.read-tree': read_tree, 'plumbing.checkout-index': checkout_index,
         'plumbing.update-index': update_index, 'plumbing.merge-tree': legacy_merge_tree,
         'plumbing.sparse-index': sparse_index, 'plumbing.sparse-merge': sparse_merge}
