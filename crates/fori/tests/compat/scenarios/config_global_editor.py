"""The first global edit prepares a commented template before the editor starts."""
from . import step


DEFAULTS = ('-c', 'user.name=Example', '-c', 'user.email=sample@example.org')


def template(name='Example', email='sample@example.org'):
    return ("# This is Git's per-user configuration file.\n[user]\n"
            "# Please adapt and uncomment the following lines:\n"
            f"#\tname = {name}\n#\temail = {email}\n").encode()


def fresh(r, settings=DEFAULTS, expected=template()):
    path = r.root / 'new global'
    r.env['GIT_CONFIG_GLOBAL'] = str(path)
    yield step(*settings, 'config', 'edit', '--global')
    assert path.read_bytes() == expected
    assert not (r.root / 'new global.lock').exists()
    yield step('config', 'list', '--global')
    yield step('-c', 'user.name=Later', 'config', '--global', '-e')
    assert path.read_bytes() == expected


def local(r):
    r.setup('config', 'user.name', 'Local')
    r.setup('config', 'user.email', 'local@example.org')
    yield from fresh(r, (), template('Local', 'local@example.org'))


def fallback(r):
    r.env['EMAIL'] = '  other@example.org  '
    yield from fresh(r, ('-c', 'user.name=Example', '-c', 'user.useConfigOnly=true'),
                     template(email='other@example.org'))


def home(r, existing):
    del r.env['GIT_CONFIG_GLOBAL']
    r.env['XDG_CONFIG_HOME'] = str(r.base / 'xdg')
    standard = r.base / '.gitconfig'
    xdg = r.base / 'xdg/git/config'
    xdg.parent.mkdir(parents=True)
    if existing:
        xdg.write_bytes(b'# existing\n')
    r.env['GIT_EDITOR'] = 'printf "# edited\\n" >>'
    yield step(*DEFAULTS, 'config', '--global', '--edit')
    if existing:
        assert not standard.exists() and xdg.read_bytes() == b'# existing\n# edited\n'
    else:
        assert standard.read_bytes() == template() + b'# edited\n' and not xdg.exists()


def subdir(r):
    r.write('sub/settings', b'# local\n')
    r.env['GIT_CONFIG_GLOBAL'] = 'settings'
    r.write('editor', b'''#!/bin/sh
set -eu
test "$#" = 1
test "$1" = "$PWD/settings"
test ! -e "$1.lock"
cat "$1"
printf '[demo]\\nvalue = edited\\n' >>"$1"
''').chmod(0o755)
    r.env['GIT_EDITOR'] = './editor'
    yield step('-C', 'sub', *DEFAULTS, 'config', 'edit', '--global')
    assert (r.root / 'sub/settings').read_bytes() == b'# local\n'
    assert (r.root / 'settings').read_bytes() == template() + b'[demo]\nvalue = edited\n'
    yield step('config', 'get', '--global', 'demo.value')


def standalone(r):
    r.cwd = r.base
    try:
        r.env['GIT_CONFIG_GLOBAL'] = 'outside'
        yield step(*DEFAULTS, 'config', '--global', '-e')
        assert (r.base / 'outside').read_bytes() == template()
    finally:
        r.cwd = r.root
        r.env.pop('GIT_CONFIG_GLOBAL')


def failure(r, editor):
    r.env['GIT_CONFIG_GLOBAL'] = 'settings'
    if editor is None:
        del r.env['GIT_EDITOR']
        r.env['TERM'] = 'dumb'
    else:
        r.env['GIT_EDITOR'] = editor
    yield step(*DEFAULTS, 'config', 'edit', '--global')
    assert (r.root / 'settings').read_bytes() == template()
    r.env['GIT_EDITOR'] = ':'
    yield step('config', '--global', 'demo.key', 'saved')
    yield step('config', '--global', 'demo.key')


def existing(r):
    r.env['GIT_CONFIG_GLOBAL'] = 'settings'
    path = r.write('settings', b'')
    yield step(*DEFAULTS, 'config', 'edit', '--global')
    assert path.read_bytes() == b''
    path.unlink()
    path.symlink_to('missing')
    yield step(*DEFAULTS, 'config', '--global', '-e')
    assert path.is_symlink() and not (r.root / 'missing').exists()


def other(r):
    r.env['GIT_CONFIG_GLOBAL'] = 'settings'
    yield step(*DEFAULTS, 'config', 'edit', '--file=settings')
    yield step(*DEFAULTS, 'config', '--global', '--no-global', '--file=settings', '--edit')
    yield step(*DEFAULTS, 'config', 'edit', '--global', '-h')
    assert not (r.root / 'settings').exists()


def rejected(r):
    r.env.update(GIT_CONFIG_GLOBAL='settings', GIT_EDITOR='echo started >invoked; :')
    for invalid in ('user.name', 'user.email', 'author.name', 'author.email', 'committer.name',
                    'committer.email', 'user.useConfigOnly=bad'):
        yield step('-c', invalid, *DEFAULTS, 'config', 'edit', '--global')
        assert not (r.root / 'settings').exists() and not (r.root / 'invoked').exists()
    r.env['GIT_CONFIG_GLOBAL'] = 'missing/settings'
    yield step(*DEFAULTS, 'config', '--global', '-e')
    assert not (r.root / 'missing').exists() and not (r.root / 'invoked').exists()


cases = {
    'config.global-edit-new': fresh,
    'config.global-edit-local': local,
    'config.global-edit-role': lambda r: fresh(r, ('-c', 'author.name=Role', '-c', 'committer.email=x@example.org'),
                                               template('', '')),
    'config.global-edit-empty': lambda r: fresh(r, ('-c', 'user.name=', '-c', 'user.email='), template('', '')),
    'config.global-edit-email': fallback,
    'config.global-edit-home': lambda r: home(r, False),
    'config.global-edit-xdg': lambda r: home(r, True),
    'config.global-edit-subdir': subdir,
    'config.global-edit-outside': standalone,
    'config.global-edit-failure': lambda r: failure(r, 'false'),
    'config.global-edit-dumb': lambda r: failure(r, None),
    'config.global-edit-existing': existing,
    'config.global-edit-other': other,
    'config.global-edit-rejected': rejected,
}
