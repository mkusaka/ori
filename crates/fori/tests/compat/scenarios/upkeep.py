import os

from . import seed, step


def count(r):
    yield step('count-objects', '-vH')
    seed(r)
    yield step('count-objects')
    yield step('count-objects', '--verbose')
    # Each loose-object lookup tries the index, as does the local pack sum.
    minimum = 1024 + len(r.setup('rev-parse', 'HEAD').strip())
    pack = r.write('.git/objects/pack/fake.pack', b'')
    for size in (0, minimum - 1, minimum):
        index = r.write('.git/objects/pack/fake.idx', bytes(size))
        yield step('count-objects', '-v')
        assert index.stat().st_size == size
        index.unlink()
    pack.unlink()
    r.setup('pack-objects', '--all', '.git/objects/pack/pack')
    yield step('count-objects', '-v')
    r.setup('prune-packed')
    yield step('count-objects', '-Hv')
    r.write('.git/objects/aa/other', b'not an object')
    r.write('.git/objects/pack/stray.keep', b'kept')
    r.write('.git/objects/pack/another.idx', b'index')
    yield step('count-objects', '--human-readable', '--verbose')


def prune(r):
    seed(r)
    r.write('staged', b'protected by index\n')
    r.setup('add', 'staged')
    loose = r.setup('hash-object', '-w', '--stdin', data=b'orphan\n').strip().decode()
    outside = r.setup('hash-object', '-w', '--stdin', data=b'extra tip\n').strip().decode()
    # Recent objects protect all their dependencies, even an older loose blob.
    dep = r.setup('hash-object', '-w', '--stdin', data=b'old dependency').strip()
    dep_path = r.root / '.git/objects' / dep[:2].decode() / dep[2:].decode()
    os.utime(dep_path, (1000000000, 1000000000))
    tree = r.setup('mktree', data=b'100644 blob ' + dep + b'\tf\n').strip().decode()
    tree_path = r.root / '.git/objects' / tree[:2] / tree[2:]
    os.utime(tree_path, (1900000000, 1900000000))
    yield step('prune', '--expire')
    yield step('prune', '--expire=now', '--no-expire')
    yield step('prune', '--dry-run', '--expire', '2.weeks.ago', '--exclude-promisor-objects', outside, loose)
    yield step('prune', '--expire=2.weeks.ago', outside, loose)
    assert dep_path.exists() and tree_path.exists()
    yield step('prune', '-n', '--expire=never')
    yield step('prune', '-n', '--expire=now', outside)
    yield step('prune', '--verbose', '--expire=now', outside)
    assert not (r.root / '.git/objects' / loose[:2] / loose[2:]).exists()
    assert r.setup('cat-file', 'blob', outside) == b'extra tip\n'
    r.setup('fsck', '--full')
    yield step('prune')
    yield step('fsck', '--full')


def prune_dry_packed_only(r):
    seed(r)
    r.setup('repack', '-adq')
    assert r.setup('count-objects').startswith(b'0 objects')
    index = r.root / '.git/index'
    saved = index.read_bytes()
    r.write('.git/index', b'not an index')
    yield step('prune', '-n')
    assert index.read_bytes() == b'not an index'
    r.write('.git/index', saved)
    pack_index, = (r.root / '.git/objects/pack').glob('*.idx')
    packed = pack_index.read_bytes()
    pack_index.chmod(0o644)
    pack_index.write_bytes(packed[:-1] + bytes([packed[-1] ^ 1]))
    yield step('prune', '-n')
    pack_index.write_bytes(packed)


def prune_packed(r):
    seed(r)
    yield step('prune-packed', '-n')
    digest = r.setup('pack-objects', '--all', '.git/objects/pack/pack').strip().decode()
    keep = r.write('.git/objects/pack/pack-' + digest + '.keep', b'other writer\n')
    oid = r.setup('hash-object', '-w', '--stdin', data=b'not in pack').strip().decode()
    loose = r.root / '.git/objects' / oid[:2] / oid[2:]
    yield step('prune-packed', '-qn')
    yield step('prune-packed', '--quiet')
    assert loose.is_file() and keep.read_bytes() == b'other writer\n'
    yield step('count-objects', '-v')
    r.setup('fsck', '--full')
    r.write('a', b'new content\n')
    r.setup('commit', '-qam', 'second')
    r.setup('pack-objects', '--all', '.git/objects/pack/pack')
    yield step('prune-packed')
    yield step('count-objects', '-v')
    r.setup('fsck', '--full')


def verify(r):
    seed(r)
    for i in range(4):
        r.write('a', b'file contents\n' * 400 + bytes([i]))
        r.setup('commit', '-qam', str(i))
    digest = r.setup('pack-objects', '--all', '--delta-base-offset', '../verify').strip().decode()
    stem = '../verify-' + digest
    yield step('verify-pack', stem)
    yield step('verify-pack', '-v', stem + '.idx')
    yield step('verify-pack', '--stat-only', stem + '.pack')
    yield step('verify-pack', '-vs', '--', stem)
    idx = r.root / (stem + '.idx')
    data = idx.read_bytes()
    idx.unlink()
    r.write(stem + '.idx', data[:-1] + bytes([data[-1] ^ 1]))
    yield step('verify-pack', '-v', stem)
    idx.write_bytes(data)
    algo = r.setup('rev-parse', '--show-object-format').strip().decode()
    r.cwd = r.base
    r.env['GIT_CEILING_DIRECTORIES'] = str(r.base.parent)
    try:
        yield step('verify-pack', '-v', '--object-format=' + algo, idx.name)
    finally:
        r.cwd = r.root
    rev = r.root / (stem + '.rev')
    if rev.exists():
        data = rev.read_bytes()
        rev.unlink()
        r.write(stem + '.rev', data[:-1] + bytes([data[-1] ^ 1]))
        yield step('verify-pack', '-v', stem)
        rev.write_bytes(data)
    pack = r.root / (stem + '.pack')
    data = pack.read_bytes()
    pack.unlink()
    r.write(stem + '.pack', data[:-8])
    yield step('verify-pack', '--stat-only', stem + '.idx')


def reverse_reader(r):
    seed(r)
    r.setup('-c', 'pack.writeReverseIndex=true', 'repack', '-adn')
    rev, = (r.root / '.git/objects/pack').glob('*.rev')
    good = rev.read_bytes()
    rev.chmod(0o644)
    oid = r.setup('rev-parse', 'HEAD')
    for bad in (good[:5], good[:-1], b'XXXX' + good[4:], good[:7] + b'\x03' + good[8:],
                good[:11] + b'\x03' + good[12:]):
        rev.write_bytes(bad)
        yield step('cat-file', '--batch-check=%(objectsize:disk)', data=oid + oid)
        assert rev.read_bytes() == bad
    rev.write_bytes(good)
    r.setup('fsck', '--full')


