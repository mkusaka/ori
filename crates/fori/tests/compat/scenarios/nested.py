import os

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
    os.utime(r.write('sub/f', b'one\n'), (1577880000,) * 2)  # Never racily clean.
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


def divergent_collision(r):
    r.setup('commit', '--allow-empty', '-qm', 'base')
    r.setup('branch', 'ours')
    r.setup('checkout', '-qb', 'theirs')
    r.write('child/f', b'incoming\n')
    r.setup('add', 'child/f')
    r.setup('commit', '-qm', 'directory')
    r.setup('checkout', '-q', 'ours')
    r.setup('init', '-q', '--object-format=' + r.algo, 'child')
    r.write('child/f', b'keep\n')
    r.setup('-C', 'child', 'add', 'f')
    r.setup('-C', 'child', 'commit', '-qm', 'child')
    r.setup('submodule', 'add', './child')
    r.setup('commit', '-qm', 'gitlink')
    yield step('merge', '--no-edit', 'theirs')
    yield step('ls-files', '-s')
    yield step('-C', 'child', 'status', '-su')


def stash_gitlink(r):
    r.setup('init', '-q', '--object-format=' + r.algo, 'sub')
    r.setup('-C', 'sub', 'commit', '--allow-empty', '-qm', 'child')
    r.write('.gitmodules', b'[submodule "child"]\n path = sub\n')
    r.write('file', b'base\n')
    r.setup('add', 'file', 'sub', '.gitmodules')
    r.setup('commit', '-qm', 'parent')
    r.setup('-C', 'sub', 'commit', '--allow-empty', '-qm', 'advanced')
    r.write('sub/local', b'not stashed\n')
    yield step('stash', 'create')
    r.write('file', b'changed\n')
    yield step('stash', 'push')
    yield step('rev-parse', 'stash:sub', 'HEAD:sub')
    yield step('-C', 'sub', 'status', '--porcelain')


def module_worktree(r):
    r.setup('init', '-q', '--object-format=' + r.algo, 'dir/sub')
    r.write('dir/sub/d/file', b'child\n')
    r.setup('-C', 'dir/sub', 'add', 'd/file')
    r.setup('-C', 'dir/sub', 'commit', '-qm', 'child')
    r.setup('submodule', 'add', './dir/sub', 'dir/sub')
    r.setup('commit', '-qm', 'parent')


def move_modules(r):
    module_worktree(r)
    r.setup('init', '-q', '--object-format=' + r.algo, 'dir/other')
    r.write('dir/other/file', b'other\n')
    r.setup('-C', 'dir/other', 'add', 'file')
    r.setup('-C', 'dir/other', 'commit', '-qm', 'other')
    r.setup('submodule', 'add', './dir/other', 'dir/other')
    r.setup('commit', '-qm', 'second')
    r.setup('submodule', 'absorbgitdirs')
    r.write('dir/sub/d/file', b'edited\n')
    yield step('status', '--short', '-z')
    (r.cwd / 'new').mkdir()
    yield step('mv', 'dir', 'new')
    yield step('ls-files', '--stage')
    for name in ('sub', 'other'):
        yield step('-C', 'new/dir/' + name, 'status', '--porcelain')


def move_parent(r):
    module_worktree(r)
    r.setup('submodule', 'absorbgitdirs', 'dir/sub')
    # Keep the same-size edit racily clean across a clock tick: mv must smudge it.
    r.setup('config', 'core.trustctime', 'false')
    stamp = (1700000000,) * 2
    os.utime(r.write('dir/sibling', b'staged\n'), stamp)
    r.setup('add', 'dir/sibling')
    os.utime(r.cwd / '.git/index', stamp)
    os.utime(r.write('dir/sibling', b'edited\n'), stamp)
    (r.cwd / 'new').mkdir()
    yield step('mv', 'dir', 'new')
    yield step('-C', 'new/dir/sub', 'status', '--porcelain')
    yield step('mv', 'new/dir/sub', 'top')
    yield step('-C', 'top', 'rev-parse', 'HEAD')
    yield step('ls-files', '--stage')


