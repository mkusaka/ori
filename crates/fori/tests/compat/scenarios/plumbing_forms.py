"""Compare plumbing output and both checkout destinations."""
from . import seed, step


def read_tree(r):
    seed(r)
    r.write('next', b'new tree\n')
    r.write('a', b'updated\n')
    r.setup('add', 'next', 'a')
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
    r.write('a', b'edited\n')
    yield step('read-tree', '--reset', '-u', 'HEAD', tree)
    assert (r.root/'next').read_bytes() == b'new tree\n'
    assert (r.root/'a').read_bytes() == b'updated\n'


def checkout_index(r):
    seed(r)
    r.write('a', b'keep local contents\n')
    yield step('checkout-index', '-fu', '--prefix=export/', '-z', '--stdin', data=b'a\0')
    assert (r.root/'a').read_bytes() == b'keep local contents\n'
    assert (r.root/'export/a').read_bytes() == b'first\n'
    yield step('checkout-index', '--prefix=../new/export/', 'a')
    assert (r.base/'new/export/a').read_bytes() == b'first\n'
    (r.root/'link').symlink_to('../new')
    yield step('checkout-index', '--prefix=' + str(r.root/'link/fresh') + '/', 'a')
    assert (r.base/'new/fresh/a').read_bytes() == b'first\n'


def read_tree_obstructions(r):
    seed(r)
    r.setup('config', 'core.ignorecase', 'false')
    r.setup('branch', 'flat')
    r.setup('rm', '-q', 'a')
    r.write('a/under', b'child\n')
    r.setup('add', 'a/under')
    r.setup('commit', '-qm', 'nested')
    r.setup('branch', 'nested')
    r.setup('reset', '-q', '--hard', 'flat')
    yield step('read-tree', '-mu', 'nested', 'flat')
    assert (r.root/'a').read_bytes() == b'first\n'
    r.setup('update-index', '--force-remove', 'a')
    tree = r.setup('mktree').strip().decode()
    yield step('read-tree', '-mu', 'flat', tree)
    assert (r.root/'a').read_bytes() == b'first\n'
    # Plain reads unite the trees in the index without touching the file.
    yield step('read-tree', 'nested', 'flat')
    yield step('ls-files', '--stage')
    yield step('read-tree', '--reset', '-u', tree)
    assert (r.root/'a').read_bytes() == b'first\n'
    # An untracked file that only the ancestor still names is left alone.
    r.setup('reset', '-q', '--hard', 'flat')
    r.write('only', b'tracked\n')
    r.setup('add', 'only')
    r.setup('commit', '-qm', 'with')
    r.setup('rm', '-q', 'only')
    r.setup('commit', '-qm', 'without')
    r.write('only', b'untracked\n')
    yield step('read-tree', '-m', '-u', '--exclude-per-directory=.gitignore', 'HEAD~1', 'HEAD', 'HEAD')
    assert (r.root/'only').read_bytes() == b'untracked\n'


def read_tree_ancestors(r):
    seed(r)
    r.setup('config', 'core.ignorecase', 'false')
    trees = []
    for text in (b'one\n', b'two\n', b'three\n'):
        r.write('a', text)
        r.setup('add', 'a')
        r.setup('commit', '-qm', 'next')
        trees.append(r.setup('rev-parse', 'HEAD').strip().decode())
    one, two, three = trees
    # A side that any ancestor has is unchanged.
    yield step('read-tree', '-m', one, two, three, one)
    yield step('ls-files', '--stage')
    r.setup('read-tree', 'HEAD')
    yield step('read-tree', '-m', '-u', one, two, three, three)
    # Each side is some ancestor: neither wins.
    yield step('read-tree', '--reset', '-i', three, two, three, two)
    yield step('ls-files', '--stage')
    r.setup('reset', '-q', '--hard')
    r.setup('sparse-checkout', 'set', 'in')
    yield step('read-tree', '--prefix=p/', '-u', 'HEAD')
    yield step('ls-files', '-t', '--stage')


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
    yield step('update-index', '--chmod=+x', 'z', '--assume-unchanged', 'z')
    yield step('ls-files', '-v', '--stage', 'a', 'entry', 'local', 'z')
    yield step('update-index', 'missing/leaf', '--remove')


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


def read_tree_options(r):
    seed(r)
    yield step('read-tree', '--no-sparse-checkout', '--trivial', '-v', 'HEAD')
    yield step('read-tree', '--prefix=discarded', '--p=bound/', '--aggressive', 'HEAD')
    yield step('ls-files', '--stage')


cases = {'plumbing.read-tree-options': read_tree_options, 'plumbing.read-tree': read_tree, 'plumbing.checkout-index': checkout_index,
         'plumbing.update-index': update_index, 'plumbing.merge-tree': legacy_merge_tree,
         'plumbing.sparse-index': sparse_index, 'plumbing.sparse-merge': sparse_merge,
         'plumbing.obstructions': read_tree_obstructions,
         'plumbing.ancestors': read_tree_ancestors}
