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
    r.write('sub/inner/leaf', b'needle modified\n')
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


cases = {'nested.readers': readers}
