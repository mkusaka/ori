"""Global switches affect builtins and their children, not operands or alias bodies."""
from . import step


def setup(r):
    r.write('.gitignore', b'ignored\n')
    r.write('tracked', b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.write('tracked', b'dirty\n')
    r.write('ignored', b'untouched\n')


def hints(r, case):
    setup(r)
    flags = []
    if case == 'off':
        r.env['GIT_ADVICE'] = 'false'
    elif case == 'invalid':
        r.env['GIT_ADVICE'] = 'invalid'
    elif case == 'option':
        flags = ['--no-advice']
    elif case == 'repeat':
        r.env['GIT_ADVICE'] = 'invalid'
        flags = ['--no-advice', '-C', '.', '--no-advice']
    else:
        for key in ('addEmptyPathspec', 'addIgnoredFile', 'statusHints', 'rmHints'):
            flags += ['-c', 'advice.' + key + '=' + case]
    yield step(*flags, 'add')
    yield step(*flags, 'stage', 'ignored')
    yield step(*flags, 'rm', 'tracked')
    yield step(*flags, 'status')
    yield step(*flags, 'status', '--short')
    assert (r.root / 'tracked').read_bytes() == b'dirty\n'
    assert (r.root / 'ignored').read_bytes() == b'untouched\n'
    assert r.setup('show', ':tracked') == b'base\n'
    assert not r.setup('ls-files', 'ignored')


def malformed(r, command):
    setup(r)
    index = r.root / '.git/index'
    before = index.read_bytes()
    for key in ('addIgnoredFile', 'rmHints', 'statusHints'):
        yield step('--no-advice', '-c', 'advice.' + key + '=bad', '-c', 'advice.' + key + '=true', *command)
        assert index.read_bytes() == before and not (r.root / '.git/index.lock').exists()
        assert (r.root / 'tracked').read_bytes() == b'dirty\n'
    yield step('-c', 'advice.unknownSetting=bad', '--no-advice', 'add')


def embedded(r, case):
    r.setup('init', '-q', '--object-format=' + r.algo, 'inner')
    r.write('inner/file', b'child\n')
    r.setup('-C', 'inner', 'add', '.')
    r.setup('-C', 'inner', 'commit', '-qm', 'child')
    flags = ['--no-advice'] if case == 'option' else ['-c', 'advice.addEmbeddedRepo=' + case]
    yield step(*flags, 'add', 'inner')
    assert r.setup('ls-files', '-s', 'inner').startswith(b'160000 ')
    assert (r.root / 'inner/file').read_bytes() == b'child\n'
    yield step('ls-files', '-s')


def children(r, case):
    r.env.update(GIT_ADVICE='1', GIT_NO_LAZY_FETCH='0', GIT_OPTIONAL_LOCKS='1')
    flags = ['--no-advice', '--no-lazy-fetch', '--no-optional-locks']
    script = 'printf "%s %s %s\\n" "$GIT_ADVICE" "$GIT_NO_LAZY_FETCH" "$GIT_OPTIONAL_LOCKS"'
    if case == 'alias':
        r.setup('config', 'alias.showflags', '!' + script)
        yield step('showflags')
        yield step(*flags, 'showflags')
        yield step(*reversed(flags), 'showflags')
        yield step('showflags')
    elif case == 'helper':
        r.write('bin/git-showflags', ('#!/bin/sh\n' + script + '\n').encode()).chmod(0o755)
        yield step('--exec-path=bin', *flags, 'showflags')
    elif case == 'editor':
        setup(r)
        r.write('editor', ('#!/bin/sh\n' + script + ' >flags\n').encode()).chmod(0o755)
        r.env['GIT_EDITOR'] = './editor'
        yield step(*flags, 'add', '-e', 'tracked')
        assert (r.root / 'flags').read_bytes() == b'0 1 0\n'
        assert r.setup('show', ':tracked') == b'dirty\n'
    elif case == 'filter':
        r.write('.gitattributes', b'file filter=record\n')
        r.setup('config', 'filter.record.clean', script + ' >flags; cat')
        r.write('file', b'contents\n')
        yield step(*flags, 'add', 'file')
        assert (r.root / 'flags').read_bytes() == b'0 1 0\n'
        assert r.setup('show', ':file') == b'contents\n'


def parameters(r):
    r.env.update(GIT_ADVICE='1', GIT_NO_LAZY_FETCH='0', SAMPLE='retained')
    yield step('--no-advice', '--config-env', 'demo.one=GIT_ADVICE', 'config', 'demo.one')
    yield step('--no-lazy-fetch', '--config-env=demo.two=GIT_NO_LAZY_FETCH', 'config', 'demo.two')
    yield step('--config-env=demo.x=SAMPLE', '--no-advice', '-c', 'demo.x=last', 'config', '--get-all', 'demo.x')
    yield step('-c', 'demo.x=--no-advice', 'config', '--get', 'demo.x')
    yield step('config', 'set', 'demo.x', '--no-lazy-fetch')
    yield step('config', 'get', 'demo.x')


def aliases(r):
    setup(r)
    for flag in ('--no-advice', '--no-lazy-fetch', '--no-optional-locks'):
        yield step('-c', 'alias.choose=' + flag + ' add tracked', 'choose')
        assert r.setup('show', ':tracked') == b'base\n'
    yield step('--no-advice', '-c', 'alias.choose=add', 'choose')
    yield step('--no-advice', '-c', 'alias.choose=status', 'choose')


def operands(r):
    for name in ('--no-advice', '--no-lazy-fetch'):
        r.write(name, b'file\n')
        yield step('add', '--', name)
        assert r.setup('show', ':' + name) == b'file\n'
    yield step('ls-files', '-s')


def verify(r, name):
    r.env['GIT_DIR'] = 'missing'
    for option in ('-h', '--help-all'):
        yield step(name, option)
        yield step('--no-advice', name, option)
    del r.env['GIT_DIR']


cases = {
    'ordinary.global-advice-switch': lambda r: hints(r, 'option'),
    'ordinary.global-advice-off': lambda r: hints(r, 'off'),
    'ordinary.global-advice-repeat': lambda r: hints(r, 'repeat'),
    'ordinary.global-advice-invalid': lambda r: hints(r, 'invalid'),
    'ordinary.global-advice-explicit': lambda r: hints(r, 'true'),
    'ordinary.global-advice-disabled': lambda r: hints(r, 'false'),
    'ordinary.global-advice-add-invalid': lambda r: malformed(r, ['add', 'tracked']),
    'ordinary.global-advice-rm-invalid': lambda r: malformed(r, ['rm', '-f', 'tracked']),
    'ordinary.global-advice-mv-invalid': lambda r: malformed(r, ['mv', 'tracked', 'other']),
    'ordinary.global-advice-embedded': lambda r: embedded(r, 'option'),
    'ordinary.global-advice-embedded-true': lambda r: embedded(r, 'true'),
    'ordinary.global-advice-embedded-false': lambda r: embedded(r, 'false'),
    'ordinary.global-advice-alias': lambda r: children(r, 'alias'),
    'ordinary.global-advice-helper': lambda r: children(r, 'helper'),
    'ordinary.global-advice-editor': lambda r: children(r, 'editor'),
    'ordinary.global-advice-filter': lambda r: children(r, 'filter'),
    'ordinary.global-advice-parameters': parameters,
    'ordinary.global-advice-aliases': aliases,
    'ordinary.global-advice-operands': operands,
    'ordinary.global-advice-verify-tag': lambda r: verify(r, 'verify-tag'),
    'ordinary.global-advice-verify-commit': lambda r: verify(r, 'verify-commit'),
}
