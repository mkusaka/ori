"""Read-only help modes, parse boundaries and shell completion records."""
import os

from . import step


def queries(r, *options):
    for args in options:
        yield step('help', *args.split())


def standalone(r):
    r.cwd = r.base
    try:
        yield from queries(r, '-h', '--help-all', '--guides', '--user-interfaces', '--developer-interfaces')
        yield step('-c', 'alias.only=version', 'help', '--aliases-for-completion')
    finally:
        r.cwd = r.root


def strict(r):
    r.env['GIT_TEST_DISALLOW_ABBREVIATED_OPTIONS'] = '1'
    try:
        yield from queries(r, '--gu', '--conf', '--aliases-f', '--guides', '--config', '--aliases')
    finally:
        del r.env['GIT_TEST_DISALLOW_ABBREVIATED_OPTIONS']


def protected(r):
    r.setup('config', 'help.browser', 'capture')
    r.setup('config', 'help.htmlpath', 'https://example.invalid/docs')
    r.setup('config', 'browser.capture.cmd', ': >invoked')
    r.setup('config', 'help.format', 'web')
    lock = r.write('.git/config.lock', b'peer')
    identity = lock.stat().st_ino
    config = (r.root / '.git/config').read_bytes()
    yield from queries(r, '--web --guides status', 'status --user-interfaces', '--guides --web',
                       '-wg --no-web', '--guides -- status', '--aliases-for-completion --web', '-g -h')
    assert lock.stat().st_ino == identity and lock.read_bytes() == b'peer'
    assert (r.root / '.git/config').read_bytes() == config and not (r.root / 'invoked').exists()
    lock.unlink()


def aliases(r, case):
    option = '--aliases-for-completion'
    r.setup('config', 'alias.zz', '!: >invoked')
    r.setup('config', 'alias.Mixed.command', 'log --oneline')
    r.setup('config', '--add', 'alias.zz', 'second\nline')
    r.setup('config', 'alias.empty', '')
    if case == 'order':
        yield step('help', option)
        yield step('-c', 'alias.zz=last', 'help', option, option)
        yield step('--list-cmds=alias')
    elif case == 'bytes':
        yield step('-c', os.fsdecode(b'alias.X\xff.command=raw\xfe'), 'help', option)
        yield step('-c', 'alias.nested.key=one\ntwo', 'help', '--aliases-f')
    elif case == 'sources':
        r.write('sub/file', b'keep\n')
        r.write('included', b'[alias]\n included = status\n')
        r.setup('config', 'include.path', '../included')
        r.env.update(GIT_CONFIG_COUNT='1', GIT_CONFIG_KEY_0='alias.numbered', GIT_CONFIG_VALUE_0='log',
                     GIT_CONFIG_PARAMETERS="'alias.param'='status'", SAMPLE='!touch invoked')
        yield step('-C', 'sub', '--config-env=alias.env=SAMPLE', 'help', option)
        yield step('-C', 'sub', '--git-dir=../.git', 'help', option)
    elif case == 'bare':
        yield step('-c', 'alias.missing', 'help', option)
        yield step('-c', 'alias.missing', 'help', '-g')
    else:
        path = r.root / '.git/config'
        original = path.read_bytes()
        broken = original + b'[alias]\n missing\n'
        path.write_bytes(broken)
        yield step('help', option)
        yield step('help', '--config-sections-for-completion')
        assert path.read_bytes() == broken
        path.write_bytes(original)
    assert not (r.root / 'invoked').exists()


cases = {
    'tools.catalog-guides': lambda r: queries(r, '-g', '--guides', '-g --guides', '--exclude-guides -g'),
    'tools.catalog-interfaces': lambda r: queries(r, '--user-interfaces', '--developer-interfaces'),
    'tools.catalog-config': lambda r: queries(r, '-c', '--config', '--config-for-completion',
                                               '--config-sections-for-completion'),
    'tools.catalog-usage': lambda r: queries(r, '-h', '--help-all', '-g -h', '-g --help', '-g --help-all'),
    'tools.catalog-cluster': lambda r: queries(r, '-vg', '-gv', '-vgh', '-gg', '-gc', '-cg', '-vvc'),
    'tools.catalog-abbrev': lambda r: queries(r, '--gu', '--user', '--dev', '--config-s', '--config-f'),
    'tools.catalog-ambiguous': lambda r: queries(r, '--al', '--alias', '--conf', '--no-ex'),
    'tools.catalog-invalid': lambda r: queries(r, '-x', '--unknown', '-guides', '--user-interfaces=x'),
    'tools.catalog-values': lambda r: queries(r, '--gu=x', '--no-verbose=x', '--no-aliases=x', '--config=x'),
    'tools.catalog-completion': lambda r: queries(r, '--git-completion-helper', '--git-completion-helper-all',
                                                   '--git-completion-helper -g', '-g --git-completion-helper-all'),
    'tools.catalog-negative': lambda r: queries(r, '--no-guides', '--no-config', '--no-verbose -g', '-g --no-v'),
    'tools.catalog-exclusive': lambda r: queries(r, '-g --guides -c', '--guides -c', '--gu --config',
                                                  '--user-interfaces --developer-interfaces', '-a -g'),
    'tools.catalog-format': lambda r: queries(r, '-g --web', '-c -m', '--info --user-interfaces',
                                               '-g --web --no-man', '--no-web -g'),
    'tools.catalog-modifiers': lambda r: queries(r, '--aliases', '--no-aliases -g', '--external-commands',
                                                  '--no-external-commands --user-interfaces'),
    'tools.catalog-operands': lambda r: queries(r, '-g topic', 'add -c', '--user-interfaces add', '-g -- -c',
                                                 '-g --end-of-options --config', '--guides --'),
    'tools.catalog-strict': strict,
    'tools.catalog-outside': standalone,
    'tools.catalog-protected': protected,
    'tools.catalog-empty': lambda r: queries(r, '--aliases-for-completion', '--aliases-for-completion -c'),
    'tools.catalog-alias-order': lambda r: aliases(r, 'order'),
    'tools.catalog-alias-bytes': lambda r: aliases(r, 'bytes'),
    'tools.catalog-alias-sources': lambda r: aliases(r, 'sources'),
    'tools.catalog-alias-bare': lambda r: aliases(r, 'bare'),
    'tools.catalog-alias-file': lambda r: aliases(r, 'file'),
}
