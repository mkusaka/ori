"""Legacy color queries: silent status, explicit terminal and fallback slots."""
import os

from . import step


ACTION = '--get-colorbool'


def modes(r, values):
    r.env['TERM'] = 'xterm'
    for value in values:
        cfg = b'[demo]\nslot' + (b'=' + value if value is not None else b'') + b'\n'
        for tail in ((), ('yes',), ('0',)):
            yield step('config', '--file=-', ACTION, 'demo.slot', *tail, data=cfg)


def slots(r, data):
    r.env['TERM'] = 'xterm'
    r.write('cfg', data)
    for key in ('color.diff', 'diff.color', 'color.ui', 'color.status', 'Color.Diff', 'missing'):
        for tty in ('true', 'false'):
            yield step('config', '--file=cfg', ACTION, key, tty)


def terminal(r, term, pager):
    if term is None:
        r.env.pop('TERM', None)
    else:
        r.env['TERM'] = term
    r.env['GIT_PAGER_IN_USE'] = pager
    for setting in ('always', 'never', 'auto', 'true'):
        for tail in ((), ('false',), ('true',)):
            yield step('-c', 'color.ui=' + setting, 'config', ACTION, 'demo.slot', *tail)
    r.env.pop('GIT_PAGER_IN_USE', None)


def invalid(r):
    for text in ('[color]\nui=bogus\nui=always', '[diff]\ncolor=nope', '[demo]\nslot=bad\nslot=never',
                 '[demo]\nslot=always\n[diff]\ncolor=invalid', '[demo]\nslot=always\n[color]\nui=bad'):
        yield step('config', '-f', '-', ACTION, 'demo.slot', 'false', data=text.encode() + b'\n')
    for value in ('bad', 'auto', 'always', '2147483648', '0x1', '-1', 'true', ''):
        yield step('config', ACTION, 'demo.slot', value)


def options(r, action):
    for flags in (('--type=color',), ('--bool',), ('--show-origin',), ('--name-only',), ('--default=x',),
                  ('--fixed-value',), ('--bool', '--no-type'), ('--show-scope', '-z'), (action,)):
        yield step('config', *flags, action, 'demo.x')
        yield step('config', action, *flags, 'demo.x')
    yield step('config', action)
    yield step('config', action, 'demo.x', 'yes', 'extra')
    yield step('config', action, '--get-all', 'demo.x')
    yield step('config', '--get', action, 'demo.x')


def sources(r):
    r.env['TERM'] = 'xterm'
    r.write('inner', b'[demo]\nslot=always\n')
    r.write('outer', b'[color]\nui=never\n[include]\npath=inner\n')
    r.setup('add', 'inner')
    r.setup('commit', '-qm', 'setting')
    for flags in (('--file=outer',), ('--includes', '--file=outer'), ('--blob=HEAD:inner',), ('--file=absent',)):
        yield step('config', *flags, ACTION, 'demo.slot', 'false')
        yield step('config', *flags, ACTION, 'demo.slot')
    r.setup('config', 'color.ui', 'always')
    yield step('config', '--local', ACTION, 'color.diff')
    yield step('-c', 'color.ui=never', 'config', ACTION, 'color.diff', 'true')
    yield step('-c', 'color.ui=never', 'config', '--local', ACTION, 'color.diff', 'true')


def literals(r):
    r.env['TERM'] = 'xterm'
    data = b'[demo "Raw\xff"]\nslot=always\n[color]\nui=never\n'
    for key in (os.fsdecode(b'demo.Raw\xff.slot'), os.fsdecode(b'demo.raw\xff.slot'), '', '--list', 'no.section.key'):
        yield step('config', '--file=-', ACTION, '--', key, '1', data=data)
    yield step('config', ACTION, 'demo.slot', 'bad', 'extra')


def names(r):
    r.write('cfg', b'[demo]\nslot=red\nslot=blue\n')
    for flags in ((), ('--show-names',), ('--all',), ('--regexp',), ('--show-origin', '-z')):
        yield step('config', 'get', '--file=cfg', '--type=color', '--name-only', *flags, 'demo.slot')
    for action in ('--get', '--get-all', '--get-regexp'):
        yield step('config', '--file=cfg', '--name-only', action, 'demo.slot')
    yield step('config', 'list', '--file=cfg', '--type=color', '--name-only')


def outside(r):
    r.env['TERM'] = 'xterm'
    cwd = r.cwd
    r.cwd = r.base
    try:
        yield step('config', ACTION, 'color.diff', 'true')
        yield step('-c', 'diff.color=always', 'config', ACTION, 'color.diff')
        yield step('-c', 'color.ui=never', 'config', ACTION, 'color.diff', 'true')
        yield step('config', '--file=-', ACTION, 'color.ui', 'false', data=b'[color]\nui=always\n')
    finally:
        r.cwd = cwd


cases = {
    'config.colorbool-special': lambda r: modes(r, (b'ALWAYS', b'Never', b'auto')),
    'config.colorbool-booleans': lambda r: modes(r, (None, b'', b'true', b'false', b'ON', b'off')),
    'config.colorbool-numbers': lambda r: modes(r, (b'0', b'1', b'-1', b'0x10', b'1k')),
    'config.colorbool-ui': lambda r: slots(r, b'[color]\nui=always\n'),
    'config.colorbool-legacy': lambda r: slots(r, b'[diff]\ncolor=never\n[color]\nui=always\n'),
    'config.colorbool-exact': lambda r: slots(r, b'[color]\ndiff=auto\nui=never\n[diff]\ncolor=always\n'),
    'config.colorbool-order': lambda r: slots(r, b'[color]\ndiff=never\ndiff=always\nui=always\nui=never\n'),
    'config.colorbool-dumb': lambda r: terminal(r, 'dumb', 'false'),
    'config.colorbool-unset': lambda r: terminal(r, None, 'false'),
    'config.colorbool-pager': lambda r: terminal(r, 'xterm', 'true'),
    'config.colorbool-invalid': invalid,
    'config.colorbool-options': lambda r: options(r, ACTION),
    'config.colorbool-raw-options': lambda r: options(r, '--get-color'),
    'config.colorbool-sources': sources,
    'config.colorbool-literals': literals,
    'config.colorbool-outside': outside,
    'config.colorbool-names': names,
}
