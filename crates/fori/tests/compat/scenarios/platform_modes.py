"""Permissions outside the primary worktree are part of init's result too."""

from stat import S_IMODE

from . import seed, step


def shared_init(r):
    r.write('../templates/hooks/post-update', b'#!/bin/sh\n').chmod(0o700)
    r.write('../templates/info/plain', b'plain\n').chmod(0o600)
    yield step('init', '-q', '--bare', '--shared=0660', '--template=../templates', '../shared.git')
    r.write('../templates/extra', b'more\n')
    yield step('init', '-q', '--bare', '--template=../templates', '../shared.git')
    r.write('../templates/config', b'[core]\n\tsharedRepository = 0666\n')
    yield step('init', '-q', '--bare', '--template=../templates', '../configured.git')


def observe_modes(r, args, stdout):
    dest = r.root / args[-1]
    modes = tree_modes(dest)
    return stdout + repr(modes).encode()


shared_init.observe = observe_modes


def tree_modes(root):
    # Random table names and compressed pack checksums are not comparable.
    def name(path):
        if path.suffix == '.ref':
            return 'reftable/*.ref'
        if path.parent == root/'objects/pack' and path.name.startswith('pack-'):
            return 'objects/pack/*' + path.suffix
        return str(path.relative_to(root))
    return sorted((name(path), S_IMODE(path.lstat().st_mode)) for path in (root, *root.rglob('*')))


def shared_writers(r):
    seed(r)
    r.setup('config', 'core.sharedRepository', '0660')
    r.write('new', b'new blob\n')
    yield step('add', 'new')
    yield step('write-tree')
    yield step('update-ref', 'refs/heads/team/topic', 'HEAD')
    r.setup('config', 'core.sharedRepository', '0640')
    yield step('update-ref', 'refs/heads/team/sub/topic', 'HEAD')
    yield step('pack-refs', '--all')
    yield step('update-server-info')


def writer_modes(r, args, stdout):
    return stdout + repr(tree_modes(r.root / '.git')).encode()


shared_writers.observe = writer_modes


def shared_commit(r):
    r.setup('config', 'core.sharedRepository', '0660')
    r.write('a', b'initial\n')
    yield step('add', 'a')
    yield step('commit', '-qm', 'initial')
    r.write('a', b'changed\n')
    r.setup('config', 'core.sharedRepository', '0640')
    yield step('commit', '-qam', 'second')
    yield step('maintenance', 'run', '--auto', '--quiet', '--no-detach')
    # Pack compression can differ. Exercise advertisement permissions
    # separately in shared_info without comparing generated pack names.
    yield step('repack', '-qn')


shared_commit.observe = writer_modes


def shared_info(r):
    r.setup('config', 'core.sharedRepository', '0640')
    yield step('update-server-info')
    r.setup('config', 'core.sharedRepository', '0666')
    yield step('update-server-info')
    yield step('update-server-info', '--force')


def info_modes(r, args, stdout):
    paths = ['info/refs', 'objects/info/packs']
    return stdout + repr([(name, S_IMODE((r.root / '.git' / name).stat().st_mode)) for name in paths]).encode()


shared_info.observe = info_modes


def config_lock(r):
    # An unwritable parent prevents creating the lock even when the
    # original config itself can be opened for writing.
    conf = r.write('settings/config', b'[user]\n\tname = Original\n')
    conf.parent.chmod(0o555)
    try:
        yield step('config', '--file', 'settings/config', 'user.name', 'Replacement')
    finally:
        conf.parent.chmod(0o755)


cases = {'platform.shared-init': shared_init, 'platform.shared-info': shared_info,
         'platform.config-lock': config_lock, 'platform.shared-writers': shared_writers,
         'platform.shared-commit': shared_commit}
