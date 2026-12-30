"""Configuration after repository setup versus caller-relative file arguments."""
from . import step


def scope(r, name):
    if name == 'system':
        r.env.pop('GIT_CONFIG_NOSYSTEM', None)
    r.env['GIT_CONFIG_' + name.upper()] = 'cfg'
    nested = r.write('sub/cfg', b'[probe]\n value = nested\n')
    get = ('-C', 'sub', 'config', 'get', '--show-origin', '--show-scope')
    option = '--' + name
    yield step(*get, 'probe.value')
    yield step(*get, option, 'probe.value')
    root = r.write('cfg', b'[probe]\n value = root\n')
    yield step(*get, 'probe.value')
    yield step(*get, option, 'probe.value')
    yield step('-C', 'sub', 'config', 'set', option, 'probe.value', 'changed')
    assert b'changed' in root.read_bytes()
    assert nested.read_bytes() == b'[probe]\n value = nested\n'
    nested.unlink()
    yield step(*get, 'probe.value')
    yield step(*get, option, 'probe.value')
    yield step('-C', 'sub', 'config', 'unset', option, 'probe.value')
    assert not nested.exists() and b'changed' not in root.read_bytes()


def includes(r):
    r.env['GIT_CONFIG_GLOBAL'] = './cfg'
    r.write('cfg', b'[probe]\n value = root\n[include]\n path = extra\n')
    r.write('extra', b'[probe]\n value = included\n')
    r.write('sub/cfg', b'[probe]\n value = nested\n[include]\n path = extra\n')
    r.write('sub/extra', b'[probe]\n value = nested-include\n')
    get = ('-C', 'sub', 'config', '--null', '--show-origin', '--show-scope')
    for flags in ((), ('--no-includes',), ('--global',), ('--global', '--includes'),
                  ('--file', 'cfg', '--includes')):
        yield step(*get, *flags, '--get-all', 'probe.value')
    yield step('-C', 'sub', '-c', 'probe.value=last', 'config', '--get-all', 'probe.value')


def conditional(r):
    r.env['GIT_CONFIG_GLOBAL'] = 'cfg'
    r.write('cfg', b'[includeIf "gitdir:./.git"]\n path = extra\n')
    r.write('extra', b'[probe]\n value = root\n')
    r.write('sub/extra', b'[probe]\n value = nested\n')
    for flags in ((), ('--global', '--includes')):
        yield step('-C', 'sub', 'config', *flags, '--get', '--show-origin', 'probe.value')


def protected(r):
    # The state observer runs at the root; only it may rely on directory = .
    r.write('cfg', b'[safe]\n directory = .\n[include]\n path = extra\n')
    r.write('extra', b'[probe]\n value = root\n')
    r.write('sub/cfg', b'[include]\n path = extra\n')
    r.write('sub/extra', b'[safe]\n directory = *\n[probe]\n value = nested\n')
    # The ownership check and the query use different files named extra,
    # but the absolute system configuration and its include are shared.
    system = r.write('system', b'[probe]\n value = system\n[include]\n path = common\n')
    r.write('common', b'[probe]\n value = common\n')
    r.env.pop('GIT_CONFIG_NOSYSTEM', None)
    r.env.update(GIT_CONFIG_SYSTEM=str(system), GIT_CONFIG_GLOBAL='cfg', GIT_TEST_ASSUME_DIFFERENT_OWNER='1')
    yield step('-C', 'sub', 'config', '--get-all', '--show-origin', 'probe.value')
    yield step('-C', 'sub', 'config', '--no-includes', '--get-all', 'probe.value')
    del r.env['GIT_TEST_ASSUME_DIFFERENT_OWNER']


def caller_file(r):
    r.env['GIT_CONFIG_GLOBAL'] = 'cfg'
    root = r.write('cfg', b'[probe]\n value = root\n')
    nested = r.write('sub/cfg', b'[probe]\n value = nested\n')
    yield step('-C', 'sub', 'config', '--file', 'cfg', 'probe.value', 'file')
    assert b'file' in nested.read_bytes() and b'root' in root.read_bytes()
    yield step('-C', 'sub', 'config', '--file', 'cfg', '--show-origin', 'probe.value')
    r.env['GIT_CONFIG'] = 'cfg'
    yield step('-C', 'sub', 'config', '--show-origin', 'probe.value')
    yield step('-C', 'sub', 'config', 'probe.value', 'environment')
    assert b'environment' in nested.read_bytes() and b'root' in root.read_bytes()
    del r.env['GIT_CONFIG']
    yield step('-C', 'sub', 'config', '--show-origin', 'probe.value')


def precedence(r):
    r.write('system', b'[probe]\n value = system\n')
    r.write('cfg', b'[probe]\n value = global\n')
    r.write('sub/cfg', b'[probe]\n value = nested\n')
    r.setup('config', 'probe.value', 'local')
    r.env.pop('GIT_CONFIG_NOSYSTEM', None)
    r.env.update(GIT_CONFIG_GLOBAL='cfg', GIT_CONFIG_SYSTEM='missing/../system')
    for flags in ((), ('--no-includes',), ('--local',)):
        yield step('-C', 'sub', '-c', 'probe.value=command', 'config', 'get', *flags,
                   '--show-scope', '--show-origin', '--all', 'probe.value')


def worktree(r):
    r.env['GIT_CONFIG_GLOBAL'] = 'cfg'
    r.write('cfg', b'[probe]\n value = root\n')
    r.write('sub/cfg', b'[probe]\n value = nested\n')
    for flags in ((), ('--work-tree=..',)):
        yield step('-C', 'sub', '--git-dir=../.git', *flags, 'config', '--show-origin', 'probe.value')
    yield step('-C', 'sub', '-C', '..', '-C', 'sub', 'config', '--show-origin', 'probe.value')


def creation(r):
    (r.root / 'sub').mkdir()
    r.env['GIT_CONFIG_GLOBAL'] = 'new'
    yield step('-C', 'sub', 'config', '--global', 'probe.value', 'created')
    assert not (r.root / 'sub/new').exists()
    assert b'created' in (r.root / 'new').read_bytes()
    yield step('-C', 'sub', 'config', '--global', '--show-origin', 'probe.value')
    yield step('-C', 'sub', 'config', '--global', '--unset', 'probe.value')


def command_config(r):
    r.env['GIT_CONFIG_GLOBAL'] = 'cfg'
    r.write('cfg', b'[core]\n abbrev = 10\n')
    r.write('sub/cfg', b'[core]\n abbrev = 13\n')
    r.setup('add', 'cfg')
    r.setup('commit', '-qm', 'initial')
    yield step('-C', 'sub', 'rev-parse', '--short', 'HEAD')
    yield step('-C', 'sub', '-c', 'core.abbrev=11', 'rev-parse', '--short', 'HEAD')


cases = {
    'config.relative-global': lambda r: scope(r, 'global'),
    'config.relative-system': lambda r: scope(r, 'system'),
    'config.relative-includes': includes,
    'config.relative-conditional': conditional,
    'config.relative-protected': protected,
    'config.relative-file': caller_file,
    'config.relative-precedence': precedence,
    'config.relative-worktree': worktree,
    'config.relative-creation': creation,
    'config.relative-command': command_config,
}