def nested_move_remove(r):
    module_worktree(r)
    r.setup('submodule', 'absorbgitdirs', 'dir/sub')
    r.setup('init', '-q', '--object-format=' + r.algo, 'dir/sub/inner')
    r.write('dir/sub/inner/leaf', b'original\n')
    r.setup('-C', 'dir/sub/inner', 'add', 'leaf')
    r.setup('-C', 'dir/sub/inner', 'commit', '-qm', 'leaf')
    r.setup('-C', 'dir/sub', 'submodule', 'add', './inner', 'inner')
    r.setup('-C', 'dir/sub', 'commit', '-qm', 'nested')
    r.setup('submodule', 'absorbgitdirs')
    r.setup('commit', '-qam', 'nested')
    yield step('mv', 'dir/sub', 'dir/new')
    yield step('-C', 'dir/new/inner', 'status', '--porcelain')
    r.setup('commit', '-qm', 'move')
    r.write('dir/new/inner/leaf', b'local edit\n')
    yield step('rm', 'dir/new')
    yield step('rm', '-f', 'dir/new')
    yield step('ls-files', '--stage')


def remove_deep(r):
    module_worktree(r)
    r.setup('submodule', 'absorbgitdirs')
    r.setup('init', '-q', '--object-format=' + r.algo, 'dir/sub/inside/inner')
    r.setup('-C', 'dir/sub/inside/inner', 'commit', '--allow-empty', '-qm', 'leaf')
    r.setup('-C', 'dir/sub', 'submodule', 'add', './inside/inner', 'inside/inner')
    r.setup('-C', 'dir/sub', 'commit', '-qm', 'nested')
    r.setup('submodule', 'absorbgitdirs')
    r.setup('commit', '-qam', 'nested')
    r.env['GIT_DIR'] = '.git'
    yield step('submodule', 'foreach', '--quiet', '--recursive', 'echo "$displaypath"')
    del r.env['GIT_DIR']
    local = r.write('dir/sub/inside/inner/local', b'keep\n')
    yield step('rm', 'dir/sub')
    assert local.read_bytes() == b'keep\n'
    local.unlink()
    yield step('rm', 'dir/sub')
    assert not (r.root/'dir/sub').exists()


def move_deep(r):
    module_worktree(r)
    r.setup('submodule', 'absorbgitdirs', 'dir/sub')
    r.setup('init', '-q', '--object-format=' + r.algo, 'dir/sub/lib/inner')
    r.write('dir/sub/lib/inner/leaf', b'original\n')
    r.setup('-C', 'dir/sub/lib/inner', 'add', 'leaf')
    r.setup('-C', 'dir/sub/lib/inner', 'commit', '-qm', 'leaf')
    r.setup('-C', 'dir/sub', 'submodule', 'add', './lib/inner', 'lib/inner')
    r.setup('-C', 'dir/sub', 'commit', '-qm', 'nested')
    r.setup('submodule', 'absorbgitdirs')
    r.setup('commit', '-qam', 'nested')
    yield step('mv', 'dir/sub', 'top')
    yield step('-C', 'top/lib/inner', 'status', '--porcelain')
    r.setup('commit', '-qm', 'move')
    r.write('top/lib/inner/leaf', b'local edit\n')
    yield step('rm', 'top')
    yield step('rm', '-f', 'top')
    yield step('ls-files', '--stage')


def remove_populated(r):
    module_worktree(r)
    yield step('rm', 'dir/sub')
    yield step('ls-files', '--stage')
    yield step('--git-dir=.git/modules/dir/sub', 'rev-parse', 'HEAD')


def move_gitlink(r):
    r.setup('commit', '--allow-empty', '-qm', 'base')
    tip = r.setup('rev-parse', 'HEAD').strip().decode()
    r.write('.gitmodules', b'[submodule "child"]\n path = sub\n')
    r.write('sub/file', b'not a submodule\n')
    r.setup('add', 'sub/file', '.gitmodules')
    (r.cwd / 'sub~main').mkdir()
    r.setup('update-index', '--add', '--cacheinfo', '160000', tip, 'sub~main')
    blob = r.setup('rev-parse', ':sub/file').strip().decode()
    r.write('conflict', b'unresolved\n')
    r.setup('update-index', '--index-info', data=f'100644 {blob} 2\tconflict\n'.encode())
    yield step('mv', 'conflict', 'new')
    yield step('mv', 'sub', 'sub.orig')
    yield step('mv', 'sub~main', 'sub')
    yield step('ls-files', '--stage')


