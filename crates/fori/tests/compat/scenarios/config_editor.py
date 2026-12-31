"""Configuration editors see the resolved file and run from the setup directory."""
from . import step


ORIGINAL = b'[demo]\nvalue = old\n'
SAVED = b'[demo]\nvalue = saved\n'
SAVE = b'''#!/bin/sh
set -eu
test "$#" = 1
printf '[demo]\\nvalue = saved\\n' >"$1.tmp"
mv "$1.tmp" "$1"
'''
SHOW = b'''#!/bin/sh
set -eu
test "$#" = 1
printf '%s\\n' "${PWD##*/}" "${GIT_PREFIX-unset}" "${GIT_CONFIG_PARAMETERS-unset}" "${GIT_DIR-unset}"
case "$1" in
"$PWD"/*) printf '%s\\n' "${1#"$PWD"/}" ;;
*) exit 42 ;;
esac
'''


def setup(r, script=SHOW):
    r.write('editor', script).chmod(0o755)
    r.write('sub/editor', b'#!/bin/sh\necho wrong >invoked\nexit 37\n').chmod(0o755)
    r.write('sub/cfg', ORIGINAL)
    r.env['GIT_EDITOR'] = './editor'


def subdir(r, legacy):
    setup(r)
    for source in [(), ('--local',), ('--worktree',), ('--file', 'cfg'), ('-f', '../other')]:
        args = (*source, '--edit') if legacy else ('edit', *source)
        yield step('-C', 'sub', 'config', *args)
        assert not (r.root / 'sub/invoked').exists()
    r.env['GIT_CONFIG'] = 'cfg'
    yield step('-C', 'sub', 'config', '-e' if legacy else 'edit')
    del r.env['GIT_CONFIG']


def environment(r):
    setup(r)
    r.env['SAMPLE'] = 'two words'
    yield step('-C', 'sub', '-c', 'demo.a=one', '--config-env=demo.b=SAMPLE', 'config', 'edit', '-f', 'cfg')
    yield step('--git-dir=.git', '--work-tree=.', 'config', '--edit')
    del r.env['GIT_EDITOR']
    yield step('-C', 'sub', '-c', 'core.editor=./editor', 'config', '-f', 'cfg', '-e')
    assert not (r.root / 'sub/invoked').exists()


def save(r, mode):
    setup(r, SAVE)
    target = r.root / 'settings'
    if mode != 'dangling':
        target.write_bytes(ORIGINAL)
    link = r.root / 'sub/settings link'
    link.symlink_to('../settings')
    if mode == 'chain':
        (r.root / 'alias').symlink_to('sub/settings link')
        yield step('config', '--file=alias', '--edit')
        assert (r.root / 'alias').is_symlink()
    elif mode == 'global':
        r.env['GIT_CONFIG_GLOBAL'] = str(link)
        yield step('-C', 'sub', 'config', 'edit', '--global')
    else:
        yield step('-C', 'sub', 'config', 'edit', '--file', 'settings link')
    assert link.is_symlink() and link.readlink().as_posix() == '../settings'
    assert target.read_bytes() == SAVED and (r.root / 'sub/cfg').read_bytes() == ORIGINAL
    yield step('config', 'get', '--file=settings', 'demo.value')


def retarget(r):
    setup(r, SAVE.replace(b'set -eu', b'set -eu\nln -s ../peer sub/next\nmv -f sub/next sub/link'))
    target = r.write('original', ORIGINAL)
    peer = r.write('peer', b'[peer]\n')
    link = r.root / 'sub/link'
    link.symlink_to('../original')
    yield step('-C', 'sub', 'config', '--file=link', '--edit')
    assert target.read_bytes() == SAVED and peer.read_bytes() == b'[peer]\n'
    assert link.is_symlink() and link.readlink().as_posix() == '../peer'


def parent(r):
    setup(r, SAVE)
    r.write('real/nested/keep', b'kept')
    (r.root / 'alias').symlink_to('real/nested')
    yield step('config', 'edit', '--file=alias/../new')
    assert (r.root / 'real/new').read_bytes() == SAVED and not (r.root / 'new').exists()


def blocked(r, name):
    r.write('file', ORIGINAL)
    (r.root / 'loop').symlink_to('loop')
    (r.root / 'broken').symlink_to('missing/target')
    r.env['GIT_EDITOR'] = 'echo invoked >invoked; :'
    yield step('config', 'edit', '--file', name)
    yield step('config', '--file', name, '--edit')
    assert not (r.root / 'invoked').exists()
    r.env['GIT_EDITOR'] = ':'
    yield step('config', 'edit', '--file', name)


def failure(r):
    cfg = r.write('cfg', ORIGINAL)
    for editor in ('false', 'exit 17; :', './missing'):
        r.env['GIT_EDITOR'] = editor
        yield step('config', 'edit', '-f', 'cfg')
        yield step('config', '-f', 'cfg', '--edit')
    del r.env['GIT_EDITOR']
    r.env['TERM'] = 'dumb'
    yield step('config', 'edit', '-f', 'cfg')
    assert cfg.read_bytes() == ORIGINAL
    r.env['EDITOR'] = 'sh ./save'
    r.write('save', SAVE)
    yield step('config', 'edit', '-f', 'cfg')
    assert cfg.read_bytes() == SAVED


def preflight(r, settings):
    cfg = r.write('cfg', ORIGINAL)
    r.env['GIT_EDITOR'] = 'echo active >>invoked; :'
    for setting in settings:
        yield step('-c', setting, '-c', 'core.editor=:', 'config', 'edit', '--file=cfg')
        assert not (r.root / 'invoked').exists() and cfg.read_bytes() == ORIGINAL
    yield step('-c', 'core.autocrlf=input', '-c', 'core.editor=:', 'config', '--file=cfg', '--edit')
    assert (r.root / 'invoked').read_bytes() == b'active\n'


def standalone(r):
    r.cwd = r.base / 'outside'
    try:
        setup(r)
        yield step('-c', 'demo.key=value', 'config', 'edit', '-f', 'sub/cfg')
        yield step('config', '-f', 'sub/../new', '--edit')
    finally:
        r.cwd = r.root


cases = {
    'config.editor-subdir': lambda r: subdir(r, False),
    'config.editor-legacy': lambda r: subdir(r, True),
    'config.editor-environment': environment,
    'config.editor-link': lambda r: save(r, 'link'),
    'config.editor-chain': lambda r: save(r, 'chain'),
    'config.editor-dangling': lambda r: save(r, 'dangling'),
    'config.editor-global': lambda r: save(r, 'global'),
    'config.editor-parent': parent,
    'config.editor-retarget': retarget,
    'config.editor-missing': lambda r: blocked(r, 'missing/target'),
    'config.editor-broken': lambda r: blocked(r, 'broken'),
    'config.editor-loop': lambda r: blocked(r, 'loop'),
    'config.editor-not-directory': lambda r: blocked(r, 'file/target'),
    'config.editor-failure': failure,
    'config.editor-standalone': standalone,
    'config.editor-preflight': lambda r: preflight(r, ['core.editor', 'advice.waitingForEditor=bad']),
    'config.editor-booleans': lambda r: preflight(r, ['core.' + key + '=bad' for key in (
        'filemode', 'trustctime', 'quotepath', 'symlinks', 'ignorecase', 'bare', 'ignorestat', 'autocrlf',
        'precomposeunicode')]),
}
