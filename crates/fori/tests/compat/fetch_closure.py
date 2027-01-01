"""Check closure visit counts and publication after an incomplete transfer."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import zlib


def check(root, cli, count):
    def git(*args, data=None):
        return subprocess.check_output([os.environ['FORI_GIT'], *args], cwd=root, input=data).strip()

    git('init', '-q', '-b', 'main', 'source')
    git('-C', 'source', 'config', 'uploadpack.allowFilter', 'true')
    commit = b'commit refs/heads/main\ncommitter Test <test@example.invalid> 1000000000 +0000\ndata 1\nx\n'
    git('-C', 'source', 'fast-import', '--quiet', data=commit + b'M 100644 inline a\ndata 1\na\n' + commit * (count - 1))
    git('clone', '-q', '--no-local', '--no-checkout', '--filter=blob:none', 'source', 'client')
    assert int(git('-C', 'client', 'rev-list', '--count', 'HEAD')) == count
    for label in ('no-op', 'one new commit'):
        if label != 'no-op':
            git('-C', 'source', 'fast-import', '--quiet', data=commit + b'from refs/heads/main^0\nM 100644 inline a\ndata 1\nb\n')
        trace = root / label
        subprocess.run([cli, '-C', 'client', 'fetch', '-q', '--no-filter', '--no-auto-maintenance', 'origin'],
                       cwd=root, env=dict(os.environ, GIT_TRACE2_EVENT=str(trace)), check=True)
        assert git('-C', 'client', 'rev-parse', 'origin/main') == git('-C', 'source', 'rev-parse', 'main')
        events = map(json.loads, trace.read_text().splitlines())
        visits = [int(e['value']) for e in events if e.get('key') == 'closure_objects']
        print(count, label, visits)
        yield sum(visits) if visits else None

    # Git leaves three dangling objects; fori rejects the pack before installation.
    ids = git('-C', 'source', 'rev-parse', 'HEAD', 'HEAD:', 'HEAD:a') + b'\n'
    pack = subprocess.check_output([os.environ['FORI_GIT'], 'pack-objects', '--stdout'], cwd=root/'source', input=ids)
    (root/'source/.git/child.pack').write_bytes(pack)
    hook = root/'source/.git/send'
    hook.write_text('#!/bin/sh\ncat >/dev/null\ncat child.pack\n')
    hook.chmod(0o755)
    for name, tool in [('reference', os.environ['FORI_GIT']), ('candidate', cli)]:
        git('init', '-q', '-b', 'main', name)
        result = subprocess.run([tool, '-C', name, 'fetch', '--depth=2',
                                 '--upload-pack=git -c uploadpack.packObjectsHook=./send upload-pack',
                                 '../source', 'main:refs/remotes/test/tip'], cwd=root, capture_output=True)
        assert result.returncode == 1, result
        assert not git('-C', name, 'for-each-ref')
        assert not (root/name/'.git/shallow').exists()
        assert not (root/name/'.git/FETCH_HEAD').read_bytes()
        assert git('-C', name, 'count-objects').split()[0] == (b'3' if os.path.samefile(tool, os.environ['FORI_GIT']) else b'0')
        print(name, 'missing parent: exit 1, no publication')


def boundary(root, cli):
    """One changed root entry, four unchanged two-level subtrees."""
    reference = os.environ['FORI_GIT']

    def git(repo, *args, data=None):
        return subprocess.check_output([reference, *args], cwd=repo, input=data)

    source = root / 'server'
    git(root, 'init', '-q', '-b', 'main', source)
    commit = b'commit refs/heads/main\ncommitter Test <test@example.invalid> 1000000000 +0000\ndata 1\nx\n'
    files = b''.join(b'M 100644 inline d%d/sub/f%d\ndata 2\n%d%d\n' % (i, j, i, j)
                     for i in range(4) for j in range(3))
    git(source, 'fast-import', '--quiet', data=commit + files + b'M 100644 inline a\ndata 1\na\n')
    old = git(source, 'rev-parse', 'main').strip()
    leaf = git(source, 'rev-parse', 'main:d0/sub/f0').strip()
    tree = git(source, 'rev-parse', 'main:d0/sub').strip()
    # The same tree behind an unrelated negative tip is not a boundary edge.
    other = git(source, 'hash-object', '-w', '-t', 'commit', '--stdin',
                data=git(source, 'cat-file', 'commit', old) + b'other\n').strip()
    stored = git(source, 'rev-list', '--objects', '--no-object-names', old, other).splitlines()
    git(source, 'fast-import', '--quiet', data=commit + b'from refs/heads/main^0\nM 100644 inline a\ndata 1\nb\n')
    tip = git(source, 'rev-parse', 'main').strip()
    ids = git(source, 'rev-list', '--objects', '--no-object-names', tip, b'^' + old)
    assert len(ids.splitlines()) == 3
    pack = git(source, 'pack-objects', '--stdout', data=ids)
    (source / '.git/next.pack').write_bytes(pack)
    hook = source / '.git/send'
    hook.write_text('#!/bin/sh\ncat >/dev/null\ncat next.pack\n')
    hook.chmod(0o755)
    upload = '--upload-pack=git -c uploadpack.packObjectsHook=./send upload-pack'
    for case, missing in [('advance', None), ('kept', None), ('stable', None), ('unrelated', leaf), ('tree', tree),
                          ('depth', leaf), ('hidden', leaf)]:
        for name, tool in [('reference', reference), ('candidate', cli)]:
            client = root / (case + '-' + name)
            git(root, 'init', '-q', '-b', 'unborn', client)
            subset = b''.join(oid + b'\n' for oid in stored if oid != missing)
            git(client, 'index-pack', '--stdin', data=git(source, 'pack-objects', '--stdout', data=subset))
            git(client, 'update-ref', 'refs/remotes/prior/main', other if case in ('unrelated', 'tree') else old)
            if case == 'stable':
                (client / '.git/shallow').write_bytes(old + b'\n')
            if case == 'hidden':
                git(client, 'config', 'fetch.hideRefs', 'refs/remotes/')
            if case == 'kept':
                git(client, 'config', 'fetch.unpackLimit', '1')
            trace = client / 'events'
            dest = 'refs/remotes/test/main'
            depth = ['--depth=1'] if case == 'depth' else []
            env = dict(os.environ, GIT_TRACE2_EVENT=str(trace))
            env.pop('FORI_TRACE_FETCH_WORK', None)
            result = subprocess.run([tool, 'fetch', '--no-tags', upload, *depth, '../server', 'main:' + dest],
                                    cwd=client, capture_output=True, env=env)
            assert result.returncode == int(missing is not None), (case, name, result)
            actual = git(client, 'for-each-ref', '--format=%(objectname)', dest).strip()
            receipt = (client / '.git/FETCH_HEAD').read_bytes()
            if missing:
                assert not actual and not receipt and not (client / '.git/shallow').exists()
            else:
                assert actual == tip and receipt.startswith(tip)
                if case == 'stable':
                    assert (client / '.git/shallow').read_bytes() == old + b'\n'
                git(client, 'fsck', '--strict', '--no-dangling')
                if name == 'candidate' and not os.path.samefile(reference, cli):
                    events = [e for e in map(json.loads, trace.read_bytes().splitlines()) if e.get('category') == 'fetch']
                    assert not any(e.get('key') in ('walk_seed_trees', 'walk_negative_edges', 'walk_inherited_trees')
                                   for e in events), 'unexpected detailed walk probe'
                    counts = {e['key']: int(e['value']) for e in events if e.get('key') in
                              ('closure_objects', 'boundary_blob_edges', 'boundary_headers',
                               'boundary_scan_reads', 'boundary_scan_bytes')}
                    assert counts.get('boundary_blob_edges') == 12 and 8 <= counts['closure_objects'] <= 11, counts
                    assert counts.get('boundary_headers') == 12, counts
                    assert 0 < counts['boundary_scan_reads'] <= counts['boundary_scan_bytes'] <= 4096, counts
                    print(case, counts)
        print(case, 'both refused without publication' if missing else 'both connected')

    # A kept pack can bridge several verified commits to the actual stop.
    # Also send an unrelated commit pointing to a different potential stop:
    # taking the first external parent anywhere in the pack is not sufficient.
    git(source, 'fast-import', '--quiet', data=commit + b'from refs/heads/main^0\n' + commit * 22)
    end = git(source, 'rev-parse', 'main').strip()
    assert git(source, 'rev-parse', 'main~24').strip() == old
    decoy = git(source, 'hash-object', '-w', '-t', 'commit', '--stdin',
                data=git(source, 'cat-file', 'commit', tip).replace(old, other)).strip()
    incoming = git(source, 'rev-list', '--objects', '--no-object-names', end, b'^' + old)
    assert len(incoming.splitlines()) == 26
    # Reverse the chain independently of parent order. In the decoy case
    # only, put the unrelated edge to the excluded commit first.
    payload = b'\n'.join(reversed(incoming.splitlines())) + b'\n'
    for case, stop, missing in [('chain', old, None), ('decoy', other, leaf), ('hidden-chain', old, leaf)]:
        send = decoy + b'\n' + payload if case == 'decoy' else payload
        (source / '.git/next.pack').write_bytes(git(source, 'pack-objects', '--stdout', data=send))
        for name, tool in [('reference', reference), ('candidate', cli)]:
            client = root / (case + '-' + name)
            git(root, 'init', '-q', '-b', 'unborn', client)
            subset = b''.join(oid + b'\n' for oid in stored if oid != missing)
            git(client, 'index-pack', '--stdin', data=git(source, 'pack-objects', '--stdout', data=subset))
            git(client, 'update-ref', 'refs/remotes/prior/main', stop)
            git(client, 'config', 'fetch.unpackLimit', '1')
            if case == 'hidden-chain':
                git(client, 'config', 'fetch.hideRefs', 'refs/remotes/')
            trace = client / 'events'
            env = dict(os.environ, GIT_TRACE2_EVENT=str(trace))
            result = subprocess.run([tool, 'fetch', '--no-tags', upload, '../server', 'main:' + dest],
                                    cwd=client, capture_output=True, env=env)
            actual = git(client, 'for-each-ref', '--format=%(objectname)', dest).strip()
            receipt = (client / '.git/FETCH_HEAD').read_bytes()
            assert result.returncode == int(missing is not None), (case, name, result)
            if missing:
                assert not actual and not receipt and not (client / '.git/shallow').exists()
            else:
                assert actual == end and receipt.startswith(end)
                git(client, 'fsck', '--strict', '--no-dangling')
            if not os.path.samefile(tool, reference):
                counts = {e['key']: int(e['value']) for e in map(json.loads, trace.read_bytes().splitlines())
                          if e.get('key') in ('boundary_headers', 'boundary_blob_edges', 'closure_objects')}
                print(case, counts)
                if missing:
                    assert 'boundary_headers' not in counts, counts
                else:
                    assert counts.get('boundary_headers') == counts.get('boundary_blob_edges') == 12, counts
                    assert counts['closure_objects'] == 8, counts
        print(case, 'both refused without publication' if missing else 'both connected')


def packed_boundary(root, cli, batch=8193):
    """Check wrong-kind refusals and valid deltas in controlled physical order."""
    reference = os.environ['FORI_GIT']
    source = root / 'damaged'

    def git(repo, *args, data=b''):
        return subprocess.check_output([reference, *args], cwd=repo, input=data)

    def obj(kind, body):
        return git(source, 'hash-object', '-w', '-t', kind, '--stdin', data=body).strip()

    def entry(mode, name, oid):
        return mode + b' ' + name + b'\0' + bytes.fromhex(oid.decode())

    def commit(tree, parent=b''):
        who = b'T <t@example.invalid> 1700000000 +0000\n'
        return obj('commit', b'tree ' + tree + b'\n' + parent + b'author ' + who + b'committer ' + who + b'\nx\n')

    def pack(*ids):
        return git(source, 'pack-objects', '--stdout', '--window=0', data=b'\n'.join(ids) + b'\n')

    git(root, 'init', '-q', '-b', 'main', source)
    leaf = obj('blob', b'leaf')
    body = entry(b'100644', b'leaf', leaf)
    wrong = obj('tree', body)
    sub = obj('tree', entry(b'100644', b'file', wrong))
    change = obj('blob', b'change')

    def advance(tree):
        directory = entry(b'40000', b'd', tree)
        old_root = obj('tree', directory)
        old = commit(old_root)
        new_root = obj('tree', entry(b'100644', b'a', change) + directory)
        tip = commit(new_root, b'parent ' + old + b'\n')
        git(source, 'update-ref', 'refs/heads/main', tip)
        (source / '.git/next.pack').write_bytes(pack(tip, new_root, change))
        return old_root, old, tip

    hook = source / '.git/send'
    hook.write_text('#!/bin/sh\ncat >/dev/null\ncat next.pack\n')
    hook.chmod(0o755)
    algo = git(source, 'rev-parse', '--show-object-format').strip().decode()
    width = len(leaf) // 2
    dest = 'refs/remotes/test/main'
    # Only d is an initial witness. Descendants must still reject a
    # tree in a blob slot after inheriting that marker twice.
    nested = obj('tree', entry(b'40000', b'sub', sub))
    fixed = obj('tree', entry(b'40000', b'nested', nested))
    # Put the wrong kind in the last physical range, not the caller's.
    # Build the whole batch without spawning a process for each blob.
    wide_payload = bytearray()
    entries = bytearray()
    for i in range(batch):
        value = i.to_bytes(4, 'big')
        oid = hashlib.new(algo, b'blob 4\0' + value).hexdigest().encode()
        entries.extend(entry(b'100644', b'f%08d' % i, oid))
        wide_payload.extend(b'\x34' + zlib.compress(value))
    magic = b'PACK\0\0\0\x02'
    data = magic + batch.to_bytes(4, 'big') + wide_payload
    git(source, 'index-pack', '--strict', '--stdin', data=data + hashlib.new(algo, data).digest())
    def check_preparation(client, events, kept=False):
        # With two packs the walk cannot predict an index. The lookup can
        # warm just the pack it actually selects.
        indexes = list((client / '.git/objects/pack').glob('*.idx'))
        assert len(indexes) == (2 if kept else 1), indexes
        size = max(index.stat().st_size for index in indexes)
        expected = [size] if 65536 < size <= 1048576 else []
        early = [i for i, e in enumerate(events) if e.get('key') == 'boundary_index_bytes']
        late = [i for i, e in enumerate(events) if e.get('key') == 'boundary_lookup_index_bytes']
        assert (not early if kept else not late), (client.name, early, late)
        hits = late if kept else early
        assert [int(events[i]['value']) for i in hits] == expected, (client.name, expected, hits)
        assert not any(e.get('key') == 'boundary_index_retry' for e in events)
        if hits:
            start = next(i for i, e in enumerate(events) if e.get('label') == 'walk_objects')
            lookup = next(i for i, e in enumerate(events) if e.get('label') == 'boundary_lookup')
            end = next(i for i, e in enumerate(events) if e.get('event') == 'region_leave' and e.get('label') == 'boundary_lookup')
            assert (lookup < hits[0] < end if kept else start < hits[0] < lookup), (start, hits, lookup, end)
        print(client.name, 'prepared index bytes', expected)

    wide = obj('tree', entries + entry(b'100644', b'z', wrong))
    for layout, subtree in [('whole', sub), ('ref', sub), ('ofs', sub), ('deep', fixed), ('wide', wide),
                            ('chain-wrong', sub)]:
        old_root, old, tip = advance(subtree)
        if layout == 'chain-wrong':
            root_id = git(source, 'rev-parse', 'main:').strip()
            middle = tip
            tip = commit(root_id, b'parent ' + middle + b'\n')
            git(source, 'update-ref', 'refs/heads/main', tip)
            (source / '.git/next.pack').write_bytes(pack(middle, tip, root_id, change))
        if layout == 'wide':
            data = magic + (batch + 5).to_bytes(4, 'big') + wide_payload + pack(old, old_root, wide, wrong, leaf)[12:-width]
            local = data + hashlib.new(algo, data).digest()
        elif layout == 'deep':
            local = pack(old, old_root, fixed, nested, sub, wrong, leaf)
        elif layout in ('whole', 'chain-wrong'):
            local = pack(old, old_root, sub, wrong, leaf)
        else:
            # Append a literal delta to a one-entry pack, so the base is
            # always at offset 12 and no pack heuristic selects the type.
            base = obj('tree', entry(b'100644', b'base', leaf))
            prefix = pack(base)[:-width]
            delta = bytes([len(body)] * 3) + body
            link = bytes.fromhex(base.decode()) if layout == 'ref' else bytes([len(prefix) - 12])
            tag = 0xf0 if layout == 'ref' else 0xe0
            header = bytes([tag | (len(delta) & 15), len(delta) >> 4])
            data = prefix[:8] + (6).to_bytes(4, 'big') + prefix[12:] + header + link + zlib.compress(delta)
            data += pack(old, old_root, sub, leaf)[12:-width]
            local = data + hashlib.new(algo, data).digest()
        for name, tool in [('reference', reference), ('candidate', cli), ('kept', cli)]:
            client = root / (layout + '-' + name)
            git(root, 'init', '-q', '-b', 'unborn', client)
            git(client, 'index-pack', '--stdin', data=local)
            assert git(client, 'cat-file', '-t', wrong) == b'tree\n'
            git(client, 'update-ref', 'refs/remotes/prior/main', old)
            if name == 'kept':
                # Force the verified frontier and its retry from the requested tip.
                git(client, 'config', 'fetch.unpackLimit', '1')
                git(client, 'config', 'maintenance.auto', 'false')
            trace = client / 'trace'
            traced_retry = layout == 'wide' or (layout == 'chain-wrong' and name == 'kept')
            env = dict(os.environ, GIT_TRACE2_EVENT=str(trace), FORI_TRACE_PACK_RANGES='1') if traced_retry else None
            result = subprocess.run([tool, 'fetch', '--no-tags',
                                     '--upload-pack=git -c uploadpack.packObjectsHook=./send upload-pack',
                                     '../damaged', 'main:' + dest], cwd=client, capture_output=True, env=env)
            actual = git(client, 'for-each-ref', '--format=%(objectname)', dest).strip()
            receipt = client / '.git/FETCH_HEAD'
            if name == 'kept':
                trailer = (source / '.git/next.pack').read_bytes()[-(len(tip) // 2):]
                assert (client / '.git/objects/pack' / f'pack-{trailer.hex()}.idx').is_file()
            if os.path.samefile(tool, reference):
                assert result.returncode == 0 and actual == tip and receipt.read_bytes().startswith(tip), result
            else:
                assert result.returncode == 128 and b'unexpected object type for ' + wrong in result.stderr, result
                assert not actual and (not receipt.exists() or not receipt.read_bytes())
                if traced_retry:
                    events = [e for e in map(json.loads, trace.read_bytes().splitlines()) if '/' not in e['sid']]
                    if layout == 'wide':
                        check_preparation(client, events, kept=name == 'kept')
                    scanned = next(i for i, e in enumerate(events) if e.get('key') == 'pack_ordered')
                    assert any(e.get('label') == 'boundary_retry' and e['event'] == 'region_enter'
                               for e in events[scanned + 1:]), 'missing typed fallback after scan'
                print(layout, name, 'wrong blob kind: exit 128, no publication')

    # A shared subtree can first be reached below the excluded parent or
    # through a changed directory. Exercise both LIFO orders and duplicate
    # child edges without making the sibling's new blob a boundary object.
    shared = obj('tree', entry(b'100644', b'file', leaf))
    repeated = obj('tree', entry(b'40000', b'left', shared) + entry(b'40000', b'right', shared))
    anchor = obj('blob', b'anchor')
    fixed = obj('tree', entry(b'100644', b'anchor', anchor) + entry(b'40000', b'nested', repeated))
    directory = entry(b'40000', b'd', fixed)
    old_root = obj('tree', directory)
    old = commit(old_root)
    local = pack(old, old_root, fixed, repeated, shared, anchor, leaf)
    changed = obj('tree', entry(b'100644', b'new', change) + entry(b'40000', b'shared', shared))
    for sibling, inherited, blobs in [(b'a', 2, 2), (b'z', 1, 1)]:
        new_root = obj('tree', b''.join(sorted([directory, entry(b'40000', sibling, changed)])))
        tip = commit(new_root, b'parent ' + old + b'\n')
        git(source, 'update-ref', 'refs/heads/main', tip)
        (source / '.git/next.pack').write_bytes(pack(tip, new_root, changed, change))
        client = root / ('shared-' + sibling.decode())
        git(root, 'init', '-q', '-b', 'unborn', client)
        git(client, 'index-pack', '--strict', '--stdin', data=local)
        git(client, 'update-ref', 'refs/remotes/prior/main', old)
        trace = client / 'trace'
        subprocess.run([cli, '-c', 'fetch.unpackLimit=100', 'fetch', '--no-tags',
                        '--upload-pack=git -c uploadpack.packObjectsHook=./send upload-pack', '../damaged',
                        'main:' + dest], cwd=client, capture_output=True, check=True,
                       env=dict(os.environ, GIT_TRACE2_EVENT=str(trace), FORI_TRACE_FETCH_WORK='1'))
        assert git(client, 'rev-parse', dest).strip() == tip
        assert (client / '.git/FETCH_HEAD').read_bytes().startswith(tip)
        git(client, 'fsck', '--strict', '--no-dangling')
        if not os.path.samefile(cli, reference):
            expected = dict(walk_seed_trees=2, walk_negative_edges=3, walk_inherited_trees=inherited,
                            walk_trees=5, boundary_blob_edges=blobs, boundary_headers=blobs,
                            closure_objects=9 - blobs)
            events = [e for e in map(json.loads, trace.read_bytes().splitlines())
                      if '/' not in e['sid'] and e.get('category') == 'fetch' and e.get('key') in expected]
            actual = {e['key']: int(e['value']) for e in events}
            assert len(events) == len(expected) and actual == expected, (sibling, actual)
            print('shared', sibling.decode(), actual)

    def traced(case, tree, count, payload):
        old_root, old, tip = advance(tree)
        data = b'PACK\0\0\0\x02' + (count + 3).to_bytes(4, 'big') + payload + pack(old, old_root, tree)[12:-width]
        client = root / case
        git(root, 'init', '-q', '-b', 'unborn', client)
        git(client, 'index-pack', '--strict', '--stdin', data=data + hashlib.new(algo, data).digest())
        git(client, 'update-ref', 'refs/remotes/prior/main', old)
        trace = root / (case + '.trace')
        subprocess.run([cli, 'fetch', '--no-tags', '--upload-pack=git -c uploadpack.packObjectsHook=./send upload-pack',
                        '../damaged', 'main:' + dest], cwd=client, check=True, capture_output=True,
                       env=dict(os.environ, GIT_TRACE2_EVENT=str(trace), FORI_TRACE_PACK_RANGES='1'))
        assert git(client, 'rev-parse', dest).strip() == tip
        git(client, 'fsck', '--strict', '--no-dangling')
        if os.path.samefile(cli, reference):
            return None, None
        events = [e for e in map(json.loads, trace.read_bytes().splitlines()) if '/' not in e['sid']]
        scans = [e for e in events if e.get('key', '').startswith('scan_')]
        counters = {e['key']: int(e['value']) for e in scans}
        assert len(counters) == len(scans)
        return events, counters

    events, counters = traced('wide-valid', obj('tree', entries), batch, wide_payload)
    if counters is not None:
        check_preparation(root / 'wide-valid', events)
        assert counters['scan_targets'] == batch and not counters['scan_bases'], counters
        counts = {e['key']: int(e['value']) for e in events if e.get('key') in
                  ('boundary_workers', 'boundary_scan_reads', 'boundary_scan_bytes', 'boundary_headers')}
        workers = counts['boundary_workers']
        reads = [int(e['value'].split()[1]) for e in events if e.get('key') == 'pack_ordered']
        assert 1 <= workers <= min(4, len(reads)) and counts['boundary_headers'] == batch, counts
        assert (len(reads), sum(reads)) == (counts['boundary_scan_reads'], counts['boundary_scan_bytes']), counts
        print('wide valid', counts)

    # A requested whole blob starts the scan. Two unrequested bases lie
    # between it and their respective OFS and REF targets, all in one read.
    left, right = obj('blob', b'left'), obj('blob', b'right')
    first, second = obj('blob', b'first'), obj('blob', b'second')
    sub = obj('tree', entry(b'100644', b'a', leaf) + entry(b'100644', b'b', first) + entry(b'100644', b'c', second))
    data = pack(leaf)[12:-width]
    base = pack(left)[12:-width]
    data += base + bytes([0x68, len(base)]) + zlib.compress(b'\x04\x05\x05first')
    data += pack(right)[12:-width] + b'\x79' + bytes.fromhex(right.decode()) + zlib.compress(b'\x05\x06\x06second')
    events, counters = traced('backward', sub, 5, data)
    if counters is not None:
        assert counters == dict(scan_targets=3, scan_bases=2, scan_backward=2, scan_forward=0, scan_split=0,
                                scan_ofs=1, scan_ref=1, scan_prefixes=2, scan_ofs_adjacent=0,
                                scan_ofs_near=0, scan_ofs_far=0, scan_ofs_missing=1), counters
        begin = next(i for i, e in enumerate(events) if e.get('key') == 'boundary_pack')
        end = next(i for i, e in enumerate(events) if e.get('key') == 'scan_targets')
        reads = [e['key'] for e in events[begin:end] if e.get('key') in ('pack_window', 'pack_ordered')]
        assert reads == ['pack_ordered'], reads
        print('backward OFS and REF: one ordered read, no base reads')

    # Physical rows 1, 8 and 9 depend on row 0. Row 10 reaches 12
    # through a forward REF; its OFS base at 11 is after the scan origin.
    letters = [bytes([c]) for c in range(ord('a'), ord('n'))]
    ids = [obj('blob', letter) for letter in letters]
    payload = bytearray()
    for i, letter in enumerate(letters):
        delta = zlib.compress(b'\x01\x01\x01' + letter)
        if i in (1, 8, 9, 12):
            distance = len(payload) - base_start
            assert 0 < distance < 128
            payload.extend(bytes([0x64, distance]) + delta)
        elif i == 10:
            payload.extend(b'\x74' + bytes.fromhex(ids[12].decode()) + delta)
        else:
            if i in (0, 11):
                base_start = len(payload)
            payload.extend(b'\x31' + zlib.compress(letter))

    # Both 12 and 11 are parsed on the forward chain even when either is
    # incidental. Only requested deltas need a size prefix and row distance.
    for case, omit, distances in [('dense', (), (2, 1, 1, 0)), ('gaps', (0, 11), (0, 0, 0, 4)),
                                  ('incidental', (12,), (1, 1, 1, 0))]:
        tree = obj('tree', b''.join(entry(b'100644', name, ids[i]) for i, name in enumerate(letters) if i not in omit))
        _, counters = traced(case, tree, len(ids), payload)
        if counters is not None:
            assert counters['scan_targets'] == len(ids) - len(omit)
            assert counters['scan_bases'] == 2 + (0 in omit) and counters['scan_forward'] == 2, counters
            assert (counters['scan_ofs'], counters['scan_ref'], counters['scan_prefixes']) == (4, 1, 1 + sum(distances))
            assert tuple(counters['scan_ofs_' + k] for k in ('adjacent', 'near', 'far', 'missing')) == distances, counters
            print(case, 'requested OFS rows 1/2-8/9+/unrequested', distances)


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        noop, advance = check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), int(sys.argv[2]))
        if os.path.samefile(sys.argv[1], os.environ['FORI_GIT']):
            assert noop is None and advance is None
        else:
            assert noop == 1 and 1 <= advance <= 4, (noop, advance)
        boundary(Path(tmp).resolve(), Path(sys.argv[1]).resolve())
        packed_boundary(Path(tmp).resolve(), Path(sys.argv[1]).resolve())