def directory_collision(r, merge=None, absorb=False, replay=None):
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
    if replay == 'pull':
        yield step('pull', merge, '.', 'after')
    elif replay:
        if replay == 'rebase':
            r.write('local', b'local\n')
            r.setup('add', 'local')
            r.setup('commit', '-qm', 'local')
        yield step(replay, 'after')
    elif absorb:
        r.setup('config', 'submodule.child.active', 'true')
        yield step('read-tree', '-u', '--reset', '--recurse-submodules', 'after')
    elif merge:
        yield step('merge', merge, '--no-edit', 'after')
    else:
        yield step('switch', 'after')
    yield step('diff-files', '--raw')


def mixed_storage(r):
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    other = 'reftable' if refs == 'files' else 'files'
    template = r.write('../templates/info/exclude', b'ignored\n').parent.parent
    r.env.update(GIT_DEFAULT_REF_FORMAT=refs, GIT_DEFAULT_HASH=r.algo, GIT_TEMPLATE_DIR=str(template))
    r.setup('init', '-q', '-b', 'main', '../source')
    r.setup('-C', '../source', 'commit', '--allow-empty', '-qm', 'first')
    r.setup('remote', 'add', 'origin', r.cwd.as_uri())
    yield step('-c', 'protocol.file.allow=always', 'submodule', 'add', '--ref-storage-format='+other,
               '../source', 'child')
    yield step('-C', 'child', 'rev-parse', '--show-ref-storage-format')
    r.setup('commit', '-qm', 'add child')
    r.setup('clone', '-q', r.cwd.as_uri(), '../copy')
    yield step('-C', '../copy', '-c', 'protocol.file.allow=always', 'submodule', 'update', '--init',
               '--ref-storage-format='+other)
    yield step('-C', '../copy/child', 'rev-parse', '--show-ref-storage-format')


def tracked_add(r):
    r.write('tracked/file', b'keep\n')
    r.setup('add', 'tracked/file')
    r.setup('commit', '-qm', 'tracked')
    yield step('submodule', 'add', str(r.cwd), 'tracked')


def relative_add(r):
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    template = r.write('../templates/info/exclude', b'ignored\n').parent.parent
    r.env.update(GIT_DEFAULT_REF_FORMAT=refs, GIT_DEFAULT_HASH=r.algo, GIT_TEMPLATE_DIR=str(template))
    for path in ('upstream', 'parent'):
        r.setup('init', '-q', '--object-format=' + r.algo, path)
        r.setup('-C', path, 'commit', '--allow-empty', '-qm', 'first')
    r.setup('-C', 'parent', 'remote', 'add', 'up', '../parent_upstream')
    yield step('-C', 'parent', '-c', 'protocol.file.allow=always', 'submodule', 'add', '../upstream', 'child')
    yield step('-C', 'parent', 'config', 'submodule.child.url')
    yield step('-C', 'parent/child', 'rev-parse', 'HEAD')
    r.setup('-C', 'parent', 'commit', '-qm', 'parent')
    r.setup('-C', 'parent', 'submodule', 'deinit', '-f', 'child')
    r.write('upstream/later', b'new target\n')
    r.setup('-C', 'upstream', 'add', 'later')
    r.setup('-C', 'upstream', 'commit', '-qm', 'advance')
    target = r.setup('-C', 'upstream', 'rev-parse', 'HEAD').strip().decode()
    r.setup('-C', 'parent', 'update-index', '--cacheinfo', '160000', target, 'child')
    yield step('-C', 'parent', '-c', 'protocol.file.allow=always', 'submodule', 'update', '--init')
    yield step('-C', 'parent/child', 'rev-parse', 'HEAD')


