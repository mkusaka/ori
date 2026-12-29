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
    yield step('grep', '--no-index', '--recurse-submodules', 'needle')
    yield step('grep', '-G', '--recurse-submodules', r'[\d]')
    yield step('grep', '-E', '--recurse-submodules', r'[\d]')
    yield step('-c', 'submodule.recurse=true', 'grep', '--cached', 'needle')
    yield step('-c', 'submodule.recurse=true', 'grep', '--no-recurse-submodules', 'needle')
    yield step('grep', '--recurse-submodules', 'needle', 'HEAD', '--', 'sub/*/leaf')
    yield step('grep', '--recurse-submodules', 'needle', 'HEAD', '--', 'su*/inner/leaf')
    yield step('ls-files', '--recurse-submodules', '-sz')
    yield step('ls-files', '--recurse-submodules', '--', 'sub/inner')
    r.setup('config', 'submodule.child.active', 'false')
    yield step('ls-files', '--recurse-submodules')
    yield step('grep', '--recurse-submodules', 'needle')


def retained(r):
    r.setup('init', '-q', '--object-format=' + r.algo, 'sub')
    r.write('.gitmodules', b'[submodule "stored"]\n path = sub\n url = ./sub\n')
    for text in ('first', 'second'):
        r.write('sub/file', text.encode() + b'\n')
        r.setup('-C', 'sub', 'add', 'file')
        r.setup('-C', 'sub', 'commit', '-qm', text)
        r.setup('add', '.gitmodules', 'sub')
        r.setup('commit', '-qm', text)
    r.setup('submodule', 'absorbgitdirs', 'sub')
    (r.base / 'repo/sub').rename(r.base / 'detached')
    yield step('ls-files', 'sub/')
    yield step('ls-files', '-sz', '--error-unmatch', './sub/.', 'sub//')
    yield step('ls-files', 's*/', '.gitmodules/')
    yield step('rev-parse', '--revs-only', 'HEAD:sub')
    yield step('rev-parse', '--revs-only', 'HEAD:missing')
    yield step('diff', '--submodule=log', 'HEAD^', 'HEAD')
    yield step('diff', '--submodule=diff', 'HEAD^', 'HEAD')
    yield step('log', '-1', '--format=', '-p', '--submodule=log')
    yield step('-c', 'diff.submodule=diff', 'log', '-1', '--format=', '-p')


def external_gitdir(r):
    (r.base / 'external').mkdir()
    r.setup('init', '-q', '--object-format=' + r.algo, '--separate-git-dir=../external/.git', 'sub')
    r.write('sub/f', b'one\n')
    r.setup('-C', 'sub', 'add', 'f')
    r.setup('-C', 'sub', 'commit', '-qm', 'child')
    r.setup('add', 'sub')
    r.setup('commit', '-qm', 'parent')
    r.write('sub/f', b'two\n')
    yield step('--no-optional-locks', 'diff', '-p')
    yield step('diff', '-p')


def promised(r):
    r.write('a', b'promised\n')
    r.setup('add', 'a')
    r.setup('commit', '-qm', 'source')
    r.setup('config', 'uploadpack.allowFilter', 'true')
    r.setup('-c', 'protocol.file.allow=always', 'clone', '-q', '--filter=blob:none', '--no-checkout',
            (r.base / 'repo').as_uri(), '../partial')
    yield step('-C', '../partial', 'checkout', '-q', '-f', 'HEAD')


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
    r.write('extra/untracked', b'parent\n')
    yield step('status', '-su')
    yield step('status', '-sunormal')
    yield step('status', '-suno')
    yield step('checkout', 'HEAD^', 'sub')
    yield step('ls-files', '-s', 'sub')
    yield step('checkout', 'HEAD', 'sub')
    yield step('-c', 'submodule.recurse=true', 'restore', '--no-recurse-submodules', '--staged', '--worktree', '--source=HEAD^', 'sub')
    yield step('-c', 'submodule.recurse=true', 'read-tree', '--no-recurse-submodules', '-u', '--reset', 'HEAD')
    yield step('-C', 'sub', 'rev-parse', 'HEAD')


def gitlink_slash(r):
    r.setup('init', '-q', '--object-format=' + r.algo, 'init')
    r.write('init/a', b'one\n')
    r.setup('-C', 'init', 'add', 'a')
    r.setup('-C', 'init', 'commit', '-qm', 'first')
    r.setup('add', 'init')
    r.setup('commit', '-qm', 'parent')
    r.write('init/a', b'two\n')
    r.setup('-C', 'init', 'commit', '-qam', 'second')
    r.setup('add', 'init/')
    yield step('ls-files', 'init/')
    yield step('reset', 'init/')
    yield step('diff', '--cached', '--exit-code', 'init')
    yield step('-C', 'init', 'rev-parse', 'HEAD')


