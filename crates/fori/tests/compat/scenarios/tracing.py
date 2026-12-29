"""Tracing must not change the result of state-changing commands."""
from . import seed, step


def record(r):
    r.write('a', b'traced\n')
    for key in ('GIT_TRACE', 'GIT_TRACE2', 'GIT_TRACE2_PERF', 'GIT_TRACE2_EVENT',
                'GIT_TRACE_SETUP', 'GIT_TRACE_PERFORMANCE'):
        r.env[key] = '/dev/null'
    try:
        yield step('add', 'a')
        yield step('commit', '-qm', 'record')
        yield step('-c', 'alias.make=branch traced', 'make')
    finally:
        for key in list(r.env):
            if key.startswith('GIT_TRACE'):
                del r.env[key]


def clone_url(r):
    seed(r)
    url = 'https://user:pwd@example.invalid/project'
    r.env['GIT_TRACE2_EVENT'] = '/dev/null'
    try:
        refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
        yield step('-c', f'url...insteadOf={url}', 'clone', '-q', '--template=',
                   '--ref-format='+refs, url, '../copy')
        yield step('-C', '../copy', 'config', '--get', 'remote.origin.url')
        yield step('-C', '../copy', 'reflog', 'show', '--format=%gs', 'HEAD')
    finally:
        del r.env['GIT_TRACE2_EVENT']


cases = {'trace.record': record, 'trace.clone-url': clone_url}
