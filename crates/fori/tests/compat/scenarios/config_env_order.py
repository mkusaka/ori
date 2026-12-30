"""Global option order is visible to --config-env and to child processes."""
import json
from pathlib import Path
from tempfile import TemporaryDirectory

from . import step


def reads(r, flag, variable, initial):
    r.env[variable] = initial
    pair = 'sample.value=' + variable
    for before in (('--config-env', pair), ('--config-env=' + pair,)):
        yield step(*before, flag, '--config-env', pair, flag, '--config-env=' + pair,
                   'config', '--show-scope', '--show-origin', '--get-all', 'sample.value')
    yield step(flag, '--config-env=' + pair, 'config', 'sample.value')
    yield step('--config-env=' + pair, 'config', 'sample.value')


def mixed(r, reverse=False):
    r.env.update(GIT_ADVICE='1', GIT_NO_LAZY_FETCH='0', GIT_OPTIONAL_LOCKS='1',
                 GIT_CONFIG_COUNT='1', GIT_CONFIG_KEY_0='sample.value', GIT_CONFIG_VALUE_0='numbered',
                 GIT_CONFIG_PARAMETERS="'sample.value'='inherited'", SAMPLE="quoted'!a=b")
    first, second = ('--no-lazy-fetch', '--no-advice') if reverse else ('--no-advice', '--no-lazy-fetch')
    r.write('sub/keep', b'keep\n')
    args = ['-c', 'sample.value=first', '-C', 'sub', '--config-env=sample.value=GIT_ADVICE',
            '--config-env', 'sample.value=GIT_NO_LAZY_FETCH', '-c', 'sample.value=--no-advice',
            '--config-env=remote.A=B.url=SAMPLE', '--no-optional-locks', first, '-C', '..',
            '--config-env=sample.value=GIT_OPTIONAL_LOCKS', '--config-env=sample.value=GIT_NO_LAZY_FETCH',
            '--config-env', 'sample.value=GIT_ADVICE', '-c', 'sample.value=middle', second,
            '--config-env', 'sample.value=GIT_NO_LAZY_FETCH', '--config-env=sample.value=GIT_ADVICE',
            '-c', 'sample.value=last']
    yield step(*args, 'config', '--get-all', 'sample.value')
    yield step(*args, 'config', 'remote.A=B.url')
    yield step(*args, 'config', '--get', 'sample.value')
    yield step(*args, 'rev-parse', '--show-prefix')
    yield step('config', '--get-all', 'sample.value')


def parameters(r, inherited):
    if inherited:
        r.env['GIT_CONFIG_PARAMETERS'] = "'sample.x'='outer'"
    r.env.update(GIT_ADVICE='1', SAMPLE="quoted'!a=b")
    args = ['-c', 'sample.bare', '-c', 'sample.empty=', '--config-env=remote.A=B.url=SAMPLE',
            '--config-env=sample.x=GIT_ADVICE', '--config-env=sample.before=GIT_CONFIG_PARAMETERS',
            '--no-advice', '--config-env=sample.x=GIT_ADVICE', '--config-env', 'sample.after=GIT_CONFIG_PARAMETERS']
    yield step(*args, 'config', 'sample.before')
    yield step(*args, 'config', 'sample.after')
    yield step(*args, 'config', '--get-all', 'sample.x')
    yield step('-c', 'sample.key=test', '--config-env=sample.y=GIT_CONFIG_PARAMETERS', 'config', 'sample.y')


def child(r, kind):
    r.env.update(GIT_ADVICE='1', GIT_NO_LAZY_FETCH='0', SAMPLE="value'!x=y")
    args = ['--config-env=sample.x=GIT_ADVICE', '-c', 'sample.empty=', '-c', 'sample.bare',
            '--config-env=remote.A=B.url=SAMPLE', '--no-advice', '--config-env=sample.x=GIT_ADVICE',
            '--config-env', 'sample.y=GIT_NO_LAZY_FETCH', '--no-lazy-fetch', '--config-env=sample.y=GIT_NO_LAZY_FETCH']
    script = 'printf "%s %s %s\\n" "$GIT_ADVICE" "$GIT_NO_LAZY_FETCH" "$GIT_CONFIG_PARAMETERS"'
    if kind == 'shell':
        r.setup('config', 'alias.printenvs', '!' + script)
        yield step(*args, 'printenvs')
    elif kind == 'helper':
        r.write('bin/git-printenvs', ('#!/bin/sh\n' + script + '\n').encode()).chmod(0o755)
        yield step('--exec-path=bin', *args, '--config-env=sample.path=GIT_EXEC_PATH', 'printenvs')
    elif kind == 'alias':
        r.setup('config', 'alias.values', '--config-env=sample.x=GIT_ADVICE config --get-all sample.x')
        yield step(*args, 'values')
    else:
        r.write('file', b'contents\n')
        r.write('.gitattributes', b'file filter=record\n')
        r.setup('config', 'filter.record.clean', script + ' >observed; cat')
        yield step(*args, 'add', 'file')
        observed = (r.root / 'observed').read_bytes()
        assert observed.startswith(b"0 1 'sample.x'='1' ") and observed.endswith(b"'sample.y'='1'\n")
        assert r.setup('show', ':file') == b'contents\n'
        yield step('ls-files', '-s')


