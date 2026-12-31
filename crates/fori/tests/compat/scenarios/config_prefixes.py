"""Resolve option prefixes only in the selected config action's table."""
from . import step


DATA = b'[demo]\nkey=yes\nother=no\n'


def ambiguous(r, command, flags, operands):
    cfg = r.write('cfg', DATA)
    r.env['GIT_EDITOR'] = ': >editor-ran; :'
    for flag in flags:
        yield step('config', *command, '--file=cfg', flag, *operands)
        assert cfg.read_bytes() == DATA and not (r.root / 'editor-ran').exists()


def reads(r):
    r.write('cfg', DATA)
    for flags in [('--typ=bool',), ('--bool',), ('--no-typ',), ('--booL',), ('--bool-or-s',),
                  ('--typ=int', '--no-ty'), ('--shoW',), ('--show-o', '--show-s', '--show-n'),
                  ('--nul', '--nam'), ('--reg', '--al'), ('--val=yes', '--fix'),
                  ('--blob=missing', '--no-b'), ('--inc', '--no-i'), ('--no-nu', '--no-na')]:
        yield step('config', 'get', '--fil=cfg', *flags, 'demo.key')
    yield step('config', 'get', '--fil', 'cfg', '--def=absent', 'demo.missing')
    yield step('config', 'list', '--f=cfg', '--show-n', '--nul')
    yield step('config', 'list', '--f=cfg', '--ty=bool', '--no-t')


def writes(r):
    other = r.write('other', DATA)
    cfg = r.write('cfg', DATA)
    yield step('config', 'set', '--fil=other', '--fil=cfg', '--ap', 'demo.key', 'more')
    yield step('config', 'set', '--fil=cfg', '--al', '--val=yes', '--fix', 'demo.key', 'first')
    yield step('config', 'unset', '--fil=cfg', '--v=more', '--fix', 'demo.key')
    yield step('config', 'set', '--fil=cfg', '--ty=bool', '--com=note', 'demo.other', 'yes')
    yield step('config', 'get', '--fil=cfg', '--al', 'demo.key')
    yield step('config', 'rename-section', '--f=cfg', 'demo', 'renamed')
    yield step('config', 'remove-section', '--f=cfg', 'renamed')
    assert other.read_bytes() == DATA and b'renamed' not in cfg.read_bytes()


def legacy(r):
    r.write('cfg', DATA)
    for args in [('--get', 'demo.key'), ('--get-a', 'demo.key'), ('--get-r', 'demo'), ('--lis',),
                 ('--ad', 'demo.key', 'more'), ('--rep', 'demo.key', 'next'), ('--unset', 'demo.key'),
                 ('--ren', 'demo', 'next'), ('--rem', 'next')]:
        yield step('config', '--fil=cfg', *args)


def repeated(r):
    r.write('cfg', DATA)
    for args in [('--get', '--get', 'demo.key'), ('--lis', '-l'), ('-l', '--list'), ('--li', '--li'),
                 ('--geT', '--get', 'demo.key'), ('--ad', '--add', 'demo.key', 'more'),
                 ('--get-all', '--get-a', 'demo.key'), ('--rep', '--replace-all', 'demo.key', 'next'),
                 ('--unset', '--unset', 'demo.key'), ('--list',)]:
        yield step('config', '-fcfg', *args)


def conflicts(r):
    cfg = r.write('cfg', DATA)
    r.env['GIT_EDITOR'] = ': >editor-ran; :'
    for args in [('--li', '--ed'), ('-l', '--ed'), ('--ed', '-l'), ('-e', '--get'), ('--get', '-e'),
                 ('-l', '--li', '--get'), ('--li', '-l', '--get'), ('--get', '--get-a'), ('--ed', '--rep'),
                 ('--rep', '--ad'), ('--unset', '--uns'), ('--get', '--get=x')]:
        yield step('config', '-fcfg', *args)
        assert cfg.read_bytes() == DATA and not (r.root / 'editor-ran').exists()


