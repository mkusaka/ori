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


def encoding(r):
    r.write('.gitattributes', b'*.wide working-tree-encoding=UTF-16LE\n')
    r.write('a.wide', 'wide \u2603\n'.encode('utf-16le'))
    r.env['GIT_TRACE_WORKING_TREE_ENCODING'] = '/dev/null'
    try:
        yield step('add', '.gitattributes', 'a.wide')
        yield step('show', ':a.wide')
    finally:
        del r.env['GIT_TRACE_WORKING_TREE_ENCODING']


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


def pack(r):
    seed(r)
    path = r.base/'wire.pack'
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    r.env['GIT_TRACE_PACKFILE'] = str(path)
    try:
        yield step('clone', '--bare', '-q', '--no-local', '--template=', '--ref-format='+refs, '.', '../dst/.git')
    finally:
        del r.env['GIT_TRACE_PACKFILE']
    r.setup('init', '--bare', '-q', '--object-format='+r.algo, '../replay.git')
    r.setup('-C', '../replay.git', 'index-pack', '--strict', '--stdin', data=path.read_bytes())
    head = r.setup('rev-parse', 'HEAD').strip().decode()
    yield step('-C', '../replay.git', 'cat-file', '-t', head)


def bloom(r):
    seed(r)
    r.setup('mv', 'a', 'b')
    r.setup('commit', '-qm', 'rename')
    r.write('unrelated', b'other\n')
    r.setup('add', 'unrelated')
    r.setup('commit', '-qm', 'other')
    r.setup('commit-graph', 'write', '--reachable', '--changed-paths')
    r.env['GIT_TRACE2_PERF'] = '/dev/null'
    try:
        for read in ('true', 'false'):
            yield step('-c', 'commitGraph.readChangedPaths='+read, 'log', '--follow', '--format=%s', '--', 'b')
    finally:
        del r.env['GIT_TRACE2_PERF']


def ignored_link(r):
    seed(r)
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    r.setup('clone', '-q', '--ref-format='+refs, '.', 'sub')
    r.setup('-C', 'sub', 'remote', 'remove', 'origin')
    r.setup('submodule', 'add', './sub', 'sub')
    r.setup('config', '-f', '.gitmodules', 'submodule.sub.ignore', 'all')
    r.setup('add', '.gitmodules')
    r.setup('commit', '-qm', 'ignore child')
    r.setup('-C', 'sub', 'commit', '--allow-empty', '-qm', 'next')
    r.env['GIT_TRACE'] = '/dev/null'
    try:
        yield step('add', '--force', '.')
        yield step('add', 'sub')
        yield step('add', '--force', './sub/')
        yield step('ls-files', '-s', 'sub')
    finally:
        del r.env['GIT_TRACE']


def services(r):
    seed(r)
    r.setup('clone', '-q', '--bare', '--template=', '.', '../peer/.git')
    r.setup('remote', 'add', 'source', '../peer/.git')
    r.setup('config', 'transfer.advertiseSID', 'true')
    r.setup('-C', '../peer/.git', 'config', 'transfer.advertiseSID', 'true')
    r.env['GIT_TRACE2_EVENT'] = '/dev/null'
    r.env['GIT_TRACE_PACKET'] = '/dev/null'
    try:
        yield step('-c', 'protocol.version=1', 'push', '--receive-pack', 'GIT_TRACE2_EVENT=/dev/null git-receive-pack',
                   'source', 'HEAD:refs/heads/traced')
        yield step('fetch', '--upload-pack=GIT_TRACE2_EVENT=/dev/null git-upload-pack', 'source')
    finally:
        del r.env['GIT_TRACE2_EVENT'], r.env['GIT_TRACE_PACKET']


cases = {
    'trace.ignored-link': ignored_link,
    'trace.pack': pack,
    'trace.encoding': encoding,
    'trace.record': record,
    'trace.clone-url': clone_url,
    'trace.services': services,
    'trace.bloom': bloom,
}
