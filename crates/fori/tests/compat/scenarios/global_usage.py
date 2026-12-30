"""Global usage, option consumption and early exits before command dispatch."""
import os

from . import step


def overview(r, outside=False):
    if outside:
        r.cwd = r.base
    try:
        yield step('-h')
        yield step('--help')
        yield step('help')
        yield step('-P')
        yield step('-c', 'demo.key=value')
        yield step('--no-advice', '--no-lazy-fetch')
    finally:
        r.cwd = r.root


def missing(r, *flags):
    for flag in flags:
        yield step(flag)
        yield step('--no-advice', '-c', 'demo.key=value', flag)


def stopped(r, *flags):
    r.write('file', b'keep\n')
    r.write('.gitattributes', b'file filter=record\n')
    r.setup('config', 'filter.record.clean', 'touch invoked; cat')
    before = (r.root / '.git/config').read_bytes()
    for flag in flags:
        yield step(flag, 'add', 'file')
        yield step('-c', 'demo.key=value', flag, 'config', 'demo.ran', 'yes')
        assert (r.root / '.git/config').read_bytes() == before
        assert not (r.root / 'invoked').exists() and not (r.root / '.git/index').exists()


def directories(r):
    r.write('sub/file', b'keep\n')
    for name in ('missing', 'file', 'file/', 'file/child', os.fsdecode(b'raw-\xff')):
        yield step('-C', 'sub', '-C', name, 'add', 'file')
        assert not (r.root / '.git/index').exists()
    yield step('-C', '', '-C', 'sub', 'rev-parse', '--show-prefix')
    yield step('-C', 'sub', '-C', '..', '-h')


def operands(r):
    for name in ('--no-advice', '--help', '--attr-source'):
        r.write(name + '/file', b'keep\n')
        yield step('-C', name, 'rev-parse', '--show-prefix')
        yield step('add', '--', name + '/file')
        assert r.setup('show', ':' + name + '/file') == b'keep\n'
    yield step('ls-files', '-s')


def source(r, case):
    r.write('file', b'body\n')
    r.write('.gitattributes', b'file demo=old\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.write('.gitattributes', b'file demo=new\n')
    r.setup('commit', '-qam', 'second')
    r.write('.gitattributes', b'file demo=live\n')
    args = ['check-attr', 'demo', '--', 'file']
    yield step(*args)
    if case == 'ordered':
        yield step('--attr-source=HEAD', '--attr-source', 'HEAD^', *args)
        yield step('--attr-source', 'HEAD^', '--attr-source=HEAD', *args)
        yield step('--attr-source', 'HEAD', '--attr-source', 'HEAD^', *args)
        yield step('--attr-source=HEAD', '--attr-source=HEAD^', *args)
        yield step('--attr-source=HEAD', '--attr-source', 'missing', *args)
        yield step('--attr-source', 'HEAD', '--attr-source', 'missing', *args)
    elif case == 'invalid':
        for value in ('missing', '-h', '--no-advice'):
            yield step('--attr-source', value, *args)
    elif case == 'environment':
        r.env['GIT_ATTR_SOURCE'] = 'HEAD'
        try:
            yield step('--attr-source', 'HEAD^', *args)
            yield step(*args)
        finally:
            del r.env['GIT_ATTR_SOURCE']
    else:
        yield step('--attr-source', 'HEAD^', '--config-env=demo.x=GIT_ATTR_SOURCE', *args)
        yield step('--attr-source', 'HEAD', 'check-attr', '-z', '--stdin', 'demo', data=b'file\0')
    yield step(*args)
    assert (r.root / '.gitattributes').read_bytes() == b'file demo=live\n'


def each(r, case):
    r.setup('config', 'batch.paths', '.')
    flags = ['for-each-repo', '--config=batch.paths']
    if case == 'empty':
        yield step(*flags)
        yield step(*flags, '--')
        yield step(*flags, '--end-of-options')
    elif case == 'keep':
        r.setup('config', '--add', 'batch.paths', '.')
        yield step(*flags, '--keep-going', '--')
        yield step(*flags, '--no-keep-going', '--')
    else:
        for separator in ('--', '--end-of-options'):
            yield step(*flags, separator, '-h')
            yield step(*flags, separator, '--help')
        yield step(*flags, '-h')


cases = {
    'tools.global-overview': overview,
    'tools.global-outside': lambda r: overview(r, True),
    'tools.global-missing-config': lambda r: missing(r, '-c', '--config-env'),
    'tools.global-missing-directory': lambda r: missing(r, '-C', '--git-dir', '--work-tree'),
    'tools.global-missing-other': lambda r: missing(r, '--attr-source', '--namespace', '--shallow-file'),
    'tools.global-unknown': lambda r: stopped(r, '--unknown', '--trace', '--no-adv'),
    'tools.global-short': lambda r: stopped(r, '-x', '-', '--'),
    'tools.global-directories': directories,
    'tools.global-operands': operands,
    'tools.global-source': lambda r: source(r, 'source'),
    'tools.global-source-ordered': lambda r: source(r, 'ordered'),
    'tools.global-source-invalid': lambda r: source(r, 'invalid'),
    'tools.global-source-environment': lambda r: source(r, 'environment'),
    'tools.global-each-empty': lambda r: each(r, 'empty'),
    'tools.global-each-keep': lambda r: each(r, 'keep'),
    'tools.global-each-help': lambda r: each(r, 'help'),
}
