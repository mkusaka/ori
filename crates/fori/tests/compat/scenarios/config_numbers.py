"""Typed config conversions distinguish bad units, raw overflow and scaled overflow."""
from . import step


BIG = '999999999999999999999999'


def numbers(r, kind, values):
    for value in values:
        yield step('-c', 'demo.number=' + value, 'config', 'get', '--type=' + kind, 'demo.number')


def source(r, origin):
    data = b'[demo]\nnumber = 0x8000000000000000\nbad = 123xx\nsmall = 2147483648\n'
    args = []
    if origin == 'stdin':
        args = ['--file=-']
    elif origin == 'local':
        with (r.root / '.git/config').open('ab') as f:
            f.write(data)
    else:
        r.write('cfg', data)
        if origin == 'blob':
            r.setup('add', 'cfg')
            r.setup('commit', '-qm', 'config')
            args = ['--blob=HEAD:cfg']
        elif origin == 'include':
            r.write('outer', b'[include]\npath = cfg\n')
            args = ['--file=outer', '--includes']
        else:
            args = ['--file=cfg']
    for kind, key in (('int', 'Number'), ('int', 'Bad'), ('bool-or-int', 'Small'), ('bool', 'Small')):
        yield step('config', 'get', *args, '--type=' + kind, 'Demo.' + key, data=data)
    yield step('config', 'get', *args, '--type=int', '--default=' + BIG, 'Demo.Absent', data=data)


def rejected(r, kind, values):
    path = r.write('cfg', b'[Demo]\n  Number = 10 # retain\n')
    before = path.read_bytes()
    for value in values:
        yield step('config', 'set', '--file=cfg', '--type=' + kind, 'Demo.Number', value)
        assert path.read_bytes() == before and not (r.root / 'cfg.lock').exists()
        yield step('config', '--file=cfg', '--type=' + kind, 'Demo.Number', value)
        assert path.read_bytes() == before and not (r.root / 'cfg.lock').exists()


def boundaries(r):
    for value in ('-8589934592g', '0X7FFFFFFFFFFFFFFF', '  +017K', '0', '-0'):
        yield step('config', 'set', '--type=int', 'demo.number', value)
        yield step('config', '--int', 'demo.number')
    for value in ('-2G', '2147483647', 'yes', 'off', ''):
        yield step('config', 'set', '--type=bool-or-int', 'demo.number', value)
        yield step('config', '--bool-or-int', 'demo.number')


def selection(r):
    r.write('cfg', b'[demo]\nnumber=1\nnumber=999999999999999999999999\nnumber=2\n'
            b'bare\nsmall=2147483648\ninvalid=1xb\nflag=true\n')
    for kind in ('int', 'bool-or-int', 'bool', 'bool-or-str'):
        yield step('config', 'list', '--file=cfg', '--type=' + kind, '--show-origin', '-z')
    yield step('config', '--file=cfg', '--int', '--get-all', 'demo.number')
    yield step('config', '--file=cfg', '--int', '--get-regexp', '^demo\\.number$')
    yield step('config', '--file=cfg', '--int', '--get-urlmatch', 'demo.number', 'https://example.org/')
    yield step('config', '--file=cfg', '--int', 'demo.bare')


def archive(r):
    r.write('file', b'text\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    for value in (BIG, '-9223372036854775809', '8589934592g', '2147483648', '1KiB'):
        yield step('-c', 'tar.umask=' + value, 'archive', '--output=out.tar', 'HEAD')
        assert not (r.root / 'out.tar').exists()


cases = {
    'config.number-int': lambda r: numbers(r, 'int', ('9223372036854775807', '-9223372036854775808',
                                                       '9223372036854775808', '-9223372036854775809', BIG)),
    'config.number-base': lambda r: numbers(r, 'int', ('0x7fffffffffffffff', '-0X8000000000000000',
                                                        '0x8000000000000000', '01000000000000000000000', '08')),
    'config.number-scale': lambda r: numbers(r, 'int', ('-8589934592G', '8589934592G', '-8589934593g',
                                                         '0x20000000000000K', '8796093022208M')),
    'config.number-unit': lambda r: numbers(r, 'int', ('1kb', '++2', '0X', '12 ', '0x-1', 'K', '')),
    'config.number-precedence': lambda r: numbers(r, 'bool-or-int', (BIG + 'x', '2147483648x', '2g', '-2G',
                                                                    '2147483647', '-2147483649')),
    'config.number-bool': lambda r: numbers(r, 'bool', ('yes', '2k', '-2G', '2G', BIG, 'invalid')),
    'config.number-string': lambda r: numbers(r, 'bool-or-str', ('no', '2k', '2G', BIG, 'invalid')),
    'config.number-local': lambda r: source(r, 'local'),
    'config.number-file': lambda r: source(r, 'file'),
    'config.number-include': lambda r: source(r, 'include'),
    'config.number-stdin': lambda r: source(r, 'stdin'),
    'config.number-blob': lambda r: source(r, 'blob'),
    'config.number-set-int': lambda r: rejected(r, 'int', (BIG, '1mk', '-8589934593G')),
    'config.number-set-bool': lambda r: rejected(r, 'bool', ('2G', 'not-a-bool', BIG)),
    'config.number-set-mixed': lambda r: rejected(r, 'bool-or-int', ('2147483648', '2gb', BIG)),
    'config.number-boundaries': boundaries,
    'config.number-selection': selection,
    'config.number-archive': archive,
}