def editor(r):
    r.write('cfg', DATA)
    r.env['GIT_EDITOR'] = 'echo invoked >>editor-ran; :'
    for args in [('--ed', '--edi'), ('-e', '--edit'), ('--ed', '-e'), ('edit', '--f=cfg')]:
        yield step('config', *args, '--file=cfg')
    assert (r.root / 'editor-ran').read_bytes() == b'invoked\n' * 4


def required(r):
    r.write('cfg', DATA)
    for flag in ('--fil', '--typ', '--def', '--val', '--ur', '--bl', '--al=x', '--no-ty=x', '--inc=x'):
        yield step('config', 'get', '--file=cfg', flag)
    yield step('config', 'set', '--fil=cfg', '--com')
    yield step('config', 'set', '--fil=cfg', 'demo.key', '--ap')
    yield step('config', 'get', '--fil=cfg', '--', 'demo.key')


def bundles(r):
    r.write('cfg', DATA)
    r.write('=cfg', b'[demo]\nkey=other\n')
    for args in [('-lzfcfg',), ('-zlfcfg',), ('-lzf=cfg',), ('-zzf', 'cfg', 'demo.key'),
                 ('get', '-ztbool', '-fcfg', 'demo.key'), ('get', '-zfcfg', 'demo.key'),
                 ('list', '-zzfcfg'), ('-fcfg', '-ll'), ('-fcfg', '-zzl'), ('-zt',),
                 ('-lq',), ('-z=1',), ('get', '-zq'), ('set', '-ztbool', '-fcfg', 'demo.key', 'new')]:
        yield step('config', *args)


def typos(r):
    cfg = r.write('cfg', DATA)
    r.env['GIT_EDITOR'] = ': >editor-ran; :'
    for flag in ('-list', '-local', '-edit', '-expiry-date', '-show-origin', '-no-file', '-le', '-el', '-eZ'):
        yield step('config', '-fcfg', flag)
        assert cfg.read_bytes() == DATA and not (r.root / 'editor-ran').exists()
    yield step('config', '-eefcfg')
    assert (r.root / 'editor-ran').exists()


def strict(r):
    cfg = r.write('cfg', DATA)
    r.env.update(GIT_TEST_DISALLOW_ABBREVIATED_OPTIONS='1', GIT_EDITOR=': >editor-ran; :')
    for args in [('get', '--fil=cfg', 'demo.key'), ('set', '--a', 'demo.key', 'new'),
                 ('unset', '--al', 'demo.key'), ('--ed',), ('--ge', 'demo.key'), ('--no-ty', 'demo.key'),
                 ('--get', 'demo.key'), ('--bool', 'demo.key'), ('--unknown', 'demo.key')]:
        yield step('config', args[0], '-fcfg', *args[1:])
        assert cfg.read_bytes() == DATA and not (r.root / 'editor-ran').exists()


cases = {
    'config.prefix-get': lambda r: ambiguous(r, ('get',), ('--f=cfg', '--fi', '--b', '--bo', '--i', '--show',
                                                        '--n', '--no', '--no-', '--no-f', '--no-n', '--n=1'), ('demo.key',)),
    'config.prefix-set': lambda r: ambiguous(r, ('set',), ('--a', '--no-a', '--f', '--b', '--no', '--no-bo'),
                                            ('demo.key', 'new')),
    'config.prefix-unset': lambda r: ambiguous(r, ('unset',), ('--f', '--no-f', '--no', '--no-t'), ('demo.key',)),
    'config.prefix-mode': lambda r: ambiguous(r, (), ('--g', '--ge', '--get-c', '--u', '--uns', '--re', '--f',
                                                    '--no-ad', '--no-get', '--no'), ('demo.key',)),
    'config.prefix-reads': reads,
    'config.prefix-writes': writes,
    'config.prefix-legacy': legacy,
    'config.prefix-repeated': repeated,
    'config.prefix-conflicts': conflicts,
    'config.prefix-editor': editor,
    'config.prefix-required': required,
    'config.prefix-strict': strict,
    'config.prefix-bundles': bundles,
    'config.prefix-typos': typos,
}
