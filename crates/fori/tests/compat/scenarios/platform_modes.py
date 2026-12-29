"""Permissions outside the primary worktree are part of init's result too."""

from stat import S_IMODE

from . import step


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
    paths = ['.', 'HEAD', 'config', 'hooks', 'hooks/post-update', 'info', 'info/plain', 'objects', 'refs']
    if (dest / 'extra').exists():
        paths.append('extra')
    modes = [(name, S_IMODE((dest / name).stat().st_mode)) for name in paths]
    return stdout + repr(modes).encode()


shared_init.observe = observe_modes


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
         'platform.config-lock': config_lock}