def merge_links(r, no_base=False, resolution=False):
    r.setup('init', '-q', '--object-format=' + r.algo, 'sub')
    r.write('base', b'parent\n')
    r.setup('add', 'base')
    for text in ('base', 'side', 'ours'):
        r.write('sub/f', text.encode() + b'\n')
        r.setup('-C', 'sub', 'add', 'f')
        r.setup('-C', 'sub', 'commit', '-qm', text)
        if not no_base or text != 'base':
            r.setup('add', 'sub')
        r.setup('commit', '-qm', text)
        if text == 'side':
            r.setup('branch', 'side')
            r.setup('reset', '--mixed', 'HEAD^')
            if resolution:
                r.setup('-C', 'sub', 'branch', 'side')
                r.setup('-C', 'sub', 'reset', '--hard', 'HEAD^')
    if resolution:
        merge = r.setup('-C', 'sub', 'commit-tree', 'HEAD^{tree}', '-p', 'HEAD', '-p', 'side', '-m', 'first')
        r.setup('-C', 'sub', 'branch', 'merged', merge.strip().decode())
        later = r.setup('-C', 'sub', 'commit-tree', 'HEAD^{tree}', '-p', 'merged', '-p', 'side', '-m', 'later')
        r.setup('-C', 'sub', 'branch', 'later', later.strip().decode())
    yield step('merge', '--no-edit', 'side')
    yield step('ls-files', '-s', 'sub')
    yield step('-C', 'sub', 'rev-parse', 'HEAD')


def directory_collision(r, merge=None, absorb=False):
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
    if absorb:
        r.setup('config', 'submodule.child.active', 'true')
        yield step('read-tree', '-u', '--reset', '--recurse-submodules', 'after')
    elif merge:
        yield step('merge', merge, '--no-edit', 'after')
    else:
        yield step('switch', 'after')
    yield step('diff-files', '--raw')


def reconnect(r):
    r.setup('init', '-q', '--object-format=' + r.algo, 'sub')
    r.write('sub/file', b'retained\n')
    r.setup('-C', 'sub', 'add', 'file')
    r.setup('-C', 'sub', 'commit', '-qm', 'first')
    r.setup('submodule', 'add', '--name', 'stored', './sub', 'sub')
    r.setup('commit', '-qm', 'parent')
    r.setup('submodule', 'absorbgitdirs', 'sub')
    r.setup('submodule', 'deinit', '-f', 'sub')
    yield step('submodule', 'update', '--init')
    yield step('-C', 'sub', 'rev-parse', 'HEAD')
    r.setup('submodule', 'deinit', '-f', 'sub')
    (r.base / 'repo/sub').rmdir()
    yield step('submodule', 'update', '--init')
    yield step('status', '-su')


def recursive_checkout(r):
    r.setup('init', '-q', '--object-format=' + r.algo, 'sub')
    for text in ('first', 'second'):
        r.write('sub/file', (text + '\n').encode())
        r.setup('-C', 'sub', 'add', 'file')
        r.setup('-C', 'sub', 'commit', '-qm', text)
        if text == 'first':
            r.setup('submodule', 'add', './sub', 'sub')
        r.setup('add', 'sub')
        r.setup('commit', '-qm', text)
        r.setup('branch', text)
    r.setup('submodule', 'absorbgitdirs', 'sub')
    r.setup('branch', 'original')
    yield step('switch', '--recurse-submodules', 'first')
    yield step('-C', 'sub', 'rev-parse', 'HEAD')
    yield step('-c', 'submodule.recurse=true', 'checkout', 'second')
    r.write('sub/file', b'dirty\n')
    yield step('reset', '-q', '--hard', '--recurse-submodules', 'first')
    yield step('read-tree', '-u', '-m', '--recurse-submodules', 'first', 'original')
    yield step('restore', '--worktree', '--recurse-submodules', '--source=first', 'sub')
    yield step('-C', 'sub', 'rev-parse', 'HEAD')