def fsck_settings(r):
    seed(r)
    r.write('skip', b'# comment\n\n' + r.setup('rev-parse', 'HEAD').strip() + b' # commit\n')
    yield step('-c', 'fsck.skipList=skip', 'fsck')
    r.write('skip', r.setup('rev-parse', '--short', 'HEAD'))
    for setting in ('skipList=skip', 'skipList=absent', 'skipList', 'unterminatedHeader=warn', 'unknown=ignore'):
        yield step('-c', 'fsck.' + setting, 'fsck')


def pack_missing_base(r):
    # A negative tree promises the receiver already has the blobs. They need
    # not be locally readable unless they are actually chosen as delta bases.
    blob = r.setup('hash-object', '-w', '--stdin', data=b'base').strip()
    def tree(names):
        return r.setup('mktree', data=b''.join(b'100644 blob '+blob+b'\t'+name+b'\n' for name in names))
    base = tree((b'a', b'b'))
    tip = tree((b'x', b'y'))
    path = r.root/'.git/objects'/blob[:2].decode()/blob[2:].decode()
    path.unlink()
    yield step('pack-objects', '--thin', '--stdout', '--revs', data=tip+b'^'+base)
    r.setup('hash-object', '-w', '--stdin', data=b'base')


def pack_trace_bytes(r):
    import json
    from pathlib import Path
    from tempfile import TemporaryDirectory
    seed(r)
    oid = r.setup('rev-parse', 'HEAD:a')
    with TemporaryDirectory() as directory:
        for destination in ('--stdout', 'named'):
            trace = Path(directory)/destination
            r.env['GIT_TRACE2_EVENT'] = str(trace)
            yield step('pack-objects', '--quiet', destination, data=oid)
            del r.env['GIT_TRACE2_EVENT']
            sizes = [int(event['value']) for event in map(json.loads, trace.read_bytes().splitlines())
                     if event.get('key') == 'write_pack_file/wrote_bytes']
            assert sizes == [len(r.setup('pack-objects', '--stdout', data=oid))], sizes
    yield step('pack-objects', 'rejected', '--stdin', data=oid)
    yield step('pack-objects', '--name-hash-version=0', 'rejected', data=oid)


def fsck(r):
    seed(r)
    yield step('fsck', '--full', '--strict')
    r.setup('tag', '-am', 'release', 'v1')
    yield step('fsck', '--root', '--tags')
    r.setup('repack', '-ad')
    r.setup('multi-pack-index', 'write')
    yield step('fsck', '--no-full')
    yield step('fsck', '--connectivity-only')
    r.write('staged', b'index only\n')
    r.setup('add', 'staged')
    body = b'lost\0blob\n'
    oid = r.setup('hash-object', '-w', '--stdin', data=body).strip().decode()
    yield step('fsck', '--unreachable')
    yield step('fsck', '--full', '--no-dangling')
    yield step('fsck', '--lost-found')
    assert (r.root / '.git/lost-found/other' / oid).read_bytes() == body


def special_file(name, key, payload=None):
    def scenario(r):
        seed(r)
        if payload is None:
            entry = b'040000 tree ' + r.setup('rev-parse', 'HEAD^{tree}').strip()
        else:
            entry = b'100644 blob ' + r.setup('hash-object', '-w', '--stdin', data=payload).strip()
        r.setup('mktree', data=entry + b'\t' + name + b'\n')
        yield step('fsck', '--full')
        for level in ('error', 'warn', 'ignore'):
            yield step('-c', f'fsck.{key}={level}', 'fsck', '--full')
    return scenario


def promised(r):
    seed(r)
    ids = r.setup('rev-parse', 'HEAD', 'HEAD^{tree}')
    pack = r.setup('pack-objects', '.git/objects/pack/pack', data=ids).strip().decode()
    r.setup('prune-packed')
    blob = r.setup('rev-parse', 'HEAD:a').strip().decode()
    loose = r.root / '.git/objects' / blob[:2] / blob[2:]
    loose.unlink()
    r.setup('config', 'remote.origin.promisor', 'true')
    # Neither the configuration nor the marker alone promises the blob.
    yield step('fsck', '--full')
    marker = r.write(f'.git/objects/pack/pack-{pack}.promisor', b'')
    yield step('fsck', '--full', '--strict')
    yield step('fsck', '--connectivity-only')
    yield step('fsck', '--no-full')
    r.setup('config', 'remote.origin.promisor', 'false')
    yield step('fsck', '--full')
    r.setup('config', 'remote.origin.partialclonefilter', 'blob:none')
    yield step('fsck', '--full')
    # A new loose commit is not part of the promisor pack. Its private
    # missing dependency must still be reported.
    r.write('a', b'local replacement\n')
    r.setup('commit', '-qam', 'local')
    local = r.setup('rev-parse', 'HEAD:a').strip().decode()
    (r.root / '.git/objects' / local[:2] / local[2:]).unlink()
    yield step('fsck', '--full')
    yield step('fsck', '--connectivity-only')
    assert marker.exists() and not loose.exists()


def missing(r):
    oid = r.setup('hash-object', '-w', '--stdin', data=b'xyz').strip().decode()
    loose = r.root / '.git/objects' / oid[:2] / oid[2:]
    original = loose.read_bytes()
    loose.chmod(0o644)
    loose.write_bytes(original + b'extra garbage\n')
    yield step('fsck')
    loose.write_bytes(original)
    wrong = loose.rename(loose.with_name('f' * len(loose.name)))
    yield step('fsck')
    wrong.unlink()
    seed(r)
    oid = r.setup('rev-parse', 'HEAD:a').strip().decode()
    (r.root / '.git/objects' / oid[:2] / oid[2:]).unlink()
    yield step('fsck', '--full')
    yield step('fsck', '--connectivity-only')
    yield step('fsck', '--name-objects')
    yield step('fsck', '--name-objects', 'HEAD')