def file_add(r):
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    template = r.write('../templates/info/exclude', b'ignored\n').parent.parent
    r.env.update(GIT_DEFAULT_REF_FORMAT=refs, GIT_DEFAULT_HASH=r.algo, GIT_TEMPLATE_DIR=str(template))
    r.setup('init', '-q', '-b', 'main', '../file source')
    r.setup('-C', '../file source', 'commit', '--allow-empty', '-qm', 'first')
    r.setup('-C', '../file source', 'switch', '-qc', 'other')
    r.setup('-C', '../file source', 'commit', '--allow-empty', '-qm', 'other')
    r.setup('remote', 'add', 'origin', (r.base / 'parent').as_uri())
    yield step('-c', 'protocol.file.allow=always', 'submodule', 'add', '--branch', 'main',
               '../file%20source', 'child')
    yield step('-C', 'child', 'rev-parse', 'HEAD')


def partial_mapping(r):
    template = r.write('../templates/info/exclude', b'ignored\n').parent.parent
    r.env['GIT_TEMPLATE_DIR'] = str(template)
    # An interrupted init can leave config but no HEAD for discovery.
    r.write('unfinished/.git/config', b'[core]\n repositoryformatversion = 1\n'
            b'[extensions]\n submodulePathConfig = true\n')
    yield step('init', 'unfinished')


def gitdir_sources(r):
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    template = r.write('../templates/info/exclude', b'ignored\n').parent.parent
    r.env.update(GIT_DEFAULT_REF_FORMAT=refs, GIT_DEFAULT_HASH=r.algo, GIT_TEMPLATE_DIR=str(template))
    for key, value in (('protocol.file.allow', 'always'), ('init.defaultSubmodulePathConfig', 'true')):
        index = int(r.env.get('GIT_CONFIG_COUNT', 0))
        r.env.update({'GIT_CONFIG_COUNT': str(index + 1), f'GIT_CONFIG_KEY_{index}': key,
                      f'GIT_CONFIG_VALUE_{index}': value})
    r.setup('init', '-q', '-b', 'main', '../leaf')
    r.write('../leaf/file', b'leaf\n')
    r.setup('-C', '../leaf', 'add', 'file')
    r.setup('-C', '../leaf', 'commit', '-qm', 'leaf')


def gitdirs(r):
    gitdir_sources(r)
    # A repository from before the extension, then a new one.
    yield step('init')
    yield step('init', '-q', '-b', 'main', '../top')
    yield step('-C', '../top', 'submodule', 'add', '-q', '--name', 'deep', '../leaf', 'one')
    yield step('-C', '../top', 'submodule', 'add', '-q', '--name', 'deep/hooks', '../leaf', 'two')
    # The plain name is taken by the encoded name of the previous module.
    yield step('-C', '../top', 'submodule', 'add', '-q', '--name', 'deep%2fhooks', '../leaf', 'three')
    for name in ('deep', 'deep/hooks', 'deep%2fhooks'):
        yield step('-C', '../top', 'submodule--helper', 'gitdir', name)
    r.setup('clone', '-q', '../leaf', '../top/four')
    yield step('-C', '../top', 'submodule', 'add', './four', 'four')
    yield step('-C', '../top', 'submodule', 'absorbgitdirs', 'four')
    yield step('-C', '../top', 'commit', '-qm', 'modules')
    yield step('-C', '../top', 'submodule', 'status')
    yield step('-C', '../top', 'submodule', 'deinit', '-f', 'two')
    yield step('-C', '../top', 'config', 'submodule.deep/hooks.gitdir')
    yield step('-C', '../top', 'submodule', 'update', '--init', 'two')
    yield step('-C', '../top', 'mv', 'two', 'moved')
    yield step('-C', '../top', 'commit', '-qm', 'move')
    yield step('-C', '../top', 'switch', '-q', '--detach', '--recurse-submodules', 'HEAD^')
    yield step('-C', '../top', 'submodule', 'status')
    yield step('-C', '../top', 'rm', '-q', 'two')
    yield step('-C', '../top', 'worktree', 'add', '-q', '--detach', '../linked')
    yield step('-C', '../linked', 'status', '--short')
    yield step('-C', '../top', 'worktree', 'remove', '../linked')
    yield step('-C', '../top', 'submodule--helper', 'gitdir', 'absent')


