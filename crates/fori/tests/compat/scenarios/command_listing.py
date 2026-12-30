"""Completion selectors accumulate names in order without dispatching them."""
import os

from . import step


def selectors(r, *specs):
    for spec in specs:
        yield step('--list-cmds=' + spec)


def aliases(r, case):
    r.setup('config', 'alias.zz', '!touch invoked')
    r.setup('config', 'alias.aa', 'version')
    r.setup('config', '--add', 'alias.zz', 'status')
    r.setup('config', 'alias.Team.command', 'add')
    r.setup('config', 'alias.Team.two', 'commit')
    r.setup('config', 'alias.hidden--helper', '!touch invoked')
    r.write('bin/git-zz', b'#!/bin/sh\ntouch invoked\n').chmod(0o755)
    r.env['PATH'] = str(r.root / 'bin') + ':' + r.env['PATH']
    if case == 'paths':
        r.write('sub/file', b'keep\n')
        r.write('extra', b'[alias]\n included = status\n')
        r.setup('config', 'include.path', '../extra')
    before = (r.root / '.git/config').read_bytes()
    if case == 'order':
        yield from selectors(r, 'alias', 'alias,alias', 'alias,config', 'alias,nohelpers', 'nohelpers,alias')
    elif case == 'scope':
        r.env.update(GIT_CONFIG_COUNT='1', GIT_CONFIG_KEY_0='alias.numbered', GIT_CONFIG_VALUE_0='log',
                     GIT_CONFIG_PARAMETERS="'alias.param'='version'", SAMPLE='!touch invoked')
        yield step('-c', 'alias.Case.command=status', '--config-env=alias.env=SAMPLE', '--list-cmds=alias')
        yield step('-c', 'alias..empty=log', '-c', 'alias..nested.key=log', '-c', 'alias.aa=status',
                   '--list-cmds=alias,nohelpers')
    elif case == 'bytes':
        raw = os.fsdecode(b'alias.Raw-\xff.command=version')
        yield step('-c', raw, '--list-cmds=alias')
        yield step('-c', raw, '-c', 'completion.commands=-aa', '--list-cmds=alias,config')
    elif case == 'paths':
        yield step('-C', 'sub', '--list-cmds=alias')
        yield step('-C', 'sub', '--git-dir=../.git', '--list-cmds=alias,nohelpers')
    else:
        yield step('--list-cmds=alias', 'zz')
        yield step('--list-cmds=alias,missing', 'zz')
        yield step('--list-cmds=alias,list-unknown,config', 'zz')
    assert (r.root / '.git/config').read_bytes() == before
    assert not (r.root / 'invoked').exists()


def configured(r, value):
    r.setup('config', 'alias.zz', 'version')
    r.setup('config', 'alias.aa', 'status')
    r.setup('config', '--add', 'alias.zz', 'diff')
    r.setup('config', 'completion.commands', value)
    yield from selectors(r, 'config', 'alias,config', 'config,alias', 'list-init,alias,config,deprecated',
                         'alias,config,alias,config', 'list-mainporcelain,list-complete,config')
    yield step('-c', 'completion.commands=-clone extra', '--list-cmds=list-init,config')


def invalid(r, key, local):
    config = r.root / '.git/config'
    original = config.read_bytes()
    flags = ['-c', key]
    if local:
        section, field = key.split('.')
        config.write_bytes(original + f'\n[{section}]\n  {field}\n'.encode())
        flags = []
    before = config.read_bytes()
    for spec in ('alias', 'config', 'deprecated,alias,config'):
        yield step(*flags, '--list-cmds=' + spec)
        assert config.read_bytes() == before
    if local:
        config.write_bytes(original)


