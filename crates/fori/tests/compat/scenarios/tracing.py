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


def quiet_checkout(r):
    from .switch import delay_driver
    seed(r)
    r.setup('branch', 'before')
    r.write('.gitattributes', b'*.delayed filter=test\n')
    r.write('one.delayed', b'content\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'filtered')
    delay_driver(r)
    r.env['GIT_TRACE_PACKET'] = '/dev/null'
    try:
        for args in [('.',), ('--', '*.delayed'), ('before',), ('main',)]:
            if args[0] in ('.', '--'):
                (r.root/'one.delayed').unlink()
            yield step('checkout', '--quiet', '--no-progress', *args)
    finally:
        del r.env['GIT_TRACE_PACKET']


def clone_filter(r):
    from .switch import delay_driver
    r.write('.gitattributes', b'*.delayed filter=test\n')
    r.write('one.delayed', b'content\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'filtered')
    head = r.setup('rev-parse', 'HEAD').strip()
    name = r.setup('symbolic-ref', 'HEAD').strip()
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    delay_driver(r)
    r.env['GIT_TRACE_PACKET'] = '/dev/null'
    try:
        yield step('-c', 'filter.test.process=python3 ../repo/.git/delay.py',
                   '-c', 'filter.test.required=true', 'clone', '-q', '--template=',
                   '--ref-format='+refs, '.', '../filtered')
        lines = (r.base/'filtered/protocol').read_bytes().splitlines()
        assert lines.count(b'ref='+name) == 2 and lines.count(b'treeish='+head) == 2, lines
    finally:
        del r.env['GIT_TRACE_PACKET']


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


def overflow(r):
    import json
    import tempfile
    from pathlib import Path
    with tempfile.TemporaryDirectory() as tmp:
        directory = Path(tmp).resolve()
        r.env.update(GIT_TRACE2_EVENT=str(directory), GIT_TRACE2_MAX_FILES='1', GIT_TRACE2_EVENT_BRIEF='1')
        try:
            yield step('version')
            sentinel = directory/'git-trace2-discard'
            data = sentinel.read_bytes()
            events = [json.loads(line) for line in data.splitlines()]
            assert [e['event'] for e in events[:3]] == ['version', 'too_many_files', 'start']
            assert events[1] == dict(event='too_many_files', sid=events[0]['sid'], thread='main')
            yield step('version')
            assert list(directory.iterdir()) == [sentinel] and sentinel.read_bytes() == data
        finally:
            for key in ('GIT_TRACE2_EVENT', 'GIT_TRACE2_MAX_FILES', 'GIT_TRACE2_EVENT_BRIEF'):
                del r.env[key]


def connectivity(r):
    import json
    import tempfile
    from pathlib import Path
    seed(r)
    r.write('a', b'changed\n')
    r.setup('add', 'a')
    tree = r.setup('write-tree').strip().decode()
    first = r.setup('commit-tree', tree, '-p', 'HEAD', '-m', 'incoming').strip().decode()
    # Reverting to a trusted tree does not cause a second read of that base.
    revert = r.setup('commit-tree', 'HEAD^{tree}', '-p', first, '-m', 'revert').strip().decode()
    r.write('a', b'other\n')
    r.setup('add', 'a')
    last = r.setup('write-tree').strip().decode()
    tip = r.setup('commit-tree', last, '-p', revert, '-m', 'other')
    with tempfile.TemporaryDirectory() as tmp:
        for mode in ('full', 'incremental', 'auto', 'auto=3', 'auto=2'):
            dest = Path(tmp).resolve()/mode
            r.env['GIT_TRACE2_EVENT'] = str(dest)
            try:
                yield step('rev-list', '--connectivity-check='+mode, '--objects', '--stdin',
                           '--not', '--exclude-hidden=receive', '--all', '--alternate-refs',
                           '--quiet', '--exclude-promisor-objects', data=tip)
            finally:
                del r.env['GIT_TRACE2_EVENT']
            events = [json.loads(line) for line in dest.read_bytes().splitlines()]
            counts = [(e['key'], e['value']) for e in events
                      if e['event'] == 'data' and e['category'] == 'connectivity']
            expected = [] if mode in ('full', 'auto=2') else [('trees_loaded', '3'), ('blobs_checked', '2')]
            assert counts == expected, counts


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
    'trace.clone-filter': clone_filter,
    'trace.quiet-checkout': quiet_checkout,
    'trace.encoding': encoding,
    'trace.record': record,
    'trace.clone-url': clone_url,
    'trace.services': services,
    'trace.bloom': bloom,
    'trace.connectivity': connectivity,
    'trace.overflow': overflow,
}
