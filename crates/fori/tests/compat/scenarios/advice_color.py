"""Advice colours belong to stderr, not the main diagnostic or the pager."""
import os

from state import index
from . import step


def hints(r, settings, *, disabled=False, pager=False):
    r.write('.gitignore', b'ignored\n')
    r.write('ignored', b'keep\n')
    if pager:
        r.env.update(GIT_PAGER_IN_USE='true', TERM='xterm')
    flags = ['--no-advice'] if disabled else []
    for value in settings:
        flags.extend(('-c', 'color.' + value))
    yield step(*flags, 'add')
    yield step(*flags, 'stage', 'ignored')
    yield step(*flags, '-c', 'advice.addEmptyPathspec=true', 'add')
    yield step(*flags, '-c', 'advice.addIgnoredFile=false', 'add', 'ignored')
    assert (r.root / 'ignored').read_bytes() == b'keep\n'
    assert not r.setup('ls-files')


def embedded(r, name, explicit=False):
    r.setup('init', '-q', '--object-format=' + r.algo, name)
    r.write(name + '/file', b'child\n')
    r.setup('-C', name, 'add', '.')
    r.setup('-C', name, 'commit', '-qm', 'child')
    if explicit:
        r.setup('config', 'advice.addEmbeddedRepo', 'true')
    yield step('-c', 'color.advice=always', '-c', 'color.advice.hint=bold cyan',
               '-c', 'color.advice.reset=reset red', 'add', name)
    assert r.setup('ls-files', '-s', name).startswith(b'160000 ')
    assert (r.root / name / 'file').read_bytes() == b'child\n'
    yield step('ls-files', '-s')