def each_repo(r, key, restart=False):
    r.env.update(SAMPLE="fixture-value'!a=b", GIT_ADVICE='1', GIT_CONFIG_COUNT='1',
                 GIT_CONFIG_KEY_0='sample.x', GIT_CONFIG_VALUE_0='numbered',
                 GIT_CONFIG_PARAMETERS="'sample.x'='inherited'")
    args = ['-c', 'test.paths=.', '--config-env=' + key + '=SAMPLE', '-c', 'sample.x=last']
    if restart:
        args.extend(('--config-env=sample.x=GIT_ADVICE', '--no-advice', '--config-env=sample.x=GIT_ADVICE'))
    args.extend(('-c', 'test.paths=.', 'for-each-repo', '--config=test.paths', '--', 'config', '--get-all', key))
    with TemporaryDirectory() as tmp:
        dest = Path(tmp).resolve() / 'events'
        r.env['GIT_TRACE2_EVENT'] = str(dest)
        try:
            yield step(*args)
        finally:
            del r.env['GIT_TRACE2_EVENT']
        data = dest.read_bytes()
        assert b'fixture-value' not in data
        events = [json.loads(line) for line in data.splitlines()]
        starts = [e['argv'] for e in events if e['event'] == 'child_start']
        assert len(starts) == 2 and all(argv[-3:] == ['config', '--get-all', key] for argv in starts)


def missing(r, variable, flag):
    r.env.pop(variable, None)
    r.write('file', b'keep\n')
    r.write('.gitattributes', b'file filter=record\n')
    r.setup('config', 'filter.record.clean', 'touch invoked; cat')
    pair = 'sample.value=' + variable
    yield step('--config-env', pair, flag, 'add', 'file')
    assert not (r.root / 'invoked').exists() and not (r.root / '.git/index').exists()
    yield step(flag, '--config-env', pair, 'config', 'sample.value')


def paths(r):
    yield step('--git-dir', '.git', '--config-env=sample.dir=GIT_DIR', '--git-dir=./.git',
               '--config-env', 'sample.dir=GIT_DIR', 'config', '--get-all', 'sample.dir')
    yield step('--work-tree=.', '--config-env=sample.dir=GIT_WORK_TREE', '--work-tree', './',
               '--config-env', 'sample.dir=GIT_WORK_TREE', 'config', '--get-all', 'sample.dir')
    yield step('--literal-pathspecs', '--config-env=sample.x=GIT_LITERAL_PATHSPECS', '--no-literal-pathspecs',
               '--config-env', 'sample.x=GIT_LITERAL_PATHSPECS', 'config', '--get-all', 'sample.x')


cases = {
    'config.env-order-advice': lambda r: reads(r, '--no-advice', 'GIT_ADVICE', '1'),
    'config.env-order-lazy': lambda r: reads(r, '--no-lazy-fetch', 'GIT_NO_LAZY_FETCH', '0'),
    'config.env-order-locks': lambda r: reads(r, '--no-optional-locks', 'GIT_OPTIONAL_LOCKS', '1'),
    'config.env-order-replace': lambda r: reads(r, '--no-replace-objects', 'GIT_NO_REPLACE_OBJECTS', '0'),
    'config.env-order-literal': lambda r: reads(r, '--literal-pathspecs', 'GIT_LITERAL_PATHSPECS', '0'),
    'config.env-order-glob': lambda r: reads(r, '--glob-pathspecs', 'GIT_GLOB_PATHSPECS', '0'),
    'config.env-order-noglob': lambda r: reads(r, '--noglob-pathspecs', 'GIT_NOGLOB_PATHSPECS', '0'),
    'config.env-order-icase': lambda r: reads(r, '--icase-pathspecs', 'GIT_ICASE_PATHSPECS', '0'),
    'config.env-order-mixed': mixed,
    'config.env-order-reverse': lambda r: mixed(r, True),
    'config.env-order-parameters': lambda r: parameters(r, False),
    'config.env-order-inherit': lambda r: parameters(r, True),
    'config.env-order-shell': lambda r: child(r, 'shell'),
    'config.env-order-helper': lambda r: child(r, 'helper'),
    'config.env-order-alias': lambda r: child(r, 'alias'),
    'config.env-order-filter': lambda r: child(r, 'filter'),
    'config.env-order-missing-advice': lambda r: missing(r, 'GIT_ADVICE', '--no-advice'),
    'config.env-order-missing-lazy': lambda r: missing(r, 'GIT_NO_LAZY_FETCH', '--no-lazy-fetch'),
    'config.env-order-missing-locks': lambda r: missing(r, 'GIT_OPTIONAL_LOCKS', '--no-optional-locks'),
    'config.env-order-paths': paths,
    'config.env-order-each': lambda r: each_repo(r, 'sample.x'),
    'config.env-order-each-equals': lambda r: each_repo(r, 'remote.A=B.url'),
    'config.env-order-each-restart': lambda r: each_repo(r, 'sample.x', True),
}