def helpers(r, case):
    r.setup('config', 'alias.custom', '!: >invoked')
    r.setup('config', 'completion.commands', '-clone extra')
    for name in ('bin/git-local', 'bin/git-internal--tool', 'other/git-local', 'other/git-status',
                 'other/git-custom', 'other/git-extra.exe', 'other/git-nested--tool', 'more/git-custom',
                 'more/git-more', 'other/not-a-command', 'sub/bin/git-wrong', 'sub/other/git-wrong'):
        r.write(name, b'#!/bin/sh\n: >invoked\n').chmod(0o755)
    r.write('other/git-plain', b'not executable\n')
    r.write('other/git-group', b'not owner executable\n').chmod(0o654)
    (r.root / 'other/git-directory').mkdir()
    (r.root / 'other/git-link').symlink_to('git-custom')
    (r.root / 'other/git-broken').symlink_to('missing')
    old = r.env['PATH']
    r.env['PATH'] = 'other:bin:missing:more:other'
    r.env['GIT_EXEC_PATH'] = 'bin'
    try:
        if case == 'path':
            yield from selectors(r, 'main', 'others', 'main,others,alias,nohelpers', 'others,others,nohelpers')
        elif case == 'explicit':
            yield step('--exec-path=other', '--list-cmds=main')
            yield step('--exec-path=other', '--list-cmds=others')
            yield step('--exec-path=missing', '--list-cmds=main,others,nohelpers')
        elif case == 'cwd':
            yield step('-C', 'sub', '--exec-path=bin', '--list-cmds=main')
            yield step('-C', 'sub', '--list-cmds=others')
        else:
            spec = 'list-mainporcelain,others,nohelpers,alias,list-complete,config'
            yield from selectors(r, spec, 'builtins,' + spec, 'main,nohelpers,alias,list-guide')
    finally:
        r.env['PATH'] = old
        del r.env['GIT_EXEC_PATH']
    assert not (r.root / 'invoked').exists() and not (r.root / 'sub/invoked').exists()


def standalone(r):
    r.cwd = r.base
    try:
        yield step('-c', 'alias.only=version', '--list-cmds=alias')
        yield step('-c', 'completion.commands=-init extra', '--list-cmds=list-init,config')
        yield step('--list-cmds=list-history,deprecated')
    finally:
        r.cwd = r.root


cases = {
    'tools.list-builtin': lambda r: selectors(r, 'builtins', 'parseopt', 'deprecated', 'builtins,'),
    'tools.list-helpers': lambda r: selectors(r, 'builtins,nohelpers', 'nohelpers,builtins', 'builtins,nohelpers,nohelpers'),
    'tools.list-repeat': lambda r: selectors(r, 'deprecated,deprecated', 'builtins,deprecated', 'list-info,list-info'),
    'tools.list-porcelain': lambda r: selectors(r, 'list-mainporcelain', 'list-ancillarymanipulators',
                                                'list-ancillaryinterrogators', 'list-foreignscminterface'),
    'tools.list-plumbing': lambda r: selectors(r, 'list-plumbingmanipulators', 'list-plumbinginterrogators',
                                              'list-synchingrepositories', 'list-synchelpers', 'list-purehelpers'),
    'tools.list-topics': lambda r: selectors(r, 'list-guide', 'list-userinterfaces', 'list-developerinterfaces'),
    'tools.list-groups': lambda r: selectors(r, 'list-init', 'list-worktree', 'list-info', 'list-history', 'list-remote'),
    'tools.list-complete': lambda r: selectors(r, 'list-complete', 'list-mainporcelain,list-complete,config'),
    'tools.list-empty': lambda r: selectors(r, '', 'nohelpers', 'alias', 'config', 'alias,config,nohelpers'),
    'tools.list-error': lambda r: selectors(r, ',', 'list-', 'bad,alias', 'list-missing,alias', 'builtins,,alias',
                                           'builtins,parseopt', 'list-info,unknown', 'deprecated,list-unknown,config'),
    'tools.list-alias': lambda r: aliases(r, 'order'),
    'tools.list-scope': lambda r: aliases(r, 'scope'),
    'tools.list-bytes': lambda r: aliases(r, 'bytes'),
    'tools.list-paths': lambda r: aliases(r, 'paths'),
    'tools.list-stop': lambda r: aliases(r, 'stop'),
    'tools.list-config': lambda r: configured(r, 'middle -aa -clone new new -absent'),
    'tools.list-config-empty': lambda r: configured(r, ''),
    'tools.list-config-spaces': lambda r: configured(r, ' lead  tab\tword  trail '),
    'tools.list-config-order': lambda r: configured(r, '-zz zz aa -aa -init init'),
    'tools.list-alias-bare': lambda r: invalid(r, 'alias.missing', False),
    'tools.list-alias-file': lambda r: invalid(r, 'alias.missing', True),
    'tools.list-config-bare': lambda r: invalid(r, 'completion.commands', False),
    'tools.list-config-file': lambda r: invalid(r, 'completion.commands', True),
    'tools.list-standalone': standalone,
    'tools.list-path': lambda r: helpers(r, 'path'),
    'tools.list-exec': lambda r: helpers(r, 'explicit'),
    'tools.list-cwd': lambda r: helpers(r, 'cwd'),
    'tools.list-shell': lambda r: helpers(r, 'shell'),
}