def rejected(r, setting, local=False):
    r.write('file', b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.write('file', b'dirty\n')
    r.write('.gitattributes', b'file filter=record\n')
    r.setup('config', 'filter.record.clean', 'touch invoked; cat')
    flags = ['--no-advice']
    config = r.root / '.git/config'
    original = config.read_bytes()
    if local:
        r.setup('config', *setting.split('=', 1))
    else:
        flags.extend(('-c', setting))
    configured = config.read_bytes()
    index = r.root / '.git/index'
    before = index.read_bytes()
    commands = [('add', 'file'), ('stage', 'file'), ('status', '--short')]
    if setting != 'color.ui=bad':
        commands.extend([('rm', '-f', 'file'), ('mv', 'file', 'dest')])
    for command in commands:
        yield step(*flags, *command)
        assert index.read_bytes() == before and not (r.root / '.git/index.lock').exists()
        assert (r.root / 'file').read_bytes() == b'dirty\n' and not (r.root / 'dest').exists()
        assert not (r.root / 'invoked').exists()
        assert config.read_bytes() == configured
    if local:
        # fsck reads advice colors too. Restore the valid fixture after checking every refusal.
        config.write_bytes(original)


def default_config(r):
    r.write('file', b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    yield step('-c', 'color.ui=bad', 'mv', 'file', 'dest')
    assert (r.root / 'dest').read_bytes() == b'base\n'
    cached = index((r.root / '.git/index').read_bytes(), r.root, r.algo)
    assert cached[0]['path'] == b'dest' and cached[0]['stat'][:2] == ('match', 'match'), cached[0]
    yield step('-c', 'color.ui=bad', 'rm', '-f', 'dest')
    assert not (r.root / 'dest').exists() and not r.setup('ls-files')


def sparse(r, case):
    for path in ('inside/a', 'inside/dir/file', 'outside/b'):
        os.utime(r.write(path, b'original\n'), (1600000000,) * 2)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('sparse-checkout', 'set', '--cone', '--no-sparse-index', 'inside')
    flags = ['-c', 'color.advice=always', '-c', 'color.advice.hint=bold yellow']
    if case.startswith('refuse'):
        if case == 'refuse-default':
            flags = []
        elif case == 'refuse-ui':
            flags = ['-c', 'color.ui=always']
        elif case == 'refuse-disabled':
            flags.append('--no-advice')
        elif case == 'refuse-explicit':
            flags.extend(('-c', 'advice.updateSparsePath=true'))
        yield step(*flags, 'mv', 'inside/a', 'outside')
        yield step(*flags, 'rm', 'outside/b')
        assert (r.root / 'inside/a').read_bytes() == b'original\n'
        assert r.setup('show', ':outside/b') == b'original\n'
    elif case == 'add':
        yield step(*flags, 'add', 'outside/b')
        yield step(*flags, '-c', 'advice.updateSparsePath=true', 'add', 'outside/b')
        assert not (r.root / 'outside/b').exists()
    else:
        name = 'dir' if case == 'dir' else 'a'
        leaf = 'dir/file' if case == 'dir' else 'a'
        r.write('inside/' + leaf, b'changed\n')
        if case == 'explicit':
            flags.extend(('-c', 'advice.updateSparsePath=true'))
        if case == 'disabled':
            flags.append('--no-advice')
        if case == 'ui':
            flags = ['-c', 'color.ui=always']
        yield step(*flags, 'mv', '--sparse', 'inside/' + name, 'outside')
        assert (r.root / 'outside' / leaf).read_bytes() == b'changed\n'
        assert r.setup('show', ':outside/' + leaf) == b'original\n'
    yield step('ls-files', '-t')


cases = {
    'ordinary.advice-color-ui': lambda r: hints(r, ['ui=always']),
    'ordinary.advice-color-group': lambda r: hints(r, ['ui=never', 'advice=always']),
    'ordinary.advice-color-never': lambda r: hints(r, ['ui=always', 'advice=never']),
    'ordinary.advice-color-auto': lambda r: hints(r, ['advice=auto'], pager=True),
    'ordinary.advice-color-bool': lambda r: hints(r, ['advice=true'], pager=True),
    'ordinary.advice-color-custom': lambda r: hints(r, ['advice=always', 'advice.hint=bold blue', 'advice.reset=green']),
    'ordinary.advice-color-empty': lambda r: hints(r, ['advice=always', 'advice.hint=', 'advice.reset=normal']),
    'ordinary.advice-color-last': lambda r: hints(r, ['ui=always', 'advice.hint=yellow', 'advice.hint=red ul']),
    'ordinary.advice-color-unknown': lambda r: hints(r, ['advice=always', 'advice.other=invalid']),
    'ordinary.advice-color-disabled': lambda r: hints(r, ['ui=always'], disabled=True),
    'ordinary.advice-color-embedded': lambda r: embedded(r, 'child'),
    'ordinary.advice-color-embedded-explicit': lambda r: embedded(r, 'two words', True),
    'ordinary.advice-color-bad-group': lambda r: rejected(r, 'color.advice=bad'),
    'ordinary.advice-color-bad-ui': lambda r: rejected(r, 'color.ui=bad'),
    'ordinary.advice-color-bad-hint': lambda r: rejected(r, 'color.advice.hint=bogus'),
    'ordinary.advice-color-bad-reset': lambda r: rejected(r, 'color.advice.reset=bogus'),
    'ordinary.advice-color-bare': lambda r: rejected(r, 'color.advice.hint'),
    'ordinary.advice-color-bad-file': lambda r: rejected(r, 'color.advice.hint=bogus', True),
    'ordinary.advice-color-default-config': default_config,
    'ordinary.advice-color-refuse-default': lambda r: sparse(r, 'refuse-default'),
    'ordinary.advice-color-refuse-ui': lambda r: sparse(r, 'refuse-ui'),
    'ordinary.advice-color-refuse-forced': lambda r: sparse(r, 'refuse-forced'),
    'ordinary.advice-color-refuse-explicit': lambda r: sparse(r, 'refuse-explicit'),
    'ordinary.advice-color-refuse-disabled': lambda r: sparse(r, 'refuse-disabled'),
    'ordinary.advice-color-sparse-ui': lambda r: sparse(r, 'ui'),
    'ordinary.advice-color-sparse-add': lambda r: sparse(r, 'add'),
    'ordinary.advice-color-sparse-file': lambda r: sparse(r, 'file'),
    'ordinary.advice-color-sparse-dir': lambda r: sparse(r, 'dir'),
    'ordinary.advice-color-sparse-explicit': lambda r: sparse(r, 'explicit'),
    'ordinary.advice-color-sparse-disabled': lambda r: sparse(r, 'disabled'),
}
