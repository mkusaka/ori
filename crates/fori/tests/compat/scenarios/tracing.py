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


def archive_filter(r):
    from .switch import delay_driver
    r.write('.gitattributes', b'*.delayed filter=test\n*.upper filter=upper\n')
    r.write('dir/one.delayed', b'first\n')
    r.write('dir/two.delayed', b'second\n')
    r.write('dir/three.upper', b'transform me\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'filtered')
    r.setup('config', 'filter.upper.smudge', 'tr a-z A-Z')
    delay_driver(r)
    r.env['GIT_TRACE_PACKET'] = '/dev/null'
    try:
        for rev in ('main', r.setup('rev-parse', 'HEAD^{tree}').strip().decode()):
            oid = r.setup('rev-parse', rev).strip()
            yield step('archive', '--mtime=@1700000000', '--prefix=src/', rev)
            log = r.root/'protocol'
            lines = log.read_bytes().splitlines()
            assert lines.count(b'treeish='+oid) == 2 and b'can-delay=1' not in lines, lines
            assert lines.count(b'ref=refs/heads/main') == (2 if rev == 'main' else 0), lines
            assert b'pathname=dir/one.delayed' in lines, lines
            log.unlink()
    finally:
        del r.env['GIT_TRACE_PACKET']


def update_filter(r, mode):
    from .switch import delay_driver
    r.write('.gitattributes', b'*.delayed filter=test\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('branch', 'empty')
    r.write('one.delayed', b'content\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'filtered')
    head = r.setup('rev-parse', 'HEAD').strip()
    r.setup('checkout', '-q', 'empty')
    delay_driver(r)
    r.env['GIT_TRACE_PACKET'] = '/dev/null'
    try:
        if mode == 'merge':
            yield step('merge', '-q', 'main')
        else:
            yield step('reset', '-q', '--hard', 'main' if mode == 'branch' else head.decode())
        lines = (r.root/'protocol').read_bytes().splitlines()
        assert lines.count(b'treeish='+head) == 2, lines
        assert [s for s in lines if s.startswith(b'ref=')] == ([b'ref=refs/heads/main']*2 if mode == 'branch' else [])
    finally:
        del r.env['GIT_TRACE_PACKET']


def rebase_filter(r):
    from .switch import delay_driver
    r.write('.gitattributes', b'*.delayed filter=test\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('branch', 'empty')
    r.write('one.delayed', b'content\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'filtered')
    r.setup('commit', '--allow-empty', '-qm', 'tip')
    head = r.setup('rev-parse', 'HEAD').strip()
    name = r.setup('symbolic-ref', 'HEAD').strip()
    r.setup('checkout', '-q', 'empty')
    delay_driver(r)
    r.env['GIT_TRACE_PACKET'] = '/dev/null'
    try:
        yield step('rebase', '--onto', 'empty', 'main^^', 'main')
        lines = (r.root/'protocol').read_bytes().splitlines()
        assert lines.count(b'ref='+name) == 2 and lines.count(b'treeish='+head) == 2, lines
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


def racy_restore(r):
    from .switch import delay_driver
    import json
    import os
    import tempfile
    from pathlib import Path
    r.write('.git/info/attributes', b'*.delayed filter=test\n')
    for name in ('a.delayed', 'b.delayed'):
        os.utime(r.write(name, b'plain\n'), (1600000000, 1600000000))
    r.setup('add', '.')
    r.setup('commit', '-qm', 'filtered')
    delay_driver(r)
    (r.root/'b.delayed').unlink()
    os.utime(r.root/'.git/index', (1599999999, 1599999999))
    with tempfile.TemporaryDirectory() as tmp:
        dest = Path(tmp).resolve()/'events'
        r.env['GIT_TRACE2_EVENT'] = str(dest)
        try:
            yield step('checkout', '--quiet', '--no-progress', '.')
        finally:
            del r.env['GIT_TRACE2_EVENT']
        events = [json.loads(line) for line in dest.read_bytes().splitlines()]
        starts = [e['argv'] for e in events if e['event'] == 'child_start']
        assert starts == [['python3 .git/delay.py']], starts
        lines = (r.root/'protocol').read_bytes().splitlines()
        assert [s for s in lines if s.startswith(b'pathname=')] == [b'pathname=b.delayed']*2


def smudged_switch(r):
    import hashlib
    import os
    r.setup('commit', '--allow-empty', '-qm', 'base')
    r.setup('branch', 'empty')
    r.write('.git/info/attributes', b'*.r filter=lower\n')
    r.setup('config', 'filter.lower.clean', 'echo clean >>.git/filter-calls; tr A-Z a-z')
    r.setup('config', 'filter.lower.required', 'true')
    # Isolate the already-smudged size from a second timestamp race when
    # Git rechecks the refreshed entry in unpack_trees.
    os.utime(r.write('a.r', b'ORIGINAL\n'), (1600000000, 1600000000))
    r.setup('add', 'a.r')
    r.setup('commit', '-qm', 'filtered')
    # Simulate a racy writer clearing only the single entry's cached size.
    index = r.root/'.git/index'
    digest = hashlib.new(r.algo).digest_size
    body = bytearray(index.read_bytes()[:-digest])
    assert body[:4] == b'DIRC' and int.from_bytes(body[8:12], 'big') == 1
    body[48:52] = bytes(4)
    index.write_bytes(body + hashlib.new(r.algo, body).digest())
    # The same stat information must not excuse a changed clean conversion.
    yield step('-c', 'filter.lower.clean=cat', 'checkout', '-q', 'empty')
    assert (r.root/'a.r').read_bytes() == b'ORIGINAL\n'
    calls = r.write('.git/filter-calls', b'')
    yield step('checkout', '-q', 'empty')
    assert not (r.root/'a.r').exists()
    assert calls.read_bytes() == b'clean\n'


def hook_children(r):
    import json
    import tempfile
    from pathlib import Path
    r.write('.git/hooks/pre-commit', b'#!/bin/sh\nexit 0\n').chmod(0o755)
    with tempfile.TemporaryDirectory() as tmp:
        dest = Path(tmp).resolve()/'event'
        perf = dest.with_name('perf')
        r.env.update(GIT_TRACE2_EVENT=str(dest), GIT_TRACE2_PERF=str(perf))
        try:
            yield step('-c', 'hook.sample.event=pre-commit', '-c', 'hook.sample.command=: configured',
                       'hook', 'run', 'pre-commit', '--', 'test')
        finally:
            del r.env['GIT_TRACE2_EVENT'], r.env['GIT_TRACE2_PERF']
        events = [json.loads(line) for line in dest.read_bytes().splitlines()]
        selected = [e for e in events if e.get('category') == 'hook' or e['event'].startswith('child_')]
        assert [e['event'] for e in selected] == ['region_enter', 'child_start', 'child_exit',
                                                 'child_start', 'child_exit', 'region_leave'], selected
        assert selected[0]['msg'] == 'max:1'
        assert selected[0]['label'] == selected[-1]['label'] == 'pre-commit'
        for i, command in enumerate((': configured', '.git/hooks/pre-commit')):
            start, end = selected[1+2*i:3+2*i]
            assert start['child_id'] == end['child_id'] == i and end['code'] == 0
            assert start['child_class'] == 'hook' and start['hook_name'] == 'pre-commit'
            assert start['use_shell'] == (i == 0) and start['argv'] == [command, 'test'], start
            assert f'..[ch{i}] class:hook hook:pre-commit argv:[' in perf.read_text()


def invalid_target(r):
    directory = r.root/'not-a-trace-file'
    directory.mkdir()
    for key, value in [('GIT_TRACE', str(directory)), ('GIT_TRACE', 'off'),
                       ('GIT_TRACE2_EVENT', 'relative'), ('GIT_TRACE2_PERF', 'relative')]:
        r.env[key] = value
        try:
            yield step('version')
            assert not list(directory.iterdir())
        finally:
            del r.env[key]
    for debug in ('0', '1'):
        for value in ('af_unix:stream:relative', 'af_unix:dgram:/nonexistent/fori/socket',
                      str(directory/'missing'/'trace')):
            r.env.update(GIT_TRACE2_EVENT=value, GIT_TRACE2_DST_DEBUG=debug)
            try:
                yield step('version')
                assert not list(directory.iterdir())
            finally:
                del r.env['GIT_TRACE2_EVENT'], r.env['GIT_TRACE2_DST_DEBUG']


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


def paint(r):
    import json
    import tempfile
    from pathlib import Path
    tree = r.setup('mktree').strip().decode()
    old = r.env.get('GIT_COMMITTER_DATE')

    def commit(date, *parents):
        r.env['GIT_COMMITTER_DATE'] = f'@{1000000000 + date} +0000'
        args = [arg for parent in parents for arg in ('-p', parent)]
        return r.setup('commit-tree', tree, '-m', str(date), *args).strip().decode()

    try:
        # The higher-dated side path reaches the old common ancestor
        # before its descendant becomes common via the slow path.
        root = commit(1)
        older = commit(4, root)
        base = commit(5, older)
        slow = commit(2, base)
        fast = commit(7, older)
        left = commit(9, slow, fast)
        right = commit(8, commit(6, base))
    finally:
        if old is None:
            del r.env['GIT_COMMITTER_DATE']
        else:
            r.env['GIT_COMMITTER_DATE'] = old
    r.setup('branch', 'left', left)
    r.setup('branch', 'right', right)
    with tempfile.TemporaryDirectory() as tmp:
        for graph, expected in ((False, '8'), (True, '6')):
            if graph:
                r.setup('commit-graph', 'write', '--reachable')
            dest = Path(tmp).resolve()/str(graph)
            r.env['GIT_TRACE2_EVENT'] = str(dest)
            try:
                yield step('merge-base', '--all', 'left', 'right')
            finally:
                del r.env['GIT_TRACE2_EVENT']
            events = [json.loads(line) for line in dest.read_bytes().splitlines()]
            steps = [e['value'] for e in events if e.get('category') == 'paint_down_to_common'
                     and e.get('key') == 'steps']
            assert steps == [expected], (graph, steps)


def fetch_check(r):
    import json
    import tempfile
    from pathlib import Path
    seed(r)
    r.setup('clone', '-q', '--bare', '--template=', '.', '../peer/.git')
    r.setup('remote', 'add', 'source', '../peer/.git')
    with tempfile.TemporaryDirectory() as tmp:
        for mode in ('incremental', 'auto=1', 'auto=0', 'bogus'):
            peer = ('-C', '../peer/.git')
            blob = r.setup(*peer, 'hash-object', '-w', '--stdin', data=mode.encode()).strip()
            tree = r.setup(*peer, 'mktree', data=b'100644 blob '+blob+b'\ta\n').strip().decode()
            tip = r.setup(*peer, 'commit-tree', tree, '-p', 'HEAD', '-m', mode).strip().decode()
            r.setup(*peer, 'update-ref', 'refs/heads/'+mode.replace('=', '-'), tip)
            dest = Path(tmp).resolve()/mode
            r.env['GIT_TRACE2_EVENT'] = str(dest)
            try:
                yield step('-c', 'transfer.connectivityCheck='+mode, 'fetch', '-q', 'source',
                           mode.replace('=', '-'))
            finally:
                del r.env['GIT_TRACE2_EVENT']
            events = [json.loads(line) for line in dest.read_bytes().splitlines()]
            loaded = [e['value'] for e in events if e.get('category') == 'connectivity'
                      and e.get('key') == 'trees_loaded']
            # One changed root, compared with the trusted parent's root.
            assert loaded == (['2'] if mode in ('incremental', 'auto=1') else []), (mode, loaded)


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
    import os
    seed(r)
    # Force mv to refresh the renamed entry even within the same ctime second.
    os.utime(r.root / 'a', (1577880000,) * 2)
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


def parameter_trace(scenario):
    import tempfile
    from pathlib import Path

    def run(r):
        with tempfile.TemporaryDirectory() as tmp:
            yield from scenario(r, Path(tmp).resolve()/'events')
    return run


def selected_params(path):
    import json
    records = [json.loads(line) for line in path.read_bytes().splitlines()]
    path.unlink()
    return [(e['sid'].count('/'), e['scope'], e['param'], e.get('value'))
            for e in records if e['event'] == 'def_param']


@parameter_trace
def early_params(r, path):
    seed(r)
    r.env['GIT_CONFIG_GLOBAL'] = str(r.base/'global')
    r.setup('config', '--global', 'sample.key', 'global')
    r.setup('config', 'sample.key', 'local')
    r.setup('config', 'alias.clientversion', 'version')
    r.setup('config', 'alias.nestedversion', '-c sample.key=inner clientversion')
    r.env.update(GIT_TRACE2_EVENT=str(path), GIT_TRACE2_CONFIG_PARAMS='sample.*',
                 GIT_CONFIG_COUNT='1', GIT_CONFIG_KEY_0='sample.key', GIT_CONFIG_VALUE_0='numbered',
                 GIT_CONFIG_PARAMETERS="'sample.key'='inherited'")
    base = [('global', 'sample.key', 'global'), ('local', 'sample.key', 'local'),
            ('command', 'sample.key', 'numbered'), ('command', 'sample.key', 'inherited')]
    extra = [('command', 'sample.key', 'cli'), ('command', 'sample.bare', None), ('command', 'sample.empty', '')]
    try:
        yield step('version')
        assert selected_params(path) == [(0, *row) for row in base]
        for name in ('version', 'clientversion', 'nestedversion'):
            yield step('-c', 'sample.key=cli', '-c', 'sample.bare', '-c', 'sample.empty=', name)
            expected = [(0, *row) for row in base + extra]
            if name != 'version':
                expected.extend((1, *row) for row in base + extra)
            if name == 'nestedversion':
                expected.append((1, 'command', 'sample.key', 'inner'))
            actual = selected_params(path)
            assert actual == expected, (name, actual)
        yield step('-C', '..', '-c', 'sample.key=outside', 'version')
        assert selected_params(path) == [(0, *row) for row in base if row[0] != 'local'] + [
            (0, 'command', 'sample.key', 'outside')]
    finally:
        del r.env['GIT_TRACE2_EVENT']


@parameter_trace
def projected_params(r, path):
    seed(r)
    r.env['GIT_CONFIG_GLOBAL'] = str(r.base/'global')
    r.setup('config', '--global', 'trace2.configParams', '  sample.* , sample.key, ')
    r.setup('config', '--global', 'trace2.envVars', ' SAMPLE_COLOR , MISSING, SAMPLE_COLOR ')
    r.setup('config', '--global', 'sample.key', 'global')
    r.setup('config', 'sample.key', 'local')
    r.write('.git/selected', b'[sample]\n\tkey = included\n')
    r.setup('config', 'include.path', 'selected')
    r.setup('config', 'extensions.worktreeConfig', 'true')
    r.setup('config', '--worktree', 'sample.key', 'worktree')
    r.env.update(GIT_TRACE2_EVENT=str(path), SAMPLE_COLOR='blue')
    expected = [(0, 'global', 'sample.key', 'global'), (0, 'local', 'sample.key', 'local'),
                (0, 'local', 'sample.key', 'included'), (0, 'command', 'sample.key', 'cli')]
    expected.extend([(0, 'command', 'SAMPLE_COLOR', 'blue')] * 2)
    try:
        for cmd in [('rev-parse', 'HEAD'), ('config', '--get', 'core.bare'), ('config', '--get', 'sample.key'),
                    ('for-each-ref',), ('show-ref',), ('status', '--porcelain'), ('version',)]:
            yield step('-c', 'sample.key=cli', *cmd)
            actual = selected_params(path)
            assert actual == expected, (cmd, actual)
        # The traced command still uses its own worktree value.
        yield step('config', '--get', 'sample.key')
        assert selected_params(path) == [row for row in expected if row[-1] != 'cli']
    finally:
        del r.env['GIT_TRACE2_EVENT']


@parameter_trace
def linked_params(r, path):
    seed(r)
    r.setup('config', 'sample.key', 'common')
    r.setup('config', 'extensions.worktreeConfig', 'true')
    r.setup('config', '--worktree', 'sample.key', 'main')
    r.setup('worktree', 'add', '-q', '--detach', '../linked', 'HEAD')
    r.setup('-C', '../linked', 'config', '--worktree', 'sample.key', 'linked')
    r.env.update(GIT_TRACE2_EVENT=str(path), GIT_TRACE2_CONFIG_PARAMS='sample.*')
    try:
        for cmd in [('version',), ('config', '--get', 'sample.key'), ('rev-parse', 'HEAD'), ('status', '--porcelain')]:
            yield step('-C', '../linked', *cmd)
            actual = selected_params(path)
            assert actual == [(0, 'local', 'sample.key', 'common')], (cmd, actual)
    finally:
        del r.env['GIT_TRACE2_EVENT']


@parameter_trace
def parameter_trust(r, path):
    seed(r)
    other = r.base/'unrequested'
    r.setup('config', 'trace2.eventTarget', str(other))
    r.setup('config', 'trace2.configParams', 'sample.*')
    r.setup('config', 'trace2.envVars', 'SAMPLE_COLOR')
    r.setup('config', 'sample.key', 'local')
    yield step('version')
    assert not other.exists()
    r.env.update(GIT_TRACE2_EVENT=str(path), SAMPLE_COLOR='blue')
    try:
        for cmd in [('status', '--porcelain'), ('version',), ('-c', 'alias.showversion=version', 'showversion')]:
            yield step('-c', 'trace2.configParams=sample.*', '-c', 'trace2.envVars=SAMPLE_COLOR', *cmd)
            assert not selected_params(path) and not other.exists()
        r.env['GIT_TRACE2_CONFIG_PARAMS'] = 'sample.*'
        yield step('version')
        assert selected_params(path) == [(0, 'local', 'sample.key', 'local')]
    finally:
        del r.env['GIT_TRACE2_EVENT']


def alias_process(r):
    import json
    import tempfile
    from pathlib import Path
    seed(r)
    r.env['GIT_CONFIG_GLOBAL'] = str(r.base/'global')
    for key, value in [('sample.prop', 'red'), ('alias.describeclient', 'version'),
                       ('alias.nestedclient', 'describeclient'), ('alias.validname', 'check-ref-format')]:
        r.setup('config', '--global', key, value)
    r.env.update(GIT_TRACE2_CONFIG_PARAMS='sample.*', GIT_TRACE2_ENV_VARS='SAMPLE_COLOR', SAMPLE_COLOR='blue')
    with tempfile.TemporaryDirectory() as tmp:
        trace = Path(tmp).resolve()/'events'
        perf = trace.with_name('perf')
        for name, depth, command, argument, code in [
                ('describeclient', 1, 'version', 'extra', 0),
                ('nestedclient', 2, 'version', 'extra', 0),
                ('validname', 1, 'check-ref-format', 'refs/heads/bad..ref', 1)]:
            r.env.update(GIT_TRACE2_EVENT=str(trace), GIT_TRACE2_PERF=str(perf))
            try:
                yield step(name, argument)
            finally:
                del r.env['GIT_TRACE2_EVENT'], r.env['GIT_TRACE2_PERF']
            events = [json.loads(line) for line in trace.read_bytes().splitlines()]
            trace.unlink()
            aliases = [e['argv'] for e in events if e['event'] == 'alias']
            assert aliases == [['describeclient']] * (depth - 1) + [[command]], aliases
            [start] = [e for e in events if e.get('child_class') == 'git_alias']
            assert start['argv'][1:] == [command, argument] and not start['use_shell']
            parent = start['sid']
            [child] = [e for e in events if e['event'] == 'start' and e['sid'].startswith(parent + '/')]
            [end] = [e for e in events if e['event'] == 'child_exit' and e['sid'] == parent
                     and e['child_id'] == start['child_id']]
            assert events.index(start) < events.index(child) < events.index(end)
            assert end['pid'] > 0 and end['code'] == code
            if Path('/proc/self/stat').is_file():
                ancestry = [e for e in events if e['event'] == 'cmd_ancestry']
                assert [e['sid'] for e in ancestry] == [parent, child['sid']], ancestry
                assert ancestry[1]['ancestry'][1] == ancestry[0]['ancestry'][0]
            hierarchy = '_run_dashed_/' * depth + '_run_git_alias_'
            for sid, expected in [(parent, hierarchy), (child['sid'], hierarchy + '/' + command)]:
                group = [e for e in events if e['sid'] == sid]
                assert [e['hierarchy'] for e in group if e['event'] == 'cmd_name'][-1] == expected
                params = [(e['param'], e['value']) for e in group if e['event'] == 'def_param']
                assert sorted(params) == [('SAMPLE_COLOR', 'blue'), ('sample.prop', 'red')], params
            text = perf.read_text()
            assert hierarchy + '/' + command in text and text.count('sample.prop:red') == 2
            perf.unlink()


def alias_destinations(r):
    import json
    import tempfile
    from pathlib import Path
    with tempfile.TemporaryDirectory() as tmp:
        directory = Path(tmp).resolve()
        r.env['GIT_TRACE2_EVENT'] = str(directory)
        try:
            yield step('-c', 'alias.clientinfo=version', 'clientinfo')
        finally:
            del r.env['GIT_TRACE2_EVENT']
        files = list(directory.iterdir())
        assert len(files) == 2
        for path in files:
            records = [json.loads(line) for line in path.read_bytes().splitlines()]
            assert len({e['sid'] for e in records}) == 1
            assert records[0]['event'] == 'version' and records[-1]['event'] == 'atexit'
        log = directory/'normal'
        r.env.update(GIT_TRACE2=str(log), GIT_TRACE2_BRIEF='1')
        try:
            yield step('-c', 'alias.marker=!echo child-marker >>"$GIT_TRACE2"', 'marker')
        finally:
            del r.env['GIT_TRACE2'], r.env['GIT_TRACE2_BRIEF']
        lines = log.read_text().splitlines()
        [start] = [i for i, line in enumerate(lines) if line.startswith('child_start') and 'child-marker' in line]
        assert start < lines.index('child-marker') < max(i for i, line in enumerate(lines) if line.startswith('child_exit'))


def alias_parameters(r):
    seed(r)
    r.setup('config', 'alias.readsetting', 'config --get')
    r.setup('config', 'alias.printparams', '!printf "%s\\n" "$GIT_CONFIG_PARAMETERS"')
    r.env.update(GIT_CONFIG_PARAMETERS="'sample.key'='inherited'", SAMPLE_VALUE="quoted'!a=b")
    yield step('-c', 'sample.key=override', 'readsetting', 'sample.key')
    for separator in ('=', ' '):
        alias = 'alias.fromenv=--config-env' + separator + 'sample.key=SAMPLE_VALUE readsetting'
        yield step('-c', alias, 'fromenv', 'sample.key')
    yield step('--config-env=remote.A=B.url=SAMPLE_VALUE', 'readsetting', 'remote.A=B.url')
    yield step('-c', 'sample.bare', '-c', 'sample.empty=', '--config-env=remote.A=B.url=SAMPLE_VALUE', 'printparams')
    r.write('../bin/git-printsettings', b'#!/bin/sh\nprintf "%s\\n" "$GIT_CONFIG_PARAMETERS"\n').chmod(0o755)
    r.env['PATH'] = str(r.base/'bin') + ':' + r.env['PATH']
    yield step('-c', 'sample.key=override', '-c', 'sample.bare', 'printsettings')
    r.write('../bin/git-markstarted', b'#!/bin/sh\ntouch started\n').chmod(0o755)
    r.env['GIT_CONFIG_COUNT'] = 'bogus'
    try:
        yield step('-c', 'sample.key=override', 'markstarted')
    finally:
        del r.env['GIT_CONFIG_COUNT']
    assert not (r.root/'started').exists()
    (r.root/'sub').mkdir()
    yield step('-C', 'sub', '-c', 'alias.location=rev-parse --show-prefix', 'location')


def alias_rejection(r):
    seed(r)
    index = r.root/'.git/index'
    before = index.read_bytes()
    r.write('a', b'not staged\n')
    for option in ('-P', '--no-pager', '--no-optional-locks', '--literal-pathspecs'):
        yield step('-c', 'alias.stagealias=' + option + ' add a', 'stagealias')
        assert index.read_bytes() == before
    yield step('-c', 'alias.outeralias=inneralias', '-c', 'alias.inneralias=missingalias', 'outeralias')
    for value in ("add 'a", 'add a\\', '-c sample.prop=x', 'badalias', '--config-env=sample.key=MISSING add a'):
        yield step('-c', 'alias.badalias=' + value, 'badalias')
        assert index.read_bytes() == before


def ignored_link(r):
    import os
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
        # A racy regular file invalidates TREE even when its blob is unchanged.
        # Exercise both sides of that boundary with the same ignored gitlink.
        index = r.root / '.git/index'
        before = index.read_bytes()
        latest = max((r.root / name).stat().st_mtime_ns for name in ('a', '.gitmodules'))
        os.utime(index, ns=(latest + 10**9,) * 2)
        yield step('add', '--force', '.')
        assert index.read_bytes() == before
        os.utime(index, ns=(latest - 10**9,) * 2)
        yield step('add', '--force', '.')
        yield step('add', 'sub')
        yield step('add', '--force', './sub/')
        yield step('ls-files', '-s', 'sub')
    finally:
        del r.env['GIT_TRACE']


def prefixes(r):
    import tempfile
    from pathlib import Path
    seed(r)
    r.setup('branch', 'wanted')
    r.setup('branch', 'irrelevant')
    r.setup('tag', 'follow')
    url = r.root.resolve().as_uri()
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp).resolve()/'packets'
        r.env['GIT_TRACE_PACKET'] = str(path)
        try:
            yield step('-c', 'protocol.version=2', 'clone', '-q', '--template=', url, '../copy')
            packets = path.read_text()
            for prefix in ('HEAD', 'refs/heads/', 'refs/tags/'):
                assert 'clone> ref-prefix '+prefix in packets
            for policy in ('fetch.followRemoteHEAD', 'remote.origin.followRemoteHEAD'):
                path.unlink()
                yield step('-C', '../copy', '-c', 'protocol.version=2', '-c', policy+'=never', 'fetch', '-q')
                packets = path.read_text()
                assert 'fetch> ref-prefix refs/heads/' in packets
                assert 'fetch> ref-prefix HEAD' not in packets
            path.unlink()
            yield step('-C', '../copy', '-c', 'protocol.version=2', 'fetch', '-q', 'origin', 'wanted')
            packets = path.read_text()
            assert 'fetch> ref-prefix refs/heads/wanted' in packets
            assert 'refs/heads/irrelevant' not in packets
            r.write('new', b'tagged\n')
            r.setup('add', 'new')
            r.setup('commit', '-qm', 'tagged')
            r.setup('tag', '-a', 'annotated', '-m', 'message')
            path.unlink()
            yield step('-C', '../copy', '-c', 'protocol.version=2', 'fetch', '-q', 'origin',
                       'HEAD:refs/remotes/origin/tagged')
            assert 'fetch> include-tag' in path.read_text()
            yield step('-C', '../copy', 'cat-file', '-t', 'annotated')
        finally:
            del r.env['GIT_TRACE_PACKET']


def server_options(r):
    import tempfile
    from pathlib import Path
    seed(r)
    url = r.root.resolve().as_uri()
    r.setup('remote', 'add', 'source', url)
    for value in ('discard', '', 'first', 'second'):
        r.setup('config', '--add', 'remote.source.serverOption', value)
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp).resolve()/'packets'
        r.env['GIT_TRACE_PACKET'] = str(path)
        try:
            for cmd, args, expected in (
                    ('ls-remote', ['source', 'HEAD'], ['first', 'second']),
                    ('ls-remote', ['-o', 'override', 'source', 'HEAD'], ['override']),
                    ('fetch', ['-q', 'source'], ['first', 'second']),
                    ('clone', ['-q', '--template=', '--server-option=hello', '--server-option=world', url, '../copy'],
                     ['hello', 'world']*2)):
                path.write_bytes(b'')
                yield step('-c', 'protocol.version=2', cmd, *args)
                marker = cmd+'> server-option='
                sent = [line.split(marker, 1)[1] for line in path.read_text().splitlines() if marker in line]
                assert sent == expected, (cmd, sent, expected)
        finally:
            del r.env['GIT_TRACE_PACKET']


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
    'trace.early-params': early_params,
    'trace.projected-params': projected_params,
    'trace.linked-params': linked_params,
    'trace.parameter-trust': parameter_trust,
    'trace.alias-process': alias_process,
    'trace.alias-destinations': alias_destinations,
    'trace.alias-parameters': alias_parameters,
    'trace.alias-rejection': alias_rejection,
    'trace.ignored-link': ignored_link,
    'trace.pack': pack,
    'trace.clone-filter': clone_filter,
    'trace.rebase-filter': rebase_filter,
    'trace.reset-filter-oid': lambda r: update_filter(r, 'oid'),
    'trace.reset-filter-ref': lambda r: update_filter(r, 'branch'),
    'trace.merge-filter': lambda r: update_filter(r, 'merge'),
    'trace.archive-filter': archive_filter,
    'trace.quiet-checkout': quiet_checkout,
    'trace.encoding': encoding,
    'trace.record': record,
    'trace.clone-url': clone_url,
    'trace.services': services,
    'trace.server-options': server_options,
    'trace.prefixes': prefixes,
    'trace.bloom': bloom,
    'trace.connectivity': connectivity,
    'trace.fetch-check': fetch_check,
    'trace.paint': paint,
    'trace.overflow': overflow,
    'trace.invalid-target': invalid_target,
    'trace.hook-children': hook_children,
    'trace.smudged-switch': smudged_switch,
    'trace.racy-restore': racy_restore,
}
