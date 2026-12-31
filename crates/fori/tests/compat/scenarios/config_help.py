"""Config help and completion must honor the parser's current option boundary."""
from . import step


DATA = b'[demo]\nkey=old\n'
MODES = ('list', 'get', 'set', 'unset', 'rename-section', 'remove-section', 'edit')


def complete(r, flag):
    r.env['GIT_EDITOR'] = ': >invoked; :'
    yield step('config', flag)
    yield step('config', '--', flag)
    for mode in MODES:
        yield step('config', mode, flag)
    assert not (r.root / 'invoked').exists()


def guarded(r, commands):
    r.env['GIT_EDITOR'] = ': >invoked; :'
    cfg = r.write('cfg', DATA)
    for command in commands:
        yield step('config', *command.split())
        assert cfg.read_bytes() == DATA and not (r.root / 'invoked').exists()


def subcommands(r, flag):
    yield from guarded(r, (f'{mode} --file=cfg {flag} --unknown' for mode in MODES))


def operands(r):
    r.write('cfg', DATA)
    for name in ('-h', '--help', '--help-all', '--end-of-options', '--git-completion-helper'):
        r.write(name, b'[demo]\nkey=literal\n')
        yield step('config', 'get', '--file', name, 'demo.key')
        yield step('config', 'set', '-fcfg', 'demo.key', name)
        yield step('config', 'get', '-fcfg', '--value', name, 'demo.key')
        yield step('config', 'get', '-fcfg', '--default', name, 'demo.absent')
    yield step('config', 'get', '-fh', 'demo.key')
    yield step('config', 'get', '-f-h', 'demo.key')


def separators(r):
    cfg = r.write('cfg', DATA)
    r.env.update(GIT_CONFIG='cfg', GIT_EDITOR=': >invoked; :')
    for args in [('--', '--get', 'demo.key'), ('--', '--file=cfg', '--list'), ('--', '-h'),
                 ('--', '--', '--edit'), ('--end-of-options', '--edit'), ('--file=cfg', '--', '--edit'),
                 ('--end-of-options', '--unset', 'demo.key'), ('--', '--end-of-options', '--unset', 'demo.key'),
                 ('get', '--', '--help'), ('get', '--end-of-options', '-h'), ('list', '--', '-h'),
                 ('edit', '--end-of-options', '-h'), ('get', 'demo.key', '-h')]:
        yield step('config', *args)
        assert cfg.read_bytes() == DATA and not (r.root / 'invoked').exists()
    yield step('config', 'set', '--end-of-options', 'demo.key', '-h')
    yield step('config', '--end-of-options', 'demo.key')
    yield step('config', '--', '--unset', 'demo.key')
    assert b'key' not in cfg.read_bytes()


def setup_errors(r):
    r.write('broken', b'[bad\n')
    original = r.env['GIT_CONFIG_GLOBAL']
    r.env['GIT_CONFIG_GLOBAL'] = 'broken'
    try:
        yield from guarded(r, ('-h', '--help-all', 'get -h', 'edit --help-all', 'edit --file=cfg -h',
                               '--git-completion-helper', 'get --git-completion-helper-all'))
    finally:
        r.env['GIT_CONFIG_GLOBAL'] = original


def editor(r):
    cfg = r.write('cfg', DATA)
    r.env.update(GIT_CONFIG='cfg', GIT_EDITOR='echo editor >>invoked; :')
    for args in [('--', '--edit', '-h'), ('--', '--', '--edit'), ('--end-of-options', '--edit'),
                 ('edit', '--', '-h'), ('edit', '--end-of-options', '-h')]:
        yield step('config', *args)
        assert not (r.root / 'invoked').exists()
    yield step('config', '--', '--edit')
    yield step('config', 'edit', '--end-of-options')
    assert (r.root / 'invoked').read_bytes() == b'editor\neditor\n' and cfg.read_bytes() == DATA


def manual(r):
    r.setup('config', 'help.format', 'web')
    r.setup('config', 'help.htmlpath', 'https://example.invalid/docs')
    r.setup('config', 'help.browser', 'capture')
    r.setup('config', 'browser.capture.cmd', 'echo manual >>invoked; printf "%s\\n"')
    yield step('config', '--help')
    yield step('config', 'get', '--help')
    yield step('config', '--list', '--help')
    assert (r.root / 'invoked').read_bytes() == b'manual\n'


def outside(r):
    r.cwd = r.base
    try:
        yield from guarded(r, ('-h', 'get --help', 'edit --file=cfg -h', '--file=cfg -lh',
                               '--git-completion-helper', 'unset --git-completion-helper-all'))
        assert not (r.base / 'invoked').exists()
    finally:
        r.cwd = r.root


cases = {
    'config.help-complete': lambda r: complete(r, '--git-completion-helper'),
    'config.help-complete-all': lambda r: complete(r, '--git-completion-helper-all'),
    'config.help-top': lambda r: guarded(r, ('-h', '--help-all', '-h demo.key', '-help', '-he', '-hzfcfg',
                                            '--help-all --edit', '--help-all --unknown')),
    'config.help-legacy': lambda r: guarded(r, ('--file=cfg -h', '--list --help', '--edit -h', '--edit --help-all',
                                               '--remove-section -h demo', '--local --global -h', '-fcfg -h --bad')),
    'config.help-short': lambda r: subcommands(r, '-h'),
    'config.help-long': lambda r: subcommands(r, '--help'),
    'config.help-full': lambda r: subcommands(r, '--help-all'),
    'config.help-bundles': lambda r: guarded(r, ('-eh', '-lh', '-zh', '-ehe', '-fcfg -he', 'get -zh', 'list -zzh',
                                                'get -z-h', 'get -z-l', 'get -z--help', 'get -z-', '-e-help')),
    'config.help-priority': lambda r: guarded(r, ('--bad -h', '--type=bad -h', '--file=cfg --get --list -h',
                                                 'get --help=x', 'get --help-all=x', 'list extra -h', 'edit extra --help',
                                                 'edit extra --bad', 'list extra --bad', '--list extra -h',
                                                 '--edit --git-completion-helper', 'get --file=cfg --git-completion-helper-all')),
    'config.help-operands': operands,
    'config.help-separators': separators,
    'config.help-setup-errors': setup_errors,
    'config.help-editor': editor,
    'config.help-manual': manual,
    'config.help-outside': outside,
}