def recursive_fetch(r, pull=False):
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    r.env.update(GIT_DEFAULT_REF_FORMAT=refs, GIT_DEFAULT_HASH=r.algo)
    for sub in ('a', 'b'):
        r.setup('init', '-q', '--object-format=' + r.algo, sub)
        r.write(sub + '/file', b'first\n')
        r.setup('-C', sub, 'add', 'file')
        r.setup('-C', sub, 'commit', '-qm', 'first')
        r.setup('submodule', 'add', './' + sub, sub)
    r.setup('commit', '-qm', 'base')
    r.setup('-c', 'protocol.file.allow=always', 'clone', '-q', '--recurse-submodules', '.', '../copy')
    for repo in ('../copy', '../copy/a', '../copy/b'):
        r.setup('-C', repo, 'config', 'maintenance.auto', 'false')
    for sub in ('a', 'b'):
        r.write(sub + '/file', b'second\n')
        r.setup('-C', sub, 'commit', '-qam', 'second')
    r.setup('add', 'a')
    r.setup('commit', '-qm', 'update a only')
    if pull:
        yield step('-C', '../copy', 'pull', '--ff-only', '--recurse-submodules')
        yield step('-C', '../copy/a', 'rev-parse', 'HEAD')
        yield step('-C', '../copy/b', 'rev-parse', 'HEAD')
        yield step('-C', '../copy', 'status', '--porcelain')
        return
    yield step('-C', '../copy', 'fetch', '--recurse-submodules=on-demand')
    yield step('-C', '../copy/b', 'rev-parse', 'origin/HEAD')
    yield step('-C', '../copy', '-c', 'submodule.recurse=true', 'fetch', '-j2', '--no-write-fetch-head')
    yield step('-C', '../copy/b', 'rev-parse', 'origin/HEAD')
    yield step('-C', '../copy', 'fetch', '--recurse-submodules', '--quiet')


def recursive_names(r):
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    template = r.write('../templates/info/exclude', b'ignored\n').parent.parent
    r.env.update(GIT_DEFAULT_REF_FORMAT=refs, GIT_DEFAULT_HASH=r.algo, GIT_TEMPLATE_DIR=str(template))
    for child in ('su:b', 'other'):
        r.setup('init', '-q', '-b', 'main', child)
        r.write(child + '/file', b'needle\n')
        r.setup('-C', child, 'add', 'file')
        r.setup('-C', child, 'commit', '-qm', 'initial')
        r.setup('submodule', 'add', './' + child, child)
    r.write('src/top', b'needle in parent\n')
    r.setup('add', 'src')
    r.setup('commit', '-qm', 'parent')
    yield step('-C', 'src', 'grep', '--recurse-submodules', 'needle', '--', '..')
    yield step('grep', '--recurse-submodules', 'needle', 'HEAD')
    yield step('-c', 'protocol.file.allow=always', 'clone', '-q', '--recurse-submodules', '--jobs=2', '.', '../copy')
    yield step('-C', '../copy', 'grep', '--recurse-submodules', 'needle', 'HEAD')
    yield step('-C', '../copy', 'ls-files', '--recurse-submodules', '-s')


def recursive_push(r):
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    r.env.update(GIT_DEFAULT_REF_FORMAT=refs, GIT_DEFAULT_HASH=r.algo)
    r.setup('init', '-qb', 'main', 'sub')
    r.write('sub/file', b'base\n')
    r.setup('-C', 'sub', 'add', 'file')
    r.setup('-C', 'sub', 'commit', '-qm', 'base')
    r.setup('submodule', 'add', './sub', 'sub')
    r.setup('commit', '-qm', 'initial')
    for repo, dest in (('.', '../parent.git'), ('sub', '../child.git')):
        r.setup('init', '--bare', '-q', '-b', 'main', dest)
        r.setup('-C', repo, 'remote', 'add', 'origin', dest if repo == '.' else '../' + dest)
        r.setup('-C', repo, 'push', '-q', 'origin', 'main')
    r.write('sub/file', b'next\n')
    r.setup('-C', 'sub', 'commit', '-qam', 'child')
    r.setup('commit', '-qam', 'parent')
    yield step('push', '--recurse-submodules=check', 'origin', 'HEAD:main')
    yield step('push', '--dry-run', '--recurse-submodules=on-demand', 'origin', 'HEAD:main')
    yield step('-C', '../child.git', 'rev-parse', 'main')
    yield step('push', '--recurse-submodules=on-demand', 'origin', 'HEAD:main')
    yield step('-C', '../child.git', 'rev-parse', 'main')
    yield step('-C', '../parent.git', 'rev-parse', 'main')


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


cases = {'nested.retained': retained, 'nested.promised': promised, 'nested.readers': readers, 'nested.path-checkout': path_checkout, 'nested.transfer': transfer_overrides,
         'nested.absorb-replace': lambda r: directory_collision(r, absorb=True),
         'nested.directory-collision': directory_collision, 'nested.external-gitdir': external_gitdir,
         'nested.gitlink-slash': gitlink_slash, 'nested.recursive-fetch': recursive_fetch, 'nested.recursive-checkout': recursive_checkout,
         'nested.reconnect': reconnect,
         'nested.recursive-names': recursive_names, 'nested.recursive-push': recursive_push, 'nested.recursive-pull': lambda r: recursive_fetch(r, True),
         'nested.merge-resolution': lambda r: merge_links(r, resolution=True),
         'nested.merge-links': merge_links, 'nested.merge-no-base': lambda r: merge_links(r, True),
         'nested.merge-ff': lambda r: directory_collision(r, '--ff-only'),
         'nested.merge-no-ff': lambda r: directory_collision(r, '--no-ff')}
