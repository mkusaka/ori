from . import step


def readers(r):
    for path in ('sub', 'sub/inner'):
        r.setup('init', '-q', '--object-format=' + r.algo, path)
    r.write('sub/inner/leaf', b'needle in inner\n')
    r.setup('-C', 'sub/inner', 'add', 'leaf')
    r.setup('-C', 'sub/inner', 'commit', '-qm', 'leaf')
    for root, child in [('sub/', 'inner'), ('', 'sub')]:
        r.write(root + '.gitmodules', f'[submodule "child"]\n path = {child}\n'.encode())
        r.write(root + 'a', b'needle before\n')
        r.write(root + 'z', b'needle after\n')
        r.setup('-C', root or '.', 'config', 'submodule.child.active', 'true')
        r.setup('-C', root or '.', 'add', '.gitmodules', child, 'a', 'z')
        r.setup('-C', root or '.', 'commit', '-qm', 'parent')
    # Compare the read-only child diff, not Git's optional stat refresh.
    r.env['GIT_OPTIONAL_LOCKS'] = '0'
    r.write('sub/inner/leaf', b'needle modified\n')
    yield step('diff', '--submodule=diff')
    yield step('-c', 'diff.submodule=diff', 'diff')
    yield step('grep', '--recurse-submodules', 'needle')
    yield step('-c', 'submodule.recurse=true', 'grep', '--cached', 'needle')
    yield step('-c', 'submodule.recurse=true', 'grep', '--no-recurse-submodules', 'needle')
    yield step('grep', '--recurse-submodules', 'needle', 'HEAD', '--', 'sub/*/leaf')
    yield step('grep', '--recurse-submodules', 'needle', 'HEAD', '--', 'su*/inner/leaf')
    yield step('ls-files', '--recurse-submodules', '-sz')
    yield step('ls-files', '--recurse-submodules', '--', 'sub/inner')
    r.setup('config', 'submodule.child.active', 'false')
    yield step('ls-files', '--recurse-submodules')
    yield step('grep', '--recurse-submodules', 'needle')


def path_checkout(r):
    r.setup('init', '-q', '--object-format=' + r.algo, 'sub')
    r.write('.gitmodules', b'[submodule "child"]\n path = sub\n')
    r.setup('config', 'submodule.child.active', 'true')
    for text in ('one', 'two'):
        r.write('sub/f', text.encode() + b'\n')
        r.setup('-C', 'sub', 'add', 'f')
        r.setup('-C', 'sub', 'commit', '-qm', text)
        r.setup('add', 'sub', '.gitmodules')
        r.setup('commit', '-qm', text)
    r.write('sub/untracked', b'preserve\n')
    yield step('checkout', 'HEAD^', 'sub')
    yield step('ls-files', '-s', 'sub')
    yield step('checkout', 'HEAD', 'sub')
    yield step('-c', 'submodule.recurse=true', 'restore', '--no-recurse-submodules', '--staged', '--worktree', '--source=HEAD^', 'sub')
    yield step('-c', 'submodule.recurse=true', 'read-tree', '--no-recurse-submodules', '-u', '--reset', 'HEAD')
    yield step('-C', 'sub', 'rev-parse', 'HEAD')


def directory_collision(r):
    r.setup('init', '-q', '--object-format=' + r.algo, 'sub')
    r.write('sub/f', b'child contents\n')
    r.setup('-C', 'sub', 'add', 'f')
    r.setup('-C', 'sub', 'commit', '-qm', 'child')
    r.write('.gitmodules', b'[submodule "child"]\n path = sub\n')
    r.setup('add', 'sub', '.gitmodules')
    r.setup('commit', '-qm', 'before')
    r.setup('update-index', '--force-remove', 'sub', '.gitmodules')
    blob = r.setup('hash-object', '-w', '--stdin', data=b'new contents\n').strip().decode()
    for name in ('sub.txt', 'sub/f'):
        r.setup('update-index', '--add', '--cacheinfo', '100644', blob, name)
    tree = r.setup('write-tree').strip().decode()
    commit = r.setup('commit-tree', tree, '-p', 'HEAD', '-m', 'after').strip().decode()
    r.setup('branch', 'after', commit)
    r.setup('read-tree', 'HEAD')
    r.setup('update-index', '--refresh')
    yield step('merge', '--ff-only', 'after')
    yield step('merge', '--no-ff', '--no-edit', 'after')
    yield step('switch', 'after')
    yield step('diff-files', '--raw')


def transfer_overrides(r):
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    template = r.write('../templates/info/exclude', b'ignored\n').parent.parent
    r.env.update(GIT_DEFAULT_REF_FORMAT=refs, GIT_DEFAULT_HASH=r.algo, GIT_TEMPLATE_DIR=str(template))
    r.setup('init', '-q', '--object-format=' + r.algo, 'sub')
    r.write('sub/f', b'one\n')
    r.setup('-C', 'sub', 'add', 'f')
    r.setup('-C', 'sub', 'commit', '-qm', 'child')
    r.setup('submodule', 'add', './sub', 'sub')
    r.setup('commit', '-qm', 'parent')
    r.setup('init', '-q', '--bare', '--object-format=' + r.algo, '../peer')
    r.setup('remote', 'add', 'peer', '../peer')
    yield step('-c', 'submodule.recurse=true', 'push', '--no-recurse-submodules', 'peer', 'HEAD:refs/heads/main')
    yield step('-c', 'fetch.recurseSubmodules=true', 'fetch', '--no-recurse-submodules', 'peer')
    yield step('-c', 'protocol.file.allow=always', '-c', 'submodule.recurse=true', 'clone', '-q', '--recurse-submodules', '.', '../copy')
    yield step('-C', '../copy/sub', 'rev-parse', 'HEAD')


cases = {'nested.readers': readers, 'nested.path-checkout': path_checkout, 'nested.transfer': transfer_overrides,
         'nested.directory-collision': directory_collision}