def gitdir_clones(r):
    gitdir_sources(r)
    r.setup('init', '-q', '-b', 'main', '../middle')
    r.setup('-C', '../middle', 'submodule', 'add', '-q', '../leaf', 'deep/leaf')
    r.setup('-C', '../middle', 'commit', '-qm', 'middle')
    r.setup('init', '-q', '-b', 'main', '../top')
    for name in ('middle', 'middle/objects'):
        r.setup('-C', '../top', 'submodule', 'add', '-q', '--name', name, '../middle', name.replace('/', '-'))
    r.setup('-C', '../top', 'commit', '-qm', 'top')
    yield step('clone', '-q', '../top', '../plain')
    yield step('-C', '../plain', 'submodule', 'init', 'middle')
    yield step('-C', '../plain', 'submodule', 'update')
    yield step('-C', '../plain', 'submodule', 'update', '--init', '--recursive', 'middle-objects')
    yield step('-C', '../plain', 'submodule', 'status', '--recursive')
    # Existing checkouts stay usable before their gitdirs are recorded.
    r.setup('-C', '../plain', 'config', '--unset', 'submodule.middle.gitdir')
    yield step('-C', '../plain', 'status', '--short')
    yield step('-C', '../plain', 'submodule', 'init', 'middle')
    yield step('-C', '../plain', 'config', 'submodule.middle.gitdir')
    yield step('clone', '-q', '--recurse-submodules', '../middle', '../whole')
    recorded = r.setup('-C', '../whole', 'config', 'submodule.deep/leaf.gitdir').strip()
    assert recorded == bytes(r.base / 'whole/.git/modules/deep%2fleaf')
    yield step('-C', '../whole', 'submodule', 'status')
    yield step('-C', '../whole/deep/leaf', 'rev-parse', 'HEAD')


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


def reconnect_after_branch_switch(r):
    r.setup('commit', '--allow-empty', '-qm', 'without child')
    r.setup('branch', 'without-child')
    r.setup('init', '-q', '--object-format=' + r.algo, 'child')
    r.write('child/note', b'keep this checkout\n')
    r.setup('-C', 'child', 'add', 'note')
    r.setup('-C', 'child', 'commit', '-qm', 'child content')
    r.setup('submodule', 'add', './child', 'child')
    r.setup('submodule', 'absorbgitdirs', 'child')
    r.setup('commit', '-qm', 'with child')
    r.setup('switch', '--recurse-submodules', 'without-child')
    r.setup('switch', 'main')
    yield step('submodule', 'update', '--init')
    assert (r.root / 'child/note').read_bytes() == b'keep this checkout\n'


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


def recursive_update(r):
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    template = r.write('../templates/info/exclude', b'ignored\n').parent.parent
    r.env.update(GIT_DEFAULT_REF_FORMAT=refs, GIT_DEFAULT_HASH=r.algo, GIT_TEMPLATE_DIR=str(template))
    for directory in ('z', 'z/leaf', 'a'):
        r.setup('init', '-q', directory)
    r.write('z/leaf/f', b'old\n')
    r.setup('-C', 'z/leaf', 'add', 'f')
    r.setup('-C', 'z/leaf', 'commit', '-qm', 'old')
    r.setup('-C', 'z', 'submodule', 'add', './leaf', 'leaf')
    r.setup('-C', 'z', 'commit', '-qm', 'first child')
    r.setup('submodule', 'add', './z', 'z')
    r.setup('commit', '-qm', 'first parent')
    r.setup('-c', 'protocol.file.allow=always', 'clone', '-q', '--recursive', '.', '../copy')
    r.write('z/leaf/f', b'new\n')
    r.setup('-C', 'z/leaf', 'commit', '-qam', 'new')
    r.setup('-C', 'z', 'commit', '-qam', 'second child')
    r.setup('-C', 'a', 'commit', '--allow-empty', '-qm', 'sibling')
    r.setup('submodule', 'add', './a', 'a')
    r.setup('add', 'z')
    r.setup('commit', '-qm', 'second parent')
    r.setup('-C', '../copy', '-c', 'protocol.file.allow=always', 'pull', '--ff-only')
    yield step('-C', '../copy', '-c', 'protocol.file.allow=always', 'submodule', 'update', '--init', '--recursive')
    yield step('-C', '../copy/z/leaf', 'rev-parse', 'HEAD')
    yield step('-C', '../copy', 'status', '-su')


