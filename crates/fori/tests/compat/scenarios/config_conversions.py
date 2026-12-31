"""Typed queries collect selected values; a late error must not leak earlier rows."""
import os

from . import step


DATA = (b'[demo]\n shade = red\n shade = notacolor\n shade = blue\n'
        b' barecolor = green\n barecolor\n when = never\n when = nonsense\n'
        b' baredate = now\n baredate\n path = first\n path\n')
FIELDS = (('color', 'shade'), ('color', 'barecolor'), ('expiry-date', 'when'),
          ('expiry-date', 'baredate'), ('path', 'path'))


def source(r, origin):
    flags = ()
    if origin == 'stdin':
        flags = ('--file=-',)
    elif origin == 'local':
        with (r.root / '.git/config').open('ab') as stream:
            stream.write(DATA)
    else:
        r.write('cfg', DATA)
        flags = ('--file=cfg',)
        if origin == 'include':
            r.write('outer', b'[demo]\n shade = cyan\n[include]\n path = cfg\n')
            flags = ('--file=outer', '--includes')
    for kind, field in FIELDS:
        key = 'Demo.' + field
        yield step('config', 'get', *flags, '--all', '--show-origin', '--show-scope', '-z', '--type=' + kind,
                   key, data=DATA)
        yield step('config', *flags, '--type=' + kind, '--get', key, data=DATA)
    yield step('config', *flags, '--get-color', 'demo.shade', data=DATA)


def command(r, source):
    for kind, field in FIELDS:
        key = 'demo.' + field
        good = 'never' if kind == 'expiry-date' else 'red'
        bad = key + '=nonsense' if field in ('when', 'shade') else key
        args = ['-c', key + '=' + good]
        if source == 'command':
            args.extend(('-c', bad))
        else:
            r.env['GIT_CONFIG_PARAMETERS'] = "'" + bad + "'"
        yield step(*args, 'config', 'get', '--all', '--type=' + kind, key)
        yield step(*args, 'config', '--type=' + kind, '--get-all', key)
        r.env.pop('GIT_CONFIG_PARAMETERS', None)


def pattern(r, kind, field):
    r.write('cfg', DATA)
    flags = ('--file=cfg', '--type=' + kind)
    pattern = '^demo[.]' + field + '$'
    yield step('config', *flags, '--get-regexp', pattern)
    yield step('config', 'get', *flags, '--regexp', '--all', '--show-names', pattern)
    yield step('config', 'get', *flags, '--regexp', '--all', '--show-scope', '--show-origin', '-z', pattern)
    yield step('config', 'get', *flags, '--all', '--value=^red$|^never$|^first$', 'demo.' + field)


def defaults(r):
    for kind in ('color', 'expiry-date'):
        yield step('config', 'get', '--type=' + kind, '--default=nonsense', 'demo.missing')
        yield step('config', '--type=' + kind, '--default=nonsense', '--get', 'demo.missing')
    for value in ('red', 'nonsense', ''):
        yield step('config', '--get-color', '', value)
        yield step('config', 'get', '--type=color', '--default=' + value, '')


def raw(r, case):
    data = (b'[demo]\n shade = red\n shade = blue\n[demo "Exact"]\n shade = green\n'
            b'[demo "raw\xff"]\n shade = yellow\n')
    if case == 'blob':
        r.write('cfg', data)
        r.setup('add', 'cfg')
        r.setup('commit', '-qm', 'colors')
        flags = ('--blob=HEAD:cfg',)
    else:
        flags = ('--file=-',)
    for name in ('demo.shade', 'Demo.Shade', 'demo.Exact.shade', 'demo.exact.shade',
                 os.fsdecode(b'demo.raw\xff.shade')):
        yield step('config', *flags, '--get-color', name, data=data)
        yield step('config', *flags, '--get-color', name, 'magenta', data=data)
    yield step('config', *flags, '--get-color', 'demo.shade', 'nonsense', data=data)
    yield step('config', *flags, '--get-color', 'demo.missing', 'nonsense', data=data)


def valid(r, kind):
    values = {'path': ('one', ':(optional)missing', ':(optional)present', 'two'),
              'color': ('red', 'bold blue', 'reset', 'green'),
              'expiry-date': ('never', 'now', 'all', 'false')}[kind]
    r.write('present', b'exists')
    r.write('cfg', ('[demo]\n' + ''.join(' item = ' + v + '\n' for v in values)).encode())
    flags = ('--file=cfg', '--type=' + kind)
    yield step('config', 'get', *flags, '--all', '--show-origin', '--show-scope', '--show-names', '-z', 'demo.item')
    yield step('config', *flags, '--get-all', 'demo.item')
    yield step('config', 'get', *flags, 'demo.item')
    yield step('config', *flags, '--get-regexp', '^demo[.]')


def lists(r):
    r.write('cfg', DATA)
    for kind in ('color', 'path', 'expiry-date'):
        yield step('config', 'list', '--file=cfg', '--show-origin', '--show-scope', '-z', '--type=' + kind)
        yield step('config', '--file=cfg', '--type=' + kind, '--list')


cases = {
    'config.convert-file': lambda r: source(r, 'file'),
    'config.convert-stdin': lambda r: source(r, 'stdin'),
    'config.convert-local': lambda r: source(r, 'local'),
    'config.convert-include': lambda r: source(r, 'include'),
    'config.convert-command': lambda r: command(r, 'command'),
    'config.convert-environment': lambda r: command(r, 'environment'),
    'config.convert-regexp-color': lambda r: pattern(r, 'color', 'shade'),
    'config.convert-regexp-date': lambda r: pattern(r, 'expiry-date', 'when'),
    'config.convert-regexp-path': lambda r: pattern(r, 'path', 'path'),
    'config.convert-defaults': defaults,
    'config.convert-raw-stdin': lambda r: raw(r, 'stdin'),
    'config.convert-raw-blob': lambda r: raw(r, 'blob'),
    'config.convert-color': lambda r: valid(r, 'color'),
    'config.convert-path': lambda r: valid(r, 'path'),
    'config.convert-date': lambda r: valid(r, 'expiry-date'),
    'config.convert-lists': lists,
}