def named(r):
    r.setup('config', 'core.logAllRefUpdates', 'false')
    r.write('dir/a', b'old\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'first')
    blob = r.setup('rev-parse', 'HEAD:dir/a').strip().decode()
    for msg in ('second', 'third', 'fourth'):
        r.write('dir/a', msg.encode())
        r.setup('commit', '-qam', msg)
        if msg == 'second':
            r.setup('tag', 'early')
    (r.root / '.git/objects' / blob[:2] / blob[2:]).unlink()
    yield step('fsck', '--name-objects')
    yield step('fsck', '--name-objects', 'HEAD')
    yield step('fsck', '--connectivity-only', '--name-objects', 'HEAD')


def strict(r):
    seed(r)
    blob = bytes.fromhex(r.setup('rev-parse', 'HEAD:a').decode().strip())
    tree = b'0100644 a\0' + blob
    oid = r.setup('hash-object', '-t', 'tree', '--literally', '-w', '--stdin', data=tree).strip().decode()
    yield step('fsck', '--full')
    yield step('fsck', '--strict')
    yield step('-c', 'fsck.zeroPaddedFilemode=ignore', 'fsck', '--strict')
    (r.root / '.git/objects' / oid[:2] / oid[2:]).unlink()
    for name in (b'.gitmodules', b'.gitattributes .', '.\u200cgitignore'.encode(), b'.mailmap'):
        entry = b'120000 blob ' + blob.hex().encode() + b'\t' + name + b'\n'
        oid = r.setup('mktree', data=entry).strip().decode()
        yield step('fsck', '--full')
        (r.root / '.git/objects' / oid[:2] / oid[2:]).unlink()
    attributes = r.setup('hash-object', '-w', '--stdin', data=b'x' * 2048 + b'\n').strip()
    tree = r.setup('mktree', data=b'100644 blob ' + attributes + b'\t.gitattributes\n').strip()
    yield step('fsck', '--no-dangling')
    for raw in (tree, attributes):
        oid = raw.decode()
        (r.root / '.git/objects' / oid[:2] / oid[2:]).unlink()


def worktree_roots(r):
    seed(r)
    r.setup('worktree', 'add', '--detach', '../linked')
    r.write('../linked/side', b'staged in linked checkout\n')
    r.setup('-C', '../linked', 'add', 'side')
    yield step('fsck', '--full', '--unreachable')
    r.setup('-C', '../linked', 'commit', '-qm', 'detached')
    yield step('fsck', '--no-reflogs', '--unreachable')
    r.setup('-C', '../linked', 'reset', '--hard', 'HEAD^')
    yield step('fsck', '--full')
    yield step('fsck', '--no-reflogs')
    r.write('../linked/extra', b'linked only\n')
    r.setup('-C', '../linked', 'add', 'extra')
    blob = r.setup('-C', '../linked', 'rev-parse', ':extra').strip().decode()
    (r.root / '.git/objects' / blob[:2] / blob[2:]).unlink()
    yield step('fsck', '--name-objects')


def maintenance_rerere(r):
    seed(r)
    width = len(r.setup('rev-parse', 'HEAD').strip())
    query = ('maintenance', 'is-needed', '--auto', '--task=rerere-gc')
    run = ('maintenance', 'run', '--auto', '--task=rerere-gc')
    setting = 'maintenance.rerere-gc.auto='
    yield step(*query)
    yield step('-c', setting + '-1', *query)
    yield step(*run)
    cache = r.root / '.git/rr-cache'
    sampled = cache / ('17' + '1' * (width - 2))
    other = cache / ('27' + '2' * (width - 2))
    for directory in (sampled, other):
        directory.mkdir(parents=True)
        pre = directory / 'preimage'
        pre.write_bytes(b'unresolved\n')
        os.utime(pre, (1000000000, 1000000000))
    yield step(*query)
    for limit in ('0', '256', '257'):
        yield step('-c', setting + limit, *query)
    yield step(*run)
    assert sampled.is_dir() and other.is_dir()
    pre = sampled / 'preimage.1'
    pre.write_bytes(b'another variant\n')
    os.utime(pre, (1000000000, 1000000000))
    yield step(*query)
    lock = r.root / '.git/MERGE_RR.lock'
    lock.write_bytes(b'busy')
    yield step(*run)
    assert lock.read_bytes() == b'busy' and pre.exists()
    lock.unlink()
    yield step(*run)
    assert not sampled.exists() and not other.exists()
    yield step(*query)
    sampled.mkdir()
    post = sampled / 'postimage'
    post.write_bytes(b'resolved\n')
    os.utime(post, (1000000000, 1000000000))
    manual = ('maintenance', 'run', '--task=rerere-gc')
    yield step('-c', 'gc.rerereResolved=never', *manual)
    assert post.exists()
    yield step(*manual)
    assert not sampled.exists()


def maintenance_refs(r):
    seed(r)
    for ref in ('refs/tags/tag', 'refs/prefetch/remotes/origin/main', 'refs/remotes/origin/main',
                'refs/remotes/other/main', 'refs/remotes/other/branch/HEAD'):
        r.setup('update-ref', ref, 'HEAD')
    r.setup('symbolic-ref', 'refs/remotes/origin/HEAD', 'refs/remotes/origin/main')
    cmd = ('for-each-ref', '--format=delete %(refname)')
    yield step(*cmd, 'refs/prefetch', 'refs/tags', 'refs/remotes', '--exclude=refs/remotes/*/HEAD')
    yield step(*cmd, '--exclude', 'refs/remotes/origin', '--exclude=refs/tags', '--count=4')
    yield step(*cmd, '--exclude=refs/remotes/**/HEAD', '--start-after=refs/heads/main')
    yield step(*cmd, '--exclude=refs/remotes', '--no-exclude')
    yield step(*cmd, '--exclude=refs/tags', '--start-after=refs/heads/main', 'refs/remotes')


def fetch_graph(r):
    seed(r)
    base = r.setup('rev-parse', 'HEAD').strip()
    r.setup('clone', '-q', '--no-local', '.', '../source')
    r.setup('remote', 'add', 'origin', '../source')
    r.setup('commit', '--allow-empty', '-qm', 'local')
    local = r.setup('rev-parse', 'HEAD').strip()
    directory = r.root / '.git/objects/info/commit-graphs'
    chain = directory / 'commit-graph-chain'
    def contents():
        result = set()
        for line in chain.read_text().splitlines():
            data = (directory / f'graph-{line}.graph').read_bytes()
            i = next(i for i in range(8, 8 + data[6] * 12, 12) if data[i:i + 4] == b'OIDL')
            start = int.from_bytes(data[i + 4:i + 12], 'big')
            end = int.from_bytes(data[i + 16:i + 24], 'big')
            width = len(base) // 2
            result.update(data[p:p + width].hex().encode() for p in range(start, end, width))
        r.setup('commit-graph', 'verify')
        return result
    fetch = ('-c', 'fetch.writeCommitGraph=true', 'fetch', '-q', 'origin')
    r.setup('-C', '../source', 'commit', '--allow-empty', '-qm', 'first')
    first = r.setup('-C', '../source', 'rev-parse', 'HEAD').strip()
    yield step(*fetch)
    assert contents() == {base, local, first}
    r.setup('commit', '--allow-empty', '-qm', 'unrelated')
    r.setup('-C', '../source', 'commit', '--allow-empty', '-qm', 'second')
    second = r.setup('-C', '../source', 'rev-parse', 'HEAD').strip()
    yield step(*fetch)
    assert contents() == {base, local, first, second}
    before = chain.stat()
    yield step(*fetch)
    assert (before.st_ino, before.st_mtime_ns) == (chain.stat().st_ino, chain.stat().st_mtime_ns)


def write_graph(r):
    seed(r)
    r.setup('tag', '-am', 'first', 'v1')
    yield step('commit-graph', 'write', '--reachable')
    r.setup('commit-graph', 'verify')
    r.write('a', b'next\n')
    r.setup('commit', '-qam', 'next')
    oid = r.setup('rev-parse', 'HEAD')
    for limit in (0, 1):
        yield step('commit-graph', 'write', '--reachable', '--changed-paths', f'--max-new-filters={limit}')
        r.setup('commit-graph', 'verify')
    yield step('-c', 'commitGraph.maxNewFilters=1', 'commit-graph', 'write', '--reachable', '--changed-paths')
    r.setup('commit-graph', 'verify')
    yield step('commit-graph', 'write', '--stdin-commits', '--append', '--changed-paths', data=oid)
    r.setup('commit-graph', 'verify')
    r.setup('repack', '-ad')
    yield step('-c', 'commitGraph.generationVersion=1', 'commit-graph', 'write')
    r.setup('commit-graph', 'verify')
    yield step('commit-graph', 'verify')
    graph = r.root / '.git/objects/info/commit-graph'
    graph.unlink()
    r.setup('replace', 'HEAD', 'HEAD^')
    yield step('commit-graph', 'write', '--reachable')
    assert graph.is_file()
    r.setup('--no-replace-objects', 'commit-graph', 'verify')
    expected = r.setup('--no-replace-objects', '-c', 'core.commitGraph=false', 'rev-list', 'HEAD')
    assert r.setup('--no-replace-objects', '-c', 'core.commitGraph=true', 'rev-list', 'HEAD') == expected


def bloom_reuse(r):
    import json
    from pathlib import Path
    from tempfile import TemporaryDirectory
    seed(r)
    for i in range(3):
        r.write(f'd/file{i}', str(i).encode())
        r.setup('add', 'd')
        r.setup('commit', '-qm', f'change {i}')
    r.env['GIT_TEST_BLOOM_SETTINGS_NUM_HASHES'] = '9'
    r.env['GIT_TEST_BLOOM_SETTINGS_BITS_PER_ENTRY'] = '15'
    for version, computed, reused, upgraded in ((1, 2, 2, 0), (1, 2, 2, 0), (1, 0, 4, 0), (2, 0, 0, 4)):
        with TemporaryDirectory() as directory:
            trace = Path(directory) / 'filters.trace'
            r.env['GIT_TRACE2_EVENT'] = str(trace)
            args = ['-c', f'commitGraph.changedPathsVersion={version}', 'commit-graph', 'write',
                    '--reachable', '--changed-paths']
            if version == 1:
                args.append('--max-new-filters=2')
            yield step(*args)
            del r.env['GIT_TRACE2_EVENT']
            r.env.pop('GIT_TEST_BLOOM_SETTINGS_NUM_HASHES', None)
            r.env.pop('GIT_TEST_BLOOM_SETTINGS_BITS_PER_ENTRY', None)
            data = {event['key']: event['value'] for event in map(json.loads, trace.read_bytes().splitlines())
                    if event.get('category') in ('bloom', 'commit-graph') and 'key' in event}
            assert data['settings']['num_hashes'] == 9 and data['settings']['bits_per_entry'] == 15, data
            assert tuple(int(data[key]) for key in ('filter-computed', 'filter-not-computed', 'filter-upgraded')) == (
                computed, reused, upgraded), data
        r.setup('commit-graph', 'verify')
        assert r.setup('log', '--format=%H', '--', 'd') == r.setup('-c', 'core.commitGraph=false', 'log', '--format=%H', '--', 'd')


def write_split(r):
    seed(r)
    for i in range(2):
        yield step('commit-graph', 'write', '--reachable', '--split=no-merge', '--changed-paths')
        r.setup('commit-graph', 'verify')
        r.write('a', f'{i}\n'.encode())
        r.setup('commit', '-qam', str(i))
    layers = r.root / '.git/objects/info/commit-graphs'
    for name, epoch in [('expired', 1546362000), ('recent', 1546362001)]:
        path = layers / f'{name}.graph'
        path.touch()
        os.utime(path, (epoch, epoch))
    yield step('commit-graph', 'write', '--reachable', '--split', '--expire-time=2019-01-01 12:00 -05:00')
    r.setup('commit-graph', 'verify')
    assert not (layers / 'expired.graph').exists()
    assert (layers / 'recent.graph').is_file()
    assert len(list(layers.glob('graph-*.graph'))) == 3
    r.setup('commit', '--allow-empty', '-qm', 'cleanup')
    yield step('commit-graph', 'write', '--reachable', '--split')
    r.setup('commit-graph', 'verify')
    assert not (layers / 'recent.graph').exists()
    yield step('commit-graph', 'verify')


def write_layout(r):
    seed(r)
    r.setup('commit-graph', 'write', '--reachable')
    r.write('a', b'graph tip\n')
    r.setup('commit', '-qam', 'graph tip')
    yield step('commit-graph', 'write', '--reachable', '--split=no-merge')
    r.setup('commit-graph', 'verify')
    yield step('commit-graph', 'write', '--reachable')
    r.setup('commit-graph', 'verify')
    path = r.write('.git/objects/info/commit-graph.lock', b'other writer\n')
    yield step('commit-graph', 'write', '--reachable')
    assert path.read_bytes() == b'other writer\n'


def cruft(r):
    seed(r)
    # The sidecar contains the checksum of the compressed pack. Compare it
    # byte-for-byte using stored blocks; upkeep_storage also checks deflate.
    r.setup('config', 'pack.compression', '0')
    oid = r.setup('hash-object', '-w', '--stdin', data=b'single unreachable blob').strip().decode()
    path = r.root / '.git/objects' / oid[:2] / oid[2:]
    os.utime(path, (1600000000, 1600000000))
    yield step('repack', '--cruft', '-dn')
    r.setup('fsck', '--full')
    # fori deliberately keeps the loose copy, with its age, beside the cruft pack.
    assert not path.exists() or path.stat().st_mtime == 1600000000
    assert r.setup('cat-file', 'blob', oid) == b'single unreachable blob'
    yield step('repack', '--cruft', '-dn')
    yield step('fsck', '--unreachable')


def repack(r):
    seed(r)
    yield step('repack', '-adn')
    r.setup('fsck', '--full')
    r.write('a', b'new version\n')
    r.setup('commit', '-qam', 'second')
    yield step('repack', '-nd')
    r.setup('fsck', '--full')
    yield step('repack', '-Adln')
    r.setup('fsck', '--full')
    yield step('fsck', '--full')
    oid = r.setup('hash-object', '-w', '--stdin', data=b'loosen from pack')
    r.setup('pack-objects', '.git/objects/pack/pack', data=oid)
    r.setup('prune-packed')
    yield step('repack', '-Adn')
    r.setup('fsck', '--full')
    assert r.setup('cat-file', 'blob', oid.strip().decode()) == b'loosen from pack'
    yield step('fsck', '--unreachable')


def repack_loosen_age(r):
    seed(r)
    data = b'only in the old pack'
    oid = r.setup('hash-object', '-w', '--stdin', data=data).strip().decode()
    pack = r.setup('pack-objects', '.git/objects/pack/pack', data=(oid + '\n').encode()).strip().decode()
    r.setup('prune-packed')
    old_pack = r.root / '.git/objects/pack' / f'pack-{pack}.pack'
    old_loose = r.root / '.git/objects' / oid[:2] / oid[2:]
    os.utime(old_pack, (1600000000, 1600000000))
    assert not old_loose.exists()
    yield step('repack', '-Adn')
    assert old_loose.stat().st_mtime == 1600000000
    assert not old_pack.exists()
    assert r.setup('cat-file', 'blob', oid) == data


def incremental_packed_tip(graph):
    def scenario(r):
        seed(r)
        parent = r.setup('rev-parse', 'HEAD').strip()
        r.write('a', b'only the packed tip uses this tree\n')
        r.setup('commit', '-qam', 'tip')
        tree = r.setup('rev-parse', 'HEAD^{tree}').strip().decode()
        directory = r.root / '.git/objects/pack'
        r.setup('pack-objects', '.git/objects/pack/pack', data=r.setup('rev-parse', 'HEAD'))
        r.setup('prune-packed')
        r.setup('read-tree', '--empty')
        if graph:
            r.setup('commit-graph', 'write', '--reachable')
        yield step('repack', '-dn')
        ids = {row.split()[1] for idx in directory.glob('*.idx')
               for row in r.setup('show-index', data=idx.read_bytes()).splitlines()}
        assert parent in ids
        assert tree.encode() not in ids
        assert (r.root / '.git/objects' / tree[:2] / tree[2:]).is_file()
    return scenario


def local_repack(r):
    seed(r)
    r.setup('repack', '-adn')
    directory = r.root / '.git/objects/pack'
    alternate = r.base / 'borrowed'
    alternate.mkdir()
    directory.rename(alternate / 'pack')
    directory.mkdir()
    r.write('.git/objects/info/alternates', os.fsencode(alternate) + b'\n')
    r.write('a', b'local version\n')
    r.setup('commit', '-qam', 'second')
    local = set(r.setup('rev-list', '--objects', '--no-object-names', 'HEAD', '^HEAD^').splitlines())
    # The pack checksum names the encoding; compare the actual indexed IDs.
    yield step('repack', '-n', '--local')
    index, = directory.glob('*.idx')
    rows = r.setup('show-index', data=index.read_bytes()).splitlines()
    assert {row.split()[1] for row in rows} == local
    r.setup('fsck', '--full')
    yield step('repack', '-an', '--local', '--no-local')
    all_ids = set(r.setup('rev-list', '--objects', '--no-object-names', 'HEAD').splitlines())
    assert any({row.split()[1] for row in r.setup('show-index', data=idx.read_bytes()).splitlines()} == all_ids
               for idx in directory.glob('*.idx'))
    r.setup('fsck', '--full')


def bitmap_errors(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'second')
    directory = r.root / '.git/objects/pack'
    r.setup('pack-objects', '.git/objects/pack/pack', data=r.setup('rev-parse', 'HEAD'))
    before = set(directory.iterdir())
    yield step('multi-pack-index', 'write', '--bitmap')
    assert set(directory.iterdir()) == before
    for cmd in (('repack', '-adbn'), ('multi-pack-index', 'write', '--bitmap')):
        r.setup(*cmd)
        bitmap, = directory.glob('*.bitmap')
        data = bitmap.read_bytes()
        bitmap.chmod(0o644)
        bitmap.write_bytes(data[:-1] + bytes([data[-1] ^ 1]))
        yield step('fsck')
        bitmap.unlink()


def midx(r):
    yield step('multi-pack-index', '--object-dir=.', 'write')
    yield step('multi-pack-index', '--object-dir', 'missing', 'verify')
    yield step('multi-pack-index', '--object-dir=', 'verify')
    yield step('multi-pack-index', '--object-dir=.', '--no-object-dir', 'verify')
    assert not (r.root / 'pack').exists() and not (r.root / 'missing').exists()
    yield step('multi-pack-index', 'verify')
    yield step('multi-pack-index', 'write')
    # A real zero-object pack is distinct from no pack at all.
    stem = '.git/objects/pack/pack'
    r.setup('pack-objects', stem, data=b'')
    directory = r.root / '.git/objects/pack'
    before = set(directory.iterdir())
    for extra in [(), ('--bitmap',)]:
        yield step('multi-pack-index', 'write', *extra)
        assert set(directory.iterdir()) == before
    seed(r)
    digest = r.setup('pack-objects', '--all', stem).strip().decode()
    stale = r.write('.git/objects/pack/multi-pack-index-abc.rev', b'')
    yield step('multi-pack-index', '--object-dir=.git/objects', 'write')
    assert not stale.exists()
    path = directory / 'multi-pack-index'
    os.utime(path, (1000000000, 1000000000))
    previous = path.stat()
    yield step('multi-pack-index', 'write')
    assert path.stat().st_ino == previous.st_ino and path.stat().st_mtime_ns == previous.st_mtime_ns
    broken = bytearray(path.read_bytes())
    broken[-1] ^= 1
    path.write_bytes(broken)
    yield step('multi-pack-index', 'write')
    r.setup('multi-pack-index', 'verify')
    yield step('multi-pack-index', 'verify')
    r.write('a', b'another commit\n')
    r.setup('commit', '-qam', 'next')
    r.setup('pack-objects', '--all', stem)
    yield step('multi-pack-index', 'write', '--preferred-pack=pack-' + digest + '.idx')
    r.setup('multi-pack-index', 'verify')
    r.setup('prune-packed')
    r.setup('fsck', '--full')
    yield step('multi-pack-index', '--object-dir=.git/objects', 'verify')
    yield step('fsck', '--full')
    original = path.read_bytes()
    for offset in (0, 4, 5, 6, 12, 24, 36, 48, -1):
        broken = bytearray(original)
        broken[offset] ^= 32
        path.write_bytes(broken)
        yield step('multi-pack-index', 'verify')
    path.write_bytes(original)


def offset_tables(r):
    seed(r)
    ids = r.setup('rev-list', '--objects', '--no-object-names', '--all')
    for n, limit in enumerate(('0x0', '014', '12', '0x40', '2147483647')):
        option = '--index-version=2,' + limit
        prefix = 'offset-' + str(n)
        digest = r.setup('pack-objects', option, prefix, data=ids).strip().decode()
        pack = r.root / f'{prefix}-{digest}.pack'
        index = pack.with_suffix('.idx')
        output = prefix + '.idx'
        yield step('index-pack', option, '-o', output, pack.name)
        assert index.read_bytes() == (r.root / output).read_bytes()
        # Git can force every row indirect, but its reader assumes the
        # first offset (12) always fits inline. Compare bytes only for 0.
        if limit != '0x0':
            r.setup('verify-pack', index.name)
            yield step('index-pack', '--verify', pack.name)
    for limit in ('', '0x80000000', '08'):
        yield step('pack-objects', '--index-version=2,' + limit, 'invalid', data=ids)
        assert not list(r.root.glob('invalid-*'))


def midx_reader(r):
    import hashlib
    seed(r)
    r.setup('repack', '-adn', '--write-midx')
    path = r.root / '.git/objects/pack/multi-pack-index'
    data = path.read_bytes()
    path.chmod(0o644)
    fanout = b''.join((i << 24).to_bytes(4, 'big') for i in range(255)) + (3).to_bytes(4, 'big')
    for name, replacement in ((b'OIDF', bytes(1000)), (b'OIDL', b'abcd'), (b'PNAM', b'peff'),
                              (b'PNAM', b'foo.pack\0'), (b'OOFF', bytes(4)), (b'OIDF', fanout)):
        path.write_bytes(replace_chunk(data, name, replacement, header=12))
        yield step('-c', 'core.multiPackIndex=false', 'log', '--format=%H')
        yield step('-c', 'core.multiPackIndex=true', 'log', '--format=%H')
    bad = bytearray(data)
    bad[5] = 2 if data[5] == 1 else 1
    path.write_bytes(bad)
    yield step('log', '-1', '--format=%H')
    for size in (0, 11, 12 + hashlib.new(r.algo).digest_size - 1):
        path.write_bytes(data[:size])
        yield step('log', '-1', '--format=%H')
        assert path.read_bytes() == data[:size]
    path.write_bytes(data)
    r.setup('multi-pack-index', 'verify')


def garbage_collect(r):
    seed(r)
    # Different valid pack layouts have different names. The randomized
    # tests compare the default server inventory against each actual pack.
    r.setup('config', 'repack.updateServerInfo', 'false')
    r.setup('config', 'gc.reflogExpire', 'never')
    r.setup('config', 'gc.reflogExpireUnreachable', 'never')
    old = r.setup('hash-object', '-w', '--stdin', data=b'unreachable').strip().decode()
    path = r.root / '.git/objects' / old[:2] / old[2:]
    os.utime(path, (1000000000, 1000000000))
    yield step('gc', '--auto')
    assert path.exists()
    pid = r.write('.git/gc.pid', b'1234 other-machine')
    yield step('gc', '--no-detach')
    assert pid.read_bytes() == b'1234 other-machine'
    os.utime(pid, (1000000000, 1000000000))
    log = r.write('.git/gc.log', b'previous failure\n')
    yield step('gc', '--detach')
    assert log.exists()
    yield step('gc', '--cruft', '--no-detach')
    assert not log.exists() and not pid.exists() and not path.exists()
    r.setup('fsck', '--full')
    r.setup('commit-graph', 'verify')
    r.setup('hash-object', '-w', '--stdin', data=b'prune immediately')
    yield step('gc', '--aggressive', '--no-cruft', '--prune=now', '-q')
    r.setup('fsck', '--full')


def gc_expiry(r):
    seed(r)
    r.setup('config', 'repack.updateServerInfo', 'false')
    r.write('a', b'expiring history\n')
    r.setup('commit', '-qam', 'old')
    orphan = r.setup('rev-parse', 'HEAD').strip().decode()
    r.setup('reset', '--hard', 'HEAD^')
    assert r.setup('rev-parse', 'ORIG_HEAD').strip().decode() == orphan
    r.setup('config', 'gc.reflogExpire', 'all')
    yield step('gc', '--prune=now', '--no-detach')
    assert r.call(r.git, ['cat-file', '-e', orphan])[0] != 0
    r.setup('fsck', '--full')


def register(r):
    seed(r)
    file = '--config-file=.git/registered'
    yield step('maintenance', 'register', file)
    assert r.setup('config', '--get', 'maintenance.strategy') == b'incremental\n'
    assert r.setup('config', '--get', 'maintenance.auto') == b'false\n'
    assert r.setup('config', '--file=.git/registered', '--get', 'maintenance.repo').strip() == os.fsencode(r.root.resolve())
    yield step('maintenance', 'unregister', file)
    yield step('maintenance', 'unregister', '--force', file)


def maintain_refs(r):
    seed(r)
    r.setup('branch', 'topic')
    r.setup('tag', 'saved')
    r.setup('config', 'repack.updateServerInfo', 'false')
    task = ('maintenance', 'run', '--no-detach')
    yield step('maintenance', '-h')
    yield step('maintenance')
    yield step('maintenance', 'bogus')
    yield step(*task, '--task=unknown')
    yield step(*task, '--task=gc', '--task=gc')
    yield step(*task, '--schedule=annually')
    yield step(*task, '--schedule=daily', '--auto')
    yield step(*task, '--task=pack-refs', '--schedule=daily')
    yield step('-c', 'maintenance.strategy=unknown', *task)
    yield step(*task, '--task=pack-refs')
    yield step(*task, '--task=reflog-expire')
    yield step(*task, '--task=gc', '--auto')
    lock = r.write('.git/objects/maintenance.lock', b'held')
    yield step(*task, '--task=gc')
    assert lock.read_bytes() == b'held'
    lock.unlink()
    yield step(*task, '--task=gc')
    r.setup('fsck', '--full')
    r.setup('commit-graph', 'verify')


def expire_private_log(r):
    r.setup('init', '-q', '--ref-format=files', '--object-format=' + r.algo, 'side')
    r.setup('-C', 'side', 'commit', '--allow-empty', '-qm', 'record')
    r.setup('-C', 'side', 'worktree', 'add', '-qb', 'copy', '../linked')
    r.setup('-C', 'side', 'config', 'gc.reflogExpire', '2002-01-01')
    r.env['GIT_COMMITTER_DATE'] = '@1000000000 +0000'
    ref = 'refs/worktree/archive'
    locations = [('side', r.root / 'side/.git'), ('linked', r.root / 'side/.git/worktrees/linked')]
    for checkout, gitdir in locations:
        for log in (gitdir / 'logs').rglob('*'):
            if log.is_file():
                log.unlink()
        r.setup('-C', checkout, 'update-ref', '--create-reflog', ref, 'HEAD')
        tip = gitdir / ref
        tip.unlink()
        tip.parent.rmdir()
    yield step('-C', 'side', 'reflog', 'expire', '--all')
    for _, gitdir in locations:
        assert (gitdir / 'logs' / ref).read_bytes() == b''
        assert not (gitdir / ref).exists()


def maintain_auto(r):
    seed(r)
    r.setup('config', 'gc.auto', '6700')
    r.setup('config', 'maintenance.auto', 'true')
    task = ('maintenance', 'run', '--auto', '--no-quiet', '--no-detach')
    needed = ('maintenance', 'is-needed', '--auto')
    yield step('maintenance', 'is-needed')
    yield step(*needed)
    for name in ('gc', 'geometric-repack', 'commit-graph', 'loose-objects', 'incremental-repack', 'pack-refs'):
        yield step(*needed, '--task=' + name)
    yield step('-c', 'maintenance.loose-objects.auto=1', *needed, '--task=loose-objects')
    yield step(*task)
    r.setup('config', 'maintenance.commit-graph.auto', '1')
    yield step(*needed, '--task=commit-graph')
    yield step(*task)
    assert (r.root / '.git/objects/info/commit-graphs/commit-graph-chain').is_file()
    r.setup('commit-graph', 'verify')
    yield step(*needed, '--task=commit-graph')
    yield step(*task)

    # Do not dispatch a foreground task below its own auto threshold.
    import json
    from pathlib import Path
    from tempfile import TemporaryDirectory
    for count in (0, 20, 0):
        if count:
            r.setup('update-ref', '--stdin', data=b''.join(
                f'create refs/heads/auto-{n} HEAD\n'.encode() for n in range(count)))
        code, _, _ = r.call(r.git, [*needed, '--task=pack-refs'])
        assert code in (0, 1)
        with TemporaryDirectory() as directory:
            trace = Path(directory) / 'pack-refs.trace'
            r.env['GIT_TRACE2_EVENT'] = str(trace)
            yield step(*task, '--task=pack-refs')
            del r.env['GIT_TRACE2_EVENT']
            entries = [event for event in map(json.loads, trace.read_bytes().splitlines())
                       if event.get('event') == 'region_enter' and event.get('category') == 'maintenance foreground'
                       and event.get('label') == 'pack-refs']
        assert len(entries) == int(code == 0), (count, code, entries)


def commit_auto_fallback(r):
    seed(r)
    r.setup('config', '--unset', 'maintenance.auto')
    r.setup('config', 'maintenance.autoDetach', 'false')
    r.setup('config', 'maintenance.commit-graph.auto', '1')
    graph = r.root / '.git/objects/info/commit-graphs/commit-graph-chain'
    yield step('commit', '--allow-empty', '-qm', 'legacy disable')
    assert not graph.exists()
    yield step('-c', 'maintenance.auto=true', 'commit', '--allow-empty', '-qm', 'explicit enable')
    assert graph.is_file()
    r.setup('commit-graph', 'verify')


def maintain_graph(r):
    seed(r)
    task = ('maintenance', 'run', '--task=commit-graph', '--no-detach')
    yield step(*task, '--auto')
    lock = r.root / '.git/objects/maintenance.lock'
    lock.write_bytes(b'busy')
    yield step(*task)
    assert lock.read_bytes() == b'busy'
    lock.unlink()
    yield step(*task)
    r.setup('commit-graph', 'verify')
    r.setup('config', 'maintenance.commit-graph.auto', '1')
    r.setup('commit', '--allow-empty', '-qm', 'second')
    yield step(*task, '--auto')
    r.setup('commit-graph', 'verify')
    assert not lock.exists()


def stale_graph(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'middle')
    r.setup('tag', 'middle')
    r.setup('commit', '--allow-empty', '-qm', 'tip')
    r.setup('commit-graph', 'write', '--reachable')
    oid = r.setup('rev-parse', 'middle').strip().decode()
    path = r.root / '.git/objects' / oid[:2] / oid[2:]
    path.unlink()
    for paranoia in ('false', 'true'):
        r.env['GIT_COMMIT_GRAPH_PARANOIA'] = paranoia
        yield step('rev-list', 'middle')
        yield step('rev-list', '-1', 'middle')
        yield step('rev-list', 'HEAD')
        yield step('rev-parse', 'HEAD~2')
        yield step('rev-parse', 'HEAD^^')
        yield step('rev-parse', '--verify', 'HEAD~2')
        assert not path.exists()


def replace_chunk(data, name, replacement, header=8):
    chunk = next(i for i in range(header, header + data[6] * 12, 12) if data[i:i + 4] == name)
    start = int.from_bytes(data[chunk + 4:chunk + 12], 'big')
    end = int.from_bytes(data[chunk + 16:chunk + 24], 'big')
    damaged = bytearray(data)
    damaged[start:end] = replacement
    for p in range(chunk + 16, header + (data[6] + 1) * 12, 12):
        offset = int.from_bytes(data[p:p + 8], 'big') + len(replacement) - (end - start)
        damaged[p:p + 8] = offset.to_bytes(8, 'big')
    return damaged


def graph_overflow(r):
    r.env['GIT_COMMITTER_DATE'] = '@4147483646 +0000'
    seed(r)
    parent = r.setup('rev-parse', 'HEAD').strip().decode()
    r.env['GIT_COMMITTER_DATE'] = '@0 +0000'
    r.setup('commit', '--allow-empty', '-qm', 'past')
    yield step('commit-graph', 'write', '--reachable')
    graph = r.root / '.git/objects/info/commit-graph'
    graph.chmod(0o644)
    data = graph.read_bytes()
    for damaged in (replace_chunk(data, b'GDO2', b''), replace_chunk(data, b'GDO2', bytes(4)),
                    data.replace(b'GDO2', b'ZZZZ', 1)):
        graph.write_bytes(damaged)
        # The older row needs no overflow entry. Do not reject the graph
        # eagerly just because the tip's corrected date is unusable.
        yield step('log', '--format=%H', parent)
        yield step('log')
        yield step('rev-list', 'HEAD')
        assert graph.read_bytes() == damaged
    graph.write_bytes(data)
    r.setup('commit-graph', 'verify')


def graph_check(r):
    seed(r)
    yield step('commit-graph')
    yield step('commit-graph', 'unknown')
    for setting in ('core.commitGraph=false', 'commitGraph.changedPathsVersion=5'):
        yield step('-c', setting, 'commit-graph', 'write', '--split=no-merge', '--reachable')
        assert not (r.root / '.git/objects/info/commit-graphs/commit-graph-chain').exists()
    yield step('commit-graph', 'write', '--stdin-commits', data=b'HEAD\n')
    yield step('commit-graph', 'write', '--stdin-packs', data=b'doesnotexist\n')
    yield step('commit-graph', 'verify')
    r.setup('commit-graph', 'write', '--reachable', '--changed-paths')
    yield step('commit-graph', 'verify', '--object-dir=.git/objects')
    graph = r.root / '.git/objects/info/commit-graph'
    data = graph.read_bytes()
    graph.unlink()
    for position in (0, 4, 5, 6, 8, 20, 32):
        damaged = bytearray(data)
        damaged[position] = 1 if position == 6 else 0
        graph.write_bytes(damaged)
        yield step('commit-graph', 'verify')
        if position == 5:
            yield step('log', '-1', '--format=%H')
    chunks = {data[i:i + 4]: int.from_bytes(data[i + 4:i + 12], 'big') for i in range(8, 8 + 12 * data[6], 12)}
    record = chunks[b'CDAT']
    width = 20 if r.algo == 'sha1' else 32
    for position in (chunks[b'OIDF'], chunks[b'OIDF'] + 1020, record, record + width + 15):
        damaged = bytearray(data)
        damaged[position] ^= 1
        graph.write_bytes(damaged)
        yield step('commit-graph', 'verify')
        if position < record:
            yield step('log', '-1', '--format=%H')
    parent = record + width
    graph.write_bytes(data[:parent] + (42).to_bytes(4, 'big') + data[parent + 4:])
    yield step('commit-graph', 'verify')
    for position in (0, -1):
        damaged = bytearray(data)
        damaged[position] ^= 32
        graph.unlink()
        graph.write_bytes(damaged)
        yield step('commit-graph', 'write', '--reachable', '--changed-paths')
        r.setup('commit-graph', 'verify')
        assert graph.read_bytes() == data
    yield step('fsck', '--full')
    r.write('a', b'second\n')
    r.setup('commit', '-qam', 'second')
    r.setup('commit-graph', 'write', '--reachable', '--split=no-merge', '--changed-paths')
    yield step('commit-graph', 'verify', '--shallow')
    yield step('commit-graph', 'verify')
    directory = r.root / '.git/objects/info/commit-graphs'
    chain = directory / 'commit-graph-chain'
    original = chain.read_bytes()
    base, tip = original.decode().splitlines()
    chain.chmod(0o644)
    for position in (1, len(base) + 2):
        for value in (b'G', b'1' if original[position] == 48 else b'0'):
            chain.write_bytes(original[:position] + value + original[position + 1:])
            yield step('commit-graph', 'verify')
    chain.write_bytes(original)
    for digest in (base, tip):
        layer = directory / ('graph-' + digest + '.graph')
        contents = layer.read_bytes()
        layer.chmod(0o644)
        layer.write_bytes(b'garbage\n')
        yield step('commit-graph', 'verify')
        if digest == tip:
            # Shorten only BASE, leaving the chunk directory well formed.
            layer.write_bytes(replace_chunk(contents, b'BASE', b'ABCD'))
            yield step('-c', 'core.commitGraph=true', 'log', '--format=%H')
        layer.write_bytes(contents + b'\0' * 50 + b'\1')
        yield step('commit-graph', 'verify', '--shallow')
        layer.write_bytes(contents)
    graph = directory / ('graph-' + base + '.graph')
    data = graph.read_bytes()
    graph.unlink()
    graph.write_bytes(data[:-1] + bytes([data[-1] ^ 1]))
    yield step('commit-graph', 'verify')
    yield step('fsck', '--full')
    graph.write_bytes(data)
    parents = []
    for name in ('left', 'middle', 'right'):
        oid = r.setup('commit-tree', 'HEAD^{tree}', '-p', 'HEAD', '-m', name).strip().decode()
        parents.extend(['-p', oid])
    merge = r.setup('commit-tree', 'HEAD^{tree}', *parents, '-m', 'octopus').strip().decode()
    r.setup('update-ref', 'HEAD', merge)
    r.setup('commit-graph', 'write', '--reachable')
    single = r.root / '.git/objects/info/commit-graph'
    single.chmod(0o644)
    single.write_bytes(replace_chunk(single.read_bytes(), b'EDGE', b''))
    # A lazy walk of an unaffected parent must not diagnose an unused row.
    for rev in (parents[1], 'HEAD'):
        yield step('-c', 'core.commitGraph=true', 'log', '--format=%H', rev)


cases = {'upkeep.count': count, 'upkeep.verify': verify, 'upkeep.reverse-reader': reverse_reader,
         'upkeep.maintenance-rerere': maintenance_rerere,
         'upkeep.maintenance-refs': maintenance_refs, 'upkeep.fetch-graph': fetch_graph, 'upkeep.graph-check': graph_check, 'upkeep.stale-graph': stale_graph, 'upkeep.strict': strict,
         'upkeep.worktrees': worktree_roots, 'upkeep.named': named,
         'upkeep.write-whole': write_graph, 'upkeep.write-split': write_split, 'upkeep.bloom-reuse': bloom_reuse,
         'upkeep.graph-overflow': graph_overflow,
         'upkeep.write-layout': write_layout, 'upkeep.prune-packed': prune_packed,
         'upkeep.offset-tables': offset_tables, 'upkeep.midx': midx, 'upkeep.midx-reader': midx_reader, 'upkeep.bitmap-errors': bitmap_errors,
         'upkeep.repack': repack, 'upkeep.repack-loosen-age': repack_loosen_age,
         'upkeep.local-repack': local_repack, 'upkeep.prune': prune,
         'upkeep.incremental-packed-tip': incremental_packed_tip(False),
         'upkeep.incremental-packed-tip-graph': incremental_packed_tip(True),
         'upkeep.prune-dry-packed-only': prune_dry_packed_only,
         'upkeep.cruft': cruft, 'upkeep.maintain-graph': maintain_graph,
         'upkeep.gc': garbage_collect, 'upkeep.gc-expiry': gc_expiry,
         'upkeep.maintain-refs': maintain_refs, 'upkeep.maintain-register': register,
         'upkeep.expire-private-log': expire_private_log,
         'upkeep.maintain-auto': maintain_auto, 'upkeep.commit-auto-fallback': commit_auto_fallback,
         'upkeep.modules-tree': special_file(b'.gitmodules', 'gitmodulesBlob'),
         'upkeep.attributes-tree': special_file(b'.gitattributes', 'gitattributesBlob'),
         'upkeep.modules-parse': special_file(b'.gitmodules', 'gitmodulesParse', b'[broken\n'),
         'upkeep.attributes-line': special_file(b'.gitattributes', 'gitattributesLineLength', b'*' * 2048 + b'\n'),
         'upkeep.fsck-settings': fsck_settings,
         'upkeep.pack-trace-bytes': pack_trace_bytes,
         'upkeep.pack-missing-base': pack_missing_base,
         'upkeep.fsck': fsck, 'upkeep.missing': missing, 'upkeep.promised': promised}