def recursive_autostash(r, configured=False):
    r.write('local', b'base\n')
    r.setup('add', 'local')
    steps = recursive_fetch(r, True)
    args, _ = next(steps)
    r.write('../copy/local', b'edited\n')
    if configured:
        r.setup('-C', '../copy', 'config', 'submodule.recurse', 'true')
        args = [arg for arg in args if arg != '--recurse-submodules']
    yield step(*args, '--autostash')
    assert (r.root/'../copy/local').read_bytes() == b'edited\n'
    assert (r.root/'../copy/a/file').read_bytes() == b'second\n'
    yield from steps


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


def recursive_push(r, partial=False):
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    r.env.update(GIT_DEFAULT_REF_FORMAT=refs, GIT_DEFAULT_HASH=r.algo)
    r.setup('init', '-qb', 'main', 'sub')
    r.write('sub/file', b'base\n')
    r.setup('-C', 'sub', 'add', 'file')
    if partial:
        r.write('sub/other', b'unchanged\n')
        r.setup('-C', 'sub', 'add', 'other')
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
    if partial:
        r.setup('-C', 'sub', 'config', 'remote.origin.promisor', 'true')
        # The receiver already has this blob; the outgoing child does not need it.
        blob = r.setup('-C', 'sub', 'rev-parse', 'HEAD^:other').strip().decode()
        (r.root/'sub/.git/objects'/blob[:2]/blob[2:]).unlink()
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
         'nested.divergent-collision': divergent_collision,
         'nested.absorb-replace': lambda r: directory_collision(r, absorb=True),
         'nested.pull-collision': lambda r: directory_collision(r, '--ff', replay='pull'),
         'nested.pull-noff-collision': lambda r: directory_collision(r, '--no-ff', replay='pull'),
         'nested.replay-pick': lambda r: directory_collision(r, replay='cherry-pick'),
         'nested.replay-rebase': lambda r: directory_collision(r, replay='rebase'),
         'nested.stash-gitlink': stash_gitlink,
         'nested.move-gitlink': move_gitlink,
         'nested.move-parent': move_parent,
         'nested.move-modules': move_modules,
         'nested.remove-deep': remove_deep,
         'nested.move-deep': move_deep,
         'nested.remove-populated': remove_populated,
         'nested.move-remove': nested_move_remove,
         'nested.directory-collision': directory_collision, 'nested.external-gitdir': external_gitdir,
         'nested.recursive-update': recursive_update,
         'nested.gitlink-slash': gitlink_slash, 'nested.recursive-fetch': recursive_fetch, 'nested.recursive-checkout': recursive_checkout,
         'nested.tracked-add': tracked_add, 'nested.mixed-storage': mixed_storage,
         'nested.relative-add': relative_add, 'nested.file-add': file_add,
         'nested.partial-mapping': partial_mapping,
         'nested.gitdirs': gitdirs, 'nested.gitdir-clones': gitdir_clones, 'nested.reconnect': reconnect,
         'nested.reconnect-after-branch-switch': reconnect_after_branch_switch,
         'push.partial-child': lambda r: recursive_push(r, True),
         'nested.recursive-autostash': recursive_autostash,
         'nested.configured-autostash': lambda r: recursive_autostash(r, True),
         'nested.recursive-names': recursive_names, 'nested.recursive-push': recursive_push, 'nested.recursive-pull': lambda r: recursive_fetch(r, True),
         'nested.merge-resolution': lambda r: merge_links(r, resolution=True),
         'nested.merge-links': merge_links, 'nested.merge-no-base': lambda r: merge_links(r, True),
         'nested.merge-ff': lambda r: directory_collision(r, '--ff-only'),
         'nested.merge-no-ff': lambda r: directory_collision(r, '--no-ff')}
