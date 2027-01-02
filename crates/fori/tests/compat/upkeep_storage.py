"""Check Git's actual use of storage layouts with non-unique encodings."""
import argparse
import hashlib
import json
import os
import shutil
import socket
import subprocess
import zlib
from pathlib import Path
from tempfile import TemporaryDirectory
from time import monotonic, sleep, time

from run import Repo
from scenarios import seed


def candidate(repo, tool, *args):
    code, out, err = repo.call(tool, args)
    if code:
        raise RuntimeError((args, code, out, err))


def objects(repo):
    return set(repo.setup('cat-file', '--batch-all-objects', '--batch-check=%(objectname)').splitlines())


def bitmap_history(repo, length):
    data = bytearray()
    for i in range(length):
        data.extend(f'commit refs/heads/main\ncommitter A <a@b> {1100000000+i} +0000\ndata 1\nx\n'.encode())
        if i == 0:
            data.extend(b'M 100644 inline f\ndata 1\na\n')
        data.extend(b'\n')
    repo.setup('fast-import', '--quiet', data=bytes(data))
    repo.setup('symbolic-ref', 'HEAD', 'refs/heads/main')


def check_bitmap_hashes(repo, tool):
    seed(repo)
    for name in ('dir/child', 'dir/deep/file', 'with space/end', 'z'):
        repo.write(name, name.encode())
    repo.setup('add', '.')
    repo.setup('commit', '-qm', 'names')
    directory = repo.root / '.git/objects/pack'
    def hashes(bitmap):
        data = bitmap.read_bytes()
        assert data[7] & 4
        stop = len(data) - (20 if repo.algo == 'sha1' else 32)
        ids = sorted(objects(repo))
        cache = data[stop - len(ids) * 4:stop]
        return {oid: cache[i * 4:i * 4 + 4] for i, oid in enumerate(ids)}
    repo.setup('repack', '-adbn')
    old, = directory.glob('pack-*.bitmap')
    expected = hashes(old)
    assert sum(v != bytes(4) for v in expected.values()) >= 7
    old.unlink()
    for enabled in ('false', 'true'):
        candidate(repo, tool, '-c', 'pack.writeBitmapHashCache=' + enabled, 'repack', '-adbn')
        pack, = directory.glob('pack-*.bitmap')
        if enabled == 'false':
            assert not pack.read_bytes()[7] & 4
        else:
            assert hashes(pack) == expected
    original = pack.read_bytes()
    repo.write('new', b'new name')
    repo.setup('add', 'new')
    repo.setup('commit', '-qm', 'another pack')
    repo.setup('repack', '-dn')
    candidate(repo, tool, 'multi-pack-index', 'write', '--bitmap')
    midx, = directory.glob('multi-pack-index-*.bitmap')
    inherited = hashes(midx)
    assert all(inherited[oid] == value for oid, value in expected.items())
    assert all(value == bytes(4) for oid, value in inherited.items() if oid not in expected)
    assert pack.read_bytes() == original
    repo.setup('multi-pack-index', 'verify')
    repo.setup('rev-list', '--test-bitmap', 'HEAD')
    repo.setup('fsck', '--full')


def check_bitmap_preferred(repo, tool):
    bitmap_history(repo, 103)
    repo.setup('tag', '-am', 'preferred', 'release/one', 'HEAD~101')
    directory = repo.root / '.git/objects/pack'
    for prefix, chosen in [('refs/tags/release/one', 102), ('refs/tags/rel', 102),
                           ('refs/tags/release', 101), ('refs/tags/release/', 101)]:
        for path in directory.glob('multi-pack-index*'):
            path.unlink()
        candidate(repo, tool, '-c', 'pack.preferBitmapTips=' + prefix, 'repack', '-adbn', '--write-midx')
        repo.setup('multi-pack-index', 'verify')
        repo.setup('rev-list', '--test-bitmap', f'HEAD~{chosen}')
        code, _, err = repo.call(repo.git, ['rev-list', '--test-bitmap', f'HEAD~{203-chosen}'])
        assert code != 0 and b'bitmap' in err, (prefix, code, err)
    repo.setup('fsck', '--full')


def check_bitmap_batches(repo, tool):
    # Distinct dates, enough commits for three full batches and a tail.
    bitmap_history(repo, 10000)
    directory = repo.root / '.git/objects/pack'
    repo.setup('repack', '-adbn')
    def count():
        bitmap, = directory.glob('*.bitmap')
        with bitmap.open('rb') as stream:
            return int.from_bytes(stream.read(12)[8:], 'big')
    expected = count()
    assert expected > 192, expected
    # First consume a Git bitmap, then our own. A newly packed annotated tag
    # changes the old-to-new position mapping without changing selection.
    for iteration, extra in enumerate(([], [], ['--write-midx'])):
        if iteration == 1:
            repo.setup('tag', '-am', 'new tag', 'anchor-test', 'HEAD~3000')
        if extra:
            for path in directory.glob('*.bitmap'):
                path.unlink()
        candidate(repo, tool, '-c', 'pack.writeBitmapLookupTable=true', 'repack', '-adbn', *extra)
        assert count() == expected, (count(), expected)
        bitmap, = directory.glob('*.bitmap')
        data = bitmap.read_bytes()
        flags = int.from_bytes(data[6:8], 'big')
        assert flags & 16, flags
        stop = len(data) - (20 if repo.algo == 'sha1' else 32)
        if flags & 4:
            stop -= 4 * len(objects(repo))
        table = data[stop - expected * 16:stop]
        offsets = {}
        last = -1
        for i in range(expected):
            entry = table[i * 16:(i + 1) * 16]
            row = int.from_bytes(entry[:4], 'big')
            offset = int.from_bytes(entry[4:12], 'big')
            assert row > last and data[offset:offset + 4] == entry[:4]
            last = row
            offsets[offset] = i
        order = sorted(offsets)
        for i, offset in enumerate(order):
            distance = data[offset + 4]
            assert distance <= i
            base = offsets[order[i - distance]] if distance else 0xffffffff
            start = offsets[offset] * 16 + 12
            assert int.from_bytes(table[start:start + 4], 'big') == base
        if extra:
            repo.setup('multi-pack-index', 'verify')
        for n in (0, 63, 64, 100, 102, 2347, 2448, 8811, 8912, 9922):
            repo.setup('rev-list', '--test-bitmap', f'HEAD~{n}')
        for span in ('HEAD', 'HEAD~7000', 'HEAD~7100..HEAD~50'):
            args = ['--objects', '--no-object-names', span]
            plain = repo.setup('rev-list', *args).splitlines()
            fast = repo.setup('rev-list', '--use-bitmap-index', *args).splitlines()
            assert sorted(plain) == sorted(fast), span
        repo.setup('fsck', '--full')


def check_bitmap(repo, tool, case):
    seed(repo)
    repo.setup('branch', 'base')
    if case == 'multi':
        repo.setup('repack', '-adn')
        repo.setup('multi-pack-index', 'write', '--bitmap')
    # Cross a 64-bit word boundary. An empty blob and an annotated tag also
    # exercise object classes not accounted for by commit counts.
    for i in range(70):
        repo.write(f'dir/f{i}', str(i).encode())
    repo.write('empty', b'')
    repo.setup('add', '.')
    repo.setup('commit', '-qm', 'many files')
    repo.setup('tag', '-am', 'tag', 'release')
    before = objects(repo)
    if case == 'multi':
        repo.setup('repack', '-dn')
        args = ['multi-pack-index', 'write', '--bitmap', '--preferred-pack=pack-.idx']
        for expected in (b"warning: unknown preferred pack: 'pack-.idx'\n", b''):
            code, out, err = repo.call(tool, args)
            assert (code, out, err) == (0, b'', expected), (code, out, err)
            assert len(list((repo.root / '.git/objects/pack').glob('multi-pack-index-*.bitmap'))) == 1
            repo.setup('multi-pack-index', 'verify')
    elif case == 'combined':
        candidate(repo, tool, 'repack', '-adbn', '--write-midx')
    else:
        candidate(repo, tool, 'repack', '-adbn')
    if case != 'pack':
        repo.setup('multi-pack-index', 'verify')
    repo.setup('fsck', '--full')
    assert objects(repo) == before
    for rev in ['HEAD', 'base']:
        repo.setup('rev-list', '--test-bitmap', rev)
    for args in [('--all',), ('base..HEAD',), ('HEAD',), ('release',)]:
        def walk(*flags):
            return sorted(repo.setup('rev-list', *flags, '--objects', '--no-object-names', *args).splitlines())
        assert walk() == walk('--use-bitmap-index'), args
    if case == 'pack':
        packdir = repo.root / '.git/objects/pack'
        for change in (False, True):
            if change:
                repo.write('a', b'another commit\n')
                repo.setup('commit', '-qam', 'another')
                before = objects(repo)
            candidate(repo, tool, 'repack', '-adbn')
            assert len(list(packdir.glob('*.bitmap'))) == 1
            assert len(list(packdir.glob('*.pack'))) == 1
            assert objects(repo) == before
            repo.setup('rev-list', '--test-bitmap', 'HEAD')
        candidate(repo, tool, 'repack', '-adn', '--no-write-bitmap-index')
        assert not list(packdir.glob('*.bitmap'))
        assert objects(repo) == before
        repo.setup('fsck', '--full')


def check_strategy(repo, tool):
    seed(repo)
    root = repo.root / '.git/objects'
    oid = repo.setup('hash-object', '-w', '--stdin', data=b'old loose object').strip().decode()
    loose = root / oid[:2] / oid[2:]
    os.utime(loose, (1000000000, 1000000000))
    before = objects(repo)
    candidate(repo, tool, 'maintenance', 'run', '--auto', '--no-detach')
    assert not list((root / 'pack').glob('*.pack'))
    for args in [(), ('--task=geometric-repack',)]:
        candidate(repo, tool, 'maintenance', 'run', '--no-detach', *args)
        assert (root / 'pack/multi-pack-index').is_file()
        # Only a full rollup applies gc.pruneExpire; the next geometric one packs loose objects.
        assert loose.exists() == (not args)
        assert (root / 'info/commit-graphs/commit-graph-chain').is_file()
        assert not (root / 'maintenance.lock').exists()
        repo.setup('multi-pack-index', 'verify')
        repo.setup('commit-graph', 'verify')
        repo.setup('fsck', '--full')
        assert objects(repo) == before


def check_loose_retry(repo, tool):
    seed(repo)
    task = ('maintenance', 'run', '--task=loose-objects', '--no-detach')
    candidate(repo, tool, *task)
    pack, = (repo.root / '.git/objects/pack').glob('loose-*.pack')
    original = pack.read_bytes()
    index = pack.with_suffix('.idx')
    index.unlink()
    pack.with_suffix('.rev').unlink(missing_ok=True)
    pin = pack.with_suffix('.keep')
    pin.write_bytes(b'peer')
    inode = pin.stat().st_ino
    candidate(repo, tool, *task)
    assert pin.stat().st_ino == inode and pin.read_bytes() == b'peer'
    assert pack.read_bytes() == original
    repo.setup('verify-pack', str(index))
    repo.setup('fsck', '--full', '--strict')


def check_loose(repo, tool):
    seed(repo)
    oid = repo.setup('hash-object', '-w', '--stdin', data=b'unreachable').strip().decode()
    loose = repo.root / '.git/objects' / oid[:2] / oid[2:]
    # Exercise both batches of eligible duplicates, including an expired orphan.
    os.utime(loose, (1000000000, 1000000000))
    before = objects(repo)
    task = ('maintenance', 'run', '--task=loose-objects', '--no-detach')
    directory = repo.root / '.git/objects/pack'
    candidate(repo, tool, *task, '--auto')
    assert not list(directory.glob('*.pack'))
    repo.setup('config', 'maintenance.loose-objects.auto', '1')
    repo.setup('config', 'maintenance.loose-objects.batchSize', '2')
    candidate(repo, tool, *task, '--auto')
    first, = directory.glob('loose-*.idx')
    assert len(repo.setup('show-index', data=first.read_bytes()).splitlines()) == 2
    assert repo.setup('count-objects', '-v').startswith(b'count: 4\n')
    candidate(repo, tool, *task)
    assert len(list(directory.glob('loose-*.pack'))) == 2
    assert repo.setup('count-objects', '-v').startswith(b'count: 2\n')
    candidate(repo, tool, *task)
    assert repo.setup('count-objects', '-v').startswith(b'count: 0\n')
    assert objects(repo) == before
    repo.setup('fsck', '--full')


def check_loose_removal(repo, tool):
    seed(repo)
    root = repo.root / '.git/objects'
    ids = []
    for i in range(1536):
        data = f'duplicate {i}'.encode()
        raw = f'blob {len(data)}\0'.encode() + data
        oid = hashlib.new(repo.algo, raw).hexdigest()
        loose = root / oid[:2] / oid[2:]
        loose.parent.mkdir(exist_ok=True)
        loose.write_bytes(zlib.compress(raw))
        os.utime(loose, (1000000000, 1000000000))
        ids.append(oid)
    repo.setup('pack-objects', '.git/objects/pack/pack', data=('\n'.join(ids) + '\n').encode())
    before = objects(repo)
    candidate(repo, tool, 'prune-packed')
    assert all(not (root / oid[:2] / oid[2:]).exists() for oid in ids)
    assert objects(repo) == before
    repo.setup('fsck', '--full')


def check_auto_retention(repo, tool):
    seed(repo)
    git = repo.setup
    git('config', 'gc.auto', '6700')
    git('repack', '-ad')
    root = repo.root / '.git'
    log = root / 'gc.log'
    hook = repo.write('.git/hooks/pre-auto-gc', b'#!/bin/sh\necho ran >>runs\n')
    hook.chmod(0o755)
    runs = repo.root / 'runs'
    # With the default threshold only the 28th name in fanout 17 triggers GC.
    def sample():
        for i in range(100000):
            data = f'pending-{i}'.encode()
            raw = f'blob {len(data)}\0'.encode() + data
            if hashlib.new(repo.algo, raw).digest()[0] == 0x17:
                yield data

    blobs = sample()
    for _ in range(28):
        git('hash-object', '-w', '--stdin', data=next(blobs))
    candidate(repo, tool, 'gc', '--no-detach')
    assert len(list((root / 'objects/17').iterdir())) == 28
    for _ in range(2):
        candidate(repo, tool, 'gc', '--auto', '--no-detach')
    assert not runs.exists() and not log.exists()
    for _ in range(27):
        git('hash-object', '-w', '--stdin', data=next(blobs))
    candidate(repo, tool, 'gc', '--auto', '--no-detach')
    assert not runs.exists()
    git('hash-object', '-w', '--stdin', data=next(blobs))
    before = objects(repo)
    candidate(repo, tool, 'gc', '--auto')
    end = monotonic() + 30
    while not log.exists() or (root / 'gc.pid').exists():
        assert monotonic() < end, 'detached GC did not finish with a warning'
        sleep(.05)
    assert log.read_bytes() == b"warning: There are too many unreachable loose objects; run 'git prune' to remove them.\n"
    code, _, err = repo.call(tool, ['gc', '--auto'])
    assert code == 0 and b'The last gc run reported' in err and runs.read_bytes() == b'ran\n'
    assert objects(repo) == before
    git('fsck', '--full')


def check_detach(repo, tool):
    seed(repo)
    gitdir = repo.root / '.git'
    info = gitdir / 'objects/info'
    log = gitdir / 'gc.log'
    locks = [gitdir / 'gc.pid', gitdir / 'gc.log.lock', gitdir / 'objects/maintenance.lock']

    def wait_for(path):
        end = monotonic() + 60
        while monotonic() < end:
            if path.exists() and not any(p.exists() for p in locks):
                return
            sleep(.05)
        raise AssertionError((path, [p for p in locks if p.exists()]))

    before = objects(repo)
    candidate(repo, tool, 'maintenance', 'run', '--task=commit-graph', '--detach')
    wait_for(info / 'commit-graphs/commit-graph-chain')
    repo.setup('commit-graph', 'verify')
    candidate(repo, tool, 'gc', '--detach')
    wait_for(info / 'commit-graph')
    assert not log.exists()
    repo.setup('commit-graph', 'verify')
    repo.setup('fsck', '--full')
    assert objects(repo) == before
    # Hold a graph lock to make the detached phase report an error. The
    # diagnostic must survive, not leak down the caller's stderr pipe.
    busy = info / 'commit-graph.lock'
    busy.write_bytes(b'ours')
    repo.setup('commit', '--allow-empty', '-qm', 'graph changed')
    candidate(repo, tool, 'gc', '--detach')
    wait_for(log)
    assert log.stat().st_size and busy.read_bytes() == b'ours'
    busy.unlink()
    candidate(repo, tool, 'gc', '--no-detach')
    assert not log.exists()
    repo.setup('fsck', '--full')


def cruft_singletons(repo, sizes):
    seed(repo)
    root = repo.root / '.git/objects'
    result = {}
    for i, size in enumerate(sizes):
        data = hashlib.shake_256(bytes([i])).digest(size)
        oid = repo.setup('hash-object', '-w', '--stdin', data=data).strip().decode()
        age = 1400000000 + i * 10000
        os.utime(root / oid[:2] / oid[2:], (age, age))
        repo.setup('repack', '-dn', '--cruft', '--combine-cruft-below-size=1')
        table, = set((root / 'pack').glob('*.mtimes')) - result.keys()
        result[table] = (oid, age)
    return result


def cruft_members(repo):
    groups = []
    for table in (repo.root / '.git/objects/pack').glob('*.mtimes'):
        idx = table.with_suffix('.idx')
        repo.setup('verify-pack', str(idx))
        ids = [line.split()[1].decode() for line in repo.setup('show-index', data=idx.read_bytes()).splitlines()]
        data = table.read_bytes()
        trailer = hashlib.new(repo.algo).digest_size
        assert data[-trailer:] == hashlib.new(repo.algo, data[:-trailer]).digest()
        assert data[12 + len(ids)*4:-trailer] == bytes.fromhex(table.stem[5:])
        groups.append(sorted((oid, int.from_bytes(data[12+i*4:16+i*4], 'big')) for i, oid in enumerate(ids)))
    repo.setup('fsck', '--strict', '--full')
    return sorted(groups)


def check_combine_cruft(repo, tool):
    packs = cruft_singletons(repo, [32, 48, 512, 2048])
    one, two, boundary, large = packs
    limit = boundary.with_suffix('.pack').stat().st_size
    assert two.with_suffix('.pack').stat().st_size < limit < large.with_suffix('.pack').stat().st_size
    for table in packs:
        os.utime(table, (1200000000, 1200000000))
    before = {p: (p.stat().st_ino, p.read_bytes()) for p in boundary.parent.iterdir()}
    for value in ('-1', 'invalid', ''):
        code, _, _ = repo.call(tool, ['repack', '-dn', '--cruft', '--combine-cruft-below-size='+value])
        assert code == 129, (value, code)
        assert before == {p: (p.stat().st_ino, p.read_bytes()) for p in boundary.parent.iterdir()}
    candidate(repo, tool, 'repack', '-dn', '--cruft', '--combine-cruft-below-size='+str(limit))
    assert not one.exists() and not two.exists()
    for table in (boundary, large):
        assert table.stat().st_mtime == 1200000000 and before[table] == (table.stat().st_ino, table.read_bytes())
    assert cruft_members(repo) == sorted([sorted([packs[one], packs[two]]), [packs[boundary]], [packs[large]]])
    candidate(repo, tool, 'repack', '-dn', '--cruft', '--combine-cruft-below-size', '1k')
    assert cruft_members(repo) == sorted([sorted([packs[one], packs[two], packs[boundary]]), [packs[large]]])
    candidate(repo, tool, 'repack', '-dn', '--cruft', '--combine-cruft-below-size=0')
    assert cruft_members(repo) == [sorted(packs.values())]


def check_cruft_rewrite(repo, tool):
    packs = cruft_singletons(repo, [32, 48])
    expired, live = packs.values()
    cmd = ['repack', '-dn', '--cruft', '--max-cruft-size=1M', '--cruft-expiration=@1400005000']
    candidate(repo, tool, *cmd)
    assert cruft_members(repo) == [[live]]
    assert expired[0].encode() not in objects(repo)
    table, = (repo.root / '.git/objects/pack').glob('*.mtimes')
    payload = table.read_bytes()
    os.utime(table, (1200000000, 1200000000))
    candidate(repo, tool, *cmd)
    assert table.stat().st_mtime > 1200000000, 'pruning did not refresh the reused cruft table'
    assert table.read_bytes() == payload and cruft_members(repo) == [[live]]
    # A local clone can share the original table. Rewriting here must
    # never freshen the other repository's copy.
    peer = repo.root / 'shared.mtimes'
    os.link(table, peer)
    os.utime(peer, (1200000000, 1200000000))
    candidate(repo, tool, *cmd)
    assert peer.stat().st_mtime == 1200000000 and peer.read_bytes() == payload
    assert cruft_members(repo) == [[live]]


def check_combine_expiration(repo, tool):
    packs = cruft_singletons(repo, [32, 128, 256])
    expired, first, second = packs.values()
    candidate(repo, tool, 'repack', '-dn', '--cruft', '--combine-cruft-below-size=1', '--cruft-expiration=@1400005000')
    assert cruft_members(repo) == [sorted([first, second])]
    assert expired[0].encode() not in objects(repo)


def check_combine_retained(repo, tool):
    packs = cruft_singletons(repo, [32, 48, 512])
    one, two, retained = packs
    oid, _ = packs[retained]
    repo.setup('update-ref', 'refs/tags/recovered', oid)
    old = retained.read_bytes()
    args = ['repack', '--cruft', '-dn', '--combine-cruft-below-size=256']
    candidate(repo, tool, *args)
    assert retained.read_bytes() == old
    assert cruft_members(repo) == sorted([sorted([packs[one], packs[two]]), [packs[retained]]])
    ordinary = [idx for idx in retained.parent.glob('*.idx') if not idx.with_suffix('.mtimes').exists()]
    assert any(oid.encode() in repo.setup('show-index', data=idx.read_bytes()) for idx in ordinary)
    candidate(repo, tool, *args, '--cruft-expiration=never')
    assert not retained.exists()
    assert cruft_members(repo) == [sorted([packs[one], packs[two]])]
    assert repo.setup('cat-file', 'blob', oid) == hashlib.shake_256(bytes([2])).digest(512)


def check_cruft_refresh(repo, tool):
    seed(repo)
    git = repo.setup
    root = repo.root / '.git/objects'
    ages = {}
    for data in (b'packed', b'loose', b'unchanged'):
        oid = git('hash-object', '-w', '--stdin', data=data).strip().decode()
        ages[oid] = 1500000000
        os.utime(root / oid[:2] / oid[2:], (ages[oid], ages[oid]))
    git('repack', '--cruft', '-dn')
    packed, loose, _ = ages
    checksum = git('pack-objects', '.git/objects/pack/pack', data=packed.encode() + b'\n').strip().decode()
    ages[packed] += 5000
    os.utime(root / 'pack' / f'pack-{checksum}.pack', (ages[packed], ages[packed]))
    git('hash-object', '-w', '--stdin', data=b'loose')
    ages[loose] += 8000
    os.utime(root / loose[:2] / loose[2:], (ages[loose], ages[loose]))
    for step in range(3):
        if step:
            ages[loose] += 1
            os.utime(root / loose[:2] / loose[2:], (ages[loose], ages[loose]))
        previous, = (root / 'pack').glob('*.mtimes')
        candidate(repo, tool, 'repack', '--cruft', '--max-cruft-size=1M', '-dn')
        table, = (root / 'pack').glob('*.mtimes')
        assert previous != table and not previous.with_suffix('.pack').exists()
        assert table.read_bytes()[12:24] == b''.join(ages[oid].to_bytes(4, 'big') for oid in sorted(ages))
        git('verify-pack', str(table.with_suffix('.idx')))
        git('fsck', '--full')


def check_cruft(repo, tool):
    seed(repo)
    ages = {}
    for age in [1000000000, 1500000030, 1600000000]:
        oid = repo.setup('hash-object', '-w', '--stdin', data=b'single unreachable blob' + str(age).encode()).strip().decode()
        os.utime(repo.root / '.git/objects' / oid[:2] / oid[2:], (age, age))
        ages[oid] = age
    before = objects(repo)
    for attempt in range(3):
        if attempt == 2:
            # Same pack contents, but a loose copy advances one age.
            oid = next(iter(ages))
            copy = repo.root / '.git/objects' / oid[:2] / oid[2:]
            assert copy.is_file()
            ages[oid] += 10000
            os.utime(copy, (ages[oid], ages[oid]))
        candidate(repo, tool, 'repack', '--cruft', '-dn')
        repo.setup('fsck', '--full')
        assert objects(repo) == before
        sidecar, = (repo.root / '.git/objects/pack').glob('*.mtimes')
        checksum = bytes.fromhex(sidecar.stem.removeprefix('pack-'))
        assert sidecar.with_suffix('.pack').read_bytes().endswith(checksum)
        payload = b'MTME' + (1).to_bytes(4, 'big') + (1 if repo.algo == 'sha1' else 2).to_bytes(4, 'big')
        payload += b''.join(ages[oid].to_bytes(4, 'big') for oid in sorted(ages)) + checksum
        assert sidecar.read_bytes() == payload + hashlib.new(repo.algo, payload).digest()

    # Confirm retention, then set up the pack-only incremental fixture.
    for oid, age in ages.items():
        copy = repo.root / '.git/objects' / oid[:2] / oid[2:]
        assert copy.stat().st_mtime == age
        copy.unlink()
    repo.setup('fsck', '--full')
    assert objects(repo) == before

    # Incremental packing must preserve the existing cruft pack and its
    # ages verbatim. A corrupt age trailer fails before adding a new pack.
    repo.setup('commit', '--allow-empty', '-qm', 'incremental')
    before = objects(repo)
    data = sidecar.read_bytes()
    sidecar.chmod(0o644)
    sidecar.write_bytes(data[:-1] + bytes([data[-1] ^ 1]))
    snapshot = {p: p.read_bytes() for p in sidecar.parent.iterdir()}
    code, out, err = repo.call(tool, ['repack', '-dn'])
    assert code and not out and b'invalid pack mtimes' in err, (code, out, err)
    assert snapshot == {p: p.read_bytes() for p in sidecar.parent.iterdir()}
    sidecar.write_bytes(data)
    oid = next(iter(ages))
    blob = repo.setup('cat-file', 'blob', oid)
    copy = repo.write(f'.git/objects/{oid[:2]}/{oid[2:]}', zlib.compress(f'blob {len(blob)}\0'.encode() + blob))
    receipt = copy.stat().st_ino, copy.stat().st_mtime_ns
    code, out, err = repo.call(tool, ['repack', '-dn'])
    assert code and not out and b'loose copy of cruft object' in err, (code, out, err)
    assert (copy.stat().st_ino, copy.stat().st_mtime_ns) == receipt
    # A caller-selected pack prefix must not bypass the same preflight.
    renamed = [(p, p.with_name('pack-A-' + p.name[5:])) for p in sidecar.parent.glob(sidecar.stem + '.*')]
    for src, dst in renamed:
        src.rename(dst)
    snapshot = {p: p.read_bytes() for p in sidecar.parent.iterdir()}
    code, out, err = repo.call(tool, ['repack', '-dn'])
    assert code and not out and b'loose copy of cruft object' in err, (code, out, err)
    assert snapshot == {p: p.read_bytes() for p in sidecar.parent.iterdir()}
    for src, dst in renamed:
        dst.rename(src)
    copy.unlink()
    kept = {p: (p.stat().st_ino, p.read_bytes()) for p in sidecar.parent.glob(sidecar.stem + '.*')}
    candidate(repo, tool, 'repack', '-dn')
    assert objects(repo) == before and len(list(sidecar.parent.glob('*.pack'))) == 3
    assert all((p.stat().st_ino, p.read_bytes()) == expected for p, expected in kept.items())
    repo.setup('fsck', '--full')

    # A new, unreachable tree still needs one old, packed blob. The two
    # other old blobs have no users and must expire on the next collection.
    child, *expired = sorted(ages)
    tree = repo.setup('mktree', data=f'100644 blob {child}\tchild\n'.encode()).strip()
    candidate(repo, tool, 'gc', '--no-detach', '--cruft')
    repo.setup('fsck', '--full')
    assert objects(repo) == (before | {tree}) - {oid.encode() for oid in expired}
    candidate(repo, tool, 'gc', '--no-detach', '--prune=now')
    repo.setup('fsck', '--full')
    assert objects(repo) == before - {oid.encode() for oid in ages}


def check_graph_links(repo, tool):
    repo.setup('config', 'core.ignorecase', 'false')
    seed(repo)
    for name in ('middle', 'tip'):
        repo.write('a', name.encode())
        repo.setup('commit', '-qam', name)
    repo.setup('reflog', 'expire', '--expire=all', '--all')
    repo.setup('repack', '-adn')
    repo.setup('commit-graph', 'write', '--reachable')
    repo.setup('commit-graph', 'verify')
    path = repo.root / '.git/objects/info/commit-graph'
    valid = path.read_bytes()
    expected = repo.setup('-c', 'core.commitGraph=false', 'rev-parse', 'HEAD~2^{tree}')
    assert repo.call(tool, ['rev-parse', 'HEAD~2^{tree}'])[:2] == (0, expected)
    width = 20 if repo.algo == 'sha1' else 32
    def chunk(name):
        i = next(i for i in range(8, 8 + valid[6] * 12, 12) if valid[i:i + 4] == name)
        return int.from_bytes(valid[i + 4:i + 12], 'big')
    def raw(rev):
        return bytes.fromhex(repo.setup('rev-parse', rev).decode())
    def row(rev):
        return next(i for i in range(3) if valid[chunk(b'OIDL') + i*width:chunk(b'OIDL') + (i+1)*width] == raw(rev))
    # Both alternatives are valid offsets. In particular the grandparent
    # is present and has a lower generation, but is not the actual parent.
    start = chunk(b'CDAT') + row('HEAD') * (width + 16)
    assert valid[start:start + width] == raw('HEAD^{tree}')
    assert int.from_bytes(valid[start + width:start + width + 4], 'big') == row('HEAD~1')
    # The index also roots the tip tree, so corrupt the middle tree instead.
    middle = chunk(b'CDAT') + row('HEAD~1') * (width + 16)
    assert valid[middle:middle + width] == raw('HEAD~1^{tree}')
    before = objects(repo)
    saved = repo.base / 'packed'
    shutil.copytree(repo.root, saved)
    for field, offset, replacement in [('parent', start + width, row('HEAD~2').to_bytes(4, 'big')),
                                        ('tree', middle, raw('HEAD~2^{tree}'))]:
        body = bytearray(valid[:-width])
        body[offset:offset + len(replacement)] = replacement
        body.extend(hashlib.new(repo.algo, body).digest())
        for binary in (repo.git, tool):
            shutil.rmtree(repo.root)
            shutil.copytree(saved, repo.root)
            path.chmod(0o644)
            path.write_bytes(body)
            assert repo.call(repo.git, ['commit-graph', 'verify'])[0] != 0
            code, _, err = repo.call(binary, ['repack', '-ad'])
            remaining = objects(repo)
            fsck = repo.call(repo.git, ['-c', 'core.commitGraph=false', 'fsck', '--full'])[0]
            print(repo.algo, field, binary.name, 'repack', code, 'lost', sorted(before - remaining), 'physical fsck', fsck, flush=True)
            if binary == tool:
                assert not code and not fsck and remaining == before, (field, code, err, fsck, before - remaining)
                path.write_bytes(valid)
                repo.setup('fsck', '--full')


def check_crc_retirement(repo, tool):
    seed(repo)
    repo.setup('repack', '-adn')
    packs = repo.root / '.git/objects/pack'
    def reject(idx, count):
        original = idx.read_bytes()
        width = hashlib.new(repo.algo).digest_size
        assert int.from_bytes(original[1028:1032], 'big') == count
        damaged = bytearray(original[:-width])
        damaged[1032 + count * width] ^= 1
        damaged.extend(hashlib.new(repo.algo, damaged).digest())
        idx.chmod(0o644)
        idx.write_bytes(damaged)
        def snapshot():
            return {p.name: (p.stat().st_ino, p.read_bytes()) for p in packs.iterdir() if p.is_file()}
        before = snapshot()
        for command in (['repack', '-adn'], ['repack', '--cruft', '-dn'], ['gc', '--no-detach']):
            code, out, err = repo.call(tool, command)
            assert code and b'CRC' in err, (command, code, out, err)
            assert snapshot() == before
        idx.write_bytes(original)
        repo.setup('fsck', '--full')

    # A complete source can defer CRC verification until the copy. Force a
    # distinct output, which must never be published on a failed join.
    idx, = packs.glob('*.idx')
    count = len(objects(repo))
    repo.setup('commit', '--allow-empty', '-qm', 'new tip')
    reject(idx, count)
    prefix = '.git/objects/pack/pack'
    blob = repo.setup('hash-object', '-w', '--stdin', data=b'unreachable in a second pack').strip()
    digest = repo.setup('pack-objects', '--index-version=2', prefix, data=blob + b'\n').strip().decode()
    repo.setup('prune-packed')
    # Also reject a damaged row omitted from the output entirely.
    reject(packs / f'pack-{digest}.idx', 1)
    before = objects(repo)
    candidate(repo, tool, 'repack', '-Adn')
    assert before == objects(repo)
    repo.setup('fsck', '--full')


def check_retention(repo, tool):
    seed(repo)
    # A staging process has prepared its destination but has not linked
    # the object yet. The fanout must still be the same directory later.
    root = repo.root / '.git/objects'
    dest = next(root / f'{n:02x}' for n in range(256) if not (root / f'{n:02x}').exists())
    dest.mkdir()
    prior = dest.stat()
    # Only fanouts that lost a file may be removed. Dry runs leave both
    # the staged directory and the object to be pruned untouched.
    for name, args in [('expired', ['prune', '--expire=now']), ('packed', ['prune-packed'])]:
        for n in range(256):
            payload = f'{name}-{n}'.encode()
            oid = repo.setup('hash-object', '--stdin', data=payload).strip().decode()
            loose = root / oid[:2] / oid[2:]
            if not loose.parent.exists():
                break
        assert not loose.parent.exists()
        repo.setup('hash-object', '-w', '--stdin', data=payload)
        if name == 'packed':
            repo.setup('pack-objects', '.git/objects/pack/pack', data=oid.encode() + b'\n')
            # Batch object reads still succeed from the pack if the pending name is lost.
            receipt = loose.stat()
            assert repo.call(tool, [*args, '-n']) == (0, b'', b'')
            candidate(repo, tool, *args)
            assert loose.is_file() and dest.stat().st_ino == prior.st_ino
            current = loose.stat()
            assert os.path.samestat(current, receipt) and current.st_mtime_ns == receipt.st_mtime_ns
            os.utime(loose, (1000000000, 1000000000))
            removal = b'rm -f ' + os.fsencode(loose.relative_to(repo.root)) + b'\n'
            assert repo.call(tool, [*args, '-n']) == (0, removal, b'')
        else:
            candidate(repo, tool, *args, '-n')
        assert loose.exists() and dest.stat().st_ino == prior.st_ino
        candidate(repo, tool, *args)
        assert not loose.parent.exists() and dest.stat().st_ino == prior.st_ino
    repo.setup('repack', '-adn')  # discard the intentionally unreachable packed probe
    # An unpublished commit can be very recent even when a sibling in
    # the same cruft pack is old. Only explicit -ad discards both.
    tree = repo.setup('rev-parse', 'HEAD^{tree}').strip().decode()
    packed = set()
    for label, age in [('old', 1000000000), ('recent', 1900000000)]:
        oid = repo.setup('commit-tree', tree, '-p', 'HEAD', '-m', label).strip()
        os.utime(repo.root / '.git/objects' / oid[:2].decode() / oid[2:].decode(), (age, age))
        packed.add(oid)
    repo.setup('repack', '--cruft', '-dn')
    repo.setup('hash-object', '-w', '--stdin', data=b'unpacked')
    # -ad must not extend the expiration request to an independent loose
    # copy that already existed before the old pack was retired.
    duplicate = repo.setup('hash-object', '-w', '--stdin', data=b'duplicate').strip()
    repo.setup('pack-objects', '.git/objects/pack/pack', data=duplicate + b'\n')
    before = objects(repo)
    saved = repo.base / 'saved'
    shutil.copytree(repo.root, saved)
    for args in [('-ad',), ('-Ad',), ('-a',), ('--cruft', '-d'), ('-ad', '--keep-unreachable')]:
        expected = before - packed if args == ('-ad',) else before
        for binary in (repo.git, tool):
            shutil.rmtree(repo.root)
            shutil.copytree(saved, repo.root)
            candidate(repo, binary, 'repack', *args)
            repo.setup('fsck', '--full')
            actual = objects(repo)
            assert actual == expected, (binary, args, expected - actual, actual - expected)
            assert not list((repo.root / '.git/objects/pack').glob('*.keep'))


def check_repack_hook(repo, tool):
    seed(repo)
    git = repo.setup
    blob = git('hash-object', '-w', '--stdin', data=b'old child').strip()
    tree = git('mktree', data=b'100644 blob ' + blob + b'\tfile\n').strip()
    old = git('hash-object', '-w', '--stdin', data=b'discard').strip()
    new = git('hash-object', '-w', '--stdin', data=b'new').strip()
    root = repo.root / '.git/objects'
    for oid in (blob, tree, old, new):
        when = int(time()) + (1000 if oid == new else -2000)
        os.utime(root / oid[:2].decode() / oid[2:].decode(), (when, when))
    cmd = ['repack', '--cruft', '--cruft-expiration=now', '-d']
    assert repo.call(tool, ['-c', 'gc.recentObjectsHook=exit 1', *cmd])[0]
    assert not list((root / 'pack').glob('*.pack'))
    for opts, expected in [(['-c', 'gc.recentObjectsHook=echo ' + tree.decode()], {blob, tree, new}), ([], {new})]:
        candidate(repo, tool, *opts, *cmd)
        table, = (root / 'pack').glob('*.mtimes')
        rows = git('show-index', data=table.with_suffix('.idx').read_bytes()).splitlines()
        assert {row.split()[1] for row in rows} == expected
        git('fsck', '--full')


def check_recent_hook(repo, tool):
    seed(repo)
    git = repo.setup
    blob = git('hash-object', '-w', '--stdin', data=b'child').strip()
    tree = git('mktree', data=b'100644 blob ' + blob + b'\ta\n').strip()
    other = git('hash-object', '-w', '--stdin', data=b'other').strip()
    git('repack', '--cruft', '-dn')
    before = objects(repo)
    cmd = ['gc', '--no-detach', '--prune=now']
    for bad in ['echo invalid', 'exit 7']:
        assert repo.call(tool, ['-c', 'gc.recentObjectsHook=' + bad, *cmd])[0]
        assert objects(repo) == before
    for oid in (tree, other):
        git('config', '--add', 'gc.recentObjectsHook', 'echo ' + oid.decode())
    for args in [cmd, ['prune', '--expire=now']]:
        victim = git('hash-object', '-w', '--stdin', data=b'victim').strip()
        candidate(repo, tool, *args)
        assert objects(repo) == before and victim not in before
        assert git('cat-file', 'blob', blob.decode()) == b'child'
        git('fsck', '--full')


def check_gc_archive_refusal(repo, tool):
    seed(repo)
    git = repo.setup
    oid = git('hash-object', '-w', '--stdin', data=b'archive me').strip().decode()
    git('repack', '--cruft', '-dn')
    pack = repo.root / '.git/objects/pack'
    before = {p: p.read_bytes() for p in pack.glob('pack-*')}
    for cmd in [['gc', '--no-detach', '--cruft', '--prune=now'], ['repack', '-d', '--cruft', '--cruft-expiration=now']]:
        assert repo.call(tool, [*cmd, '--expire-to=missing/pack'])[0]
        assert {p: p.read_bytes() for p in pack.glob('pack-*')} == before
        assert git('cat-file', 'blob', oid) == b'archive me'
    dest = repo.root.parent / 'archive'
    dest.mkdir()
    victim = git('hash-object', '-w', '--stdin', data=b'old').strip().decode()
    os.utime(repo.root / '.git/objects' / victim[:2] / victim[2:], (1500000000, 1500000000))
    candidate(repo, tool, 'gc', '--no-detach', '--cruft', '--prune=1.day', '--expire-to=' + str(dest / 'pack'))
    table, = dest.glob('*.mtimes')
    assert git('verify-pack', '-v', str(table.with_suffix('.idx'))).split()[0] == victim.encode()
    assert int.from_bytes(table.read_bytes()[12:16], 'big') == 1500000000
    assert victim.encode() not in objects(repo) and git('cat-file', 'blob', oid) == b'archive me'
    git('fsck', '--full')


def island_tips(repo):
    git = repo.setup
    common = hashlib.shake_256(b'island').digest(4096)
    blobs = []
    for name in ('one', 'two'):
        blob = git('hash-object', '-w', '--stdin', data=common + name.encode()).strip()
        tree = git('mktree', data=b'100644 blob ' + blob + b'\tfile\n').strip().decode()
        commit = git('commit-tree', tree, '-m', name).strip().decode()
        git('update-ref', f'refs/heads/team/{name}/main', commit)
        blobs.append(blob)
    return blobs


def island_rows(repo, index, blobs):
    listing = repo.setup('verify-pack', '-v', str(index))
    rows = [row for line in listing.splitlines() if (row := line.split()) and row[0] in blobs]
    assert sorted(row[0] for row in rows) == sorted(blobs), listing
    return [row for row in rows if len(row) == 7]


def check_pack_islands(repo, tool):
    blobs = island_tips(repo)
    git = repo.setup
    all_ids = objects(repo)
    def run(name, pattern, flags, delta):
        args = ['-c', 'pack.island=' + pattern, 'pack-objects', '--delta-base-offset', *flags]
        data = b'' if '--all' in flags else b'\n'.join(blobs) + b'\n'
        code, out, err = repo.call(tool, args, data)
        assert code == 0, (args, err)
        if '--stdout' in flags:
            pack = repo.write(name + '.pack', out)
            git('index-pack', '--strict', pack.name)
            index = pack.with_suffix('.idx')
        else:
            index = repo.root / (name + '-' + out.strip().decode() + '.idx')
        rows = island_rows(repo, index, blobs)
        assert len(rows) == int(delta), (name, rows)
        ids = {l.split()[1] for l in git('show-index', data=index.read_bytes()).splitlines()}
        assert ids == (all_ids if '--all' in flags else set(blobs))
    separate = 'refs/heads/team/(.*)/main'
    flags = ['--stdout', '--all', '--delta-islands']
    run('separate', separate, flags, False)
    run('shared', 'refs/heads/team', flags, True)
    run('disabled', separate, [*flags, '--no-delta-islands'], True)
    run('named', separate, ['--all', '--delta-islands', 'named'], False)
    # An explicit object list does not start the island revision walk.
    run('listed', separate, ['--delta-islands', 'listed'], True)
    git('repack', '-adf')
    run('packed', separate, flags, False)
    for dest in ('--stdout', 'bad-island'):
        code, out, _ = repo.call(tool, ['-c', 'pack.island=(', 'pack-objects', '--all', '--delta-islands', dest])
        assert code == 128 and not out and not list(repo.root.glob('bad-island*'))
    git('fsck', '--full', '--strict')


def check_forced_tree_deltas(repo, tool):
    data = bytearray()
    for i in range(480):
        file = i * 17 % 320
        body = f'file {file} revision {i}\n'.encode()
        data += (f'commit refs/heads/main\ncommitter Author <author@example.invalid> {1600000000 + i} +0000\n'
                 f'data 4\nedit\nM 100644 inline dir-{file // 20:02}/file-{file:03}\ndata {len(body)}\n').encode()
        data += body + b'\n\n'
    repo.setup('fast-import', '--quiet', data=bytes(data))
    before = objects(repo)
    candidate(repo, tool, 'repack', '-adf')
    idx, = (repo.root / '.git/objects/pack').glob('*.idx')
    rows = [line.split() for line in repo.setup('verify-pack', '-v', str(idx)).splitlines() if b' tree ' in line]
    assert sum(len(row) == 7 for row in rows) * 3 > len(rows) * 2
    assert objects(repo) == before
    repo.setup('fsck', '--strict', '--full')


def check_island_patterns(repo, tool):
    blobs = island_tips(repo)
    def repack(patterns, delta, *opts):
        config = [arg for pattern in patterns for arg in ('-c', 'pack.island=' + pattern)]
        candidate(repo, tool, *config, 'repack', '-adf', *opts)
        idx, = (repo.root / '.git/objects/pack').glob('*.idx')
        assert len(island_rows(repo, idx, blobs)) == int(delta), patterns
        repo.setup('fsck', '--strict', '--full')
    split = '^refs/heads/([^/]+)/([^/]+)/main$'
    shared = 'refs/heads/([^/]+)/'
    repack([split], False, '-i')
    repack([split, shared], True, '--delta-islands')
    repack([shared, split], False, '--delta-islands')
    repack(['refs/heads/team/(.*)/ma$'], True, '-i')
    repo.setup('config', 'repack.useDeltaIslands', 'true')
    repack([split], False)
    repack([split], True, '--no-delta-islands')
    repack([split], False, '--no-delta-islands', '-i')


def check_island_aliases(repo, tool):
    blobs = island_tips(repo)
    git = repo.setup
    one = git('rev-parse', 'team/one/main').strip()
    aliases = [f'create refs/heads/team/alias{i}/main '.encode() + one for i in range(64)]
    git('update-ref', '--stdin', data=b'\n'.join(aliases) + b'\n')
    # All aliases of the first tip share one reachability set. A core
    # alias must still select that set for the first output layer.
    candidate(repo, tool, '-c', 'pack.island=refs/heads/team/(.*)/main',
              '-c', 'pack.islandCore=alias42', 'repack', '-adfi')
    idx, = (repo.root / '.git/objects/pack').glob('*.idx')
    assert not island_rows(repo, idx, blobs)
    rows = git('show-index', data=idx.read_bytes()).splitlines()
    offsets = {row.split()[1]: int(row.split()[0]) for row in rows}
    assert offsets[blobs[0]] < offsets[blobs[1]]
    git('fsck', '--strict', '--full')


def check_midx_islands(repo, tool):
    git = repo.setup
    blobs = island_tips(repo)
    root = repo.root / '.git/objects/pack'
    for name in ('one', 'two'):
        git('pack-objects', '--revs', '.git/objects/pack/pack', data=f'team/{name}/main\n'.encode())
    git('prune-packed')
    git('multi-pack-index', 'write')
    before = set(root.glob('*.idx'))
    assert len(before) == 2
    expected = objects(repo)
    # A list-based repack may reuse complete runs instead of redeltifying.
    # Compare to the same writer without islands, not another encoder's layout.
    control = repo.base / 'plain'
    shutil.copytree(repo.root, control)
    candidate(repo, tool, '-C', str(control), '-c', 'repack.useDeltaIslands=false', 'multi-pack-index', 'repack')
    plain = control / '.git/objects/pack'
    reference, = [p for p in plain.glob('*.idx') if root / p.name not in before]
    candidate(repo, tool, '-c', 'repack.useDeltaIslands=true', '-c', 'pack.island=refs/heads/team/(.*)/main',
              'multi-pack-index', 'repack')
    added, = set(root.glob('*.idx')) - before
    assert island_rows(repo, added, blobs) == island_rows(repo, reference, blobs)
    assert {row.split()[1] for row in git('show-index', data=added.read_bytes()).splitlines()} == expected
    assert before <= set(root.glob('*.idx')) and objects(repo) == expected
    git('multi-pack-index', 'verify')
    git('fsck', '--strict', '--full')


def check_delta_islands(repo, tool):
    git = repo.setup
    common = hashlib.shake_256(b'common').digest(10240)
    def tip(name, suffix, parent=None):
        blob = git('hash-object', '-w', '--stdin', data=common + suffix).strip()
        tree = git('mktree', data=b'100644 blob ' + blob + b'\tfile\n').strip().decode()
        args = ['-p', parent] if parent else []
        commit = git('commit-tree', tree, *args, '-m', name).strip().decode()
        git('update-ref', 'refs/heads/' + name, commit)
        return blob, commit
    one, _ = tip('one', b'1')
    two, _ = tip('two', b'12')
    def bases(pattern, *ids):
        candidate(repo, tool, '-c', 'pack.island=' + pattern, 'repack', '-adi')
        git('fsck', '--full')
        return git('cat-file', '--batch-check=%(deltabase)', data=b'\n'.join(ids) + b'\n').splitlines()
    assert bases('refs/heads', one) == [two]
    assert bases('refs/heads/(.*)', one, two) == [b'0' * len(one)] * 2
    root, parent = tip('root', b'root')
    one, _ = tip('one', b'1', parent)
    two, _ = tip('two', b'12-long', parent)
    assert bases('refs/heads/(.*)', one, two) == [root, root]


def check_shallow_graph(repo, tool):
    seed(repo)
    git = repo.setup
    git('commit', '--allow-empty', '-qm', 'boundary')
    git('commit', '--allow-empty', '-qm', 'tip')
    backend = git('rev-parse', '--show-ref-format').strip().decode()
    git('clone', '-q', '--depth=2', '--ref-format=' + backend, repo.root.as_uri(), '../copy')
    copy = repo.base / 'copy'
    prefix = ['-C', str(copy)]
    assert git(*prefix, 'rev-parse', '--show-ref-format').strip().decode() == backend
    repo.env['GIT_NO_LAZY_FETCH'] = '1'
    git(*prefix, 'tag', '-a', 'again', '-m', 'same tip')
    git(*prefix, 'tag', 'blob', 'HEAD:a')
    marker = copy / '.git/shallow'
    boundary = git('rev-parse', 'HEAD^')
    missing = git('rev-parse', 'HEAD^^').strip().decode()
    assert marker.read_bytes() == boundary
    assert git(*prefix, 'rev-list', '--count', '--all') == b'2\n'
    assert repo.call(repo.git, [*prefix, 'cat-file', '-e', missing])[0]
    refs = git(*prefix, 'show-ref')
    task = ['--auto', '--task=commit-graph']
    # Multiple tips name the same commit. Count its boundary once, never
    # the absent parent, even in the detached parent's eligibility check.
    for limit, expected in [(0, 1), (-1, 0), (2, 0), (3, 1), (100, 1)]:
        cmd = [*prefix, '-c', f'maintenance.commit-graph.auto={limit}', 'maintenance']
        result = repo.call(tool, [*cmd, 'is-needed', *task])
        assert result == (expected, b'', b''), (limit, result)
    for mode in ('--detach', '--no-detach'):
        result = repo.call(tool, [*prefix, 'maintenance', 'run', mode, '--quiet', *task])
        assert result == (0, b'', b''), (mode, result)
    assert marker.read_bytes() == boundary and git(*prefix, 'show-ref') == refs
    assert repo.call(repo.git, [*prefix, 'cat-file', '-e', missing])[0]
    assert not list((copy / '.git/objects/info').glob('commit-graph*'))
    assert not (copy / '.git/objects/maintenance.lock').exists()
    git(*prefix, 'fsck', '--full', '--strict')


def check_shallow_repack(repo, tool):
    seed(repo)
    git = repo.setup
    git('commit', '--allow-empty', '-qm', 'live')
    live = git('rev-parse', 'HEAD')
    old = git('commit-tree', 'HEAD^{tree}', '-p', 'HEAD^', '-m', 'old')
    git('branch', 'old', old.strip().decode())
    git('clone', '-q', '--depth=1', '--no-single-branch', repo.root.as_uri(), '../copy')
    prefix = ['-C', '../copy']
    marker = repo.base/'copy/.git/shallow'
    assert sorted(marker.read_bytes().splitlines()) == sorted([live.strip(), old.strip()])
    git(*prefix, 'update-ref', '-d', 'refs/remotes/origin/old')
    tree = git(*prefix, 'rev-parse', 'HEAD^{tree}').strip().decode()
    body = git(*prefix, 'cat-file', 'tree', tree)
    duplicate = marker.parent / 'objects' / tree[:2] / tree[2:]
    duplicate.parent.mkdir(exist_ok=True)
    duplicate.write_bytes(zlib.compress(f'tree {len(body)}\0'.encode() + body))
    candidate(repo, tool, *prefix, 'repack', '-adfl')
    assert not duplicate.exists()
    assert marker.read_bytes() == live
    assert repo.call(repo.git, [*prefix, 'cat-file', '-e', old.strip().decode()])[0] != 0
    git(*prefix, 'fsck', '--full')


def check_boundary(repo, tool, case):
    seed(repo)
    git = repo.setup
    repo.write('a', b'second')
    git('commit', '-qam', 'second')
    git('config', 'uploadpack.allowFilter', 'true')
    partial = case == 'prune-partial'
    git('clone', '-q', '--no-checkout', '--filter=blob:none' if partial else '--depth=1', repo.root.as_uri(), '../copy')
    repo.env['GIT_NO_LAZY_FETCH'] = '1'
    copy = repo.base / 'copy'
    prefix = ['-C', str(copy)]
    inventory = [*prefix, 'rev-list', '--objects', '--all', '--missing=print']
    before = git(*inventory)
    if partial:
        assert sum(line.startswith(b'?') for line in before.splitlines()) == 2
    else:
        assert (copy / '.git/shallow').read_bytes() == git('rev-parse', 'HEAD')
    oid = git(*prefix, 'hash-object', '-w', '--stdin', data=b'expire me').strip().decode()
    cmd = [*prefix, 'prune', '--expire=now']
    if partial:
        cmd.append('--exclude-promisor-objects')
    for mode in ('--full', '--connectivity-only'):
        candidate(repo, tool, *prefix, 'fsck', mode)
    code, out, err = repo.call(tool, [*cmd, '-n'])
    assert code == 0 and oid.encode() in out, (code, out, err)
    git(*prefix, 'cat-file', '-e', oid)
    candidate(repo, tool, *cmd)
    assert repo.call(repo.git, [*prefix, 'cat-file', '-e', oid])[0] != 0
    assert git(*inventory) == before
    git(*prefix, 'fsck', '--full')
    candidate(repo, tool, *prefix, 'fsck', '--full')
    # Missing history without its boundary evidence must block expiration.
    if partial:
        marker, = (copy / '.git/objects/pack').glob('*.promisor')
    else:
        marker = copy / '.git/shallow'
    if not partial:
        marker.write_bytes(marker.read_bytes() + b'\n')
        assert repo.call(tool, [*prefix, 'fsck', '--full'])[0] != 0
        assert repo.call(tool, cmd)[0] != 0
    marker.unlink()
    git(*prefix, 'hash-object', '-w', '--stdin', data=b'expire me')
    assert repo.call(tool, [*prefix, 'fsck', '--full'])[0] != 0
    assert repo.call(tool, cmd)[0] != 0
    git(*prefix, 'cat-file', '-e', oid)


def check_index_promisor(repo, tool):
    git = repo.setup
    directory = repo.root / '.git/objects/pack'
    git('config', 'remote.origin.promisor', 'true')
    repo.env['GIT_NO_LAZY_FETCH'] = '1'
    tree = git('hash-object', '--stdin', data=b'missing tree').strip()
    parent = git('hash-object', '--stdin', data=b'missing parent').strip()
    author = b'A <a@example.org> 1700000000 +0000\n'
    body = (b'tree ' + tree + b'\nparent ' + parent + b'\nauthor ' + author +
            b'committer ' + author + b'\npartial\n')
    commit = git('hash-object', '-t', 'commit', '-w', '--stdin', data=body)
    data = git('pack-objects', '--stdout', data=commit)
    digest = data[-len(parent)//2:].hex()
    marker = directory / f'pack-{digest}.promisor'
    keep = marker.with_suffix('.keep')
    args = ['index-pack', '--stdin', '--promisor=first', '--keep=pin']
    code, out, err = repo.call(tool, args, data)
    assert (code, out) == (0, b'keep\t' + digest.encode() + b'\n'), (code, out, err)
    assert marker.read_bytes() == b'first\n' and keep.read_bytes() == b'pin\n'
    git('prune-packed')
    code, out, err = repo.call(tool, ['index-pack', '--stdin', '--promisor=second', '--keep'], data)
    assert (code, out) == (0, b'pack\t' + digest.encode() + b'\n'), (code, out, err)
    assert marker.read_bytes() == b'first\n' and keep.read_bytes() == b'pin\n'
    assert objects(repo) == {commit.strip()}
    assert git('cat-file', 'commit', commit.strip().decode()) == body
    git('fsck', '--full', '--strict')


def mixed_chain(repo, count, merge=False):
    git = repo.setup
    blob = git('hash-object', '-w', '--stdin', data=b'obj').strip()
    tree = git('mktree', data=b'100644 blob ' + blob + b'\tf\n').strip()
    commits = []
    for i in range(count):
        parents = ['-p', commits[-1].decode()] if commits else []
        if merge and i == count - 1:
            parents.extend(['-p', commits[0].decode()])
        commits.append(git('commit-tree', tree.decode(), '-m', str(i), *parents).strip())
    return [blob, tree, *commits]


def check_outside_errors(repo, tool, case):
    git = repo.setup
    directory = repo.root / '.git/objects'
    packs = directory / 'pack'
    entries = mixed_chain(repo, 4)
    parent = entries[2]
    incoming = [oid for oid in entries if oid != parent]
    data = git('pack-objects', '--stdout', '--window=0', data=b'\n'.join(reversed(incoming)) + b'\n')
    digest = data[-hashlib.new(repo.algo).digest_size:].hex()

    def loose(oid):
        return directory / oid[:2].decode() / oid[2:].decode()

    donor = loose(parent)
    saved = repo.root / 'parent'
    donor.rename(saved)
    args = ['index-pack', '--stdin']
    if case == 'index-outside-strict':
        # A normal strict receive may not silently treat a missing parent as promised.
        code, out, err = repo.call(tool, [*args, '--strict'], data)
        assert (code, out) == (128, b''), (code, out, err)
        assert not donor.exists() and not list(packs.glob('pack-*'))
    else:
        donor.write_bytes(loose(entries[0]).read_bytes() if case == 'index-outside-type' else b'invalid')
        image = donor.stat().st_ino, donor.read_bytes()
        code, out, err = repo.call(tool, [*args, '--promisor=original'], data)
        assert code == 128 and (donor.stat().st_ino, donor.read_bytes()) == image, (code, out, err)
        # Git discovers the bad external object after emitting its receipt.
        # The native writer must stop before publishing either index.
        if tool == repo.git:
            assert out == b'pack\t' + digest.encode() + b'\n'
            assert (packs / f'pack-{digest}.pack').read_bytes() == data
            assert (packs / f'pack-{digest}.promisor').read_bytes() == b'original\n'
            assert (packs / f'pack-{digest}.idx').is_file()
            return
        assert not out, (out, err)
    if tool != repo.git:
        assert not list(packs.iterdir())
    saved.replace(donor)
    check_duplicate_receipts(repo, tool, case, data, entries, incoming, set(entries[2:-1]))


def check_crossing_parent_type(repo, tool, case):
    git = repo.setup
    directory = repo.root / '.git/objects'
    blob = git('hash-object', '-w', '--stdin', data=b'obj').strip()
    # An empty tree leaves only the parent's declared kind to compare
    # with the verified incoming object. A second link cannot catch it.
    tree = git('mktree', data=b'' if case.endswith('-only') else b'100644 blob ' + blob + b'\tf\n').strip()
    who = b'Test <test@example.org> 1700000000 +0000\n'
    # Only the external commit is malformed. Even if the blob was already
    # selected via its tree it must not satisfy a parent edge.
    body = (b'tree ' + tree + b'\nparent ' + blob + b'\nauthor ' + who + b'committer ' + who + b'\nbad\n')
    parent = git('hash-object', '--literally', '-w', '-t', 'commit', '--stdin', data=body).strip()
    tip = git('commit-tree', tree.decode(), '-p', parent.decode(), '-m', 'tip').strip()
    data = git('pack-objects', '--stdout', '--window=0', data=tip + b'\n' + blob + b'\n')
    digest = data[-hashlib.new(repo.algo).digest_size:].hex()
    donors = [directory / oid[:2].decode() / oid[2:].decode() for oid in (parent, tree, blob)]
    if case.endswith(('-fresh', '-only')):
        donors.pop().unlink()
    saved = {p: (p.stat().st_ino, p.read_bytes()) for p in donors}
    code, out, err = repo.call(tool, ['index-pack', '--stdin', '--promisor=original'], data)
    assert code == 128, (code, out, err)
    assert all((p.stat().st_ino, p.read_bytes()) == image for p, image in saved.items())
    packs = directory / 'pack'
    if tool == repo.git:
        # Git runs its dependency traversal after announcing the primary.
        assert out == b'pack\t' + digest.encode() + b'\n'
        assert (packs / f'pack-{digest}.pack').read_bytes() == data
        assert (packs / f'pack-{digest}.promisor').read_bytes() == b'original\n'
        assert list(packs.glob('*.idx')) == [packs / f'pack-{digest}.idx']
    else:
        assert not out and not list(packs.iterdir()), (out, err)


def check_index_crossing(repo, tool, case):
    git = repo.setup
    directory = repo.root / '.git/objects'
    entries = mixed_chain(repo, 4)
    # Blob, tree, then four commits from oldest to newest. An omitted
    # intermediate commit is traversed locally; its incoming parent is
    # included even when the receiver did not request that parent directly.
    omitted, missing, expected = {
        'index-crossing-older': ([3], [1], [2, 3, 4]),
        'index-crossing-newer': ([4], [1], [2, 3, 4]),
        'index-crossing-stop': ([4], [2], [3, 4]),
        'index-crossing-packed': ([4], [1], [2, 3, 4]),
        'index-crossing-marked': ([4], [1], [2, 3, 4]),
        'index-crossing-split': ([2, 4], [1], [2, 3, 4]),
        'index-crossing-tree': ([1], [4], [0, 1, 2]),
        'index-crossing-roots': ([1, 2], [4], [0, 1, 2]),
        'index-crossing-combined': ([1, 3], [], [0, 1, 2, 3, 4]),
        'index-crossing-deep': ([1, 3, 4], [], [0, 1, 2, 3, 4]),
        'index-crossing-fresh-leaf': ([1], [0], [0, 1, 2, 3, 4]),
        'index-crossing-fresh-refresh': ([1], [0, 4], [0, 1, 2]),
        'index-crossing-fresh-root': ([3], [2], [2, 3, 4]),
        'index-crossing-fresh-parent': ([4], [3], [2, 3, 4]),
        'index-crossing-fresh-both': ([1, 3], [0, 2], [0, 1, 2, 3, 4]),
        'index-crossing-fresh-deep': ([1, 3, 4], [0, 2], [0, 1, 2, 3, 4]),
    }[case]
    incoming = [oid for i, oid in enumerate(entries) if i not in omitted]
    data = git('pack-objects', '--stdout', '--window=0', data=b'\n'.join(reversed(incoming)) + b'\n')
    if case in ('index-crossing-packed', 'index-crossing-marked'):
        git('pack-objects', str(directory / 'pack/pack'), data=entries[3] + b'\n')
        donor, = (directory / 'pack').glob('*.pack')
        os.utime(donor, (1500000000, 1500000000))
        if case.endswith('-marked'):
            donor.with_suffix('.promisor').write_bytes(b'peer\n')
        git('prune-packed')
    for i in missing:
        name = entries[i].decode()
        (directory / name[:2] / name[2:]).unlink()
    assert objects(repo) == set(entries) - {entries[i] for i in missing}
    check_duplicate_receipts(repo, tool, case, data, entries, incoming, {entries[i] for i in expected})


def check_fresh_delta(repo, tool, case):
    git = repo.setup
    directory = repo.root / '.git/objects'
    # Only the delta is needed by the local tree or parent. Its base must
    # not be pulled into the protection pack, even for a forward reference.
    if '-blob-' in case:
        kind = 'blob'
        base, target = [git('hash-object', '-w', '--stdin', data=body).strip()
                        for body in (b'base' * 100, b'new content' * 100)]
        tree = git('mktree', data=b'100644 blob ' + target + b'\tf\n').strip()
        tip = git('commit-tree', tree.decode(), '-m', 'tip').strip()
        entries = [base, target, tip, tree]
        expected = {tree, target}
    else:
        kind = 'commit'
        blob, tree, target, parent, tip = mixed_chain(repo, 3)
        base = tip
        entries = [base, target, tree, blob, parent]
        expected = {parent, target}
    order = list(range(len(entries) - 1))
    if case.endswith('-forward'):
        order[:2] = [1, 0]
    offsets = {1} if case.endswith('-ofs') else set()
    data = literal_delta_pack(repo, entries, order, {1: 0}, offsets, kind)
    for oid in (base, target):
        name = oid.decode()
        (directory / name[:2] / name[2:]).unlink()
    incoming = entries[:-1]
    assert objects(repo) == set(entries) - {base, target}
    check_duplicate_receipts(repo, tool, case, data, entries, incoming, expected)
    digest = data[-len(base)//2:].hex()
    index = directory / 'pack' / f'pack-{digest}.idx'
    rows = git('verify-pack', '-v', str(index)).splitlines()
    assert [line.split()[6] for line in rows if line.startswith(target + b' ')] == [base]
    for oid in (base, target):
        name = oid.decode()
        assert not (directory / name[:2] / name[2:]).exists()


def check_crossing_blob(repo, tool, case):
    git = repo.setup
    directory = repo.root / '.git/objects/pack'
    blob = git('hash-object', '-w', '--stdin', data=b'obj').strip()
    tree = git('mktree', data=b'100644 blob ' + blob + b'\tf\n').strip()
    entries = [blob, tree]
    incoming = [blob]
    protected = {blob, tree}
    if case in ('index-crossing-blob-packed', 'index-crossing-blob-marked', 'index-crossing-blob-tag'):
        git('pack-objects', str(directory / 'pack'), data=blob + b'\n')
        donor, = directory.glob('*.pack')
        os.utime(donor, (1500000000, 1500000000))
        if not case.endswith('-packed'):
            donor.with_suffix('.promisor').write_bytes(b'peer\n')
        git('prune-packed')
    if case == 'index-crossing-blob-tag':
        git('tag', '-a', 'inner', '-m', 'inner', blob.decode())
        git('tag', '-a', 'outer', '-m', 'outer', 'inner')
        inner = git('rev-parse', 'inner').strip()
        tip = git('rev-parse', 'outer').strip()
        entries.append(inner)
        protected = {blob, inner}
    else:
        if case.endswith(('-nested', '-shared', '-boundary')):
            body = b'040000 tree ' + tree + b'\ta\n'
            if case.endswith('-shared'):
                body += b'100644 blob ' + blob + b'\tb\n040000 tree ' + tree + b'\tc\n'
            if case.endswith('-boundary'):
                incoming.append(tree)
                protected.clear()
            tree = git('mktree', data=body).strip()
            entries.append(tree)
            protected.add(tree)
        tip = git('commit-tree', tree.decode(), '-m', 'tip').strip()
    entries.append(tip)
    incoming.append(tip)
    data = git('pack-objects', '--stdout', '--window=0', data=b'\n'.join(reversed(incoming)) + b'\n')
    check_duplicate_receipts(repo, tool, case, data, entries, incoming, protected)


def check_index_outside(repo, tool, case):
    git = repo.setup
    repo.env['GIT_NO_LAZY_FETCH'] = '1'
    git('config', 'remote.origin.promisor', 'true')
    directory = repo.root / '.git/objects'
    # A missing external parent or explicit tag target is a valid promise
    # but triggers refresh, unlike a physically available target.
    sha1 = repo.algo == 'sha1'
    count, missing, expected = {
        'index-outside-tree': (4, [1], [2, 4]),
        'index-outside-chain': (4, [1], [2, 3, 4] if sha1 else [2, 3]),
        'index-outside-tag': (4, [1], [2, 4, 6]),
        'index-outside-tag-parent': (4, [4], [2, 6]),
        'index-outside-tag-missing': (4, [6], [2, 4]),
        'index-outside-tag-both': (4, [1, 6], [2, 4]),
        'index-outside-shared': (4, [1], [2, 4]),
        'index-outside-shared-missing': (4, [2], []),
        'index-outside-packed': (4, [1], [2, 4]),
        'index-outside-marked': (4, [1], [4]),
        'index-outside-root': (4, [2], []),
        'index-outside-first': (4, [2, 4], []),
        'index-outside-late': (4, [4], [2]),
        'index-outside-blob': (6, [0], [2, 3, 4, 5, 6]),
        'index-outside-repeat': (6, [1], [2, 4] if sha1 else [2, 4, 5, 6]),
        'index-outside-parent': (6, [3], [2, 4, 5] if sha1 else [2, 4, 5, 6]),
        'index-outside-several': (6, [3, 5], [2, 4] if sha1 else [2]),
    }[case]
    entries = mixed_chain(repo, count)
    if case.startswith('index-outside-tag'):
        entries.append(git('hash-object', '-w', '--stdin', data=b'external').strip())
        outside = 6
    else:
        outside = 2
    target = entries[outside]
    if case.startswith(('index-outside-tag', 'index-outside-shared')):
        # Two tag edges must occupy just one probe slot, including when
        # their target is also referenced as a commit parent.
        kind = b'blob' if outside == 6 else b'commit'
        for i in range(2):
            body = (b'object ' + target + b'\ntype ' + kind + b'\ntag side' + str(i).encode() +
                    b'\ntagger Test <test@example.org> 1700000000 +0000\n\nside\n')
            entries.append(git('hash-object', '-w', '-t', 'tag', '--stdin', data=body).strip())
    # With two unsent ancestors the outgoing set contains only the nearer
    # parent; the external walk, not another slot, supplies its ancestor.
    omitted = entries[2:4] if case == 'index-outside-chain' else [target]
    incoming = [oid for oid in entries if oid not in omitted]
    data = git('pack-objects', '--stdout', '--window=0', data=b'\n'.join(reversed(incoming)) + b'\n')
    if case in ('index-outside-packed', 'index-outside-marked'):
        git('pack-objects', str(directory / 'pack/pack'), data=target + b'\n')
        donor, = (directory / 'pack').glob('*.pack')
        os.utime(donor, (1500000000, 1500000000))
        if case == 'index-outside-marked':
            donor.with_suffix('.promisor').write_bytes(b'peer\n')
        git('prune-packed')
    for i in missing:
        name = entries[i].decode()
        (directory / name[:2] / name[2:]).unlink()
    assert objects(repo) == set(entries) - {entries[i] for i in missing}
    present = set(incoming) if outside in missing else set(entries)
    check_duplicate_receipts(repo, tool, case, data, present, incoming, {entries[i] for i in expected})


def check_shallow_protection(repo, tool, case):
    git = repo.setup
    dot = repo.root / '.git'
    ids = mixed_chain(repo, 5)
    # Positions 0 and 1 are the common blob and tree. Send only the new
    # tip unless the cut itself has a second incoming commit as its parent.
    cuts, first, remove = {
        'index-cut-missing': ([3], 3, True),
        'index-cut-present': ([3], 3, False),
        'index-cut-near': ([5], 5, True),
        'index-cut-several': ([3, 5], 5, True),
        'index-cut-tip': ([6], 6, False),
        'index-cut-internal': ([6], 2, False),
        'index-cut-override': ([3], 5, False),
        'index-cut-ignore': ([3], 2, False),
        'index-cut-invalid': ([3], 3, False),
    }[case]
    incoming = ids[5:] if case == 'index-cut-internal' else ids[6:]
    data = git('pack-objects', '--stdout', '--window=0', data=b'\n'.join(reversed(incoming)) + b'\n')
    removed = ids[2:min(cuts)] if remove else []
    for oid in [*removed, ids[-1]]:
        (dot / 'objects' / oid[:2].decode() / oid[2:].decode()).unlink()
    boundary = dot / 'shallow'
    if case == 'index-cut-invalid':
        boundary.write_bytes(b'invalid\n')
        before = boundary.stat().st_ino
        code, out, err = repo.call(tool, ['index-pack', '--stdin', '--promisor=original'], data)
        assert (code, out) == (128, b''), (code, out, err)
        assert boundary.stat().st_ino == before and boundary.read_bytes() == b'invalid\n'
        assert not list((dot / 'objects/pack').glob('pack-*'))
        if tool != repo.git:
            assert not list((dot / 'objects/pack').iterdir())
    boundary.write_bytes(b''.join(ids[n] + b'\n' for n in cuts))
    files = [boundary]
    if case == 'index-cut-override':
        override = repo.root / 'other'
        override.write_bytes(ids[5] + b'\n')
        repo.env['GIT_SHALLOW_FILE'] = 'other'
        files.append(override)
    elif case == 'index-cut-ignore':
        repo.env['GIT_SHALLOW_FILE'] = ''
    saved = {p: (p.stat().st_ino, p.read_bytes()) for p in files}
    expected = {ids[0], ids[1], *ids[first:-len(incoming)]}
    check_duplicate_receipts(repo, tool, case, data, set(ids) - set(removed), incoming, expected)
    assert all((p.stat().st_ino, p.read_bytes()) == image for p, image in saved.items())
    assert not (dot / 'shallow.lock').exists()


def check_empty_protection(repo, tool, case):
    git = repo.setup
    directory = repo.root / '.git/objects/pack'
    blob, tree, commit = mixed_chain(repo, 1)
    entries = [blob, tree, commit]
    incoming = entries.copy()
    # A tree lookup starts the child. The child's include check then sees
    # the incoming marker and stops at the tree without emitting a row.
    expect = case not in ('index-zero-fresh', 'index-zero-marked', 'index-zero-leaf')
    missing = []
    if case == 'index-zero-tag':
        git('tag', '-a', 'tt', '-m', 'tip', tree.decode())
        incoming[-1] = git('rev-parse', 'tt').strip()
        entries.append(incoming[-1])
    elif case == 'index-zero-leaf':
        incoming.pop()
    elif case == 'index-zero-filtered':
        incoming.remove(blob)
    elif case == 'index-zero-fresh':
        missing = [tree]
    elif case == 'index-zero-local-tree':
        missing = [blob, commit]
    elif case in ('index-zero-subtree', 'index-zero-order'):
        top = git('mktree', data=b'040000 tree ' + tree + b'\td\n').strip()
        entries.append(top)
        incoming[-1] = top
        if case == 'index-zero-order':
            tip = git('commit-tree', top.decode(), '-m', 'x').strip()
            entries.append(tip)
            incoming.append(tip)
            missing = [top]
            # Only SHA256 visits the stored subtree before the absent top.
            expect = repo.algo == 'sha256'
    data = git('pack-objects', '--stdout', '--window=0', data=b'\n'.join(reversed(incoming)) + b'\n')
    if case in ('index-zero-packed', 'index-zero-marked'):
        git('pack-objects', str(directory / 'pack'), data=tree + b'\n')
        donor, = directory.glob('*.pack')
        os.utime(donor, (1500000000, 1500000000))
        if case == 'index-zero-marked':
            donor.with_suffix('.promisor').write_bytes(b'peer\n')
        git('prune-packed')
    for oid in missing:
        (directory.parent / oid[:2].decode() / oid[2:].decode()).unlink()
    check_duplicate_receipts(repo, tool, case, data, entries, incoming, set(), empty_pack=expect)
    if expect:
        empty = git('pack-objects', '--stdout')
        path = directory / f'pack-{empty[-len(blob)//2:].hex()}.pack'
        assert path.read_bytes() == empty and path.with_suffix('.promisor').read_bytes() == b''


def check_protection_collision(repo, tool, case):
    git = repo.setup
    directory = repo.root / '.git/objects/pack'
    size = hashlib.new(repo.algo).digest_size
    blob = git('hash-object', '-w', '--stdin', data=b'payload' * 32).strip()
    tree = git('mktree', data=b'100644 blob ' + blob + b'\tf\n').strip()
    tip = git('commit-tree', tree.decode(), '-m', 'tip').strip()
    git('tag', '-a', 'test', '-m', 'tag', blob.decode())
    tag = git('rev-parse', 'test').strip()
    if 'tree' in case:
        protected, incoming = [tree, blob], [tip]
    else:
        protected = [blob]
        incoming = [tag] if 'external' in case else [blob, tag]
    data = git('pack-objects', '--stdout', data=b'\n'.join(incoming) + b'\n')
    digest = data[-size:].hex()
    primary = directory / f'pack-{digest}.pack'
    level = '0' if 'stored' in case else '9' if 'dense' in case else '6'
    raw = git('pack-objects', '--stdout', '--compression=' + level, data=b'\n'.join(protected) + b'\n')
    peers = []
    for version in (2, 3):
        body = raw[:4] + version.to_bytes(4, 'big') + raw[8:-size]
        checksum = hashlib.new(repo.algo, body).digest()
        flags = ['--keep=peer'] if 'keep' in case else []
        git('index-pack', '--stdin', *flags, data=body + checksum)
        peer = directory / f'pack-{checksum.hex()}.pack'
        os.utime(peer, (1500000000 + version,) * 2)
        peers.append(peer)
    git('prune-packed')
    if 'midx' in case:
        git('multi-pack-index', 'write')

    def inventory():
        return {p: (p.stat().st_ino, p.read_bytes()) for p in directory.iterdir()}

    args = ['index-pack', '--stdin', '--promisor=original']
    if 'pending' in case:
        index = peers[1].with_suffix('.idx')
        pending = repo.root / 'pending-index'
        index.rename(pending)
        saved = inventory()
        code, out, err = repo.call(tool, args, data)
        if tool == repo.git:
            assert (code, out) == (0, b'pack\t' + digest.encode() + b'\n'), (code, out, err)
            assert peers[0].with_suffix('.promisor').read_bytes() == b''
        else:
            assert (code, out) == (128, b''), (code, out, err)
            assert inventory() == saved
        pending.rename(index)
    saved = inventory()
    for attempt in range(3):
        code, out, err = repo.call(tool, args, data)
        assert (code, out) == (0, b'pack\t' + digest.encode() + b'\n'), (code, out, err)
        assert primary.read_bytes() == data
        assert primary.with_suffix('.promisor').read_bytes() == b'original\n'
        marker, = set(directory.glob('*.promisor')) - {primary.with_suffix('.promisor')}
        assert marker.read_bytes() == b''
        if tool == repo.git:
            # An internal blob can be reused from the default-compressed primary.
            if case in ('index-collision-stored', 'index-collision-dense'):
                assert marker.with_suffix('.pack') not in peers
            else:
                assert marker.with_suffix('.pack') == peers[0]
        else:
            # Do not turn either ordinary donor into a promise. Use a new
            # encoding, and reuse the exact protection group on later calls.
            assert marker.with_suffix('.pack') not in peers
            current = inventory()
            assert all(current.get(p) == image for p, image in saved.items())
            if attempt:
                assert current == saved
            saved = current
        packs = set(peers) | {primary, marker.with_suffix('.pack')}
        assert set(directory.glob('*.pack')) == packs
        assert set(directory.glob('*.idx')) == {p.with_suffix('.idx') for p in packs}
        assert all(p.name == 'multi-pack-index' or p.with_suffix('.pack') in packs
                   and p.suffix in ('.idx', '.rev', '.pack', '.keep', '.promisor') for p in directory.iterdir())
        for pack in packs:
            git('verify-pack', str(pack))
            rows = git('show-index', data=pack.with_suffix('.idx').read_bytes()).splitlines()
            expected = incoming if pack == primary else protected
            assert sorted(row.split()[1] for row in rows) == sorted(expected)
            keep = pack.with_suffix('.keep')
            if 'keep' in case and pack in peers:
                assert keep.read_bytes() == b'peer\n'
            else:
                assert not keep.exists()
        if 'midx' in case:
            git('multi-pack-index', 'verify')
        git('fsck', '--strict', '--full')


def check_zero_blocked(repo, tool, case):
    git = repo.setup
    directory = repo.root / '.git/objects/pack'
    entries = mixed_chain(repo, 1)
    data = git('pack-objects', '--stdout', data=b'\n'.join(reversed(entries)) + b'\n')
    digest = data[-hashlib.new(repo.algo).digest_size:].hex()
    peers = []
    for version in (2, 3):
        body = b'PACK' + version.to_bytes(4, 'big') + bytes(4)
        checksum = hashlib.new(repo.algo, body).digest()
        git('index-pack', '--stdin', '--keep=peer', data=body + checksum)
        peers.append(directory / f'pack-{checksum.hex()}.pack')
    if case == 'index-zero-blocked':
        # The second peer has not yet published its index. Its drafts do
        # not establish an existing, verified empty pack.
        peers[1].with_suffix('.idx').rename(repo.root / 'pending-index')
    saved = {p: (p.stat().st_ino, p.read_bytes()) for p in directory.iterdir()}
    args = ['index-pack', '--stdin', '--promisor=original']
    code, out, err = repo.call(tool, args, data)
    if tool == repo.git:
        assert (code, out) == (0, b'pack\t' + digest.encode() + b'\n'), (code, out, err)
        assert peers[0].with_suffix('.promisor').read_bytes() == b''
        assert not peers[1].with_suffix('.promisor').exists()
    elif case == 'index-zero-both':
        assert (code, out) == (0, b'pack\t' + digest.encode() + b'\n'), (code, out, err)
        assert all((p.stat().st_ino, p.read_bytes()) == image for p, image in saved.items())
        assert not any(peer.with_suffix('.promisor').exists() for peer in peers)
        assert len(list(directory.glob('*.idx'))) == 3
    else:
        # An incomplete peer must not be adopted or overwritten.
        assert (code, out) == (128, b''), (code, out, err)
        assert {p: (p.stat().st_ino, p.read_bytes()) for p in directory.iterdir()} == saved
        # Move the second fixture away and retry without the conflict.
        for path in directory.glob(peers[1].stem + '.*'):
            path.rename(repo.root / path.name)
        code, out, err = repo.call(tool, args, data)
        assert (code, out) == (0, b'pack\t' + digest.encode() + b'\n'), (code, out, err)
        assert peers[1].with_suffix('.promisor').read_bytes() == b''
        assert not peers[1].with_suffix('.keep').exists()
        assert not peers[0].with_suffix('.promisor').exists()
        for path, image in saved.items():
            if path.stem == peers[0].stem:
                assert (path.stat().st_ino, path.read_bytes()) == image
    assert peers[0].with_suffix('.keep').read_bytes() == b'peer\n'
    assert (directory / f'pack-{digest}.pack').read_bytes() == data
    assert (directory / f'pack-{digest}.promisor').read_bytes() == b'original\n'
    git('fsck', '--strict', '--full')


def check_zero_collision(repo, tool, case):
    git = repo.setup
    directory = repo.root / '.git/objects/pack'
    empty = git('pack-objects', '--stdout')
    size = hashlib.new(repo.algo).digest_size
    canonical = directory / f'pack-{empty[-size:].hex()}.pack'
    prior = case == 'index-zero-prior'
    ordinary = case in ('index-zero-ordinary', 'index-zero-kept')
    if ordinary or prior:
        flags = ['--promisor=prior'] if prior else ['--keep=peer'] if case == 'index-zero-kept' else []
        git('index-pack', '--stdin', *flags, data=empty)
        assert canonical.read_bytes() == empty
    # A second, unrelated tree must not create another empty pack. Native
    # publication uses a distinct encoding rather than marking a peer's pack.
    for i in range(2):
        blob = git('hash-object', '-w', '--stdin', data=str(i).encode()).strip()
        tree = git('mktree', data=b'100644 blob ' + blob + b'\tf\n').strip()
        tip = git('commit-tree', tree.decode(), '-m', str(i)).strip()
        data = git('pack-objects', '--stdout', '--window=0', data=b'\n'.join([tip, tree, blob]) + b'\n')
        digest = data[-size:].hex()
        primary = directory / f'pack-{digest}.pack'
        saved = {p: (p.stat().st_ino, p.read_bytes()) for p in directory.iterdir()}
        code, out, err = repo.call(tool, ['index-pack', '--stdin', '--promisor=original'], data)
        assert (code, out) == (0, b'pack\t' + digest.encode() + b'\n'), (code, out, err)
        assert primary.read_bytes() == data and primary.with_suffix('.promisor').read_bytes() == b'original\n'
        if tool != repo.git:
            assert all((p.stat().st_ino, p.read_bytes()) == s for p, s in saved.items())
        zero = []
        for idx in directory.glob('*.idx'):
            git('verify-pack', str(idx))
            rows = git('show-index', data=idx.read_bytes()).splitlines()
            if not rows:
                zero.append(idx.with_suffix('.pack'))
            elif idx == primary.with_suffix('.idx'):
                assert len(rows) == 3 and {row.split()[1] for row in rows} == {blob, tree, tip}
        assert canonical.read_bytes() == empty
        if ordinary and tool != repo.git:
            assert not canonical.with_suffix('.promisor').exists()
            alternate, = set(zero) - {canonical}
            body = b'PACK' + (3).to_bytes(4, 'big') + bytes(4)
            assert alternate.read_bytes() == body + hashlib.new(repo.algo, body).digest()
            assert alternate.with_suffix('.promisor').read_bytes() == b''
        else:
            assert zero == [canonical]
            assert canonical.with_suffix('.promisor').read_bytes() == (b'prior\n' if prior else b'')
        assert len(list(directory.glob('*.idx'))) == len(zero) + i + 1
        if case == 'index-zero-kept':
            assert canonical.with_suffix('.keep').read_bytes() == b'peer\n'
        else:
            assert not list(directory.glob('*.keep'))
        assert not list(directory.glob('tmp*')) and not list(directory.glob('*.lock'))
        git('prune-packed')
        git('fsck', '--strict', '--full')


def literal_delta_pack(repo, entries, order, bases, offsets, kind='commit'):
    # Literal deltas make the dependency graph independent of the packer's
    # compression heuristics. Use Git for the complete non-delta entries.
    git = repo.setup
    width = hashlib.new(repo.algo).digest_size
    data = bytearray(b'PACK' + (2).to_bytes(4, 'big') + len(order).to_bytes(4, 'big'))
    starts = {}

    def size(value, bits=7, prefix=0):
        mask = (1 << bits) - 1
        if value <= mask:
            return bytes([prefix | value])
        return bytes([128 | prefix | (value & mask)]) + size(value >> bits)

    for row in order:
        starts[row] = len(data)
        if row not in bases:
            whole = git('pack-objects', '--stdout', data=entries[row] + b'\n')
            data.extend(whole[12:-width])
            continue
        base = bases[row]
        source = git('cat-file', kind, entries[base].decode())
        body = git('cat-file', kind, entries[row].decode())
        delta = bytearray(size(len(source)) + size(len(body)))
        for start in range(0, len(body), 127):
            chunk = body[start:start+127]
            delta.append(len(chunk))
            delta.extend(chunk)
        if row in offsets:
            distance = len(data) - starts[base]
            link = bytes([distance & 127])
            while distance >= 128:
                distance = (distance >> 7) - 1
                link = bytes([128 | (distance & 127)]) + link
            data.extend(size(len(delta), 4, 0x60) + link)
        else:
            data.extend(size(len(delta), 4, 0x70) + bytes.fromhex(entries[base].decode()))
        data.extend(zlib.compress(delta))
    return bytes(data) + hashlib.new(repo.algo, data).digest()


def check_delta_protection(repo, tool, case):
    git = repo.setup
    directory = repo.root / '.git/objects'
    sha1 = repo.algo == 'sha1'
    if case.startswith('index-delta-tree-'):
        # Only the delta tree carries outgoing directory edges. The earlier
        # stored directory starts an empty auxiliary pack, not a blob copy.
        blob = git('hash-object', '-w', '--stdin', data=b'obj').strip()
        entry = b'100644 blob ' + blob + b'\t'
        left, right = [git('mktree', data=entry + name + b'\n').strip() for name in (b'f', b'x')]
        common = b''.join(entry + f'f{i}\n'.encode() for i in range(12))
        base = git('mktree', data=common + b''.join(entry + f'g{i}\n'.encode() for i in range(5))).strip()
        tree = git('mktree', data=common + b'040000 tree ' + left + b'\ty\n040000 tree ' + right + b'\tz\n').strip()
        entries = [base, tree, left, right, blob]
        data = git('pack-objects', '--stdout', data=b'\n'.join(entries) + b'\n')
        bases = {1: 0}
        missing, expected = (2 if case.endswith('-first') else 3), []
    elif case in ('index-delta-ref', 'index-delta-ofs', 'index-delta-parent', 'index-delta-default'):
        entries = mixed_chain(repo, 4)
        flags = ['--delta-base-offset'] if case == 'index-delta-ofs' else []
        data = git('pack-objects', '--stdout', *flags, data=b'\n'.join(reversed(entries)) + b'\n')
        bases = {4: 5, 3: 5, 2: 5}
        missing, expected = (4, [2]) if case == 'index-delta-parent' else (1, [2, 4])
    else:
        entries = mixed_chain(repo, 6)
        order = [7, 6, 5, 4, 3, 2]
        offsets = set()
        if case == 'index-delta-families':
            # The second whole commit is recorded before the first delta.
            bases = {6: 7, 4: 5, 3: 6, 2: 4}
            missing, expected = 4, [2, 3] if sha1 else [2, 6]
        elif case == 'index-delta-mixed':
            # Offset child 6 precedes reference child 5 on the wire only.
            bases = {6: 7, 5: 7, 4: 6, 3: 4, 2: 5}
            offsets = {6, 4, 2}
            missing, expected = 4, [2]
        elif case in ('index-delta-depth', 'index-delta-depth-ofs'):
            # Resolve 6 -> 3 -> 2 before the other branch 5 -> 4.
            bases = {6: 7, 5: 7, 4: 5, 3: 6, 2: 3}
            if case.endswith('-ofs'):
                offsets = set(bases)
            missing, expected = 5, [2, 4] if sha1 else [2]
        else:
            # References can point forward, even to a base at the very end.
            order.reverse()
            bases = {row: row + 1 for row in range(2, 7)}
            missing, expected = 4, [2, 3] if sha1 else [2, 5, 6]
            if case == 'index-delta-empty':
                missing, expected = 3, [] if sha1 else [2, 4, 5, 6]
        data = literal_delta_pack(repo, entries, order + [1, 0], bases, offsets)
    oid = entries[missing].decode()
    (directory / oid[:2] / oid[2:]).unlink()
    assert objects(repo) == set(entries) - {entries[missing]}
    check_duplicate_receipts(repo, tool, case, data, entries, entries, {entries[i] for i in expected},
                             empty_pack=case == 'index-delta-tree-last' or (case == 'index-delta-empty' and sha1))
    digest = data[-len(oid)//2:].hex()
    index = directory / 'pack' / f'pack-{digest}.idx'
    rows = git('verify-pack', '-v', str(index)).splitlines()
    actual = {row[0]: row[6] for line in rows if len(row := line.split()) == 7 and row[0] in entries}
    assert actual == {entries[row]: entries[base] for row, base in bases.items()}, actual


def check_index_mixed(repo, tool, case):
    git = repo.setup
    directory = repo.root / '.git/objects'
    # Git's first lookup miss refreshes the pack list. Keep the inputs fixed:
    # the protected subset depends on object IDs and insertion order, not age.
    count = {'index-mixed-repeat': 6, 'index-mixed-grow': 10, 'index-mixed-large': 20}.get(case, 4)
    entries = mixed_chain(repo, count, case == 'index-mixed-merge')
    commits = entries[2:]
    order = entries if case == 'index-mixed-forward' else reversed(entries)
    data = git('pack-objects', '--stdout', '--window=0', data=b'\n'.join(order) + b'\n')
    if case in ('index-mixed-packed', 'index-mixed-marked'):
        git('pack-objects', str(directory / 'pack/pack'), data=b'\n'.join(commits) + b'\n')
        donor, = (directory / 'pack').glob('*.pack')
        os.utime(donor, (1500000000, 1500000000))
        if case == 'index-mixed-marked':
            donor.with_suffix('.promisor').touch()
        git('prune-packed')
    # Positions in entries, independently observed with Git 2.98. The tree
    # occupies a slot even when its own contents are not being recopied.
    sha1 = repo.algo == 'sha1'
    missing, protected = {
        'index-mixed-tree': ([1], [2, 4]),
        'index-mixed-forward': ([1], [2, 4]),
        'index-mixed-merge': ([1], [2, 4]),
        'index-mixed-packed': ([1], [2, 4]),
        'index-mixed-marked': ([1], []),
        'index-mixed-parent': ([4], [2]),
        'index-mixed-parents-only': ([0, 1, 5], [2, 4]),
        'index-mixed-first': ([2], []),
        'index-mixed-several': ([1, 3, 4], [2]),
        'index-mixed-repeat': ([6], [2, 3, 4, 5] if sha1 else [2]),
        'index-mixed-grow': ([1], [3, 8, 9] if sha1 else [2, 6, 8, 9]),
        'index-mixed-large': ([1], [4, 6, 8, 10, 11, 12, 14, 16, 17, 18, 19, 20] if sha1 else [6, 9, 16]),
    }[case]
    for i in missing:
        name = entries[i].decode()
        (directory / name[:2] / name[2:]).unlink()
    assert objects(repo) == set(entries) - {entries[i] for i in missing}
    check_duplicate_receipts(repo, tool, case, data, entries, entries, {entries[i] for i in protected})


def check_index_virtual_tree(repo, tool, case):
    git = repo.setup
    directory = repo.root / '.git/objects'
    tree = git('mktree').strip()
    entries = [tree]
    if case == 'index-virtual-tag':
        git('tag', '-a', 'empty', '-m', 'empty', tree.decode())
        tag = git('rev-parse', 'empty').strip()
        git('update-ref', '-d', 'refs/tags/empty', tag.decode())
        entries.append(tag)
    else:
        for i in range(4 if case == 'index-virtual-chain' else 1):
            parent = ['-p', entries[-1].decode()] if i else []
            entries.append(git('commit-tree', tree.decode(), '-m', str(i), *parent).strip())
    data = git('pack-objects', '--stdout', data=b'\n'.join(reversed(entries)) + b'\n')
    remove = [tree] if case == 'index-virtual-absent' else entries
    for oid in remove:
        name = oid.decode()
        (directory / name[:2] / name[2:]).unlink()
    # Exercise the receiver's empty-store fast path, not just missing files
    # in existing fanout directories.
    for prefix in {oid[:2].decode() for oid in remove}:
        fanout = directory / prefix
        if not any(fanout.iterdir()):
            fanout.rmdir()
    assert objects(repo) == set(entries) - set(remove)
    check_duplicate_receipts(repo, tool, case, data, entries, entries, {tree})


def check_empty_walk(repo, tool, case):
    git = repo.setup
    directory = repo.root / '.git/objects/pack'
    empty = git('mktree').strip()
    other = git('hash-object', '-w', '--stdin', data=b'other').strip()
    parent = git('mktree', data=b'040000 tree ' + empty + b'\td\n').strip()
    commit = git('commit-tree', empty.decode(), '-m', 'empty').strip()
    git('tag', '-a', 'empty', '-m', 'empty', empty.decode())
    tag = git('rev-parse', 'empty').strip()
    rows = [empty, other]
    if case.endswith('-boundary'):
        rows.append(parent)
    name = git('pack-objects', '.git/objects/pack/pack', data=b'\n'.join(rows) + b'\n').strip().decode()
    donor = directory / f'pack-{name}.pack'
    os.utime(donor, (1500000000,) * 2)
    donor.with_suffix('.promisor').write_bytes(b'peer\n')
    if case.endswith('-midx'):
        git('multi-pack-index', 'write')
    git('prune-packed')
    before = {p: (p.stat().st_ino, p.read_bytes()) for p in directory.iterdir()}
    flags = ['--revs', '--exclude-promisor-objects-best-effort']
    for root in (empty, parent, commit, tag):
        expected = [] if root == parent and parent in rows else sorted({root, empty})
        assert pack_members(repo, tool, *flags, data=root + b'\n') == expected
    # Both the root and a descendant can name the same in-memory tree.
    assert pack_members(repo, tool, *flags, data=empty + b'\n' + commit + b'\n') == sorted([empty, commit])
    assert before == {p: (p.stat().st_ino, p.read_bytes()) for p in directory.iterdir()}
    git('fsck', '--strict', '--full')


def check_empty_retry(repo, tool, case):
    git = repo.setup
    directory = repo.root / '.git/objects/pack'
    empty = git('mktree').strip()
    entries = [empty]
    tree = empty
    if case.startswith('index-empty-dir'):
        names = (b'a', b'b', b'c') if case.endswith('-shared') else (b'd',)
        body = b''.join(b'040000 tree ' + empty + b'\t' + name + b'\n' for name in names)
        tree = git('mktree', data=body).strip()
        entries.append(tree)
    commits = []
    for i in range(4):
        parents = ['-p', commits[-1].decode()] if commits else []
        commits.append(git('commit-tree', tree.decode(), '-m', str(i), *parents).strip())
    entries.extend(commits)
    if case.startswith('index-empty-tag'):
        git('tag', '-a', 'empty', '-m', 'empty', empty.decode())
        entries.append(git('rev-parse', 'empty').strip())
    incoming = entries.copy()
    expected = {empty, *commits[:-1]}
    retry = {empty}
    if case.endswith('-external'):
        incoming.remove(empty)
    elif case.endswith('-split'):
        incoming.remove(commits[0])
    elif case.endswith('-tip'):
        incoming = commits[-1:]
        if tree != empty:
            # The empty directory is only reachable through a local tree,
            # not an outgoing lookup in the incoming tip itself.
            expected.add(tree)
            retry = None
    data = git('pack-objects', '--stdout', '--window=0', data=b'\n'.join(reversed(incoming)) + b'\n')
    if case.endswith('-fresh'):
        for oid in entries:
            name = oid.decode()
            (directory.parent / name[:2] / name[2:]).unlink()
        expected = {empty}
        retry = None
    if case.endswith('-alternate'):
        # A verified singleton in an alternate is not a local receipt.
        keep = repo.root / 'borrowed/pack'
        keep.mkdir(parents=True)
        name = git('pack-objects', 'borrowed/pack/pack', data=empty + b'\n').strip().decode()
        marker = keep / f'pack-{name}.promisor'
        marker.write_bytes(b'peer\n')
        os.utime(marker.with_suffix('.pack'), (1500000000,) * 2)
        repo.write('.git/objects/info/alternates', b'../../borrowed\n')
        before = {p: (p.stat().st_ino, p.read_bytes()) for p in keep.iterdir()}
    if case.endswith(('-packed', '-marked', '-singleton', '-midx')):
        rows = [empty] if case.endswith('-singleton') else entries
        name = git('pack-objects', '.git/objects/pack/pack', data=b'\n'.join(rows) + b'\n').strip().decode()
        pack = directory / f'pack-{name}.pack'
        os.utime(pack, (1500000000,) * 2)
        if case.endswith(('-marked', '-singleton')):
            pack.with_suffix('.promisor').touch()
            if case.endswith('-marked'):
                expected = {empty}
            retry = None
        if case.endswith('-midx'):
            git('multi-pack-index', 'write')
            retry = None
        git('prune-packed')
    check_duplicate_receipts(repo, tool, case, data, entries, incoming, expected, retry=retry)
    if case.endswith('-alternate'):
        assert before == {p: (p.stat().st_ino, p.read_bytes()) for p in keep.iterdir()}


def check_empty_unreferenced(repo, tool, case):
    git = repo.setup
    empty = git('mktree').strip()
    blob = git('hash-object', '-w', '--stdin', data=b'').strip()
    # A zero-length blob and the presence of an empty tree in the incoming
    # pack are not themselves outgoing tree lookups.
    tree = git('mktree', data=b'100644 blob ' + blob + b'\tf\n').strip()
    entries = [empty, blob, tree]
    if case.endswith('-commit'):
        entries.append(git('commit-tree', tree.decode(), '-m', 'nonempty').strip())
    data = git('pack-objects', '--stdout', data=b'\n'.join(entries) + b'\n')
    check_duplicate_receipts(repo, tool, case, data, entries, entries, set(), empty_pack=case.endswith('-commit'))


def check_index_midx(repo, tool, case):
    git = repo.setup
    directory = repo.root / '.git/objects/pack'
    entries = mixed_chain(repo, 4)
    blob, tree, *commits = entries
    incoming = entries
    expected = {blob, tree, *commits[:-1]}
    donors = [(entries, False)]
    split = case.endswith('-split')
    preferred = case.startswith('index-midx-prefer-')
    if case in ('index-midx-disabled', 'index-midx-blob'):
        if case.endswith('-disabled'):
            git('config', 'core.multiPackIndex', 'false')
        else:
            donors = [([blob], False)]
        expected = set(commits[:-1])
    elif case == 'index-midx-marked':
        donors = [(entries, True)]
        expected = set()
    elif case in ('index-midx-tree', 'index-midx-tree-split'):
        donors = [([tree], False), ([blob, *commits], True)]
        expected = {blob, tree}
    elif case in ('index-midx-stop', 'index-midx-stop-split'):
        donors = [([tree], True), ([blob, *commits], False)]
        expected = set(commits[:-1])
    elif case == 'index-midx-late-split':
        donors = [([blob, *commits], False), ([tree], False)]
    elif case == 'index-midx-early-split':
        donors = [([tree], False), ([blob, *commits], False)]
    elif case == 'index-midx-loose-leaf':
        donors = [([tree, *commits], False)]
    elif case == 'index-midx-retry':
        # On retry only the indexed tree still wins over the marked packs.
        donors = [([tree], False)]
    elif case == 'index-midx-tag':
        git('tag', '-a', 'test', '-m', 'tag', commits[0].decode())
        tag = git('rev-parse', 'test').strip()
        donors = [(entries.copy(), False)]
        entries.append(tag)
        incoming = [tag, tree, blob]
        expected = {blob, tree, commits[0]}
    elif preferred:
        # Both packs have the tree. Force the older pack to win.
        donors = [(entries, False), ([tree, commits[-1]], True)]
        if case.endswith('-marked'):
            donors.reverse()
            expected = set(commits[:-1])
    elif case.startswith('index-midx-nested-'):
        outer = git('mktree', data=b'040000 tree ' + tree + b'\td\n').strip()
        tip = git('commit-tree', outer.decode(), '-p', commits[-1].decode(), '-m', 'tip').strip()
        entries.extend([outer, tip])
        expected.update([outer, commits[-1]])
        if case.endswith('-stop'):
            donors = [([tree], True), ([blob, *commits, outer, tip], False)]
            expected.difference_update([blob, tree])
        else:
            donors = [([outer, tip], False), ([blob, tree, *commits], False)]
    elif case == 'index-midx-cut':
        repo.write('.git/shallow', commits[2] + b'\n')
        incoming = [blob, tree, *commits[2:]]
        expected = {blob, tree, commits[2]}
    elif case == 'index-midx-external':
        incoming = [blob, tree, *commits[1:]]
    data = git('pack-objects', '--stdout', '--window=0', data=b'\n'.join(reversed(incoming)) + b'\n')
    names = []
    for i, (rows, marked) in enumerate(donors):
        name = git('pack-objects', '.git/objects/pack/pack', data=b'\n'.join(rows) + b'\n').strip().decode()
        pack = directory / f'pack-{name}.pack'
        names.append(pack.name)
        os.utime(pack, (1500000000 + i,) * 2)
        if marked:
            pack.with_suffix('.promisor').touch()
        if split:
            git('multi-pack-index', 'write', '--incremental')
    if not split:
        flags = ['--preferred-pack=' + names[0]] if preferred else []
        git('-c', 'core.multiPackIndex=true', 'multi-pack-index', 'write', *flags)
    if case == 'index-midx-unindexed':
        # A newer marked pack outside the MIDX has the right row count,
        # but the tip in place of its parent. It cannot satisfy the request.
        rows = [blob, tree, *commits[:2], commits[-1]]
        name = git('pack-objects', '.git/objects/pack/pack', data=b'\n'.join(rows) + b'\n').strip().decode()
        pack = directory / f'pack-{name}.pack'
        os.utime(pack, (1500000002,) * 2)
        pack.with_suffix('.promisor').touch()
    git('prune-packed')
    git('-c', 'core.multiPackIndex=true', 'multi-pack-index', 'verify')
    if split:
        assert len(list((directory / 'multi-pack-index.d').glob('*.midx'))) == len(donors)
    else:
        assert (directory / 'multi-pack-index').is_file()
    retry = {blob, tree} if case == 'index-midx-retry' else None
    check_duplicate_receipts(repo, tool, case, data, entries, incoming, expected, retry=retry)
    git('-c', 'core.multiPackIndex=true', 'multi-pack-index', 'verify')


def check_index_duplicate(repo, tool, case):
    git = repo.setup
    directory = repo.root / '.git/objects/pack'
    repo.env['GIT_NO_LAZY_FETCH'] = '1'
    git('config', 'remote.origin.promisor', 'true')
    empty = case == 'index-duplicate-empty'
    entries = []
    if not empty:
        blob = git('hash-object', '-w', '--stdin', data=b'content').strip()
        entries.append(blob)
    tree = git('mktree', data=b'' if empty else b'100644 blob ' + blob + b'\tf\n').strip()
    entries.append(tree)
    commits = []
    for i in range(4):
        parents = commits[-1:]
        if case == 'index-duplicate-merge':
            # The two siblings reference the same root. Emit that root once.
            parents = [commits[0]] if i == 2 else commits[1:] if i == 3 else parents
        flags = [arg for parent in parents for arg in ('-p', parent.decode())]
        commits.append(git('commit-tree', tree.decode(), '-m', str(i), *flags).strip())
    entries.extend(commits)
    incoming = entries.copy()
    if case == 'index-duplicate-external':
        incoming.remove(commits[0])
    data = git('pack-objects', '--stdout', '--window=0', data=b'\n'.join(reversed(incoming)) + b'\n')
    digest = data[-hashlib.new(repo.algo).digest_size:].hex()
    protected = set(commits[:-1])
    if empty:
        protected.add(tree)
    if case in ('index-duplicate-packed', 'index-duplicate-marked'):
        source = git('pack-objects', '.git/objects/pack/pack', data=b'\n'.join(entries) + b'\n').strip().decode()
        assert source != digest
        pack = directory / f'pack-{source}.pack'
        os.utime(pack, (1500000000, 1500000000))
        if case == 'index-duplicate-marked':
            pack.with_suffix('.promisor').write_bytes(b'peer\n')
            protected.clear()
        git('prune-packed')
    elif case in ('index-duplicate-fresh', 'index-duplicate-tip'):
        # Neither a new tip nor a direct blob is a parent or tree lookup.
        missing = entries if case == 'index-duplicate-fresh' else [commits[-1], blob]
        for oid in missing:
            name = oid.decode()
            (directory.parent / name[:2] / name[2:]).unlink()
        if case == 'index-duplicate-fresh':
            protected.clear()
    check_duplicate_receipts(repo, tool, case, data, entries, incoming, protected, retry={tree} if empty else None)


def check_duplicate_receipts(repo, tool, case, data, entries, incoming, protected, *, retry=None, empty_pack=False):
    git = repo.setup
    directory = repo.root / '.git/objects/pack'
    digest = data[-hashlib.new(repo.algo).digest_size:].hex()
    primary = directory / f'pack-{digest}.idx'

    def inventory():
        paths = {}
        for path in directory.iterdir():
            if case.startswith('index-midx-') and path.name == 'multi-pack-index.d':
                assert case.endswith('-split') and not path.is_symlink()
                paths[path] = (path.stat().st_ino, None)
                paths.update({p: (p.stat().st_ino, p.read_bytes()) for p in path.iterdir()})
            else:
                paths[path] = (path.stat().st_ino, path.read_bytes())
        return paths

    before = inventory()
    args = ['index-pack', '--stdin', '--promisor=original']
    if case.startswith('index-delta-') and case != 'index-delta-default':
        # Parallel Git workers can finish sibling deltas in either order.
        args.append('--threads=1')
    if case.startswith('index-tag-'):
        args.append('--rev-index')
    # Exercise both possible output versions and a further retry.
    for attempt in range(4 if retry or case.startswith(('index-midx-', 'index-empty-')) else 2):
        code, out, err = repo.call(tool, args, data)
        assert (code, out) == (0, b'pack\t' + digest.encode() + b'\n'), (code, out, err)
        assert primary.with_suffix('.pack').read_bytes() == data
        assert primary.with_suffix('.promisor').read_bytes() == b'original\n'
        extra = []
        for idx in directory.glob('*.idx'):
            git('verify-pack', str(idx))
            rows = git('show-index', data=idx.read_bytes()).splitlines()
            ids = {row.split()[1] for row in rows}
            assert len(ids) == len(rows)
            if idx == primary:
                assert ids == set(incoming)
            elif idx not in before:
                assert idx.with_suffix('.promisor').read_bytes() == b''
                extra.append(ids)
        if retry and attempt:
            assert len(extra) == 2 and retry in extra and protected in extra, extra
        else:
            assert extra == ([protected] if protected or empty_pack else []), (case, attempt, extra, protected)
        after = inventory()
        assert before.items() <= after.items()
        assert all(p.parent == directory and p.suffix in ('.idx', '.rev', '.pack', '.promisor')
                   for p in after.keys() - before.keys())
        if case not in ('index-tag-packed', 'index-tag-marked'):
            assert not list(directory.glob('*.keep'))
        assert not list(directory.glob('*.lock'))
        if not attempt:
            first = after
            git('prune-packed')
        elif retry and attempt == 1:
            assert first.keys() <= after.keys()
            if tool != repo.git:
                assert first.items() <= after.items()
            first = after
        elif tool != repo.git:
            assert after == first
        assert objects(repo) == set(entries)
        git('fsck', '--strict', '--full')


def check_index_local_links(repo, tool):
    git = repo.setup
    directory = repo.root / '.git/objects/pack'
    git('config', 'remote.origin.promisor', 'true')
    repo.env['GIT_NO_LAZY_FETCH'] = '1'
    blob = git('hash-object', '-w', '--stdin', data=b'local').strip()
    subtree = git('mktree', data=b'100644 blob ' + blob + b'\tchild\n').strip()
    direct = git('hash-object', '-w', '--stdin', data=b'direct').strip()
    tree = git('mktree', data=b'040000 tree ' + subtree + b'\td\n100644 blob ' + direct + b'\tf\n').strip()
    parent = git('commit-tree', subtree.decode(), '-m', 'parent').strip()
    tip = git('commit-tree', tree.decode(), '-p', parent.decode(), '-m', 'tip').strip()
    data = git('pack-objects', '--stdout', data=tip + b'\n' + tree + b'\n')
    before = objects(repo)
    for _ in range(2):
        code, out, err = repo.call(tool, ['index-pack', '--promisor', '--stdin'], data)
        assert (code, out) == (0, b'pack\t' + data[-len(tip)//2:].hex().encode() + b'\n'), (code, out, err)
        members = []
        for idx in directory.glob('*.idx'):
            assert idx.with_suffix('.promisor').read_bytes() == b''
            git('verify-pack', str(idx))
            members.append({line.split()[1] for line in git('show-index', data=idx.read_bytes()).splitlines()})
        assert len(members) == 2 and {tip, tree} in members and {parent, subtree, blob} in members, members
        assert not list(directory.glob('*.keep')) and objects(repo) == before
    git('fsck', '--full', '--strict')


def partial_tree(repo):
    git = repo.setup
    repo.env['GIT_NO_LAZY_FETCH'] = '1'
    git('config', 'remote.origin.promisor', 'true')
    missing = git('hash-object', '--stdin', data=b'absent').strip()
    blob = git('hash-object', '-w', '--stdin', data=b'present').strip()
    tree = git('mktree', '--missing', data=b'100644 blob ' + blob + b'\tb\n100644 blob ' + missing + b'\tm\n').strip()
    tip = git('commit-tree', tree.decode(), '-m', 'tip').strip()
    return missing, blob, tree, tip


def check_index_partial_links(repo, tool):
    git = repo.setup
    missing, blob, tree, tip = partial_tree(repo)
    data = git('pack-objects', '--stdout', data=tip + b'\n')
    directory = repo.root / '.git/objects/pack'
    for _ in range(2):
        code, out, err = repo.call(tool, ['index-pack', '--stdin', '--promisor'], data)
        assert (code, out) == (0, b'pack\t' + data[-len(tip)//2:].hex().encode() + b'\n'), (code, out, err)
        groups = []
        for idx in directory.glob('*.idx'):
            git('verify-pack', str(idx))
            assert idx.with_suffix('.promisor').read_bytes() == b''
            groups.append({row.split()[1] for row in git('show-index', data=idx.read_bytes()).splitlines()})
        assert len(groups) == 2 and {tip} in groups and {tree, blob} in groups, groups
        assert not list(directory.glob('*.keep'))
        git('prune-packed')
        assert objects(repo) == {tree, tip, blob}
        assert repo.call(repo.git, ['cat-file', '-e', missing.decode()])[0] != 0
        git('fsck', '--full', '--strict')


def check_index_promisor_boundary(repo, tool):
    git = repo.setup
    repo.env['GIT_NO_LAZY_FETCH'] = '1'
    git('config', 'remote.origin.promisor', 'true')
    blob = git('hash-object', '-w', '--stdin', data=b'present').strip()
    tree = git('mktree', data=b'100644 blob ' + blob + b'\tb\n').strip()
    commits = []
    for i in range(4):
        parent = ['-p', commits[-1].decode()] if commits else []
        commits.append(git('commit-tree', tree.decode(), '-m', str(i), *parent).strip())
    base, boundary, local, tip = commits
    stem = '.git/objects/pack/pack'
    digest = git('pack-objects', stem, data=boundary + b'\n').strip().decode()
    marker = repo.write(stem + '-' + digest + '.promisor', b'peer\n')
    pinned = [(p, p.stat().st_ino, p.read_bytes()) for p in (marker, marker.with_suffix('.pack'))]
    git('prune-packed')
    data = git('pack-objects', '--stdout', data=tip + b'\n')
    code, out, err = repo.call(tool, ['index-pack', '--stdin', '--promisor'], data)
    assert (code, out) == (0, b'pack\t' + data[-len(tip)//2:].hex().encode() + b'\n'), (code, out, err)
    groups = []
    for idx in marker.parent.glob('*.idx'):
        git('verify-pack', str(idx))
        assert idx.with_suffix('.promisor').is_file()
        groups.append({row.split()[1] for row in git('show-index', data=idx.read_bytes()).splitlines()})
    assert len(groups) == 3 and {tip} in groups and {boundary} in groups, groups
    assert {local, boundary, tree, blob} in groups and not any(base in group for group in groups)
    assert all((path.stat().st_ino, path.read_bytes()) == (inode, body) for path, inode, body in pinned)
    assert objects(repo) == set(commits) | {tree, blob}
    git('fsck', '--full', '--strict')


def check_pack_best_effort(repo, tool):
    git = repo.setup
    missing, blob, tree, tip = partial_tree(repo)
    flag = '--exclude-promisor-objects-best-effort'
    assert pack_members(repo, tool, flag, '--missing=error', data=tip + b'\n') == sorted([tip, tree, blob])
    code, out, err = repo.call(tool, ['pack-objects', flag, 'out'], tree + b'\n')
    assert code == 0, (code, out, err)
    idx = repo.root / ('out-' + out.strip().decode() + '.idx')
    git('verify-pack', str(idx))
    assert [row.split()[1] for row in git('show-index', data=idx.read_bytes()).splitlines()] == sorted([tree, blob])
    assert missing not in objects(repo)
    for opt in ('--exclude-promisor-objects', '--stdin-packs'):
        code, out, err = repo.call(tool, ['pack-objects', flag, opt, 'invalid'], tip + b'\n')
        assert code == 128 and not out and not list(repo.root.glob('invalid-*')), (code, out, err)


def duplicate_tree(repo, *, local_blob=False):
    git = repo.setup
    repo.env['GIT_NO_LAZY_FETCH'] = '1'
    git('config', 'remote.origin.promisor', 'true')
    blob = git('hash-object', '-w', '--stdin', data=b'duplicate').strip()
    tree = git('mktree', data=b'100644 blob ' + blob + b'\tf\n').strip()
    stem = '.git/objects/pack/pack'
    paths = []
    extra = git('hash-object', '-w', '--stdin', data=b'other').strip() if local_blob else blob
    for ids in ([tree], [tree, extra]):
        digest = git('pack-objects', stem, data=b'\n'.join(ids) + b'\n').strip().decode()
        paths.append(repo.root / f'{stem}-{digest}.pack')
    plain, marked = paths
    marked.with_suffix('.promisor').write_bytes(b'peer\n')
    git('prune-packed')
    os.utime(plain, (1700000600, 1700000600))
    os.utime(marked, (1700000000, 1700000000))
    return plain, marked, tree, blob


def check_tag_promotions(repo, tool, case):
    git = repo.setup
    repo.env['GIT_NO_LAZY_FETCH'] = '1'
    git('config', 'remote.origin.promisor', 'true')
    blob, tree, base, tip = mixed_chain(repo, 2)
    left, right, unrelated = [git('hash-object', '-w', '--stdin', data=bytes([i])).strip() for i in range(3)]
    outer = git('mktree', data=b'040000 tree ' + tree + b'\td\n').strip()

    def tag(name, target):
        git('tag', '-a', name, '-m', name, target.decode())
        return git('rev-parse', name).strip()

    commit_tag = tag('commit-tag', tip)
    nested = tag('nested', commit_tag)
    left_tag, right_tag = tag('left', left), tag('right', right)
    tree_tag, outer_tag = tag('tree-tag', tree), tag('outer', outer)
    mode = case.removeprefix('pack-peel-').removesuffix('-plain')
    plain = case.endswith('-plain')
    primary = repo.root / '.git/objects'
    home = repo.root / 'borrowed' if mode == 'alternate' else primary
    (home / 'pack').mkdir(parents=True, exist_ok=True)
    older, newer = [tree, left, tip, outer], [tree, right]
    if mode == 'split':
        newer.extend([commit_tag, left_tag, outer_tag])
    elif mode == 'together':
        older.extend([commit_tag, left_tag, outer_tag])
    paths = []
    for i, group in enumerate((older, newer, [unrelated])):
        name = git('pack-objects', str(home / 'pack/pack'), '--window=0', data=b'\n'.join(group) + b'\n')
        path = home / 'pack' / f'pack-{name.strip().decode()}.pack'
        os.utime(path, (1500000000 + i,) * 2)
        paths.append(path)
    paths[int(plain)].with_suffix('.promisor').write_bytes(b'peer\n')
    if home != primary:
        repo.write('.git/objects/info/alternates', b'../../borrowed\n')
    for oid in set(older + newer + [unrelated]):
        (primary / oid[:2].decode() / oid[2:].decode()).unlink()
    fixed = mode in ('flat', 'chain')
    if fixed or mode == 'disabled':
        flags = ['--incremental'] if mode == 'chain' else []
        git('multi-pack-index', 'write', '--preferred-pack=' + paths[1].name, *flags)
        if mode == 'disabled':
            git('config', 'core.multiPackIndex', 'false')
    elif mode == 'partial':
        git('multi-pack-index', 'write', '--stdin-packs', data=paths[2].with_suffix('.idx').name.encode() + b'\n')

    def inventory():
        return {p: (p.stat().st_ino, p.read_bytes()) for p in (home / 'pack').rglob('*') if p.is_file()}

    before = inventory()
    flag = '--exclude-promisor-objects-best-effort'
    old_tree, new_tree = ([], [tree, blob]) if not plain else ([tree, blob], [])
    promoted = new_tree if fixed else old_tree

    def check(roots, expected):
        data = b'\n'.join(roots) + b'\n'
        got = pack_members(repo, tool, flag, data=data)
        assert got == sorted(expected), (case, roots, got, expected)

    if mode in ('commit', 'split', 'together', 'alternate', 'flat', 'chain', 'partial', 'disabled', 'named'):
        # The commit is parsed through the tag. Its parents are decided
        # before the tag is emitted and its tree is checked afterwards.
        commits = [tip, base] if plain else [tip]
        trees = new_tree if mode == 'split' else promoted
        expected = [commit_tag, *commits, *trees]
        check([commit_tag], expected)
        check([nested], [nested, *expected])
        check([commit_tag, right], [commit_tag, right, *commits, *new_tree])
        check([right, commit_tag], [commit_tag, right, *commits, *(promoted if mode == 'together' else new_tree)])
        if mode == 'named':
            code, out, err = repo.call(tool, ['pack-objects', flag, 'out'], nested + b'\n')
            assert code == 0, (code, out, err)
            idx = repo.root / ('out-' + out.strip().decode() + '.idx')
            git('verify-pack', str(idx))
            rows = git('show-index', data=idx.read_bytes()).splitlines()
            assert [row.split()[1] for row in rows] == sorted([nested, *expected])
    if mode in ('blob', 'alternate', 'flat', 'partial', 'split'):
        check([left_tag, tree], [left_tag, left, *promoted])
        check([tree, left_tag], [left_tag, left, *promoted])
        check([left_tag, tree, right], [left_tag, left, right, *promoted])
        check([right, tree, left_tag], [left_tag, left, right, *new_tree])
    if mode in ('tree', 'alternate', 'flat', 'split'):
        check([outer_tag], [outer_tag, outer, *promoted] if plain else [outer_tag])
        check([tree_tag, left], [tree_tag, left, *promoted])
    if mode == 'descendant':
        # The subtree is visited before the later blob changes the owner.
        group = [outer, tree, blob] if plain else []
        check([outer_tag, right], [outer_tag, right, *group])
        check([outer_tag, right_tag], [outer_tag, right_tag, right, *group])
        check([outer_tag, right_tag, tree], [outer_tag, right_tag, right, *([outer] if plain else []), tree, blob])
    if mode == 'revisit':
        # A skipped explicit tree can still be reached through a commit.
        both = [left_tag, left, right_tag, right]
        commits = [tip, base] if plain else [tip]
        check([left_tag, tree, right_tag, commit_tag], [*both, commit_tag, *commits, tree, blob])
        check([right_tag, tree, left_tag, commit_tag], [*both, commit_tag, *commits, tree, blob])
        # The commit inclusion callback reads the tip again before the
        # pending tree, even if another tag target was parsed last.
        expected = [commit_tag, right_tag, right, *commits, tree, blob]
        check([tree, commit_tag, right_tag], expected)
        check([commit_tag, tree, right_tag], expected)
    if mode == 'pending':
        both = [left_tag, left, right_tag, right]
        check([left_tag, tree, right_tag], [*both, *old_tree])
        check([right_tag, tree, left_tag], [*both, *new_tree])
        check([left_tag, tree, right_tag, tree], [*both, tree, blob])
        check([left_tag, right_tag, tree_tag], [*both, tree_tag, *new_tree])
        check([right_tag, left_tag, tree_tag], [*both, tree_tag, *old_tree])
    assert before == inventory()
    git('fsck', '--strict', '--full')


def check_promisor_mru(repo, tool, case):
    git = repo.setup
    repo.env['GIT_NO_LAZY_FETCH'] = '1'
    git('config', 'remote.origin.promisor', 'true')
    blob, tree, base, tip = mixed_chain(repo, 2)
    left, right, other = [git('hash-object', '-w', '--stdin', data=bytes([i])).strip() for i in range(3)]
    git('tag', '-a', 'test', '-m', 'test', tree.decode())
    tag = git('rev-parse', 'test').strip()
    outer = git('mktree', data=b'040000 tree ' + tree + b'\td\n').strip()
    directory = repo.root / '.git/objects/pack'
    mode = case.removeprefix('pack-mru-')
    # Only the older pack has the promoting object. Both have the same
    # subtree and base commit, whose effective owner controls traversal.
    packs = []
    older = [tree, left, base, tip, tag, outer]
    if mode.startswith('lookup'):
        # More than sixteen members for a single request exercises direct
        # index lookup instead of scanning the root candidates by row.
        older.extend(git('hash-object', '-w', '--stdin', data=bytes([i])).strip() for i in range(3, 15))
    for i, group in enumerate((older, [tree, right, base], [other])):
        name = git('pack-objects', '.git/objects/pack/pack', '--window=0', data=b'\n'.join(group) + b'\n')
        path = directory / f'pack-{name.strip().decode()}.pack'
        os.utime(path, (1500000000 + i,) * 2)
        packs.append(path)
    git('prune-packed')
    newer = mode.endswith('-plain') or mode == 'plain'
    packs[int(newer)].with_suffix('.promisor').write_bytes(b'peer\n')
    if mode in ('flat', 'chain', 'disabled', 'partial', 'covered'):
        if mode in ('partial', 'covered'):
            # An unrelated MIDX does not suppress promotions. An indexed
            # tree stays fixed even when an unindexed root promotes its copy.
            owner = packs[2 if mode == 'partial' else 1]
            git('multi-pack-index', 'write', '--stdin-packs', data=owner.with_suffix('.idx').name.encode() + b'\n')
        else:
            flags = ['--incremental'] if mode == 'chain' else []
            git('multi-pack-index', 'write', '--preferred-pack=' + packs[1].name, *flags)
        if mode == 'disabled':
            git('config', 'core.multiPackIndex', 'false')
    before = {p: (p.stat().st_ino, p.read_bytes()) for p in directory.rglob('*') if p.is_file()}
    flag = '--exclude-promisor-objects-best-effort'

    def check(roots, expected):
        data = b'\n'.join(roots) + b'\n'
        got = pack_members(repo, tool, flag, data=data)
        assert got == sorted(expected), (mode, roots, got, expected)

    # No state may leak between invocations; the duplicate alone still
    # uses the newer pack even after a previous command promoted the older.
    check([tree], [] if newer else [tree, blob])
    if mode.startswith(('commit', 'lookup')):
        check([tip], [tip, base, tree, blob] if newer else [tip])
    elif mode.startswith('named'):
        code, out, err = repo.call(tool, ['pack-objects', flag, 'out'], tip + b'\n')
        assert code == 0, (code, out, err)
        idx = repo.root / ('out-' + out.strip().decode() + '.idx')
        git('verify-pack', str(idx))
        rows = git('show-index', data=idx.read_bytes()).splitlines()
        assert [row.split()[1] for row in rows] == (sorted([tip, base, tree, blob]) if newer else [tip])
    elif mode.startswith('tag'):
        check([tag], [tag, tree, blob] if newer else [tag])
    elif mode.startswith('subtree'):
        check([outer], [outer, tree, blob] if newer else [])
    elif mode == 'last':
        check([left, right, tree], [left, right, tree, blob])
        check([right, left, tree], [left, right])
    elif mode == 'repeat':
        check([left, right, left, tree], [left, right, tree, blob])
        check([left, tree, right, tree], [left, right, tree, blob])
        check([right, tree, left, tree], [left, right, tree, blob])
        check([right, left, right, tree], [left, right])
    elif mode == 'pending':
        check([left, tree, right], [left, right])
        check([right, tree, left], [left, right, tree, blob])
    elif mode == 'unrelated':
        check([other, left, tree], [other, left])
        check([left, tree, other], [other, left])
    else:
        expected = [left, tree, blob] if newer or mode in ('flat', 'chain', 'covered') else [left]
        check([left, tree], expected)
        check([tree, left], expected)
    check([tree], [] if newer else [tree, blob])
    assert before == {p: (p.stat().st_ino, p.read_bytes()) for p in directory.rglob('*') if p.is_file()}
    git('fsck', '--strict', '--full')


def check_alternate_mru(repo, tool, case):
    git = repo.setup
    repo.env['GIT_NO_LAZY_FETCH'] = '1'
    git('config', 'remote.origin.promisor', 'true')
    blob, tree, base, tip = mixed_chain(repo, 2)
    left, right, other = [git('hash-object', '-w', '--stdin', data=bytes([i])).strip() for i in range(3)]
    primary = repo.root / '.git/objects'
    near, far = repo.root / 'near', repo.root / 'far'
    for directory in (near, far):
        (directory / 'pack').mkdir(parents=True)
    mode = case.removeprefix('pack-borrowed-')
    donors = []

    def donor(directory, ids, marked=False):
        name = git('pack-objects', str(directory / 'pack/pack'), '--window=0', data=b'\n'.join(ids) + b'\n')
        path = directory / 'pack' / f'pack-{name.strip().decode()}.pack'
        os.utime(path, (1500000000 + len(donors),) * 2)
        if marked:
            path.with_suffix('.promisor').write_bytes(b'peer\n')
        donors.append(path)
        return path

    # One alternate owns the duplicated tree. A second store may intercept
    # either the promoting root or the tree, independently of marker status.
    plain = mode.endswith('-plain')
    older = [tree, left, tip]
    if mode.startswith('lookup'):
        older.extend(git('hash-object', '-w', '--stdin', data=bytes([i])).strip() for i in range(3, 17))
    donor(far, older, not plain)
    preferred = donor(far, [tree, right], plain)
    unrelated = donor(far, [other])
    if mode.startswith(('local-', 'near-')):
        home = primary if mode.startswith('local-') else near
        donor(home, [tree if 'tree' in mode else left, blob], 'marked' in mode)
    if mode == 'interleaved':
        second = git('mktree', data=b'100644 blob ' + blob + b'\tsecond\n').strip()
        donor(near, [other, second], True)
        donor(near, [second, blob])
        (primary / second[:2].decode() / second[2:].decode()).unlink()
    for oid in (tree, left, right, other, tip):
        path = Path(oid[:2].decode()) / oid[2:].decode()
        if (mode == 'loose-tree' and oid == tree) or (mode == 'loose-hit' and oid == left):
            continue
        if mode in ('loose-near', 'loose-same') and oid == left:
            target = near if mode == 'loose-near' else far
            (target / path.parent).mkdir(exist_ok=True)
            (primary / path).rename(target / path)
        else:
            (primary / path).unlink()
    if mode == 'nested':
        repo.write('.git/objects/info/alternates', b'../../near\n')
        repo.write('near/info/alternates', b'../far\n')
    else:
        repo.write('.git/objects/info/alternates', b'../../near\n../../far\n')
    if mode in ('midx', 'chain', 'disabled'):
        flags = ['--incremental'] if mode == 'chain' else []
        git('multi-pack-index', '--object-dir=far', 'write', '--preferred-pack=' + preferred.name, *flags)
        if mode == 'disabled':
            git('config', 'core.multiPackIndex', 'false')
    elif mode == 'partial':
        git('multi-pack-index', '--object-dir=far', 'write', '--stdin-packs',
            data=unrelated.with_suffix('.idx').name.encode() + b'\n')
    elif mode == 'near-midx':
        git('multi-pack-index', '--object-dir=near', 'write')

    def inventory():
        return {p: (p.stat().st_ino, p.read_bytes()) for root in (primary, near, far)
                for p in root.rglob('*') if p.is_file()}

    before = inventory()

    def check(roots, expected):
        got = pack_members(repo, tool, '--exclude-promisor-objects-best-effort', data=b'\n'.join(roots) + b'\n')
        assert got == sorted(expected), (mode, roots, got, expected)

    shadow = mode.startswith(('local-', 'near-'))
    fixed = mode in ('midx', 'chain')
    initial = [tree, blob] if not plain else []
    hit = initial if shadow or fixed else ([tree, blob] if plain else [])
    check([tree], initial)
    check([left, tree], [left, *hit])
    check([tree, left], [left, *hit])
    if mode == 'interleaved':
        check([second, tree], [tree, second, blob])
        check([left, other, tree, second], [left, other])
        check([left, other, tree, second, right, tree], [left, other, right, tree, blob])
    elif plain:
        check([tip], [tip, base, tree, blob])
    elif fixed or mode in ('local-tree', 'near-tree'):
        check([tip], [tip, tree, blob])
    else:
        check([tip], [tip])
    check([tree], initial)
    assert inventory() == before
    git('fsck', '--full', '--strict')


def check_pack_promisor_order(repo, tool):
    plain, marked, tree, blob = duplicate_tree(repo)
    flag = '--exclude-promisor-objects-best-effort'
    assert pack_members(repo, tool, flag, data=tree + b'\n') == sorted([tree, blob])
    os.utime(marked, (1700001200, 1700001200))
    assert pack_members(repo, tool, flag, data=tree + b'\n') == []
    assert marked.with_suffix('.promisor').read_bytes() == b'peer\n'
    repo.setup('fsck', '--full', '--strict')


def check_index_promisor_owner(repo, tool):
    git = repo.setup
    plain, marked, tree, blob = duplicate_tree(repo, local_blob=True)
    os.utime(marked, (1700001200, 1700001200))
    git('multi-pack-index', 'write', '--preferred-pack=' + plain.name)
    tip = git('commit-tree', tree.decode(), '-m', 'tip').strip()
    data = git('pack-objects', '--stdout', data=tip + b'\n')
    saved = {p: (p.stat().st_ino, p.read_bytes()) for p in plain.parent.iterdir()}
    code, out, err = repo.call(tool, ['index-pack', '--stdin', '--promisor'], data)
    assert (code, out) == (0, b'pack\t' + data[-len(tip)//2:].hex().encode() + b'\n'), (code, out, err)
    groups = []
    for idx in set(plain.parent.glob('*.idx')) - saved.keys():
        assert idx.with_suffix('.promisor').read_bytes() == b''
        git('verify-pack', str(idx))
        groups.append({row.split()[1] for row in git('show-index', data=idx.read_bytes()).splitlines()})
    assert len(groups) == 2 and {tip} in groups and {tree, blob} in groups, groups
    assert not plain.with_suffix('.promisor').exists() and not list(plain.parent.glob('*.keep'))
    assert all((p.stat().st_ino, p.read_bytes()) == stamp for p, stamp in saved.items())
    git('prune-packed')
    assert git('cat-file', 'blob', tip.decode() + ':f') == b'duplicate'
    git('multi-pack-index', 'verify')
    git('fsck', '--full', '--strict')


def check_pack_promisor_midx(repo, tool):
    plain, marked, tree, blob = duplicate_tree(repo)
    flag = '--exclude-promisor-objects-best-effort'
    git = repo.setup
    git('multi-pack-index', 'write', '--preferred-pack=' + marked.name)
    assert pack_members(repo, tool, flag, data=tree + b'\n') == []
    git('config', 'core.multiPackIndex', 'false')
    assert pack_members(repo, tool, flag, data=tree + b'\n') == sorted([tree, blob])
    git('config', 'core.multiPackIndex', 'true')
    (plain.parent / 'multi-pack-index').unlink()
    os.utime(marked, (1700001200, 1700001200))
    git('multi-pack-index', 'write', '--preferred-pack=' + plain.name)
    assert pack_members(repo, tool, flag, data=tree + b'\n') == sorted([tree, blob])
    git('multi-pack-index', 'verify')
    git('fsck', '--full', '--strict')


def check_pack_promisor_chain(repo, tool):
    plain, marked, tree, blob = duplicate_tree(repo)
    os.utime(marked, (1700001200, 1700001200))
    directory = plain.parent / 'multi-pack-index.d'
    for count, path in enumerate((plain, marked), 1):
        repo.setup('multi-pack-index', 'write', '--incremental', '--stdin-packs',
                   data=path.with_suffix('.idx').name.encode() + b'\n')
        repo.setup('multi-pack-index', 'verify')
        assert len(list(directory.glob('*.midx'))) == count
        before = {p: p.read_bytes() for p in directory.iterdir()}
        # The base owns the tree even when the newer marked copy is indexed.
        ids = pack_members(repo, tool, '--exclude-promisor-objects-best-effort', data=tree + b'\n')
        assert ids == sorted([tree, blob])
        assert before == {p: p.read_bytes() for p in directory.iterdir()}
    repo.setup('fsck', '--full', '--strict')


def pack_alias(pack, prefix='pack-copy-'):
    alias = pack.with_name(pack.name.replace('pack-', prefix, 1))
    for ext in ('.idx', '.pack'):
        shutil.copyfile(pack.with_suffix(ext), alias.with_suffix(ext))
    return alias


def check_geometric_alias(repo, tool, case):
    git = repo.setup
    directory = repo.root / '.git/objects/pack'
    layers = directory / 'multi-pack-index.d'
    chain = layers / 'multi-pack-index-chain'
    flat = case.startswith('geo-flat-')
    base = case.startswith('geo-base-')
    reverse = case == 'geo-base-reverse'
    keep = case.endswith('-keep')
    bitmap = case != 'geo-tip-plain' and case != 'geo-flat-keep'
    flags = ['--bitmap'] if bitmap else []
    write = ['multi-pack-index', 'write', '--incremental', *flags]
    ids = set()
    for name in 'ABC':
        oid = git('hash-object', '-w', '--stdin', data=name.encode())
        ids.add(oid.strip())
        git('update-ref', 'refs/tags/' + name, oid.strip().decode())
        digest = git('pack-objects', '.git/objects/pack/pack', data=oid).strip().decode()
        if name == 'A':
            original = directory / f'pack-{digest}.pack'
            if reverse:
                for ext in ('.pack', '.idx'):
                    original.with_suffix(ext).rename(directory / f'loose-{digest}{ext}')
                original = directory / f'loose-{digest}.pack'
            if base:
                git(*write)
    git('prune-packed')
    if reverse:
        alias = original.with_name(original.name.replace('loose-', 'pack-'))
        for ext in ('.pack', '.idx'):
            shutil.copyfile(original.with_suffix(ext), alias.with_suffix(ext))
    else:
        alias = pack_alias(original, 'loose-')
    if keep:
        alias.with_suffix('.keep').write_bytes(b'peer\n')
    if not flat:
        git(*write)
        assert len(chain.read_bytes().splitlines()) == 1 + int(base)
    survivors = ({original} if base else set()) | ({alias} if keep else set())
    protected = survivors | {p.with_suffix('.idx') for p in survivors}
    if keep:
        protected.add(alias.with_suffix('.keep'))
    saved = {p: (p.stat().st_ino, p.read_bytes()) for p in protected}
    old = set(directory.glob('*.pack'))
    assert len(old) == 4
    mode = '--write-midx' if flat else '--write-midx=incremental'
    candidate(repo, tool, '-c', 'repack.midxNewLayerThreshold=2', 'repack', '-dn', '--geometric=2', mode,
              *(['--write-bitmap-index'] if bitmap else []))
    packs = set(directory.glob('*.pack'))
    assert old & packs == survivors, packs
    assert all((p.stat().st_ino, p.read_bytes()) == state for p, state in saved.items())
    output, = packs - old
    if not keep:
        rows = git('show-index', data=output.with_suffix('.idx').read_bytes()).splitlines()
        assert {row.split()[1] for row in rows} == ids
    if flat:
        index = directory / 'multi-pack-index'
    else:
        tip, = chain.read_text().splitlines()
        index = layers / f'multi-pack-index-{tip}.midx'
    data = index.read_bytes()
    assert int.from_bytes(data[8:12], 'big') == len(packs)
    for p in packs:
        assert p.with_suffix('.idx').name.encode() + b'\0' in data
    if bitmap:
        checksum = data[-hashlib.new(repo.algo).digest_size:]
        sidecar = index.parent / f'multi-pack-index-{checksum.hex()}.bitmap'
        assert sidecar.read_bytes()[12:12+len(checksum)] == checksum
    if base:
        # The absorbed prefix remains preferred over its byte-identical copy.
        row = sorted(ids).index(git('rev-parse', 'refs/tags/A').strip())
        start = int.from_bytes(data[data.index(b'OOFF')+4:][:8], 'big') + row * 8
        assert int.from_bytes(data[start:start+4], 'big') == sorted(packs).index(original)
    assert objects(repo) == ids
    git('multi-pack-index', 'verify')
    git('fsck', '--strict', '--full')


def check_midx_alias_batch(repo, tool, case):
    git = repo.setup
    ids = [git('hash-object', '-w', '--stdin', data=body).strip() for body in (b'A', b'B', b'C')]
    stem = '.git/objects/pack/pack'
    packs = []
    for oid in ids:
        digest = git('pack-objects', stem, data=oid + b'\n').strip().decode()
        packs.append(repo.root / f'{stem}-{digest}.pack')
    original = packs[0]
    git('prune-packed')
    keep = original.with_suffix('.keep')
    keep.write_bytes(b'peer\n')
    late = case == 'midx-alias-late'
    if not late:
        pack_alias(original)
    git('multi-pack-index', 'write', '--preferred-pack=' + original.name)
    if late:
        pack_alias(original)
    before = {p: (p.stat().st_ino, p.read_bytes()) for p in original.parent.glob('pack-*')}
    include = case == 'midx-alias-include'
    limit = '0' if case == 'midx-alias-full' else '100000'
    candidate(repo, tool, '-c', 'repack.packKeptObjects=' + str(include).lower(),
              'multi-pack-index', 'repack', '--batch-size=' + limit)
    added, = set(original.parent.glob('*.idx')) - before.keys()
    rows = git('show-index', data=added.read_bytes()).splitlines()
    assert [row.split()[1] for row in rows] == sorted(ids if include else ids[1:]), rows
    assert keep.read_bytes() == b'peer\n' and set(original.parent.glob('*.keep')) == {keep}
    assert all((p.stat().st_ino, p.read_bytes()) == stamp for p, stamp in before.items())
    assert objects(repo) == set(ids)
    git('verify-pack', str(added))
    git('multi-pack-index', 'verify')
    git('fsck', '--full', '--strict')


def check_midx_alias_retire(repo, tool, indexed):
    git = repo.setup
    oid = git('hash-object', '-w', '--stdin', data=b'blob')
    git('update-ref', 'refs/tags/keep', oid.strip().decode())
    stem = '.git/objects/pack/pack'
    digest = git('pack-objects', stem, data=oid).strip().decode()
    original = repo.root / f'{stem}-{digest}.pack'
    keep = original.with_suffix('.keep')
    keep.write_bytes(b'peer\n')
    git('prune-packed')
    if not indexed:
        git('multi-pack-index', 'write')
    alias = pack_alias(original, 'loose-')
    if indexed:
        git('multi-pack-index', 'write', '--preferred-pack=' + original.name)
    midx = original.parent / 'multi-pack-index'
    prior = midx.read_bytes()
    git('commit', '--allow-empty', '-qm', 'tip')
    before = objects(repo)
    candidate(repo, tool, 'repack', '-adn')
    assert not alias.exists() and not alias.with_suffix('.idx').exists()
    assert original.exists() and keep.read_bytes() == b'peer\n'
    if indexed:
        # The alias has no selected rows but is still named by the MIDX.
        assert not midx.exists()
    else:
        assert midx.read_bytes() == prior
        git('multi-pack-index', 'verify')
    assert objects(repo) == before
    git('fsck', '--full', '--strict')


def check_midx_alias_update(repo, tool):
    git = repo.setup
    oid = git('hash-object', '-w', '--stdin', data=b'blob')
    stem = '.git/objects/pack/pack'
    digest = git('pack-objects', stem, data=oid).strip().decode()
    original = repo.root / f'{stem}-{digest}.pack'
    git('prune-packed')
    git('multi-pack-index', 'write')
    alias = pack_alias(original)
    os.utime(original, (1700001800, 1700001800))
    os.utime(alias, (1700000000, 1700000000))
    candidate(repo, tool, 'multi-pack-index', 'write')
    git('multi-pack-index', 'verify')
    # Ask the oracle which path the updated row references.
    git('multi-pack-index', 'expire')
    assert not original.exists() and alias.exists()
    assert git('cat-file', 'blob', oid.strip().decode()) == b'blob'
    git('multi-pack-index', 'verify')
    git('fsck', '--full', '--strict')


def check_pack_promisor_alias(repo, tool):
    plain, marked, tree, blob = duplicate_tree(repo)
    alias = plain.with_name(plain.name.replace('pack-', 'pack-other-', 1))
    for ext in ('.idx', '.pack'):
        shutil.copyfile(plain.with_suffix(ext), alias.with_suffix(ext))
    alias.with_suffix('.promisor').touch()
    for selected, want in ((plain, sorted([tree, blob])), (alias, [])):
        (plain.parent / 'multi-pack-index').unlink(missing_ok=True)
        repo.setup('multi-pack-index', 'write', '--preferred-pack=' + selected.name)
        assert pack_members(repo, tool, '--exclude-promisor-objects-best-effort', data=tree + b'\n') == want
        repo.setup('multi-pack-index', 'verify')
    assert marked.with_suffix('.promisor').read_bytes() == b'peer\n'
    repo.setup('fsck', '--full', '--strict')


def check_pack_promisor_alternate(repo, tool):
    plain, marked, tree, blob = duplicate_tree(repo)
    other = repo.root / 'borrowed'
    (other / 'pack').mkdir(parents=True)
    for ext in ('.idx', '.pack', '.promisor'):
        path = marked.with_suffix(ext)
        path.rename(other / 'pack' / path.name)
    repo.write('.git/objects/info/alternates', b'../../borrowed\n')
    repo.setup('multi-pack-index', '--object-dir=borrowed', 'write')
    assert pack_members(repo, tool, '--exclude-promisor-objects-best-effort', data=tree + b'\n') == sorted([tree, blob])
    assert plain.exists() and not plain.with_suffix('.promisor').exists()
    repo.setup('fsck', '--full', '--strict')


def check_pack_promisor_boundaries(repo, tool):
    git = repo.setup
    repo.env['GIT_NO_LAZY_FETCH'] = '1'
    blob = git('hash-object', '-w', '--stdin', data=b'content').strip()
    subtree = git('mktree', data=b'100644 blob ' + blob + b'\tf\n').strip()
    tree = git('mktree', data=b'040000 tree ' + subtree + b'\td\n100644 blob ' + blob + b'\tf\n').strip()
    base = git('commit-tree', tree.decode(), '-m', 'base').strip()
    parent = git('commit-tree', tree.decode(), '-p', base.decode(), '-m', 'parent').strip()
    tip = git('commit-tree', tree.decode(), '-p', parent.decode(), '-m', 'tip').strip()
    git('update-ref', 'refs/heads/main', tip.decode())
    stem = '.git/objects/pack/pack'
    digest = git('pack-objects', stem, data=b'\n'.join([blob, subtree, parent]) + b'\n').strip().decode()
    marker = repo.write(stem + '-' + digest + '.promisor', b'peer\n')
    git('prune-packed')
    flag = '--exclude-promisor-objects-best-effort'
    for configured in (False, True):
        if configured:
            git('config', 'remote.origin.promisor', 'true')
        assert pack_members(repo, tool, flag, data=subtree + b'\n') == []
        assert pack_members(repo, tool, flag, data=blob + b'\n') == [blob]
        assert pack_members(repo, tool, flag, '--all') == sorted([tip, parent, tree, blob])
    disabled = '--no-exclude-promisor-objects-best-effort'
    assert pack_members(repo, tool, flag, disabled, '--all') == sorted([tip, parent, base, tree, subtree, blob])
    assert pack_members(repo, tool, '--exclude-promisor-objects', '--no-exclude-promisor-objects',
                        disabled, flag, '--all') == sorted([tip, parent, tree, blob])
    assert marker.read_bytes() == b'peer\n'
    git('fsck', '--full', '--strict')


def check_index_tag_validation(repo, tool):
    git = repo.setup
    directory = repo.root / '.git/objects'

    def loose(oid):
        return directory / oid[:2].decode() / oid[2:].decode()

    target = git('hash-object', '-w', '--stdin', data=b'correct').strip()
    donor = loose(target)
    saved = donor.stat().st_ino, donor.read_bytes()
    args = ['index-pack', '--stdin', '--promisor=original']
    for kind in (b'commit', b'blob'):
        body = (b'object ' + target + b'\ntype ' + kind + b'\ntag test\n'
                b'tagger A <a@example.org> 1700000000 +0000\n\nmsg\n')
        tag = git('hash-object', '-w', '-t', 'tag', '--literally', '--stdin', data=body).strip()
        data = git('pack-objects', '--stdout', data=tag + b'\n' + target + b'\n')
        loose(tag).unlink()
        # First the tag names the wrong type. Then the type matches, but the
        # local bytes no longer match the incoming copy at the same name.
        if kind == b'blob':
            donor.rename(repo.root / 'saved')
            loose(git('hash-object', '-w', '--stdin', data=b'incorrect').strip()).rename(donor)
        image = donor.stat().st_ino, donor.read_bytes()
        code, out, err = repo.call(tool, args, data)
        assert code == 128 and not out, (code, out, err)
        assert (donor.stat().st_ino, donor.read_bytes()) == image
        assert not list((directory / 'pack').glob('pack-*'))
        if tool != repo.git:
            assert not list((directory / 'pack').iterdir())
    (repo.root / 'saved').replace(donor)
    assert (donor.stat().st_ino, donor.read_bytes()) == saved
    check_duplicate_receipts(repo, tool, 'index-tag-validation', data, [tag, target], [tag, target], {target})


def check_index_tag_copy(repo, tool, case):
    git = repo.setup
    directory = repo.root / '.git/objects/pack'
    repo.env['GIT_NO_LAZY_FETCH'] = '1'
    git('config', 'remote.origin.promisor', 'true')
    blob = git('hash-object', '-w', '--stdin', data=b'tagged content').strip()
    entries = [blob]
    if case == 'index-tag-return-empty':
        entries.append(git('mktree').strip())
    if case in ('index-tag-commit', 'index-tag-tree', 'index-tag-shared',
                'index-tag-return-commit', 'index-tag-return-tree',
                'index-tag-return-fresh-commit', 'index-tag-return-fresh-tree'):
        other = git('hash-object', '-w', '--stdin', data=b'untagged').strip()
        tree = git('mktree', data=b'100644 blob ' + blob + b'\ta\n100644 blob ' + other + b'\tb\n').strip()
        entries.extend([other, tree])
        if not case.endswith('-tree'):
            entries.append(git('commit-tree', tree.decode(), '-m', 'tagged').strip())

    def annotate(name, target):
        git('tag', '-a', name, '-m', name, target.decode())
        oid = git('rev-parse', 'refs/tags/' + name).strip()
        git('update-ref', '-d', 'refs/tags/' + name, oid.decode())
        entries.append(oid)
        return oid

    if case.startswith('index-tag-return-'):
        check_tag_return(repo, tool, case, entries, annotate)
        return
    target = entries[-1]
    inner = annotate('inner', target)
    protected = {target}
    if case in ('index-tag-chain', 'index-tag-tree', 'index-tag-external'):
        annotate('outer', inner)
        protected.add(inner)
        if case == 'index-tag-tree':
            # The inner tag is explicit, but the now-marked tree stops the walk.
            protected.remove(target)
    if case == 'index-tag-shared':
        # The same blob is both a tree entry and the target of two tags.
        annotate('one', blob)
        annotate('two', blob)
        protected.add(blob)
    incoming = entries.copy()
    if case == 'index-tag-external':
        incoming.remove(blob)
    data = git('pack-objects', '--stdout', '--window=0', data=b'\n'.join(reversed(incoming)) + b'\n')
    if case == 'index-tag-fresh':
        name = blob.decode()
        (directory.parent / name[:2] / name[2:]).unlink()
        protected.clear()
    if case in ('index-tag-marked', 'index-tag-packed'):
        # Use a distinct source pack so the incoming name cannot be adopted.
        peer = git('hash-object', '-w', '--stdin', data=b'peer').strip()
        entries.append(peer)
        source = git('pack-objects', '.git/objects/pack/pack', data=blob + b'\n' + peer + b'\n').strip().decode()
        pack = directory / f'pack-{source}.pack'
        os.utime(pack, (1500000000, 1500000000))
        pack.with_suffix('.keep').write_bytes(b'peer pin\n')
        if case == 'index-tag-marked':
            pack.with_suffix('.promisor').write_bytes(b'peer promise\n')
            protected.clear()
        git('prune-packed')

    check_duplicate_receipts(repo, tool, case, data, entries, incoming, protected)


def check_tag_return_types(repo, tool, case):
    git = repo.setup
    directory = repo.root / '.git/objects'
    packs = directory / 'pack'
    target = git('hash-object', '-w', '--stdin', data=b'tagged').strip()

    def tag(oid, kind, label):
        body = (b'object ' + oid + b'\ntype ' + kind + b'\ntag ' + label +
                b'\ntagger A <a@example.org> 1700000000 +0000\n\nmsg\n')
        return git('hash-object', '--literally', '-t', 'tag', '-w', '--stdin', data=body).strip()

    wrong = b'tree' if case.endswith('-tree-type') else b'commit'
    inner = tag(target, wrong, b'inner')
    outer = tag(inner, b'tag', b'outer')
    incoming = [target, outer]
    if case.endswith('-conflict'):
        # The same target has two different declarations on the local side.
        valid = tag(target, b'blob', b'valid')
        incoming.append(tag(valid, b'tag', b'other'))
    if case.endswith('-selected'):
        # Already queued by a direct edge: deduplication must not skip validation.
        incoming.append(tag(target, b'blob', b'direct'))
    data = git('pack-objects', '--stdout', data=b'\n'.join(incoming) + b'\n')
    digest = data[-hashlib.new(repo.algo).digest_size:].hex()
    donor = directory / inner[:2].decode() / inner[2:].decode()
    saved = donor.stat().st_ino, donor.read_bytes()
    code, out, err = repo.call(tool, ['index-pack', '--stdin', '--promisor'], data)
    assert code == 128, (case, code, out, err)
    assert (donor.stat().st_ino, donor.read_bytes()) == saved
    if tool == repo.git:
        # Git invokes the dependency walk after reporting its primary pack.
        assert out == b'pack\t' + digest.encode() + b'\n'
        assert (packs / f'pack-{digest}.pack').read_bytes() == data
        assert (packs / f'pack-{digest}.promisor').read_bytes() == b''
    else:
        assert not out and not list(packs.iterdir()), (out, err)


def check_tag_return(repo, tool, case, entries, annotate):
    # The outer tag and terminal target arrive together, but the intervening
    # tag is only available in the receiver's object store.
    git = repo.setup
    directory = repo.root / '.git/objects/pack'
    target = entries[-1]
    protected = set() if case.endswith('-tree') else {target}
    if case.endswith('-nested'):
        target = annotate('again', target)
        protected.add(target)
    inner = annotate('inner', target)
    local = {inner}
    annotate('outer', inner)
    if case.endswith('-shared'):
        second = annotate('second', target)
        local.add(second)
        annotate('other', second)
    elif case.endswith('-direct'):
        annotate('direct', target)
    elif case.endswith('-deep'):
        # More than one intervening tag, with the same endpoint.
        local.add(annotate('middle', inner))
        annotate('deep', entries[-1])
    protected.update(local)
    incoming = [oid for oid in entries if oid not in local]
    data = git('pack-objects', '--stdout', '--window=0', data=b'\n'.join(reversed(incoming)) + b'\n')
    if case.endswith('-empty') or case.startswith('index-tag-return-fresh-'):
        name = target.decode()
        (directory.parent / name[:2] / name[2:]).unlink()
    if case.endswith(('-packed', '-marked')):
        peer = git('hash-object', '-w', '--stdin', data=b'unrelated').strip()
        entries.append(peer)
        source = git('pack-objects', '.git/objects/pack/pack', data=inner + b'\n' + peer + b'\n').strip().decode()
        pack = directory / f'pack-{source}.pack'
        os.utime(pack, (1500000000, 1500000000))
        if case.endswith('-marked'):
            pack.with_suffix('.promisor').write_bytes(b'peer\n')
            protected.clear()
        git('prune-packed')
    check_duplicate_receipts(repo, tool, case, data, entries, incoming, protected)


def check_index_promisor_tag(repo, tool):
    git = repo.setup
    git('config', 'remote.origin.promisor', 'true')
    repo.env['GIT_NO_LAZY_FETCH'] = '1'
    blob = git('hash-object', '-w', '--stdin', data=b'tag target').strip()
    git('tag', '-a', 'tip', '-m', 'tag', blob.decode())
    tag = git('rev-parse', 'refs/tags/tip').strip()
    data = git('pack-objects', '--stdout', data=tag + b'\n')
    assert data[:12] == b'PACK' + (2).to_bytes(4, 'big') + (1).to_bytes(4, 'big')
    args = ['index-pack', '--stdin', '--fix-thin', '--keep=transfer', '--promisor=', '--pack_header=2,1']
    code, out, err = repo.call(tool, args, data[12:])
    digest = data[-len(tag)//2:].hex()
    assert (code, out) == (0, b'keep\t' + digest.encode() + b'\n'), (code, out, err)
    directory = repo.root / '.git/objects/pack'
    keep, = directory.glob('*.keep')
    assert keep.name == f'pack-{digest}.keep' and keep.read_bytes() == b'transfer\n'
    groups = []
    for idx in directory.glob('*.idx'):
        assert idx.with_suffix('.promisor').read_bytes() == b''
        groups.append([row.split()[1] for row in git('show-index', data=idx.read_bytes()).splitlines()])
    assert sorted(groups) == sorted([[tag], [blob]])
    git('prune-packed')
    assert git('cat-file', 'blob', 'tip') == b'tag target'
    git('fsck', '--full', '--strict')


def check_index_promisor_errors(repo, tool):
    git = repo.setup
    directory = repo.root / '.git/objects/pack'
    blob = git('hash-object', '-w', '--stdin', data=b'local')
    data = git('pack-objects', '--stdout', data=blob)
    args = ['index-pack', '--promisor', '--stdin']
    for extra, pack in [(['named.pack'], data), ([], data[:-1]), ([], data[:-1] + bytes([data[-1] ^ 1]))]:
        code, out, err = repo.call(tool, args + extra, pack)
        assert code == 128 and not out, (code, out, err)
        assert not (repo.root / 'named.pack').exists() and not list(directory.glob('pack-*'))
    git('fsck', '--full', '--strict')


def check_promisor_overlap(repo, tool):
    git = repo.setup
    root = repo.root / '.git/objects'
    ids = [git('hash-object', '-w', '--stdin', data=x).strip() for x in (b'A', b'B', b'C')]
    oid = ids[0].decode()
    loose = root / oid[:2] / oid[2:]
    data = loose.read_bytes()
    for group in (ids[:2], ids):
        digest = git('pack-objects', '.git/objects/pack/pack', data=b'\n'.join(group) + b'\n').strip().decode()
        (root / 'pack' / f'pack-{digest}.promisor').touch()
    git('prune-packed')
    loose.parent.mkdir(exist_ok=True)
    loose.write_bytes(data)
    git('config', 'remote.origin.promisor', 'true')
    candidate(repo, tool, 'repack', '--geometric=2', '-d')
    packs = list((root / 'pack').glob('*.idx'))
    assert len(packs) == 2 and len(list((root / 'pack').glob('*.promisor'))) == 1
    for idx in packs:
        git('verify-pack', str(idx))
        rows = git('show-index', data=idx.read_bytes()).splitlines()
        assert [row.split()[1] for row in rows] == (sorted(ids) if idx.with_suffix('.promisor').exists() else ids[:1])
    git('fsck', '--full', '--strict')


def check_promisor_members(repo, tool):
    git = repo.setup
    directory = repo.root / '.git/objects/pack'
    missing = git('hash-object', '--stdin', data=b'absent').strip()
    trees = [git('mktree', '--missing', data=b'100644 blob ' + missing + b'\t' + name + b'\n').strip()
             for name in (b'one', b'two', b'three', b'four')]
    for group in (trees[:2], trees[1:3], trees[3:]):
        digest = git('pack-objects', '.git/objects/pack/pack', data=b'\n'.join(group) + b'\n').strip().decode()
        marker = directory / f'pack-{digest}.promisor'
        marker.write_bytes(group[0] + b'\n')
    keep = marker.with_suffix('.keep')
    keep.write_bytes(b'peer')
    git('prune-packed')
    git('config', 'remote.origin.promisor', 'true')
    repo.env['GIT_NO_LAZY_FETCH'] = '1'
    pinned = {p: (p.stat().st_ino, p.read_bytes()) for p in (marker, keep, marker.with_suffix('.pack'))}
    candidate(repo, tool, 'gc', '--quiet')
    assert all((p.stat().st_ino, p.read_bytes()) == stamp for p, stamp in pinned.items())
    merged, = set(directory.glob('*.promisor')) - {marker}
    assert merged.read_bytes() == b''
    rows = git('show-index', data=merged.with_suffix('.idx').read_bytes()).splitlines()
    assert [row.split()[1] for row in rows] == sorted(trees[:3])
    assert objects(repo) == set(trees)
    git('fsck', '--full', '--strict')


def check_promisor_limit(repo, tool, case):
    git = repo.setup
    mode = case.removeprefix('promisor-limit-')
    directory = repo.root / '.git/objects/pack'
    repo.env['GIT_NO_LAZY_FETCH'] = '1'
    git('config', 'remote.origin.promisor', 'true')
    missing = git('hash-object', '--stdin', data=b'absent').strip()
    ordinary, promised = set(), set()
    pinned = {}

    def blob(data):
        return git('hash-object', '-w', '--stdin', data=data).strip()

    def group(ids, marked):
        digest = git('pack-objects', '.git/objects/pack/pack', data=b'\n'.join(ids) + b'\n').strip().decode()
        path = directory / f'pack-{digest}.pack'
        if marked:
            path.with_suffix('.promisor').write_bytes(ids[0] + b'\n')
        (promised if marked else ordinary).update(ids)
        return path

    for i in range(3):
        size = (1 << 20) + 32 if mode == 'singleton' and i == 0 else 360000
        large = blob(hashlib.shake_256(bytes([i])).digest(size))
        ids = [large]
        if mode == 'missing':
            tree = git('mktree', '--missing', data=b'100644 blob ' + missing + f'\tf{i}\n'.encode()).strip()
            ids.append(tree)
        elif mode == 'overlap':
            ids.append(blob(b'duplicate'))
        elif mode != 'repeat':
            ids.append(blob(f'marked {i}'.encode()))
        group(ids, True)
        if mode in ('both', 'ordinary', 'shared'):
            data = hashlib.shake_256(b'ordinary' + bytes([i])).digest(360000 if mode != 'ordinary' else 16)
            group([blob(data), large if mode == 'shared' else blob(f'local {i}'.encode())], False)
    if mode in ('kept', 'suffix'):
        kept = group([blob(f'peer {i}'.encode()) for i in range(16 if mode == 'suffix' else 2)], True)
        if mode == 'kept':
            kept.with_suffix('.keep').write_bytes(b'peer\n')
        pinned = {p: (p.stat().st_ino, p.read_bytes()) for p in directory.glob(kept.stem + '.*')}
    git('prune-packed')
    args = ['repack', '-dnq', '--geometric=2']
    if mode in ('config', 'override', 'zero'):
        git('config', 'pack.packSizeLimit', '1m')
        if mode == 'override':
            args.append('--max-pack-size=2m')
        elif mode == 'zero':
            args.append('--max-pack-size=0')
    else:
        args.append('--max-pack-size=1m')
    if mode == 'rewrite':
        args += ['-F', '--window=0']
    if mode == 'no-reverse':
        git('config', 'pack.writeReverseIndex', 'false')
    for _ in range(3 if mode == 'repeat' else 1):
        code, out, err = repo.call(tool, args)
        assert (code, out) == (0, b''), (case, code, out, err)
        assert all((p.stat().st_ino, p.read_bytes()) == old for p, old in pinned.items())
        indexes = set(directory.glob('*.idx'))
        assert set(directory.glob('*.pack')) == {p.with_suffix('.pack') for p in indexes}
        assert set(directory.glob('*.keep')) == {p for p in pinned if p.suffix == '.keep'}
        assert all(p.suffix in ('.idx', '.pack', '.rev', '.keep', '.promisor') and p.with_suffix('.idx') in indexes
                   for p in directory.iterdir())
        actual = [[], []]
        for idx in indexes:
            git('verify-pack', str(idx))
            rows = [row.split()[1] for row in git('show-index', data=idx.read_bytes()).splitlines()]
            marker = idx.with_suffix('.promisor')
            actual[marker.exists()].append(rows)
            if idx not in pinned:
                if marker.exists():
                    assert marker.read_bytes() == b''
                limit = (2 if mode == 'override' else 1) << 20
                assert idx.with_suffix('.pack').stat().st_size <= limit or (mode == 'singleton' and len(rows) == 1)
                if mode == 'no-reverse':
                    assert not idx.with_suffix('.rev').exists()
        for groups, expected in zip(actual, (ordinary, promised)):
            assert sorted(oid for group in groups for oid in group) == sorted(expected), (case, groups)
        assert (len(actual[1]) > 1) == (mode != 'override')
        if mode in ('both', 'shared'):
            assert len(actual[0]) > 1
        assert objects(repo) == ordinary | promised and missing not in objects(repo)
        git('fsck', '--strict', '--full')


def check_promisor_compaction(repo, tool, geometric):
    git = repo.setup
    directory = repo.root / '.git/objects/pack'
    promised = set()

    def pack(ids, marked):
        digest = git('pack-objects', '.git/objects/pack/pack', data=b'\n'.join(ids) + b'\n').strip().decode()
        path = directory / f'pack-{digest}.pack'
        if marked:
            promised.update(ids)
            path.with_suffix('.promisor').touch()
        return path

    if geometric:
        retained = []
        for marked, counts in [(False, [2, 2, 14]), (True, [1, 3, 3, 20, 40])]:
            for i, count in enumerate(counts):
                ids = [git('hash-object', '-w', '--stdin', data=f'{marked}-{i}-{j}'.encode()).strip()
                       for j in range(count)]
                path = pack(ids, marked)
                if count >= 14:
                    retained.append(path)
        git('prune-packed')
        args = ['repack', '--geometric=2', '-d']
    else:
        seed(repo)
        repo.write('later', b'new')
        git('add', 'later')
        git('commit', '-qm', 'later')
        for rev in ('HEAD^', 'HEAD'):
            pack([git('rev-parse', rev + '^{tree}').strip()], True)
        args = ['gc', '--quiet']
    git('config', 'remote.origin.promisor', 'true')
    before = objects(repo)
    repo.env['GIT_NO_LAZY_FETCH'] = '1'
    candidate(repo, tool, *args)
    packs = list(directory.glob('*.pack'))
    assert len(list(directory.glob('*.promisor'))) == (3 if geometric else 1)
    assert len(packs) == (5 if geometric else 2)
    if geometric:
        assert all(p in packs for p in retained)
    actual = set()
    for path in packs:
        idx = path.with_suffix('.idx')
        git('verify-pack', str(idx))
        ids = {line.split()[1] for line in git('show-index', data=idx.read_bytes()).splitlines()}
        if path.with_suffix('.promisor').exists():
            actual.update(ids)
        else:
            assert ids.isdisjoint(promised)
    assert actual == promised and objects(repo) == before
    assert not list(directory.glob('*.keep'))
    git('fsck', '--full', '--strict')


def check_gc_sequencer_info(repo, tool):
    seed(repo)
    git = repo.setup
    root = repo.root / '.git'
    todo = root / 'sequencer/todo'
    todo.parent.mkdir()
    todo.write_bytes(b'pick ' + git('rev-parse', '--short', 'HEAD').strip() + b' pending\n')
    git('tag', '-a', '-m', 'v1', 'v1')
    refs = root / 'info/refs'
    packs = root / 'objects/info/packs'
    candidate(repo, tool, '-c', 'repack.updateServerInfo=false', 'gc', '--quiet')
    assert not refs.exists() and not packs.exists()
    git('branch', 'late')
    git('hash-object', '-w', '--stdin', data=b'new loose object')
    candidate(repo, tool, 'gc', '--quiet')
    assert refs.read_bytes() == git('show-ref', '--dereference').replace(b' ', b'\t')
    advertised = {row[2:].decode() for row in packs.read_bytes().splitlines() if row}
    assert advertised == {p.name for p in (root / 'objects/pack').glob('*.pack')}
    git('fsck', '--full', '--strict')


def check_gc_retain(repo, tool, case):
    seed(repo)
    git = repo.setup
    root = repo.root / '.git'
    git('repack', '-ad')
    oid = git('hash-object', '-w', '--stdin', data=b'needed later').strip().decode()
    loose = root / 'objects' / oid[:2] / oid[2:]
    os.utime(loose, (1000000000, 1000000000))
    if case == 'gc-shallow':
        protected = root / 'shallow'
        protected.write_bytes(git('rev-parse', 'HEAD'))
    elif case == 'gc-partial':
        git('config', 'remote.origin.promisor', 'true')
        protected = next((root / 'objects/pack').glob('*.pack')).with_suffix('.promisor')
        protected.write_bytes(b'')
    else:
        git('worktree', 'add', '-q', '--detach', '../linked')
        protected = root / 'worktrees/linked/sequencer/todo'
        protected.parent.mkdir()
        tree = git('mktree', data=b'100644 blob ' + oid.encode() + b'\tpending\n').strip().decode()
        commit = git('commit-tree', tree, '-m', 'pending').strip().decode()
        protected.write_text('pick ' + commit[:12] + ' pending\n')
    before = objects(repo)
    graph = root / 'objects/info/commit-graph'
    assert not graph.exists()
    files = {p: (p.stat().st_ino, p.read_bytes()) for p in [loose, protected, *(root / 'objects/pack').glob('*.pack')]}
    candidate(repo, tool, 'gc', '--no-detach', '--prune=now')
    assert all((p.stat().st_ino, p.read_bytes()) == state for p, state in files.items())
    assert objects(repo) == before and git('cat-file', 'blob', oid) == b'needed later'
    new, = [p for p in (root / 'objects/pack').glob('*.pack') if p not in files]
    assert oid.encode() in git('verify-pack', '-v', str(new.with_suffix('.idx')))
    if case == 'gc-sequencer':
        git('commit-graph', 'verify')
        data = graph.read_bytes()
        assert bytes.fromhex(git('rev-parse', 'HEAD').decode()) in data
        assert bytes.fromhex(commit) not in data
        assert git('show', commit[:12] + ':pending') == b'needed later'
    else:
        assert not graph.exists()
        # Adding an operation does not turn an incomplete store into a graph source.
        todo = root / 'sequencer/todo'
        todo.parent.mkdir()
        todo.write_bytes(b'pick ' + git('rev-parse', '--short', 'HEAD').strip() + b' pending\n')
        files[todo] = todo.stat().st_ino, todo.read_bytes()
        candidate(repo, tool, 'gc', '--quiet', '--no-detach', '--prune=now')
        assert not graph.exists() and objects(repo) == before
        assert all((p.stat().st_ino, p.read_bytes()) == state for p, state in files.items())
    git('fsck', '--full')


def check_operation_ages(repo, tool):
    seed(repo)
    repo.setup('worktree', 'add', '-q', '--detach', '../linked')
    blob = repo.setup('hash-object', '-w', '--stdin', data=b'conflict markers').strip()
    tree = repo.setup('mktree', data=b'100644 blob ' + blob + b'\ta\n').strip()
    repo.setup('-C', '../linked', 'update-ref', 'AUTO_MERGE', tree.decode())
    before = objects(repo)
    root = repo.root / '.git/objects'
    ages = {}
    for number, oid in enumerate([blob, tree]):
        path = root / oid[:2].decode() / oid[2:].decode()
        age = int(path.stat().st_mtime) - 3600 - number
        os.utime(path, (age, age))
        ages[oid] = age
    candidate(repo, tool, 'repack', '-adn')
    for oid, age in ages.items():
        assert int((root / oid[:2].decode() / oid[2:].decode()).stat().st_mtime) == age
    candidate(repo, tool, 'gc', '--quiet', '--no-detach', '--cruft')
    sidecar, = (root / 'pack').glob('*.mtimes')
    rows = repo.setup('show-index', data=sidecar.with_suffix('.idx').read_bytes()).splitlines()
    assert [row.split()[1] for row in rows] == sorted(ages)
    width = len(tree) // 2
    assert sidecar.read_bytes()[12:-2*width] == b''.join(ages[oid].to_bytes(4, 'big') for oid in sorted(ages))
    # Placement must never weaken protection, including once the objects
    # are packed and older than the requested expiry.
    for cmd in [('repack', '-adn'), ('gc', '--no-detach', '--prune=now'), ('prune', '--expire=now')]:
        candidate(repo, tool, *cmd)
        assert objects(repo) == before, cmd
        repo.setup('-C', '../linked', 'cat-file', '-e', 'AUTO_MERGE:a')
        repo.setup('fsck', '--full')


def check_noop_bitmap(repo, tool):
    seed(repo)
    git = repo.setup
    git('hash-object', '-w', '--stdin', data=b'cruft')
    git('repack', '--cruft', '-d')
    directory = repo.root / '.git/objects/pack'
    mtimes, = directory.glob('*.mtimes')
    for file in directory.glob(mtimes.stem + '.*'):
        file.rename(file.with_name('pack-A-' + file.name[5:]))
    mtimes, = directory.glob('pack-A-*.mtimes')
    args = ['-c', 'repack.midxMustContainCruft=false', 'repack', '--geometric=2', '-mb']
    candidate(repo, tool, *args)
    midx = directory / 'multi-pack-index'
    assert mtimes.with_suffix('.idx').name.encode() in midx.read_bytes()
    os.utime(midx, (0, 0))
    before = {p: (p.stat().st_ino, p.stat().st_mtime_ns) for p in directory.iterdir()}
    candidate(repo, tool, *args)
    assert before == {p: (p.stat().st_ino, p.stat().st_mtime_ns) for p in directory.iterdir()}
    git('multi-pack-index', 'verify')
    git('rev-list', '--test-bitmap', 'HEAD')


def check_unrelated_kept(repo, tool, case):
    seed(repo)
    git = repo.setup
    oid = git('hash-object', '-w', '--stdin', data=b'unrelated')
    git('pack-objects', '.git/objects/pack/pack', data=oid)
    git('prune-packed')
    directory = repo.root / '.git/objects/pack'
    kept, = directory.glob('*.idx')
    kept.with_suffix('.keep').write_bytes(b'untouched\n')
    before = {p: stamp for p, stamp in verification_image(repo).items() if p.parent == directory}
    flag = '--keep-pack=' + kept.with_suffix('.pack').name if case.endswith('named') else '--no-pack-kept-objects'
    candidate(repo, tool, 'repack', '-adnb', flag)
    after = verification_image(repo)
    assert all(after.get(path) == stamp for path, stamp in before.items())
    added, = set(directory.glob('*.idx')) - {kept}
    assert added.with_suffix('.bitmap').is_file()
    assert oid.strip() not in git('show-index', data=added.read_bytes())
    git('rev-list', '--test-bitmap', 'HEAD')
    git('fsck', '--full', '--strict')


def check_local_kept(repo, tool, case):
    location, mode = case.removeprefix('local-kept-').split('-')
    seed(repo)
    git = repo.setup
    root = repo.root / '.git/objects'
    directory = root / 'pack'
    alternate = repo.root / 'borrowed'
    (alternate / 'pack').mkdir(parents=True)
    blob = git('rev-parse', 'HEAD:a').strip()
    name = blob.decode()
    source = root / name[:2] / name[2:]
    if location == 'packed':
        git('pack-objects', 'borrowed/pack/pack', data=blob + b'\n')
        source.unlink()
    elif location != 'empty':
        destination = alternate / name[:2] / name[2:]
        destination.parent.mkdir()
        destination.write_bytes(source.read_bytes())
        if location == 'loose':
            source.unlink()
    repo.write('.git/objects/info/alternates', b'../../borrowed\n')
    git('repack', '-adln')
    base, = directory.glob('*.idx')
    marker = base.with_suffix('.keep')
    marker.write_bytes(b'local donor\n')
    git('commit', '--allow-empty', '-qm', 'second')
    flags = {'bitmap': ['-b'], 'on': ['--pack-kept-objects'], 'both': ['-b', '--pack-kept-objects'],
             'off': ['-b', '--no-pack-kept-objects'], 'config': ['-b']}[mode]
    if mode == 'config':
        git('config', 'repack.packKeptObjects', 'false')
    protected = {path: stamp for path, stamp in verification_image(repo).items()
                 if alternate in path.parents or path.parent == directory}
    candidate(repo, tool, 'repack', '-adln', *flags)
    after = verification_image(repo)
    assert all(after.get(path) == stamp for path, stamp in protected.items()), case
    added, = set(directory.glob('*.idx')) - {base}
    actual = {line.split()[1] for line in git('show-index', data=added.read_bytes()).splitlines()}
    expected = {git('rev-parse', 'HEAD').strip()}
    if mode not in ('off', 'config'):
        expected.update(git('rev-parse', 'HEAD^', 'HEAD^{tree}').splitlines())
        if location == 'empty':
            expected.add(blob)
    assert actual == expected, (case, actual, expected)
    assert not list(directory.glob('*.bitmap'))
    git('verify-pack', str(added))
    git('fsck', '--full', '--strict')


def check_collect_kept(repo, tool, case):
    operation, policy = case.removeprefix('collect-kept-').split('-', 1)
    seed(repo)
    git = repo.setup
    root = repo.root / '.git/objects'
    directory = root / 'pack'
    live = git('rev-list', '--objects', '--all', '--no-object-names').splitlines()
    private = git('hash-object', '-w', '--stdin', data=b'only in the kept pack').strip()
    git('pack-objects', '.git/objects/pack/pack', data=b'\n'.join([*live, private]) + b'\n')
    git('prune-packed')
    base, = directory.glob('*.idx')
    marker = base.with_suffix('.keep')
    marker.write_bytes(b'held by another process\n')
    held = {path: stamp for path, stamp in verification_image(repo).items() if path.parent == directory}
    git('commit', '--allow-empty', '-qm', 'ordinary donor')
    git('repack', '-dn')
    donor, = set(directory.glob('*.idx')) - {base}
    git('commit', '--allow-empty', '-qm', 'loose tip')
    spare = git('hash-object', '-w', '--stdin', data=b'recent loose object').strip()
    loose = root / spare[:2].decode() / spare[2:].decode()
    os.utime(loose, (1700000000, 1700000000))
    # Use a fixed horizon for cruft. Exercise both sides of native loose
    # duplicate protection separately from the kept pack's own members.
    cutoff = '2015-01-01T00:00:00Z'
    if operation == 'keep':
        cutoff = 'never' if policy == 'young' else 'now'
    git('config', 'gc.pruneExpire', cutoff)
    git('config', 'gc.writeCommitGraph', 'false')
    if operation == 'classic':
        git('config', 'gc.cruftPacks', 'false')
    if policy in ('on', 'bitmap-on', 'disable', 'young'):
        git('config', 'repack.packKeptObjects', 'true')
    elif policy in ('off', 'bitmap-off', 'enable'):
        git('config', 'repack.packKeptObjects', 'false')
    if policy.startswith('bitmap'):
        git('config', 'repack.writeBitmaps', 'true')
    args = {
        'gc': ['gc', '--no-detach'],
        'classic': ['gc', '--no-detach'],
        'largest': ['gc', '--no-detach', '--keep-largest-pack'],
        'maintenance': ['maintenance', 'run', '--task=gc'],
        'cruft': ['repack', '--cruft', '-dn'],
        'keep': ['repack', '-adnk'],
    }[operation]
    if policy == 'enable':
        args.extend(['--pack-kept-objects', '-b'])
    elif policy == 'disable':
        args.extend(['--no-pack-kept-objects', '-b'])
    before = objects(repo)
    candidate(repo, tool, *args)
    after = verification_image(repo)
    assert all(after.get(path) == stamp for path, stamp in held.items()), case
    assert not donor.exists() and not donor.with_suffix('.pack').exists(), case
    assert objects(repo) == before and not list(directory.glob('*.lock')), case
    assert set(directory.glob('*.keep')) == {marker}
    # The kept pack has an unreachable member. Duplicating its live objects
    # must not copy that member into either the ordinary or the cruft output.
    copied = policy in ('on', 'bitmap', 'bitmap-on', 'enable', 'young') and operation != 'largest'
    wanted = set(git('rev-list', '--objects', '--all', '--no-object-names').splitlines())
    if not copied:
        wanted.difference_update(live)
    if operation == 'keep':
        wanted.add(spare)
    ordinary, = [p for p in directory.glob('*.idx') if p != base and not p.with_suffix('.mtimes').exists()]
    actual = {line.split()[1] for line in git('show-index', data=ordinary.read_bytes()).splitlines()}
    assert actual == wanted and private not in actual, (case, actual, wanted)
    git('verify-pack', str(ordinary))
    if operation in ('classic', 'keep'):
        assert not list(directory.glob('*.mtimes'))
        retain = operation == 'classic' or (policy == 'young' and tool != repo.git)
        assert loose.exists() == retain, case
        if retain:
            assert loose.stat().st_mtime_ns == 1700000000 * 10**9
    else:
        assert cruft_members(repo) == [[(spare.decode(), 1700000000)]], case
    bitmaps = set(directory.glob('*.bitmap'))
    if copied and policy in ('bitmap', 'bitmap-on', 'enable'):
        assert bitmaps == {ordinary.with_suffix('.bitmap')}, case
        git('rev-list', '--test-bitmap', 'HEAD')
    else:
        assert not bitmaps, case
    git('fsck', '--full', '--strict')


def check_geometry_members(directory, expected):
    # A readable tip bitmap alone does not prove the MIDX indexes the cruft group.
    raw = (directory / 'multi-pack-index').read_bytes()
    chunks = {raw[i:i+4]: int.from_bytes(raw[i+4:i+12], 'big') for i in range(12, 12 + 12*raw[6], 12)}
    names = raw[chunks[b'PNAM']:].split(b'\0')[:int.from_bytes(raw[8:12], 'big')]
    assert sorted(names) == sorted(p.name.encode() for p in directory.glob('*.idx'))
    end = chunks[b'OIDF'] + 1024
    count = int.from_bytes(raw[end-4:end], 'big')
    width = len(next(iter(expected))) // 2
    start = chunks[b'OIDL']
    ids = [raw[i:i+width].hex().encode() for i in range(start, start + count*width, width)]
    assert ids == sorted(expected), (ids, expected)


def check_geometric_bitmap(repo, tool, case):
    layout, mode = case.removeprefix('geometry-write-').split('-')
    git = repo.setup
    seed(repo)
    directory = repo.root / '.git/objects/pack'
    partial = layout in ('partial', 'barepartial')
    bare = layout.startswith('bare')
    direct = layout in ('direct', 'baredirect', 'bareall')
    kept = layout in ('kept', 'mixed')
    midx = mode not in ('pack', 'defaultpack', 'skip')
    held = {}
    if partial or kept:
        git('repack', '-adn')
        donor, = directory.glob('*.idx')
        if kept:
            donor.with_suffix('.keep').write_bytes(b'peer')
            held = {p: (p.stat().st_ino, p.read_bytes()) for p in directory.iterdir()}
        git('commit', '--allow-empty', '-qm', 'tip')
    tip = git('rev-parse', 'HEAD').strip()
    live = objects(repo)
    ages = []
    if layout in ('mixed', 'cruft', 'direct', 'baredirect', 'rewrite'):
        stale = git('hash-object', '-w', '--stdin', data=b'old').strip().decode()
        path = directory.parent / stale[:2] / stale[2:]
        os.utime(path, (1700000000, 1700000000))
        ages = [[(stale, 1700000000)]]
        if layout == 'rewrite':
            # Equal-sized live donors trigger a full collection. One old
            # cruft entry expires and must not appear in the new MIDX.
            expired = git('hash-object', '-w', '--stdin', data=b'expired').strip().decode()
            os.utime(directory.parent / expired[:2] / expired[2:], (1300000000, 1300000000))
            git('repack', '--cruft', '-dn')
            assert cruft_members(repo) == [sorted([(expired, 1300000000), (stale, 1700000000)])]
            repo.write('a', b'second\n')
            git('commit', '-qam', 'new')
            git('repack', '-dn')
            tip = git('rev-parse', 'HEAD').strip()
            live = set(git('rev-list', '--objects', '--all', '--no-object-names').splitlines())
    git('config', 'gc.pruneExpire', '2015-01-01T00:00:00Z')
    git('config', 'core.multiPackIndex', str(midx).lower())
    if mode in ('copy', 'skip'):
        git('config', 'repack.packKeptObjects', str(mode == 'copy').lower())
    if mode == 'limit':
        git('config', 'gc.maxCruftSize', '1m')
    if mode == 'classic':
        git('config', 'gc.cruftPacks', 'false')
    if mode not in ('auto', 'defaultpack', 'limit', 'flag'):
        git('config', 'pack.writeBitmaps', 'true')
    if mode == 'off':
        git('config', 'repack.writeBitmaps', 'false')
    base = []
    if bare:
        git('config', 'core.bare', 'true')
        base = ['-C', '.git']
    args = ['maintenance', 'run', '--task=geometric-repack']
    if direct:
        args = ['repack', '-dn', '-a' if layout == 'bareall' else '--cruft', '--write-midx']
        if mode == 'flag':
            args.append('--write-bitmap-index')
    expected = mode not in ('auto', 'off', 'limit', 'defaultpack', 'skip') or (
        mode == 'defaultpack' and bare and not partial)
    for _ in range(2 if mode == 'repeat' else 1):
        code, out, err = repo.call(tool, [*base, *args])
        assert (code, out) == (0, b''), (case, code, out, err)
        assert all((p.stat().st_ino, p.read_bytes()) == image for p, image in held.items()), case
        assert git(*base, 'rev-parse', 'HEAD').strip() == tip
        assert (directory / 'multi-pack-index').is_file() == midx
        assert len(list(directory.glob('multi-pack-index-*.bitmap'))) == int(expected and midx), case
        assert len(list(directory.glob('pack-*.bitmap'))) == int(expected and not midx), case
        if midx:
            git(*base, 'multi-pack-index', 'verify')
            check_geometry_members(directory, live | {oid.encode() for group in ages for oid, _ in group})
        if expected:
            git(*base, 'rev-list', '--test-bitmap', 'HEAD')
        assert cruft_members(repo) == ages, case
        indexes = set(directory.glob('*.idx'))
        assert {idx.with_suffix('.pack') for idx in indexes} == set(directory.glob('*.pack'))
        assert set(directory.glob('*.keep')) == {p for p in held if p.suffix == '.keep'}
        ordinary = []
        for idx in indexes:
            git(*base, 'verify-pack', str(idx))
            if idx.with_suffix('.mtimes').exists() or idx in held:
                continue
            ordinary.extend(row.split()[1] for row in git(*base, 'show-index', data=idx.read_bytes()).splitlines())
        copied = mode in ('copy', 'pack')
        assert sorted(ordinary) == sorted(live if not kept or copied else {tip}), (case, ordinary)
        git(*base, 'fsck', '--full', '--strict')


def check_kept_maintenance(repo, tool, case):
    layout, option = case.removeprefix('maintain-kept-').split('-')
    seed(repo)
    git = repo.setup
    directory = repo.root / '.git/objects/pack'
    git('repack', '-adn')
    kept, = directory.glob('*.idx')
    kept.with_suffix('.keep').write_bytes(b'protected\n')
    held = {path: stamp for path, stamp in verification_image(repo).items() if path.parent == directory}
    if layout == 'partial':
        # One ordinary pack selects geometric maintenance. Including the equally
        # sized kept pack then triggers a rollup, but never its retirement.
        repo.write('a', b'second\n')
        git('commit', '-qam', 'ordinary')
        git('repack', '-dn')
        donor, = set(directory.glob('*.idx')) - {kept}
    git('commit', '--allow-empty', '-qm', 'new tip')
    setting = 'repack.packKeptObjects' + {'key': '', 'on': '=true', 'off': '=false'}[option]
    candidate(repo, tool, '-c', setting, 'maintenance', 'run', '--task=geometric-repack')
    after = verification_image(repo)
    assert all(after.get(path) == stamp for path, stamp in held.items()), case
    others = set(directory.glob('*.idx')) - {kept}
    if layout == 'partial' and option == 'off':
        others.remove(donor)
    added, = others
    expected = {git('rev-parse', 'HEAD').strip()}
    if option != 'off':
        expected.update(git('rev-list', '--objects', '--all', '--no-object-names').splitlines())
    actual = {line.split()[1] for line in git('show-index', data=added.read_bytes()).splitlines()}
    assert actual == expected, (case, actual, expected)
    assert (directory / 'multi-pack-index').is_file()
    git('multi-pack-index', 'verify')
    git('verify-pack', str(added))
    git('fsck', '--full', '--strict')


def check_kept_config(repo, tool, case):
    operation, mode = case.removeprefix('kept-config-').split('-', 1)
    seed(repo)
    git = repo.setup
    git('repack', '-adn')
    directory = repo.root / '.git/objects/pack'
    base, = directory.glob('*.idx')
    base.with_suffix('.keep').write_bytes(b'preserve\n')
    original = {path: stamp for path, stamp in verification_image(repo).items() if path.parent == directory}
    git('commit', '--allow-empty', '-qm', 'new tip')
    bare = mode.startswith('repo-')
    if bare:
        git('config', 'core.bare', 'true')
    settings = {
        'repo-auto': [],
        'repo-explicit': ['repack.writeBitmaps=true'],
        'repo-kept': ['repack.packKeptObjects=true'],
        'bad-kept': ['repack.packKeptObjects=invalid', 'repack.packKeptObjects=true'],
        'bad-write': ['repack.writeBitmaps=invalid', 'repack.writeBitmaps=true'],
        'bad-alias': ['pack.writeBitmaps=invalid', 'pack.writeBitmaps=true'],
        'later-on': ['repack.writeBitmaps=false', 'pack.writeBitmaps=true'],
        'later-off': ['repack.writeBitmaps=true', 'pack.writeBitmaps=false'],
        'reverse': ['pack.writeBitmaps=false', 'repack.writeBitmaps=true'],
        'bare-key': ['repack.writeBitmaps'],
        'kept-key': ['repack.packKeptObjects'],
        'opt-out': ['pack.writeBitmaps=true', 'repack.packKeptObjects=false'],
    }[mode]
    args = ['-C', '.git'] if bare else []
    args.extend(arg for setting in settings for arg in ('-c', setting))
    args += ['gc', '--no-detach'] if operation == 'gc' else ['repack', '-adn']
    if mode.startswith('bad-'):
        before = verification_image(repo)
        code, out, err = repo.call(tool, args)
        assert code == 128 and not out and err, (case, code, out, err)
        # Git GC can pack refs before invoking repack. Native planning checks
        # these settings before any worktree or reference update.
        after = verification_image(repo)
        if operation != 'gc' or tool != repo.git:
            assert after == before, case
        assert all(after.get(path) == stamp for path, stamp in original.items())
        git('fsck', '--full', '--strict')
        return
    candidate(repo, tool, *args)
    after = verification_image(repo)
    assert all(after.get(path) == stamp for path, stamp in original.items()), case
    index, = set(directory.glob('*.idx')) - {base}
    wanted = {git('rev-parse', 'HEAD').strip()}
    copied = mode not in ('later-off', 'opt-out', 'repo-auto')
    if copied:
        wanted.update(git('rev-list', '--objects', '--all', '--no-object-names').splitlines())
    assert {line.split()[1] for line in git('show-index', data=index.read_bytes()).splitlines()} == wanted, case
    bitmap = copied and mode != 'kept-key'
    assert index.with_suffix('.bitmap').exists() == bitmap, case
    if bitmap:
        git('rev-list', '--test-bitmap', 'HEAD')
    git('fsck', '--full', '--strict')


def check_repack_kept(repo, tool, case):
    mode = case.removeprefix('repack-kept-')
    seed(repo)
    git = repo.setup
    git('repack', '-adn')
    directory = repo.root / '.git/objects/pack'
    base, = directory.glob('*.idx')
    marker = base.with_suffix('.keep')
    if mode not in ('named', 'named-on', 'named-config', 'mixed'):
        marker.write_bytes(b'preserve this donor\n')
    named = mode.startswith(('named', 'both')) or mode == 'mixed'
    keep = ['--keep-pack=' + base.with_suffix('.pack').name] if named else []
    protected = {base}
    if mode == 'mixed':
        git('commit', '--allow-empty', '-qm', 'marked')
        git('repack', '-dn')
        marked, = set(directory.glob('*.idx')) - protected
        marked.with_suffix('.keep').write_bytes(b'include but retain\n')
        protected.add(marked)
    original = {path: (path.stat().st_ino, path.read_bytes()) for index in protected
                for path in (index, index.with_suffix('.pack'), index.with_suffix('.keep')) if path.exists()}
    if not mode.startswith('idle'):
        git('commit', '--allow-empty', '-qm', 'new tip')
    if mode == 'retire':
        git('repack', '-dn')
        donor, = set(directory.glob('*.idx')) - protected
        git('commit', '--allow-empty', '-qm', 'after donor')
    on = '--pack-kept-objects'
    off = '--no-pack-kept-objects'
    flags = {
        'on': [on], 'off': [off], 'last-on': [off, on], 'last-off': [on, off],
        'bitmap': ['-b'], 'bitmap-off': ['-b', off], 'bitmap-on': ['-b', on],
        'config': [], 'config-off': ['-b'], 'override-on': [on], 'override-off': [off],
        'named': ['-b'], 'named-on': [on], 'named-config': ['-b'], 'both': ['-b'],
        'both-on': [on, '-b'], 'mixed': [on, '-b'], 'retire': [on], 'loosen': [on],
        'incremental': [on], 'incremental-config': [], 'midx': ['-b', '-m', on],
        'midx-off': ['-b', '-m', off], 'idle': [on], 'idle-off': ['-b', off],
        'bad': [off],
    }[mode]
    if mode in ('config', 'override-off', 'named-config', 'incremental-config'):
        git('config', 'repack.packKeptObjects', 'true')
    elif mode in ('config-off', 'override-on'):
        git('config', 'repack.packKeptObjects', 'false')
    elif mode == 'bad':
        git('config', 'repack.packKeptObjects', 'not-a-boolean')
    selection = '-dn' if mode.startswith('incremental') else '-Adn' if mode == 'loosen' else '-adn'
    args = ['repack', selection, *flags, *keep]
    if mode == 'bad':
        before = verification_image(repo)
        code, out, err = repo.call(tool, args)
        assert code == 128 and not out and err and verification_image(repo) == before, (case, code, out, err)
        return
    candidate(repo, tool, *args)
    for path, (inode, content) in original.items():
        assert path.read_bytes() == content, (case, path)
        # Git can reinstall identical output at the same name on an idle rewrite.
        if tool != repo.git or mode != 'idle' or path.suffix == '.keep':
            assert path.stat().st_ino == inode, (case, path)
    assert marker.exists() == (mode not in ('named', 'named-on', 'named-config', 'mixed'))
    if mode == 'retire':
        assert not donor.exists() and not donor.with_suffix('.pack').exists()

    def members(index):
        return {line.split()[1] for line in git('show-index', data=index.read_bytes()).splitlines()}

    wanted = set(git('rev-list', '--objects', '--all', '--no-object-names').splitlines())
    if named or mode.startswith('incremental') or mode in ('off', 'last-off', 'bitmap-off', 'config-off',
                                                          'override-off', 'midx-off', 'idle-off'):
        wanted -= members(base)
    added = set(directory.glob('*.idx')) - protected
    if mode.startswith('idle'):
        assert not added
    else:
        index, = added
        assert members(index) == wanted, (case, members(index), wanted)
        git('verify-pack', str(index))
    if '-m' in flags:
        git('multi-pack-index', 'verify')
        assert base.name.encode() in (directory / 'multi-pack-index').read_bytes()
    bitmap = mode in ('bitmap', 'bitmap-on', 'midx', 'midx-off')
    assert len(list(directory.glob('*.bitmap'))) == int(bitmap), case
    if bitmap:
        git('rev-list', '--test-bitmap', 'HEAD')
    git('fsck', '--full', '--strict')


def check_kept_bitmap(repo, tool):
    seed(repo)
    git = repo.setup
    git('repack', '-ad')
    directory = repo.root / '.git/objects/pack'
    kept, = directory.glob('*.idx')
    marker = kept.with_suffix('.keep')
    marker.write_text('keep')
    inode = kept.stat().st_ino
    git('commit', '--allow-empty', '-qm', 'next')
    candidate(repo, tool, 'repack', '-Adbl')
    git('rev-list', '--test-bitmap', 'HEAD')
    assert kept.stat().st_ino == inode and marker.read_text() == 'keep'
    bitmap, = directory.glob('*.bitmap')
    bitmap.unlink()
    for mode in ('-a', '-ad'):
        git('commit', '--allow-empty', '-qm', mode)
        candidate(repo, tool, 'repack', mode, '--write-midx', '--write-bitmap-index')
        assert kept.name.encode() in (directory / 'multi-pack-index').read_bytes()
        assert kept.stat().st_ino == inode and marker.read_text() == 'keep'
        git('multi-pack-index', 'verify')
        git('rev-list', '--test-bitmap', 'HEAD')
        git('fsck', '--full')


def check_partial_bitmap(repo, tool):
    seed(repo)
    git = repo.setup
    blob = git('hash-object', '-w', '--stdin', data=b'needed').strip()
    extra = git('hash-object', '-w', '--stdin', data=b'unused').strip()
    git('repack', '--cruft', '-d')
    directory = repo.root / '.git/objects/pack'
    mtimes, = directory.glob('*.mtimes')
    git('mktree', data=b'100644 blob ' + blob + b'\tfile\n')
    args = ['repack', '-d', '--write-midx', '--write-bitmap-index']
    git('config', 'repack.midxMustContainCruft', 'false')
    candidate(repo, tool, *args, '--geometric=2')
    midx = directory / 'multi-pack-index'
    assert mtimes.with_suffix('.idx').name.encode() not in midx.read_bytes()
    ordinary = {row.split()[1] for idx in directory.glob('*.idx') if idx.stem != mtimes.stem
                for row in git('show-index', data=idx.read_bytes()).splitlines()}
    assert blob in ordinary and extra not in ordinary
    git('multi-pack-index', 'verify')
    git('rev-list', '--test-bitmap', 'HEAD')
    repo.write('a', b'new')
    git('commit', '-qam', 'new')
    pending = directory.parent / extra[:2].decode() / extra[2:].decode()
    pending.parent.mkdir(exist_ok=True)
    pending.write_bytes(zlib.compress(b'blob 6\0unused'))
    inode = pending.stat().st_ino
    candidate(repo, tool, *args)
    assert pending.stat().st_ino == inode
    assert mtimes.with_suffix('.idx').name.encode() in midx.read_bytes()
    git('multi-pack-index', 'verify')
    git('rev-list', '--test-bitmap', 'HEAD')
    git('fsck', '--full')


def check_cruft_geometry(repo, tool):
    seed(repo)
    git = repo.setup
    git('repack', '-Ad')
    git('switch', '--orphan', 'other')
    repo.write('b', b'other\n')
    git('add', 'b')
    git('commit', '-qm', 'other')
    other = git('rev-parse', 'HEAD').strip().decode()
    git('switch', 'main')
    git('branch', '-D', 'other')
    git('reflog', 'expire', '--all', '--expire=all')
    git('repack', '--cruft')
    git('branch', 'other', other)
    repo.write('a', b'second\n')
    git('commit', '-qam', 'second')
    directory = repo.root / '.git/objects/pack'
    before = set(directory.glob('*.idx'))
    expected = set(git('rev-list', '--objects', '--no-object-names', 'other', 'HEAD', '^HEAD~').splitlines())
    candidate(repo, tool, 'repack', '--geometric=2', '-d')
    index, = set(directory.glob('*.idx')) - before
    assert len(expected) == 6 and {line.split()[1] for line in git('show-index', data=index.read_bytes()).splitlines()} == expected
    git('fsck', '--full')


def check_local_cruft(repo, tool):
    seed(repo)
    git = repo.setup
    git('init', '-q', '--object-format=' + repo.algo, '../alternate')
    borrowed = git('hash-object', '-w', '--stdin', data=b'borrowed').strip()
    unique = git('hash-object', '-w', '--stdin', data=b'unique').strip()
    git('-C', '../alternate', 'hash-object', '-w', '--stdin', data=b'borrowed')
    git('-C', '../alternate', 'pack-objects', '.git/objects/pack/pack', data=borrowed + b'\n')
    git('-C', '../alternate', 'prune-packed')
    for prefix in [(), ('-C', '../alternate')]:
        git(*prefix, 'hash-object', '-w', '--stdin', data=b'loose in both')
    repo.write('.git/objects/info/alternates', os.fsencode(repo.base / 'alternate/.git/objects') + b'\n')
    candidate(repo, tool, 'repack', '--cruft', '--local', '-d')
    sidecar, = (repo.root / '.git/objects/pack').glob('*.mtimes')
    rows = git('show-index', data=sidecar.with_suffix('.idx').read_bytes()).splitlines()
    assert [line.split()[1] for line in rows] == [unique]
    git('fsck', '--full')
    copy = repo.root/'.git/objects'/unique[:2].decode()/unique[2:].decode()
    receipt = copy.stat().st_ino, copy.stat().st_mtime_ns, sidecar.read_bytes()
    git('commit', '--allow-empty', '-qm', 'incremental')
    candidate(repo, tool, 'repack', '-d')
    assert receipt == (copy.stat().st_ino, copy.stat().st_mtime_ns, sidecar.read_bytes())
    git('clone', '--bare', '--shared', '.', '../borrower')
    for args in (['-adl'], ['-adflb'], ['--cruft', '-dl']):
        code, _, err = repo.call(tool, ['--git-dir=../borrower', 'repack', *args])
        assert not code and b'disabling bitmap writing' in err, (code, err)
        assert not list((repo.base/'borrower/objects/pack').glob('*.bitmap'))
        git('--git-dir=../borrower', 'fsck', '--full')
    candidate(repo, tool, '--git-dir=../borrower', 'repack', '-adb')
    (repo.base/'borrower/objects/info/alternates').unlink()
    git('--git-dir=../borrower', 'rev-list', '--test-bitmap', 'HEAD')
    git('--git-dir=../borrower', 'fsck', '--full')


def check_precious(repo, tool):
    seed(repo)
    git = repo.setup
    git('config', 'core.repositoryFormatVersion', '1')
    git('config', 'extensions.preciousObjects', 'true')
    git('hash-object', '-w', '--stdin', data=b'unreachable')
    before = objects(repo)
    candidate(repo, tool, 'gc', '--prune=now', '--no-detach')
    assert objects(repo) == before and not list((repo.root / '.git/objects/pack').glob('*.pack'))
    assert repo.call(tool, ['prune'])[0] == 128
    git('fsck', '--full')


def check_cruft_expiry(repo, tool):
    seed(repo)
    old = 1000000000
    def orphan(body):
        value = repo.setup('hash-object', '-w', '--stdin', data=body).strip()
        os.utime(repo.root / '.git/objects' / value[:2].decode() / value[2:].decode(), (old, old))
        return value
    expired = orphan(b'packed and expired')
    for date in ('01-01-1980', '02-29-2000'):
        code, out, err = repo.call(tool, ['prune', '--dry-run', '--expire=' + date])
        assert not code and not out, (code, out, err)
    assert repo.call(tool, ['prune', '--dry-run', '--expire=02-29-2001'])[0]
    required = orphan(b'packed but still needed')
    repo.setup('repack', '--cruft', '-dn')
    loose = orphan(b'not part of repack')
    repo.setup('mktree', data=b'100644 blob ' + required + b'\tneeded\n')
    before = objects(repo)
    candidate(repo, tool, 'repack', '--cruft', '--cruft-expiration=2.weeks.ago', '-dn')
    assert objects(repo) == before - {expired}
    assert (repo.root / '.git/objects' / loose[:2].decode() / loose[2:].decode()).exists()
    future = orphan(b'newer than the expiry cutoff')
    stamp = int(time()) + 3600
    os.utime(repo.root / '.git/objects' / future[:2].decode() / future[2:].decode(), (stamp, stamp))
    repo.setup('repack', '--cruft', '-dn')
    candidate(repo, tool, 'repack', '--cruft', '--cruft-expiration=now', '-dn')
    sidecar, = (repo.root / '.git/objects/pack').glob('*.mtimes')
    rows = repo.setup('show-index', data=sidecar.with_suffix('.idx').read_bytes()).splitlines()
    assert [line.split()[1] for line in rows] == [future]
    assert loose not in objects(repo)
    repo.setup('fsck', '--full')


def wait_for(child, ready):
    end = monotonic() + 30
    while not ready():
        assert child.poll() is None and monotonic() < end, child.args
        sleep(.01)


def disconnected_stderr(repo, tool, args, data=b''):
    # A closed pipe can signal SIGPIPE instead of returning a write error.
    sink, reader = socket.socketpair(type=socket.SOCK_DGRAM)
    reader.close()
    with sink:
        return subprocess.run([tool, *args], cwd=repo.root, env=repo.env, input=data, stdout=subprocess.PIPE,
                              stderr=sink, timeout=30)


def verification_image(repo):
    return {p: (p.stat().st_ino, p.read_bytes()) for p in repo.root.rglob('*') if p.is_file()}


def check_shared_pack_input(repo, tool, case):
    mode = case.removeprefix('pack-shared-')
    seed(repo)
    git = repo.setup
    git('config', 'core.sharedRepository', '0660')
    data = git('pack-objects', '--stdout', '--all')
    directory = repo.root / '.git/objects/pack'
    checksum = data[-len(git('rev-parse', 'HEAD').strip()) // 2:].hex()
    if mode.startswith('named'):
        repo.write('original', data)
        path = repo.root / 'input.pack'
        path.symlink_to('original')
        args = ['index-pack']
        if mode == 'named-output':
            args.extend(['-o', 'other.idx'])
        code, out, err = repo.call(tool, [*args, 'input.pack'])
        assert (code, out) == (0, (checksum + '\n').encode()), (code, out, err)
        assert path.is_symlink() and path.read_bytes() == data
        index = repo.root / ('other.idx' if mode == 'named-output' else 'input.idx')
        assert index.is_file()
        if mode == 'named-output':
            index.rename(repo.root / 'input.idx')
        git('verify-pack', 'input.idx')
    else:
        args = ['index-pack', '--stdin']
        if mode in ('keep', 'both'):
            args.append('--keep=shared')
        if mode in ('promisor', 'both'):
            args.append('--promisor=shared')
        code, out, err = repo.call(tool, args, data=data)
        report = 'keep' if mode in ('keep', 'both') else 'pack'
        assert (code, out) == (0, f'{report}\t{checksum}\n'.encode()), (code, out, err)
        primary = directory / f'pack-{checksum}.pack'
        assert primary.read_bytes() == data
        for suffix, present in (('.keep', mode in ('keep', 'both')), ('.promisor', mode in ('promisor', 'both'))):
            marker = primary.with_suffix(suffix)
            assert marker.exists() == present
            if present:
                assert marker.read_bytes() == b'shared\n'
        for path in directory.iterdir():
            if path.suffix in ('.promisor', '.keep'):
                assert path.stat().st_mode & 0o777 == 0o600, path
            else:
                assert path.suffix in ('.pack', '.idx', '.rev') and path.stat().st_mode & 0o777 == 0o440, path
            if path.suffix == '.idx':
                git('verify-pack', str(path))
    git('fsck', '--strict', '--full')


def check_pack_input(repo, tool, case):
    mode = case.removeprefix('pack-input-')
    seed(repo)
    git = repo.setup
    git('repack', '-adn')
    directory = repo.root / '.git/objects/pack'
    pack, = directory.glob('*.pack')
    index = pack.with_suffix('.idx')
    original = index.read_bytes()
    width = len(git('rev-parse', 'HEAD').strip())
    peer = mode.startswith('peer-')
    if peer:
        for src in (pack, index):
            shutil.copyfile(src, directory / ('pack-' + '1' * width + src.suffix))
        mode = mode.removeprefix('peer-')
    args = {
        'full': ['fsck', '--full'],
        'strict': ['fsck', '--strict'],
        'quick': ['fsck', '--no-full'],
        'connected': ['fsck', '--connectivity-only'],
        'verify': ['verify-pack', '-v', str(index)],
        'standalone': ['verify-pack', '-v', str(index)],
        'index': ['index-pack', '--verify', str(pack)],
        'stat': ['index-pack', '--verify-stat-only', str(pack)],
        'strict-index': ['index-pack', '--verify', '--strict', str(pack)],
        'cat': ['cat-file', '-p', 'HEAD'],
    }[mode]
    if mode == 'standalone' and width == 64:
        args.insert(1, '--object-format=sha256')
    cwd = repo.root.parent if mode == 'standalone' else repo.root

    def run(exe):
        result = subprocess.run([exe, *args], cwd=cwd, env=repo.env, input=b'', capture_output=True, timeout=10)
        return result.returncode, result.stdout

    healthy = run(repo.git)
    assert healthy[0] == (2 if mode == 'quick' else 0), (mode, healthy)
    saved = repo.root / 'saved'
    pack.rename(saved)
    missing = run(repo.git)
    expected = 10 if args[0] == 'fsck' else 1 if args[0] == 'verify-pack' else 128
    assert missing[0] == (0 if peer else expected), (mode, missing)
    pack.symlink_to(saved)
    before = verification_image(repo)
    assert run(tool) == healthy, mode
    assert pack.is_symlink() and verification_image(repo) == before
    pack.unlink()
    pack.mkdir()
    before = verification_image(repo)
    assert run(tool) == missing, mode
    assert verification_image(repo) == before
    pack.rmdir()
    if tool != repo.git:
        # A named pack is a seekable input. Never ask Git to open an unpaired pipe.
        pipe = repo.root / 'pipe'
        os.mkfifo(pipe)
        for linked in (False, True):
            if linked:
                pack.symlink_to(pipe)
            else:
                os.link(pipe, pack)
            inode = pack.lstat().st_ino
            before = verification_image(repo)
            assert run(tool) == missing, mode
            assert verification_image(repo) == before and pack.lstat().st_ino == inode
            pack.unlink()
        pipe.unlink()
    saved.rename(pack)
    assert index.read_bytes() == original and run(tool) == healthy, mode
    git('fsck', '--strict', '--full')


def check_sidecar_input(repo, tool, case):
    mode = case.removeprefix('sidecar-input-')
    seed(repo)
    git = repo.setup
    head = git('rev-parse', 'HEAD')
    tree = git('rev-parse', 'HEAD^{tree}')
    git('repack', '-adbn')
    directory = repo.root / '.git/objects/pack'
    pack, = directory.glob('*.pack')
    sidecar = pack.with_suffix('.idx')
    args = ['verify-pack', '-v', str(pack)]
    failure = 1
    if mode == 'duplicate':
        for ext in ('.idx', '.pack'):
            shutil.copyfile(pack.with_suffix(ext), repo.root / ('second' + ext))
        args[-1] = 'second.idx'
    elif mode in ('strict', 'connected'):
        repo.write('commit.pack', git('pack-objects', '--stdout', data=head))
        git('index-pack', 'commit.pack')
        peer = git('pack-objects', '.git/objects/pack/pack', data=tree).strip().decode()
        os.utime(directory / ('pack-' + peer + '.pack'), (1600000000, 1600000000))
        os.utime(pack, (1650000000, 1650000000))
        flag = '--strict' if mode == 'strict' else '--check-self-contained-and-connected'
        args = ['index-pack', '--verify', flag, 'commit.pack']
        failure = 128
    elif mode.startswith('direct'):
        args = ['index-pack', '--verify', str(pack)]
        failure = 128
    elif mode.startswith('fsck'):
        args = ['fsck', '--no-full' if mode == 'fsck-quick' else '--full']
        failure = {'fsck-idx': 11, 'fsck-quick': 128}.get(mode, 1)
    elif mode in ('flat', 'chain', 'layer'):
        args = ['multi-pack-index', 'verify']
        if mode == 'flat':
            git('multi-pack-index', 'write')
            sidecar = directory / 'multi-pack-index'
        else:
            git('multi-pack-index', 'write', '--incremental')
            layers = directory / 'multi-pack-index.d'
            if mode == 'layer':
                sidecar, = layers.glob('*.midx')
            else:
                sidecar = layers / 'multi-pack-index-chain'
    elif mode == 'cat':
        args = ['cat-file', '-p', 'HEAD']
        failure = 128
    if mode.endswith('-rev'):
        sidecar = pack.with_suffix('.rev')
    elif mode.endswith('-bitmap'):
        sidecar = pack.with_suffix('.bitmap')
    baseline = repo.call(repo.git, args)[:2]
    assert baseline[0] == {'connected': 1, 'fsck-quick': 2}.get(mode, 0), (mode, baseline)
    saved = repo.root / 'saved'
    sidecar.rename(saved)
    sidecar.symlink_to(saved)
    before = verification_image(repo)
    assert repo.call(tool, args)[:2] == baseline, mode
    assert verification_image(repo) == before and sidecar.is_symlink()
    sidecar.unlink()
    if mode in ('duplicate', 'strict', 'connected', 'explicit', 'direct', 'verify-rev', 'direct-rev'):
        sidecar.mkdir()
        before = verification_image(repo)
        if mode in ('explicit', 'direct', 'verify-rev', 'direct-rev'):
            code, _, err = repo.call(tool, args)
            assert code == failure and err, (mode, code, err)
        # Git rejects a small directory at its size check, before trying to map it.
        elif tool != repo.git or sidecar.stat().st_size < 1024 + len(head.strip()):
            code, out, err = repo.call(tool, args)
            assert (code, out) == baseline and os.fsencode(sidecar.name) in err, (mode, code, err)
        if mode == 'duplicate' and tool != repo.git:
            code, out, err = repo.call(tool, ['index-pack', '--stdin'], data=pack.read_bytes())
            assert code == 128 and not out and b'non-regular' in err, (code, out, err)
        assert verification_image(repo) == before
        sidecar.rmdir()
    if tool != repo.git:
        # Never send Git a pipe with no writer. Native opens must finish without a peer.
        pipe = repo.root / 'pipe'
        os.mkfifo(pipe)
        for linked in (False, True):
            if linked:
                sidecar.symlink_to(pipe)
            else:
                os.link(pipe, sidecar)
            inode = sidecar.lstat().st_ino
            before = verification_image(repo)
            result = subprocess.run([tool, *args], cwd=repo.root, env=repo.env, input=b'', capture_output=True, timeout=10)
            assert result.returncode == failure, (mode, linked, result.returncode, result.stderr[:180])
            assert b'non-regular' in result.stderr, (mode, result.stderr[:220])
            assert verification_image(repo) == before and sidecar.lstat().st_ino == inode
            sidecar.unlink()
        pipe.unlink()
    saved.rename(sidecar)
    assert repo.call(tool, args)[:2] == baseline, mode
    git('fsck', '--strict', '--full')


def check_verify_special(repo, tool, case):
    kind, mode = case.removeprefix('verify-special-').split('-', 1)
    modules = kind == 'modules'
    name = b'.gitmodules' if modules else b'.gitattributes'
    seed(repo)
    git = repo.setup
    git('repack', '-adn')
    directory = repo.root / '.git/objects/pack'
    victim, = directory.glob('*.pack')
    valid = b'[submodule "sub"]\npath = sub\n' if modules else b'a text\n'
    bad = b'[submodule "sub"]\npath = -bad\n' if modules else b'x' * 2048 + b'\n'
    invalid = mode in ('error', 'warn', 'skip', 'ignore', 'local-error')
    data = bad if invalid else valid
    blob = git('hash-object', '-w', '--stdin', data=data).strip()
    if mode == 'wrong':
        blob = git('rev-parse', 'HEAD^{tree}').strip()
    raw = b'100644 ' + name + b'\0' + bytes.fromhex(blob.decode())
    tree = git('hash-object', '-w', '--literally', '-t', 'tree', '--stdin', data=raw)
    local = mode.startswith('local')
    repo.write('tree.pack', git('pack-objects', '--stdout', data=tree + (blob + b'\n' if local else b'')))
    git('index-pack', 'tree.pack')
    if mode == 'frame':
        # The unusable pack must actually advertise the requested blob.
        git('pack-objects', '.git/objects/pack/pack', data=blob + b'\n')
        victim, = [path for path in directory.glob('*.pack') if path != victim]
    if not local and mode not in ('missing', 'loose'):
        digest = git('pack-objects', '.git/objects/pack/pack', data=blob + b'\n' + git('rev-parse', 'HEAD')).strip().decode()
        peer = directory / f'pack-{digest}.pack'
        os.utime(peer, (1600000000, 1600000000))
        if mode == 'alternate':
            other = repo.root / 'other/pack'
            other.mkdir(parents=True)
            for path in directory.glob(peer.stem + '.*'):
                path.rename(other / path.name)
            (directory.parent / 'info/alternates').write_bytes(os.fsencode(other.parent) + b'\n')
    for oid in (tree.strip(), blob):
        if oid == blob and mode == 'loose':
            continue
        text = oid.decode()
        (directory.parent / text[:2] / text[2:]).unlink(missing_ok=True)
    os.utime(victim, (1650000000, 1650000000))
    if mode != 'frame':
        victim = victim.with_suffix('.idx')
    saved = repo.root / 'saved'
    victim.rename(saved)
    if mode == 'directory':
        victim.mkdir()
        # Larger directories pass Git's minimum size check and require mmap.
        if tool == repo.git and victim.stat().st_size >= 1024 + len(blob):
            victim.rmdir()
    if not victim.is_dir():
        victim.write_bytes(b'bad')
    setting = 'gitmodulesPath' if modules else 'gitattributesLineLength'
    suffix = f'={setting}={mode}' if mode in ('warn', 'ignore') else ''
    if mode == 'skip':
        repo.write('skip', blob + b'\n')
        suffix = '=skipList=skip'
    before = verification_image(repo)
    for option in ('--strict', '--fsck-objects'):
        args = ['index-pack', '--verify', option + suffix, 'tree.pack']
        code, out, err = repo.call(tool, args)
        expected = 128 if mode in ('error', 'wrong', 'missing', 'local-error') else 0
        reported = modules and mode == 'missing' and option == '--fsck-objects'
        assert (code, out) == ((0, blob + b'\n') if reported else (expected, b'')), (mode, args, code, out, err)
        if mode == 'warn':
            assert setting.lower().encode() in err.lower(), err
        if mode == 'ignore':
            assert setting.lower().encode() not in err.lower(), err
        assert verification_image(repo) == before
    if tool != repo.git and mode == 'packed':
        code, out, _ = repo.call(tool, ['index-pack', '--stdin', '--strict'], data=(repo.root / 'tree.pack').read_bytes())
        assert code == 128 and not out and verification_image(repo) == before
    if victim.is_dir():
        victim.rmdir()
    else:
        victim.unlink()
    saved.rename(victim)
    git('fsck', '--strict', '--full')


def missing_module_pack(repo, mode, contents):
    git = repo.setup
    blobs = [git('hash-object', '--stdin', data=body).strip() for body in contents]
    trees = []
    for i in (0, 1, 2, 1, 3, 4, 5, 6, 7, 8, 9, 10, 11, 4):
        rows = b'100644 blob ' + blobs[i] + b'\t.gitmodules\n'
        rows += b'100644 blob ' + blobs[i] + f'\tfile-{len(trees)}\n'.encode()
        trees.append(git('mktree', '--missing', data=rows))
    if mode in ('delta', 'forward'):
        bases = {1: 0, 2: 1, 3: 0, 4: 0, 6: 5, 7: 6, 8: 5}
        order = list(range(len(trees)))
        if mode == 'forward':
            order[0], order[4] = 4, 0
        data = literal_delta_pack(repo, [oid.strip() for oid in trees], order, bases, {2, 6, 8}, 'tree')
    else:
        data = git('pack-objects', '--window=0', '--stdout', data=b''.join(trees))
    return data, blobs, trees


def check_verify_missing_modules(repo, tool, case):
    mode = case.removeprefix('verify-modules-')
    seed(repo)
    git = repo.setup
    data, blobs, trees = missing_module_pack(repo, mode, [f'item {i}'.encode() for i in range(12)])
    repo.write('trees.pack', data)
    git('index-pack', 'trees.pack')
    args = ['index-pack', '--threads=1', '--verify' if mode != 'stats' else '--verify-stat-only', '--fsck-objects']
    expected = set(blobs)
    if mode == 'mixed':
        for i in (0, 2, 6, 8):
            oid = git('hash-object', '-w', '--stdin', data=f'item {i}'.encode()).strip()
            expected.remove(oid)
    if mode == 'skip':
        repo.write('skip', blobs[2] + b'\n')
        args[-1] += '=skipList=skip'
        expected.remove(blobs[2])
    if mode in ('warn', 'ignore'):
        args[-1] += '=gitmodulesMissing=' + mode
        if mode == 'ignore':
            expected.clear()
    args.append('trees.pack')
    before = verification_image(repo)
    output = git(*args)
    lines = output.splitlines()
    if mode == 'stats':
        assert lines.pop(0) == b'non delta: 14 objects'
    assert len(lines) == len(expected) and set(lines) == expected
    assert repo.call(tool, args)[:2] == (0, output)
    assert verification_image(repo) == before
    for oid in trees:
        text = oid.strip().decode()
        (repo.root / '.git/objects' / text[:2] / text[2:]).unlink()
    git('fsck', '--strict', '--full')


def check_display_address(repo, tool, case):
    mode = case.removeprefix('display-address-')
    seed(repo)
    git = repo.setup
    git('repack', '-adn')
    directory = repo.root / '.git/objects/pack'
    pack, = directory.glob('*.pack')
    index = pack.with_suffix('.idx')
    if mode == 'v1':
        git('index-pack', '--index-version=1', str(pack))
    indexed = mode in ('v1', 'v2', 'wide', 'slot-overflow', 'without-midx')
    layer = mode.startswith('layer-')
    if not indexed:
        git('multi-pack-index', 'write', *(['--incremental'] if layer else []))
    check = ['cat-file', '--batch-all-objects', '--batch-check']
    healthy = git(*check)
    rows = healthy.splitlines(keepends=True)
    row = 0 if mode == 'first' else len(rows) - 1 if mode == 'last' else 1
    oid, kind, _ = rows[row].split()
    width = len(oid) // 2
    if mode == 'loose':
        # Force a real loose copy rather than letting hash-object reuse the pack.
        raw = git('cat-file', kind.decode(), oid.decode())
        path = directory.parent / oid[:2].decode() / oid[2:].decode()
        path.parent.mkdir(exist_ok=True)
        path.write_bytes(zlib.compress(kind + b' ' + str(len(raw)).encode() + b'\0' + raw))
    if mode in ('peer', 'frame-peer'):
        alias = directory / ('pack-' + '1' * (2 * width) + '.pack')
        for suffix in ('.pack', '.idx'):
            shutil.copyfile(pack.with_suffix(suffix), alias.with_suffix(suffix))
    end = pack.stat().st_size - width
    offset = end + 1
    if mode in ('zero', 'layer-zero'):
        offset = 0
    elif mode == 'high':
        offset = 0xffffffff
    if indexed:
        path = index
        raw = bytearray(path.read_bytes())
        if mode == 'v1':
            at = 1024 + row * (width + 4)
            assert raw[at+4:at+4+width].hex() == oid.decode()
        else:
            at = 1032 + len(rows) * (width + 4) + row * 4
            if mode == 'wide':
                raw[-2*width:-2*width] = offset.to_bytes(8, 'big')
                offset = 0x80000000
            elif mode == 'slot-overflow':
                offset = 0xffffffff
    else:
        path = next(directory.glob('multi-pack-index.d/*.midx')) if layer else directory / 'multi-pack-index'
        raw = bytearray(path.read_bytes())
        chunks = {bytes(raw[i:i+4]): int.from_bytes(raw[i+4:i+12], 'big') for i in range(12, 12+12*raw[6], 12)}
        start = chunks[b'OIDL'] + row * width
        assert raw[start:start+width].hex() == oid.decode()
        at = chunks[b'OOFF'] + 8 * row + 4
        if mode in ('slot', 'layer-slot', 'max-slot', 'slot-disabled'):
            at -= 4
            offset = 0xffffffff if mode == 'max-slot' else 1
    if mode != 'truncated':
        raw[at:at+4] = offset.to_bytes(4, 'big')
    if mode == 'resealed':
        raw[-width:] = hashlib.new(repo.algo, raw[:-width]).digest()
    saved = repo.root / 'original'
    path.rename(saved)
    path.write_bytes(raw)
    if mode in ('frame', 'frame-peer', 'truncated'):
        original = pack.read_bytes()
        pack.unlink()
        if mode == 'truncated':
            # Keep the first entry header intact, not just the pack header.
            first = git('show-index', data=index.read_bytes()).splitlines()[0]
            row = int(first.split()[0] == b'12')
            pack.write_bytes(original[:20] + original[-width:])
        else:
            pack.write_bytes(original[:-1] + bytes([original[-1] ^ 1]))
    if mode in ('disabled', 'slot-disabled', 'without-midx'):
        git('config', 'core.multiPackIndex', 'false')
    fatal = mode not in ('frame', 'frame-peer', 'zero', 'layer-zero', 'disabled', 'slot-disabled')
    before = verification_image(repo)
    for fmt in ('--batch-check', '--batch-check=%(objectname) %(objecttype)', '--batch-check=%(objectsize)'):
        args = [*check[:-1], fmt]
        expected, output, diagnostic = repo.call(repo.git, args)
        assert expected == (128 if fatal else 0), (mode, fmt, expected, output, diagnostic)
        if fatal and fmt == '--batch-check':
            assert output == (b'' if mode == 'slot-overflow' else b''.join(rows[:row])), (mode, output)
        code, out, err = repo.call(tool, args)
        assert (code, out) == (expected, output), (mode, fmt, code, out, expected, output, err)
        assert verification_image(repo) == before
    # Collecting names never needs object metadata, but a table pointer
    # outside the index itself can fail even during enumeration.
    names = [r.split()[0] for r in rows]
    for options, listed in [(['--batch-check=%(objectname)'], [name + b'\n' for name in names]),
                            (['--batch-check=%%:%(objectname):%(rest):%(objectmode)', '-Z'],
                             [b'%:' + name + b'::\0' for name in names]),
                            (['--batch-command=%(objectname) %(objectname)'],
                             [name + b' ' + name + b'\n' for name in names]),
                            (['--batch-check='], [b'\n'] * len(names))]:
        args = [*check[:-1], *options]
        expected = (128, b'') if mode == 'slot-overflow' else (0, b''.join(listed))
        assert repo.call(tool, args)[:2] == expected, (mode, options)
    if mode in ('slot', 'offset', 'v2', 'layer-slot'):
        for options in (['--batch-check=%(objectname)', '--filter=blob:none'], ['--batch=%(objectname)'],
                        ['--batch-check=%(objectsize:disk)'], ['--batch-check=%(deltabase)']):
            args = [*check[:-1], *options]
            expected = repo.call(repo.git, args)[:2]
            disk_only = options == ['--batch-check=%(objectsize:disk)'] and mode in ('offset', 'v2')
            assert expected[0] == (0 if disk_only else 128), (mode, args, expected)
            code, output, err = repo.call(tool, args)
            assert code == expected[0], (mode, args, code, err)
            if not disk_only:
                assert output == expected[1], (mode, args, output, expected)
    assert verification_image(repo) == before
    path.unlink()
    saved.rename(path)
    if mode in ('frame', 'frame-peer', 'truncated'):
        pack.unlink()
        pack.write_bytes(original)
    assert repo.call(tool, check)[:2] == (0, healthy)
    git('fsck', '--strict', '--full')


def log_row(old, new, time=b'1700000000'):
    return old + b' ' + new + b' Test <test@example.org> ' + time + b' +0000\tmessage\n'


def check_fsck_log(repo, tool, case):
    mode = case.removeprefix('fsck-log-')
    seed(repo)
    git = repo.setup
    files = git('rev-parse', '--show-ref-format').strip() == b'files'
    width = len(git('rev-parse', 'HEAD').strip())
    null, missing, other = (digit * width for digit in (b'0', b'1', b'2'))
    row = log_row(null, missing)
    broken = b'invalid entry\n'
    # A skipped record must not stop iteration or supply either endpoint.
    suffix, wanted = {
        'bad': (broken, []),
        'tail': (row[:-1], []),
        'fragment': (missing[:7] + b'\n' + row, [missing]),
        'before': (row + broken, [missing]),
        'after': (broken + row, [missing]),
        'old': (broken + log_row(missing, null), [missing]),
        'pair': (broken + log_row(missing, other) + broken, [missing, other]),
        'middle': (row + broken + log_row(null, other), [missing, other]),
        'old-hex': (b'x' + row[1:], []),
        'new-hex': (row.replace(missing, b'z' * width), []),
        'separator': (row.replace(b' ', b'\t', 1), []),
        'open': (row.replace(b'<', b' '), [missing]),
        'close': (row.replace(b'>', b' '), []),
        'first': (row.replace(b'Test', b'Test>'), []),
        'zone': (row.replace(b'+0000', b'+010'), []),
        'sign': (row.replace(b'+0000', b' 0000'), []),
        'tab': (row.replace(b'\t', b' '), [missing]),
        'nul': (row.replace(b'message', b'a\0b'), [missing]),
        'zero': (log_row(missing, other, b'0'), []),
        'signed': (log_row(null, missing, b'+1700000000'), [missing]),
        'future': (log_row(missing, other, b'4102444800'), []),
        'negative': (log_row(missing, other, b'-1'), []),
        'overflow': (log_row(missing, other, b'18446744073709551616'), []),
        'resume': (log_row(missing, null, b'4102444800') + broken + log_row(null, other), [other]),
        'stash': (broken + row, [missing]),
        'branch': (broken + row, [missing]),
        'linked': (broken + row, [missing]),
    }[mode]
    # Files beside a reftable are decoys, never an alternate log source.
    if not files:
        wanted = []
    directory = repo.root / '.git'
    if mode == 'stash':
        git('update-ref', '--create-reflog', 'refs/stash', 'HEAD')
    if mode == 'linked':
        git('worktree', 'add', '-q', '--detach', '../linked', 'HEAD')
        directory = directory / 'worktrees/linked'
    ref = {'stash': 'refs/stash', 'branch': 'refs/heads/main'}.get(mode, 'HEAD')
    label = ('worktrees/linked/' if mode == 'linked' else '') + ref
    path = directory / 'logs' / ref
    path.parent.mkdir(parents=True, exist_ok=True)
    original = path.read_bytes() if files else b''
    path.write_bytes(original + suffix)
    before = verification_image(repo)
    for args in (['fsck', '--full'], ['fsck-objects', '--strict'], ['fsck', '--connectivity-only'],
                 ['fsck', '--no-full'], ['fsck', '--no-reflogs'], ['fsck', '--full', 'HEAD']):
        expected = repo.call(repo.git, args)
        ids = [] if args[-1] in ('--no-reflogs', 'HEAD') else wanted
        messages = [b'error: ' + label.encode() + b': invalid reflog entry ' + oid for oid in ids]
        assert expected[:2] == (2 if ids else 0, b''), (case, args, expected)
        assert expected[2].splitlines() == messages, (case, args, expected)
        actual = repo.call(tool, args)
        assert actual == expected, (case, args, expected, actual)
        assert verification_image(repo) == before
    if files:
        path.write_bytes(original)
    else:
        path.unlink()
    git('fsck', '--full', '--strict')


def check_fsck_log_labels(repo, tool, case):
    mode = case.removeprefix('fsck-label-')
    seed(repo)
    git = repo.setup
    git('worktree', 'add', '-q', '--detach', '../linked', 'HEAD')
    main = repo.root / '.git'
    linked = main / 'worktrees/linked'
    directory, ref = {
        'main': (main, 'HEAD'),
        'linked': (linked, 'HEAD'),
        'shared': (main, 'refs/heads/main'),
        'private': (linked, 'refs/worktree/test'),
    }[mode]
    width = len(git('rev-parse', 'HEAD').strip())
    missing = b'1' * width
    tree = git('mktree', '--missing', data=b'100644 blob ' + missing + b'\tbroken\n').strip()
    path = directory / 'logs' / ref
    path.parent.mkdir(parents=True, exist_ok=True)
    original = path.read_bytes() if path.exists() else None
    files = git('rev-parse', '--show-ref-format').strip() == b'files'
    # The earliest usable name wins even when a malformed row precedes it.
    path.write_bytes((original or b'') + b'invalid entry\n' + log_row(b'0' * width, tree)
                     + log_row(b'0' * width, tree, b'1700000001'))
    before = verification_image(repo)
    for cwd in ([], ['-C', '../linked']):
        prefix = ''
        if mode != 'shared':
            if cwd and directory == main:
                prefix = 'main-worktree/'
            elif not cwd and directory == linked:
                prefix = 'worktrees/linked/'
        for flags in (['--full'], ['--connectivity-only'], ['--no-reflogs']):
            args = [*cwd, 'fsck', '--name-objects', *flags]
            expected = repo.call(repo.git, args)
            if files and flags != ['--no-reflogs']:
                label = (prefix + ref + '@{1700000000}').encode()
                assert expected[0] == 2 and expected[1].count(label) == 3 and missing in expected[1], (case, args, expected)
            else:
                assert expected[:2] == (0, b'dangling tree ' + tree + b'\n'), (case, args, expected)
            actual = repo.call(tool, args)
            assert actual[:2] == expected[:2], (case, args, expected, actual)
            assert verification_image(repo) == before
    if original is None:
        path.unlink()
    else:
        path.write_bytes(original)
    (main / 'objects' / tree[:2].decode() / tree[2:].decode()).unlink()
    git('fsck', '--full', '--strict')


def check_fsck_saved_stage(repo, tool, case):
    mode = case.removeprefix('fsck-stage-')
    seed(repo)
    git = repo.setup
    link = mode.endswith('link')
    saved = git('hash-object', '-w', '--stdin', data=b'saved conflict version').strip()
    spare = git('hash-object', '-w', '--stdin', data=b'not in the index').strip()
    paths = [repo.root / '.git/objects' / oid[:2].decode() / oid[2:].decode() for oid in (saved, spare)]
    for path in paths:
        os.utime(path, (1500000000, 1500000000))
    prefix = []
    if mode.startswith('linked-'):
        git('worktree', 'add', '-q', '--detach', 'other', 'HEAD')
        prefix = ['-C', 'other']
    stage = b'120000' if link else b'100644'
    git(*prefix, 'update-index', '--index-info', data=stage + b' ' + saved + b' 3\tresolved\n')
    git(*prefix, 'update-index', '--force-remove', 'resolved')
    undo = git(*prefix, 'ls-files', '--resolve-undo')
    assert saved in undo and saved not in git(*prefix, 'ls-files', '--stage')
    backup = repo.root / 'saved'
    for absent in (False, True):
        if absent:
            paths[0].rename(backup)
        before = verification_image(repo)
        for flag in ('--full', '--connectivity-only', '--no-full'):
            args = ['fsck', flag, '--name-objects']
            expected = repo.call(repo.git, args)
            assert expected[0] == (8 if absent and not link else 0), (case, args, expected)
            assert spare in expected[1] and (saved in expected[1]) == (link and not absent), expected
            actual = repo.call(tool, args)
            assert actual[:2] == expected[:2], (case, args, expected, actual)
            if absent and not link:
                assert b'resolve-undo' in actual[2] and saved in actual[2], actual
            assert verification_image(repo) == before
    backup.rename(paths[0])
    # fsck ignores saved symlink stages. Native retention is deliberately
    # conservative: diagnostics must not remove them from the prune root set.
    if not link or tool != repo.git:
        candidate(repo, tool, 'prune', '--expire=now')
        assert paths[0].exists() and not paths[1].exists()
        candidate(repo, tool, 'repack', '-adn')
        assert git('cat-file', 'blob', saved.decode()) == b'saved conflict version'
        assert git(*prefix, 'ls-files', '--resolve-undo') == undo
    git('fsck', '--full', '--strict')


def check_fsck_index_promise(repo, tool, case):
    mode = case.removeprefix('fsck-promise-')
    seed(repo)
    git = repo.setup
    repo.write('dir/file', b'nested')
    git('add', 'dir')
    git('commit', '-qm', 'subdir')
    tip, tree, sub, blob = git('rev-parse', 'HEAD', 'HEAD^{tree}', 'HEAD:dir', 'HEAD:a').splitlines()
    objects = repo.root / '.git/objects'
    undo = mode.startswith('undo')
    if undo:
        # Resolve an index conflict without modifying the saved stage objects.
        file_mode = b'120000' if mode == 'undo-link' else b'100755' if mode == 'undo-exec' else b'100644'
        stages = (1, 2, 3) if mode == 'undo-repeat' else (2,)
        rows = b''.join(file_mode + b' ' + blob + b' %d\tconflict\n' % stage for stage in stages)
        git('update-index', '--index-info', data=rows)
        git('update-index', '--force-remove', 'conflict')
        if mode != 'undo-entry':
            git('update-index', '--force-remove', 'a')
        assert git('ls-files', '--resolve-undo').count(blob) == len(stages)
    if mode == 'invalidated':
        # The root is invalidated but the nested cache tree is still valid.
        git('update-index', '--force-remove', 'a')
    missing = {
        'root': [tree], 'sub': [sub], 'both': [tree, sub], 'invalidated': [sub],
        'root-blob': [tree, blob], 'complete': [], 'undo-present': [],
    }.get(mode, [blob])
    members = [oid for oid in (tip, tree, sub) if oid not in missing]
    pack = git('pack-objects', '.git/objects/pack/pack', data=b'\n'.join(members) + b'\n').strip().decode()
    git('prune-packed')
    repo.write(f'.git/objects/pack/pack-{pack}.promisor', b'')
    git('config', 'remote.origin.promisor', 'true')
    git('config', 'remote.origin.partialclonefilter', 'blob:none')
    saved = []
    for oid in missing:
        name = oid.decode()
        path = objects / name[:2] / name[2:]
        backup = repo.root / name
        path.rename(backup)
        saved.append((path, backup))
    before = verification_image(repo)
    required = mode not in ('blob', 'complete', 'undo-link', 'undo-present')
    for flag in ('--full', '--connectivity-only', '--no-full'):
        for extra in ([], ['--name-objects', '--unreachable']):
            args = ['fsck', flag, *extra]
            expected = repo.call(repo.git, args)
            status = 10 if mode == 'root-blob' else 8 if required else 0
            assert expected[0] == status, (case, args, expected)
            actual = repo.call(tool, args)
            assert actual[:2] == expected[:2], (case, args, expected, actual)
            if required:
                source = b'resolve-undo' if undo else b'cache-tree'
                for result in (expected, actual):
                    assert missing[0] in result[2] and source in result[2], (case, args, result)
                    if mode == 'both':
                        assert sub not in result[2], result
            assert verification_image(repo) == before
    for path, backup in saved:
        backup.rename(path)
    git('fsck', '--full', '--strict')
    candidate(repo, tool, 'fsck', '--full', '--strict')


def check_fsck_log_retention(repo, tool, case):
    mode = case.removeprefix('fsck-retain-')
    seed(repo)
    git = repo.setup
    head = git('rev-parse', 'HEAD').strip()
    extra = git('commit-tree', 'HEAD^{tree}', data=b'only in the log\n').strip()
    loose = repo.root / '.git/objects' / extra[:2].decode() / extra[2:].decode()
    os.utime(loose, (1500000000, 1500000000))
    files = git('rev-parse', '--show-ref-format').strip() == b'files'
    if not files:
        git('update-ref', 'refs/heads/main', extra.decode())
        git('update-ref', 'refs/heads/main', head.decode())
    path = repo.root / '.git/logs' / ('HEAD' if mode == 'head' else 'refs/heads/main')
    path.parent.mkdir(parents=True, exist_ok=True)
    original = path.read_bytes() if files else b''
    future = log_row(head, extra, b'4102444800')
    path.write_bytes(original + future)
    # Snapshot time bounds fsck only. Even a future timestamp protects the object.
    for args in (['fsck', '--full'], ['fsck', '--unreachable'], ['prune', '-n', '--expire=now']):
        expected = repo.call(repo.git, args)
        assert expected[0] == 0 and (extra in expected[1]) == (files and args[0] == 'fsck'), (args, expected)
        assert repo.call(tool, args)[:2] == expected[:2]
    assert extra in pack_members(repo, tool, '--reflog')
    # An equally old unprotected object proves that pruning is not a no-op.
    spare = git('hash-object', '-w', '--stdin', data=b'unreferenced').strip()
    discard = repo.root / '.git/objects' / spare[:2].decode() / spare[2:].decode()
    os.utime(discard, (1500000000, 1500000000))
    path.write_bytes(original + b'invalid entry\n' + log_row(head, extra))
    before = verification_image(repo)
    dangling = b'dangling blob ' + spare + b'\n'
    assert repo.call(repo.git, ['fsck', '--full'])[:2] == (0, dangling)
    assert repo.call(tool, ['fsck', '--full'])[:2] == (0, dangling)
    if files and tool != repo.git:
        for args in (['pack-objects', '--stdout', '--reflog'], ['repack', '-adn'], ['prune', '--expire=now']):
            code, out, err = repo.call(tool, args)
            assert code == 128 and not out and b'invalid reflog line' in err, (case, args, code, err)
            assert verification_image(repo) == before
    assert verification_image(repo) == before
    if files:
        path.write_bytes(original + future)
    else:
        path.unlink()
    candidate(repo, tool, 'prune', '--expire=now')
    assert not discard.exists() and loose.is_file()
    candidate(repo, tool, 'repack', '-adn')
    assert not loose.exists() and git('cat-file', '-t', extra.decode()) == b'commit\n'
    if files:
        path.write_bytes(original + log_row(head, extra))
    assert extra in pack_members(repo, tool, '--reflog')
    git('fsck', '--full', '--strict')


def check_fsck_recovery(repo, tool, case):
    mode = case.removeprefix('fsck-recovery-')
    seed(repo)
    git = repo.setup
    git('repack', '-adn')
    directory = repo.root / '.git/objects/pack'
    body = b'contents\0' * 1025 if mode != 'empty' else b''
    if mode == 'commit':
        oid = git('commit-tree', 'HEAD^{tree}', '-m', 'recover commit').strip()
    else:
        oid = git('hash-object', '-w', '--stdin', data=body).strip()
    name = git('pack-objects', '.git/objects/pack/pack', data=oid + b'\n').strip().decode()
    git('prune-packed')
    pack = directory / f'pack-{name}.pack'
    if mode == 'peer':
        alias = directory / ('pack-' + '2' * len(oid) + '.pack')
        for suffix in ('.pack', '.idx'):
            shutil.copyfile(pack.with_suffix(suffix), alias.with_suffix(suffix))
        os.utime(alias, (1700000000, 1700000000))
    if mode in ('peer', 'unknown'):
        saved = repo.root / 'saved.pack'
        pack.rename(saved)
        raw = saved.read_bytes()
        pack.write_bytes(raw[:-1] + bytes([raw[-1] ^ 1]))
        os.utime(pack, (1700000100, 1700000100))
    group = 'commit' if mode == 'commit' else 'other'
    target = repo.root / '.git/lost-found' / group / oid.decode()
    kind = mode.encode() if mode in ('commit', 'unknown') else b'blob'
    expected = body if kind == b'blob' else oid + b'\n'
    args = ['fsck', '--lost-found', '--connectivity-only' if mode in ('unknown', 'peer') else '--full']
    for attempt in range(2):
        code, out, err = repo.call(tool, args)
        assert (code, out) == (0, b'dangling ' + kind + b' ' + oid + b'\n'), (case, code, out, err)
        assert target.read_bytes() == expected
        if attempt and tool != repo.git:
            assert verification_image(repo) == before
        before = verification_image(repo)
    if tool != repo.git:
        for disputed in (expected + b'x', expected[:-1], b'x' + expected[1:], body if mode == 'unknown' else oid + b'\n'):
            if disputed == expected:
                continue
            target.write_bytes(disputed)
            before = verification_image(repo)
            assert repo.call(tool, args)[0] == 128
            assert verification_image(repo) == before
        target.unlink()
        neighbor = repo.root / 'neighbor'
        neighbor.write_bytes(expected)
        target.symlink_to(neighbor)
        before = verification_image(repo)
        assert repo.call(tool, args)[0] == 128 and target.is_symlink() and verification_image(repo) == before
        target.unlink()
        os.mkfifo(target)
        inode = target.stat().st_ino
        p = subprocess.run([tool, *args], cwd=repo.root, env=repo.env, capture_output=True, timeout=10)
        assert p.returncode == 128 and target.stat().st_ino == inode
        target.unlink()
    if mode in ('peer', 'unknown'):
        pack.unlink()
        saved.rename(pack)
    git('fsck', '--full', '--strict')


def check_fsck_inventory(repo, tool, case):
    mode = case.removeprefix('fsck-inventory-')
    seed(repo)
    git = repo.setup
    head, tree, blob = git('rev-parse', 'HEAD', 'HEAD^{tree}', 'HEAD:a').splitlines()
    selected = {'tip': [head], 'tree': [tree], 'both': [head, tree], 'loose': []}[mode.split('-')[0]]
    if selected:
        git('pack-objects', '.git/objects/pack/pack', data=b'\n'.join(selected) + b'\n')
        git('prune-packed')
    cache = mode.endswith('-cache')
    if not cache:
        (repo.root / '.git/index').unlink()
    leaf = repo.root / '.git/objects' / blob[:2].decode() / blob[2:].decode()
    for missing in (False, True):
        if missing:
            leaf.rename(repo.root / 'saved-blob')
        before = verification_image(repo)
        for flags in (['--no-full', '--no-reflogs'], ['--no-full'], ['--full'], ['--connectivity-only']):
            args = ['fsck', *flags]
            expected = repo.call(repo.git, args)
            if flags[0] == '--no-full' and not cache and selected:
                output = b''
                if tree not in selected:
                    output = b'dangling tree ' + tree + b'\n'
                elif not missing:
                    output = b'dangling blob ' + blob + b'\n'
                assert expected[:2] == (2 if head in selected and len(flags) == 1 else 0, output), (mode, flags, expected)
            elif flags[0] != '--no-full':
                assert expected[0] == (2 if missing else 0), (mode, flags, expected)
            actual = repo.call(tool, args)
            assert actual[:2] == expected[:2], (mode, missing, flags, expected, actual)
            assert verification_image(repo) == before
    (repo.root / 'saved-blob').rename(leaf)
    git('fsck', '--strict', '--full')


def check_fsck_entry(repo, tool, case):
    kind, mode = case.removeprefix('fsck-entry-').split('-')
    seed(repo)
    git = repo.setup
    if kind == 'tag':
        git('tag', '-a', 'release', '-m', 'annotated')
    if mode == 'hash':
        git('config', 'pack.compression', '0')
    git('repack', '-adn')
    directory = repo.root / '.git/objects/pack'
    pack, = directory.glob('*.pack')
    ids = {row.split()[1].decode(): row.split()[0] for row in git('cat-file', '--batch-all-objects', '--batch-check').splitlines()}
    target = ids[kind]
    offsets = {row.split()[1]: int(row.split()[0]) for row in git('show-index', data=pack.with_suffix('.idx').read_bytes()).splitlines()}
    if mode in ('flat', 'layer', 'peer'):
        git('multi-pack-index', 'write', *(['--incremental'] if mode == 'layer' else []))
    if mode == 'peer':
        alias = directory / ('pack-' + '1' * len(target) + '.pack')
        for suffix in ('.pack', '.idx'):
            shutil.copyfile(pack.with_suffix(suffix), alias.with_suffix(suffix))
        os.utime(alias, (1700000000, 1700000000))
    elif mode == 'loose':
        data = git('cat-file', kind, target.decode())
        loose = directory.parent / target[:2].decode() / target[2:].decode()
        loose.parent.mkdir(exist_ok=True)
        loose.write_bytes(zlib.compress(f'{kind} {len(data)}\0'.encode() + data))
    elif mode == 'noindex':
        (repo.root / '.git/index').unlink()
    elif mode == 'orphan':
        git('update-ref', '-d', 'refs/heads/main')
        git('reflog', 'expire', '--expire=all', '--all')
        (repo.root / '.git/index').unlink()
    saved = repo.root / 'saved.pack'
    pack.rename(saved)
    raw = bytearray(saved.read_bytes())
    offset = offsets[target]
    assert 1 <= (raw[offset] >> 4) & 7 <= 4
    if mode == 'type':
        raw[offset] &= 0x8f
    else:
        while raw[offset] & 128:
            offset += 1
        if mode == 'hash':
            start = offset + 1
            decoder = zlib.decompressobj()
            data = bytearray(decoder.decompress(raw[start:]))
            data[-1] ^= 1
            replacement = zlib.compress(data, 0)
            assert decoder.eof and len(replacement) == len(raw) - start - len(decoder.unused_data)
            raw[start:start + len(replacement)] = replacement
        else:
            raw[offset + (3 if mode == 'body' else 1)] ^= 1
    pack.write_bytes(raw)
    os.utime(pack, (1700000100, 1700000100))
    before = verification_image(repo)
    for flags in (['--full'], ['--full', '--strict'], ['--connectivity-only'], ['--no-full']):
        args = ['fsck', *flags]
        expected = repo.call(repo.git, args)
        required = kind != 'blob' and mode not in ('peer', 'loose', 'orphan')
        if mode == 'noindex' and kind == 'tree':
            required = flags[0] == '--connectivity-only'
        if mode == 'hash':
            assert expected[0] != 128 and (expected[0] != 0 or kind == 'blob'), (case, flags, expected)
        elif required or (mode == 'orphan' and kind != 'blob' and flags[0] == '--connectivity-only'):
            assert expected[:2] == (128, b'') and target in expected[2], (case, flags, expected)
        elif flags[0] == '--full':
            assert expected[0] == 1, (case, flags, expected)
        elif flags[0] == '--connectivity-only':
            assert expected[0] == 0, (case, flags, expected)
        actual = repo.call(tool, args)
        assert actual[:2] == expected[:2], (case, flags, expected[:2], actual)
        assert verification_image(repo) == before
    pack.unlink()
    saved.rename(pack)
    git('fsck', '--strict', '--full')
    candidate(repo, tool, 'fsck', '--strict', '--full')


def check_fsck_delta(repo, tool, case):
    layout, damage = case.removeprefix('fsck-delta-').split('-')
    seed(repo)
    git = repo.setup
    ids = [git('rev-parse', 'HEAD').strip()]
    tree = git('rev-parse', 'HEAD^{tree}').strip()
    for i in range(3):
        ids.append(git('commit-tree', tree.decode(), '-p', ids[-1].decode(), data=f'next {i}\n'.encode()).strip())
    git('update-ref', 'refs/heads/main', ids[-1].decode())
    blob = git('ls-tree', 'HEAD').split()[2]
    ids.extend([tree, blob])
    # Include both a chain and a sibling. The last commit refers to a later
    # base in the forward layout, even though its parent is an earlier delta.
    order = [3, 2, 1, 0, 4, 5] if layout == 'forward' else list(range(6))
    offsets = {'ofs': {1, 2, 3}, 'mixed': {1, 3}}.get(layout, set())
    raw = literal_delta_pack(repo, ids, order, {1: 0, 2: 1, 3: 1}, offsets)
    git('index-pack', '--stdin', data=raw)
    git('prune-packed')
    git('fsck', '--full', '--strict')
    pack, = (repo.root / '.git/objects/pack').glob('*.pack')
    positions = {row.split()[1]: int(row.split()[0]) for row in git('show-index', data=pack.with_suffix('.idx').read_bytes()).splitlines()}
    if damage == 'peer':
        alias = pack.with_name('pack-' + '1' * len(blob) + '.pack')
        for suffix in ('.pack', '.idx'):
            shutil.copyfile(pack.with_suffix(suffix), alias.with_suffix(suffix))
            os.utime(alias.with_suffix(suffix), (1700000000, 1700000000))
    elif damage == 'loose':
        data = git('cat-file', 'commit', ids[3].decode())
        path = pack.parent.parent / ids[3][:2].decode() / ids[3][2:].decode()
        path.parent.mkdir(exist_ok=True)
        path.write_bytes(zlib.compress(f'commit {len(data)}\0'.encode() + data))
    elif damage in ('flat', 'layer'):
        git('multi-pack-index', 'write', *(['--incremental'] if damage == 'layer' else []))
    row = 'tip' if damage in ('peer', 'loose', 'flat', 'layer') else damage
    target = ids[('base', 'middle', 'sibling', 'tip', 'tree', 'blob').index(row)]
    pos = positions[target]
    entry = (raw[pos] >> 4) & 7
    while raw[pos] & 128:
        pos += 1
    pos += 1
    if entry == 7:
        pos += len(target) // 2
    elif entry == 6:
        while raw[pos] & 128:
            pos += 1
        pos += 1
    assert raw[pos] == 0x78
    saved = repo.root / 'original.pack'
    pack.rename(saved)
    pack.write_bytes(raw[:pos] + bytes([raw[pos] ^ 1]) + raw[pos + 1:])
    os.utime(pack, (1700000100, 1700000100))
    before = verification_image(repo)
    for flags in (['--full'], ['--full', '--strict'], ['--connectivity-only'], ['--no-full']):
        args = ['fsck', *flags]
        expected = repo.call(repo.git, args)
        assert expected[0] in (0, 1, 2, 128), (case, flags, expected)
        if flags[0] == '--full':
            assert expected[0] == (1 if damage in ('blob', 'sibling', 'loose', 'peer') else 128), (case, flags, expected)
        actual = repo.call(tool, args)
        assert actual[:2] == expected[:2], (case, flags, expected[:2], actual)
        assert verification_image(repo) == before
    pack.unlink()
    saved.rename(pack)
    git('fsck', '--full', '--strict')
    candidate(repo, tool, 'fsck', '--full', '--strict')


def check_fsck_frame(repo, tool, case):
    damage, source = case.removeprefix('fsck-frame-').split('-')
    seed(repo)
    git = repo.setup
    git('repack', '-adn')
    directory = repo.root / '.git/objects/pack'
    pack, = directory.glob('*.pack')
    head = git('rev-parse', 'HEAD').strip()
    tree = git('rev-parse', 'HEAD^{tree}').strip()
    if source in ('flat', 'layer', 'sole', 'loose', 'disabled'):
        flags = ['--incremental'] if source == 'layer' else []
        git('multi-pack-index', 'write', *flags)
    if source == 'disabled':
        git('config', 'core.multiPackIndex', 'false')
    if source == 'loose':
        for row in git('cat-file', '--batch-all-objects', '--batch-check').splitlines():
            oid, kind, _ = row.decode().split()
            data = git('cat-file', kind, oid)
            path = directory.parent / oid[:2] / oid[2:]
            path.parent.mkdir(exist_ok=True)
            path.write_bytes(zlib.compress(row.split(b' ', 1)[1] + b'\0' + data))
    elif source not in ('alone', 'sole'):
        alias = directory / ('pack-' + '1' * len(head) + '.pack')
        for suffix in ('.pack', '.idx'):
            shutil.copyfile(pack.with_suffix(suffix), alias.with_suffix(suffix))
        os.utime(alias, (1700000100, 1700000100))
    saved = repo.root / 'saved.pack'
    pack.rename(saved)
    data = bytearray(saved.read_bytes())
    if damage == 'short':
        del data[10:]
    elif damage == 'append':
        data += b'broken'
    else:
        data[{'signature': 0, 'version': 7, 'count': 11, 'trailer': -1}[damage]] ^= 4
    pack.write_bytes(data)
    stamp = 1700000000 if source == 'older' else 1700000200
    os.utime(pack, (stamp, stamp))
    before = verification_image(repo)
    alone = source in ('alone', 'sole')
    for flags in (['--full'], ['--full', '--strict'], ['--no-full'], ['--connectivity-only'],
                  ['--connectivity-only', '--no-dangling'], ['--connectivity-only', '--name-objects'],
                  ['--connectivity-only', '--no-reflogs']):
        args = ['fsck', *flags]
        expected = repo.call(repo.git, args)
        if flags[0] == '--connectivity-only':
            output = b'dangling unknown ' + tree + b'\n' if alone and '--no-dangling' not in flags else b''
            if alone and '--no-reflogs' in flags:
                assert sorted(expected[1].splitlines()) == sorted(b'dangling unknown ' + oid for oid in (head, tree))
            else:
                assert expected[:2] == (10 if alone else 0, output), (case, flags, expected)
        elif flags[0] == '--full':
            assert expected[0] == (11 if alone else 1), (case, flags, expected)
        actual = repo.call(tool, args)
        assert actual[:2] == expected[:2], (case, flags, expected[:2], actual)
        assert verification_image(repo) == before
    pack.unlink()
    saved.rename(pack)
    git('fsck', '--full', '--strict')
    candidate(repo, tool, 'fsck', '--full', '--strict')


def check_sidecar_scope(repo, tool, case):
    layout, damage = case.removeprefix('sidecar-scope-').split('-')
    seed(repo)
    git = repo.setup
    git('-c', 'pack.writeReverseIndex=true', 'repack', '-adn',
        '--write-bitmap-index' if layout == 'pack' else '--no-write-bitmap-index')
    directory = repo.root / '.git/objects/pack'
    per_pack = layout in ('pack', 'reverse')
    if not per_pack:
        git('multi-pack-index', 'write', '--bitmap', *([] if layout == 'flat' else ['--incremental']))
    sidecar, = directory.rglob('*.rev' if layout == 'reverse' else '*.bitmap')
    if layout in ('base', 'tip'):
        git('commit', '--allow-empty', '-m', 'second layer')
        git('repack', '-dn')
        git('multi-pack-index', 'write', '--incremental', '--bitmap')
        other, = (p for p in directory.rglob('*.bitmap') if p != sidecar)
        if layout == 'tip':
            sidecar = other
    git('fsck', '--full', '--strict')
    saved = repo.root / 'original.sidecar'
    sidecar.rename(saved)
    data = bytearray(saved.read_bytes())
    if damage == 'directory':
        sidecar.mkdir()
    elif damage == 'link':
        sidecar.symlink_to(saved)
    elif damage != 'missing':
        if damage == 'short':
            data = data[:4]
        else:
            data[8 if damage == 'body' else -1] ^= 1
        sidecar.write_bytes(data)
    before = verification_image(repo)
    active = layout != 'base' and damage not in ('missing', 'link')
    for args in (['multi-pack-index', 'verify'], ['multi-pack-index', 'verify', '--progress'],
                 ['fsck', '--full'], ['fsck-objects', '--no-full'], ['fsck', '--connectivity-only'],
                 ['-c', 'core.multiPackIndex=false', 'fsck', '--full']):
        expected = repo.call(repo.git, args)
        if args[0] == 'multi-pack-index' or args[-1] == '--connectivity-only':
            assert expected[:2] == (0, b''), (case, args, expected)
        elif args[-1] == '--full':
            checked = active and (args[0] != '-c' or per_pack)
            # Reverse indexes are size-checked before mapping. A directory's
            # size varies by filesystem and can equal the expected file size.
            mapped = damage == 'directory' and (layout != 'reverse' or sidecar.stat().st_size == len(data))
            status = (128 if mapped else 1) if checked else 0
            assert expected[:2] == (status, b''), (case, args, expected)
        actual = repo.call(tool, args)
        assert actual[:2] == expected[:2], (case, args, expected, actual)
        if b'invalid checksum' in expected[2]:
            # Git names the owning .pack for reverse-index checksum failures.
            name = sidecar.stem if layout == 'reverse' else sidecar.name
            assert name.encode() in actual[2] and b'invalid checksum' in actual[2], (case, args, actual)
        assert verification_image(repo) == before
    if damage == 'directory':
        sidecar.rmdir()
    elif damage != 'missing':
        sidecar.unlink()
    saved.rename(sidecar)
    candidate(repo, tool, 'multi-pack-index', 'verify')
    git('fsck', '--full', '--strict')


def check_chain_inspection(repo, tool, case):
    mode = case.removeprefix('chain-inspect-')
    seed(repo)
    git = repo.setup
    packs = repo.root / '.git/objects/pack'
    directory = packs / 'multi-pack-index.d'
    chain = directory / 'multi-pack-index-chain'
    for i in range(2):
        if i:
            git('commit', '--allow-empty', '-qm', 'second layer')
        git('repack', '-dn')
        git('multi-pack-index', 'write', '--incremental', '--bitmap')
    git('multi-pack-index', 'verify')
    git('fsck', '--full', '--strict')
    raw = chain.read_bytes()
    first, last = raw.splitlines(keepends=True)
    width = len(first) - 1
    missing = b'1' * width + b'\n'
    invalid = b'z' * width + b'\n'
    assert missing not in raw
    # A single active bitmap distinguishes prefix verification from treating
    # any incomplete chain as empty, or silently skipping over a missing layer.
    active = {
        'empty': (b'', None),
        'short': (b'bad\n', None),
        'no-lf': (first[:-1], None),
        'cut': (raw[:-1], first),
        'fragment': (first + last[:8], first),
        'tail': (raw + b'z', last),
        'blank': (b'\n' + raw, None),
        'invalid': (invalid + last, None),
        'invalid-tip': (first + invalid, first),
        'missing': (missing + last, None),
        'missing-tip': (first + missing, first),
        'gap': (first + missing + last, first),
        'upper': (raw.upper(), last),
        'suffix': (first[:-1] + b' ignored\n' + last, last),
        'crlf': (raw.replace(b'\n', b'\r\n'), last),
    }
    saved = repo.root / 'saved.midx'
    if mode in active:
        content, tip = active[mode]
        chain.write_bytes(content)
    elif mode == 'directory':
        chain.rename(saved)
        chain.mkdir()
        tip = None
    else:
        damage, position = mode.split('-')
        layer = first if position == 'base' else last
        tip = None if position == 'base' else first
        path = directory / ('multi-pack-index-' + layer.strip().decode() + '.midx')
        path.rename(saved)
        if damage == 'small':
            path.write_bytes(b'MIDX')
        elif damage == 'hash':
            damaged = bytearray(saved.read_bytes())
            damaged[5] = 255
            path.write_bytes(damaged)
        else:
            assert damage == 'lost'
    expected_warning = None
    if mode in ('invalid', 'invalid-tip', 'blank'):
        expected_warning = b'invalid multi-pack-index chain'
    elif mode in ('gap', 'missing', 'missing-tip') or mode.startswith(('lost-', 'small-', 'hash-')):
        expected_warning = b'unable to find all multi-pack index files'
    elif mode == 'short':
        expected_warning = b'chain file too small'
    for row in (None, first, last):
        if row:
            bitmap = directory / ('multi-pack-index-' + row.strip().decode() + '.bitmap')
            original = bitmap.read_bytes()
            bitmap.chmod(0o600)
            bitmap.write_bytes(original[:-1] + bytes([original[-1] ^ 1]))
        before = verification_image(repo)
        for args in (['multi-pack-index', 'verify'], ['fsck', '--full']):
            expected = repo.call(repo.git, args)
            status = int(args[0] == 'fsck' and row is not None and row == tip)
            assert expected[:2] == (status, b''), (case, args, row, expected)
            actual = repo.call(tool, args)
            assert actual[:2] == expected[:2], (case, args, row, expected, actual)
            if status:
                assert bitmap.name.encode() in actual[2] and b'invalid checksum' in actual[2], actual
            if expected_warning and args[0] == 'multi-pack-index':
                assert expected_warning in expected[2] and expected_warning in actual[2], (case, expected, actual)
            assert verification_image(repo) == before
        if row:
            bitmap.write_bytes(original)
    if tool != repo.git and mode != 'upper':
        # A readable prefix is not permission to retire the chain or append to it.
        before = verification_image(repo)
        for flags in ([], ['--incremental']):
            code, out, err = repo.call(tool, ['multi-pack-index', 'write', *flags])
            assert code == 128 and not out and err, (case, flags, code, out, err)
            assert verification_image(repo) == before
    if mode in active:
        chain.write_bytes(raw)
    elif mode == 'directory':
        chain.rmdir()
        saved.rename(chain)
    else:
        saved.replace(path)
    candidate(repo, tool, 'multi-pack-index', 'verify')
    git('fsck', '--full', '--strict')


def check_midx_frame(repo, tool, case):
    mode = case.removeprefix('midx-frame-')
    seed(repo)
    git = repo.setup
    git('repack', '-adn')
    directory = repo.root / '.git/objects/pack'
    pack, = directory.glob('*.pack')
    flags = ['--incremental'] if mode in ('base', 'tip') else []
    if flags:
        git('multi-pack-index', 'write', *flags)
    if mode in ('duplicate', 'unused'):
        alias = directory / ('pack-' + '1' * len(git('rev-parse', 'HEAD').strip()) + '.pack')
        for suffix in ('.pack', '.idx'):
            shutil.copyfile(pack.with_suffix(suffix), alias.with_suffix(suffix))
        flags.append('--preferred-pack=' + pack.name)
        if mode == 'unused':
            pack = alias
    if mode in ('base', 'tip', 'unindexed'):
        oid = git('hash-object', '-w', '--stdin', data=b'extra object')
        name = git('pack-objects', '.git/objects/pack/pack', data=oid).strip().decode()
        if mode != 'base':
            pack = directory / f'pack-{name}.pack'
        if mode == 'unindexed':
            flags = ['--stdin-packs']
    if mode == 'bitmap':
        flags.append('--bitmap')
    selection = b''
    if mode == 'unindexed':
        other, = [p for p in directory.glob('*.pack') if p != pack]
        selection = other.with_suffix('.idx').name.encode() + b'\n'
    git('multi-pack-index', 'write', *flags, data=selection)
    args = ['multi-pack-index', 'verify']
    git(*args)
    original = pack.read_bytes()
    data = bytearray(original)
    if mode == 'short':
        data = data[:10]
    elif mode == 'cut':
        data = data[:-5]
    elif mode == 'append':
        data += b'broken'
    else:
        data[{'signature': 0, 'version': 7, 'count': 11, 'body': 15}.get(mode, -1)] ^= 4
    saved = repo.root / 'saved.pack'
    pack.rename(saved)
    pack.write_bytes(data)
    before = verification_image(repo)
    expected = 0 if mode in ('body', 'unused', 'unindexed') else 1
    for flag in ([], ['--progress']):
        code, out, err = repo.call(tool, args + flag)
        assert (code, out) == (expected, b''), (mode, code, out, err)
        assert verification_image(repo) == before
    if mode == 'short' and tool != repo.git:
        pack.unlink()
        os.mkfifo(pack)
        inode = pack.stat().st_ino
        result = subprocess.run([tool, *args], cwd=repo.root, env=repo.env, capture_output=True, timeout=10)
        assert result.returncode == 1 and not result.stdout and pack.stat().st_ino == inode
    pack.unlink()
    saved.rename(pack)
    candidate(repo, tool, *args)
    git('fsck', '--strict', '--full')


def check_verify_queued(repo, tool, case):
    mode = case.removeprefix('verify-queued-')
    seed(repo)
    git = repo.setup
    bad_module = b'[submodule "sub"]\npath = -bad\n'
    bad_attr = b'x' * 2048 + b'\n'
    module = mode in ('module', 'module-wrong', 'multiple', 'in-pack', 'packed', 'skip', 'warn', 'ignore')
    body = bad_module if module else bad_attr
    invalid = git('hash-object', '-w', '--stdin', data=body).strip()
    if mode == 'packed':
        git('pack-objects', '.git/objects/pack/pack', data=invalid + b'\n')
        text = invalid.decode()
        (repo.root / '.git/objects' / text[:2] / text[2:]).unlink()
    missing = git('hash-object', '--stdin', data=b'missing').strip()
    target = invalid
    if mode in ('wrong', 'module-wrong'):
        target = git('rev-parse', 'HEAD^{tree}').strip()
    elif mode in ('absent', 'shared'):
        target = missing if mode == 'shared' else git('hash-object', '--stdin', data=b'absent').strip()
    trees = []

    def add(name, oid):
        raw = b'100644 ' + name + b'\0' + bytes.fromhex(oid.decode())
        trees.append(git('hash-object', '-w', '--literally', '-t', 'tree', '--stdin', data=raw))

    required = mode in ('strict', 'connected', 'strict-missing', 'connected-missing')
    if mode not in ('strict', 'connected', 'only'):
        add(b'.gitmodules', missing)
    add(b'.gitmodules' if module else b'.gitattributes', target)
    if mode == 'multiple':
        add(b'.gitattributes', git('hash-object', '-w', '--stdin', data=bad_attr).strip())
    extra = invalid + b'\n' if mode == 'in-pack' else b''
    data = git('pack-objects', '--stdout', '--window=0', data=b''.join(trees) + extra)
    if mode in ('delta', 'forward'):
        order = [0, 1] if mode == 'delta' else [1, 0]
        data = literal_delta_pack(repo, [oid.strip() for oid in trees], order, {1: 0}, set(), 'tree')
    repo.write('queued.pack', data)
    git('index-pack', '--rev-index', 'queued.pack')
    args = ['index-pack', '--threads=1', '--rev-index']
    valid = mode in ('warn', 'ignore', 'skip')
    flag = '--strict' if mode.startswith('strict') else '--fsck-objects'
    if mode.startswith('connected'):
        args.append('--check-self-contained-and-connected')
    if mode == 'skip':
        repo.write('skip', invalid + b'\n')
        flag += '=skipList=skip'
    elif mode in ('warn', 'ignore'):
        flag += '=gitmodulesPath=' + mode
    index_error = mode in ('checksum', 'reverse', 'no-index', 'short-index', 'other-index')
    if index_error:
        path = repo.root / ('queued.rev' if mode == 'reverse' else 'queued.idx')
        original = path.read_bytes()
        path.unlink()
        if mode == 'other-index':
            repo.write('other.pack', git('pack-objects', '--stdout', data=git('rev-parse', 'HEAD')))
            git('index-pack', 'other.pack')
            (repo.root / 'other.idx').rename(path)
        elif mode == 'short-index':
            path.write_bytes(b'bad')
        elif mode != 'no-index':
            path.write_bytes(original[:-1] + bytes([original[-1] ^ 1]))
    before = verification_image(repo)
    for verify in ('--verify', '--verify-stat-only', '--verify-stat'):
        command = [*args, verify, flag, 'queued.pack']
        expected, output, diagnostic = repo.call(repo.git, command)
        assert expected == (0 if valid else 128), (mode, command, expected, diagnostic)
        early = mode in ('in-pack', 'strict-missing', 'connected-missing', 'short-index', 'no-index')
        if early:
            assert not output, (mode, output)
        else:
            if not required and not index_error and mode != 'only':
                assert output.endswith(missing + b'\n'), (mode, output)
            else:
                assert missing + b'\n' not in output
            if verify != '--verify':
                assert b'non delta:' in output, (mode, output)
        code, out, err = repo.call(tool, command)
        assert (code, out) == (expected, output), (mode, command, code, out, expected, output, err)
        if mode == 'warn':
            assert b'gitmodulespath' in err.lower()
        assert verification_image(repo) == before
    if index_error:
        path.unlink(missing_ok=True)
        path.write_bytes(original)
    for tree in trees:
        text = tree.strip().decode()
        (repo.root / '.git/objects' / text[:2] / text[2:]).unlink()
    git('verify-pack', 'queued.pack')
    git('fsck', '--strict', '--full')


def check_index_modules(repo, tool, case):
    mode = case.removeprefix('index-modules-')
    seed(repo)
    git = repo.setup
    repo.env['GIT_NO_LAZY_FETCH'] = '1'
    bodies = [f'[submodule "s{i}"]\npath = s{i}\n'.encode() for i in range(12)]
    data, blobs, trees = missing_module_pack(repo, mode, bodies)
    directory = repo.root / '.git/objects/pack'
    for tree in trees:
        text = tree.strip().decode()
        (directory.parent / text[:2] / text[2:]).unlink()
    if mode.startswith('attributes'):
        tree = git('mktree', '--missing', data=b'100644 blob ' + blobs[0] + b'\t.gitattributes\n')
        data = git('pack-objects', '--stdout', data=tree)
        text = tree.strip().decode()
        (directory.parent / text[:2] / text[2:]).unlink()
    if mode in ('mixed', 'present', 'bad-config-present'):
        for i in ((1, 3, 5, 9) if mode == 'mixed' else range(12)):
            git('hash-object', '-w', '--stdin', data=bodies[i])
    named = mode in ('file', 'custom', 'named')
    stdin = mode not in ('file', 'custom')
    keep = mode in ('keep', 'marked-keep', 'partial-keep', 'adopt')
    marked = mode in ('marked', 'marked-keep', 'partial', 'partial-keep', 'bad-config', 'bad-config-present',
                      'attributes-marked', 'attributes-partial')
    partial = mode in ('partial', 'partial-keep', 'attributes-partial', 'remote')
    flag = '--fsck-objects'
    if mode in ('ignore', 'warn', 'error'):
        flag += '=gitmodulesMissing=' + mode
    if mode == 'attributes-ignore':
        flag += '=gitattributesMissing=ignore'
    if mode == 'skip':
        repo.write('skip', blobs[4] + b'\n')
        flag += '=skipList=skip'
    # A separate read-only Git scan supplies the precise report order, without a published pack.
    report = b''
    if not mode.startswith('attributes') and not (partial and marked):
        repo.write('oracle.pack', data)
        git('index-pack', 'oracle.pack')
        report = git('index-pack', '--threads=1', '--verify', flag, 'oracle.pack')
        if mode in ('stdin', 'delta', 'forward'):
            assert len(report.splitlines()) == 12 and set(report.splitlines()) == set(blobs)
        for path in repo.root.glob('oracle.*'):
            path.unlink()
    if mode == 'adopt':
        git('index-pack', '--stdin', data=data)
    if mode == 'corrupt':
        text = blobs[1].decode()
        path = directory.parent / text[:2] / text[2:]
        path.parent.mkdir(exist_ok=True)
        path.write_bytes(b'bad compressed object')
    if partial or mode.startswith('bad-config'):
        git('config', 'remote.origin.promisor', 'true' if partial else 'bad')
    checksum = data[-hashlib.new(repo.algo).digest_size:].hex()
    pack = repo.root / 'trees.pack' if named else directory / f'pack-{checksum}.pack'
    args = ['index-pack', '--threads=1', flag]
    if stdin:
        args.append('--stdin')
    else:
        pack.write_bytes(data)
    if keep:
        args.append('--keep=report')
    if marked:
        args.append('--promisor=report')
    if mode == 'custom':
        args.extend(['-o', 'other.idx'])
    if mode in ('strict', 'connected', 'fix', 'v1', 'end', 'no-rev'):
        args.append({'strict': '--strict', 'connected': '--check-self-contained-and-connected', 'fix': '--fix-thin',
                     'v1': '--index-version=1', 'end': '--report-end-of-input', 'no-rev': '--no-rev-index'}[mode])
    if named:
        args.append('trees.pack')
    tail = b'tail\0\xff' if mode in ('tail', 'keep', 'end', 'named') else b''
    before = verification_image(repo)
    code, out, err = repo.call(tool, args, data=data + tail if stdin else b'')
    if mode in ('strict', 'connected', 'corrupt', 'bad-config', 'bad-config-ordinary', 'attributes', 'attributes-marked'):
        assert code == 128, (mode, code, out, err)
        if tool != repo.git:
            assert not out and verification_image(repo) == before
        return
    prefix = (b'keep\t' if keep else b'pack\t') if stdin else b''
    expected = prefix + checksum.encode() + b'\n' + tail + report
    assert (code, out) == (0, expected), (mode, code, out, expected, err)
    if mode == 'end':
        assert err == b'\0', err
    if mode.startswith('bad-config') or partial:
        git('config', '--unset', 'remote.origin.promisor')
    assert pack.read_bytes() == data
    if mode == 'custom':
        assert not pack.with_suffix('.idx').exists() and not pack.with_suffix('.rev').exists()
        for suffix in ('.idx', '.rev'):
            (repo.root / ('other' + suffix)).rename(pack.with_suffix(suffix))
    assert pack.with_suffix('.idx').is_file()
    assert pack.with_suffix('.rev').exists() == (mode != 'no-rev')
    if mode == 'v1':
        assert not pack.with_suffix('.idx').read_bytes().startswith(b'\xfftOc')
    if mode == 'adopt' and tool != repo.git:
        assert all((path.stat().st_ino, path.read_bytes()) == image for path, image in before.items())
    for ext, enabled in (('.keep', keep), ('.promisor', marked)):
        path = pack.with_suffix(ext)
        assert path.exists() == enabled
        if enabled:
            assert path.read_bytes() == b'report\n'
    git('verify-pack', str(pack))
    installed = {path: (path.stat().st_ino, path.read_bytes()) for path in pack.parent.glob(pack.stem + '.*')}
    for body in bodies:
        git('hash-object', '-w', '--stdin', data=body)
    assert repo.call(tool, ['index-pack', '--verify', '--strict', str(pack)])[:2] == (0, b'')
    assert all((path.stat().st_ino, path.read_bytes()) == image for path, image in installed.items())
    git('fsck', '--full', '--strict')


def check_verify_links(repo, tool, case):
    mode = case.removeprefix('verify-links-')
    seed(repo)
    git = repo.setup
    head = git('rev-parse', 'HEAD')
    tree = git('rev-parse', 'HEAD^{tree}').strip()
    git('repack', '-adn')
    pack = repo.root / '.git/objects/pack'
    original, = pack.glob('*.pack')
    if mode == 'type':
        blob = git('rev-parse', 'HEAD:a').strip()
        body = git('cat-file', 'commit', 'HEAD').replace(tree, blob, 1)
        head = git('hash-object', '-w', '--literally', '-t', 'commit', '--stdin', data=body)
        tree = blob
    repo.write('commit.pack', git('pack-objects', '--stdout', data=head))
    if mode == 'type':
        name = head.strip().decode()
        (pack.parent / name[:2] / name[2:]).unlink()
    git('index-pack', 'commit.pack')
    if mode == 'loose':
        body = git('cat-file', 'tree', tree.decode())
        path = pack.parent / tree[:2].decode() / tree[2:].decode()
        path.parent.mkdir(exist_ok=True)
        path.write_bytes(zlib.compress(b'tree %d\0' % len(body) + body))
    elif not mode.endswith('missing'):
        digest = git('pack-objects', '.git/objects/pack/pack', data=tree + b'\n').strip().decode()
        peer = pack / ('pack-' + digest + '.pack')
        os.utime(peer, (1600000000, 1600000000))
        if mode == 'alternate':
            other = repo.root / 'other/pack'
            other.mkdir(parents=True)
            for path in pack.glob(peer.stem + '.*'):
                path.rename(other / path.name)
            (pack.parent / 'info/alternates').write_bytes(os.fsencode(other.parent) + b'\n')
    os.utime(original, (1650000000, 1650000000))
    victim = original if mode.startswith('frame') else original.with_suffix('.idx')
    raw = victim.read_bytes()
    victim.unlink()
    victim.write_bytes(raw[:7])
    before = verification_image(repo)
    for flag, expected in [('--strict', 0), ('--check-self-contained-and-connected', 1)]:
        args = ['index-pack', '--verify', flag, 'commit.pack']
        code, out, err = repo.call(tool, args)
        if mode.endswith('missing') or mode == 'type':
            expected = 128
        assert (code, out) == (expected, b''), (mode, flag, code, err)
        assert verification_image(repo) == before
    victim.unlink()
    victim.write_bytes(raw)
    git('fsck', '--full', '--strict')
    if mode == 'type':
        assert repo.call(tool, ['index-pack', '--verify', '--strict', 'commit.pack'])[0] == 128
    else:
        candidate(repo, tool, 'index-pack', '--verify', '--strict', 'commit.pack')


def check_verify_duplicate(repo, tool, case):
    catalog = case.startswith('verify-catalog-')
    mode = case.removeprefix('verify-catalog-' if catalog else 'verify-duplicate-')
    seed(repo)
    git = repo.setup
    head = git('rev-parse', 'HEAD').strip().decode()
    git('repack', '-adn')
    if mode == 'midx':
        git('multi-pack-index', 'write')
    directory = repo.root / '.git/objects'
    local, = (directory / 'pack').glob('*.pack')
    raw = local.read_bytes()
    for ext in ('.idx', '.pack'):
        shutil.copyfile(local.with_suffix(ext), repo.root / ('second' + ext))
    if mode.startswith('v1-'):
        local.with_suffix('.idx').unlink()
        git('index-pack', '--index-version=1', str(local))
    args = ['verify-pack', '-v', 'second.idx']
    if mode.startswith('index-'):
        flag = {'index-details': '--verify-stat', 'index-summary': '--verify-stat-only'}.get(mode, '--verify')
        args = ['index-pack', flag, 'second.pack']
        extra = {'index-strict': '--strict', 'index-fsck': '--fsck-objects', 'index-verbose': '-v',
                 'index-reverse': '--rev-index', 'index-connected': '--check-self-contained-and-connected'}
        if mode in extra:
            args.insert(1, extra[mode])
    elif mode == 'stats':
        args[1] = '-s'
    elif mode == 'quiet':
        args.pop(1)
    elif mode == 'pack':
        args[-1] = 'second.pack'
    elif mode == 'delta':
        other = git('commit-tree', 'HEAD^{tree}', '-p', 'HEAD', data=b'next\n').strip()
        data = literal_delta_pack(repo, [other, head.encode()], [0, 1], {1: 0}, {1})
        repo.write('second.pack', data)
        (repo.root / 'second.idx').unlink()
        git('index-pack', 'second.pack')
    elif mode == 'unrelated':
        blob = git('hash-object', '-w', '--stdin', data=b'unrelated').strip()
        (repo.root / 'second.idx').unlink()
        repo.write('second.pack', git('pack-objects', '--stdout', data=blob + b'\n'))
        git('index-pack', 'second.pack')
    elif mode == 'alternate':
        alternate = repo.root / 'alternate'
        alternate.mkdir()
        (directory / 'pack').rename(alternate / 'pack')
        local = alternate / 'pack' / local.name
        (directory / 'info/alternates').write_bytes(os.fsencode(alternate) + b'\n')
    elif mode in ('fallback', 'fallback-body'):
        # Force the invalid candidate ahead of the usable one independently of wall time.
        peer = local.with_name('pack-' + '1' * len(head) + '.pack')
        for ext in ('.idx', '.pack'):
            shutil.copyfile(local.with_suffix(ext), peer.with_suffix(ext))
        os.utime(peer, (1600000000, 1600000000))
        if mode == 'fallback-body':
            peer.unlink()
            peer.write_bytes(raw[:12] + b'\0' + raw[13:])
            os.utime(peer, (1600000000, 1600000000))
    baseline = git(*args)
    if mode.startswith('index-') and mode not in ('index-details', 'index-summary'):
        assert not baseline, baseline
    elif mode != 'quiet':
        assert b'non delta:' in baseline
    if mode == 'delta':
        assert b'chain length = 1' in baseline
    if mode == 'loose':
        loose = directory / head[:2] / head[2:]
        loose.parent.mkdir(exist_ok=True)
        loose.write_bytes(zlib.compress(b'commit 5\0other'))
    damaged = {
        'short': raw[:7],
        'signature': b'FAIL' + raw[4:],
        'version': raw[:7] + b'\x04' + raw[8:],
        'count': raw[:8] + (4).to_bytes(4, 'big') + raw[12:],
        'body': raw[:12] + b'\0' + raw[13:],
    }.get(mode, raw[:-1] + bytes([raw[-1] ^ 1]))
    victim = local.with_suffix('.idx') if catalog else local
    original = victim.read_bytes()
    if catalog:
        start = 0 if mode.startswith('v1-') else 8
        assert original.startswith(b'\xfftOc') == bool(start)
        damaged = {
            'empty': b'',
            'version': original[:7] + b'\x03' + original[8:],
            'signature': b'FAIL' + original[4:],
            'fanout': original[:start] + b'\xff' * 4 + original[start+4:],
            'count': original[:start+1020] + b'\xff' * 4 + original[start+1024:],
            'long': original + b'\0' * 32,
            'truncated': original[:-1],
        }.get(mode.removeprefix('v1-'), original[:12])
    victim.unlink()
    victim.write_bytes(damaged)
    os.utime(local, (1650000000, 1650000000))
    if mode in ('first', 'last'):
        name = str(local.relative_to(repo.root))
        args.insert(2 if mode == 'first' else 3, name)
        bad = os.fsencode(name) + b': bad\n'
        baseline = bad + baseline if mode == 'first' else baseline + bad
    if mode == 'target':
        path = repo.root / ('second.idx' if catalog else 'second.pack')
        path.unlink()
        path.write_bytes(damaged)
    before = verification_image(repo)
    code, out, err = repo.call(tool, args)
    if mode in ('target', 'body', 'loose', 'fallback-body'):
        assert code == 1 and out.endswith(b'second.pack: bad\n'), (mode, code, out, err[:180])
    else:
        assert (code, out) == (int(mode in ('first', 'last')), baseline), (mode, code, out, err[:180])
    assert verification_image(repo) == before
    if mode == ('short' if catalog else 'trailer'):
        assert os.fsencode(victim.name) in err, err
        closed = disconnected_stderr(repo, tool, args)
        assert (closed.returncode, closed.stdout) == (code, out)
        if not catalog:
            assert repo.call(tool, ['fsck', '--full'])[0] == 11
        if tool != repo.git:
            # Reading the external copy is safe; installing it must still check the existing copy.
            for operand, data in [('--stdin', raw), ('second.pack', b'')]:
                status, stdout, stderr = repo.call(tool, ['index-pack', operand], data)
                reason = b'invalid index range' if catalog else b'bad packed object'
                assert (status, stdout) == (128, b'') and reason in stderr, stderr
                assert verification_image(repo) == before
    victim.unlink()
    victim.write_bytes(original)
    if mode == 'loose':
        loose.unlink()
    if mode == 'fallback-body':
        peer.unlink()
        peer.write_bytes(raw)
    if mode == 'target':
        path.unlink()
        path.write_bytes(original)
    git('fsck', '--full', '--strict')
    candidate(repo, tool, 'verify-pack', 'second.idx')


def check_inspection_stderr(repo, tool, case):
    mode = case.removeprefix('inspect-stderr-')
    git = repo.setup
    objects_dir = repo.root / '.git/objects'
    pack = objects_dir / 'pack'
    args = ['fsck', '--full']
    data = b''
    expected = 0
    if mode != 'empty':
        seed(repo)
        head = git('rev-parse', 'HEAD').strip()
        blob = git('rev-parse', 'HEAD:a').strip()
    if mode == 'verbose':
        args.append('--verbose')
    elif mode == 'recover':
        args.extend(['--verbose', '--lost-found'])
        body = b'recover this blob\n'
        lost = git('hash-object', '-w', '--stdin', data=body).strip()
    elif mode == 'config':
        args = ['-c', 'fsck.missingEmail', 'fsck']
        expected = 128
    elif mode == 'argument':
        args.append('1' * len(head))
        expected = 2
    elif mode in ('inflate', 'tail', 'mismatch', 'header'):
        oid = git('hash-object', '-w', '--stdin', data=b'loose').strip().decode()
        path = objects_dir / oid[:2] / oid[2:]
        raw = path.read_bytes()
        path.unlink()
        path.write_bytes({'inflate': b'bad', 'tail': raw + b'tail', 'mismatch': zlib.compress(b'blob 1\0x'),
                          'header': zlib.compress(b'unknown 1\0x')}[mode])
        expected = 1
    elif mode in ('tree', 'warn', 'receive', 'reject', 'trace'):
        raw = b'0100644 a\0' + bytes.fromhex(blob.decode())
        tree = git('hash-object', '-w', '--literally', '-t', 'tree', '--stdin', data=raw).strip()
        if mode in ('receive', 'reject', 'trace'):
            if mode == 'trace':
                base = git('rev-parse', 'HEAD^{tree}').strip()
                data = literal_delta_pack(repo, [base, tree], [0, 1], {1: 0}, {1}, 'tree')
                repo.env['FORI_TRACE_RECEIVE'] = '1'
            else:
                data = git('pack-objects', '--stdout', data=tree + b'\n')
            (objects_dir / tree[:2].decode() / tree[2:].decode()).unlink()
            level = 'error' if mode == 'reject' else 'warn'
            args = ['index-pack', '--stdin', '--threads=2', '--fsck-objects=zeroPaddedFilemode=' + level]
            expected = 128 if mode == 'reject' else 0
        else:
            level = 'error' if mode == 'tree' else 'warn'
            args = ['-c', 'fsck.zeroPaddedFilemode=' + level, 'fsck', '--strict']
            expected = 1 if mode == 'tree' else 0
    elif mode in ('tag', 'tag-input'):
        tag = b'object ' + head + b'\ntype commit\ntag sample\n\nmessage\n'
        if mode == 'tag':
            git('hash-object', '--literally', '-w', '-t', 'tag', '--stdin', data=tag)
        else:
            args = ['mktag', '--no-strict']
            data = tag
    elif mode in ('verify', 'verify-index', 'verify-short', 'verify-next', 'pack', 'bitmap'):
        git('repack', '-adbn' if mode == 'bitmap' else '-adn')
        suffix = {'verify-index': 'idx', 'bitmap': 'bitmap'}.get(mode, 'pack')
        path, = pack.glob('*.' + suffix)
        if mode == 'verify-next':
            # Keep the damaged copy out of the repository's duplicate-object lookup.
            for ext in ('.idx', '.pack'):
                source = path.with_suffix(ext)
                shutil.copyfile(source, repo.root / ('second' + ext))
                source.rename(repo.root / ('bad' + ext))
            path = repo.root / 'bad.pack'
        raw = path.read_bytes()
        path.unlink()
        path.write_bytes(raw[:8] if mode == 'verify-short' else raw[:-1] + bytes([raw[-1] ^ 1]))
        if mode.startswith('verify'):
            args = ['verify-pack', '-v', str(path.relative_to(repo.root))]
            if mode == 'verify-next':
                args.append('second.idx')
            expected = 1
        else:
            expected = 1 if mode == 'bitmap' else 11
    def image():
        return {p: (p.stat().st_ino, p.read_bytes()) for p in objects_dir.rglob('*') if p.is_file()}
    before = image()
    control = shutil.copytree(repo.root, repo.base / 'control')
    normal = subprocess.run([tool, *args], cwd=control, env=repo.env, input=data, capture_output=True, timeout=30)
    assert normal.returncode == expected and normal.stderr, (mode, normal.returncode, normal.stderr[:240])
    if mode == 'trace' and tool != repo.git:
        assert b'receive: objects=2 ' in normal.stderr, normal.stderr
    if mode in ('receive', 'trace', 'reject', 'tree', 'warn'):
        assert b'zeroPaddedFilemode' in normal.stderr, normal.stderr
    result = disconnected_stderr(repo, tool, args, data)
    assert (result.returncode, result.stdout) == (expected, normal.stdout), (mode, result.returncode, result.stdout[:100])
    if mode in ('receive', 'trace'):
        index, = pack.glob('*.idx')
        git('verify-pack', str(index))
        assert git('cat-file', 'tree', tree.decode()) == raw
        git('-c', 'fsck.zeroPaddedFilemode=ignore', 'fsck', '--strict', '--full')
    elif mode == 'tag-input':
        assert git('cat-file', 'tag', result.stdout.strip().decode()) == data
    elif mode == 'reject' and tool == repo.git:
        after = image()
        assert all(after[p] == state for p, state in before.items())
        assert all(p.parent == pack and p.name.startswith('tmp_pack_') for p in after.keys() - before.keys())
    else:
        assert image() == before, mode
    if mode == 'reject':
        assert repo.call(repo.git, ['cat-file', '-e', tree.decode()])[0] != 0
    elif mode == 'verify-next':
        assert result.stdout.startswith(b'bad.pack: bad\n') and result.stdout.endswith(b'second.pack: ok\n'), result.stdout
    elif mode == 'recover':
        assert result.stdout == b'dangling blob ' + lost + b'\n'
        assert (repo.root / '.git/lost-found/other' / lost.decode()).read_bytes() == body
    assert not list(objects_dir.rglob('*.lock'))


def check_storage_stderr(repo, tool, case):
    """A lost diagnostic stream must not abort storage work or mask its status."""
    mode = case.removeprefix('storage-stderr-')
    seed(repo)
    pack = repo.root / '.git/objects/pack'
    head = repo.setup('rev-parse', 'HEAD')
    pin = pack / ('pack-' + '1' * len(head.strip()) + '.keep')
    message = b'fori repack in progress pid 2147483647\n'
    args = {
        'gc': ['gc', '--no-detach', '--quiet'],
        'count': ['count-objects'],
        'garbage': ['count-objects', '-v'],
        'short': ['count-objects', '-v'],
        'alternate': ['count-objects', '-v'],
        'fallback': ['cat-file', '-p', 'HEAD'],
        'repack': ['repack', '-adn', '--max-pack-size=1'],
        'invalid': ['repack', '--max-pack-size=bad'],
        'pack': ['pack-objects', '--all', '--progress', '--stdout'],
        'named': ['pack-objects', '--all', '--max-pack-size=1', 'named'],
        'write': ['multi-pack-index', 'write', '--progress', '--preferred-pack=absent.idx'],
        'verify': ['multi-pack-index', 'verify', '--progress'],
        'empty': ['multi-pack-index', 'write'],
        'batch': ['multi-pack-index', 'repack', '--batch-size=bad'],
    }[mode]
    if mode in ('gc', 'count'):
        pin.write_bytes(message)
        live = pack / ('pack-' + '2' * len(head.strip()) + '.keep')
        live.write_bytes(f'fori repack in progress pid {os.getpid()}\n'.encode())
        peer = pack / ('pack-' + '3' * len(head.strip()) + '.keep')
        peer.write_bytes(b'peer pin\n')
        pins = {p: (p.stat().st_ino, p.read_bytes()) for p in (pin, live, peer)}
    elif mode == 'garbage':
        (pack / 'garbage').write_bytes(b'peer')
    elif mode == 'alternate':
        repo.write('.git/objects/info/alternates', b'../absent\n')
    elif mode in ('short', 'write', 'verify', 'fallback'):
        repo.setup('repack', '-adn')
        if mode == 'fallback':
            repo.setup('multi-pack-index', 'write', '--incremental')
            layer, = (pack / 'multi-pack-index.d').glob('*.midx')
            layer.rename(repo.base / 'saved-layer')
        if mode == 'short':
            index, = pack.glob('*.idx')
            original = index.read_bytes()
            index.unlink()
            index.write_bytes(b'bad')
        elif mode == 'verify':
            repo.setup('multi-pack-index', 'write')
    control = shutil.copytree(repo.root, repo.base / 'control').resolve()
    normal = subprocess.run([tool, *args], cwd=control, env=repo.env, input=b'', capture_output=True, timeout=30)
    expected = {'empty': 255, 'invalid': 129, 'batch': 129}.get(mode, 0)
    assert normal.returncode == expected, (mode, normal.returncode, normal.stderr)
    if mode in ('gc', 'count'):
        if tool != repo.git:
            warning = f"warning: retained fori repack pin '{control / pin.relative_to(repo.root)}' (pid 2147483647 not running locally)\n"
            assert warning.encode() in normal.stderr and normal.stderr.count(b'retained fori repack pin') == 1, normal.stderr
    else:
        assert normal.stderr, mode
    result = disconnected_stderr(repo, tool, args)
    assert (result.returncode, result.stdout) == (expected, normal.stdout), (mode, result.returncode, result.stdout[:100])
    if mode in ('gc', 'count'):
        assert all((p.stat().st_ino, p.read_bytes()) == state for p, state in pins.items())
        assert not (repo.root / '.git/gc.pid').exists()
    if mode == 'fallback':
        assert not layer.exists()
        (repo.base / 'saved-layer').rename(layer)
        assert result.stdout == repo.setup('cat-file', '-p', 'HEAD')
    elif mode == 'short':
        assert index.read_bytes() == b'bad'
        index.write_bytes(original)
    elif mode == 'alternate':
        (repo.root / '.git/objects/info/alternates').unlink()
    elif mode == 'garbage':
        assert (pack / 'garbage').read_bytes() == b'peer'
    elif mode in ('write', 'verify'):
        assert (pack / 'multi-pack-index').is_file()
        repo.setup('multi-pack-index', 'verify')
    elif mode == 'pack':
        repo.write('stream.pack', result.stdout)
        repo.setup('index-pack', '--strict', 'stream.pack')
    elif mode == 'named':
        repo.setup('verify-pack', 'named-' + result.stdout.strip().decode() + '.idx')
    elif mode in ('gc', 'repack'):
        assert list(pack.glob('*.idx'))
    assert repo.setup('rev-parse', 'HEAD') == head and not list(pack.rglob('*.lock'))
    repo.setup('fsck', '--strict', '--full')


def check_source_pin(repo, tool):
    seed(repo)
    repo.setup('repack', '-adbn')
    for n in (1, 2):
        repo.write('a', f'change {n}\n'.encode())
        repo.setup('commit', '-qam', str(n))
        if n == 1:
            repo.setup('repack', '-dn')
    before = objects(repo)
    directory = repo.root / '.git/objects/pack'
    # Git's parent has already selected the non-kept packs for deletion.
    # Stop its child before --honor-pack-keep makes a second selection.
    shim = repo.base / 'git'
    shim.write_text('''#!/bin/sh
if test "$1" = pack-objects; then
    : > "$HOME/stopped"
    while ! test -f "$HOME/go"; do sleep 0.01; done
fi
exec "$REAL" "$@"
''')
    shim.chmod(0o755)
    env = dict(repo.env, GIT_EXEC_PATH=str(repo.base), REAL=str(repo.git))
    saved = repo.base / 'saved'
    shutil.copytree(repo.root, saved)
    for cmd in [None, 'prune-packed', 'prune', 'repack -adn', 'repack -Adn', 'repack --cruft -dn',
                'repack --geometric=2 -dn', 'repack -adbn --write-midx', 'multi-pack-index write',
                'multi-pack-index expire', 'multi-pack-index repack', 'commit-graph write --reachable',
                'maintenance run --task=loose-objects', 'gc --no-detach']:
        shutil.rmtree(repo.root)
        shutil.copytree(saved, repo.root)
        if cmd in ('multi-pack-index expire', 'multi-pack-index repack'):
            repo.setup('multi-pack-index', 'write')
        (repo.base / 'stopped').unlink(missing_ok=True)
        go = repo.base / 'go'
        go.unlink(missing_ok=True)
        with subprocess.Popen([repo.git, 'repack', '-adn'], cwd=repo.root, env=env, stderr=subprocess.PIPE) as git:
            try:
                wait_for(git, (repo.base / 'stopped').exists)
                if cmd is None:
                    blocked_gc(repo, tool, git, go)
                else:
                    candidate(repo, tool, *cmd.split())
            finally:
                go.touch()
                _, err = git.communicate(timeout=30)
            assert git.returncode == 0, (cmd, err)
        assert objects(repo) == before, (cmd, before - objects(repo))
        assert not list(directory.glob('*.keep'))
        repo.setup('fsck', '--full')


def blocked_gc(repo, tool, git, go):
    # Hold the auto-GC notice after planning, across the entire Git repack.
    read, write = os.pipe()
    try:
        os.set_blocking(write, False)
        try:
            while True:
                os.write(write, b'x' * 4096)
        except BlockingIOError:
            pass
        os.set_blocking(write, True)
        cmd = [tool, '-c', 'gc.auto=1', '-c', 'gc.autoPackLimit=1', 'gc', '--auto', '--no-detach']
        with subprocess.Popen(cmd, cwd=repo.root, env=repo.env, stderr=write) as child:
            try:
                wait_for(child, (repo.root / '.git/gc.pid').exists)
                wait_for(child, lambda: subprocess.check_output(
                    ['ps', '-o', 'state=', '-p', str(child.pid)]).strip().startswith(b'S'))
                go.touch()
                git.wait(timeout=30)
            finally:
                os.read(read, 4096)
                try:
                    child.wait(timeout=30)
                except subprocess.TimeoutExpired:
                    child.kill()
                    raise
            # Stale plans must fail without retiring any new source.
            assert child.returncode in (0, 128), child.returncode
    finally:
        os.close(write)
        os.close(read)


def check_borrowed_layers(repo, tool):
    seed(repo)
    write = ['commit-graph', 'write', '--reachable']
    for value in (b'second', b'third'):
        repo.write('a', value)
        repo.setup('commit', '-qam', value.decode())
        repo.setup(*write, '--split=no-merge')
    directory = repo.root / '.git/objects/info/commit-graphs'
    chain = 'commit-graph-chain'
    base = (directory / chain).read_bytes()
    assert len(base.splitlines()) == 2
    original = {p: (p.stat().st_ino, p.stat().st_mtime_ns, p.read_bytes()) for p in directory.iterdir()}
    repo.setup('clone', '--shared', '.', '../fork')
    fork = repo.base / 'fork'
    prefix = ['-C', '../fork']
    local = fork / '.git/objects/info/commit-graphs'
    for i in range(2):
        repo.setup(*prefix, 'commit', '--allow-empty', '-qm', f'child {i}')
        candidate(repo, tool, *prefix, *write, '--split')
        lines = (local / chain).read_bytes()
        assert lines.startswith(base) and len(lines.splitlines()) == 3, lines
        assert len(list(local.glob('graph-*.graph'))) == 1
        assert original == {p: (p.stat().st_ino, p.stat().st_mtime_ns, p.read_bytes()) for p in directory.iterdir()}
        repo.setup(*prefix, 'commit-graph', 'verify')
        candidate(repo, tool, *prefix, 'commit-graph', 'verify')
        expected = repo.setup(*prefix, '-c', 'core.commitGraph=false', 'rev-list', 'HEAD')
        assert repo.setup(*prefix, '-c', 'core.commitGraph=true', 'rev-list', 'HEAD') == expected
        repo.setup(*prefix, 'fsck', '--full')


def check_sparse_roots(repo, tool):
    repo.write('a/file', b'one\n')
    repo.write('b/file', b'other\n')
    repo.setup('add', '.')
    repo.setup('commit', '-qm', 'base')
    repo.setup('sparse-checkout', 'set', '--sparse-index', 'a')
    repo.write('a/file', b'two\n')
    repo.setup('add', 'a')
    index = repo.root / '.git/index'
    saved = index.read_bytes()
    assert b'sdir' in saved
    before = objects(repo)
    candidate(repo, tool, 'fsck')
    assert objects(repo) == before and index.read_bytes() == saved
    # Keep a staged tree in the store but invalidate the TREE extension.
    tree = repo.setup('write-tree').strip().decode()
    index.write_bytes(saved)
    expected = objects(repo)
    assert tree.encode() in expected - before
    for args in [('fsck',), ('prune', '--expire=now'), ('repack', '-adf')]:
        code, out, err = repo.call(tool, args)
        assert code == 0 and not out, (args, code, out, err)
        assert index.read_bytes() == saved and objects(repo) == expected
    repo.setup('cat-file', '-e', tree)
    assert not repo.setup('fsck', '--full')


def check_pack_worker(repo, tool):
    seed(repo)
    repo.setup('worktree', 'add', '-q', '--detach', '../linked')
    (repo.base / 'linked/sub').mkdir()
    root = repo.root / '.git/objects'
    lock = root / 'maintenance.lock'
    before = objects(repo)
    cmd = ['-C', '../linked/sub', '-c', 'maintenance.loose-objects.batchSize=2',
           'maintenance', 'run', '--no-detach', '--quiet']
    # A completed worker reporting a task error is not a successful no-op.
    code, out, err = repo.call(tool, [*cmd, '--task=incremental-repack'])
    assert code == 1 and not out and err and not lock.exists(), (code, out, err)
    both = [*cmd, '--task=loose-objects', '--task=incremental-repack']
    lock.write_bytes(b'peer')
    inode = lock.stat().st_ino
    assert repo.call(tool, both) == (0, b'', b'')
    assert lock.stat().st_ino == inode and lock.read_bytes() == b'peer'
    assert not list((root / 'pack').glob('*.idx'))
    lock.unlink()
    assert repo.call(tool, both) == (0, b'', b'')
    index, = (root / 'pack').glob('loose-*.idx')
    assert len(repo.setup('show-index', data=index.read_bytes()).splitlines()) == 2
    assert not lock.exists() and objects(repo) == before
    repo.setup('multi-pack-index', 'verify')
    repo.setup('fsck', '--full', '--strict')


def check_pack_tasks(repo, tool):
    seed(repo)
    root = repo.root / '.git/objects'
    midx = root / 'pack/multi-pack-index'
    trace = repo.base / 'trace'
    args = ['maintenance', 'run', '--task=loose-objects', '--task=incremental-repack']
    before = {p: p.read_bytes() for p in root.rglob('*') if p.is_file()}
    repo.env['GIT_TRACE2_EVENT'] = str(trace)
    for mode in ('--detach', '--no-detach'):
        code, out, err = repo.call(tool, ['-c', 'repack.useDeltaIslands=true', *args, mode])
        assert code and not out and b'delta islands' in err and not trace.exists(), (code, err)
        assert before == {p: p.read_bytes() for p in root.rglob('*') if p.is_file()}
    lock = midx.with_suffix('.lock')
    lock.write_text('peer')
    code, out, err = repo.call(tool, args)
    assert code == 128 and not out and os.fsencode(lock.resolve()) in err and lock.read_text() == 'peer', (code, out, err)
    lock.unlink()
    assert before == {p: p.read_bytes() for p in root.rglob('*') if p.is_file()}
    expected = objects(repo)
    for mode in ('--no-detach', '--detach'):
        trace.unlink(missing_ok=True)
        candidate(repo, tool, *args, mode)
        end = monotonic() + 10
        while (root / 'maintenance.lock').exists() and monotonic() < end:
            sleep(.01)
        assert not (root / 'maintenance.lock').exists()
        labels = [event['label'] for event in map(json.loads, trace.read_text().splitlines())
                  if event['event'] == 'region_enter' and event.get('category') == 'maintenance']
        assert labels == (['detach'] if mode == '--detach' else []) + ['loose-objects', 'incremental-repack'], labels
        assert midx.is_file() and objects(repo) == expected
        repo.setup('multi-pack-index', 'verify')
        repo.setup('fsck', '--full')


def check_gc_trace(repo, tool):
    seed(repo)
    path = repo.root / 'trace.out'
    repo.env['GIT_TRACE'] = str(path)
    # Check command ordering and arguments, not wall time or source paths.
    repo.env['GIT_TRACE_BARE'] = '1'
    for existing in (False, True):
        if existing:
            path.write_bytes(b'prior\n')
        # Unknown options are native usage errors. Exercise a real unsupported option.
        code, _, err = repo.call(tool, ['gc', '--force'])
        assert code != 0 and b'not supported' in err
        assert path.read_bytes() == b'prior\n' if existing else not path.exists()
    for disable in (True, False):
        args = ['-c', 'gc.reflogExpire=never', '-c', 'gc.reflogExpireUnreachable=never'] if disable else []
        path.write_bytes(b'prior\n')
        candidate(repo, tool, *args, 'gc', '--no-detach')
        lines = path.read_bytes().splitlines()
        assert lines[:2] == [b'prior', b'trace: built-in: git gc --no-detach'], lines
        assert lines[2] == b'trace: built-in: git pack-refs --all --prune', lines
        assert (b'trace: built-in: git reflog expire --all' in lines) != disable, lines
    del repo.env['GIT_TRACE'], repo.env['GIT_TRACE_BARE']
    # The loose/incremental pair is supported. Combining it with GC must
    # still refuse before re-exec can commit the parent's trace.
    repo.env['GIT_TRACE2_EVENT'] = str(path)
    args = ['-c', 'maintenance.gc.enabled=true', '-c', 'maintenance.loose-objects.enabled=true',
            '-c', 'maintenance.incremental-repack.enabled=true', 'maintenance', 'run', '--detach']
    for existing in (False, True):
        path.unlink(missing_ok=True)
        if existing:
            path.write_bytes(b'prior\n')
        code, out, err = repo.call(tool, args)
        assert code and not out and b'not supported by fori yet: combined maintenance tasks' in err, (code, out, err)
        assert path.read_bytes() == b'prior\n' if existing else not path.exists()
    del repo.env['GIT_TRACE2_EVENT']
    repo.setup('fsck', '--full')


def check_local_tag(repo, tool):
    seed(repo)
    git = repo.setup
    header = b'object ' + git('rev-parse', 'HEAD') + b'type commit\ntag mytag\ntagger T A Gger <'
    tag = header + b'\n > 0 +0000\n\n'
    oid = git('hash-object', '--literally', '-w', '-t', 'tag', '--stdin', data=tag).strip()
    for args in (['fsck'], ['fsck', '--strict']):
        result = repo.call(tool, args)
        assert result == repo.call(repo.git, args) and not result[0] and b'badEmail' in result[2], result
    pack = git('pack-objects', '--stdout', data=oid + b'\n')
    (repo.root / '.git/objects' / oid[:2].decode() / oid[2:].decode()).unlink()
    code, _, err = repo.call(tool, ['index-pack', '--stdin', '--strict'], data=pack)
    assert code and b'bademail' in err.lower() and oid not in objects(repo), err
    assert repo.call(tool, ['mktag'], data=tag)[0] != 0
    git('hash-object', '--literally', '-w', '-t', 'tag', '--stdin', data=header + b'\n\n')
    code, _, err = repo.call(tool, ['fsck'])
    assert code == 1 and b'badEmail' in err, err


def check_tag_headers(repo, tool):
    seed(repo)
    git = repo.setup
    header = b'object ' + git('rev-parse', 'HEAD') + b'type commit\ntag mytag\ntagger T A Gger <'
    tag = header + b'\n > 0 +0000\n\n'
    oid = git('hash-object', '--literally', '-t', 'tag', '--stdin', data=tag).strip()
    for args in (['mktag', '--strict'], ['-c', 'fsck.extraHeaderEntry=error', 'mktag', '--no-strict']):
        code, out, err = repo.call(tool, args, tag)
        assert code == 128 and not out and b'badEmail' in err and b'extraHeaderEntry' in err, err
    assert repo.call(tool, ['mktag', '--no-strict'], header + b'\n\n')[0] == 128
    assert oid not in objects(repo)
    code, out, err = repo.call(tool, ['mktag', '--no-strict'], tag)
    assert code == 0 and out == oid + b'\n' and b'badEmail' in err and b'extraHeaderEntry' in err, err
    assert git('cat-file', 'tag', oid.decode()) == tag
    assert err == repo.call(repo.git, ['mktag', '--no-strict'], tag)[2]


def check_auto_temp(repo, tool):
    seed(repo)
    git = repo.setup
    git('config', 'gc.auto', '6700')
    git('config', 'gc.autoPackLimit', '1')
    git('config', 'maintenance.strategy', 'gc')
    git('repack', '-adl')
    now = int(time())
    old = now - 1209601
    stale = repo.write('.git/objects/tmp_test_object', b'')
    fresh = repo.write('.git/objects/tmp_recent', b'')
    protected = [repo.write('.git/objects/' + name, b'live') for name in
                 ('tmp_obj_abcdef', 'tmp_fori_1_2', 'tmp_objdir-other/file', 'pack/tmp_pack_abcdef')]
    active = repo.write(f'.git/objects/tmp_objdir-fori-{os.getpid()}-0/stage', b'live')
    protected.append(active)
    for path in [stale, *protected, active.parent]:
        os.utime(path, (old, old))
    args = ['maintenance', 'run', '--auto', '--quiet', '--no-detach']
    candidate(repo, tool, *args)
    assert stale.exists()
    repo.write('a', b'second')
    git('commit', '-qam', 'second')
    git('repack')
    candidate(repo, tool, *args)
    assert not stale.exists() and fresh.exists() and all(p.read_bytes() == b'live' for p in protected)
    assert len(list((repo.root / '.git/objects/pack').glob('*.pack'))) == 1


def check_gc_worktrees(repo, tool):
    seed(repo)
    git = repo.setup
    code, _, err = repo.call(tool, ['gc', '--unknown-option'])
    assert code == 129 and b'usage: git gc' in err
    admin = repo.root / '.git/worktrees'
    for name in ('live', 'locked', 'young', 'stale'):
        git('worktree', 'add', '--detach', '../' + name, 'HEAD')
    git('worktree', 'lock', '../locked')
    for name in ('locked', 'young', 'stale'):
        shutil.rmtree(repo.root.parent / name)
    live = repo.root.parent / 'live'
    (live / 'staged').write_bytes(b'only in another index')
    git('-C', '../live', 'add', 'staged')
    staged = git('-C', '../live', 'rev-parse', ':staged').strip().decode()
    entry = repo.root / '.git/rr-cache' / ('1' * len(staged)) / 'preimage'
    entry.parent.mkdir(parents=True)
    entry.write_bytes(b'old')
    for path in (admin / 'stale/index', admin / 'locked/index', entry):
        os.utime(path, (1000000000, 1000000000))
    task = ['maintenance', 'is-needed', '--auto', '--task=worktree-prune']
    candidate(repo, tool, *task)
    assert repo.call(tool, ['-c', 'maintenance.worktree-prune.auto=2', *task])[0] == 1
    assert git('-C', '../live', 'reflog', 'show', 'HEAD')
    candidate(repo, tool, '-c', 'gc.reflogExpire=now', 'gc', '--no-detach', '--prune=now')
    assert not git('-C', '../live', 'reflog', 'show', 'HEAD')
    assert not entry.exists() and not (admin / 'stale').exists()
    assert (admin / 'locked/locked').exists() and (admin / 'young/index').exists()
    assert git('cat-file', 'blob', staged) == b'only in another index'
    candidate(repo, tool, '-c', 'gc.worktreePruneExpire=now', 'maintenance', 'run', '--task=worktree-prune')
    assert not (admin / 'young').exists() and (admin / 'locked/locked').exists()
    git('fsck', '--full')


def check_schedules(repo, tool):
    seed(repo)
    trace = repo.base / 'tasks'
    repo.env['GIT_TRACE2_EVENT'] = str(trace)

    def tasks(*args):
        # Give each run real graph work, then verify the resulting graph.
        repo.setup('-c', 'maintenance.auto=false', 'commit', '--allow-empty', '-qm', args[-1])
        trace.unlink(missing_ok=True)
        candidate(repo, tool, *args)
        repo.setup('commit-graph', 'verify')
        return [e['label'] for e in map(json.loads, trace.read_text().splitlines())
                if e['event'] == 'region_enter' and e.get('category', '').startswith('maintenance')]

    assert tasks('maintenance', 'run', '--task=commit-graph', '--task=gc') == ['gc', 'commit-graph', 'gc']
    run = ['-c', 'maintenance.strategy=geometric', 'maintenance', 'run']
    assert tasks(*run, '--schedule=hourly') == ['commit-graph']
    assert tasks(*run, '--schedule=daily') == ['pack-refs', 'geometric-repack', 'commit-graph']
    assert tasks(*run, '--schedule=weekly') == ['pack-refs', 'reflog-expire', 'geometric-repack',
                                               'commit-graph', 'worktree-prune', 'rerere-gc']
    configured = ['-c', 'maintenance.commit-graph.enabled=true', '-c', 'maintenance.commit-graph.schedule=daily',
                  '-c', 'maintenance.pack-refs.enabled=true', '-c', 'maintenance.pack-refs.schedule=weekly']
    assert tasks(*configured, 'maintenance', 'run', '--schedule=daily') == ['commit-graph']
    assert tasks(*configured, 'maintenance', 'run', '--schedule=weekly') == ['pack-refs', 'commit-graph']
    hook = repo.write('.git/hooks/pre-auto-gc', b'#!/bin/sh\necho hook >>hook.log\n')
    hook.chmod(0o755)
    for name in ('geometric-repack', 'rerere-gc', 'reflog-expire'):
        repo.setup('config', 'maintenance.' + name + '.auto', '-1')
    assert tasks(*run, '--auto') == ['reflog-expire', 'geometric-repack', 'rerere-gc']
    assert (repo.root / 'hook.log').read_bytes() == b'hook\n'
    repo.setup('fsck', '--full')


def check_filter_options(repo, tool):
    seed(repo)
    git = repo.setup
    git('repack', '-ad')
    before = repo.state(raw=True)
    for key, message in [('midxSplitFactor=1', b'invalid value for --midx-split-factor'),
                         ('midxNewLayerThreshold=0', b'invalid value for --midx-new-layer-threshold')]:
        code, _, err = repo.call(tool, ['-c', 'repack.' + key, 'repack', '--write-midx=incremental'])
        assert code == 128 and message in err, err
    args = ['repack', '--drop-filtered', '--filter=blob:limit=1k', '--dry-run', '-a']
    for extra, message in [([], b'requires a promisor remote'), (['-b'], b'--write-bitmap-index'),
                           (['--filter-to=other'], b'cannot be used together')]:
        code, _, err = repo.call(tool, args + extra)
        assert code == 128 and message in err, err
    assert repo.state(raw=True) == before
    candidate(repo, tool, 'repack', '-adfi')
    git('fsck', '--full')
    git('config', 'remote.origin.promisor', 'true')
    ids = [git('hash-object', '-w', '--stdin', data=b'x' * n).strip() for n in (1023, 1024, 1025)]
    checksum = git('pack-objects', '.git/objects/pack/pack', data=b'\n'.join(ids[:2]) + b'\n').strip().decode()
    root = repo.root / '.git/objects'
    (root / 'pack' / f'pack-{checksum}.promisor').touch()
    for oid in ids[:2]:
        (root / oid[:2].decode() / oid[2:].decode()).unlink()
    before = repo.state(raw=True)
    for extra in ([], ['-d'], ['--max-pack-size=1m']):
        code, out, err = repo.call(tool, args + extra)
        assert not code and out.splitlines() == [ids[1]], (code, out, err)
        assert repo.state(raw=True) == before
    code, out, err = repo.call(tool, ['-c', 'pack.packSizeLimit=1m', *args])
    assert not code and out.splitlines() == [ids[1]], (code, out, err)
    assert repo.state(raw=True) == before
    git('update-index', '--add', '--cacheinfo', '100644,' + ids[1].decode() + ',large')
    code, out, err = repo.call(tool, args)
    assert code and not out and b'referenced by the current index' in err, err


def check_filter_limit(repo, tool, case):
    git = repo.setup
    external = case.endswith('-out')
    mode = case.removeprefix('filter-limit-').removesuffix('-out')
    collection = mode.startswith('gc-')
    mode = mode.removeprefix('gc-')
    local = repo.root / '.git/objects/pack'
    other = repo.root / '.git/other/pack'
    other.mkdir(parents=True)
    sizes = [512, 512, 528, 528]
    if mode == 'primary':
        sizes.pop()
    elif mode == 'secondary':
        sizes.pop(0)
    elif mode in ('empty', 'unlimited'):
        sizes = [1, 528] if collection else []
    elif mode == 'small':
        sizes = [1, 2]
    blobs = {}
    for i, size in enumerate(sizes):
        name = f'data{i}'
        repo.write(name, hashlib.shake_256(name.encode()).digest(size * 1024))
        blobs[git('hash-object', name).strip()] = size
    if sizes:
        git('add', '.')
        git('commit', '-qm', 'filtered')
        # Entries in the live index are explicit roots even above the limit.
        if mode != 'index':
            git('read-tree', '--empty')
            # Include the index's virtual root in the physical baseline too.
            git('mktree', data=b'')
        if mode != 'loose':
            git('repack', '-adn')
    if mode == 'unreachable':
        extra = git('hash-object', '-w', '--stdin', data=b'old').strip()
        git('pack-objects', '.git/objects/pack/pack', data=extra + b'\n')
        git('prune-packed')
    expected = objects(repo)
    excluded = {oid for oid, size in blobs.items() if size >= 520}
    spec = 'blob:limit=520k'
    if mode == 'index':
        excluded.clear()
    elif mode == 'none':
        spec = 'blob:limit=2m'
        excluded.clear()
    elif mode == 'tree':
        spec = 'tree:0'
        excluded = {*blobs, git('rev-parse', 'HEAD^{tree}').strip()}
    elif mode == 'unreachable':
        excluded.add(extra)
    primary = expected - excluded
    secondary = set() if mode == 'loose' else excluded
    args = ['repack', '-adn', '--filter=' + spec]
    if external:
        args.append('--filter-to=.git/other/pack/pack')
    if mode == 'config':
        git('config', 'pack.packSizeLimit', '1m')
    elif mode not in ('unlimited', 'small'):
        args.append('--max-pack-size=1m')
    if collection:
        git('config', 'gc.cruftPacks', 'false')
        git('config', 'gc.repackFilter', spec)
        git('config', 'pack.packSizeLimit', '0' if mode == 'unlimited' else '1m')
        args = ['maintenance', 'run', '--task=gc'] if mode == 'maintenance' else ['gc', '--no-detach']
    for _ in range(2 if mode in ('empty', 'small') or mode == 'both' and not external else 1):
        code, out, err = repo.call(tool, args)
        assert code == 0 and out == (b'' if primary else b'Nothing new to pack.\n'), (case, code, out, err)
        seen = set()
        groups = [[], []]
        for directory in (local, other):
            indexes = sorted(directory.glob('*.idx'))
            assert set(directory.glob('*.pack')) == {p.with_suffix('.pack') for p in indexes}
            assert all(p.suffix in ('.pack', '.idx', '.rev') for p in directory.iterdir())
            for idx in indexes:
                git('verify-pack', str(idx))
                rows = git('show-index', data=idx.read_bytes()).splitlines()
                ids = {line.split()[1] for line in rows}
                assert len(ids) == len(rows) and not seen.intersection(ids), (case, ids)
                seen.update(ids)
                side = int(not ids or bool(ids & secondary))
                assert ids <= (secondary if side else primary), (case, ids, secondary)
                assert (directory == other) == (external and side == 1)
                groups[side].append(ids)
                size = idx.with_suffix('.pack').stat().st_size
                assert size <= 1 << 20 and (ids or size == 12 + len(idx.stem.removeprefix('pack-')) // 2)
        assert seen == primary | secondary, (case, seen, primary, secondary)
        assert bool(groups[0]) == bool(primary)
        assert groups[1] and (all(groups[1]) if secondary else groups[1] == [set()])
        if mode in ('primary', 'both', 'config', 'loose', 'index', 'none', 'unreachable', 'maintenance'):
            assert len(groups[0]) > 1, groups
        if mode in ('secondary', 'both', 'config', 'tree', 'unreachable', 'maintenance'):
            assert len(groups[1]) > 1, groups
    if external:
        repo.write('.git/objects/info/alternates', b'../other\n')
    assert objects(repo) == expected
    git('fsck', '--full', '--strict')


def check_filter_collection(repo, tool, case):
    git = repo.setup
    seed(repo)
    mode = case.removeprefix('filter-collect-')
    copy = mode.endswith('-copy')
    mode = mode.removesuffix('-copy').removesuffix('-skip')
    directory = repo.root / '.git/objects/pack'
    first = objects(repo)
    blob = git('rev-parse', 'HEAD:a').strip()
    stale = git('hash-object', '-w', '--stdin', data=b'old').strip()
    git('pack-objects', '.git/objects/pack/pack', data=b'\n'.join(sorted(first | {stale})) + b'\n')
    donor, = directory.glob('*.idx')
    git('prune-packed')
    marker = donor.with_suffix('.keep')
    marker.write_bytes(b'peer')
    held = {p: (p.stat().st_ino, p.read_bytes()) for p in directory.iterdir()}
    repo.write('b', b'second')
    git('add', 'b')
    git('commit', '-qm', 'second')
    tip = git('rev-parse', 'HEAD').strip()
    addition = git('rev-parse', 'HEAD:b').strip()
    if mode != 'index':
        git('read-tree', '--empty')
        git('mktree', data=b'')
    if mode == 'packed':
        git('repack', '-dn')
    before = objects(repo)
    git('config', 'gc.cruftPacks', 'false')
    git('config', 'gc.repackFilter', 'blob:none')
    git('config', 'repack.packKeptObjects', str(copy).lower())
    if mode != 'unbounded':
        git('config', 'pack.packSizeLimit', '1m')
    args = ['maintenance', 'run', '--task=gc'] if mode == 'maintenance' else ['gc', '--no-detach']
    code, out, err = repo.call(tool, args)
    assert not code and not out, (case, code, out, err)
    assert all((p.stat().st_ino, p.read_bytes()) == image for p, image in held.items())
    assert objects(repo) == before and git('rev-parse', 'HEAD').strip() == tip
    primary = before - {stale}
    if not copy:
        primary -= first
    if mode != 'index':
        primary -= {blob, addition}
    secondary = ({stale, blob} - primary) if copy else set()
    if mode == 'packed':
        secondary.add(addition)
    groups = []
    for idx in directory.glob('*.idx'):
        git('verify-pack', str(idx))
        if idx != donor:
            groups.append({row.split()[1] for row in git('show-index', data=idx.read_bytes()).splitlines()})
    assert len(groups) == 2 and primary in groups and secondary in groups, (case, groups, primary, secondary)
    assert list(directory.glob('*.keep')) == [marker]
    git('fsck', '--full', '--strict')


def check_filter_overlap(repo, tool, case):
    git = repo.setup
    seed(repo)
    mode, policy = case.removeprefix('filter-overlap-').split('-')
    directory = repo.root / '.git/objects/pack'
    first = objects(repo)
    blob = git('rev-parse', 'HEAD:a').strip()
    stale = git('hash-object', '-w', '--stdin', data=b'stale').strip()
    git('pack-objects', '.git/objects/pack/pack', data=b'\n'.join(sorted(first | {stale})) + b'\n')
    donor, = directory.glob('*.idx')
    git('prune-packed')
    donor.with_suffix('.keep').write_bytes(b'protected')
    protected = {p: (p.stat().st_ino, p.read_bytes()) for p in directory.iterdir()}
    git('commit', '--allow-empty', '-qm', 'new')
    git('read-tree', '--empty')
    git('mktree', data=b'')
    duplicate = {blob, stale}
    unique = set()
    if mode == 'mixed':
        unique.add(git('hash-object', '-w', '--stdin', data=b'unique').strip())
    git('pack-objects', '.git/objects/pack/pack', data=b'\n'.join(sorted(duplicate | unique)) + b'\n')
    git('prune-packed')
    before = objects(repo)
    git('config', 'repack.packKeptObjects', 'true' if policy == 'copy' else 'false')
    git('config', 'pack.packSizeLimit', '1m')
    if mode == 'direct':
        args = ['repack', '-adn', '--filter=blob:none']
    else:
        args = ['-c', 'gc.repackFilter=blob:none', 'gc', '--no-detach', '--no-cruft']
    code, out, err = repo.call(tool, args)
    assert not code and not out, (case, code, out, err)
    assert all((p.stat().st_ino, p.read_bytes()) == image for p, image in protected.items())
    primary = before - unique - duplicate
    if policy == 'skip':
        primary -= first
    secondary = unique | duplicate if policy == 'copy' else unique
    indexes = set(directory.glob('*.idx'))
    assert {p.with_suffix('.pack') for p in indexes} == set(directory.glob('*.pack'))
    actual = []
    for idx in indexes:
        git('verify-pack', str(idx))
        if idx != donor:
            actual.append({row.split()[1] for row in git('show-index', data=idx.read_bytes()).splitlines()})
    assert len(actual) == 2 and primary in actual and secondary in actual, (case, actual, primary, secondary)
    assert objects(repo) == before
    git('fsck', '--full', '--strict')


def check_filter_collection_out(repo, tool, case):
    git = repo.setup
    mode = case.removeprefix('filter-external-')
    sizes = [512, 512, 528, 528]
    if mode == 'primary':
        sizes.pop()
    elif mode == 'secondary':
        sizes.pop(0)
    excluded = set()
    for i, size in enumerate(sizes):
        name = f'part{i}'
        repo.write(name, hashlib.shake_256(name.encode()).digest(size * 1024))
        if size >= 520 and mode != 'zero':
            excluded.add(git('hash-object', name).strip())
    git('add', '.')
    git('commit', '-qm', 'data')
    expected = objects(repo)
    git('clone', '--bare', '--no-local', '.', '../bare')
    bare = repo.base / 'bare'
    other = repo.base / 'other/pack'
    other.mkdir(parents=True)
    base = ['-C', '../bare']
    args = [*base, '-c', 'gc.cruftPacks=false', '-c', 'repack.writeBitmaps=false',
            '-c', 'gc.repackFilterTo=../other/pack/pack', '-c', 'pack.packSizeLimit=1m',
            '-c', 'gc.repackFilter=blob:limit=' + ('2m' if mode == 'zero' else '520k'), 'gc', '--no-detach']
    code, out, err = repo.call(tool, args)
    assert not code and not out, (case, code, out, err)
    for directory, wanted, split in ((bare / 'objects/pack', expected - excluded, mode != 'secondary'),
                                     (other, excluded, mode not in ('primary', 'zero'))):
        indexes = list(directory.glob('*.idx'))
        assert indexes and (not split or len(indexes) > 1), (case, indexes)
        assert {idx.with_suffix('.pack') for idx in indexes} == set(directory.glob('*.pack'))
        assert not list(directory.glob('*.keep'))
        seen = set()
        for idx in indexes:
            git('verify-pack', str(idx))
            rows = git('show-index', data=idx.read_bytes()).splitlines()
            ids = {row.split()[1] for row in rows}
            assert len(ids) == len(rows) and not seen.intersection(ids)
            assert idx.with_suffix('.pack').stat().st_size <= 1 << 20
            seen.update(ids)
        assert seen == wanted, (case, seen, wanted)
    (bare / 'objects/info/alternates').write_bytes(b'../../other\n')
    git(*base, 'fsck', '--full', '--strict')


def check_filter_output(repo, tool, case):
    seed(repo)
    git = repo.setup
    repo.write('sub/b', b'x' * 10240)
    git('add', 'sub/b')
    git('commit', '-qm', 'second')
    git('clone', '--bare', '--no-local', '.', '../bare')
    git('init', '--bare', '--object-format=' + repo.algo, '../other')
    base = ['-C', '../bare']
    directory = repo.base / 'bare/objects/pack'
    other = repo.base / 'other/objects/pack'
    big = git('rev-parse', 'HEAD:sub/b').strip()
    small = git('rev-parse', 'HEAD:a').strip()
    root = git('rev-parse', 'HEAD^{tree}').strip()
    sub = git('rev-parse', 'HEAD:sub').strip()
    args = [*base, '-c', 'repack.writebitmaps=false']
    prefix = '../other/objects/pack/pack'
    if case == 'filter-gc-out':
        candidate(repo, tool, *args, '-c', 'gc.cruftPacks=false', '-c', 'gc.repackFilter=blob:none',
                  '-c', 'gc.repackFilterTo=' + prefix, 'gc')
    elif case == 'filter-out':
        candidate(repo, tool, *args, 'repack', '-a', '-d', '--filter=blob:limit=5k', '--filter-to=' + prefix)
    elif case == 'filter-combine':
        candidate(repo, tool, *args, 'repack', '-ad', '--filter=blob:none', '--filter=tree:1')
    else:
        original, = directory.glob('*.pack')
        ids = git(*base, 'rev-list', '--objects', '--all', '--no-object-names').splitlines()
        git(*base, 'pack-objects', 'objects/pack/pack', data=b''.join(i+b'\n' for i in ids if i != big))
        keep = git(*base, 'pack-objects', 'objects/pack/pack', data=big+b'\n').strip().decode()
        for file in directory.glob(original.stem + '.*'):
            file.unlink()
        marker = directory / f'pack-{keep}.keep'
        marker.write_bytes(b'peer')
        flags = ['--pack-kept-objects'] if case == 'filter-pack-kept' else []
        candidate(repo, tool, *args, 'repack', '-ad', '--filter=blob:none', *flags)
        assert marker.read_bytes() == b'peer'
    def members(idx):
        git('verify-pack', str(idx))
        return {line.split()[1] for line in git('show-index', data=idx.read_bytes()).splitlines()}
    packs = [members(p) for p in directory.glob('*.idx')]
    if case in ('filter-gc-out', 'filter-out'):
        assert len(packs) == 1 and big not in packs[0]
        idx, = other.glob('*.idx')
        assert members(idx) == ({big, small} if case == 'filter-gc-out' else {big})
        if case == 'filter-out':
            # A hydrated promisor server can split into the same destination again.
            git(*base, 'config', 'remote.lop.promisor', 'true')
            original, = directory.glob('*.pack')
            original.with_suffix('.promisor').touch()
            assert repo.call(tool, [*args, 'repack', '-ad'])[0]
            for path in other.glob('*.pack'):
                for ext in ('.pack', '.idx'):
                    shutil.copyfile(path.with_suffix(ext), directory / path.with_suffix(ext).name)
                (directory / path.name).with_suffix('.promisor').touch()
            candidate(repo, tool, *args, 'repack', '-ad')
            for path in directory.glob('*.promisor'):
                path.unlink()
            inode = idx.stat().st_ino
            candidate(repo, tool, *args, 'repack', '-ad', '--filter=blob:limit=5k', '--filter-to=' + prefix)
            assert idx.stat().st_ino == inode and members(idx) == {big}
            assert len(list(directory.glob('*.idx'))) == 1
            git(*base, 'config', '--unset', 'remote.lop.promisor')
        (directory.parent / 'info/alternates').write_bytes(os.fsencode(other.parent) + b'\n')
    elif case == 'filter-combine':
        assert len(packs) == 2 and {small, big, sub} in packs and all(root not in p for p in packs if sub in p)
    else:
        assert len(packs) == 3 and {big} in packs
        assert ({big, small} if flags else {small}) in packs
    git(*base, 'fsck', '--full')


def check_import_rollup(repo, tool):
    git = repo.setup
    for batch, (start, count) in enumerate([(1, 1), (2, 1), (2, 3), (6, 9)]):
        data = ''
        for i in range(start, start + count):
            data += f'commit HEAD\ncommitter A <a@b> {1500000000 + batch * 100 + i} +0000\ndata <<EOF\ncommit {i}\nEOF\n'
            if batch and i == start:
                data += 'from HEAD^0\n'
            data += f'M 644 inline {i}.t\ndata <<EOF\ncontent {i}\nEOF\n\n'
        code, _, err = repo.call(tool, ['-c', 'fastimport.unpacklimit=0', 'fast-import'], data.encode())
        assert not code, err
        candidate(repo, tool, 'checkout', '-f', 'HEAD')
    directory = repo.root / '.git/objects/pack'
    def sizes():
        return {p: len(git('show-index', data=p.read_bytes()).splitlines()) for p in directory.glob('*.idx')}
    before = sizes()
    assert sorted(before.values()) == [3, 3, 7, 27] and not list(directory.glob('*.keep')), before
    candidate(repo, tool, 'repack', '--geometric', '2', '-d')
    after = sizes()
    assert sorted(after.values()) == [13, 27] and len(before.keys() & after.keys()) == 1, after
    git('fsck', '--full')


def check_import_loose(repo, tool):
    # Mix delimited, empty, similar window candidates and streamed bodies.
    shared = hashlib.shake_256(b'base').digest(512)
    bodies = [b'first\n', b'', shared + b'a', shared + b'b', shared * 8, b'first\n']
    ids = [repo.setup('hash-object', '--stdin', data=body).strip() for body in bodies]
    stream = bytearray()
    expected = bytearray()
    for mark, (body, oid) in enumerate(zip(bodies, ids), 1):
        stream.extend(f'blob\nmark :{mark}\n'.encode())
        if body.endswith(b'\n'):
            stream.extend(b'data <<END\n' + body + b'END\n')
        else:
            stream.extend(f'data {len(body)}\n'.encode() + body + b'\n')
        stream.extend(f'cat-blob :{mark}\n'.encode())
        expected.extend(oid + f' blob {len(body)}\n'.encode() + body + b'\n')
    stream.extend(b'checkpoint\ncommit refs/heads/imported\ncommitter A <a@b> 1500000000 +0000\ndata 3\nmsg\n')
    for mark in range(1, len(bodies) + 1):
        stream.extend(f'M 100644 :{mark} file{mark}\n'.encode())
    stream.extend(b'\ndone\n')
    args = ['-c', 'fastimport.unpacklimit=20', '-c', 'core.bigFileThreshold=1k',
            '-c', 'core.fsync=loose-object', '-c', 'core.fsyncMethod=batch', 'fast-import', '--quiet']
    code, out, err = repo.call(tool, args, bytes(stream))
    assert code == 0 and out == expected, (code, err)
    for mark, body in enumerate(bodies, 1):
        assert repo.setup('cat-file', 'blob', f'imported:file{mark}') == body
    root = repo.root / '.git/objects'
    assert not list(root.glob('tmp*')) and not list((root / 'pack').iterdir())
    assert len(objects(repo)) == len(set(ids)) + 2
    repo.setup('fsck', '--strict', '--full')


def check_import_sources(repo, tool):
    seed(repo)
    git = repo.setup
    blobs = [b'tiny', b'x' * 200, b'y' * 8192]
    for i, data in enumerate(blobs):
        repo.write(str(i), data)
    git('add', '.')
    git('commit', '-qm', 'objects')
    git('repack', '-ad')
    directory = repo.root / '.git/objects/pack'
    source, = directory.glob('*.idx')
    stream = b''
    expected = b''
    for n, data in enumerate(blobs, 1):
        oid = git('hash-object', '--stdin', data=data).strip()
        stream += f'blob\nmark :{n}\ndata {len(data)}\n'.encode() + data + f'\ncat-blob :{n}\ncheckpoint\n'.encode()
        expected += oid + f' blob {len(data)}\n'.encode() + data + b'\n'
    args = ['-c', 'fastimport.unpacklimit=0', '-c', 'core.bigFileThreshold=1k', 'fast-import']
    code, out, err = repo.call(tool, args, stream)
    assert not code and out == expected and list(directory.glob('*.idx')) == [source], (code, err)
    marker = source.with_suffix('.keep')
    marker.write_bytes(b'peer')
    code, out, err = repo.call(tool, args, stream)
    assert not code and out == expected and marker.read_bytes() == b'peer', (code, err)
    assert len(list(directory.glob('*.idx'))) == 4
    git('fsck', '--full')


def check_expiry_pass(repo, tool):
    seed(repo)
    git = repo.setup
    tip = git('rev-parse', 'HEAD').strip()
    child = git('commit-tree', 'HEAD^{tree}', '-p', 'HEAD', '-m', 'child').strip()
    other = git('commit-tree', 'HEAD^{tree}', '-m', 'other').strip()
    for name, target in [('a-live', child), ('b-dead', other), ('c-live', child)]:
        git('branch', name)
        git('update-ref', 'refs/heads/' + name, target.decode())
    git('repack', '-ad')
    candidate(repo, tool, '-c', 'gc.reflogExpire=never', '-c', 'gc.reflogExpireUnreachable=all',
              'maintenance', 'run', '--task=reflog-expire', '--no-detach')
    for name in ['a-live', 'c-live']:
        assert git('reflog', 'show', '--format=%H', name).splitlines() == [child, tip]
    assert not git('reflog', 'show', '--format=%H', 'b-dead').strip()
    git('fsck', '--full', '--strict', '--no-dangling')


def check_small_history(repo, tool):
    seed(repo)
    for i in range(150):
        repo.write(f'tiny/{i:03}', b'common line\n' * 32 + str(i).encode())
    repo.setup('add', 'tiny')
    repo.setup('commit', '-qm', 'tiny')
    expected = objects(repo)
    # A small indexed pack should have one delta window, including the trees.
    other = repo.base / 'serial'
    shutil.copytree(repo.root, other)
    candidate(repo, tool, '-C', str(other), '-c', 'pack.threads=1', 'repack', '-ad')
    candidate(repo, tool, 'repack', '-ad')
    serial, = (other / '.git/objects/pack').glob('*.pack')
    packed, = (repo.root / '.git/objects/pack').glob('*.pack')
    assert serial.read_bytes() == packed.read_bytes()
    assert objects(repo) == expected
    repo.setup('fsck', '--full')


def check_tiny_gc(repo, tool):
    seed(repo)
    repo.setup('repack', '-ad')
    ids = {repo.setup('hash-object', '-w', '--stdin', data=str(i).encode()).strip() for i in range(130)}
    candidate(repo, tool, 'gc', '--no-detach')
    root = repo.root / '.git/objects'
    table, = (root / 'pack').glob('*.mtimes')
    rows = repo.setup('show-index', data=table.with_suffix('.idx').read_bytes()).splitlines()
    assert {row.split()[1] for row in rows} == ids
    assert {os.fsencode(p.parent.name + p.name) for p in root.glob('??/*')} == ids
    repo.setup('fsck', '--full')


def check_resurrected(repo, tool):
    seed(repo)
    oid = repo.setup('hash-object', '-w', '--stdin', data=b'again').strip().decode()
    candidate(repo, tool, 'repack', '--cruft', '-d')
    root = repo.root / '.git/objects'
    loose = root / oid[:2] / oid[2:]
    receipt = loose.stat().st_ino, loose.stat().st_mtime_ns
    repo.write('again', b'again')
    repo.setup('add', 'again')
    repo.setup('commit', '-qm', 'resurrect')
    assert loose.stat().st_ino == receipt[0]
    receipt = loose.stat().st_ino, loose.stat().st_mtime_ns
    candidate(repo, tool, 'repack', '-d')
    assert (loose.stat().st_ino, loose.stat().st_mtime_ns) == receipt
    candidate(repo, tool, 'repack', '--write-midx=incremental', '--write-bitmap-index')
    repo.setup('rev-list', '--test-bitmap', 'HEAD')
    repo.setup('fsck', '--full')


def check_lazy_catalog(repo, tool):
    seed(repo)
    git = repo.setup
    git('repack', '-ad')
    tip = git('rev-parse', 'HEAD').strip().decode()
    git('init', '-q', '--object-format=' + repo.algo, '../alternate')
    alt = ('-C', '../alternate')
    blob = git(*alt, 'hash-object', '-w', '--stdin', data=b'other')
    git(*alt, 'pack-objects', '.git/objects/pack/pack', data=blob)
    git(*alt, 'prune-packed')
    directory = repo.base / 'alternate/.git/objects'
    repo.write('.git/objects/info/alternates', os.fsencode(directory) + b'\n')
    index, = (directory / 'pack').glob('*.idx')
    key = blob.strip().decode()
    assert repo.call(tool, ['cat-file', '-p', key]) == (0, b'other', b'')
    index.chmod(0o600)
    index.write_bytes(b'truncated')
    for midx in (False, True):
        if midx:
            git('multi-pack-index', 'write')
        assert repo.call(tool, ['cat-file', '-t', tip]) == (0, b'commit\n', b'')
        code, _, err = repo.call(tool, ['cat-file', '-p', key])
        assert code == 128 and b'ignoring index' in err, (code, err)


def check_alternate_entries(repo, tool):
    root = repo.root / '.git/objects'
    # A physical newline inside a quoted name must not select a second store.
    names = ['first\nsecond', 'second"', 'space name', '"broken', 'after']
    ids = []
    for name in names:
        directory = root / name
        directory.mkdir()
        data = name.encode()
        oid = repo.setup('hash-object', '--stdin', data=data).strip().decode()
        loose = directory / oid[:2] / oid[2:]
        loose.parent.mkdir()
        loose.write_bytes(zlib.compress(b'blob %d\0' % len(data) + data))
        ids.append(oid)
    listing = root / 'info/alternates'
    listing.write_bytes(b'# comment\n\n"first\nsecond"\n"space\\040name"\n""\n"broken\nafter')
    for index, oid in enumerate(ids):
        args = ['cat-file', 'blob', oid]
        result = repo.call(tool, args)
        assert (result[0] == 0) == (index != 1), (index, result)
        if index != 1:
            assert result[1] == names[index].encode(), result
    for entries in (listing.read_bytes(), b'after\0\nsecond"\n', b'"first\\nsecond"\nafter\n'):
        listing.write_bytes(entries)
        args = ['count-objects', '-v']
        expected = repo.call(repo.git, args)
        assert expected[0] == 0 and not expected[2], expected
        assert repo.call(tool, args) == expected, entries


def check_alternate_depth(repo, tool):
    root = repo.root / '.git/objects'
    chain = [root] + [repo.base / f'store-{i}' for i in range(1, 8)]
    for directory in chain[1:]:
        (directory / 'info').mkdir(parents=True)
    for parent, child in zip(chain, chain[1:]):
        (parent / 'info/alternates').write_bytes(os.fsencode(os.path.relpath(child, parent)) + b'\n')
    boundary = chain[6] / 'info/alternates'
    args = ['count-objects', '-v']
    for entry in (boundary.read_bytes(), b'# only comments\n\n', b'""\n'):
        boundary.write_bytes(entry)
        expected = repo.call(repo.git, args)
        assert expected[0] == 0 and expected[1].count(b'alternate: ') == 6, expected
        assert (b'nesting too deep' in expected[2]) == entry.startswith(b'..'), expected
        actual = repo.call(tool, args)
        assert actual == expected, (actual, expected)
    # A previously truncated child can still be found through another root link.
    boundary.write_bytes(b'../store-7\n')
    (root / 'info/alternates').write_bytes(os.fsencode(chain[1]) + b'\n' + os.fsencode(chain[7]))
    (chain[7] / 'info/alternates').write_bytes(os.fsencode(root))
    expected = repo.call(repo.git, args)
    assert expected[1].count(b'alternate: ') == 7, expected
    assert repo.call(tool, args) == expected


def check_alternate_order(repo, tool):
    root = repo.root / '.git/objects'
    env, shared, local = [repo.base / name for name in ('env:store', 'shared', 'local')]
    for directory in (env, shared, local):
        (directory / 'info').mkdir(parents=True)
    (env / 'info/alternates').write_bytes(b'../shared\n')
    (shared / 'info/alternates').write_bytes(os.fsencode(root))
    (local / 'info/alternates').write_bytes(b'../shared\n')
    (root / 'info/alternates').write_bytes(os.fsencode(local) + b'\n' + os.fsencode(shared))
    repo.env['GIT_ALTERNATE_OBJECT_DIRECTORIES'] = '"../env:store":../shared'
    args = ['count-objects', '-v']
    expected = repo.call(repo.git, args)
    assert expected[0] == 0 and not expected[2], expected
    rows = [line for line in expected[1].splitlines() if line.startswith(b'alternate: ')]
    assert [line.rstrip(b'"').split(b'/')[-1] for line in rows] == [b'env:store', b'shared', b'local'], rows
    assert repo.call(tool, args) == expected


def check_alternate_diagnostics(repo, tool):
    root = repo.root / '.git/objects'
    (root / 'not-directory').touch()
    (root / 'valid').mkdir()
    (root / 'info/alternates').write_bytes(b'missing\nnot-directory\nmissing/child\nvalid\n./valid\n')
    args = ['count-objects', '-v']
    expected = repo.call(repo.git, args)
    assert expected[0] == 0 and expected[1].count(b'alternate: ') == 1, expected
    assert expected[2].count(b'does not exist') == 2 and b'unable to normalize' in expected[2], expected
    actual = repo.call(tool, args)
    assert actual == expected, (actual, expected)


def check_borrowed_geometry(repo, tool):
    git = repo.setup
    git('init', '-q', '--object-format=' + repo.algo, '../alternate')
    ids = set()
    for prefix, data in [((), b'local'), (('-C', '../alternate'), b'borrowed')]:
        oid = git(*prefix, 'hash-object', '-w', '--stdin', data=data)
        ids.add(oid.strip())
        git(*prefix, 'pack-objects', '.git/objects/pack/pack', data=oid)
        git(*prefix, 'prune-packed')
    alternate = repo.base / 'alternate/.git/objects'
    link = repo.write('.git/objects/info/alternates', os.fsencode(alternate) + b'\n')
    directory = repo.root / '.git/objects/pack'

    def snapshot(path):
        return {p: (p.stat().st_ino, p.stat().st_mtime_ns, p.read_bytes()) for p in path.iterdir()}

    before = snapshot(alternate / 'pack')
    local = snapshot(directory)
    candidate(repo, tool, 'repack', '--geometric=2', '-ld')
    assert local == snapshot(directory)
    candidate(repo, tool, 'repack', '--geometric=2', '-d', '--write-midx')
    assert before == snapshot(alternate / 'pack')
    link.unlink()
    index, = directory.glob('*.idx')
    assert {row.split()[1] for row in git('show-index', data=index.read_bytes()).splitlines()} == ids
    git('multi-pack-index', 'verify')
    git('verify-pack', str(index))


def check_kept_geometry(repo, tool, bitmap=True):
    seed(repo)
    repo.setup('repack', '-ad')
    directory = repo.root / '.git/objects/pack'
    kept, = directory.glob('*.idx')
    kept.with_suffix('.keep').write_text('peer')
    old = {p: (p.stat().st_ino, p.read_bytes()) for p in directory.iterdir()}
    repo.write('next', b'next')
    repo.setup('add', 'next')
    repo.setup('commit', '-qm', 'next')
    repo.setup('repack', '-d')
    flags = ['--write-midx', '--write-bitmap-index'] if bitmap else []
    candidate(repo, tool, 'repack', '-d', '--geometric=2', *flags, '--pack-kept-objects')
    assert old == {p: (p.stat().st_ino, p.read_bytes()) for p in old}
    new, = [p for p in directory.glob('*.idx') if p != kept]
    assert len(repo.setup('show-index', data=new.read_bytes()).splitlines()) == len(objects(repo))
    if bitmap:
        repo.setup('multi-pack-index', 'verify')
        repo.setup('rev-list', '--test-bitmap', 'HEAD')
    repo.setup('fsck', '--full')


def check_small_repack(repo, tool):
    seed(repo)
    git = repo.setup
    ids = []
    for size in (0, 8, 24, 25, 127, 128, 129, 1024):
        ids.append(git('hash-object', '-w', '--stdin', data=b'b' * size).strip().decode())
    path = repo.root / '.git/objects' / ids[1][:2] / ids[1][2:]
    raw = path.read_bytes()
    for damaged in (raw[:-1], raw + b'junk', zlib.compress(b'blob 8\0aaaaaaaa')):
        path.unlink()
        path.write_bytes(damaged)
        assert repo.call(tool, ['repack', '--cruft', '-d'])[0]
        assert repo.call(tool, ['gc', '--no-detach'])[0]
        assert path.read_bytes() == damaged
    path.write_bytes(raw)
    candidate(repo, tool, 'gc', '--no-detach')
    for oid in ids:
        git('cat-file', '-e', oid)
    git('fsck', '--full')


def check_gc_filter(repo, tool):
    seed(repo)
    git = repo.setup
    git('clone', '--bare', '--no-local', '.', '../bare')
    base = ['-C', '../bare']
    candidate(repo, tool, *base, '-c', 'gc.cruftPacks=false', 'gc')
    directory = repo.base / 'bare/objects/pack'
    assert len(list(directory.glob('*.pack'))) == 1
    candidate(repo, tool, *base, '-c', 'gc.repackFilter=blob:none', '-c', 'repack.writeBitmaps=false',
              '-c', 'gc.cruftPacks=false', 'gc')
    kinds = []
    for idx in directory.glob('*.idx'):
        kinds.append({line.split()[1] for line in git(*base, 'verify-pack', '-v', str(idx)).splitlines()
                      if len(line.split()[0]) == hashlib.new(repo.algo).digest_size * 2})
    assert len(kinds) == 2 and {b'blob'} in kinds and {b'commit', b'tree'} in kinds, kinds
    git(*base, 'fsck', '--full')


def check_filter_preflight(repo, tool):
    seed(repo)
    repo.setup('repack', '-adn')
    repo.setup('init', '--bare', '../filtered.git')
    before = repo.state(raw=True)
    args = ['-c', 'gc.repackFilter=blob:none', '-c', 'gc.repackFilterTo=../filtered.git/objects/pack/pack',
            '-c', 'gc.cruftPacks=false', 'gc', '--no-detach']
    code, out, err = repo.call(tool, args)
    assert code and not out and b'not supported by fori yet: filtered gc repack' in err, (code, out, err)
    assert repo.state(raw=True) == before
    # A promisor configured only via remote.* (without the extension) is
    # sufficient. Never run destructive maintenance on an incomplete walk.
    for setting in ('remote.origin.promisor=true', 'remote.cache.partialclonefilter=blob:none'):
        for command in (['prune', '--expire', '2.weeks.ago', '--exclude-promisor-objects'],
                        ['prune', '--expire=now'], ['repack', '-ad'], ['gc', '--no-detach']):
            code, out, err = repo.call(tool, ['-c', setting, *command])
            assert code and not out and b'not supported by fori yet' in err, (setting, command, code, out, err)
            assert repo.state(raw=True) == before


def pack_members(repo, tool, *flags, data=b''):
    results = []
    for binary in (repo.git, tool):
        code, pack, err = repo.call(binary, ['pack-objects', '--stdout', *flags], data)
        assert code == 0, (flags, code, err)
        path = repo.write('result.pack', pack)
        repo.setup('index-pack', path.name)
        index = path.with_suffix('.idx')
        results.append(sorted(line.split()[1] for line in repo.setup('show-index', data=index.read_bytes()).splitlines()))
        index.unlink()
        path.unlink()
    assert results[0] == results[1], (flags, results)
    return results[1]


def check_pack_follow(repo, tool):
    seed(repo)
    stem = '.git/objects/pack/pack'
    tree = repo.setup('rev-parse', 'HEAD^{tree}')
    blob = repo.setup('ls-tree', 'HEAD').split()[2]
    digest = repo.setup('pack-objects', stem, data=tree).strip()
    line = b'pack-'+digest+b'.pack\n'
    assert pack_members(repo, tool, '--stdin-packs=follow', data=line) == sorted([blob, tree.strip()])
    assert pack_members(repo, tool, '--stdin-packs=follow', data=b'!'+line) == [blob]
    assert not pack_members(repo, tool, '--stdin-packs=follow', data=b'^'+line)


def check_existing_bitmap(repo, tool, case):
    seed(repo)
    git = repo.setup
    pack = repo.root / '.git/objects/pack'
    cmd = ['repack', '--write-midx=incremental', '--write-bitmap-index']
    if case == 'kept-layer':
        git('repack', '-d')
        next(pack.glob('*.pack')).with_suffix('.keep').touch()
        cmd.extend(['-d', '--geometric=2'])
    else:
        git('hash-object', '-w', '--stdin', data=b'cruft\n')
        git('repack', '--cruft', '-d')
    repo.write('b', b'cruft\n')
    git('add', 'b')
    git('commit', '-qm', 'second')
    git('repack', '-d')
    before = {p: p.stat().st_ino for p in pack.glob('pack-*')}
    candidate(repo, tool, *cmd)
    assert before == {p: p.stat().st_ino for p in pack.glob('pack-*')}
    git('multi-pack-index', 'verify')
    git('rev-list', '--test-bitmap', 'HEAD')
    candidate(repo, tool, 'multi-pack-index', 'verify')


def check_incremental_policy(repo, tool, case):
    layout, mode = case.removeprefix('layer-policy-').split('-')
    git = repo.setup
    seed(repo)
    directory = repo.root / '.git/objects/pack'
    layers = directory / 'multi-pack-index.d'
    chain = layers / 'multi-pack-index-chain'
    prior = layout in ('chain', 'mapped', 'base', 'geochain', 'geomapped', 'geobase', 'geopair', 'geodeep')
    idle = layout in ('idle', 'geoidle', 'base', 'geobase')
    if layout == 'geodeep':
        # Keep the base larger than twice the three-row middle layer.
        for i in range(8):
            repo.write(f'base{i}', str(i).encode())
        git('add', '.')
        git('commit', '-qm', 'wide base')
    if layout not in ('loose', 'geoloose'):
        git('repack', '-adn')
        donor, = directory.glob('*.idx')
        if layout in ('kept', 'geokept', 'chain'):
            donor.with_suffix('.keep').write_bytes(b'peer')
        if layout == 'geopair':
            # Two equal packs would collapse if the below-threshold tip
            # were incorrectly treated as unindexed geometric inputs.
            repo.write('a', b'second\n')
            git('commit', '-qam', 'second')
            git('repack', '-dn')
        if prior:
            flags = ['--bitmap'] if layout in ('mapped', 'geomapped') or mode == 'ordered' else []
            git('multi-pack-index', 'write', '--incremental', *flags)
            if layout == 'geodeep':
                repo.write('a', b'next\n')
                git('commit', '-qam', 'middle')
                git('repack', '-dn')
                git('multi-pack-index', 'write', '--incremental', *flags)
                assert len(chain.read_text().splitlines()) == 2
        if not idle:
            git('commit', '--allow-empty', '-qm', 'new tip')
    prefix = chain.read_text().splitlines() if prior else []
    original = {p: (p.stat().st_ino, p.read_bytes()) for p in directory.rglob('*') if p.is_file()}
    before = objects(repo)
    tip = git('rev-parse', 'HEAD').strip()
    if mode in ('off', 'configured'):
        git('config', 'pack.writeBitmaps', 'true')
    if mode == 'config':
        git('config', 'repack.packKeptObjects', 'true')
    base = []
    if mode not in ('work', 'key'):
        git('config', 'core.bare', 'true')
        base = ['-C', '.git']
    if mode == 'key':
        base.extend(['-c', 'repack.packKeptObjects'])
    args = ['repack', '-n', '--write-midx=incremental']
    if layout.startswith('geo'):
        args.extend(['-d', '--geometric=2'])
    if mode == 'quiet':
        args.append('-q')
    if mode in ('on', 'ordered'):
        args.append('--write-bitmap-index')
    if mode == 'off':
        args.append('--no-write-bitmap-index')
    if mode == 'copy':
        args.append('--pack-kept-objects')
    code, out, err = repo.call(tool, [*base, *args])
    expected = b'Nothing new to pack.\n' if idle and mode != 'quiet' else b''
    assert (code, out) == (0, expected), (case, code, out, err)
    assert all((p.stat().st_ino, p.read_bytes()) == image for p, image in original.items() if p != chain), case
    names = chain.read_text().splitlines()
    assert names[:len(prefix)] == prefix and len(names) == len(prefix) + int(not (idle and prior)), case
    assert not (directory / 'multi-pack-index').exists()
    assert not list(directory.glob('*.bitmap')) and not list(layers.glob('*.lock'))
    assert set(directory.glob('*.keep')) == {p for p in original if p.suffix == '.keep'}
    indexes = set(directory.glob('*.idx'))
    assert set(directory.glob('*.pack')) == {idx.with_suffix('.pack') for idx in indexes}
    seen = set()
    for idx in indexes:
        git(*base, 'verify-pack', str(idx))
        rows = {row.split()[1] for row in git(*base, 'show-index', data=idx.read_bytes()).splitlines()}
        # Kept copying does not turn an incremental append into a full repack.
        assert not seen.intersection(rows), (case, rows)
        seen.update(rows)
    assert seen == before and git(*base, 'rev-parse', 'HEAD').strip() == tip
    paths = []
    for name in names:
        raw = (layers / f'multi-pack-index-{name}.midx').read_bytes()
        assert raw[-len(name)//2:].hex() == name
        chunks = {raw[i:i+4]: int.from_bytes(raw[i+4:i+12], 'big') for i in range(12, 12 + 12*raw[6], 12)}
        paths.extend(raw[chunks[b'PNAM']:].split(b'\0')[:int.from_bytes(raw[8:12], 'big')])
    assert sorted(paths) == sorted(p.name.encode() for p in indexes), (case, paths)
    maps = {p.name for p in layers.glob('*.bitmap')}
    expected_maps = {p.name for p in original if p.suffix == '.bitmap'}
    if mode in ('on', 'configured', 'ordered') and not (idle and prior):
        expected_maps.add(f'multi-pack-index-{names[-1]}.bitmap')
        git(*base, 'rev-list', '--test-bitmap', 'HEAD')
    assert maps == expected_maps, (case, maps, expected_maps)
    git(*base, 'multi-pack-index', 'verify')
    git(*base, 'fsck', '--full', '--strict')


def check_layer_policy_guard(repo, tool, case):
    git = repo.setup
    seed(repo)
    packs = repo.root / '.git/objects/pack'
    git('repack', '-adn')
    mode = case.removeprefix('layer-guard-')
    if mode != 'initial':
        git('multi-pack-index', 'write', '--incremental')
    if mode in ('initial', 'unindexed', 'merge'):
        repo.write('a', b'changed\n')
        git('commit', '-qam', 'second donor')
        git('repack', '-dn')
        if mode == 'merge':
            git('multi-pack-index', 'write', '--incremental')
            chain = packs / 'multi-pack-index.d/multi-pack-index-chain'
            prefix = chain.read_text().splitlines()
            assert len(prefix) == 2
    if mode == 'tiny':
        git('commit', '--allow-empty', '-qm', 'one row')
        git('repack', '-dn')
        git('multi-pack-index', 'write', '--incremental')
    if mode == 'locked':
        (packs / 'multi-pack-index.d/multi-pack-index-chain.lock').write_bytes(b'peer')
    git('commit', '--allow-empty', '-qm', 'tip')
    before = verification_image(repo)
    args = ['repack', '-dn', '--geometric=2', '--write-midx=incremental']
    if mode == 'order':
        args.append('--write-bitmap-index')
    code, out, err = repo.call(tool, args)
    if tool == repo.git:
        # Git can compact an initial pair or equal layers. Missing order
        # can also be diagnosed after installing the fresh loose tip.
        expected = {'initial': 0, 'merge': 0, 'unindexed': 255, 'locked': 128, 'order': 255, 'tiny': 255}[mode]
        assert code == expected, (case, code, out, err)
        if mode == 'merge':
            assert not set(prefix).intersection(chain.read_text().splitlines())
    else:
        assert code == (255 if mode == 'order' else 128) and not out and err, (case, code, out, err)
        assert verification_image(repo) == before, case
    git('fsck', '--full', '--strict')


def check_append_bitmap(repo, tool):
    seed(repo)
    chain = repo.root / '.git/objects/pack/multi-pack-index.d/multi-pack-index-chain'
    for i in range(2):
        repo.setup('commit', '--allow-empty', '-qm', str(i))
        candidate(repo, tool, 'repack', '--write-midx=incremental', '--write-bitmap-index')
        assert len(chain.read_text().splitlines()) == i + 1
        repo.setup('multi-pack-index', 'verify')
        repo.setup('rev-list', '--test-bitmap', 'HEAD')
        candidate(repo, tool, 'multi-pack-index', 'verify')


def external_layer_order(chain, preferred):
    """Write a standalone reverse index for a plain incremental layer."""
    name = chain.read_text().splitlines()[-1]
    path = chain.with_name(f'multi-pack-index-{name}.midx')
    raw = path.read_bytes()
    chunks = {raw[i:i+4]: int.from_bytes(raw[i+4:i+12], 'big') for i in range(12, 12+12*raw[6], 12)}
    assert b'RIDX' not in chunks and b'LOFF' not in chunks
    names = raw[chunks[b'PNAM']:].split(b'\0')[:int.from_bytes(raw[8:12], 'big')]
    slot = names.index(preferred.name.encode())
    end = chunks[b'OIDF'] + 1024
    count = int.from_bytes(raw[end-4:end], 'big')
    def order(row):
        at = chunks[b'OOFF'] + row*8
        pack = int.from_bytes(raw[at:at+4], 'big')
        return pack != slot, pack, int.from_bytes(raw[at+4:at+8], 'big')
    rows = sorted(range(count), key=order)
    assert not order(rows[0])[0]
    body = b'RIDX\0\0\0\1' + (1 if len(name) == 40 else 2).to_bytes(4, 'big')
    body += b''.join(i.to_bytes(4, 'big') for i in rows) + bytes.fromhex(name)
    reverse = path.with_suffix('.rev')
    reverse.write_bytes(body + hashlib.new('sha1' if len(name) == 40 else 'sha256', body).digest())
    return reverse


def check_rollup_bases(repo, tool, mode):
    git = repo.setup
    shared = git('hash-object', '-w', '--stdin', data=b'shared base row').strip()
    # Weight: 12 physical tip rows (10 unique) absorb 22 base rows.
    # Boundary: only after adding the middle layer can the tip absorb 31.
    extra = {'weight': 12, 'boundary': 21}.get(mode, 0)
    directory = repo.root / '.git/objects/pack'
    layers = directory / 'multi-pack-index.d'
    chain = layers / 'multi-pack-index-chain'
    write = ['multi-pack-index', 'write', '--incremental']
    sidecar = mode.startswith('rev-') and mode not in ('rev-shadow', 'rev-middle')
    bad_header = mode in ('rev-short', 'rev-long', 'rev-signature', 'rev-version', 'rev-hash', 'rev-single-short')
    if mode in ('v2', 'rev-v2'):
        git('config', 'midx.version', '2')
    if mode == 'external':
        repo.env['GIT_TEST_MIDX_WRITE_REV'] = '1'
    def pack(i):
        repo.write('row', str(i).encode())
        git('add', 'row')
        git('commit', '-qm', f'row {i}')
        data = b'HEAD\n^HEAD^\n' if i else b'HEAD\n'
        if i == 0:
            for n in range(extra):
                data += git('hash-object', '-w', '--stdin', data=f'extra {n}'.encode())
        if i < 3:
            data += shared + b'\n'
        elif mode == 'weight':
            data += git('hash-object', '-w', '--stdin', data=b'shared tip row')
        name = git('pack-objects', '--revs', '.git/objects/pack/pack', data=data).strip().decode()
        return directory / f'pack-{name}.idx'
    bases = sorted(pack(i) for i in range(1 if mode.startswith('rev-single') else 3))
    preferred = bases[0 if mode in ('first', 'rev-first') else -1]
    for idx in bases:
        age = 1400000000 if idx == preferred else 1500000000
        os.utime(idx.with_suffix('.pack'), (age, age))
    if mode == 'missing':
        git(*write)
    elif sidecar:
        git(*write, '--preferred-pack=' + preferred.name)
        reverse = external_layer_order(chain, preferred)
        raw = reverse.read_bytes()
        if bad_header:
            if mode.endswith('-short'):
                raw = raw[:11]
            elif mode == 'rev-long':
                raw += b'\0'
            else:
                at = {'rev-signature': 0, 'rev-version': 4, 'rev-hash': 8}[mode]
                raw = raw[:at] + b'\0\0\0\7' + raw[at+4:]
            reverse.write_bytes(raw)
    else:
        git(*write, '--bitmap', '--preferred-pack=' + preferred.name)
    if mode == 'rev-shadow':
        name, = chain.read_text().splitlines()
        (layers / f'multi-pack-index-{name}.rev').write_bytes(b'ignored beside RIDX')
    if mode in ('deep', 'middle', 'deep-plain', 'boundary', 'rev-deep', 'rev-middle'):
        bases.extend(pack(i) for i in range(3, 5))
        git(*write, *([] if mode in ('middle', 'rev-middle') else ['--bitmap']))
        if mode == 'rev-middle':
            external_layer_order(chain, bases[-1])
    repo.env.pop('GIT_TEST_MIDX_WRITE_REV', None)
    tip = [pack(i) for i in range(len(bases), len(bases) + 3)]
    git('prune-packed')
    git(*write, *(['--bitmap'] if mode == 'tip' else []))
    old = chain.read_text().splitlines()
    assert len(old) == (3 if len(bases) == 5 else 2)
    before = {p: (p.stat().st_ino, p.read_bytes()) for p in directory.rglob('*') if p.is_file()}
    expected = objects(repo)
    bitmap = mode not in ('plain', 'deep-plain', 'missing', 'rev-plain')
    args = ['-c', 'repack.midxNewLayerThreshold=3', 'repack', '-dn', '--geometric=2', '--write-midx=incremental']
    if bitmap:
        args.append('--write-bitmap-index')
    if mode == 'rev-last' and tool != repo.git:
        # The preferred pack has four rows. Keep a valid checksum and
        # permutation but reverse offsets or split the preferred run.
        width = hashlib.new(repo.algo).digest_size
        for other in (20, 28):
            body = bytearray(raw[:-width])
            body[16:20], body[other:other+4] = body[other:other+4], body[16:20]
            reverse.write_bytes(body + hashlib.new(repo.algo, body).digest())
            damaged = {p: (p.stat().st_ino, p.read_bytes()) for p in directory.rglob('*') if p.is_file()}
            code, out, err = repo.call(tool, args)
            assert (code, out) == (128, b'') and b'reverse index order' in err, (code, err)
            assert {p: (p.stat().st_ino, p.read_bytes()) for p in directory.rglob('*') if p.is_file()} == damaged
        reverse.write_bytes(raw)
    code, out, err = repo.call(tool, args)
    if mode in ('missing', 'middle') or bad_header:
        assert (code, out) == (255, b'') and b'preferred pack' in err, (mode, code, err)
        assert all((p.stat().st_ino, p.read_bytes()) == row for p, row in before.items())
        if tool != repo.git:
            assert {p for p in directory.rglob('*') if p.is_file()} == before.keys()
    else:
        assert (code, out) == (0, b''), (mode, code, err)
        current, = chain.read_text().splitlines()
        assert current not in old
        raw = (layers / f'multi-pack-index-{current}.midx').read_bytes()
        indexes = set(directory.glob('*.idx'))
        assert not indexes.intersection(tip) and len(indexes - set(bases)) == 1
        assert int.from_bytes(raw[8:12], 'big') == len(indexes)
        for idx in indexes:
            git('verify-pack', str(idx))
            assert raw.count(idx.name.encode() + b'\0') == 1
        for p, row in before.items():
            if p.with_suffix('.idx') in bases or (tool != repo.git and p.parent == layers and p.suffix == '.rev'):
                assert (p.stat().st_ino, p.read_bytes()) == row
        def chunk(name):
            at = next(i for i in range(12, 12 + raw[6]*12, 12) if raw[i:i+4] == name)
            return int.from_bytes(raw[at+4:at+12], 'big')
        def owner(row):
            offset = chunk(b'OOFF') + 8 * row
            slot = int.from_bytes(raw[offset:offset+4], 'big')
            return raw[chunk(b'PNAM'):].split(b'\0')[slot]
        assert owner(sorted(expected).index(shared)) == preferred.name.encode(), mode
        if bitmap:
            first = chunk(b'RIDX')
            assert owner(int.from_bytes(raw[first:first+4], 'big')) == preferred.name.encode()
            git('rev-list', '--test-bitmap', 'HEAD')
    assert not list(directory.rglob('*.lock')) and not list(directory.glob('*.keep'))
    git('multi-pack-index', 'verify')
    assert objects(repo) == expected
    git('fsck', '--strict', '--full')


def check_rollup_reuse(repo, tool, bitmap):
    git = repo.setup
    directory = repo.root / '.git/objects/pack'
    layers = directory / 'multi-pack-index.d'
    chain = layers / 'multi-pack-index-chain'
    for i in range(3):
        oid = git('hash-object', '-w', '--stdin', data=hashlib.shake_256(bytes([i])).digest(1 << 19))
        git('update-ref', f'refs/tags/t{i}', oid.strip().decode())
        git('pack-objects', '.git/objects/pack/pack', data=oid)
    git('prune-packed')
    git('multi-pack-index', 'write', '--incremental', *(['--bitmap'] if bitmap else []))
    args = ['-c', 'repack.midxNewLayerThreshold=2', 'repack', '-dn', '--geometric=2',
            '--write-midx=incremental', '--max-pack-size=1m']
    if bitmap:
        args.append('--write-bitmap-index')
    expected = objects(repo)
    for _ in range(3):
        candidate(repo, tool, *args)
        name, = chain.read_text().splitlines()
        active = layers / f'multi-pack-index-{name}.midx'
        raw = active.read_bytes()
        assert active.with_suffix('.bitmap').is_file() == bitmap
        assert int.from_bytes(raw[8:12], 'big') == 3
        indexes = list(directory.glob('*.idx'))
        assert len(indexes) == 3 and not list(directory.glob('*.keep'))
        for idx in indexes:
            assert idx.name.encode() + b'\0' in raw
            git('verify-pack', str(idx))
            assert len(git('show-index', data=idx.read_bytes()).splitlines()) == 1
        git('multi-pack-index', 'verify')
        assert objects(repo) == expected
        git('fsck', '--strict', '--full')
    if bitmap and tool != repo.git:
        # A valid checksum alone cannot authorize reuse of an active bitmap.
        sidecar = active.with_suffix('.bitmap')
        original = sidecar.read_bytes()
        body = bytearray(original[:-hashlib.new(repo.algo).digest_size])
        body[-1] ^= 1
        peer = repo.root / 'peer'
        peer.write_bytes(body + hashlib.new(repo.algo, body).digest())
        peer.replace(sidecar)
        before = {p: (p.stat().st_ino, p.read_bytes()) for p in directory.rglob('*') if p.is_file()}
        code, out, _ = repo.call(tool, args)
        assert (code, out) == (128, b'')
        assert before == {p: (p.stat().st_ino, p.read_bytes()) for p in directory.rglob('*') if p.is_file()}
        peer.write_bytes(original)
        peer.replace(sidecar)
        candidate(repo, tool, *args)
        git('multi-pack-index', 'verify')
        git('fsck', '--strict', '--full')


def check_rollup_limit(repo, tool, case):
    git = repo.setup
    mode = case.removeprefix('rollup-limit-')
    if mode in ('base', 'base-bitmap'):
        refs = git('rev-parse', '--show-ref-format').strip().decode()
        variants = ('first', 'last', 'v2', 'tip', 'external', 'deep', 'boundary', 'weight') if mode == 'base-bitmap' else (
            'plain', 'deep-plain', 'missing', 'middle')
        for variant in variants:
            check_rollup_bases(Repo(repo.base / variant, repo.git, f'{repo.algo}-{refs}'), tool, variant)
    bitmap = mode.endswith('-bitmap')
    mode = mode.removesuffix('-bitmap')
    directory = repo.root / '.git/objects/pack'
    layers = directory / 'multi-pack-index.d'
    chain = layers / 'multi-pack-index-chain'
    flat = directory / 'multi-pack-index'
    flags = ['--bitmap'] if bitmap else []
    write = ['multi-pack-index', 'write', '--incremental', *flags]
    append = mode in ('initial', 'append')
    layered = mode not in ('plain', 'loose', 'flat', 'kept', 'additive')
    preserved = {}
    if mode in ('append', 'base', 'ordered', 'kept'):
        seed(repo)
        git('repack', '-adn')
        base, = directory.glob('*.pack')
        if mode == 'kept':
            base.with_suffix('.keep').write_bytes(b'peer\n')
        else:
            git(*write, *(['--bitmap'] if mode == 'ordered' else []))
        preserved = {p: (p.stat().st_ino, p.read_bytes()) for p in directory.glob(base.stem + '.*')}
    for i in range(3):
        repo.write('large', hashlib.shake_256(bytes([i])).digest(360000))
        git('add', 'large')
        git('commit', '-qm', f'large {i}')
        if not append and mode != 'loose':
            revs = b'HEAD\n' if i == 0 and not preserved else b'HEAD\n^HEAD^\n'
            git('pack-objects', '--revs', '.git/objects/pack/pack', data=revs)
    if not append and mode != 'loose':
        git('prune-packed')
        if layered:
            git(*write)
    prior = chain.read_bytes() if chain.exists() else b''
    expected = objects(repo)
    donors = set(directory.glob('*.idx')) - preserved.keys()
    if mode == 'additive':
        preserved = {p: (p.stat().st_ino, p.read_bytes()) for p in directory.glob('pack-*')}
    args = ['-c', 'repack.midxNewLayerThreshold=2', 'repack', '-n']
    if not append:
        args.append('--geometric=2')
        if mode != 'additive':
            args.append('-d')
    if layered:
        args.append('--write-midx=incremental')
    elif mode in ('flat', 'kept'):
        args.append('--write-midx')
    if bitmap:
        args.append('--write-bitmap-index')
    if mode == 'config':
        git('config', 'pack.packSizeLimit', '1m')
    else:
        args.append('--max-pack-size=2m' if mode == 'fit' else '--max-pack-size=1m')
    if mode == 'base' and not bitmap:
        # Without reverse order Git cannot identify the preferred base pack.
        before = {p: (p.stat().st_ino, p.read_bytes()) for p in directory.rglob('*') if p.is_file()}
        code, out, err = repo.call(tool, args)
        assert (code, out) == (255, b'') and b'preferred pack' in err, (case, code, out, err)
        assert all((p.stat().st_ino, p.read_bytes()) == row for p, row in before.items())
        extra = {p for p in directory.rglob('*') if p.is_file()} - before.keys()
        if tool == repo.git:
            # Git has already installed its new packs; native checks before publication.
            new = [p for p in extra if p.suffix == '.idx']
            assert len(new) > 1 and all(p.suffix in ('.idx', '.pack', '.rev') for p in extra)
            for idx in new:
                git('verify-pack', str(idx))
        else:
            assert not extra, extra
        git('multi-pack-index', 'verify')
        assert objects(repo) == expected
        git('fsck', '--strict', '--full')
        return
    code, out, err = repo.call(tool, args)
    assert (code, out) == (0, b''), (case, code, out, err)
    assert all((p.stat().st_ino, p.read_bytes()) == row for p, row in preserved.items())
    indexes = set(directory.glob('*.idx'))
    assert set(directory.glob('*.pack')) == {p.with_suffix('.pack') for p in indexes}
    assert not list(directory.rglob('*.lock')) and not list(directory.glob('tmp*'))
    assert set(directory.glob('*.keep')) == {p for p in preserved if p.suffix == '.keep'}
    rows = []
    for idx in indexes:
        git('verify-pack', str(idx))
        if mode == 'additive' and idx in donors:
            continue
        ids = [row.split()[1] for row in git('show-index', data=idx.read_bytes()).splitlines()]
        assert ids and idx.with_suffix('.pack').stat().st_size <= (2 if mode == 'fit' else 1) << 20
        rows.extend(ids)
    assert sorted(rows) == sorted(expected), (case, rows)
    assert (len(indexes - preserved.keys()) > 1) == (mode != 'fit')
    if layered or flat.exists():
        git('multi-pack-index', 'verify')
        if layered:
            names = chain.read_text().splitlines()
            assert len(names) == (2 if mode == 'append' else 1), names
            if mode == 'append':
                assert chain.read_bytes().startswith(prior)
            files = [layers / f'multi-pack-index-{name}.midx' for name in names]
        else:
            files = [flat]
        data = [p.read_bytes() for p in files]
        assert sum(int.from_bytes(raw[8:12], 'big') for raw in data) == len(indexes)
        assert all(sum(idx.name.encode() + b'\0' in raw for raw in data) == 1 for idx in indexes)
    assert flat.exists() == (mode in ('flat', 'kept'))
    assert chain.exists() == layered
    if bitmap:
        git('rev-list', '--test-bitmap', 'HEAD')
    assert objects(repo) == expected
    git('fsck', '--strict', '--full')


def check_missing_order(repo, tool, case):
    mode = case.removeprefix('missing-order-')
    git = repo.setup
    seed(repo)
    pack = repo.root / '.git/objects/pack'
    chain = pack / 'multi-pack-index.d/multi-pack-index-chain'
    flat = pack / 'multi-pack-index'
    write = ['multi-pack-index', 'write', '--incremental']
    if mode.endswith('-v2'):
        git('config', 'midx.version', '2')
    git('repack', '-adn')
    if mode == 'flat':
        git('multi-pack-index', 'write')
        missing = flat.read_bytes()[-len(git('rev-parse', 'HEAD').strip())//2:].hex()
    else:
        git(*write, *(['--bitmap'] if mode == 'ordered-base' else []))
        missing = chain.read_text().strip()
    if mode in ('embedded-tip', 'repack-embedded'):
        # Build a valid global RIDX above the plain layer before removing
        # the lower layer's external order. The tip must still validate.
        index, = pack.glob('*.idx')
        reverse = external_layer_order(chain, index)
        git('commit', '--allow-empty', '-qm', 'ordered')
        git('repack', '-dn')
        git(*write, '--bitmap')
        reverse.unlink()
    if mode in ('deep', 'deep-v2', 'ordered-base', 'external-tip', 'prefix', 'auto', 'repack-deep', 'repack-external',
                'idle-deep', 'idle-quiet', 'compact'):
        prior = set(pack.glob('*.idx'))
        git('commit', '--allow-empty', '-qm', 'middle')
        git('repack', '-dn')
        git(*write)
        if mode in ('external-tip', 'repack-external'):
            tip, = set(pack.glob('*.idx')) - prior
            external_layer_order(chain, tip)
        elif mode != 'prefix':
            missing = chain.read_text().splitlines()[-1]
    if mode in ('short', 'long', 'signature', 'version', 'hash', 'repack-short'):
        index, = pack.glob('*.idx')
        reverse = external_layer_order(chain, index)
        raw = bytearray(reverse.read_bytes())
        if mode.endswith('short'):
            raw.pop()
        elif mode == 'long':
            raw.append(0)
        else:
            raw[{'signature': 0, 'version': 7, 'hash': 11}[mode]] ^= 1
        reverse.write_bytes(raw)
    idle = mode.startswith('idle')
    repack = idle or mode.startswith('repack')
    packed = mode in ('repack-packed', 'repack-quiet', 'repack-alias')
    if not idle and mode not in ('write-idle', 'repack-alias'):
        git('commit', '--allow-empty', '-qm', 'fresh')
        if not repack or packed:
            git('repack', '-dn')
    if mode == 'repack-alias':
        index, = pack.glob('*.idx')
        for ext in ('.idx', '.pack'):
            path = index.with_suffix(ext)
            shutil.copyfile(path, path.with_name(path.name.replace('pack-', 'loose-')))
    args = [*write, '--bitmap']
    data = b''
    if mode in ('detached', 'prefix', 'auto'):
        args.append('--no-write-chain-file')
        if mode in ('prefix', 'auto'):
            # Without --stdin-packs, discovery always starts at the tip.
            args.append('--base=' + chain.read_text().splitlines()[0])
        if mode == 'prefix':
            args.append('--stdin-packs')
            data = b''.join(p.name.encode() + b'\n' for p in sorted(set(pack.glob('*.idx')) - prior))
    if mode == 'compact':
        args = ['multi-pack-index', 'compact', '--bitmap', '--incremental', *chain.read_text().splitlines()]
    if repack:
        args = ['repack', '--write-midx=incremental', '--write-bitmap-index']
        if mode != 'idle-server':
            args.append('-n')
        if mode.endswith('quiet'):
            args.append('-q')
    def files():
        return {p: (p.stat().st_ino, p.read_bytes()) for p in pack.rglob('*') if p.is_file()}
    before = files()
    expected = objects(repo)
    status, out, err = repo.call(tool, args, data=data)
    stdout = b'Nothing new to pack.\n' if (idle or packed) and not mode.endswith('quiet') else b''
    expected_status = 0 if idle else 128 if mode == 'compact' else 255
    assert (status, out) == (expected_status, stdout), (mode, status, out, err)
    if idle:
        assert not err, err
        if mode == 'idle-server':
            assert git('rev-parse', 'HEAD').strip() in (repo.root / '.git/info/refs').read_bytes()
            index, = pack.glob('*.idx')
            assert index.with_suffix('.pack').name.encode() in (pack.parent / 'info/packs').read_bytes()
    elif mode == 'compact':
        assert b'could not determine preferred pack' in err, err
    else:
        assert b'error: could not load reverse index for MIDX ' + missing.encode() + b'\n' in err, (mode, err)
    after = files()
    if tool != repo.git:
        # Preflight must not install a new pack before discovering the missing order.
        assert after == before, mode
    else:
        assert all(after[p][1] == state[1] for p, state in before.items()), mode
    assert objects(repo) == expected and not list(pack.rglob('*.lock'))
    git('multi-pack-index', 'verify')
    git('fsck', '--strict', '--full')


def check_repack_append(repo, tool):
    seed(repo)
    pack = repo.root / '.git/objects/pack'
    chain = pack / 'multi-pack-index.d/multi-pack-index-chain'
    cmd = ['repack', '--write-midx=incremental']

    def files():
        return {p: (p.stat().st_ino, p.read_bytes()) for p in pack.rglob('*') if p.is_file()}

    candidate(repo, tool, *cmd)
    first = chain.read_bytes()
    assert len(first.splitlines()) == 1
    repo.setup('commit', '--allow-empty', '-qm', 'another')
    lock = chain.with_suffix('.lock')
    lock.write_bytes(b'peer')
    before = files()
    assert repo.call(tool, cmd)[0] and files() == before
    lock.unlink()
    chain.write_bytes(first + first)
    before = files()
    assert repo.call(tool, cmd)[0] and files() == before
    chain.write_bytes(first)
    flat = pack / 'multi-pack-index'
    flat.write_bytes(b'peer')
    before = files()
    assert repo.call(tool, cmd)[0] and files() == before
    flat.unlink()
    before = files()
    for args in ([*cmd, '-ad'], [*cmd, '--geometric=2'], [*cmd, '-d', '--geometric=2'], [*cmd, '--write-bitmap-index'],
                 ['-c', 'repack.midxSplitFactor=1', *cmd], ['-c', 'repack.midxNewLayerThreshold=0', *cmd]):
        assert repo.call(tool, args)[0] and files() == before, args
    candidate(repo, tool, '-c', 'repack.midxSplitFactor=3', *cmd)
    assert chain.read_bytes().startswith(first) and len(chain.read_bytes().splitlines()) == 2
    after = files()
    assert all(after[p] == row for p, row in before.items() if p != chain)
    assert len(list(pack.glob('*.pack'))) == 2 and not (pack / 'multi-pack-index').exists()
    candidate(repo, tool, *cmd)
    assert files() == after
    assert repo.call(tool, ['-c', 'repack.midxNewLayerThreshold=1', *cmd, '-d', '--geometric=8'])[0]
    assert files() == after
    repo.setup('multi-pack-index', 'verify')
    candidate(repo, tool, 'multi-pack-index', 'verify')
    repo.setup('prune-packed')
    repo.setup('fsck', '--full')
    repo.setup('cat-file', '-e', 'HEAD^')
    repo.setup('cat-file', '-e', 'HEAD')


def check_short_bitmap(repo, tool):
    seed(repo)
    git = repo.setup
    directory = repo.root / '.git/objects/pack'
    layers = directory / 'multi-pack-index.d'
    stem = '.git/objects/pack/pack'
    write = ['multi-pack-index', 'write', '--incremental', '--bitmap', '--stdin-packs']
    for i in range(2):
        if i:
            git('commit', '--allow-empty', '-qm', 'tip')
        revisions = ['HEAD', '^HEAD^'] if i else ['HEAD']
        ids = git('rev-list', '--objects', '--no-object-names', *revisions)
        digest = git('pack-objects', stem, data=ids).strip().decode()
        pack = directory / f'pack-{digest}.pack'
        alias = directory / f'pack-short-{i}.pack'
        for ext in ('.idx', '.pack'):
            shutil.copyfile(pack.with_suffix(ext), alias.with_suffix(ext))
        name = alias.with_suffix('.idx').name.encode()
        code, out, err = repo.call(tool, write, data=name + b'\n')
        assert not code and not out, err
        rows = (layers / 'multi-pack-index-chain').read_bytes().splitlines()
        assert len(rows) == i + 1
        layer = layers / ('multi-pack-index-' + rows[-1].decode() + '.midx')
        raw = layer.read_bytes()
        assert int.from_bytes(raw[8:12], 'big') == 1 and name + b'\0' in raw
        assert layer.with_suffix('.bitmap').exists()
        git('multi-pack-index', 'verify')
        git('rev-list', '--test-bitmap', 'HEAD')
    git('fsck', '--full', '--strict')


def check_midx_short(repo, tool, case):
    git = repo.setup
    stem = '.git/objects/pack/pack'
    write = ['multi-pack-index', 'write']
    oid = git('hash-object', '-w', '--stdin', data=b'blob')
    digest = git('pack-objects', stem, data=oid).strip().decode()
    original = repo.root / f'{stem}-{digest}.pack'
    git('prune-packed')
    directory = original.parent
    flat = directory / 'multi-pack-index'
    layers = directory / 'multi-pack-index.d'
    chain = layers / 'multi-pack-index-chain'
    if case == 'short-convert':
        git(*write)
    elif case in ('short-append', 'short-detached'):
        git(*write, '--incremental')
    aliases = [directory / f'pack-alias-{i:04}.pack' for i in range(3)]
    for alias in aliases:
        for ext in ('.idx', '.pack'):
            shutil.copyfile(original.with_suffix(ext), alias.with_suffix(ext))
    expected = [original, *aliases]
    if case == 'short-only':
        for path in directory.glob(original.stem + '.*'):
            path.unlink()
        expected = aliases
    before = {p: (p.stat().st_ino, p.read_bytes()) for p in directory.glob('pack-*')}

    def index(p):
        return p.with_suffix('.idx').name.encode()

    def check_names(path, packs):
        raw = path.read_bytes()
        assert int.from_bytes(raw[8:12], 'big') == len(packs), (path, raw[8:12])
        assert all(index(p) + b'\0' in raw for p in packs)
        return raw

    if case in ('short-append', 'short-convert', 'short-detached'):
        args = [*write, '--incremental']
        hash_size = len(oid.strip()) // 2
        base = chain.read_bytes() if chain.exists() else flat.read_bytes()[-hash_size:].hex().encode() + b'\n'
        other = git('hash-object', '-w', '--stdin', data=b'other')
        new = directory / ('pack-' + git('pack-objects', stem, data=other).strip().decode() + '.pack')
        expected = [*aliases, new]
        data = b''
        if case != 'short-append':
            args.append('--stdin-packs')
            expected = [aliases[1], new]
            data = b'\n'.join(map(index, [original, aliases[1], new, new])) + b'\nunknown.idx\n'
        if case == 'short-detached':
            code, name, err = repo.call(tool, [*args, '--no-write-chain-file', '--base=' + base.strip().decode()], data=data)
            assert not code and name and chain.read_bytes() == base, err
            check_names(layers / ('multi-pack-index-' + name.strip().decode() + '.midx'), expected)
        code, out, err = repo.call(tool, args, data=data)
        assert not code and not out, err
        rows = chain.read_bytes().splitlines()
        assert len(rows) == 2 and rows[0] == base.strip() and not flat.exists()
        check_names(layers / ('multi-pack-index-' + rows[1].decode() + '.midx'), expected)
        if case == 'short-detached':
            assert rows[1] == name.strip()
        prior = chain.read_bytes()
        candidate(repo, tool, *write, '--incremental')
        assert chain.read_bytes() == prior
    else:
        if case == 'short-select':
            expected = aliases[1:]
            data = b'\n'.join(map(index, expected)) + b'\nunknown.idx\n'
            # An excluded alias may be incomplete while its producer writes it.
            aliases[0].write_bytes(b'unfinished')
            code, out, err = repo.call(tool, [*write, '--stdin-packs'], data=data)
            assert not code and not out, err
            assert aliases[0].read_bytes() == b'unfinished'
            aliases[0].write_bytes(before[aliases[0]][1])
        elif case == 'short-preferred':
            candidate(repo, tool, *write, '--preferred-pack=' + aliases[1].name)
        else:
            candidate(repo, tool, *write)
        raw = check_names(flat, expected)
        if case == 'short-preferred':
            start = int.from_bytes(raw[raw.index(b'OOFF')+4:][:8], 'big')
            assert int.from_bytes(raw[start:start+4], 'big') == sorted(expected).index(aliases[1])
    assert all((p.stat().st_ino, p.read_bytes()) == stamp for p, stamp in before.items())
    git('multi-pack-index', 'verify')
    candidate(repo, tool, 'multi-pack-index', 'verify')
    assert git('cat-file', 'blob', oid.strip().decode()) == b'blob'
    git('fsck', '--full', '--strict')


def check_layer_incomplete(repo, tool, case):
    git = repo.setup
    seed(repo)
    directory = repo.root / '.git/objects/pack'
    layers = directory / 'multi-pack-index.d'
    chain = layers / 'multi-pack-index-chain'
    write = ['multi-pack-index', 'write', '--incremental', '--bitmap']
    prefix = '.git/objects/pack/pack'
    if case != 'layer-incomplete-first':
        git('pack-objects', '--all', prefix)
        git('prune-packed')
        git(*write)
    repo.write('new', b'data')
    git('add', 'new')
    git('commit', '-qm', 'change')
    git('pack-objects', prefix, data=git('rev-parse', 'HEAD'))
    detached = case == 'layer-incomplete-detached'
    cmd = write + (['--no-write-chain-file'] if detached else [])

    def inventory():
        return {p: (p.stat().st_ino, p.read_bytes()) for p in directory.rglob('*') if p.is_file()}

    before = inventory()
    missing = git('rev-parse', 'HEAD^' if case == 'layer-incomplete-first' else 'HEAD^{tree}').strip()
    code, out, err = repo.call(tool, cmd)
    assert code == 255 and not out and b'full closure' in err and missing in err, (code, out, err)
    assert inventory() == before
    # --unpacked would stop at the already packed tip without visiting its tree.
    closure = git('rev-list', '--objects', '--no-object-names', 'HEAD',
                  *([] if case == 'layer-incomplete-first' else ['^HEAD^']))
    git('pack-objects', prefix, data=closure.replace(git('rev-parse', 'HEAD'), b''))
    git('prune-packed')
    code, out, err = repo.call(tool, cmd)
    assert not code, (code, err)
    if detached:
        assert before[chain] == (chain.stat().st_ino, chain.read_bytes())
        candidate(repo, tool, *write)
        assert chain.read_bytes().splitlines()[-1] + b'\n' == out
    else:
        assert not out
    git('multi-pack-index', 'verify')
    git('rev-list', '--test-bitmap', 'HEAD')
    git('fsck', '--strict', '--full')


def check_compact_middle(repo, tool, case):
    git = repo.setup
    packs = repo.root / '.git/objects/pack'
    layers = packs / 'multi-pack-index.d'
    chain = layers / 'multi-pack-index-chain'
    keep = 0 if case == 'compact-middle-none' else 1
    bitmap = case in ('compact-middle-bitmap', 'compact-middle-adopt')
    blocked = case == 'compact-middle-indexed'
    skipped = []
    for i in range(7):
        if keep <= i < 3:
            oid = git('hash-object', '-w', '--stdin', data=f'skipped {i}'.encode()).strip().decode()
            git('update-ref', f'refs/tags/skip-{i}', oid)
            skipped.append(oid)
        else:
            repo.write('file', bytes([i]))
            git('add', 'file')
            git('commit', '-qm', str(i))
        prefix = f'.git/objects/pack/pack-{i}'
        git('pack-objects', '--all', '--unpacked', prefix)
        git('prune-packed')
        flags = ['--bitmap'] if (bitmap and i <= 4) or (blocked and i <= 5) else []
        if case == 'compact-middle-alias' and i == 5:
            original, = packs.glob('pack-5-*.pack')
            pack_alias(original, 'pack-duplicate-')
        git('multi-pack-index', 'write', '--incremental', *flags)
    names = chain.read_text().splitlines()
    assert len(names) == 7
    base = names[0] if keep else 'none'
    cmd = ['multi-pack-index', 'compact', '--incremental', '--base=' + base, names[3], names[4]]
    if bitmap:
        cmd.append('--bitmap')
        repo.env['GIT_TEST_MIDX_WRITE_REV'] = '1'
    if case == 'compact-middle-adopt':
        git(*cmd, '--no-write-chain-file')

    def inventory():
        return {p: (p.stat().st_ino, p.read_bytes()) for p in packs.rglob('*') if p.is_file()}

    if blocked:
        # The first surviving layer has global RIDX rows even without its bitmap.
        middle = layers / f'multi-pack-index-{names[5]}.midx'
        middle.with_suffix('.bitmap').unlink()
        assert b'RIDX' in middle.read_bytes()[:128]
        if tool != repo.git:
            before = inventory()
            code, out, err = repo.call(tool, cmd)
            assert code == 128 and not out and b'extra chunks' in err, (code, out, err)
            assert inventory() == before
        # Keeping the full prefix leaves those same positions valid.
        cmd[3] = '--base=' + names[2]
        keep = 3
    if case == 'compact-middle-sidecars' and tool != repo.git:
        for suffix, ext in [(5, 'bitmap'), (6, 'rev')]:
            path = layers / f'multi-pack-index-{names[suffix]}.{ext}'
            with path.open('xb') as file:
                file.write(b'peer')
            before = inventory()
            code, out, err = repo.call(tool, cmd)
            assert code == 128 and not out and b'sidecars' in err, (code, out, err)
            assert inventory() == before
            path.unlink()

    ids = objects(repo)
    before = inventory()
    other = repo.base / 'oracle'
    shutil.copytree(repo.root, other)
    reference = other / layers.relative_to(repo.root)
    expected = git('-C', str(other), *cmd)
    code, out, err = repo.call(tool, cmd)
    assert not code and out == expected == b'', (code, out, err)
    assert chain.read_bytes() == (reference / chain.name).read_bytes()
    merged = chain.read_text().splitlines()[keep]
    assert chain.read_text().splitlines() == names[:keep] + [merged] + names[5:]
    for ext in ('midx', 'bitmap', 'rev'):
        path = layers / f'multi-pack-index-{merged}.{ext}'
        assert path.exists() == (ext == 'midx' or bitmap)
        if path.exists():
            assert path.read_bytes() == (reference / path.name).read_bytes()
    after = inventory()
    for p, image in before.items():
        if p.parent == packs or (tool != repo.git and p != chain):
            assert after.get(p) == image, p
    assert objects(repo) == ids
    for oid in skipped:
        code, out, err = repo.call(tool, ['cat-file', 'blob', oid])
        assert not code and out == git('cat-file', 'blob', oid), (code, out, err)
    for binary in (repo.git, tool):
        candidate(repo, binary, 'multi-pack-index', 'verify')
    git('fsck', '--strict', '--full')
    # Reuse the old top layers after their global pack and row offsets changed.
    again = ['multi-pack-index', 'compact', '--incremental', *names[5:]]
    git('-C', str(other), *again)
    candidate(repo, tool, *again)
    assert chain.read_bytes() == (reference / chain.name).read_bytes()
    assert objects(repo) == ids
    git('multi-pack-index', 'verify')
    git('fsck', '--strict', '--full')


def check_compact_base(repo, tool, case):
    git = repo.setup
    directory = repo.root / '.git/objects/pack'
    layers = directory / 'multi-pack-index.d'
    chain = layers / 'multi-pack-index-chain'
    repo.env['GIT_TEST_MIDX_WRITE_REV'] = '1'
    if case == 'compact-base-cache':
        git('config', 'pack.writeBitmapHashCache', 'true')
        git('config', 'pack.writeBitmapLookupTable', 'true')
    keep = 0 if case == 'compact-base-none' else 1
    detached = case == 'compact-base-detached'
    incomplete = case == 'compact-base-incomplete'
    commits = []
    for i in range(6):
        if keep <= i < 3 and not incomplete:
            # These layers own packs but no edges from the retained graph.
            blob = git('hash-object', '-w', '--stdin', data=f'skipped {i}'.encode())
            git('update-ref', f'refs/tags/skip-{i}', blob.strip().decode())
        else:
            repo.write('file', bytes([i]))
            git('add', 'file')
            git('commit', '-qm', str(i))
            commits.append(git('rev-parse', 'HEAD').strip().decode())
        git('pack-objects', '--all', '--unpacked', '.git/objects/pack/pack')
        git('prune-packed')
        git('multi-pack-index', 'write', '--incremental', '--bitmap')
    names = chain.read_text().splitlines()
    assert len(names) == 6
    base = names[0] if keep else 'none'
    cmd = ['multi-pack-index', 'compact', '--incremental', '--bitmap', '--base=' + base,
           names[3], names[4 if detached else 5]]
    if detached:
        cmd.append('--no-write-chain-file')
    if case == 'compact-base-adopt':
        git(*cmd, '--no-write-chain-file')

    def image(path):
        return path.stat().st_ino, path.read_bytes()

    def inventory():
        return {p: image(p) for p in directory.rglob('*') if p.is_file()}

    before = inventory()
    ids = objects(repo)
    if incomplete:
        # Compare the normal failure path, then exercise optional reverse staging too.
        repo.env.pop('GIT_TEST_MIDX_WRITE_REV')
        for reverse in ([False] if tool == repo.git else [False, True]):
            if reverse:
                repo.env['GIT_TEST_MIDX_WRITE_REV'] = '1'
            code, out, err = repo.call(tool, cmd)
            assert code == 255 and not out and b'full closure' in err, (code, out, err)
            assert inventory() == before
    else:
        other = repo.base / 'oracle'
        shutil.copytree(repo.root, other)
        expected = git('-C', str(other), *cmd)
        reference = other / layers.relative_to(repo.root)
        code, out, err = repo.call(tool, cmd)
        assert not code and out == expected, (code, out, err)
        assert chain.read_bytes() == (reference / chain.name).read_bytes()
        merged = out.strip().decode() if detached else chain.read_text().splitlines()[-1]
        assert chain.read_text().splitlines() == (names if detached else names[:keep] + [merged])
        for ext in ('midx', 'rev', 'bitmap'):
            name = f'multi-pack-index-{merged}.{ext}'
            assert (layers / name).read_bytes() == (reference / name).read_bytes(), ext
        for path, prior in before.items():
            if path.parent == directory or (path == chain and detached) or (tool != repo.git and path != chain):
                assert image(path) == prior, path
        if detached:
            # Read the detached layer above the requested prefix, not the original tip.
            chain.write_text(''.join(x + '\n' for x in names[:keep] + [merged]))
            commits.pop()
    assert objects(repo) == ids
    git('multi-pack-index', 'verify')
    for commit in commits:
        git('rev-list', '--test-bitmap', commit)
    git('fsck', '--strict', '--full')


def check_compact(repo, tool, case):
    git = repo.setup
    flat = case.startswith('compact-flat-')
    isolated = case == 'compact-flat-isolated'
    if not isolated:
        seed(repo)
    packs = repo.root / '.git/objects/pack'
    layers = packs / 'multi-pack-index.d'
    chain = layers / 'multi-pack-index-chain'
    bitmap = case not in ('compact-plain', 'compact-detached', 'compact-shorter', 'compact-flat-plain',
                          'compact-flat-middle')
    for name in 'DCABE':
        prefix = '.git/objects/pack/pack-' + name
        if isolated:
            oid = git('hash-object', '-w', '--stdin', data=name.encode())
            git('update-ref', 'refs/tags/' + name, oid.strip().decode())
            git('pack-objects', prefix, data=oid)
        else:
            git('commit', '--allow-empty', '-qm', name)
            git('pack-objects', '--all', *([] if name == 'A' else ['--unpacked']), prefix)
        git('prune-packed')
        extra = [] if case == 'compact-flat-plain' else ['--bitmap']
        if case in ('compact-preferred', 'compact-flat-preferred') and name == 'C':
            first, = packs.glob('pack-C-*.pack')
            alias = pack_alias(first, 'pack-Z-')
            extra.append('--preferred-pack=' + alias.name)
        git('multi-pack-index', 'write', '--incremental', *extra)
    names = chain.read_text().splitlines()
    assert len(names) == 5
    start, stop = (0, 2) if case == 'compact-root' else (1, 3)
    cmd = ['multi-pack-index', 'compact', '--incremental']
    if flat:
        if case == 'compact-flat-prefix':
            cmd.append('--no-incremental')
            start, stop = 0, 2
        else:
            cmd.pop()
            if case in ('compact-flat-plain', 'compact-flat-preferred'):
                start, stop = 0, 4
    if case == 'compact-shorter':
        start, stop = 2, 4
        cmd.append('--base=' + names[0])
    if case == 'compact-errors':
        before = {p: (p.stat().st_ino, p.read_bytes()) for p in layers.iterdir()}
        for args, status, text in [([], 129, b''), ([names[0]], 129, b''),
                                   (['missing', names[1]], 128, b'could not find MIDX'),
                                   ([names[1], names[0]], 128, b'must be an ancestor'),
                                   ([names[1], names[1]], 128, b'endpoints must be unique'),
                                   (['--base=' + names[1], *names[1:3]], 255, b'could not find base MIDX'),
                                   (['--base=bad', *names[:2]], 255, b'could not find base MIDX')]:
            code, out, err = repo.call(tool, [*cmd, *args])
            assert code == status and not out and text in err, (args, code, out, err)
        for flags in (cmd, cmd[:2]):
            code, out, err = repo.call(tool, ['-c', 'midx.version=1', *flags, *names[:2]])
            assert code == 128 and not out and b'v1 format' in err, (code, err)
        assert before == {p: (p.stat().st_ino, p.read_bytes()) for p in layers.iterdir()}
        return
    if bitmap:
        cmd.append('--bitmap')
    if case == 'compact-root':
        cmd.append('--base=none')
    if case == 'compact-detached':
        cmd.extend(['--no-write-chain-file', '--base=' + names[0]])
    cmd.extend([names[start], names[stop]])
    if case == 'compact-flat-incomplete':
        def inventory():
            return {p: (p.stat().st_ino, p.read_bytes()) for p in packs.rglob('*') if p.is_file()}
        before = inventory()
        code, out, err = repo.call(tool, cmd)
        assert code == 255 and not out and b'full closure' in err, (code, err)
        assert inventory() == before
        git('multi-pack-index', 'verify')
        return
    # Compare the exact v2 layer checksum, including pack order and duplicate owners.
    other = repo.base / 'oracle'
    shutil.copytree(repo.root, other)
    expected = git('-C', str(other), *cmd)
    reference = other / '.git/objects/pack/multi-pack-index.d'
    if flat:
        ids = objects(repo)
        saved = {p: (p.stat().st_ino, p.read_bytes()) for p in packs.iterdir() if p.is_file()}
        code, out, err = repo.call(tool, cmd)
        assert not code and out == expected, (code, out, err)
        raw = (packs / 'multi-pack-index').read_bytes()
        assert raw == (reference.parent / 'multi-pack-index').read_bytes()
        assert not chain.exists() and not list(layers.glob('multi-pack-index-*'))
        assert all((p.stat().st_ino, p.read_bytes()) == state for p, state in saved.items())
        checksum = raw[-hashlib.new(repo.algo).digest_size:]
        sidecar = packs / f'multi-pack-index-{checksum.hex()}.bitmap'
        assert sidecar.exists() == bitmap
        if bitmap:
            assert sidecar.read_bytes()[12:12+len(checksum)] == checksum
            if not isolated:
                git('rev-list', '--test-bitmap', f'HEAD~{4-stop}')
        assert objects(repo) == ids
        git('multi-pack-index', 'verify')
        git('fsck', '--strict', '--full')
        return
    expected_chain = (reference / chain.name).read_bytes()
    before = {p: (p.stat().st_ino, p.read_bytes()) for p in packs.glob('*.pack')}
    code, out, err = repo.call(tool, cmd)
    assert not code and out == expected, (code, out, expected, err)
    assert chain.read_bytes() == expected_chain, (chain.read_bytes(), expected_chain)
    assert before == {p: (p.stat().st_ino, p.read_bytes()) for p in packs.glob('*.pack')}
    if case == 'compact-detached':
        assert chain.read_text().splitlines() == names
        chain.write_text(names[0] + '\n' + out.decode() + names[-1] + '\n')
    merged = chain.read_text().splitlines()[1 if case == 'compact-shorter' else start]
    path = layers / f'multi-pack-index-{merged}.midx'
    assert path.read_bytes() == (reference / path.name).read_bytes()
    assert path.with_suffix('.bitmap').exists() == bitmap
    git('multi-pack-index', 'verify')
    if bitmap:
        for depth in range(5):
            git('rev-list', '--test-bitmap', f'HEAD~{depth}')
    git('fsck', '--strict', '--full')


def check_incremental_midx(repo, tool):
    seed(repo)
    repo.setup('repack', '-ad')
    write = ['multi-pack-index', 'write', '--incremental']
    candidate(repo, tool, *write, '--bitmap')
    directory = repo.root/'.git/objects/pack/multi-pack-index.d'
    chain = directory/'multi-pack-index-chain'
    first = chain.read_bytes()
    assert len(first.splitlines()) == 1
    repo.setup('rev-list', '--test-bitmap', 'HEAD')
    repo.setup('commit', '--allow-empty', '-qm', 'second')
    repo.setup('pack-objects', '.git/objects/pack/pack', data=repo.setup('rev-parse', 'HEAD', 'HEAD^'))
    lock = chain.with_suffix('.lock')
    lock.write_bytes(b'peer')
    before = set(directory.iterdir())
    assert repo.call(tool, write)[0] and chain.read_bytes() == first
    assert lock.read_bytes() == b'peer' and set(directory.iterdir()) == before
    lock.unlink()
    code, layer, err = repo.call(tool, [*write, '--no-write-chain-file'])
    assert not code and layer and first == chain.read_bytes(), err
    path = directory/('multi-pack-index-'+layer.strip().decode()+'.midx')
    inode = path.stat().st_ino
    candidate(repo, tool, *write)
    assert path.stat().st_ino == inode and chain.read_bytes() == first+layer
    candidate(repo, tool, *write)
    assert chain.read_bytes() == first+layer
    for binary in (repo.git, tool):
        candidate(repo, binary, 'multi-pack-index', 'verify')
        candidate(repo, binary, 'cat-file', '-p', 'HEAD^')
        candidate(repo, binary, 'cat-file', '-p', 'HEAD')
    chain.write_bytes(first+first)
    assert repo.call(tool, ['multi-pack-index', 'verify'])[0]
    chain.write_bytes(first+layer)
    data = path.read_bytes()
    path.chmod(0o644)
    tip = repo.setup('rev-parse', 'HEAD').strip().decode()
    expected = repo.setup('cat-file', 'commit', tip)
    start = int.from_bytes(data[data.index(b'OOFF')+4:][:8], 'big')
    path.write_bytes(data[:start+4]+bytes(4)+data[start+8:])
    status, body, err = repo.call(tool, ['cat-file', 'commit', tip])
    assert not status and body == expected and b'warning:' in err, err
    path.write_bytes(data[:-1]+bytes([data[-1] ^ 1]))
    assert repo.call(tool, ['multi-pack-index', 'verify'])[0]
    tip = repo.setup('rev-parse', 'HEAD^').strip().decode()
    status, body, err = repo.call(tool, ['cat-file', 'commit', tip])
    assert not status and body == repo.setup('cat-file', 'commit', tip) and b'warning:' in err, err


def bitmap_rows(raw, width):
    cursor = 12 + width
    rows = []
    for i in range(4 + int.from_bytes(raw[8:12], 'big')):
        if i >= 4:
            rows.append((int.from_bytes(raw[cursor:cursor+4], 'big'), raw[cursor+4], cursor))
            cursor += 6
        cursor += 12 + 8 * int.from_bytes(raw[cursor+4:cursor+8], 'big')
        assert cursor <= len(raw) - width
    return rows, cursor


def check_inline_bitmap(repo, tool, case):
    git = repo.setup
    seed(repo)
    git('repack', '-adn')
    git('config', 'pack.writeBitmapLookupTable', 'false')
    write = ['multi-pack-index', 'write', '--incremental', '--bitmap']
    git(*write)
    compact = case == 'layer-inline-compact'
    cache = case == 'layer-inline-cache'
    grouped = case == 'layer-inline-groups'
    git('config', 'pack.writeBitmapHashCache', str(cache).lower())
    if grouped:
        git('config', 'bitmapPseudoMerge.tags.pattern', 'refs/tags/')
    for i in range(6):
        repo.env['GIT_COMMITTER_DATE'] = f'{1700000100 + i//3} +0000'
        git('commit', '--allow-empty', '-qm', str(i))
        if grouped:
            git('tag', f'tip-{i}')
        if compact and i in (2, 5):
            git('repack', '-dn')
            git(*write)
    directory = repo.root / '.git/objects/pack/multi-pack-index.d'
    chain = directory / 'multi-pack-index-chain'
    before = chain.read_bytes()
    if compact:
        write = ['multi-pack-index', 'compact', '--incremental', '--bitmap', *before.decode().splitlines()[1:]]
    else:
        git('repack', '-dn')
    detached = [*write, '--no-write-chain-file']
    name = git(*detached)
    bitmap = directory / f'multi-pack-index-{name.strip().decode()}.bitmap'
    raw = bitmap.read_bytes()
    width = hashlib.new(repo.algo).digest_size
    rows, end = bitmap_rows(raw, width)
    assert len(rows) == 6 and not any(back for _, back, _ in rows)
    assert not raw[7] & 16 and bool(raw[7] & 4) == cache and bool(raw[7] & 32) == grouped
    starts = [pos for _, _, pos in rows] + [end]
    entries = [raw[a:b] for a, b in zip(starts, starts[1:])]
    prefix = raw[:starts[0]]
    tail = raw[end:-width]

    def seal(body):
        return body + hashlib.new(repo.algo, body).digest()

    def image(order):
        return seal(prefix + b''.join(entries[i] for i in order) + tail)

    # Absolute rows can move within either date run without changing their
    # meaning. Exercise this even on platforms whose qsort happens to be stable.
    alternate = image([2, 0, 1, 4, 5, 3])
    assert alternate != raw
    attached = before.splitlines(keepends=True)[0] + name
    bitmap.unlink()
    bitmap.write_bytes(alternate)
    chain.write_bytes(attached)
    git('multi-pack-index', 'verify')
    for i in range(6):
        git('rev-list', '--test-bitmap', f'HEAD~{i}')
    chain.write_bytes(before)
    if tool == repo.git:
        bitmap.write_bytes(raw)
    elif case == 'layer-inline-errors':
        # Valid file checksum alone cannot authorize a different closure,
        # duplicate sample, cross-date move or malformed compressed extent.
        def patch(at, value):
            return seal(alternate[:at] + value + alternate[at+len(value):-width])

        first = starts[0]
        bad = [image([0, 1, 3, 2, 4, 5]), image([1, 1, 2, 3, 4, 5]),
               patch(first+4, b'\x01'), patch(first+5, b'\x01'),
               patch(first+10, bytes(4)), patch(first+10, b'\xff'*4),
               patch(12+width+4, b'\xff'*4), patch(first+22, b'\x80'),
               seal(alternate[:first+3]), alternate[:-1]]
        for data in bad:
            assert data != alternate
            bitmap.write_bytes(data)
            prior = {p: (p.stat().st_ino, p.read_bytes()) for p in directory.iterdir()}
            for cmd in (detached, write):
                status, out, err = repo.call(tool, cmd)
                assert status == 128 and not out, (status, out, err)
                assert prior == {p: (p.stat().st_ino, p.read_bytes()) for p in directory.iterdir()}
        bitmap.write_bytes(alternate)
    expected = bitmap.read_bytes()
    inode = bitmap.stat().st_ino
    status, out, err = repo.call(tool, detached)
    assert not status and out == name and chain.read_bytes() == before, (status, out, err)
    assert bitmap.read_bytes() == expected
    candidate(repo, tool, *write)
    assert bitmap.read_bytes() == expected and chain.read_bytes() == attached
    if tool != repo.git:
        assert bitmap.stat().st_ino == inode
    git('multi-pack-index', 'verify')
    git('rev-list', '--test-bitmap', 'HEAD')
    git('fsck', '--strict', '--full')


def check_single_sample(repo, tool):
    git = repo.setup
    seed(repo)
    git('repack', '-adn')
    write = ['multi-pack-index', 'write', '--incremental', '--bitmap']
    git(*write)
    base = git('rev-parse', 'HEAD').strip().decode()
    data = bytearray()
    for i in range(107):
        parent = base if not i else f':{i}'
        date = 1700000100 + max(i, 3)
        data.extend((f'commit refs/heads/line\nmark :{i+1}\ncommitter A <a@b> {date} +0000\n'
                     f'data 3\n{i:03}\nfrom {parent}\n\n').encode())
    git('fast-import', '--quiet', data=data)
    git('repack', '-dn')
    directory = repo.root / '.git/objects/pack/multi-pack-index.d'
    chain = directory / 'multi-pack-index-chain'
    before = chain.read_bytes()
    # Exactly one sample falls in the four-way tie. Have Git generate all
    # choices explicitly, then ask the native writer to adopt without a hint.
    detached = [*write, '--no-write-chain-file', '--refs-snapshot=snapshot']
    images = []
    for depth in range(103, 107):
        tip = git('rev-parse', f'line~{depth}')
        repo.write('snapshot', git('rev-parse', 'line') + b'+' + tip)
        name = git(*detached)
        path = directory / f'multi-pack-index-{name.strip().decode()}.bitmap'
        raw = path.read_bytes()
        rows, _ = bitmap_rows(raw, hashlib.new(repo.algo).digest_size)
        assert len(rows) == 103 and chain.read_bytes() == before
        images.append((name, {r[0] for r in rows}))
        if tool != repo.git:
            stamp = path.stat().st_ino
            code, out, err = repo.call(tool, [*write, '--no-write-chain-file'])
            assert not code and out == name, (code, out, err)
            assert (path.stat().st_ino, path.read_bytes()) == (stamp, raw)
            assert chain.read_bytes() == before
        path.unlink()
    assert all(layer == name for layer, _ in images)
    assert len(set.intersection(*(ids for _, ids in images))) == 102
    assert len(set.union(*(ids for _, ids in images))) == 106
    candidate(repo, tool, *write)
    assert chain.read_bytes() == before + name
    git('multi-pack-index', 'verify')
    git('rev-list', '--test-bitmap', 'line')
    git('fsck', '--strict', '--full')


def check_sample_window(repo, tool, case):
    git = repo.setup
    seed(repo)
    base = git('rev-parse', 'HEAD').strip()
    git('repack', '-adn')
    first = case == 'layer-sample-first'
    compact = case == 'layer-sample-compact'
    lookup = case in ('layer-sample-lookup', 'layer-sample-guards')
    git('config', 'pack.writeBitmapLookupTable', str(lookup).lower())
    directory = repo.root / '.git/objects/pack/multi-pack-index.d'
    chain = directory / 'multi-pack-index-chain'
    write = ['multi-pack-index', 'write', '--incremental', '--bitmap']
    prefix = 0 if first else len(objects(repo))
    if not first:
        git(*write)
    # Independent tips: removing one makes that commit ineligible, not an
    # ancestor of another root. Both 107 and 108 tips yield 103 samples.
    for batch in range(2):
        data = bytearray()
        for n in range(batch * 54, (batch + 1) * 54):
            data.extend((f'commit refs/heads/tip-{n:03}\ncommitter A <a@b> 1700000100 +0000\n'
                         f'data 3\n{n:03}\nfrom {base.decode()}\n\n').encode())
        git('fast-import', '--quiet', data=data)
        git('repack', '-dn')
        if compact:
            git(*write)
    tips = git('for-each-ref', '--format=%(objectname) %(refname)', 'refs/heads/tip-*').splitlines()
    refs = dict(line.split() for line in tips)
    assert len(refs) == 108
    before = chain.read_bytes() if chain.exists() else b''
    if compact:
        write = ['multi-pack-index', 'compact', '--incremental', '--bitmap', *before.decode().splitlines()[1:]]
    if case == 'layer-sample-snapshot':
        repo.write('snapshot', b'\n'.join(refs) + b'\n')
        write.append('--refs-snapshot=snapshot')
    detached = [*write, '--no-write-chain-file']
    name = git(*detached)
    bitmap = directory / f'multi-pack-index-{name.strip().decode()}.bitmap'
    width = hashlib.new(repo.algo).digest_size
    indexed = sorted(objects(repo) if first else refs)

    def selected(data):
        rows, _ = bitmap_rows(data, width)
        assert len(rows) == 103 and bool(data[7] & 16) == lookup
        assert all(row >= prefix for row, _, _ in rows)
        return {indexed[row-prefix] for row, _, _ in rows}

    original = bitmap.read_bytes()
    prior = selected(original)
    assert len(prior) == 103 and prior <= refs.keys()
    omit = next(oid for oid in refs if oid in prior)
    # Ask Git for a second valid set on the same physical layer. The two
    # encodings must differ even on platforms with a stable date sort.
    git('update-ref', '-d', refs[omit].decode(), omit.decode())
    if case == 'layer-sample-snapshot':
        repo.write('snapshot', b'\n'.join(oid for oid in refs if oid != omit) + b'\n')
    bitmap.unlink()
    assert git(*detached) == name
    alternate = bitmap.read_bytes()
    current = selected(alternate)
    assert len(current) == 103 and current <= refs.keys() and omit not in current
    assert current != prior

    def reject(data):
        bitmap.unlink()
        bitmap.write_bytes(data)

        def inventory():
            return {p: (p.stat().st_ino, p.read_bytes()) for p in directory.iterdir()}

        saved = inventory()
        for cmd in (detached, write):
            code, out, err = repo.call(tool, cmd)
            assert code == 128 and not out, (code, out, err)
            assert inventory() == saved

    if tool != repo.git:
        # Correctly sealed Git rows, but one tip no longer belongs to this walk.
        reject(original)
        bitmap.unlink()
        bitmap.write_bytes(alternate)
    git('update-ref', refs[omit].decode(), omit.decode())
    if case == 'layer-sample-snapshot':
        repo.write('snapshot', b'\n'.join(refs) + b'\n')
    if case == 'layer-sample-guards' and tool != repo.git:
        # A priority change or pseudo-merge policy invalidates free exchange.
        git('update-ref', 'refs/heads/prefer/chosen', omit.decode())
        git('config', 'pack.preferBitmapTips', 'refs/heads/prefer')
        reject(alternate)
        git('config', '--unset', 'pack.preferBitmapTips')
        git('update-ref', '-d', 'refs/heads/prefer/chosen', omit.decode())
        git('config', 'bitmapPseudoMerge.tags.pattern', 'refs/tags/')
        reject(alternate)
        git('config', '--unset', 'bitmapPseudoMerge.tags.pattern')
        rows, _ = bitmap_rows(alternate, width)
        damaged = bytearray(alternate[:-width])
        damaged[rows[0][2]+5] ^= 1
        reject(bytes(damaged) + hashlib.new(repo.algo, damaged).digest())
        bitmap.unlink()
        bitmap.write_bytes(alternate)
    expected = original if tool == repo.git else alternate
    inode = bitmap.stat().st_ino
    status, out, err = repo.call(tool, detached)
    assert not status and out == name and bitmap.read_bytes() == expected, (status, out, err)
    assert (chain.read_bytes() if chain.exists() else b'') == before
    candidate(repo, tool, *write)
    assert chain.read_bytes() == (before.splitlines(keepends=True)[0] if compact else before) + name
    assert bitmap.read_bytes() == expected
    if tool != repo.git:
        assert bitmap.stat().st_ino == inode
    git('multi-pack-index', 'verify')
    git('rev-list', '--test-bitmap', min(selected(expected)).decode())
    args = ['rev-list', '--objects', '--count', '--all']
    code, out, err = repo.call(tool, [*args, '--use-bitmap-index'])
    assert not code and out == git(*args), (code, out, err)
    git('fsck', '--strict', '--full')


def check_layer_dates(repo, tool, case):
    git = repo.setup
    seed(repo)
    base = git('rev-parse', 'HEAD').strip().decode()
    write = ['multi-pack-index', 'write', '--incremental', '--bitmap']
    if case != 'layer-dates-first':
        git('repack', '-adn')
        git(*write)
    # Three independent chains. Cross the first two sampling windows without
    # relying on filesystem times or spawning a process for each commit.
    inline = case == 'layer-dates-inline'
    count = 108 if inline or case in ('layer-dates-window', 'layer-dates-permutation') else 6
    data = bytearray()
    for i in range(count):
        date = 1700000090 if case == 'layer-dates-skew' and i == 3 else 1700000100
        if case == 'layer-dates-window':
            # The first two-row sample window has a tie but emits only one row.
            date += i if i != 6 else 5
        elif inline or case == 'layer-dates-permutation':
            # The platform sort may permute tied samples in an existing layer.
            date += max(0, i - 8)
        parent = base if i < 3 else f':{i-2}'
        data.extend((f'commit refs/heads/side{i%3}\nmark :{i+1}\ncommitter A <a@b> {date} +0000\n'
                     f'data 3\n{i:03}\nfrom {parent}\n\n').encode())
    git('fast-import', '--quiet', data=data)
    if case == 'layer-dates-merge':
        tip = git('commit-tree', 'HEAD^{tree}', '-p', 'side2', '-p', 'side0', '-m', 'merge')
        git('update-ref', 'refs/heads/merged', tip.strip().decode())
    git('repack', '-dn')
    git('config', 'pack.writeBitmapLookupTable', 'false' if inline else 'true')
    if case == 'layer-dates-snapshot':
        repo.write('snapshot', git('rev-parse', 'side2', 'side0', 'side1'))
        write.append('--refs-snapshot=snapshot')
    if case == 'layer-dates-outside':
        git('checkout', '-q', 'side1')
        git('commit', '--allow-empty', '-qm', 'outside')
    directory = repo.root / '.git/objects/pack/multi-pack-index.d'
    chain = directory / 'multi-pack-index-chain'
    before = chain.read_bytes() if chain.exists() else b''
    detached = [*write, '--no-write-chain-file']
    name = git(*detached)
    bitmap = directory / f'multi-pack-index-{name.strip().decode()}.bitmap'
    raw = bitmap.read_bytes()
    expected = 103 if count == 108 else 6 + (case in ('layer-dates-first', 'layer-dates-merge'))
    assert int.from_bytes(raw[8:12], 'big') == expected
    if case in ('layer-dates-first', 'layer-dates-window'):
        bitmap.unlink()
    status, out, err = repo.call(tool, detached)
    assert not status and out == name and bitmap.read_bytes() == raw, (status, out, err)
    assert (chain.read_bytes() if chain.exists() else b'') == before
    candidate(repo, tool, *write)
    assert chain.read_bytes() == before + name and bitmap.read_bytes() == raw
    git('multi-pack-index', 'verify')
    for tip in ('side0', 'side2'):
        git('rev-list', '--test-bitmap', tip)
    args = ['rev-list', '--objects', '--count', '--all']
    status, out, err = repo.call(tool, [*args, '--use-bitmap-index'])
    assert not status and out == git(*args), (status, out, err)
    git('fsck', '--strict', '--full')


def check_layer_xor(repo, tool, case):
    git = repo.setup
    seed(repo)
    git('repack', '-adn')
    write = ['multi-pack-index', 'write', '--incremental', '--bitmap']
    git(*write)
    directory = repo.root / '.git/objects/pack/multi-pack-index.d'
    chain = directory / 'multi-pack-index-chain'
    before = chain.read_bytes()
    branches = {'layer-xor-append': 2, 'layer-xor-fresh': 3, 'layer-xor-limit': 10, 'layer-xor-outside': 11}[case]
    # Interleave the trees' blobs in pack order. Each tip has a sparse closure
    # across three words, but its difference from the same branch fits in one.
    paths = [f'f{i:03}' for i in range(138)]
    for path in paths:
        repo.write(path, path.encode())
    ids = git('hash-object', '-w', '--stdin-paths', data=('\n'.join(paths) + '\n').encode()).splitlines()
    trees = []
    for branch in range(branches):
        entries = [b'100644 blob ' + oid + f'\tf{i:03}\n'.encode() for i, oid in enumerate(ids[branch::branches])]
        trees.append(git('mktree', data=b''.join(entries)).strip())
    commits = []
    for i in range(branches + 4):
        repo.env['GIT_COMMITTER_DATE'] = f'{1700000010+i} +0000'
        parent = commits[-branches].decode() if i >= branches else 'HEAD'
        commits.append(git('commit-tree', trees[i % branches].decode(), '-p', parent, '-m', str(i)).strip())
    for i, oid in enumerate(commits[-branches:]):
        git('update-ref', f'refs/heads/tip{i}', oid.decode())
    git('pack-objects', '--window=0', '.git/objects/pack/pack', data=b'\n'.join(commits + trees + ids) + b'\n')
    git('prune-packed')
    git('config', 'pack.writeBitmapLookupTable', 'true')
    detached = [*write, '--no-write-chain-file']
    name = git(*detached).strip().decode()
    bitmap = directory / f'multi-pack-index-{name}.bitmap'
    raw = bitmap.read_bytes()
    assert raw[7] & 16 and int.from_bytes(raw[8:12], 'big') == len(commits)
    rows, cursor = bitmap_rows(raw, hashlib.new(repo.algo).digest_size)
    distance = branches if branches <= 10 else 0
    assert [r[1] for r in rows] == [0]*branches + [distance]*4, rows
    # The lookup table indexes the sorted table, not the preceding file row.
    positions = {oid: i for i, (oid, _, _) in enumerate(sorted(rows))}
    for i, (oid, back, offset) in enumerate(rows):
        start = cursor + 16*positions[oid]
        base = positions[rows[i-back][0]] if back else 0xffffffff
        assert raw[start:start+16] == oid.to_bytes(4, 'big') + offset.to_bytes(8, 'big') + base.to_bytes(4, 'big')
    if case == 'layer-xor-fresh':
        bitmap.unlink()
    status, out, err = repo.call(tool, detached)
    assert not status and out == (name+'\n').encode() and chain.read_bytes() == before, (status, out, err)
    assert bitmap.read_bytes() == raw
    candidate(repo, tool, *write)
    assert chain.read_bytes() == before + out and bitmap.read_bytes() == raw
    git('multi-pack-index', 'verify')
    for oid in commits[-4:]:
        git('rev-list', '--test-bitmap', oid.decode())
    args = ['rev-list', '--objects', '--count', '--all']
    status, out, err = repo.call(tool, [*args, '--use-bitmap-index'])
    assert not status and out == git(*args), (status, out, err)
    git('fsck', '--strict', '--full')


def check_detached_bitmap(repo, tool, case):
    git = repo.setup
    seed(repo)
    directory = repo.root / '.git/objects/pack/multi-pack-index.d'
    chain = directory / 'multi-pack-index-chain'
    write = ['multi-pack-index', 'write', '--incremental', '--bitmap']
    grouped = case == 'detached-bitmap-groups'
    compact = case in ('detached-bitmap-compact', 'detached-bitmap-compact-cache')
    if case == 'detached-bitmap-compact-cache':
        git('config', 'pack.writeBitmapHashCache', 'true')
        git('config', 'pack.writeBitmapLookupTable', 'true')
    if case == 'detached-bitmap-wide':
        for i in range(65):
            repo.write(f'base-{i}', bytes([i]))
        git('add', '.')
    if grouped:
        git('config', 'bitmapPseudoMerge.tags.pattern', 'refs/tags/')
    if case == 'detached-bitmap-lookup' or grouped:
        git('config', 'pack.writeBitmapLookupTable', 'true')
    repo.env['GIT_TEST_MIDX_WRITE_REV'] = '1'
    for i in range(3):
        repo.write('changed', bytes([i]))
        git('add', 'changed')
        git('commit', '-qm', str(i))
        git('repack', '-dn')
        if i < 2 or compact:
            git(*write)
    if grouped:
        git('tag', 'fresh')
    if compact:
        names = chain.read_text().splitlines()
        write = ['multi-pack-index', 'compact', '--incremental', '--bitmap', *names[1:]]
    before = chain.read_bytes()
    detached = [*write, '--no-write-chain-file']
    name = git(*detached).strip().decode()
    files = {p: p.read_bytes() for p in directory.glob('multi-pack-index-' + name + '.*')}
    assert {p.suffix for p in files} == {'.midx', '.bitmap', '.rev'}
    bitmap = directory / f'multi-pack-index-{name}.bitmap'
    assert bool(files[bitmap][7] & 32) == grouped
    if compact:
        assert files[bitmap][7] & 20 == (20 if case == 'detached-bitmap-compact-cache' else 0)
    if case == 'detached-bitmap-fresh':
        for path in files:
            path.unlink()
    code, out, err = repo.call(tool, detached)
    assert not code and out == (name + '\n').encode(), (code, out, err)
    assert chain.read_bytes() == before
    assert all(p.read_bytes() == data for p, data in files.items())
    candidate(repo, tool, *write)
    assert chain.read_text().splitlines()[-1] == name
    assert all(p.read_bytes() == data for p, data in files.items())
    git('multi-pack-index', 'verify')
    for depth in range(3):
        git('rev-list', '--test-bitmap', f'HEAD~{depth}')
    git('fsck', '--strict', '--full')


def external_bitmap_base(directory, flat=False):
    """Remove embedded RIDX from a Git-written base, preserving its standalone order."""
    layers = directory / 'multi-pack-index.d'
    chain = layers / 'multi-pack-index-chain'
    index = directory / 'multi-pack-index' if flat else next(layers.glob('*.midx'))
    reverse, = index.parent.glob('multi-pack-index-*.rev')
    bitmap = reverse.with_suffix('.bitmap')
    old = bytes.fromhex(reverse.stem.removeprefix('multi-pack-index-'))
    width = len(old)
    def digest(data):
        return hashlib.new('sha1' if width == 20 else 'sha256', data).digest()
    raw = index.read_bytes()
    assert digest(raw[:-width]) == old == raw[-width:]
    header = bytearray(raw[:12])
    chunks = []
    for at in range(12, 12+12*header[6], 12):
        start = int.from_bytes(raw[at+4:at+12], 'big')
        end = int.from_bytes(raw[at+16:at+24], 'big')
        if raw[at:at+4] == b'RIDX':
            assert raw[start:end] == reverse.read_bytes()[12:-2*width]
        else:
            chunks.append((raw[at:at+4], raw[start:end]))
    header[6] -= 1
    assert len(chunks) == header[6]
    offset = 12 + 12*(len(chunks)+1)
    for tag, data in chunks + [(bytes(4), b'')]:
        header.extend(tag + offset.to_bytes(8, 'big'))
        offset += len(data)
    body = header + b''.join(data for _, data in chunks)
    new = digest(body)
    name = 'multi-pack-index-' + new.hex()
    index.unlink()
    (index if flat else layers / (name+'.midx')).write_bytes(body + new)
    for path, pos in ((bitmap, 12), (reverse, reverse.stat().st_size - 2*width)):
        data = bytearray(path.read_bytes()[:-width])
        assert data[pos:pos+width] == old
        data[pos:pos+width] = new
        path.unlink()
        path.with_name(name + path.suffix).write_bytes(data + digest(data))
    if not flat:
        assert chain.read_bytes() == old.hex().encode() + b'\n'
        chain.write_bytes(new.hex().encode() + b'\n')
    return index.parent / (name+'.rev')


def check_external_bitmap(repo, tool, case):
    mode = case.removeprefix('layer-external-')
    git = repo.setup
    directory = repo.root / '.git/objects/pack'
    layers = directory / 'multi-pack-index.d'
    chain = layers / 'multi-pack-index-chain'
    flat = mode == 'convert'
    seed(repo)
    git('repack', '-adn')
    write = ['multi-pack-index', 'write', '--bitmap']
    repo.env['GIT_TEST_MIDX_WRITE_REV'] = '1'
    git(*write, *([] if flat else ['--incremental']))
    del repo.env['GIT_TEST_MIDX_WRITE_REV']
    reverse = external_bitmap_base(directory, flat)
    original = reverse.read_bytes()
    git('multi-pack-index', 'verify')
    git('rev-list', '--test-bitmap', 'HEAD')
    write.append('--incremental')
    compact = mode.startswith('compact')
    base_packs = set(directory.glob('*.idx'))
    count = 3 if compact else 2 if mode in ('deep', 'prefix') else 1
    for i in range(count):
        repo.write('fresh', str(i).encode())
        git('add', 'fresh')
        git('commit', '-qm', str(i))
        if mode != 'repack':
            git('repack', '-dn')
        if compact or i+1 < count:
            git(*write)
    prior = chain.read_text().splitlines() if not flat else []
    args = write.copy()
    if compact:
        args = ['multi-pack-index', 'compact', '--bitmap']
        if mode != 'compact-flat':
            args.append('--incremental')
        args += [prior[1 if mode == 'compact-prefix' else 0], prior[-1]]
    if mode == 'repack':
        args = ['repack', '-n', '--write-midx=incremental', '--write-bitmap-index']
    detached = mode in ('detached', 'compact-detached')
    if detached:
        args.insert(3, '--no-write-chain-file')
    data = b''
    if mode == 'prefix':
        args.extend(['--base='+prior[0], '--no-write-chain-file', '--stdin-packs'])
        # Cover both the skipped layer and the new commit in the detached tip.
        data = b''.join(p.name.encode()+b'\n' for p in sorted(set(directory.glob('*.idx')) - base_packs))
        detached = True
    expected = objects(repo)
    status, out, err = repo.call(tool, args, data=data)
    assert status == 0, (mode, status, out, err)
    if detached:
        assert chain.read_text().splitlines() == prior
        name = out.strip().decode()
        assert len(name) == len(prior[0])
        assert (layers / f'multi-pack-index-{name}.bitmap').is_file()
        chain.write_text(('' if compact else prior[0]+'\n') + name+'\n')
    else:
        assert not out, (mode, out)
    if mode == 'compact-flat':
        assert not chain.exists() and (directory / 'multi-pack-index').is_file()
    elif compact:
        assert len(chain.read_text().splitlines()) == (2 if mode == 'compact-prefix' else 1)
    else:
        names = chain.read_text().splitlines()
        assert len(names) == (2 if detached or flat else len(prior)+1)
        assert names[0] == reverse.stem.removeprefix('multi-pack-index-')
        assert (layers / reverse.name).read_bytes() == original
    git('multi-pack-index', 'verify')
    git('rev-list', '--test-bitmap', 'HEAD')
    assert objects(repo) == expected and not list(directory.rglob('*.lock'))
    git('fsck', '--strict', '--full')


def check_layer_reverse(repo, tool, case):
    git = repo.setup
    seed(repo)
    directory = repo.root / '.git/objects/pack'
    layers = directory / 'multi-pack-index.d'
    chain = layers / 'multi-pack-index-chain'
    width = hashlib.new(repo.algo).digest_size
    write = ['multi-pack-index', 'write', '--bitmap', '--incremental']
    repo.env['GIT_TEST_MIDX_WRITE_REV'] = '1'
    counts = []

    def check_reverse(path, prefix, count):
        data = path.read_bytes()
        at = data.index(b'RIDX', 12)
        offset = int.from_bytes(data[at+4:at+12], 'big')
        raw = path.with_suffix('.rev').read_bytes()
        assert raw[:8] == b'RIDX\0\0\0\1' and len(raw) == 12 + 4*count + 2*width
        assert raw[-2*width:-width] == data[-width:]
        assert raw[-width:] == hashlib.new(repo.algo, raw[:-width]).digest()
        # Embedded positions are global; the external permutation is layer-local.
        rows = [int.from_bytes(raw[12+4*i:16+4*i], 'big') for i in range(count)]
        assert sorted(rows) == list(range(count))
        assert data[offset:offset+4*count] == b''.join((prefix+n).to_bytes(4, 'big') for n in rows)

    for i in range(3):
        repo.write('changed', bytes([i]))
        git('add', 'changed')
        git('commit', '-qm', str(i))
        git('repack', '-dn')
        prefix = sum(counts)
        counts.append(len(objects(repo)) - prefix)
        if i == 2 and case == 'layer-reverse-adopt':
            # Model interruption after the reverse link. Bitmap encodings can
            # differ between writers, so test that receipt independently.
            name = git(*write, '--no-write-chain-file').strip().decode()
            detached = layers / f'multi-pack-index-{name}.midx'
            prior = detached.with_suffix('.rev').read_bytes()
            detached.with_suffix('.bitmap').unlink()
            del repo.env['GIT_TEST_MIDX_WRITE_REV']
            code, out, err = repo.call(tool, [*write, '--no-write-chain-file'])
            assert not code and out.strip().decode() == name, (code, out, err)
            assert detached.with_suffix('.rev').read_bytes() == prior
            assert len(chain.read_text().splitlines()) == 2
        candidate(repo, tool, *write)
        names = chain.read_text().splitlines()
        assert len(names) == i+1
        path = layers / f'multi-pack-index-{names[-1]}.midx'
        check_reverse(path, prefix, counts[-1])
        git('multi-pack-index', 'verify')
        git('rev-list', '--test-bitmap', 'HEAD')
    if case == 'layer-reverse-adopt':
        assert name == names[-1] and path.with_suffix('.rev').read_bytes() == prior
    else:
        candidate(repo, tool, 'multi-pack-index', 'compact', '--incremental', '--bitmap', *names[1:])
        lower, upper = chain.read_text().splitlines()
        assert lower == names[0]
        check_reverse(layers / f'multi-pack-index-{upper}.midx', counts[0], sum(counts[1:]))
        git('multi-pack-index', 'verify')
        git('rev-list', '--test-bitmap', 'HEAD')
    git('fsck', '--strict', '--full')


def check_layer_bitmap(repo, tool):
    seed(repo)
    directory = repo.root/'.git/objects/pack/multi-pack-index.d'
    chain = directory/'multi-pack-index-chain'
    write = ['multi-pack-index', 'write', '--incremental', '--bitmap']
    for i in range(3):
        if i:
            repo.write('changed', bytes([i]))
            repo.setup('add', 'changed')
            repo.setup('commit', '-qm', str(i))
        previous = set(directory.parent.glob('*.idx'))
        repo.setup('repack', '-d')
        if i == 2:
            last, = set(directory.parent.glob('*.idx')) - previous
            candidate(repo, tool, *write, '--no-write-chain-file', '--base=')
        candidate(repo, tool, *write)
        assert len(chain.read_bytes().splitlines()) == i+1
        repo.setup('multi-pack-index', 'verify')
        for depth in range(i+1):
            repo.setup('rev-list', '--test-bitmap', f'HEAD~{depth}')
            candidate(repo, tool, 'rev-list', '--test-bitmap', f'HEAD~{depth}')
    layers = chain.read_bytes().splitlines()
    detached = [*write, '--no-write-chain-file']
    base = '--base=' + layers[1].decode()
    before = {p: p.read_bytes() for p in directory.iterdir()}
    # Discovery finds no new packs; explicit selection can rebuild the last layer.
    status, out, err = repo.call(tool, [*detached, base])
    assert not status and not out and not err, (status, out, err)
    assert before == {p: p.read_bytes() for p in directory.iterdir()}
    data = (last.name + '\n').encode()
    status, out, err = repo.call(tool, [*detached, '--stdin-packs', base], data=data)
    assert not status and out == layers[2] + b'\n' and chain.read_bytes().splitlines() == layers, (out, err)
    missing = '--base=' + '1'*len(layers[0])
    status, out, err = repo.call(tool, [*detached, '--stdin-packs', missing], data=data)
    assert status == 255 and not out and b'could not find base MIDX' in err, (status, out, err)
    assert before == {p: p.read_bytes() for p in directory.iterdir()}
    repo.setup('multi-pack-index', 'verify')
    repo.setup('rev-list', '--test-bitmap', 'HEAD')


def check_standalone_index(repo, tool):
    seed(repo)
    data = repo.setup('pack-objects', '--all', '--stdout')
    repo.env['GIT_CEILING_DIRECTORIES'] = str(repo.base)
    results = []
    fmt = '--object-format='+repo.algo
    for n, binary in enumerate((repo.git, tool)):
        repo.cwd = repo.base/f'outside-{n}'
        repo.cwd.mkdir()
        repo.write('input.pack', data)
        answers = []
        for args in ([fmt, '--stdin'], [fmt, 'input.pack'], ['--strict', fmt, 'input.pack'],
                     ['--verify', 'input.pack'], ['--verify', fmt, 'input.pack']):
            code, out, err = repo.call(binary, ['index-pack', *args], data)
            answers.append((code, out, {p.name: p.read_bytes() for p in repo.cwd.iterdir()}))
        assert answers[0][0] == 128 and len(answers[0][2]) == 1
        assert answers[1][0] == answers[2][0] == answers[4][0] == 0
        assert answers[3][0] == (0 if repo.algo == 'sha1' else 128)
        results.append(answers)
    assert results[0] == results[1]


def check_pack_v3(repo, tool):
    seed(repo)
    git = repo.setup
    git('bundle', 'create', 'test.bundle', '--all')
    header, pack = (repo.root / 'test.bundle').read_bytes().split(b'\n\n', 1)
    width = hashlib.new(repo.algo).digest_size
    body = b'PACK' + (3).to_bytes(4, 'big') + pack[8:-width]
    pack = body + hashlib.new(repo.algo, body).digest()
    count = int.from_bytes(body[8:12], 'big')
    assert repo.call(tool, ['index-pack', '--stdin', '--pack_header=3,' + str(count)], pack[12:])[0] == 0
    idx, = (repo.root / '.git/objects/pack').glob('*.idx')
    assert idx.with_suffix('.pack').read_bytes() == pack
    git('prune-packed')
    candidate(repo, tool, 'verify-pack', '-v', str(idx))
    candidate(repo, tool, 'fsck', '--full')
    git('verify-pack', str(idx))
    candidate(repo, tool, 'multi-pack-index', 'write', '--bitmap')
    candidate(repo, tool, 'multi-pack-index', 'verify')
    for exe in (tool, repo.git):
        candidate(repo, exe, 'rev-list', '--test-bitmap', 'HEAD')
    code, output, err = repo.call(tool, ['pack-objects', '--stdout', '--all'])
    assert code == 0 and output.startswith(b'PACK'), err
    git('index-pack', '--stdin', data=output)
    (repo.root / 'test.bundle').write_bytes(header + b'\n\n' + pack)
    git('init', '-q', '--bare', '--object-format=' + repo.algo, '../receiver')
    candidate(repo, tool, '-C', '../receiver', 'bundle', 'unbundle', str(repo.root / 'test.bundle'))
    git('-C', '../receiver', 'cat-file', '-e', git('rev-parse', 'HEAD').strip().decode())
    bad = body[:4] + (4).to_bytes(4, 'big') + body[8:]
    assert repo.call(tool, ['index-pack', '--stdin'], bad + hashlib.new(repo.algo, bad).digest())[0] != 0


def check_pack_damage(repo, tool):
    # Fix the physical chain explicitly: whole, REF_DELTA, REF_DELTA.
    body = b'PACK'+(2).to_bytes(4, 'big')+(3).to_bytes(4, 'big')
    ids = []
    for data in (b'abc', b'abcd', b'abcde'):
        if ids:
            delta = bytes([len(data)-1, len(data), 0x90, len(data)-1, 1, data[-1]])
            body += bytes([0x70+len(delta)])+bytes.fromhex(ids[-1])+zlib.compress(delta)
        else:
            body += b'\x33'+zlib.compress(data)
        ids.append(repo.setup('hash-object', '--stdin', data=data).strip().decode())
    trailer = hashlib.new(repo.algo, body).digest()
    path = repo.root/'.git/objects/pack'/('pack-'+trailer.hex()+'.pack')
    path.write_bytes(body+trailer)
    repo.setup('index-pack', str(path))
    loose = path.parent.parent/ids[1][:2]/ids[1][2:]
    loose.parent.mkdir(exist_ok=True)
    loose.write_bytes(zlib.compress(b'blob 4\0abcd'))
    for offset in (12, 14):
        path.write_bytes(body[:offset]+b'\0'+body[offset+1:]+trailer)
        for binary in (repo.git, tool):
            got = [repo.call(binary, ['cat-file', 'blob', oid])[:2] for oid in ids]
            assert got == [(128, b''), (0, b'abcd'), (0, b'abcde')], got
    # An intact zlib stream does not prove that this is the requested object.
    path.write_bytes(body.replace(zlib.compress(b'abc'), zlib.compress(b'xyz'))+trailer)
    got = [repo.call(tool, ['cat-file', 'blob', oid])[:2] for oid in ids]
    assert got == [(128, b''), (0, b'abcd'), (0, b'abcde')], got
    path.write_bytes(body[:8]+b'\xff\0\0\0'+body[12:]+trailer)
    args = ['cat-file', '--batch-all-objects', '--batch-check']
    assert repo.call(tool, args)[:2] == repo.call(repo.git, args)[:2]
    path.write_bytes(body+trailer)
    other = repo.setup('pack-objects', '--stdout', data=ids[1].encode()+b'\n')
    repo.write('wrong.pack', other)
    repo.write('wrong.idx', path.with_suffix('.idx').read_bytes())
    for binary in (repo.git, tool):
        assert repo.call(binary, ['verify-pack', 'wrong.idx'])[0] == 1
    # A late stream error must not leak a prefix of a large packed blob.
    payload = b'a' * 131073
    oid = repo.setup('hash-object', '--stdin', data=payload).strip().decode()
    body = b'PACK'+(2).to_bytes(4, 'big')+(1).to_bytes(4, 'big')+b'\xb1\x80\x40'+zlib.compress(payload)
    trailer = hashlib.new(repo.algo, body).digest()
    path = path.parent/('pack-'+trailer.hex()+'.pack')
    path.write_bytes(body+trailer)
    repo.setup('index-pack', str(path))
    assert repo.call(tool, ['cat-file', 'blob', oid])[:2] == (0, payload)
    path.write_bytes(body[:15]+zlib.compress(b'b'*len(payload))+trailer)
    assert repo.call(tool, ['cat-file', '--batch'], (oid+'\n').encode())[:2] == (128, b'')
    path.write_bytes(body[:-1]+bytes([body[-1] ^ 1])+trailer)
    assert repo.call(tool, ['cat-file', 'blob', oid])[:2] == (128, b'')


def check_sparse_edges(repo, tool):
    repo.write('one/sub/file', b'copied')
    repo.write('two/other', b'unchanged')
    repo.setup('add', '.')
    repo.setup('commit', '-qm', 'base')
    repo.write('two/new/file', b'copied')
    repo.setup('add', '.')
    repo.setup('commit', '-qm', 'copy a subtree from an unchanged sibling')
    for flag in ('--no-sparse', '--sparse'):
        ids = pack_members(repo, tool, '--revs', flag, data=b'HEAD\n^HEAD^\n')
        assert len(ids) == (3 if flag == '--no-sparse' else 5), ids


def check_pack_runs(repo, tool):
    # Each fixed thin pack ends with a second, whole copy of the prior blob.
    directory = repo.root/'.git/objects/pack'
    previous = b''
    for i in range(4):
        repo.write('file', hashlib.shake_256(b'base').digest(4096)+bytes([i]))
        repo.setup('add', 'file')
        repo.setup('commit', '-qm', str(i))
        tree = repo.setup('rev-parse', 'HEAD^{tree}')
        data = previous+tree+repo.setup('rev-parse', ':file').strip()+b' file\n'
        status, packed, err = repo.call(tool, ['pack-objects', '--stdout'], data)
        assert not status, err
        repo.setup('index-pack', '--stdin', '--fix-thin', data=packed)
        previous = b'-'+tree
    for depth in (3, 2, 0):
        status, packed, err = repo.call(tool, ['pack-objects', '--stdout', '--all', '--window=0', f'--depth={depth}'])
        assert not status, err
        path = repo.write('result.pack', packed)
        repo.setup('index-pack', '--strict', str(path))
        rows = repo.setup('verify-pack', '-v', str(path)).splitlines()
        assert max([int(r.split()[3][:-1]) for r in rows if r.startswith(b'chain length = ')] or [0]) == depth
    assert len(list(directory.glob('*.pack'))) == 4


def check_bitmap_runs(repo, tool):
    seed(repo)
    repo.setup('commit', '--allow-empty', '-qm', 'make the first pack larger')
    repo.setup('repack', '-ad')
    directory = repo.root/'.git/objects/pack'
    first, = directory.glob('*.idx')
    repo.write('other', b'other\n')
    repo.setup('add', 'other')
    repo.setup('commit', '-qm', 'other')
    repo.setup('repack', '-d')
    preferred, = set(directory.glob('*.idx'))-{first}
    candidate(repo, tool, 'multi-pack-index', 'write', '--bitmap', '--preferred-pack='+preferred.name)
    for mode, count in [('single', 1), ('multi', 2)]:
        trace = repo.base/mode
        repo.env['GIT_TRACE2_EVENT'] = str(trace)
        status, packed, err = repo.call(tool, ['-c', 'pack.allowPackReuse='+mode, 'pack-objects', '--stdout', '--revs', '--all'])
        del repo.env['GIT_TRACE2_EVENT']
        assert not status, err
        repo.setup('index-pack', '--strict', str(repo.write(mode+'.pack', packed)))
        metrics = {e['key']: int(e['value']) for e in map(json.loads, trace.read_text().splitlines())
                   if e.get('category') == 'pack-objects' and e.get('event') == 'data'}
        assert metrics['packs-reused'] == count and metrics['range-bytes'] > 0, metrics
        assert metrics['pack-reused'] == (3 if count == 1 else len(objects(repo))), metrics
    # The MIDX and bitmap still match their trailers; an entry CRC does not.
    blob = repo.setup('rev-parse', 'HEAD:other').strip()
    rows = repo.setup('show-index', data=preferred.read_bytes()).splitlines()
    pos, = [int(row.split()[0]) for row in rows if row.split()[1] == blob]
    source = preferred.with_suffix('.pack')
    damaged = bytearray(source.read_bytes())
    damaged[pos+2] ^= 1
    source.chmod(0o644)
    source.write_bytes(damaged)
    status, _, err = repo.call(tool, ['-c', 'pack.allowPackReuse=multi', 'pack-objects', '--stdout', '--revs', '--all'])
    assert status and b'CRC' in err, (status, err)


def check_layer_groups(repo, tool, case):
    git = repo.setup
    seed(repo)
    git('tag', 'base')
    git('repack', '-adn')
    write = ['multi-pack-index', 'write', '--bitmap', '--incremental']
    directory = repo.root / '.git/objects/pack'
    layers = directory / 'multi-pack-index.d'
    chain = layers / 'multi-pack-index-chain'
    flat = case == 'flat-group-snapshot'
    if not flat:
        git(*write)
    prefix = len(objects(repo)) if not flat else 0
    before = {p: p.read_bytes() for p in layers.glob('*')}
    git('commit', '--allow-empty', '-qm', 'tip')
    git('tag', 'fresh')
    git('repack', '-dn')
    snapshot = case in ('layer-group-snapshot', 'flat-group-snapshot')
    if flat:
        write.remove('--incremental')
    if snapshot:
        repo.write('snapshot', git('rev-parse', 'base'))
        write.append('--refs-snapshot=snapshot')
    if case == 'layer-group-errors':
        code, out, err = repo.call(tool, ['-c', 'bitmapPseudoMerge.tags.pattern', *write])
        assert code == 128 and not out and b'missing value' in err, (code, err)
        assert before == {p: p.read_bytes() for p in layers.iterdir()}
        return
    pattern = 'refs/tags/base' if case == 'layer-group-base' else 'refs/tags/'
    options = ['-c', 'bitmapPseudoMerge.tags.pattern=' + pattern]
    if case == 'layer-group-overlap':
        options.extend(['-c', 'bitmapPseudoMerge.all.pattern=refs/'])
    lookup = case == 'layer-group-overlap'
    options.extend(['-c', 'pack.writeBitmapLookupTable=' + str(lookup).lower()])
    candidate(repo, tool, *options, *write)
    if flat:
        bitmap, = directory.glob('multi-pack-index-*.bitmap')
    else:
        names = chain.read_bytes().splitlines()
        assert len(names) == 2 and names[0] == before[chain].strip()
        bitmap = layers / ('multi-pack-index-' + names[1].decode() + '.bitmap')
        assert all(p.read_bytes() == data for p, data in before.items() if p != chain)
    data = bitmap.read_bytes()
    samples = int.from_bytes(data[8:12], 'big')
    assert samples == int(not snapshot) + int(flat)
    assert bool(data[7] & 32) == (case != 'layer-group-base')
    if data[7] & 32:
        # The name cache is local, but group positions include the base.
        end = len(data) - hashlib.new(repo.algo).digest_size
        if data[7] & 4:
            end -= 4 * (len(objects(repo)) - prefix)
        if data[7] & 16:
            end -= 16 * samples
        count = int.from_bytes(data[end-24:end-20], 'big')
        members = int.from_bytes(data[end-20:end-16], 'big')
        assert count == 1 + int(lookup) and members == 1 + int(flat), (count, members)
        start = end - int.from_bytes(data[end-8:end], 'big')
        table = start + int.from_bytes(data[end-16:end-8], 'big')
        if not flat:
            assert int.from_bytes(data[table:table+4], 'big') == prefix
            assert bool(data[table+4] & 128) == lookup
            # Each tiny nonuniform EWAH has one literal word. Only the new
            # commit is a parent, but the closure must include the whole prefix.
            cursor = start
            for _ in range(count):
                for bits in (1 << prefix, (1 << (prefix + 1)) - 1):
                    assert int.from_bytes(data[cursor+4:cursor+8], 'big') == 2
                    assert int.from_bytes(data[cursor+8:cursor+16], 'big') == 1 << 33
                    assert int.from_bytes(data[cursor+16:cursor+24], 'big') == bits
                    cursor += 28
            assert cursor == table
    git('multi-pack-index', 'verify')
    git('rev-list', '--test-bitmap', 'base')
    assert (repo.call(repo.git, ['rev-list', '--test-bitmap', 'fresh'])[0] == 0) != snapshot
    args = ['rev-list', '--objects', '--no-object-names', '--all']
    expected = sorted(git(*args).splitlines())
    for binary in (repo.git, tool):
        code, out, err = repo.call(binary, [*args, '--use-bitmap-index'])
        assert not code and sorted(out.splitlines()) == expected, err
    if lookup:
        trace = repo.base / 'trace'
        keys = ('bitmap/hits', 'pseudo_merges_satisfied', 'pseudo_merges_cascades')
        for i in range(3):
            if i:
                prior = {p: p.read_bytes() for p in layers.iterdir() if p != chain}
                git('commit', '--allow-empty', '-qm', f'append-{i}')
                git('tag', f'append-{i}')
                git('repack', '-dn')
                candidate(repo, tool, *options, *write)
                assert all(p.read_bytes() == raw for p, raw in prior.items())
            assert len(chain.read_bytes().splitlines()) == i + 2
            git('multi-pack-index', 'verify')
            git('rev-list', '--test-bitmap', 'HEAD')
            # A correct count alone does not distinguish a bitmap hit from a walk.
            for tip in ('--all', 'base'):
                args = ['rev-list', '--objects', '--count', tip]
                expected = git(*args)
                for binary in (repo.git, tool):
                    trace.unlink(missing_ok=True)
                    repo.env['GIT_TRACE2_EVENT'] = str(trace)
                    code, out, err = repo.call(binary, [*args, '--use-bitmap-index'])
                    del repo.env['GIT_TRACE2_EVENT']
                    assert not code and out == expected, (i, tip, code, out, expected, err)
                    events = map(json.loads, trace.read_text().splitlines())
                    counters = {e['key']: int(e['value']) for e in events
                                if e.get('category') == 'bitmap' and e.get('key') in keys}
                    if tip == '--all':
                        assert tuple(counters.get(k) for k in keys) == (0, 2, 1), (i, tip, counters)
                    else:
                        # A single commit can be served directly without visiting groups.
                        assert counters['bitmap/hits'] == 1 and sum(counters.values()) == 1, counters
    git('fsck', '--full', '--strict')


def check_group_bitmap(repo, tool):
    seed(repo)
    repo.setup('tag', 'v1')
    repo.setup('commit', '--allow-empty', '-qm', 'second')
    repo.setup('tag', 'v2')
    for options, message in [(['-c', 'bitmapPseudoMerge.tags.pattern'], b'missing value'),
                             (['-c', 'bitmapPseudoMerge.tags.pattern=refs/', '-c', 'bitmapPseudoMerge.tags.threshold=never'],
                              b'unstable threshold before stable one')]:
        code, _, err = repo.call(tool, [*options, 'repack', '-adb'])
        assert code == 128 and message in err, (code, err)
        assert not list((repo.root/'.git/objects/pack').iterdir())
    trace = repo.base/'trace'
    repo.env['GIT_TRACE2_EVENT'] = str(trace)
    candidate(repo, tool, '-c', 'bitmapPseudoMerge.tags.pattern=refs/tags/',
              '-c', 'bitmapPseudoMerge.all.pattern=refs/', '-c', 'pack.writeBitmapLookupTable=true',
              '-c', 'pack.writeBitmapHashCache=false', 'repack', '-adbn')
    del repo.env['GIT_TRACE2_EVENT']
    events = list(map(json.loads, trace.read_text().splitlines()))
    assert any(e.get('label') == 'writing_lookup_table' for e in events)
    bitmap, = (repo.root/'.git/objects/pack').glob('*.bitmap')
    data = bitmap.read_bytes()
    count = int.from_bytes(data[8:12], 'big')
    assert any(e.get('key') == 'num_selected_commits' and int(e['value']) == count for e in events)
    end = len(data)-hashlib.new(repo.algo).digest_size-16*count
    assert data[7] & 0x30 == 0x30 and int.from_bytes(data[end-24:end-20], 'big') == 2
    assert int.from_bytes(data[end-20:end-16], 'big') == 2
    repo.setup('rev-list', '--test-bitmap', 'HEAD')
    args = ['rev-list', '--objects', '--no-object-names', '--all']
    expected = sorted(repo.setup(*args).splitlines())
    for binary in (repo.git, tool):
        code, out, err = repo.call(binary, [*args, '--use-bitmap-index'])
        assert not code and sorted(out.splitlines()) == expected, (code, err)
    for stale in (False, True):
        if stale:
            repo.setup('commit', '--allow-empty', '-qm', 'late')
        args = ['rev-list', '--objects', '--count', '--all']
        expected = repo.setup(*args)
        trace.unlink()
        repo.env['GIT_TRACE2_EVENT'] = str(trace)
        code, out, err = repo.call(tool, [*args, '--use-bitmap-index'])
        del repo.env['GIT_TRACE2_EVENT']
        assert not code and out == expected, (code, out, expected, err)
        events = map(json.loads, trace.read_text().splitlines())
        counters = {e['key']: int(e['value']) for e in events if e.get('category') == 'bitmap'
                    and e.get('key', '').startswith('pseudo_merges_')}
        assert counters['pseudo_merges_satisfied'] == 2 and counters['pseudo_merges_cascades'] == 1, counters
    def rewrite():
        trace.unlink()
        repo.env['GIT_TRACE2_EVENT'] = str(trace)
        candidate(repo, tool, '-c', 'bitmapPseudoMerge.tags.pattern=refs/tags/', 'repack', '-adbn')
        del repo.env['GIT_TRACE2_EVENT']
        events = map(json.loads, trace.read_text().splitlines())
        return next(int(e['value']) for e in events if e.get('key') == 'building_bitmaps_pseudo_merge_reused')
    assert rewrite() == 1
    # The same group size can still name different members.
    repo.setup('tag', '-f', 'v1', 'HEAD')
    assert rewrite() == 0
    assert rewrite() == 1
    bitmap, = (repo.root/'.git/objects/pack').glob('*.bitmap')
    data = bytearray(bitmap.read_bytes()[:-hashlib.new(repo.algo).digest_size])
    data[12] ^= 1
    bitmap.chmod(0o600)
    bitmap.write_bytes(data + hashlib.new(repo.algo, data).digest())
    assert rewrite() == 0
    repo.setup('rev-list', '--test-bitmap', 'HEAD')


def check_extra_bitmap(repo, tool):
    seed(repo)
    git = repo.setup
    git('repack', '-adb')
    directory = repo.root/'.git/objects/pack'
    old, = directory.glob('pack-*.bitmap')
    contents = old.read_bytes()
    old.unlink()
    old.with_suffix('.keep').touch()
    git('commit', '--allow-empty', '-qm', 'another')
    candidate(repo, tool, 'repack', '-adb')
    git('rev-list', '--test-bitmap', 'HEAD')
    assert old.with_suffix('.pack').exists()
    assert len(list(directory.glob('pack-*.bitmap'))) == 1
    old.write_bytes(contents)
    trace = repo.base/'multiple.trace'
    repo.env['GIT_TRACE2_EVENT'] = str(trace)
    candidate(repo, tool, 'rev-list', '--use-bitmap-index', 'HEAD')
    del repo.env['GIT_TRACE2_EVENT']
    keys = [json.loads(line).get('key') for line in trace.read_text().splitlines()]
    assert keys.count('opened bitmap file') == keys.count('ignoring extra bitmap file') == 1, keys
    git('fsck', '--full')


def check_limited_bitmap(repo, tool):
    git = repo.setup
    git('config', 'pack.packSizeLimit', '1')
    args = ['pack-objects', '--all', '--name-hash-version=2', '--write-bitmap-index']
    for prefix in ('empty', '.git/objects/pack/pack'):
        if prefix != 'empty':
            seed(repo)
        code, out, err = repo.call(tool, [*args, prefix])
        assert not code and b'requires --name-hash-version=1' in err, err
        pack = repo.root / (prefix + '-' + out.strip().decode() + '.pack')
        assert pack.with_suffix('.bitmap').is_file()
        git('verify-pack', str(pack.with_suffix('.idx')))
    git('rev-list', '--test-bitmap', 'HEAD')
    code, out, err = repo.call(tool, [*args, '--stdout'])
    assert not code and out.startswith(b'PACK') and b'requires --name-hash' not in err, err


def check_collection_limit(repo, tool, case):
    mode = case.removeprefix('collection-limit-')
    git = repo.setup
    directory = repo.root / '.git/objects/pack'
    unit = 1 << 20
    args = ['gc', '--no-detach']
    if mode.startswith('maintenance'):
        args = ['maintenance', 'run', '--task=gc']
    elif mode.startswith('geometry'):
        args = ['maintenance', 'run', '--task=geometric-repack']
    elif mode == 'classic':
        args += ['--no-cruft']
    elif mode == 'immediate':
        args += ['--prune=now']
    if mode.endswith('invalid'):
        seed(repo)
        git('repack', '-adn')
        git('commit', '--allow-empty', '-qm', 'before planning')
        for value in ('-1', '1z'):
            before = verification_image(repo)
            code, out, err = repo.call(tool, ['-c', 'pack.packSizeLimit=' + value, *args])
            assert code == 128 and not out and err, (case, code, out, err)
            # Git may already have packed refs. Native collection must validate
            # the layout before expiry or publication, even with an existing pack.
            after = verification_image(repo)
            if tool != repo.git:
                assert before == after, case
            assert all(after.get(p) == stamp for p, stamp in before.items() if p.parent == directory)
            git('fsck', '--full', '--strict')
        return
    held = {}
    if mode in ('kept', 'copy'):
        seed(repo)
        git('repack', '-adn')
        base, = directory.glob('*.idx')
        base.with_suffix('.keep').write_bytes(b'preserve\n')
        held = {p: stamp for p, stamp in verification_image(repo).items() if p.parent == directory}
        git('config', 'repack.packKeptObjects', 'true' if mode == 'copy' else 'false')
    small = mode in ('fit', 'maintenance-fit', 'disabled-small')
    for name in ('left', 'right'):
        size = 128 if small else unit // 2
        if name == 'left' and mode == 'singleton':
            size = unit + 32
        repo.write(name, hashlib.shake_256(name.encode()).digest(size))
    git('add', '.')
    git('commit', '-qm', 'limited collection')
    if mode in ('packed', 'bitmap', 'classic', 'maintenance', 'repeat'):
        git('repack', '-adnb' if mode == 'bitmap' else '-adn')
        donor, = directory.glob('*.idx')
        git('commit', '--allow-empty', '-qm', 'later tip')
    if mode in ('fit', 'bitmap', 'copy', 'maintenance-fit'):
        git('config', 'repack.writeBitmaps', 'true')
    limit = {'disabled': '0', 'disabled-small': '0', 'clamp': '1', 'larger': '2m'}.get(mode, '1m')
    git('config', 'pack.packSizeLimit', limit)
    expected = objects(repo)
    tip = git('rev-parse', 'HEAD')
    split = not small and limit not in ('0', '2m')
    for _ in range(2 if mode == 'repeat' else 1):
        candidate(repo, tool, *args)
        assert git('rev-parse', 'HEAD') == tip and objects(repo) == expected
        after = verification_image(repo)
        assert all(after.get(p) == stamp for p, stamp in held.items()), case
        assert set(directory.glob('*.keep')) == {p for p in held if p.suffix == '.keep'}
        assert not any(p.name.startswith(('.', 'tmp')) or p.suffix == '.lock' for p in directory.iterdir())
        if mode in ('packed', 'bitmap', 'classic', 'maintenance', 'repeat'):
            assert not donor.exists() and not donor.with_suffix('.pack').exists(), case
        indexes = set(directory.glob('*.idx'))
        assert set(directory.glob('*.pack')) == {idx.with_suffix('.pack') for idx in indexes}
        new = indexes - set(held)
        assert (len(new) > 1) == split, (case, new)
        seen = set()
        for idx in new:
            git('verify-pack', str(idx))
            rows = git('show-index', data=idx.read_bytes()).splitlines()
            ids = {row.split()[1] for row in rows}
            assert ids and not ids.intersection(seen) and len(ids) == len(rows)
            seen.update(ids)
            if split and idx.with_suffix('.pack').stat().st_size > unit:
                assert mode == 'singleton' and len(ids) == 1, (case, rows)
        wanted = expected
        if mode == 'kept':
            wanted = expected - {row.split()[1] for row in git('show-index', data=base.read_bytes()).splitlines()}
        assert seen == wanted, (case, seen, wanted)
        assert len(list(directory.glob('*.bitmap'))) == int(mode in ('fit', 'maintenance-fit'))
        if mode in ('fit', 'maintenance-fit'):
            git('rev-list', '--test-bitmap', 'HEAD')
        if mode == 'geometry':
            assert (directory / 'multi-pack-index').is_file()
            git('multi-pack-index', 'verify')
        git('fsck', '--full', '--strict')


def check_repack_limit(repo, tool, case):
    git = repo.setup
    mode = case.removeprefix('repack-limit-')
    directory = repo.root / '.git/objects/pack'
    if mode == 'invalid':
        seed(repo)
        git('repack', '-ad')
        before = repo.state(raw=True)
        donor = {p: (p.stat().st_ino, p.read_bytes()) for p in directory.iterdir()}
        for value in ('-0', '-1', '1z', str(2**64)):
            args = ['-c', 'pack.packSizeLimit=' + value, 'repack', '-ad', '--max-pack-size=1m']
            code, out, err = repo.call(tool, args)
            assert code == 128 and not out, (args, code, out, err)
            assert repo.state(raw=True) == before
            assert {p: (p.stat().st_ino, p.read_bytes()) for p in directory.iterdir()} == donor
        return
    small = mode in ('fit', 'maximum', 'kept')
    size = 4096 if small else (1 << 19)
    for name in ('left', 'right'):
        length = (1 << 20) + 32 if name == 'left' and mode == 'singleton' else size
        repo.write(name, hashlib.shake_256(name.encode()).digest(length))
    if mode == 'delta':
        data = (repo.root / 'left').read_bytes()
        repo.write('similar', data[:-8] + b'changed!')
    git('add', '.')
    git('commit', '-qm', 'limited')
    protected = {}
    if mode in ('packed', 'rewrite', 'delta', 'kept', 'replace-bitmap', 'replace-midx'):
        flags = ['-adb'] if mode.startswith('replace-') else ['-ad']
        if mode == 'replace-midx':
            flags.append('--write-midx')
        git('repack', *flags)
        old, = directory.glob('pack-*.pack')
        if mode == 'kept':
            old.with_suffix('.keep').write_bytes(b'peer\n')
            protected = {p: (p.stat().st_ino, p.read_bytes()) for p in directory.iterdir()}
            repo.write('new', b'more')
            git('add', 'new')
            git('commit', '-qm', 'more')
    expected = objects(repo)
    flags = ['-d'] if mode == 'incremental' else ['-ad']
    if mode in ('bitmap', 'fit', 'replace-bitmap', 'midx-bitmap', 'replace-midx'):
        flags.append('--write-bitmap-index')
    if mode in ('midx', 'midx-bitmap', 'replace-midx'):
        flags.append('--write-midx')
    if mode in ('config', 'override', 'zero', 'disabled'):
        git('config', 'pack.packSizeLimit', '0' if mode == 'disabled' else '1m')
    if mode not in ('config', 'disabled'):
        value = {'clamp': '1', 'maximum': str(2**64 - 1), 'override': '2m', 'zero': '0'}.get(mode, '1m')
        flags.append('--max-pack-size=' + value)
    split = not small and mode not in ('override', 'disabled')
    for _ in range(2 if mode in ('rewrite', 'replace-midx') else 1):
        code, out, err = repo.call(tool, ['repack', *flags])
        assert code == 0, (mode, code, out, err)
        if mode in ('bitmap', 'replace-bitmap'):
            assert b'disabling bitmap writing' in err, err
        if mode == 'clamp':
            assert b'minimum pack size' in err, err
        indexes = sorted(directory.glob('pack-*.idx'))
        assert len(indexes) > 1 if split or protected else len(indexes) == 1, (mode, indexes)
        seen = set()
        for idx in indexes:
            git('verify-pack', str(idx))
            rows = git('show-index', data=idx.read_bytes()).splitlines()
            ids = {line.split()[1] for line in rows}
            assert ids and not ids.intersection(seen) and len(ids) == len(rows)
            seen.update(ids)
            pack = idx.with_suffix('.pack')
            if split and pack.stat().st_size > 1 << 20:
                assert mode == 'singleton' and len(rows) == 1, (mode, rows)
        assert seen == expected == objects(repo)
        assert {p: (p.stat().st_ino, p.read_bytes()) for p in protected} == protected
        assert set(directory.glob('*.keep')) == {p for p in protected if p.suffix == '.keep'}
        assert not [p for p in directory.iterdir() if p.name.startswith(('tmp', '.tmp')) or p.suffix == '.lock']
        assert set(directory.glob('*.pack')) == {idx.with_suffix('.pack') for idx in indexes}
        if '--write-midx' in flags:
            git('multi-pack-index', 'verify')
            assert (directory / 'multi-pack-index').exists()
        assert len(list(directory.glob('*.bitmap'))) == int(mode in ('fit', 'midx-bitmap', 'replace-midx'))
        if mode in ('fit', 'midx-bitmap', 'replace-midx'):
            git('rev-list', '--test-bitmap', 'HEAD')
        git('fsck', '--strict', '--full')


def check_split_bitmap(repo, tool):
    git = repo.setup
    for name in ('left', 'right'):
        repo.write(name, hashlib.shake_256(name.encode()).digest(1 << 19))
    git('add', '.')
    git('commit', '-qm', 'split')
    expected = set(git('rev-list', '--objects', '--no-object-names', 'HEAD').splitlines())
    for prefix, flag in [('normal', '--write-bitmap-index'), ('quiet', '--write-bitmap-index-quiet')]:
        args = ['pack-objects', '--all', '--max-pack-size=1m', flag, prefix]
        code, out, err = repo.call(tool, args)
        assert code == 0 and len(out.splitlines()) > 1, (out, err)
        assert err.count(b'disabling bitmap writing') == (prefix == 'normal'), err
        assert not list(repo.root.glob(prefix + '-*.bitmap'))
        seen = set()
        for digest in out.decode().splitlines():
            idx = repo.root / f'{prefix}-{digest}.idx'
            git('verify-pack', idx.name)
            assert idx.with_suffix('.pack').stat().st_size <= 1 << 20
            rows = git('show-index', data=idx.read_bytes())
            for row in rows.splitlines():
                oid = row.split()[1]
                assert oid not in seen
                seen.add(oid)
        assert seen == expected


def check_named_bitmap(repo, tool):
    seed(repo)
    repo.setup('commit', '--allow-empty', '-qm', 'second')
    candidate(repo, tool, 'pack-objects', '--all', '--write-bitmap-index', '.git/objects/pack/pack')
    bitmap, = (repo.root/'.git/objects/pack').glob('*.bitmap')
    repo.setup('verify-pack', str(bitmap.with_suffix('.idx')))
    for tip in ('HEAD', 'HEAD^'):
        repo.setup('rev-list', '--test-bitmap', tip)


def check_live_bitmap(repo, tool, case):
    git = repo.setup
    seed(repo)
    git('repack', '-adn')
    directory = repo.root / '.git/objects/pack'
    layers = directory / 'multi-pack-index.d'
    chain = layers / 'multi-pack-index-chain'
    write = ['multi-pack-index', 'write', '--bitmap']
    if case != 'live-flat':
        write.append('--incremental')
    append = case not in ('live-first', 'live-flat')
    if append:
        git(*write)
    prior = {p: p.read_bytes() for p in layers.glob('*')}
    git('checkout', '-q', '--detach')
    for n in range(4):
        git('commit', '--allow-empty', '-qm', str(n))
    git('repack', '-dn')
    lost = git('rev-parse', 'HEAD').strip().decode()
    if case == 'live-detached':
        blob = git('hash-object', '-w', '--stdin', data=b'not a commit')
        git('update-ref', 'refs/tags/blob', blob.strip().decode())
    elif case == 'live-tag':
        git('tag', '-am', 'only root', 'release', 'HEAD^')
    elif case == 'live-outside':
        git('checkout', '-qb', 'outside', 'HEAD^')
        git('commit', '--allow-empty', '-qm', 'loose child')
    else:
        git('branch', 'published', 'HEAD^')
    candidate(repo, tool, *write)
    if case == 'live-flat':
        bitmap, = directory.glob('multi-pack-index-*.bitmap')
    else:
        names = chain.read_bytes().splitlines()
        assert len(names) == 1 + int(append)
        bitmap = layers / ('multi-pack-index-' + names[-1].decode() + '.bitmap')
        assert all(p.read_bytes() == data for p, data in prior.items() if p != chain)
    expected = 0 if case == 'live-detached' else 3 + int(not append)
    assert int.from_bytes(bitmap.read_bytes()[8:12], 'big') == expected
    git('multi-pack-index', 'verify')
    for n in range(5):
        rev = f'{lost}~{n}'
        code, _, err = repo.call(repo.git, ['rev-list', '--test-bitmap', rev])
        sampled = n == 4 or (n > 0 and case != 'live-detached')
        assert (code == 0) == sampled, (rev, code, err)
    assert git('cat-file', '-t', lost) == b'commit\n'
    git('fsck', '--full', '--strict')


def check_layer_cache(repo, tool, case):
    git = repo.setup
    seed(repo)
    git('repack', '-adn')
    layers = repo.root / '.git/objects/pack/multi-pack-index.d'
    chain = layers / 'multi-pack-index-chain'
    write = ['multi-pack-index', 'write', '--incremental', '--bitmap']
    git(*write)
    base = objects(repo)
    repo.write('new', b'new blob')
    git('add', 'new')
    git('commit', '-qm', 'fresh')
    # The new physical pack also covers the entire base and has name hints.
    digest = git('pack-objects', '--all', '--write-bitmap-index', '.git/objects/pack/pack').strip().decode()
    source = layers.parent / f'pack-{digest}.bitmap'
    saved = source.read_bytes()
    ids = sorted(objects(repo))
    end = len(saved) - len(digest) // 2
    cache = saved[end-4*len(ids):end]
    assert any(cache[i*4:i*4+4] != bytes(4) for i, oid in enumerate(ids) if oid not in base)
    if case == 'layer-cache-snapshot':
        repo.write('snapshot', git('rev-parse', 'HEAD'))
        write.append('--refs-snapshot=snapshot')
    if case == 'layer-cache-off':
        git('config', 'pack.writeBitmapHashCache', 'false')
    git('config', 'pack.writeBitmapLookupTable', 'true')
    candidate(repo, tool, *write)
    rows = chain.read_bytes().splitlines()
    assert len(rows) == 2
    raw = (layers / ('multi-pack-index-' + rows[1].decode() + '.bitmap')).read_bytes()
    assert raw[7] & 16 and bool(raw[7] & 4) == (case != 'layer-cache-off')
    if raw[7] & 4:
        end = len(raw) - len(digest) // 2
        size = 4 * len(set(ids) - base)
        assert raw[end-size:end] == bytes(size)
    assert source.read_bytes() == saved
    git('multi-pack-index', 'verify')
    git('rev-list', '--test-bitmap', 'HEAD')
    git('rev-list', '--test-bitmap', 'HEAD^')
    git('fsck', '--full', '--strict')


def check_layer_preference(repo, tool, case):
    git = repo.setup
    seed(repo)
    git('repack', '-adn')
    directory = repo.root / '.git/objects/pack'
    base, = directory.glob('*.pack')
    write = ['multi-pack-index', 'write', '--incremental']
    if case == 'flat-stem-preference':
        code, out, err = repo.call(tool, ['multi-pack-index', 'write', '--preferred-pack=' + base.stem])
        assert not code and not out and b'unknown preferred pack' in err, err
        git('multi-pack-index', 'verify')
        return
    git(*write, '--bitmap')
    layers = directory / 'multi-pack-index.d'
    chain = layers / 'multi-pack-index-chain'
    prior = chain.read_bytes()
    stem = '.git/objects/pack/pack'
    if case == 'layer-empty-preference':
        empty = git('pack-objects', stem, data=b'').strip().decode()
        before = {p: p.read_bytes() for p in layers.iterdir()}
        code, out, err = repo.call(tool, [*write, '--preferred-pack=pack-' + empty + '.pack'])
        assert code == 255 and not out and b'no objects' in err, (code, err)
        assert before == {p: p.read_bytes() for p in layers.iterdir()}
        return
    git('commit', '--allow-empty', '-qm', 'next')
    commit = git('rev-parse', 'HEAD')
    digest = git('pack-objects', stem, data=commit).strip().decode()
    first = directory / f'pack-{digest}.pack'
    second = pack_alias(first)
    os.utime(first, (1700000000, 1700000000))
    os.utime(second, (1700001800, 1700001800))
    names = [p.with_suffix('.idx').name for p in (first, second)]
    args = [*write, '--stdin-packs']
    target = first.name
    if case == 'layer-bitmap-preference':
        args.append('--bitmap')
        target = names[1]
    elif case == 'layer-base-preference':
        target = base.name
    data = ('\n'.join(names) + '\n').encode()
    code, out, err = repo.call(tool, [*args, '--preferred-pack', target], data=data)
    assert not code and not out, err
    assert (b'unknown preferred pack' in err) == (target == base.name), err
    lines = chain.read_bytes().splitlines()
    assert len(lines) == 2 and lines[0] == prior.strip()
    raw = (layers / ('multi-pack-index-' + lines[1].decode() + '.midx')).read_bytes()
    start = int.from_bytes(raw[raw.index(b'OOFF')+4:][:8], 'big')
    expected = names[0] if target == first.name else names[1]
    assert int.from_bytes(raw[start:start+4], 'big') == sorted(names).index(expected)
    git('multi-pack-index', 'verify')
    if '--bitmap' in args:
        git('rev-list', '--test-bitmap', 'HEAD')
    git('fsck', '--full', '--strict')


def check_layer_snapshot(repo, tool, case):
    git = repo.setup
    seed(repo)
    git('repack', '-adn')
    write = ['multi-pack-index', 'write', '--incremental', '--bitmap']
    layers = repo.root / '.git/objects/pack/multi-pack-index.d'
    chain = layers / 'multi-pack-index-chain'
    first = case == 'layer-snapshot-first'
    detached = case == 'layer-snapshot-detached'
    if not first:
        git(*write)
    if detached:
        git('config', 'pack.writeBitmapLookupTable', 'true')
        repo.write('middle', b'middle')
        git('add', 'middle')
        git('commit', '-qm', 'middle')
        git('repack', '-dn')
        git(*write)
    before = {p: p.read_bytes() for p in layers.glob('*')}
    for i in range(3):
        git('commit', '--allow-empty', '-qm', str(i))
    git('repack', '-dn')
    args = [*write, '--refs-snapshot=snapshot']
    if case == 'layer-snapshot-errors':
        for data in (None, b'+bad\n'):
            if data:
                repo.write('snapshot', data)
            code, out, err = repo.call(tool, args)
            assert code == 128 and not out, (code, err)
            assert before == {p: p.read_bytes() for p in layers.iterdir()}
        candidate(repo, tool, *args, '--no-bitmap')
        git('multi-pack-index', 'verify')
        return
    empty = case == 'layer-snapshot-empty'
    snap = repo.write('snapshot', b'' if empty else b'+' + git('rev-parse', 'HEAD^'))
    if detached:
        base = before[chain].splitlines()[-1].decode()
        code, name, err = repo.call(tool, [*args, '--no-write-chain-file', '--base=' + base])
        assert not code and name and chain.read_bytes() == before[chain], err
        path = layers / ('multi-pack-index-' + name.strip().decode() + '.bitmap')
        stamp = (path.stat().st_ino, path.read_bytes())
    candidate(repo, tool, *args)
    lines = chain.read_bytes().splitlines()
    assert len(lines) == (1 if first else 2 + int(detached))
    if detached:
        assert lines[-1] == name.strip() and path.read_bytes() == stamp[1]
        # Git can republish identical bytes; the native writer adopts the sidecar.
        if tool != Path(repo.git).resolve():
            assert path.stat().st_ino == stamp[0]
    assert all(p.read_bytes() == data for p, data in before.items() if p != chain)
    git('multi-pack-index', 'verify')
    for depth in range(4):
        code, _, err = repo.call(repo.git, ['rev-list', '--test-bitmap', f'HEAD~{depth}'])
        expected = depth == 3 or (not empty and depth > 0)
        assert (code == 0) == expected, (depth, code, err)
    snap.write_bytes(b'+bad\n')
    prior = chain.read_bytes()
    candidate(repo, tool, *args)
    assert chain.read_bytes() == prior
    git('fsck', '--full', '--strict')


def check_snapshot_bitmap(repo, tool):
    seed(repo)
    repo.setup('commit', '--allow-empty', '-qm', 'second')
    repo.setup('repack', '-ad')
    directory = repo.root/'.git/objects/pack'
    pack, = directory.glob('*.pack')
    names = (pack.with_suffix('.idx').name+'\n').encode()
    args = ['multi-pack-index', 'write', '--bitmap', '--stdin-packs', '--preferred-pack='+pack.name,
            '--refs-snapshot=snapshot']
    snapshot = repo.write('snapshot', b'+'+repo.setup('rev-parse', 'HEAD^'))
    code, _, err = repo.call(tool, args, names)
    assert code == 0, err
    repo.setup('multi-pack-index', 'verify')
    repo.setup('rev-list', '--test-bitmap', 'HEAD^')
    assert repo.call(repo.git, ['rev-list', '--test-bitmap', 'HEAD'])[0] != 0
    # An up-to-date index and bitmap never read the snapshot again.
    snapshot.write_bytes(b'+bad\n')
    assert repo.call(tool, args, names)[0] == 0
    for path in directory.glob('*.bitmap'):
        path.unlink()
    before = {p: p.read_bytes() for p in directory.iterdir()}
    assert repo.call(tool, args, names)[0] != 0
    assert before == {p: p.read_bytes() for p in directory.iterdir()}


def check_loosen(repo, tool):
    seed(repo)
    ids = [repo.setup('hash-object', '-w', '--stdin', data=data) for data in (b'kept', b'old')]
    stem = '.git/objects/pack/pack'
    kept = repo.setup('pack-objects', stem, data=ids[0]).strip().decode()
    repo.write(f'{stem}-{kept}.keep', b'')
    repo.setup('pack-objects', stem, data=b''.join(ids))
    future = repo.setup('hash-object', '-w', '--stdin', data=b'future')
    digest = repo.setup('pack-objects', stem, data=future).strip().decode()
    stamp = int(time()) + 3600
    os.utime(repo.root/f'{stem}-{digest}.pack', (stamp, stamp))
    repo.setup('prune-packed')
    rescued = repo.root/'.git/objects'/future[:2].decode()/future[2:].strip().decode()
    assert not rescued.exists()
    paths = [repo.root/'.git/objects'/oid[:2].decode()/oid[2:].strip().decode() for oid in ids]
    args = ['pack-objects', '--all', '--reflog', '--indexed-objects', '--honor-pack-keep']
    candidate(repo, tool, *args, '--unpack-unreachable=now', 'expire')
    assert int(rescued.stat().st_mtime) == stamp and zlib.decompress(rescued.read_bytes()) == b'blob 6\0future'
    assert not any(p.exists() for p in paths)
    if repo.setup('rev-parse', '--show-ref-format').strip() == b'files':
        bad = repo.write('.git/refs/heads/bogus..name', repo.setup('rev-parse', 'HEAD'))
        before = {p: p.read_bytes() for p in (repo.root/'.git/objects/pack').iterdir()}
        for option in ('-adk', '-ad'):
            assert repo.call(tool, ['repack', option])[0] != 0
            assert before == {p: p.read_bytes() for p in (repo.root/'.git/objects/pack').iterdir()}
        assert repo.call(tool, [*args, '--unpack-unreachable', 'refuse'])[0] != 0
        assert not list(repo.root.glob('refuse-*')) and not any(p.exists() for p in paths)
        bad.unlink()
    candidate(repo, tool, *args, '--unpack-unreachable', 'all')
    assert not paths[0].exists() and paths[1].exists()
    assert zlib.decompress(paths[1].read_bytes()) == b'blob 3\0old'


def check_pack_loose(repo, tool):
    seed(repo)
    git = repo.setup
    git('repack', '-ad')
    pack, = (repo.root/'.git/objects/pack').glob('*.pack')
    marker = pack.with_suffix('.promisor')
    marker.touch()
    git('config', 'remote.origin.promisor', 'true')
    oid = git('hash-object', '-w', '--stdin', data=b'loose').strip()
    assert pack_members(repo, tool, '--pack-loose-unreachable') == [oid]
    candidate(repo, tool, 'pack-objects', '--pack-loose-unreachable', 'loose')
    index, = repo.root.glob('loose-*.idx')
    assert git('show-index', data=index.read_bytes()).split()[1] == oid
    assert marker.exists() and pack.exists()
    git('verify-pack', index.name)


def check_repack_unpacked(repo, tool):
    repo.setup('config', 'core.ignorecase', 'false')
    seed(repo)
    git = repo.setup
    git('repack', '-adn')
    git('commit-graph', 'write', '--reachable')
    stem = '.git/objects/pack/pack'

    def branch(name, pack, body):
        blob = git('hash-object', '-w', '--stdin', data=body).strip()
        tree = git('mktree', data=b'100644 blob ' + blob + b'\tleaf\n').strip()
        tip = git('commit-tree', tree.decode(), '-p', 'HEAD', '-m', name).strip()
        git('update-ref', f'refs/heads/{name}', tip.decode())
        git('pack-objects', stem, data=(tree if pack == 'tree' else tip) + b'\n')
        return blob, tree, tip

    skipped_blob, skipped_tree, _ = branch('packed-tip', 'commit', b'only below packed tip')
    live_blob, live_tree, live_tip = branch('loose-tip', 'tree', b'below a packed tree of a loose tip')
    orphan_parent = git('commit-tree', live_tree.decode(), '-p', 'HEAD', '-m', 'loose parent').strip()
    bridge = git('commit-tree', live_tree.decode(), '-p', orphan_parent.decode(), '-m', 'packed bridge').strip()
    git('pack-objects', stem, data=bridge + b'\n')
    git('update-ref', 'refs/heads/packed-bridge', bridge.decode())
    git('prune-packed')
    # Exercise a graph covering the old history and physical traversal for new tips.
    expected = objects(repo)
    candidate(repo, tool, 'repack', '-dn')
    packed = {line.split()[1] for idx in (repo.root/'.git/objects/pack').glob('*.idx')
              for line in git('show-index', data=idx.read_bytes()).splitlines()}
    assert {live_blob, live_tip, orphan_parent} <= packed and not ({skipped_blob, skipped_tree} & packed)
    assert objects(repo) == expected
    git('fsck', '--full')


def check_repack_walk(repo, tool):
    seed(repo)
    git = repo.setup
    old = git('hash-object', '-w', '--stdin', data=b'old').strip()
    tree = git('mktree', data=b'100644 blob ' + old + b'\ta\n').strip().decode()
    git('tag', '-a', '-m', 'tree', 'tree', tree)
    git('config', 'pack.usePathWalk', 'true')
    pack_members(repo, tool, '--all')
    expected = objects(repo)
    candidate(repo, tool, 'repack', '-adf', '--no-path-walk')
    candidate(repo, tool, 'repack', '-adfb', '--path-walk')
    assert objects(repo) == expected and git('cat-file', 'blob', old.decode()) == b'old'
    git('rev-list', '--test-bitmap', 'HEAD')
    git('fsck', '--full')


def check_pack_window(repo, tool):
    seed(repo)
    data = b''.join(hashlib.sha256(bytes([i])).digest() for i in range(64))
    for n in range(3):
        repo.write('a', data + bytes([n]))
        repo.setup('commit', '-qam', str(n))

    def pack(config, *args):
        code, out, err = repo.call(tool, ['-c', config, 'pack-objects', '--revs', '--stdout', *args], b'HEAD\n')
        assert code == 0, err
        return out

    assert pack('pack.windowMemory=1') == pack('pack.windowMemory=1m', '--window-memory=1')
    assert len(pack('pack.window=0')) > len(pack('pack.windowMemory=1'))
    assert pack('pack.compression=0') == pack('pack.compression=9', '--compression=0')
    code, out, _ = repo.call(tool, ['-c', 'pack.windowMemory=bad', 'pack-objects', '--all', '--stdout'])
    assert code == 128 and not out


def check_cruft_windows(repo, tool):
    # Use similar loose pairs in each class so no existing delta can be reused.
    git = repo.setup
    groups = {False: set(), True: set()}
    for i in range(2):
        live = hashlib.shake_256(b'live').digest(4096) + bytes([i])
        dead = hashlib.shake_256(b'unreachable').digest(4096) + bytes([i])
        repo.write(f'file{i}', live)
        groups[False].add(git('hash-object', '--stdin', data=live).strip())
        groups[True].add(git('hash-object', '-w', '--stdin', data=dead).strip())
    git('add', '.')
    git('commit', '-qm', 'seed')
    for default, window, override in [(0, 0, 2), (2, 3, 0), (0, 3, None), (2, 0, None)]:
        trial = repo.base / f'trial-{default}-{window}'
        shutil.copytree(repo.root, trial)
        args = ['-C', str(trial), '-c', f'pack.window={default}']
        if override is not None:
            args.extend(['-c', f'repack.cruftWindow={override}'])
        candidate(repo, tool, *args, 'repack', '-d', '--cruft', f'--window={window}')
        deltas = {}
        for idx in (trial / '.git/objects/pack').glob('*.idx'):
            cruft = idx.with_suffix('.mtimes').exists()
            rows = [line.split() for line in git('verify-pack', '-v', str(idx)).splitlines() if b' blob ' in line]
            assert {row[0] for row in rows} == groups[cruft], rows
            deltas[cruft] = any(len(row) == 7 for row in rows)
        assert deltas == {False: bool(window), True: bool(window if override is None else override)}, (args, deltas)
        git('-C', str(trial), 'fsck', '--full', '--strict')


def check_cruft_tuning(repo, tool):
    seed(repo)
    git = repo.setup
    oid = git('hash-object', '-w', '--stdin', data=b'unreachable').strip().decode()
    code, _, err = repo.call(tool, ['-c', 'repack.cruftWindow=bogus', 'repack', '-ad', '--cruft'])
    assert code and not list((repo.root/'.git/objects/pack').glob('*.pack')), (code, err)
    candidate(repo, tool, '-c', 'repack.cruftWindow=2', '-c', 'repack.cruftDepth=1',
              '-c', 'repack.cruftThreads=1', '-c', 'repack.cruftWindowMemory=8k', 'repack', '-d', '--cruft', '--window=3')
    ages, = (repo.root/'.git/objects/pack').glob('*.mtimes')
    assert oid.encode() in git('show-index', data=ages.with_suffix('.idx').read_bytes())
    git('fsck', '--full')


def check_stale_pack_bitmap(repo, tool):
    seed(repo)
    git = repo.setup
    git('repack', '-Ab')
    directory = repo.root/'.git/objects/pack'
    bitmap, = directory.glob('pack-*.bitmap')
    git('commit', '--allow-empty', '-qm', 'next')
    candidate(repo, tool, 'repack', '-bm')
    assert not bitmap.exists() and bitmap.with_suffix('.pack').exists()
    git('multi-pack-index', 'verify')
    git('rev-list', '--test-bitmap', 'HEAD')
    git('fsck', '--full')


def check_midx_retune(repo, tool):
    seed(repo)
    git = repo.setup
    git('repack', '-adm', '-b')
    directory = repo.root/'.git/objects/pack'
    bitmap, = directory.glob('multi-pack-index-*.bitmap')
    git('commit', '--allow-empty', '-qm', 'next')
    candidate(repo, tool, 'repack', '-Ad', '--write-midx')
    assert not bitmap.exists() and (directory/'multi-pack-index').exists()
    git('multi-pack-index', 'verify')
    git('fsck', '--full')


def check_bitmap_walk(repo, tool):
    seed(repo)
    repo.write('more', b'new')
    repo.setup('add', 'more')
    repo.setup('commit', '-qm', 'second')
    repo.setup('repack', '-adb')
    trace = repo.root/'trace'
    repo.env['GIT_TRACE2_EVENT'] = str(trace)
    flags = ['--path-walk', '--revs', '--use-bitmap-index']
    code, _, err = repo.call(tool, ['pack-objects', '--stdout', *flags], b'HEAD\n')
    assert code == 0, err
    assert any(e.get('key') == 'bitmap/hits' and int(e['value']) == 1
               for e in map(json.loads, trace.read_text().splitlines()))
    pack_members(repo, tool, *flags, data=b'HEAD\n')
    repo.setup('commit', '--allow-empty', '-qm', 'late')
    expected = repo.setup('rev-list', '--objects', '--no-object-names', 'HEAD^..HEAD').splitlines()
    for flag, mode in [('true', 'boundary'), ('false', 'classic')]:
        trace.unlink()
        code, out, err = repo.call(tool, ['-c', 'pack.useBitmapBoundaryTraversal='+flag, 'rev-list',
                                          '--objects', '--use-bitmap-index', 'HEAD^..HEAD'])
        assert code == 0 and out.splitlines() == expected, (code, out, err)
        assert any(e.get('label') == 'haves/'+mode and e['event'] == 'region_enter'
                   for e in map(json.loads, trace.read_text().splitlines()))


def check_pack_sources(repo, tool):
    seed(repo)
    repo.setup('commit', '--allow-empty', '-qm', 'reflog only')
    graft = repo.write('.git/info/grafts', repo.setup('rev-parse', 'HEAD'))
    pack_members(repo, tool, '--revs', '--keep-true-parents', data=b'HEAD\n')
    graft.unlink()
    repo.setup('reset', '--hard', 'HEAD^')
    repo.write('staged', b'staged')
    repo.setup('add', 'staged')
    pack_members(repo, tool, '--all', '--reflog', '--indexed-objects', '--keep-true-parents', '--non-empty')
    pack_members(repo, tool, '--indexed-objects')
    pack_members(repo, tool, '--reflog')
    for binary in (repo.git, tool):
        code, out, err = repo.call(binary, ['pack-objects', '--non-empty', 'empty'])
        assert not code and not out and not list(repo.root.glob('empty-*')), err

    ids = [repo.setup('hash-object', '-w', '--stdin', data=bytes([i])) for i in range(4)]
    stem = '.git/objects/pack/pack'
    a, b = [repo.setup('pack-objects', stem, data=data).strip().decode() for data in (b''.join(ids), ids[0])]
    repo.write(f'{stem}-{b}.keep', b'')
    pack_members(repo, tool, '--honor-pack-keep', data=b''.join(ids))
    lines = f'pack-{a}.pack\n^pack-{b}.pack\n'.encode()
    pack_members(repo, tool, '--stdin-packs', data=lines)
    pack_members(repo, tool, '--stdin-packs', '--unpacked', data=lines)
    repo.setup('init', '-q', '--bare', '--object-format='+repo.algo, '../alternate')
    for i in (1, 2):
        repo.setup('-C', '../alternate', 'hash-object', '-w', '--stdin', data=bytes([i]))
    repo.setup('-C', '../alternate', 'pack-objects', 'objects/pack/pack', data=ids[1])
    repo.setup('-C', '../alternate', 'prune-packed')
    repo.write('.git/objects/info/alternates', b'../../../alternate/objects\n')
    assert pack_members(repo, tool, '--local', '--honor-pack-keep', data=b''.join(ids)) == [ids[3].strip()]


def check_tree_checkout(repo, tool):
    seed(repo)
    for path in ('left/sub/file', 'right/sub/file', 'other/file'):
        repo.write(path, b'shared')
    repo.setup('add', '.')
    repo.setup('commit', '-qm', 'shared subtree')
    repo.setup('config', 'uploadpack.allowFilter', 'true')
    repo.setup('config', 'uploadpack.allowAnySHA1InWant', 'true')
    for i, binary in enumerate((repo.git, tool)):
        dest = f'../checkout-{i}'
        candidate(repo, binary, 'clone', '--no-local', '--filter=tree:0', '.', dest)
        root = repo.root/dest
        assert (root/'right/sub/file').read_bytes() == b'shared'
        assert len(list((root/'.git/objects/pack').glob('*.pack'))) <= 3
    repo.env['GIT_NO_LAZY_FETCH'] = '1'
    assert objects_at(repo, '../checkout-0') == objects_at(repo, '../checkout-1')
    assert not repo.setup('-C', '../checkout-1', 'status', '--porcelain')


def check_cruft_input(repo, tool):
    seed(repo)
    repo.setup('repack', '-ad')
    directory = repo.root/'.git/objects/pack'
    keep, = directory.glob('*.pack')
    blob = repo.setup('hash-object', '-w', '--stdin', data=b'old child').strip()
    tree = repo.setup('mktree', data=b'100644 blob '+blob+b'\tfile\n').strip()
    orphan = repo.setup('hash-object', '-w', '--stdin', data=b'old orphan').strip()
    for oid in (blob, orphan):
        name = oid.decode()
        os.utime(directory.parent/name[:2]/name[2:], (1200000000, 1200000000))
    discard = repo.setup('pack-objects', '.git/objects/pack/pack', data=tree+b'\n').strip()
    repo.setup('prune-packed')
    data = keep.name.encode()+b'\n-pack-'+discard+b'.pack\n'
    for expire in ('never', '@1500000000'):
        results = []
        for i, binary in enumerate((repo.git, tool)):
            prefix = f'cruft-{i}-{expire}'
            status, out, err = repo.call(binary, ['pack-objects', '--cruft', '--cruft-expiration='+expire, prefix], data)
            assert not status, err
            index = repo.root/(prefix+'-'+out.strip().decode()+'.idx')
            repo.setup('verify-pack', index.name)
            ids = [line.split()[1] for line in repo.setup('show-index', data=index.read_bytes()).splitlines()]
            ages = index.with_suffix('.mtimes').read_bytes()
            n = len(out.strip())//2
            assert hashlib.new(repo.algo, ages[:-n]).digest() == ages[-n:]
            assert ages[-2*n:-n].hex() == out.strip().decode()
            results.append((ids, ages[:-2*n]))
        assert results[0] == results[1], results
        assert set(ids) == ({tree, blob, orphan} if expire == 'never' else {tree, blob})
    (directory/('pack-'+discard.decode()+'.mtimes')).write_bytes(b'invalid')
    assert repo.call(tool, ['pack-objects', '--cruft', 'broken'], data)[0]
    assert not list(repo.root.glob('broken-*'))


def check_cruft_options(repo, tool):
    seed(repo)
    repo.setup('repack', '-ad')
    pack, = (repo.root/'.git/objects/pack').glob('*.pack')
    data = b'-'+pack.name.encode()+b'\n'
    pack.with_suffix('.keep').touch()
    for expire in ('never', '@1200000000'):
        for extra in ([], ['--honor-pack-keep'], ['--keep-pack='+pack.name]):
            args = ['pack-objects', '--stdout', '--cruft', '--cruft-expiration='+expire, *extra]
            expected = repo.setup(*args, data=data)
            code, actual, err = repo.call(tool, args, data)
            assert code == 0 and actual[8:12] == expected[8:12], (args, err)
    args = ['pack-objects', '--cruft', '--cruft-expiration=@1200000000']
    for text in (b'one', b'two'):
        oid = repo.setup('hash-object', '-w', '--stdin', data=text).strip().decode()
        os.utime(pack.parent.parent/oid[:2]/oid[2:], (1100000000, 1100000000))
        repo.setup('config', '--add', 'gc.recentObjectsHook', 'echo '+oid)
    for n, binary in enumerate((repo.git, tool)):
        candidate(repo, binary, *args, '--max-pack-size=1m', f'ages-{n}')
        side, = repo.root.glob(f'ages-{n}-*.mtimes')
        assert side.read_bytes()[12:-2*hashlib.new(repo.algo).digest_size] == (1200000000).to_bytes(4, 'big')*2
    for script in ('echo invalid', 'exit 1'):
        repo.setup('config', '--replace-all', 'gc.recentObjectsHook', script)
        assert repo.call(tool, [*args, 'bad-hook'])[0]
        assert not list(repo.root.glob('bad-hook-*'))


    repo.setup('config', '--unset-all', 'gc.recentObjectsHook')
    prefix = '.git/objects/pack/.tmp-123-pack'
    digest = repo.setup('pack-objects', prefix, data=oid.encode()+b'\n').strip().decode()
    fresh = f'.tmp-123-pack-{digest}.pack\n'.encode()
    code, body, err = repo.call(tool, ['pack-objects', '--cruft', '--stdout'], fresh)
    assert not code and int.from_bytes(body[8:12], 'big') == 1, err


def check_cruft_rescue(repo, tool):
    git = repo.setup
    seed(repo)
    root = repo.root / '.git/objects'
    child, direct = [git('hash-object', '-w', '--stdin', data=b).strip().decode() for b in (b'child', b'direct')]
    tree = git('mktree', data=f'100644 blob {child}\tchild\n'.encode()).strip().decode()
    for oid, age in ((child, 1400000000), (direct, 1400000001), (tree, 1400100000)):
        os.utime(root / oid[:2] / oid[2:], (age, age))
    git('repack', '--cruft', '-dn')
    git('config', 'gc.recentObjectsHook', 'echo ' + direct)
    for cutoff in (1400005000, 1400005000, 1400006000):
        candidate(repo, tool, 'repack', '--cruft', '-dn', f'--cruft-expiration=@{cutoff}')
        assert cruft_members(repo) == [sorted([(child, cutoff), (direct, cutoff), (tree, 1400100000)])]
    # Neither rescue should outlive its root at the next expiration.
    git('config', '--unset', 'gc.recentObjectsHook')
    candidate(repo, tool, 'repack', '--cruft', '-dn', '--cruft-expiration=@1400100001')
    assert not cruft_members(repo)
    assert objects(repo).isdisjoint({oid.encode() for oid in (child, direct, tree)})


def check_cruft_limit(repo, tool, case):
    git = repo.setup
    mode = case.removeprefix('cruft-limit-')
    root = repo.root / '.git/objects'
    packs = root / 'pack'
    unit = 1 << 20
    for name in ('left', 'right'):
        size = 64 if mode == 'only' else unit // 2
        repo.write(name, hashlib.shake_256(name.encode()).digest(size))
    git('add', '.')
    git('commit', '-qm', 'reachable')
    live = objects(repo)
    ages = {}
    for i in range(0 if mode == 'live' else 4):
        size = unit + 1 if mode == 'singleton' and i == 0 else 360000
        data = hashlib.shake_256(bytes([i])).digest(size)
        oid = git('hash-object', '-w', '--stdin', data=data).strip().decode()
        ages[oid] = age = 1400000000 + i * 10000
        os.utime(root / oid[:2] / oid[2:], (age, age))
    if mode in ('packed', 'expiry', 'combine', 'retained', 'midx', 'rewrite', 'closure'):
        git('repack', '--cruft', '-dn')
        assert cruft_members(repo) == [sorted(ages.items())]
    if mode == 'retained':
        table, = packs.glob('*.mtimes')
        retained = {p: (p.stat().st_ino, p.read_bytes()) for p in packs.glob(table.stem + '.*')}
    if mode in ('closure', 'tiny'):
        if mode == 'closure':
            old = min(ages, key=ages.get)
            oid = git('mktree', data=f'100644 blob {old}\told\n'.encode()).strip().decode()
        else:
            oid = git('hash-object', '-w', '--stdin', data=b'recent').strip().decode()
        ages[oid] = 1400100000
        os.utime(root / oid[:2] / oid[2:], (ages[oid], ages[oid]))
    args = ['repack', '--cruft', '-dn']
    primary = secondary = unit
    if mode.startswith('geometry-'):
        git('config', 'gc.pruneExpire', '2010-01-01T00:00:00Z')
        git('config', 'pack.writeBitmaps', 'true')
        if mode != 'geometry-only':
            git('config', 'pack.packSizeLimit', '2m' if mode == 'geometry-smaller' else '1m')
        if mode in ('geometry-smaller', 'geometry-only'):
            primary = 2 * unit
            git('config', 'gc.maxCruftSize', '1m')
        elif mode == 'geometry-larger':
            secondary = 2 * unit
            git('config', 'gc.maxCruftSize', '2m')
        if mode == 'geometry-direct':
            args.append('--write-midx')
        else:
            args = ['maintenance', 'run', '--task=geometric-repack']
    elif mode.startswith('gc-'):
        args = ['gc', '--no-detach']
        git('config', 'gc.pruneExpire', '2010-01-01T00:00:00Z')
        git('config', 'pack.packSizeLimit', '2m' if mode == 'gc-smaller' else '1m')
        if mode == 'gc-smaller':
            primary = 2 * unit
            git('config', 'gc.maxCruftSize', '1m')
        elif mode == 'gc-larger':
            secondary = 2 * unit
            git('config', 'gc.maxCruftSize', '2m')
        elif mode == 'gc-zero':
            git('config', 'gc.maxCruftSize', '2m')
            args.append('--max-cruft-size=0')
        elif mode == 'gc-maintenance':
            args = ['maintenance', 'run', '--task=gc']
    elif mode in ('config', 'config-override', 'config-zero'):
        git('config', 'pack.packSizeLimit', '1m')
        if mode == 'config-override':
            args.append('--max-pack-size=2m')
            primary = secondary = 2 * unit
        elif mode == 'config-zero':
            args.append('--max-pack-size=0')
    elif mode == 'smaller':
        args += ['--max-cruft-size=1m', '--max-pack-size=2m']
        primary = 2 * unit
    else:
        args.append('--max-pack-size=1m')
    if mode == 'larger':
        args.append('--max-cruft-size=2m')
        secondary = 2 * unit
    elif mode == 'zero':
        args.append('--max-cruft-size=0')
    elif mode == 'expiry':
        args.append('--cruft-expiration=@1400005000')
        ages = {oid: age for oid, age in ages.items() if age >= 1400005000}
    elif mode in ('closure', 'hook'):
        args.append('--cruft-expiration=@1400005000')
        oldest = min(ages, key=ages.get)
        if mode == 'hook':
            git('config', 'gc.recentObjectsHook', 'echo ' + oldest)
        ages[oldest] = 1400005000
    elif mode == 'tiny':
        args.append('--cruft-expiration=@1399999999')
    elif mode == 'retained':
        args.append('--combine-cruft-below-size=1m')
    elif mode == 'combine':
        args.append('--combine-cruft-below-size=2m')
    elif mode == 'midx':
        args.append('--write-midx')
    elif mode == 'rewrite':
        args += ['-F', '--window=0']
    for _ in range(2 if mode in ('packed', 'expiry', 'both') else 1):
        code, out, err = repo.call(tool, args)
        assert (code, out) == (0, b''), (case, code, out, err)
        groups = cruft_members(repo)
        assert sorted(row for group in groups for row in group) == sorted(ages.items()), (case, groups)
        if mode == 'retained':
            assert all((p.stat().st_ino, p.read_bytes()) == stamp for p, stamp in retained.items())
            assert len(groups) == 1
        elif secondary > unit or not ages:
            assert len(groups) == int(bool(ages))
        else:
            assert len(groups) > 1
        ordinary = []
        indexes = sorted(packs.glob('*.idx'))
        assert set(packs.glob('*.pack')) == {p.with_suffix('.pack') for p in indexes}
        for idx in indexes:
            cruft = idx.with_suffix('.mtimes').exists()
            size = idx.with_suffix('.pack').stat().st_size
            ids = [line.split()[1] for line in git('show-index', data=idx.read_bytes()).splitlines()]
            if mode != 'retained' or idx not in retained:
                assert size <= (secondary if cruft else primary) or (mode == 'singleton' and cruft and len(ids) == 1)
            if not cruft:
                git('verify-pack', str(idx))
                ordinary.append(ids)
        assert sorted(oid for group in ordinary for oid in group) == sorted(live)
        assert (len(ordinary) > 1) == (primary == unit and mode != 'only')
        assert objects(repo) == live | {oid.encode() for oid in ages}
        assert not any(p.name.startswith(('.', 'tmp')) or p.suffix in ('.keep', '.lock') for p in packs.iterdir())
        if mode == 'midx' or mode.startswith('geometry-'):
            git('multi-pack-index', 'verify')
        if mode.startswith('geometry-'):
            assert len(list(packs.glob('multi-pack-index-*.bitmap'))) == 1
            check_geometry_members(packs, live | {oid.encode() for oid in ages})
            git('rev-list', '--test-bitmap', 'HEAD')
            git('fsck', '--full', '--strict')


def check_cruft_split(repo, tool):
    ages = {}
    for i in range(3):
        body = hashlib.shake_256(bytes([i])).digest(400000)
        oid = repo.setup('hash-object', '-w', '--stdin', data=body).strip().decode()
        ages[oid] = 1200000000+i
        os.utime(repo.root/'.git/objects'/oid[:2]/oid[2:], (ages[oid], ages[oid]))
    candidate(repo, tool, 'pack-objects', '--cruft', '--max-pack-size=1m', 'split')
    indexes = list(repo.root.glob('split-*.idx'))
    assert len(indexes) > 1
    for index in indexes:
        repo.setup('verify-pack', index.name)
        assert index.with_suffix('.pack').stat().st_size <= 1 << 20
        ids = [line.split()[1].decode() for line in repo.setup('show-index', data=index.read_bytes()).splitlines()]
        data = index.with_suffix('.mtimes').read_bytes()
        digest = bytes.fromhex(index.stem.removeprefix('split-'))
        expected = b''.join(ages.pop(oid).to_bytes(4, 'big') for oid in ids)+digest
        assert data[12:] == expected+hashlib.new(repo.algo, data[:12]+expected).digest()
    assert not ages


def check_wire_filters(repo, tool):
    seed(repo)
    repo.write('sub/file', b'content')
    repo.write('pattern', b'/sub/\n')
    repo.setup('add', '.')
    repo.setup('commit', '-qm', 'subtree')
    repo.setup('config', 'uploadpack.allowFilter', 'true')
    repo.env['GIT_NO_LAZY_FETCH'] = '1'
    for i, spec in enumerate(('tree:0', 'tree:1', 'sparse:oid=HEAD:pattern', 'object:type=commit',
                              'combine:tree:1+blob:none')):
        members = []
        for j, binary in enumerate((repo.git, tool)):
            dest = f'../filtered-{i}-{j}'
            candidate(repo, binary, 'clone', '--no-local', '--no-checkout', '--filter='+spec, '.', dest)
            assert repo.setup('-C', dest, 'config', 'remote.origin.partialclonefilter').strip() == spec.encode()
            members.append(objects_at(repo, dest))
        assert members[0] == members[1], (spec, members)
    repo.setup('commit', '--allow-empty', '-qm', 'next')
    for j, binary in enumerate((repo.git, tool)):
        candidate(repo, binary, '-C', f'../filtered-0-{j}', 'fetch', 'origin')
    assert objects_at(repo, '../filtered-0-0') == objects_at(repo, '../filtered-0-1')
    for invalid in ('tree:x', 'object:type=bad', 'combine:tree:1+', 'sparse:oid=x\nwant bad'):
        status, _, _ = repo.call(tool, ['clone', '--no-local', '--filter='+invalid, '.', '../invalid'])
        assert status and not (repo.base/'invalid').exists(), invalid


def objects_at(repo, dest):
    return set(repo.setup('-C', dest, 'cat-file', '--batch-all-objects', '--batch-check=%(objectname)').splitlines())


def check_pack_filters(repo, tool):
    seed(repo)
    repo.write('left/shared', b'same')
    repo.write('right/shared', b'same')
    repo.write('deep/right/shared', b'same')
    repo.write('pattern', b'/right/\n')
    repo.setup('add', '.')
    repo.setup('commit', '-qm', 'shared trees')
    for spec in ('tree:0', 'tree:1', 'tree:2', 'object:type=tree', 'object:type=blob',
                 'sparse:oid=HEAD:pattern', 'combine:tree:2+blob:none'):
        pack_members(repo, tool, '--revs', '--filter='+spec, data=b'HEAD\n')
    pack_members(repo, tool, '--revs', '--filter=tree:0', data=repo.setup('rev-parse', 'HEAD^{tree}'))
    pack_members(repo, tool, '--all', '--filter=tree:2', '--filter=blob:limit=7')
    pack_members(repo, tool, '--revs', '--path-walk', '--filter=sparse:oid=HEAD:pattern', data=b'HEAD\n')
    pack_members(repo, tool, '--all', '--path-walk', '--use-bitmap-index')


def check_pack_lazy(repo, tool, filtered):
    git = repo.setup
    repo.write('small', b'abc')
    repo.write('large', b'z' * 6000)
    git('add', '.')
    git('commit', '-qm', 'sizes')
    git('config', 'uploadpack.allowFilter', 'true')
    git('config', 'uploadpack.allowAnySHA1InWant', 'true')
    expected = set(git('rev-parse', 'HEAD', 'HEAD^{tree}', 'HEAD:small').splitlines())
    if not filtered:
        expected.add(git('rev-parse', 'HEAD:large').strip())
    for path, setting in [('trusted', None), ('enabled', '0')]:
        git('clone', '-qn', '--filter=blob:none', repo.root.as_uri(), path)
        args = ['-C', path, 'pack-objects', '--revs', '--stdout', '--thin', '--delta-base-offset', '--quiet']
        if filtered:
            args.append('--filter=blob:limit=5120')
        packs = repo.root / path / '.git/objects/pack'
        before = set(packs.iterdir())
        for key, value, warning in [('GIT_NO_LAZY_FETCH', '1', b'lazy fetching disabled'),
                                    ('GIT_INTERNAL_LAZY_FETCH_DEPTH', '5', b'too many nested lazy fetches')]:
            repo.env[key] = value
            code, out, err = repo.call(tool, args, b'HEAD\n')
            del repo.env[key]
            assert code == 128 and not out and warning in err and set(packs.iterdir()) == before, err
        if setting:
            repo.env['GIT_NO_LAZY_FETCH'] = setting
        code, out, err = repo.call(tool, args, b'HEAD\n')
        repo.env.pop('GIT_NO_LAZY_FETCH', None)
        assert code == 0 and set(packs.iterdir()) != before, err
        pack = repo.write(path + '.pack', out)
        git('index-pack', pack.name)
        rows = git('show-index', data=pack.with_suffix('.idx').read_bytes())
        assert {line.split()[1] for line in rows.splitlines()} == expected


def check_pack_missing(repo, tool):
    missing = repo.setup('hash-object', '--stdin', data=b'absent').strip()
    tree = repo.setup('mktree', '--missing', data=b'100644 blob '+missing+b'\tfile\n')
    pack_members(repo, tool, '--revs', '--missing=allow-any', data=tree)
    pack_members(repo, tool, '--revs', '--missing=allow-any', '--filter=blob:limit=20', data=tree)
    for mode in ('print', 'error', 'allow-promisor'):
        for binary in (repo.git, tool):
            status, _, err = repo.call(binary, ['pack-objects', '--revs', '--stdout', '--missing='+mode], tree)
            assert status == 128 and b'not supported by fori' not in err, (mode, status, err)
    digest = repo.setup('pack-objects', '.git/objects/pack/pack', data=tree).strip().decode()
    repo.write(f'.git/objects/pack/pack-{digest}.promisor', b'')
    repo.setup('config', 'remote.origin.promisor', 'true')
    pack_members(repo, tool, '--revs', '--missing=allow-promisor', data=tree)
    assert not pack_members(repo, tool, '--revs', '--exclude-promisor-objects', data=tree)
    seed(repo)
    digest = repo.setup('pack-objects', '.git/objects/pack/pack', data=repo.setup('rev-parse', 'HEAD')).strip().decode()
    repo.write(f'.git/objects/pack/pack-{digest}.promisor', b'')
    repo.setup('commit', '--allow-empty', '-qm', 'local')
    # The same tree is linked from both a local and a promised commit.
    assert len(pack_members(repo, tool, '--revs', '--exclude-promisor-objects', data=b'HEAD\n')) == 3
    name = missing.decode()
    repo.write(f'.git/objects/{name[:2]}/{name[2:]}', b'corrupt')
    status, _, err = repo.call(tool, ['pack-objects', '--revs', '--stdout', '--missing=allow-promisor'], tree)
    assert status == 128 and b'not supported by fori' not in err, err


def check_read_reverse(repo, tool):
    seed(repo)
    git = repo.setup
    for i in range(2):
        repo.write('a', b'delta\n' * 900 + bytes([i]))
        git('commit', '-qam', str(i))
    git('-c', 'pack.writeReverseIndex=true', 'repack', '-ad')
    rev, = (repo.root/'.git/objects/pack').glob('*.rev')
    ids = git('rev-list', '--objects', '--no-object-names', '--all')
    commands = [(['cat-file', '--batch-check=%(objectsize:disk) %(deltabase)'], ids),
                (['for-each-ref', '--format=%(objectsize:disk)'], b''),
                (['rev-list', '--disk-usage', '--objects', '--all'], b'')]
    expected = [git(*args, data=data) for args, data in commands]
    damaged = b'BAD!' + rev.read_bytes()[4:]
    rev.chmod(0o600)
    rev.write_bytes(damaged)
    disabled = ['-c', 'pack.readReverseIndex=false']
    for (args, data), want in zip(commands, expected):
        assert repo.call(tool, disabled + args, data) == (0, want, b''), args
        code, out, err = repo.call(tool, args, data)
        assert code == 0 and out == want and b'unknown signature' in err, (args, code, out, err)
    code, _, err = repo.call(tool, disabled + ['fsck', '--full'])
    assert code == 1 and b'unknown signature' in err and rev.read_bytes() == damaged
    code, out, _ = repo.call(tool, ['-c', 'pack.readReverseIndex=bad', 'cat-file', '-p', 'HEAD'])
    assert code == 128 and not out


def check_optional_reverse(repo, tool):
    seed(repo)
    repo.setup('-c', 'pack.writeReverseIndex=false', 'repack', '-ad')
    pack, = (repo.root/'.git/objects/pack').glob('*.pack')
    rev = pack.with_suffix('.rev')
    assert not rev.exists()
    args = ['index-pack', '--verify', '--rev-index', str(pack)]
    candidate(repo, tool, *args)
    assert not rev.exists()
    rev.write_bytes(b'bad')
    code, _, err = repo.call(tool, args)
    assert code == 128 and rev.read_bytes() == b'bad', (code, err)


def check_fsck_reverse(repo, tool):
    seed(repo)
    git = repo.setup
    git('-c', 'pack.writeReverseIndex=true', 'repack', '-ad')
    rev, = (repo.root/'.git/objects/pack').glob('*.rev')
    original = rev.read_bytes()
    rev.chmod(0o600)
    for damaged, message in [(b'BAD!' + original[4:], b'unknown signature'),
                             (original[:-1] + bytes([original[-1] ^ 1]), b'invalid checksum')]:
        rev.write_bytes(damaged)
        code, out, err = repo.call(tool, ['fsck', '--full'])
        assert code == 1 and message in err, (code, out, err)
        assert not out and b'invalid sha1 pointer' not in err and b'missing' not in err, (out, err)
        assert rev.read_bytes() == damaged
    rev.write_bytes(original)
    candidate(repo, tool, 'fsck', '--full')


def check_graph_task_lock(repo, tool):
    seed(repo)
    git = repo.setup
    git('config', 'gc.reflogExpire', 'never')
    git('config', 'gc.reflogExpireUnreachable', 'never')
    dot = repo.root / '.git'
    info = dot / 'objects/info'
    graph = info / 'commit-graph'
    layers = info / 'commit-graphs'
    chain = layers / 'commit-graph-chain'
    task = ['maintenance', 'run', '--no-detach']
    gc = ['gc', '--no-detach']
    graph_task = [*task, '--task=commit-graph']

    def state():
        return git('show-ref'), git('reflog', 'show', '--all', '--format=%H:%gs'), objects(repo)

    def blocked(path, cases):
        before = state()
        path.write_bytes(b'foreign graph writer')
        original = path.lstat()
        for args, expected in cases:
            code, out, err = repo.call(tool, args)
            assert code == expected and not out, (args, code, out, err)
            if expected:
                assert os.fsencode(path.resolve()) in err, (args, err)
            assert os.path.samestat(original, path.lstat()) and path.read_bytes() == b'foreign graph writer'
            assert not (dot / 'gc.pid').exists() and not (dot / 'objects/maintenance.lock').exists()
            assert state() == before
        path.unlink()

    layers.mkdir()
    blocked(chain.with_suffix('.lock'), [(graph_task, 1), ([*task, '--task=pack-refs', '--task=commit-graph'], 1)])
    assert not chain.exists() and not graph.exists()
    candidate(repo, tool, *graph_task)
    assert chain.is_file()
    git('commit-graph', 'verify')
    # A blocked single-file write must not invalidate the previous chain.
    git('commit', '--allow-empty', '-qm', 'new tip')
    tip = bytes.fromhex(git('rev-parse', 'HEAD').decode())
    prior = chain.read_bytes()
    blocked(graph.with_suffix('.lock'), [(['-c', 'gc.writeCommitGraph=false', *gc], 0),
                                        (gc, 128), ([*task, '--task=gc'], 1)])
    assert not graph.exists() and chain.read_bytes() == prior
    git('commit-graph', 'verify')
    candidate(repo, tool, *gc)
    assert tip in graph.read_bytes() and not chain.exists()
    git('commit-graph', 'verify')
    git('fsck', '--full', '--strict')


def check_outer_lock(repo, tool):
    seed(repo)
    obj = repo.root / '.git/objects'
    outer = obj / 'maintenance.lock'
    inner = obj / 'pack/multi-pack-index.lock'
    inner.write_bytes(b'pack writer')
    hook = repo.write('.git/hooks/pre-auto-gc', b'#!/bin/sh\ntouch hook-ran\n')
    hook.chmod(0o755)
    cmd = ['maintenance', 'run', '--task=loose-objects', '--task=incremental-repack']
    force = ['-c', 'maintenance.loose-objects.auto=-1', '-c', 'maintenance.incremental-repack.auto=-1']

    def inventory():
        return {p: (p.lstat().st_ino, p.readlink() if p.is_symlink() else p.read_bytes())
                for p in obj.rglob('*') if p.is_symlink() or p.is_file()}

    # The pack writer can hold both locks. Looking at the inner one first
    # would turn a benign maintenance skip into an unrelated fatal error.
    for symbolic in (False, True):
        if symbolic:
            outer.symlink_to('absent-target')
        else:
            outer.write_bytes(b'active writer')
        before = inventory()
        for args, warn in [([*cmd, '--quiet'], False), ([*cmd, '--no-quiet'], True),
                           ([*cmd, '--detach', '--no-quiet'], True),
                           ([*force, *cmd, '--auto', '--no-quiet'], False)]:
            code, out, err = repo.call(tool, args)
            assert not code and not out, (args, code, out, err)
            if warn:
                assert b'skipping maintenance' in err and b'objects/maintenance' in err, err
            else:
                assert not err, (args, err)
            assert inventory() == before and not (repo.root / 'hook-ran').exists()
        # Query and argument validation do not depend on lock availability.
        candidate(repo, tool, *force, 'maintenance', 'is-needed', '--auto', '--task=loose-objects')
        code, _, err = repo.call(tool, [*cmd, '--task=loose-objects'])
        assert code == 129 and b'multiple times' in err, (code, err)
        assert inventory() == before
        outer.unlink()
    inner.unlink()
    candidate(repo, tool, *cmd)
    assert not outer.exists() and (obj / 'pack/multi-pack-index').is_file()
    repo.setup('multi-pack-index', 'verify')
    repo.setup('fsck', '--full', '--strict')


def check_gc_task_lock(repo, tool):
    seed(repo)
    git = repo.setup
    if git('rev-parse', '--show-ref-format').strip() == b'files':
        name, child = 'refs/heads/main.lock', ['reflog', 'expire', '--all']
    else:
        repo.env['GIT_TEST_REFTABLE_AUTOCOMPACTION'] = '0'
        git('branch', 'witness')
        del repo.env['GIT_TEST_REFTABLE_AUTOCOMPACTION']
        name, child = 'reftable/tables.list.lock', ['pack-refs', '--all', '--prune']
    before = git('show-ref'), objects(repo)
    lock = repo.write('.git/' + name, b'foreign')
    original = lock.stat()
    task = ['maintenance', 'run', '--task=gc', '--no-detach']
    for args, expected in [(child, 255), (task, 1)]:
        code, _, err = repo.call(tool, args)
        assert code == expected and b'error:' in err, (args, code, err)
        assert os.path.samestat(original, lock.lstat()) and lock.read_bytes() == b'foreign'
        assert (git('show-ref'), objects(repo)) == before
        assert not (repo.root / '.git/gc.pid').exists() and not (repo.root / '.git/objects/maintenance.lock').exists()
    lock.unlink()
    candidate(repo, tool, *task)
    assert (git('show-ref'), objects(repo)) == before
    git('fsck', '--full', '--strict')


def check_damage_status(repo, tool):
    seed(repo)
    git = repo.setup
    if git('rev-parse', '--show-ref-format').strip() == b'files':
        broken = repo.write('.git/refs/heads/broken', b'')
        code, _, err = repo.call(tool, ['fsck'])
        assert code == 10 and b'broken: invalid sha1 pointer' in err, (code, err)
        broken.unlink()
        for name, message in [('packed-refs.lock', b'pack-refs failed'),
                              ('refs/heads/main.lock', b'pack-refs completed; reflog expiry failed')]:
            lock = repo.write('.git/' + name, b'foreign')
            code, _, err = repo.call(tool, ['gc'])
            assert code == 128 and message in err and b'repack and prune not run' in err, (code, err)
            assert lock.read_bytes() == b'foreign' and not list((repo.root/'.git/objects/pack').glob('*.pack'))
            assert (repo.root/'.git/packed-refs').exists() == name.startswith('refs/')
            lock.unlink()
    oid = git('rev-parse', 'HEAD').strip().decode()
    path = repo.root/'.git/objects'/oid[:2]/oid[2:]
    path.chmod(0o600)
    path.write_bytes(path.read_bytes()[:4])
    code, _, err = repo.call(tool, ['fsck'])
    assert code == 128 and b'fatal:' in err, (code, err)


def check_fsck_type(repo, tool):
    git = repo.setup
    blob = bytes.fromhex(git('hash-object', '-w', '--stdin', data=b'blob\n').decode())
    tree = git('hash-object', '-t', 'tree', '-w', '--literally', '--stdin',
               data=b'40000 dir\0' + blob + b'100644 file\0' + blob)
    commit = git('commit-tree', tree.strip().decode(), data=b'mismatch\n')
    git('update-ref', 'refs/heads/main', commit.strip().decode())
    for binary in (repo.git, tool):
        code, out, err = repo.call(binary, ['fsck'])
        assert code == 3 and b'is a blob, not a tree' in err and b'dangling blob' not in out, (code, out, err)


def check_verify_objects(repo, tool):
    oid = repo.setup('hash-object', '-w', '--stdin', data=b'blob\n').strip().decode()
    path = repo.root/'.git/objects'/oid[:2]/oid[2:]
    bad = oid[:2] + 'f'*(len(oid)-2)
    path.rename(path.with_name(bad[2:]))
    tree = repo.setup('mktree', data=f'100644 blob {bad}\tx\n'.encode()).strip().decode()
    tip = repo.setup('commit-tree', tree, data=b'bad leaf').strip().decode()
    for name in (tip, bad):
        args = ['rev-list', '--verify-objects', name]
        expected = repo.call(repo.git, args)
        assert f'error: hash mismatch {bad}'.encode() in expected[2]
        assert repo.call(tool, args) == expected
    path.with_name(bad[2:]).rename(path)
    path.chmod(0o644)
    path.write_bytes(path.read_bytes()[:-6])
    code, out, err = repo.call(tool, ['rev-list', '--verify-objects', oid])
    assert code == 128 and not out and f'error: hash mismatch {oid}'.encode() in err, (code, out, err)


def check_loose_encoding(repo, tool):
    repo.write('small', b'bench-new-0\n')
    oid = repo.setup('hash-object', 'small').strip().decode()
    path = repo.root/'.git/objects'/oid[:2]/oid[2:]
    candidate(repo, tool, 'hash-object', '-w', 'small')
    single = path.read_bytes()
    path.unlink()
    candidate(repo, tool, 'add', 'small')
    assert path.read_bytes() == single
    for level in (1, 0, 9):
        for payload in (b'first\n', b'aaaaa', b'', bytes(range(80))):
            args = ['-c', f'core.looseCompression={level}', 'hash-object', '-w', '--stdin']
            data = bytes([level]) + payload
            oid = repo.setup(*args, data=data).strip().decode()
            path = repo.root/'.git/objects'/oid[:2]/oid[2:]
            expected = path.read_bytes()
            path.unlink()
            assert repo.call(tool, args, data=data)[:2] == (0, (oid+'\n').encode())
            assert repo.setup('cat-file', 'blob', oid) == data
            assert path.read_bytes()[:2] == expected[:2]


def check_stale_bitmap(repo, tool):
    seed(repo)
    repo.setup('repack', '-adn')
    repo.setup('commit', '--allow-empty', '-qm', 'next')
    repo.setup('repack', '-dn')
    repo.setup('multi-pack-index', 'write', '--bitmap')
    directory = repo.root/'.git/objects/pack'
    files = {p:p.read_bytes() for p in directory.glob('multi-pack-index*')}
    for path in files:
        path.unlink()
    repo.setup('repack', '-adn')
    for path, data in files.items():
        path.write_bytes(data)
    args = ['rev-list', '--count', '--objects', '--use-bitmap-index', 'HEAD']
    expected = repo.setup('rev-list', '--count', '--objects', 'HEAD')
    for binary in (repo.git, tool):
        status, out, err = repo.call(binary, args)
        assert not status and out == expected and err.count(b'could not open pack') == 2, (status, out, err)


def check_empty_midx(repo, tool):
    refs = repo.setup('rev-parse', '--show-ref-format').strip().decode()
    repo.setup('init', '-q', '--bare', '--object-format=' + repo.algo, '--ref-format=' + refs, '../empty.git')
    repo.setup('-C', '../empty.git', 'pack-objects', 'objects/pack/pack', data=b'')
    directory = repo.base / 'empty.git/objects/pack'
    before = set(directory.iterdir())
    for extra in [(), ('--bitmap',)]:
        for binary in (repo.git, tool):
            candidate(repo, binary, '-C', '../empty.git', 'multi-pack-index', 'write', *extra)
            assert set(directory.iterdir()) == before

    seed(repo)
    repo.setup('repack', '-adn')
    directory = repo.root / '.git/objects/pack'
    repo.env['GIT_TEST_MIDX_WRITE_REV'] = '1'
    reverse = []
    for binary in (repo.git, tool):
        candidate(repo, binary, 'multi-pack-index', 'write', '--bitmap')
        repo.setup('multi-pack-index', 'verify')
        rev, = directory.glob('multi-pack-index-*.rev')
        reverse.append((rev.name, rev.read_bytes()))
        repo.env['GIT_TEST_MIDX_READ_RIDX'] = '0'
        candidate(repo, tool, 'rev-list', '--test-bitmap', 'HEAD')
        rev.chmod(0o644)
        rev.write_bytes(reverse[-1][1][:-1])
        assert repo.call(tool, ['rev-list', '--test-bitmap', 'HEAD'])[0] != 0
        del repo.env['GIT_TEST_MIDX_READ_RIDX']
        candidate(repo, tool, 'rev-list', '--test-bitmap', 'HEAD')
        for path in directory.glob('multi-pack-index*'):
            path.unlink()
    assert reverse[0] == reverse[1]


def check_kept_overlap(repo, tool):
    seed(repo)
    directory = repo.root / '.git/objects/pack'
    a, b, c = [repo.setup('hash-object', '-w', '--stdin', data=x).strip() for x in (b'a', b'b', b'c')]
    files = []
    for i, rows in enumerate(([a], [a, b], [c])):
        stem = f'test-{i}'
        digest = repo.setup('pack-objects', '.git/objects/pack/' + stem, data=b'\n'.join(rows)+b'\n').strip().decode()
        files.append(directory / f'{stem}-{digest}.pack')
    # Only b and c are in the batch. Choosing the newest copy of a during
    # the rewrite would accidentally keep the second pack in use.
    repo.setup('multi-pack-index', 'write', '--preferred-pack=' + files[0].name)
    repo.setup('prune-packed')
    keep = files[0].with_suffix('.keep')
    keep.write_bytes(b'foreign\n')
    for i, path in enumerate(files):
        os.utime(path, (1000000000+i, 1000000000+i))
    before = objects(repo)
    for action in ('repack', 'expire'):
        candidate(repo, tool, 'multi-pack-index', action)
        repo.setup('multi-pack-index', 'verify')
        repo.setup('fsck', '--full')
        assert objects(repo) == before
        assert keep.read_bytes() == b'foreign\n'
        assert [f.exists() for f in files] == [True, action == 'repack', action == 'repack']
    # A newly added pack wins over an older index even if its mtime ties
    # and its filename sorts last. The foreign keep still prevents expiry.
    for pack in directory.glob('*.pack'):
        os.utime(pack, (1000000000, 1000000000))
    digest = repo.setup('pack-objects', '.git/objects/pack/z', data=b'\n'.join([a, b, c])+b'\n').strip().decode()
    combined = directory / f'z-{digest}.pack'
    os.utime(combined, (1000000000, 1000000000))
    candidate(repo, tool, 'multi-pack-index', 'write')
    candidate(repo, tool, 'multi-pack-index', 'expire')
    assert set(directory.glob('*.pack')) == {files[0], combined}
    assert objects(repo) == before and keep.read_bytes() == b'foreign\n'
    repo.setup('multi-pack-index', 'verify')
    repo.setup('fsck', '--full')


def check_batches(repo, tool):
    seed(repo)
    directory = repo.root / '.git/objects/pack'
    ids = []
    for i in range(5):
        oid = repo.setup('hash-object', '-w', '--stdin', data=f'candidate-{i}'.encode()).strip()
        ids.append(oid)
        # One pack is only partly referenced. A full-size estimate would
        # select the wrong batch; a foreign keep must always survive.
        rows = [oid, ids[0]] if i == 2 else [oid]
        checksum = repo.setup('pack-objects', '.git/objects/pack/pack', data=b'\n'.join(rows)+b'\n').strip().decode()
        pack = directory / f'pack-{checksum}.pack'
        os.utime(pack, (1600000000+i, 1600000000+i))
        if i == 1:
            keep = pack.with_suffix('.keep')
            keep.write_bytes(b'foreign\n')
    before = objects(repo)
    saved = repo.base / 'saved'
    shutil.copytree(repo.root, saved)
    task = ['maintenance', 'run', '--task=incremental-repack', '--no-detach']
    cases = [[['multi-pack-index', 'write'], ['multi-pack-index', 'repack', '--batch-size='+size]]
             for size in ('1', '100', '160', '1k', '0')]
    cases.append([['-c', 'maintenance.incremental-repack.auto=2', *task, '--auto'], task])
    for commands in cases:
        for binary in (repo.git, tool):
            shutil.rmtree(repo.root)
            shutil.copytree(saved, repo.root)
            snapshots = []
            for args in commands:
                candidate(repo, binary, *args)
                repo.setup('multi-pack-index', 'verify')
                assert keep.read_bytes() == b'foreign\n'
                assert objects(repo) == before
                groups = []
                for idx in directory.glob('*.idx'):
                    rows = repo.setup('show-index', data=idx.read_bytes()).splitlines()
                    groups.append([row.split()[1] for row in rows])
                snapshots.append(sorted(groups))
            repo.setup('fsck', '--full')
            if binary == repo.git:
                expected = snapshots
            else:
                assert snapshots == expected, (commands, snapshots, expected)


def check_bases(repo, tool):
    seed(repo)
    directory = repo.root / '.git/objects/pack'
    repo.setup('repack', '-adn')
    for i in range(2):
        repo.write('a', f'commit {i}\n'.encode() + bytes(range(256)) * i)
        repo.setup('commit', '-qam', f'commit {i}')
        repo.setup('repack', '-dn')
    sizes = sorted(p.stat().st_size for p in directory.glob('*.pack'))
    assert len(sizes) == 3 and sizes[-1] > sizes[-2]
    before = objects(repo)
    saved = repo.base / 'saved'
    shutil.copytree(repo.root, saved)
    for threshold, extra in [(0, ['--keep-largest-pack']), (sizes[-1], []), (1, []),
                             (1, ['--no-keep-largest-pack']), (1, ['--auto'])]:
        for binary in (repo.git, tool):
            shutil.rmtree(repo.root)
            shutil.copytree(saved, repo.root)
            candidate(repo, binary, '-c', 'gc.auto=1', '-c', 'gc.autoPackLimit=2',
                      '-c', f'gc.bigPackThreshold={threshold}', 'gc', '--no-detach', *extra)
            assert objects(repo) == before
            assert not list(directory.glob('*.keep'))
            repo.setup('fsck', '--full')
            groups = sorted([row.split()[1] for row in repo.setup('show-index', data=idx.read_bytes()).splitlines()]
                            for idx in directory.glob('*.idx'))
            if binary == repo.git:
                expected = groups
            else:
                assert groups == expected, (threshold, extra, groups, expected)


def check_server_order(repo, tool):
    seed(repo)
    directory = repo.root / '.git/objects/pack'
    listing = directory.parent / 'info/packs'
    for n in range(2):
        repo.setup('commit', '--allow-empty', '-qm', str(n))
        repo.setup('repack', '-dn')
    prior = [p.with_suffix('.pack').name for p in directory.glob('*.idx')][::-1]
    assert len(prior) == 2
    listing.write_text(''.join(f'P {name}\n' for name in prior) + '\n')
    repo.setup('commit', '--allow-empty', '-qm', 'third')
    candidate(repo, tool, 'repack')
    added, = {p.name for p in directory.glob('*.pack')} - set(prior)
    expected = ''.join(f'P {name}\n' for name in [*prior, added]) + '\n'
    assert listing.read_text() == expected
    candidate(repo, tool, 'update-server-info')
    assert listing.read_text() == expected
    repo.setup('fsck', '--full')


def check_offsets(repo, tool):
    seed(repo)
    for n, limit in enumerate(('0x0', '014', '12', '0x40', '2147483647')):
        option = '--index-version=2,' + limit
        prefix = 'offset-' + str(n)
        candidate(repo, tool, 'pack-objects', '--all', option, prefix)
        pack = next(repo.root.glob(prefix + '-*.pack'))
        index = pack.with_suffix('.idx')
        output = prefix + '.idx'
        repo.setup('index-pack', option, '-o', output, pack.name)
        assert index.read_bytes() == (repo.root / output).read_bytes()
        if limit != '0x0':  # Git's own reader requires at least one inline row.
            repo.setup('verify-pack', index.name)


def check_named_bases(repo, tool):
    seed(repo)
    directory = repo.root / '.git/objects/pack'
    packs = set()
    names = []
    for i in range(4):
        if i:
            repo.write('a', f'new version {i}\n'.encode())
            repo.setup('commit', '-qam', f'commit {i}')
        repo.setup('tag', f't{i}')
        repo.setup('repack', '-dn')
        current = set(directory.glob('*.pack'))
        new, = current - packs
        names.append(new)
        packs = current
    before = objects(repo)
    saved = repo.base / 'saved'
    shutil.copytree(repo.root, saved)
    for action in [('-ad',), ('--cruft', '-d')]:
        for binary in (repo.git, tool):
            shutil.rmtree(repo.root)
            shutil.copytree(saved, repo.root)
            kept = [names[0], names[-1]]
            inodes = [p.stat().st_ino for p in kept]
            candidate(repo, binary, 'repack', *action, '--keep-pack', kept[0].name, '--keep-pack='+kept[1].name)
            assert [p.stat().st_ino for p in kept] == inodes
            assert not list(directory.glob('*.keep'))
            assert len(list(directory.glob('*.pack'))) == 3
            assert objects(repo) == before
            repo.setup('fsck', '--full')
    for marker in (True, False):
        shutil.rmtree(repo.root)
        shutil.copytree(saved, repo.root)
        oid = repo.setup('rev-parse', 't1')
        digest = repo.setup('pack-objects', '.git/objects/pack/.tmp-31415', data=oid).strip().decode()
        pair = directory / f'.tmp-31415-{digest}.pack'
        if marker:
            pair.with_suffix('.keep').touch()
        protected = {p: p.stat().st_ino for p in directory.glob('.tmp-31415-*')}
        args = [] if marker else ['--keep-pack=' + pair.name]
        candidate(repo, tool, 'repack', '-adn', *args)
        assert all(p.stat().st_ino == inode for p, inode in protected.items())
        for p in protected:
            p.unlink()
        assert objects(repo) == before
        repo.setup('fsck', '--full')
    shutil.rmtree(repo.root)
    shutil.copytree(saved, repo.root)
    names[1].unlink()
    snapshot = {p.name: p.read_bytes() for p in directory.iterdir()}
    for binary in (repo.git, tool):
        code, out, err = repo.call(binary, ['repack', '--cruft', '-d'])
        assert (code, out, err) == (128, b'', b'fatal: bad object refs/tags/t1\n'), (binary, code, out, err)
        assert {p.name: p.read_bytes() for p in directory.iterdir()} == snapshot


def check_packs(repo, tool, case):
    seed(repo)
    repo.setup('repack', '-adn')
    repo.write('a', b'second\n')
    repo.setup('commit', '-qam', 'second')
    repo.setup('repack', '-dn')
    packdir = repo.root / '.git/objects/pack'
    before = objects(repo)
    assert len(list(packdir.glob('*.pack'))) == 2
    if case == 'geometry':
        candidate(repo, tool, 'repack', '--geometric=2', '-dn')
    elif case == 'indexed-repack':
        repo.setup('multi-pack-index', 'write', '--bitmap')
        assert list(packdir.glob('multi-pack-index-*.bitmap'))
        candidate(repo, tool, 'repack', '-adkn')
        assert not list(packdir.glob('multi-pack-index*'))
        repo.setup('multi-pack-index', 'write', '--bitmap')
        snapshot = {p.name: p.read_bytes() for p in packdir.glob('multi-pack-index*')}
        candidate(repo, tool, 'repack', '-adkn')
        assert snapshot == {p.name: p.read_bytes() for p in packdir.glob('multi-pack-index*')}
        repo.setup('multi-pack-index', 'verify')
    elif case == 'index':
        candidate(repo, tool, 'repack', '-adn', '--write-midx')
        repo.setup('multi-pack-index', 'verify')
    else:
        repo.setup('multi-pack-index', 'write')
        candidate(repo, tool, 'multi-pack-index', 'repack')
        repo.setup('multi-pack-index', 'verify')
        assert objects(repo) == before
        candidate(repo, tool, 'multi-pack-index', 'expire')
        repo.setup('multi-pack-index', 'verify')
    assert len(list(packdir.glob('*.pack'))) == 1
    assert not list(packdir.glob('*.keep'))
    if case == 'expire':
        original, = packdir.glob('*.pack')
        # Identical checksums, but only one name is referenced by the MIDX.
        for prefix in ('pack-all-', 'pack-outside-'):
            alias = packdir / original.name.replace('pack-', prefix, 1)
            for ext in ('.idx', '.pack'):
                shutil.copyfile(original.with_suffix(ext), alias.with_suffix(ext))
            if prefix == 'pack-all-':
                repo.setup('multi-pack-index', 'write', '--preferred-pack='+original.name)
        candidate(repo, tool, 'multi-pack-index', 'expire')
        assert set(packdir.glob('*.pack')) == {original, alias}
        repo.setup('multi-pack-index', 'verify')
    repo.setup('fsck', '--full')
    assert objects(repo) == before


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--upstream', required=True, type=Path)
    parser.add_argument('--fori', required=True, type=Path)
    cases = ['pack', 'multi', 'combined', 'geometry', 'index', 'expire', 'cruft', 'auto-retention', 'detach', 'loose', 'strategy', 'source-pin', 'operation-ages', 'batches', 'cruft-expiry', 'retention', 'empty-midx', 'indexed-repack', 'filter-preflight', 'bases', 'named-bases', 'kept-overlap', 'gc-trace', 'sparse-roots', 'foreign-publication', 'borrowed-layers', 'bitmap-batches', 'bitmap-preferred', 'bitmap-hashes', 'offset-tables', 'crc-retirement', 'graph-links', 'server-order']
    cases.extend(['cruft-geometry', 'local-cruft', 'precious', 'filter-options', 'schedules', 'auto-temp', 'local-tag',
                  'live-flat',
                  'live-first',
                  'live-append',
                  'live-outside',
                  'live-detached',
                  'live-tag',
                  'layer-sample-single',
                  'layer-sample-append',
                  'layer-sample-lookup',
                  'layer-sample-first',
                  'layer-sample-compact',
                  'layer-sample-snapshot',
                  'layer-sample-guards',
                  'layer-inline-append',
                  'layer-inline-compact',
                  'layer-inline-cache',
                  'layer-inline-groups',
                  'layer-inline-errors',
                  'layer-dates-inline',
                  'layer-dates-first',
                  'layer-dates-append',
                  'layer-dates-snapshot',
                  'layer-dates-skew',
                  'layer-dates-merge',
                  'layer-dates-outside',
                  'layer-dates-window',
                  'layer-dates-permutation',
                  'layer-xor-append',
                  'layer-xor-fresh',
                  'layer-xor-limit',
                  'layer-xor-outside',
                  'detached-bitmap-fresh',
                  'detached-bitmap-adopt',
                  'detached-bitmap-lookup',
                  'detached-bitmap-groups',
                  'detached-bitmap-compact',
                  'detached-bitmap-compact-cache',
                  'detached-bitmap-wide',
                  'layer-reverse',
                  'layer-reverse-adopt',
                  'layer-external-append',
                  'layer-external-convert',
                  'layer-external-repack',
                  'layer-external-deep',
                  'layer-external-detached',
                  'layer-external-prefix',
                  'layer-external-compact',
                  'layer-external-compact-flat',
                  'layer-external-compact-prefix',
                  'layer-external-compact-detached',
                  'layer-cache',
                  'layer-cache-off',
                  'layer-cache-snapshot',
                  'flat-stem-preference',
                  'layer-snapshot-detached',
                  'layer-preference',
                  'layer-bitmap-preference',
                  'layer-base-preference',
                  'layer-empty-preference',
                  'layer-snapshot-first',
                  'layer-snapshot-append',
                  'layer-snapshot-empty',
                  'layer-snapshot-errors',
                  'snapshot-bitmap',
                  'loosen',
                  'bitmap-walk',
                  'repack-walk', 'repack-unpacked',
                  'pack-loose',
                  'combine-cruft',
                  'combine-expiration',
                  'combine-retained',
                  'cruft-rewrite',
                  'cruft-windows',
                  'cruft-tuning',
                  'pack-window',
                  'midx-retune',
                  'stale-pack-bitmap',
                  'index-promisor',
                  'index-local-links',
                  'index-duplicate-loose',
                  'index-duplicate-merge',
                  'index-duplicate-empty',
                  'index-duplicate-external',
                  'index-midx-flat',
                  'index-midx-tag',
                  'index-midx-retry',
                  'index-midx-unindexed',
                  'index-midx-disabled',
                  'index-midx-blob',
                  'index-midx-marked',
                  'index-midx-tree',
                  'index-midx-tree-split',
                  'index-midx-stop',
                  'index-midx-stop-split',
                  'index-midx-late-split',
                  'index-midx-early-split',
                  'index-midx-loose-leaf',
                  'index-midx-prefer-ordinary',
                  'index-midx-prefer-marked',
                  'index-midx-nested-split',
                  'index-midx-nested-stop',
                  'index-midx-cut',
                  'index-midx-external',
                  'index-duplicate-packed',
                  'index-duplicate-marked',
                  'index-duplicate-fresh',
                  'index-duplicate-tip',
                  'index-partial-links',
                  'index-promisor-boundary',
                  'pack-best-effort',
                  'index-promisor-owner',
                  'pack-borrowed-marked',
                  'pack-borrowed-plain',
                  'pack-borrowed-loose-hit',
                  'pack-borrowed-loose-tree',
                  'pack-borrowed-loose-near',
                  'pack-borrowed-loose-same',
                  'pack-borrowed-local-hit',
                  'pack-borrowed-local-marked',
                  'pack-borrowed-local-tree',
                  'pack-borrowed-near-hit',
                  'pack-borrowed-near-marked',
                  'pack-borrowed-near-tree',
                  'pack-borrowed-near-midx',
                  'pack-borrowed-midx',
                  'pack-borrowed-chain',
                  'pack-borrowed-disabled',
                  'pack-borrowed-partial',
                  'pack-borrowed-nested',
                  'pack-borrowed-interleaved',
                  'pack-borrowed-lookup',
                  'pack-borrowed-lookup-plain',
                  'pack-peel-commit',
                  'pack-peel-commit-plain',
                  'pack-peel-blob',
                  'pack-peel-blob-plain',
                  'pack-peel-tree',
                  'pack-peel-tree-plain',
                  'pack-peel-descendant',
                  'pack-peel-descendant-plain',
                  'pack-peel-revisit',
                  'pack-peel-revisit-plain',
                  'pack-peel-pending',
                  'pack-peel-pending-plain',
                  'pack-peel-split',
                  'pack-peel-split-plain',
                  'pack-peel-together',
                  'pack-peel-together-plain',
                  'pack-peel-alternate',
                  'pack-peel-alternate-plain',
                  'pack-peel-flat',
                  'pack-peel-flat-plain',
                  'pack-peel-chain',
                  'pack-peel-chain-plain',
                  'pack-peel-partial',
                  'pack-peel-partial-plain',
                  'pack-peel-disabled',
                  'pack-peel-disabled-plain',
                  'pack-peel-named',
                  'pack-peel-named-plain',
                  'pack-mru-marked',
                  'pack-mru-plain',
                  'pack-mru-commit',
                  'pack-mru-commit-plain',
                  'pack-mru-tag',
                  'pack-mru-tag-plain',
                  'pack-mru-subtree',
                  'pack-mru-subtree-plain',
                  'pack-mru-last',
                  'pack-mru-repeat',
                  'pack-mru-pending',
                  'pack-mru-unrelated',
                  'pack-mru-flat',
                  'pack-mru-chain',
                  'pack-mru-disabled',
                  'pack-mru-partial',
                  'pack-mru-covered',
                  'pack-mru-lookup',
                  'pack-mru-lookup-plain',
                  'pack-mru-named',
                  'pack-mru-named-plain',
                  'pack-promisor-order',
                  'pack-promisor-midx',
                  'pack-promisor-chain',
                  'compact-flat-plain',
                  'compact-flat-middle',
                  'compact-flat-prefix',
                  'compact-flat-preferred',
                  'compact-flat-isolated',
                  'compact-flat-incomplete',
                  'layer-incomplete-first',
                  'layer-incomplete-append',
                  'layer-incomplete-detached',
                  'compact-middle-plain',
                  'compact-middle-none',
                  'compact-middle-alias',
                  'compact-middle-bitmap',
                  'compact-middle-adopt',
                  'compact-middle-indexed',
                  'compact-middle-sidecars',
                  'compact-base-tip',
                  'compact-base-none',
                  'compact-base-cache',
                  'compact-base-detached',
                  'compact-base-adopt',
                  'compact-base-incomplete',
                  'compact-shorter',
                  'compact-preferred',
                  'compact-plain',
                  'compact-bitmap',
                  'compact-root',
                  'compact-detached',
                  'compact-errors',
                  'geo-flat-keep',
                  'geo-flat-bitmap-keep',
                  'geo-tip-plain',
                  'geo-tip-keep',
                  'geo-base-alias',
                  'geo-base-reverse',
                  'geo-base-keep',
                  'midx-alias-full',
                  'midx-alias-batch',
                  'midx-alias-late',
                  'midx-alias-include',
                  'midx-alias-update',
                  'midx-alias-retire',
                  'midx-alias-indexed',
                  'pack-promisor-alias',
                  'pack-promisor-alternate',
                  'pack-promisor-boundaries',
                  'index-promisor-tag',
                  'index-tag-return-type',
                  'index-tag-return-tree-type',
                  'index-tag-return-conflict',
                  'index-tag-return-selected',
                  'index-crossing-parent-type',
                  'index-crossing-parent-type-fresh',
                  'index-crossing-parent-type-only',
                  'index-crossing-fresh-leaf',
                  'index-crossing-fresh-refresh',
                  'index-crossing-fresh-root',
                  'index-crossing-fresh-parent',
                  'index-crossing-fresh-both',
                  'index-crossing-fresh-deep',
                  'index-fresh-blob-ref',
                  'index-fresh-blob-ofs',
                  'index-fresh-blob-forward',
                  'index-fresh-commit-ref',
                  'index-fresh-commit-ofs',
                  'index-fresh-commit-forward',
                  'index-crossing-older',
                  'index-crossing-newer',
                  'index-crossing-stop',
                  'index-crossing-packed',
                  'index-crossing-marked',
                  'index-crossing-split',
                  'index-crossing-tree',
                  'index-crossing-roots',
                  'index-crossing-combined',
                  'index-crossing-deep',
                  'index-crossing-blob-flat',
                  'index-crossing-blob-packed',
                  'index-crossing-blob-marked',
                  'index-crossing-blob-tag',
                  'index-crossing-blob-nested',
                  'index-crossing-blob-shared',
                  'index-crossing-blob-boundary',
                  'index-outside-strict',
                  'index-outside-type',
                  'index-outside-unreadable',
                  'index-outside-tree',
                  'index-outside-chain',
                  'index-outside-tag',
                  'index-outside-tag-parent',
                  'index-outside-tag-missing',
                  'index-outside-tag-both',
                  'index-outside-shared',
                  'index-outside-shared-missing',
                  'index-outside-packed',
                  'index-outside-marked',
                  'index-outside-root',
                  'index-outside-first',
                  'index-outside-late',
                  'index-outside-blob',
                  'index-outside-repeat',
                  'index-outside-parent',
                  'index-outside-several',
                  'index-cut-missing',
                  'index-cut-present',
                  'index-cut-near',
                  'index-cut-several',
                  'index-cut-tip',
                  'index-cut-internal',
                  'index-cut-override',
                  'index-cut-ignore',
                  'index-cut-invalid',
                  'index-collision-internal',
                  'index-collision-external',
                  'index-collision-keep',
                  'index-collision-stored',
                  'index-collision-dense',
                  'index-collision-external-dense',
                  'index-collision-tree',
                  'index-collision-tree-keep',
                  'index-collision-tree-stored',
                  'index-collision-tree-dense',
                  'index-collision-midx',
                  'index-collision-tree-midx',
                  'index-collision-pending-keep',
                  'index-collision-tree-pending',
                  'index-zero-blocked',
                  'index-zero-both',
                  'index-zero-loose',
                  'index-zero-tag',
                  'index-zero-filtered',
                  'index-zero-leaf',
                  'index-zero-fresh',
                  'index-zero-local-tree',
                  'index-zero-subtree',
                  'index-zero-order',
                  'index-zero-packed',
                  'index-zero-marked',
                  'index-zero-second',
                  'index-zero-ordinary',
                  'index-zero-kept',
                  'index-zero-prior',
                  'index-delta-tree-first',
                  'index-delta-tree-last',
                  'index-delta-ref',
                  'index-delta-ofs',
                  'index-delta-parent',
                  'index-delta-default',
                  'index-delta-families',
                  'index-delta-mixed',
                  'index-delta-depth',
                  'index-delta-depth-ofs',
                  'index-delta-forward',
                  'index-delta-empty',
                  'index-mixed-tree',
                  'index-mixed-forward',
                  'index-mixed-merge',
                  'index-mixed-packed',
                  'index-mixed-marked',
                  'index-mixed-parent',
                  'index-mixed-parents-only',
                  'index-mixed-first',
                  'index-mixed-several',
                  'index-mixed-repeat',
                  'index-mixed-grow',
                  'index-mixed-large',
                  'pack-empty-marked',
                  'pack-empty-midx',
                  'pack-empty-boundary',
                  'index-empty-external',
                  'index-empty-split',
                  'index-empty-tip',
                  'index-empty-packed',
                  'index-empty-marked',
                  'index-empty-singleton',
                  'index-empty-midx',
                  'index-empty-tag',
                  'index-empty-tag-external',
                  'index-empty-dir',
                  'index-empty-dir-external',
                  'index-empty-dir-tip',
                  'index-empty-dir-fresh',
                  'index-empty-dir-shared',
                  'index-empty-alternate',
                  'index-empty-unreferenced',
                  'index-empty-unreferenced-commit',
                  'index-virtual-root',
                  'index-virtual-chain',
                  'index-virtual-absent',
                  'index-virtual-tag',
                  'index-tag-return-empty',
                  'index-tag-return-blob',
                  'index-tag-return-fresh-blob',
                  'index-tag-return-fresh-commit',
                  'index-tag-return-fresh-tree',
                  'index-tag-return-fresh-shared',
                  'index-tag-return-fresh-deep',
                  'index-tag-return-commit',
                  'index-tag-return-tree',
                  'index-tag-return-nested',
                  'index-tag-return-shared',
                  'index-tag-return-direct',
                  'index-tag-return-deep',
                  'index-tag-return-packed',
                  'index-tag-return-marked',
                  'index-tag-validation',
                  'index-tag-blob',
                  'index-tag-chain',
                  'index-tag-commit',
                  'index-tag-tree',
                  'index-tag-shared',
                  'index-tag-external',
                  'index-tag-fresh',
                  'index-tag-packed',
                  'index-tag-marked',
                  'index-promisor-errors',
                  'promisor-limit-marked',
                  'promisor-limit-both',
                  'promisor-limit-ordinary',
                  'promisor-limit-shared',
                  'promisor-limit-overlap',
                  'promisor-limit-missing',
                  'promisor-limit-kept',
                  'promisor-limit-suffix',
                  'promisor-limit-singleton',
                  'promisor-limit-config',
                  'promisor-limit-override',
                  'promisor-limit-zero',
                  'promisor-limit-rewrite',
                  'promisor-limit-no-reverse',
                  'promisor-limit-repeat',
                  'geometric-promisor-overlap',
                  'gc-promisor-members',
                  'gc-promisor-compact',
                  'geometric-promisor',
                  'gc-sequencer-info',
                  'loose-retry',
                  'tag-headers',
                  'limited-bitmap',
                  'repack-limit-invalid',
                  'repack-limit-fit',
                  'repack-limit-maximum',
                  'repack-limit-clamp',
                  'repack-limit-loose',
                  'repack-limit-incremental',
                  'repack-limit-packed',
                  'repack-limit-rewrite',
                  'repack-limit-delta',
                  'repack-limit-kept',
                  'repack-limit-singleton',
                  'repack-limit-config',
                  'repack-limit-override',
                  'repack-limit-zero',
                  'repack-limit-disabled',
                  'repack-limit-bitmap',
                  'repack-limit-replace-bitmap',
                  'repack-limit-midx',
                  'repack-limit-midx-bitmap',
                  'repack-limit-replace-midx',
                  'split-bitmap',
                  'pack-lazy',
                  'pack-lazy-filter',
                  'pack-sources', 'pack-missing', 'pack-filters', 'pack-follow', 'incremental-midx', 'named-bitmap', 'wire-filters',
                  'short-bitmap',
                  'short-all',
                  'short-only',
                  'short-preferred',
                  'short-select',
                  'short-append',
                  'short-convert',
                  'short-detached',
                  'layer-bitmap',
                  'tree-checkout',
                  'cruft-input',
                  'partial-bitmap',
                  *(f'geometry-write-{layout}-{mode}' for layout, modes in (
                      ('full', ('on', 'pack', 'classic', 'repeat')),
                      ('partial', ('on', 'limit', 'repeat')),
                      ('kept', ('on', 'copy', 'pack', 'skip')),
                      ('mixed', ('on', 'copy')),
                      ('bare', ('auto', 'on', 'defaultpack', 'pack', 'off')),
                      ('barepartial', ('auto', 'on', 'defaultpack')),
                      ('cruft', ('on', 'pack', 'limit')),
                      ('rewrite', ('on', 'limit')),
                      ('direct', ('on', 'flag', 'repeat')),
                      ('baredirect', ('auto', 'flag')),
                      ('bareall', ('auto', 'flag'))) for mode in modes),
                  *(f'cruft-limit-geometry-{mode}' for mode in ('both', 'smaller', 'larger', 'direct', 'only')),
                  *(f'maintain-kept-{layout}-{option}' for layout in ('full', 'partial') for option in ('on', 'off', 'key')),
                  'collect-kept-keep-young',
                  *(f'collect-kept-{op}-{policy}' for op in ('gc', 'classic', 'largest', 'maintenance', 'cruft', 'keep')
                    for policy in ('implicit', 'on', 'off', 'bitmap', 'bitmap-on', 'bitmap-off')),
                  *(f'collect-kept-{op}-{policy}' for op in ('cruft', 'keep') for policy in ('enable', 'disable')),
                  *(f'kept-config-{op}-{mode}' for op in ('gc', 'repack')
                    for mode in ('later-on', 'later-off', 'reverse', 'bare-key', 'kept-key', 'opt-out',
                                 'repo-auto', 'repo-explicit', 'repo-kept', 'bad-kept', 'bad-write', 'bad-alias')),
                  'unrelated-kept-named', 'unrelated-kept-marker',
                  *(f'local-kept-{location}-{mode}' for location in ('loose', 'packed', 'duplicate', 'empty')
                    for mode in ('bitmap', 'on', 'both', 'off', 'config')),
                  *(f'repack-kept-{mode}' for mode in ('on', 'off', 'last-on', 'last-off', 'bitmap', 'bitmap-off',
                    'bitmap-on', 'config', 'config-off', 'override-on', 'override-off', 'named', 'named-on',
                    'named-config', 'both', 'both-on', 'mixed', 'retire', 'loosen', 'incremental', 'incremental-config',
                    'midx', 'midx-off', 'idle', 'idle-off', 'bad')),
                  'kept-bitmap',
                  'noop-bitmap',
                  'gc-worktrees',
                  'filter-gc-out',
                  *(f'filter-limit-gc-{mode}' for mode in ('primary', 'secondary', 'both', 'index', 'tree', 'none',
                                                         'loose', 'unreachable', 'maintenance', 'small', 'unlimited')),
                  *(f'filter-collect-{mode}-{policy}' for mode in ('loose', 'packed', 'index', 'maintenance', 'unbounded')
                    for policy in ('copy', 'skip')),
                  *(f'filter-external-{mode}' for mode in ('primary', 'secondary', 'both', 'zero')),
                  *(f'filter-overlap-{mode}-{policy}' for mode in ('direct', 'gc', 'mixed') for policy in ('skip', 'copy')),
                  'filter-limit-primary',
                  'filter-limit-primary-out',
                  'filter-limit-secondary',
                  'filter-limit-secondary-out',
                  'filter-limit-both',
                  'filter-limit-both-out',
                  'filter-limit-loose',
                  'filter-limit-loose-out',
                  'filter-limit-index',
                  'filter-limit-index-out',
                  'filter-limit-none',
                  'filter-limit-none-out',
                  'filter-limit-tree',
                  'filter-limit-tree-out',
                  'filter-limit-unreachable',
                  'filter-limit-unreachable-out',
                  'filter-limit-config',
                  'filter-limit-config-out',
                  'filter-limit-empty',
                  'filter-limit-empty-out',
                  'filter-limit-unlimited',
                  'filter-limit-unlimited-out',
                  'filter-limit-small',
                  'filter-limit-small-out',
                  'filter-out',
                  'filter-combine',
                  'filter-kept',
                  'filter-pack-kept',
                  'small-repack',
                  'expiry-pass',
                  'small-history',
                  'tiny-gc',
                  'resurrected',
                  'kept-geometry',
                  'kept-geometry-plain',
                  'pack-tasks',
                  'pack-worker',
                  'import-rollup',
                  'import-sources',
                  'import-loose',
                  'gc-filter',
                  'kept-layer',
                  'cruft-layer',
                  *(f'layer-policy-{layout}-{mode}' for layout, modes in (
                      ('loose', ('auto', 'on', 'off')),
                      ('idle', ('auto', 'on', 'quiet')),
                      ('kept', ('auto', 'config', 'copy', 'key')),
                      ('chain', ('auto', 'off', 'copy', 'key')),
                      ('mapped', ('auto', 'on', 'configured')),
                      ('base', ('auto', 'on', 'config')),
                      ('geoidle', ('auto', 'on', 'off', 'work', 'quiet')),
                      ('geoloose', ('auto', 'on', 'off', 'work')),
                      ('geofresh', ('auto', 'configured', 'work')),
                      ('geokept', ('auto', 'on', 'off')),
                      ('geochain', ('auto', 'off', 'work')),
                      ('geomapped', ('auto', 'on', 'configured')),
                      ('geobase', ('auto', 'on', 'quiet')),
                      ('geopair', ('auto', 'off', 'work')),
                      ('geodeep', ('auto', 'ordered', 'work'))) for mode in modes),
                  *(f'layer-guard-{mode}' for mode in ('initial', 'unindexed', 'tiny', 'locked', 'order', 'merge')),
                  'append-bitmap',
                  'rollup-reuse',
                  'rollup-reuse-bitmap',
                  'rollup-rev-first',
                  'rollup-rev-last',
                  'rollup-rev-v2',
                  'rollup-rev-single',
                  'rollup-rev-plain',
                  'rollup-rev-deep',
                  'rollup-rev-middle',
                  'rollup-rev-shadow',
                  'rollup-rev-short',
                  'rollup-rev-long',
                  'rollup-rev-signature',
                  'rollup-rev-version',
                  'rollup-rev-hash',
                  'rollup-rev-single-short',
                  'rollup-limit-plain',
                  'rollup-limit-loose',
                  'rollup-limit-additive',
                  'rollup-limit-flat',
                  'rollup-limit-flat-bitmap',
                  'rollup-limit-kept',
                  'rollup-limit-kept-bitmap',
                  'rollup-limit-initial',
                  'rollup-limit-initial-bitmap',
                  'rollup-limit-append',
                  'rollup-limit-append-bitmap',
                  'rollup-limit-tip',
                  'rollup-limit-tip-bitmap',
                  'rollup-limit-base',
                  'rollup-limit-base-bitmap',
                  'rollup-limit-ordered',
                  'rollup-limit-config',
                  'rollup-limit-config-bitmap',
                  'rollup-limit-fit',
                  'pack-shared-named',
                  'pack-shared-named-output',
                  'pack-shared-keep',
                  'pack-shared-promisor',
                  'pack-shared-both',
                  'pack-input-full',
                  'pack-input-strict',
                  'pack-input-quick',
                  'pack-input-connected',
                  'pack-input-verify',
                  'pack-input-standalone',
                  'pack-input-index',
                  'pack-input-stat',
                  'pack-input-strict-index',
                  'pack-input-cat',
                  'pack-input-peer-full',
                  'pack-input-peer-connected',
                  'pack-input-peer-strict',
                  'pack-input-peer-cat',
                  'sidecar-input-duplicate',
                  'sidecar-input-strict',
                  'sidecar-input-connected',
                  'sidecar-input-explicit',
                  'sidecar-input-direct',
                  'sidecar-input-verify-rev',
                  'sidecar-input-direct-rev',
                  'sidecar-input-fsck-idx',
                  'sidecar-input-fsck-rev',
                  'sidecar-input-fsck-bitmap',
                  'sidecar-input-fsck-quick',
                  'sidecar-input-flat',
                  'sidecar-input-chain',
                  'sidecar-input-layer',
                  'sidecar-input-cat',
                  *(f'verify-special-{kind}-{mode}' for kind in ('modules', 'attributes')
                    for mode in ('packed', 'loose', 'alternate', 'frame', 'directory', 'missing', 'wrong', 'error',
                                 'warn', 'ignore', 'skip', 'local', 'local-error')),
                  *(f'verify-modules-{mode}' for mode in ('order', 'stats', 'skip', 'warn', 'ignore', 'mixed', 'delta', 'forward')),
                  *(f'display-address-{mode}' for mode in ('slot', 'max-slot', 'first', 'last', 'offset', 'high',
                    'resealed', 'loose', 'peer', 'layer-slot', 'layer-offset', 'v1', 'v2', 'wide', 'slot-overflow',
                    'disabled', 'slot-disabled', 'without-midx', 'truncated', 'frame', 'frame-peer', 'zero', 'layer-zero')),
                  *(f'fsck-log-{mode}' for mode in ('bad', 'tail', 'fragment', 'before', 'after', 'old', 'pair', 'middle',
                    'old-hex', 'new-hex', 'separator', 'open', 'close', 'first', 'zone', 'sign', 'tab', 'nul',
                    'zero', 'signed', 'future', 'negative', 'overflow', 'resume', 'stash', 'branch', 'linked')),
                  *(f'fsck-label-{mode}' for mode in ('main', 'linked', 'shared', 'private')),
                  *(f'fsck-stage-{mode}' for mode in ('file', 'link', 'linked-file', 'linked-link')),
                  *(f'fsck-promise-{mode}' for mode in ('root', 'sub', 'both', 'invalidated', 'root-blob',
                    'complete', 'blob', 'undo', 'undo-entry', 'undo-exec', 'undo-repeat', 'undo-link', 'undo-present')),
                  'fsck-retain-head', 'fsck-retain-branch',
                  *(f'fsck-recovery-{mode}' for mode in ('blob', 'empty', 'peer', 'unknown', 'commit')),
                  *(f'fsck-delta-{layout}-{damage}' for layout in ('ofs', 'ref', 'mixed', 'forward')
                    for damage in ('base', 'middle', 'sibling', 'tip', 'tree', 'blob', 'peer', 'loose', 'flat', 'layer')),
                  *(f'fsck-entry-{kind}-{mode}' for kind in ('commit', 'tree', 'blob', 'tag')
                    for mode in ('type', 'stream', 'body', 'flat', 'layer', 'loose', 'peer', 'hash')),
                  *(f'fsck-entry-{kind}-{mode}' for kind in ('commit', 'tree', 'blob') for mode in ('orphan', 'noindex')),
                  *(f'fsck-inventory-{mode}{suffix}' for mode in ('tip', 'tree', 'both', 'loose') for suffix in ('', '-cache')),
                  *(f'fsck-frame-{damage}-{source}' for damage in ('signature', 'version', 'count', 'short',
                    'append', 'trailer') for source in ('alone', 'sole', 'peer', 'flat', 'layer')),
                  *(f'fsck-frame-trailer-{source}' for source in ('older', 'disabled', 'loose')),
                  *(f'sidecar-scope-{layout}-{damage}' for layout in ('pack', 'reverse', 'flat', 'layer', 'base', 'tip')
                    for damage in ('body', 'checksum', 'short', 'directory', 'link', 'missing')),
                  *(f'chain-inspect-{mode}' for mode in ('empty', 'short', 'no-lf', 'cut', 'fragment', 'tail', 'blank',
                    'invalid', 'invalid-tip', 'missing', 'missing-tip', 'gap', 'upper', 'suffix', 'crlf', 'directory',
                    'lost-base', 'lost-tip', 'small-base', 'small-tip', 'hash-base', 'hash-tip')),
                  *(f'midx-frame-{mode}' for mode in ('signature', 'version', 'count', 'short', 'cut', 'append',
                    'trailer', 'bitmap', 'base', 'tip', 'duplicate', 'unused', 'unindexed', 'body')),
                  *(f'verify-queued-{mode}' for mode in ('absent', 'shared', 'wrong', 'line', 'only', 'module',
                    'module-wrong', 'multiple', 'packed', 'in-pack', 'skip', 'warn', 'ignore', 'strict', 'connected',
                    'strict-missing', 'connected-missing', 'delta', 'forward', 'checksum', 'reverse', 'no-index',
                    'short-index', 'other-index')),
                  *(f'index-modules-{mode}' for mode in ('stdin', 'file', 'custom', 'named', 'tail', 'keep', 'fix',
                    'end', 'v1', 'no-rev', 'warn', 'ignore', 'error', 'skip', 'present', 'mixed', 'delta', 'forward',
                    'strict', 'connected', 'marked', 'marked-keep', 'partial', 'partial-keep', 'remote', 'bad-config',
                    'bad-config-present', 'bad-config-ordinary', 'corrupt', 'adopt', 'attributes', 'attributes-marked',
                    'attributes-partial', 'attributes-ignore')),
                  'verify-links-packed',
                  'verify-links-alternate',
                  'verify-links-loose',
                  'verify-links-type',
                  'verify-links-frame',
                  'verify-links-frame-missing',
                  'verify-links-missing',
                  'verify-catalog-short',
                  'verify-catalog-empty',
                  'verify-catalog-truncated',
                  'verify-catalog-long',
                  'verify-catalog-version',
                  'verify-catalog-signature',
                  'verify-catalog-count',
                  'verify-catalog-fanout',
                  'verify-catalog-v1-fanout',
                  'verify-catalog-v1-truncated',
                  'verify-catalog-v1-long',
                  'verify-catalog-v1-count',
                  'verify-catalog-index-quiet',
                  'verify-catalog-index-details',
                  'verify-catalog-index-summary',
                  'verify-catalog-index-strict',
                  'verify-catalog-index-fsck',
                  'verify-catalog-index-connected',
                  'verify-catalog-unrelated',
                  'verify-catalog-midx',
                  'verify-catalog-alternate',
                  'verify-catalog-first',
                  'verify-catalog-last',
                  'verify-catalog-fallback',
                  'verify-catalog-fallback-body',
                  'verify-catalog-target',
                  'verify-catalog-loose',
                  'verify-catalog-delta',
                  'verify-duplicate-index-connected',
                  'verify-duplicate-index-quiet',
                  'verify-duplicate-index-details',
                  'verify-duplicate-index-summary',
                  'verify-duplicate-index-strict',
                  'verify-duplicate-index-fsck',
                  'verify-duplicate-index-verbose',
                  'verify-duplicate-index-reverse',
                  'verify-duplicate-trailer',
                  'verify-duplicate-signature',
                  'verify-duplicate-short',
                  'verify-duplicate-count',
                  'verify-duplicate-version',
                  'verify-duplicate-stats',
                  'verify-duplicate-quiet',
                  'verify-duplicate-pack',
                  'verify-duplicate-delta',
                  'verify-duplicate-midx',
                  'verify-duplicate-alternate',
                  'verify-duplicate-first',
                  'verify-duplicate-last',
                  'verify-duplicate-fallback',
                  'verify-duplicate-target',
                  'verify-duplicate-loose',
                  'verify-duplicate-body',
                  'verify-duplicate-fallback-body',
                  'inspect-stderr-empty',
                  'inspect-stderr-verbose',
                  'inspect-stderr-recover',
                  'inspect-stderr-config',
                  'inspect-stderr-argument',
                  'inspect-stderr-inflate',
                  'inspect-stderr-tail',
                  'inspect-stderr-mismatch',
                  'inspect-stderr-header',
                  'inspect-stderr-tree',
                  'inspect-stderr-warn',
                  'inspect-stderr-receive',
                  'inspect-stderr-reject',
                  'inspect-stderr-trace',
                  'inspect-stderr-tag',
                  'inspect-stderr-tag-input',
                  'inspect-stderr-verify',
                  'inspect-stderr-verify-index',
                  'inspect-stderr-verify-short',
                  'inspect-stderr-verify-next',
                  'inspect-stderr-pack',
                  'inspect-stderr-bitmap',
                  'storage-stderr-gc',
                  'storage-stderr-count',
                  'storage-stderr-garbage',
                  'storage-stderr-short',
                  'storage-stderr-alternate',
                  'storage-stderr-fallback',
                  'storage-stderr-repack',
                  'storage-stderr-invalid',
                  'storage-stderr-pack',
                  'storage-stderr-named',
                  'storage-stderr-write',
                  'storage-stderr-verify',
                  'storage-stderr-empty',
                  'storage-stderr-batch',
                  'missing-order-write',
                  'missing-order-write-idle',
                  'missing-order-flat',
                  'missing-order-deep',
                  'missing-order-deep-v2',
                  'missing-order-ordered-base',
                  'missing-order-embedded-tip',
                  'missing-order-repack-embedded',
                  'missing-order-compact',
                  'missing-order-idle-server',
                  'missing-order-external-tip',
                  'missing-order-detached',
                  'missing-order-prefix',
                  'missing-order-auto',
                  'missing-order-short',
                  'missing-order-long',
                  'missing-order-signature',
                  'missing-order-version',
                  'missing-order-hash',
                  'missing-order-repack',
                  'missing-order-repack-deep',
                  'missing-order-repack-external',
                  'missing-order-repack-short',
                  'missing-order-repack-packed',
                  'missing-order-repack-quiet',
                  'missing-order-repack-alias',
                  'missing-order-idle',
                  'missing-order-idle-deep',
                  'missing-order-idle-quiet',
                  'repack-append',
                  'standalone-index',
                  'pack-v3',
                  'pack-damage',
                  'fsck-type',
                  'read-reverse',
                  'optional-reverse',
                  'fsck-reverse',
                  'damage-status',
                  'gc-task-lock',
                  'graph-task-lock',
                  'outer-lock',
                  'alternate-entries',
                  'alternate-depth',
                  'alternate-order',
                  'alternate-diagnostics',
                  'borrowed-geometry',
                  'lazy-catalog',
                  'extra-bitmap',
                  'delta-islands',
                  'pack-islands',
                  'island-patterns',
                  'island-aliases',
                  'midx-islands',
                  'shallow-repack', 'loose-removal', 'forced-tree-deltas',
                  'shallow-graph',
                  'verify-objects',
                  'loose-encoding',
                  'stale-bitmap',
                  'sparse-edges',
                  'pack-runs',
                  'bitmap-runs',
                  'layer-group',
                  'layer-group-base',
                  'layer-group-overlap',
                  'layer-group-snapshot',
                  'flat-group-snapshot',
                  'layer-group-errors',
                  'group-bitmap',
                  'cruft-options',
                  'cruft-rescue',
                  'cruft-limit-both',
                  'cruft-limit-only',
                  'cruft-limit-live',
                  'cruft-limit-packed',
                  'cruft-limit-config',
                  *(f'collection-limit-{mode}' for mode in ('loose', 'packed', 'repeat', 'bitmap', 'classic',
                    'immediate', 'maintenance', 'geometry', 'kept', 'copy', 'fit', 'maintenance-fit', 'disabled',
                    'disabled-small', 'clamp', 'larger', 'singleton', 'invalid', 'maintenance-invalid', 'geometry-invalid')),
                  *(f'cruft-limit-gc-{mode}' for mode in ('both', 'smaller', 'larger', 'zero', 'maintenance')),
                  'cruft-limit-config-override',
                  'cruft-limit-config-zero',
                  'cruft-limit-smaller',
                  'cruft-limit-larger',
                  'cruft-limit-zero',
                  'cruft-limit-singleton',
                  'cruft-limit-rewrite',
                  'cruft-limit-expiry',
                  'cruft-limit-combine',
                  'cruft-limit-retained',
                  'cruft-limit-closure',
                  'cruft-limit-hook',
                  'cruft-limit-tiny',
                  'cruft-limit-midx',
                  'cruft-split',
                  'cruft-refresh',
                  'repack-hook',
                  'recent-hook',
                  'gc-archive-refusal',
                  'prune-shallow',
                  'prune-partial',
                  'gc-shallow',
                  'gc-partial',
                  'gc-sequencer'])
    parser.add_argument('--case', choices=cases, action='append')
    parser.add_argument('--kind', choices=['sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable'], required=True)
    args = parser.parse_args()
    for case in args.case or cases:
        with TemporaryDirectory() as temp:
            repo = Repo(Path(temp), args.upstream.resolve(), args.kind)
            if case == 'schedules':
                check_schedules(repo, args.fori.resolve())
            elif case == 'auto-temp':
                check_auto_temp(repo, args.fori.resolve())
            elif case == 'index-promisor':
                check_index_promisor(repo, args.fori.resolve())
            elif case.startswith('index-fresh-'):
                check_fresh_delta(repo, args.fori.resolve(), case)
            elif case.startswith('index-crossing-parent-type'):
                check_crossing_parent_type(repo, args.fori.resolve(), case)
            elif case.startswith('index-crossing-blob-'):
                check_crossing_blob(repo, args.fori.resolve(), case)
            elif case.startswith('index-crossing-'):
                check_index_crossing(repo, args.fori.resolve(), case)
            elif case in ('index-outside-strict', 'index-outside-type', 'index-outside-unreadable'):
                check_outside_errors(repo, args.fori.resolve(), case)
            elif case.startswith('index-outside-'):
                check_index_outside(repo, args.fori.resolve(), case)
            elif case.startswith('index-cut-'):
                check_shallow_protection(repo, args.fori.resolve(), case)
            elif case.startswith('index-collision-'):
                check_protection_collision(repo, args.fori.resolve(), case)
            elif case in ('index-zero-blocked', 'index-zero-both'):
                check_zero_blocked(repo, args.fori.resolve(), case)
            elif case in ('index-zero-ordinary', 'index-zero-kept', 'index-zero-prior', 'index-zero-second'):
                check_zero_collision(repo, args.fori.resolve(), case)
            elif case.startswith('index-zero-'):
                check_empty_protection(repo, args.fori.resolve(), case)
            elif case.startswith('index-delta-'):
                check_delta_protection(repo, args.fori.resolve(), case)
            elif case.startswith('index-mixed-'):
                check_index_mixed(repo, args.fori.resolve(), case)
            elif case.startswith('pack-empty-'):
                check_empty_walk(repo, args.fori.resolve(), case)
            elif case.startswith('index-empty-unreferenced'):
                check_empty_unreferenced(repo, args.fori.resolve(), case)
            elif case.startswith('index-empty-'):
                check_empty_retry(repo, args.fori.resolve(), case)
            elif case.startswith('index-virtual-'):
                check_index_virtual_tree(repo, args.fori.resolve(), case)
            elif case.startswith('index-midx-'):
                check_index_midx(repo, args.fori.resolve(), case)
            elif case.startswith('index-duplicate-'):
                check_index_duplicate(repo, args.fori.resolve(), case)
            elif case == 'index-local-links':
                check_index_local_links(repo, args.fori.resolve())
            elif case == 'index-promisor-boundary':
                check_index_promisor_boundary(repo, args.fori.resolve())
            elif case == 'index-partial-links':
                check_index_partial_links(repo, args.fori.resolve())
            elif case == 'pack-best-effort':
                check_pack_best_effort(repo, args.fori.resolve())
            elif case == 'index-promisor-owner':
                check_index_promisor_owner(repo, args.fori.resolve())
            elif case.startswith('pack-borrowed-'):
                check_alternate_mru(repo, args.fori.resolve(), case)
            elif case.startswith('pack-peel-'):
                check_tag_promotions(repo, args.fori.resolve(), case)
            elif case.startswith('pack-mru-'):
                check_promisor_mru(repo, args.fori.resolve(), case)
            elif case == 'pack-promisor-order':
                check_pack_promisor_order(repo, args.fori.resolve())
            elif case == 'pack-promisor-midx':
                check_pack_promisor_midx(repo, args.fori.resolve())
            elif case == 'pack-promisor-chain':
                check_pack_promisor_chain(repo, args.fori.resolve())
            elif case in ('geo-flat-keep', 'geo-flat-bitmap-keep', 'geo-tip-plain', 'geo-tip-keep',
                          'geo-base-alias', 'geo-base-reverse', 'geo-base-keep'):
                check_geometric_alias(repo, args.fori.resolve(), case)
            elif case in ('midx-alias-retire', 'midx-alias-indexed'):
                check_midx_alias_retire(repo, args.fori.resolve(), case == 'midx-alias-indexed')
            elif case == 'midx-alias-update':
                check_midx_alias_update(repo, args.fori.resolve())
            elif case in ('midx-alias-full', 'midx-alias-batch', 'midx-alias-late', 'midx-alias-include'):
                check_midx_alias_batch(repo, args.fori.resolve(), case)
            elif case == 'pack-promisor-alias':
                check_pack_promisor_alias(repo, args.fori.resolve())
            elif case == 'pack-promisor-alternate':
                check_pack_promisor_alternate(repo, args.fori.resolve())
            elif case == 'pack-promisor-boundaries':
                check_pack_promisor_boundaries(repo, args.fori.resolve())
            elif case in ('index-tag-return-type', 'index-tag-return-tree-type',
                          'index-tag-return-conflict', 'index-tag-return-selected'):
                check_tag_return_types(repo, args.fori.resolve(), case)
            elif case == 'index-tag-validation':
                check_index_tag_validation(repo, args.fori.resolve())
            elif case.startswith('index-tag-'):
                check_index_tag_copy(repo, args.fori.resolve(), case)
            elif case == 'index-promisor-tag':
                check_index_promisor_tag(repo, args.fori.resolve())
            elif case == 'index-promisor-errors':
                check_index_promisor_errors(repo, args.fori.resolve())
            elif case.startswith('promisor-limit-'):
                check_promisor_limit(repo, args.fori.resolve(), case)
            elif case == 'geometric-promisor-overlap':
                check_promisor_overlap(repo, args.fori.resolve())
            elif case == 'gc-promisor-members':
                check_promisor_members(repo, args.fori.resolve())
            elif case in ('gc-promisor-compact', 'geometric-promisor'):
                check_promisor_compaction(repo, args.fori.resolve(), case == 'geometric-promisor')
            elif case == 'gc-sequencer-info':
                check_gc_sequencer_info(repo, args.fori.resolve())
            elif case == 'loose-retry':
                check_loose_retry(repo, args.fori.resolve())
            elif case == 'tag-headers':
                check_tag_headers(repo, args.fori.resolve())
            elif case == 'local-tag':
                check_local_tag(repo, args.fori.resolve())
            elif case == 'filter-options':
                check_filter_options(repo, args.fori.resolve())
            elif case == 'short-bitmap':
                check_short_bitmap(repo, args.fori.resolve())
            elif case in ('short-all', 'short-only', 'short-preferred', 'short-select',
                          'short-append', 'short-convert', 'short-detached'):
                check_midx_short(repo, args.fori.resolve(), case)
            elif case == 'layer-bitmap':
                check_layer_bitmap(repo, args.fori.resolve())
            elif case == 'tree-checkout':
                check_tree_checkout(repo, args.fori.resolve())
            elif case == 'standalone-index':
                check_standalone_index(repo, args.fori.resolve())
            elif case == 'pack-v3':
                check_pack_v3(repo, args.fori.resolve())
            elif case == 'pack-damage':
                check_pack_damage(repo, args.fori.resolve())
            elif case == 'read-reverse':
                check_read_reverse(repo, args.fori.resolve())
            elif case == 'optional-reverse':
                check_optional_reverse(repo, args.fori.resolve())
            elif case == 'fsck-reverse':
                check_fsck_reverse(repo, args.fori.resolve())
            elif case == 'damage-status':
                check_damage_status(repo, args.fori.resolve())
            elif case == 'gc-task-lock':
                check_gc_task_lock(repo, args.fori.resolve())
            elif case == 'graph-task-lock':
                check_graph_task_lock(repo, args.fori.resolve())
            elif case == 'outer-lock':
                check_outer_lock(repo, args.fori.resolve())
            elif case == 'lazy-catalog':
                check_lazy_catalog(repo, args.fori.resolve())
            elif case == 'alternate-entries':
                check_alternate_entries(repo, args.fori.resolve())
            elif case == 'alternate-depth':
                check_alternate_depth(repo, args.fori.resolve())
            elif case == 'alternate-order':
                check_alternate_order(repo, args.fori.resolve())
            elif case == 'alternate-diagnostics':
                check_alternate_diagnostics(repo, args.fori.resolve())
            elif case == 'borrowed-geometry':
                check_borrowed_geometry(repo, args.fori.resolve())
            elif case == 'fsck-type':
                check_fsck_type(repo, args.fori.resolve())
            elif case.startswith('collect-kept-'):
                check_collect_kept(repo, args.fori.resolve(), case)
            elif case.startswith('geometry-write-'):
                check_geometric_bitmap(repo, args.fori.resolve(), case)
            elif case.startswith('maintain-kept-'):
                check_kept_maintenance(repo, args.fori.resolve(), case)
            elif case.startswith('kept-config-'):
                check_kept_config(repo, args.fori.resolve(), case)
            elif case.startswith('unrelated-kept-'):
                check_unrelated_kept(repo, args.fori.resolve(), case)
            elif case.startswith('local-kept-'):
                check_local_kept(repo, args.fori.resolve(), case)
            elif case.startswith('repack-kept-'):
                check_repack_kept(repo, args.fori.resolve(), case)
            elif case == 'kept-bitmap':
                check_kept_bitmap(repo, args.fori.resolve())
            elif case == 'pack-islands':
                check_pack_islands(repo, args.fori.resolve())
            elif case == 'island-aliases':
                check_island_aliases(repo, args.fori.resolve())
            elif case == 'island-patterns':
                check_island_patterns(repo, args.fori.resolve())
            elif case == 'forced-tree-deltas':
                check_forced_tree_deltas(repo, args.fori.resolve())
            elif case == 'midx-islands':
                check_midx_islands(repo, args.fori.resolve())
            elif case == 'delta-islands':
                check_delta_islands(repo, args.fori.resolve())
            elif case == 'shallow-repack':
                check_shallow_repack(repo, args.fori.resolve())
            elif case == 'shallow-graph':
                check_shallow_graph(repo, args.fori.resolve())
            elif case == 'verify-objects':
                check_verify_objects(repo, args.fori.resolve())
            elif case == 'loose-encoding':
                check_loose_encoding(repo, args.fori.resolve())
            elif case == 'stale-bitmap':
                check_stale_bitmap(repo, args.fori.resolve())
            elif case == 'sparse-edges':
                check_sparse_edges(repo, args.fori.resolve())
            elif case == 'pack-runs':
                check_pack_runs(repo, args.fori.resolve())
            elif case == 'bitmap-runs':
                check_bitmap_runs(repo, args.fori.resolve())
            elif case in ('layer-group', 'layer-group-base', 'layer-group-overlap', 'layer-group-snapshot',
                          'flat-group-snapshot', 'layer-group-errors'):
                check_layer_groups(repo, args.fori.resolve(), case)
            elif case == 'group-bitmap':
                check_group_bitmap(repo, args.fori.resolve())
            elif case == 'cruft-rescue':
                check_cruft_rescue(repo, args.fori.resolve())
            elif case.startswith('cruft-limit-'):
                check_cruft_limit(repo, args.fori.resolve(), case)
            elif case == 'cruft-split':
                check_cruft_split(repo, args.fori.resolve())
            elif case == 'cruft-options':
                check_cruft_options(repo, args.fori.resolve())
            elif case == 'cruft-input':
                check_cruft_input(repo, args.fori.resolve())
            elif case == 'wire-filters':
                check_wire_filters(repo, args.fori.resolve())
            elif case == 'pack-follow':
                check_pack_follow(repo, args.fori.resolve())
            elif case.startswith('filter-overlap-'):
                check_filter_overlap(repo, args.fori.resolve(), case)
            elif case.startswith('filter-collect-'):
                check_filter_collection(repo, args.fori.resolve(), case)
            elif case.startswith('filter-external-'):
                check_filter_collection_out(repo, args.fori.resolve(), case)
            elif case.startswith('filter-limit-'):
                check_filter_limit(repo, args.fori.resolve(), case)
            elif case in ('filter-gc-out', 'filter-out', 'filter-combine', 'filter-kept', 'filter-pack-kept'):
                check_filter_output(repo, args.fori.resolve(), case)
            elif case == 'noop-bitmap':
                check_noop_bitmap(repo, args.fori.resolve())
            elif case == 'extra-bitmap':
                check_extra_bitmap(repo, args.fori.resolve())
            elif case == 'gc-worktrees':
                check_gc_worktrees(repo, args.fori.resolve())
            elif case == 'partial-bitmap':
                check_partial_bitmap(repo, args.fori.resolve())
            elif case == 'expiry-pass':
                check_expiry_pass(repo, args.fori.resolve())
            elif case == 'small-history':
                check_small_history(repo, args.fori.resolve())
            elif case == 'tiny-gc':
                check_tiny_gc(repo, args.fori.resolve())
            elif case == 'resurrected':
                check_resurrected(repo, args.fori.resolve())
            elif case == 'kept-geometry-plain':
                check_kept_geometry(repo, args.fori.resolve(), bitmap=False)
            elif case == 'kept-geometry':
                check_kept_geometry(repo, args.fori.resolve())
            elif case == 'pack-tasks':
                check_pack_tasks(repo, args.fori.resolve())
            elif case == 'pack-worker':
                check_pack_worker(repo, args.fori.resolve())
            elif case == 'small-repack':
                check_small_repack(repo, args.fori.resolve())
            elif case == 'import-loose':
                check_import_loose(repo, args.fori.resolve())
            elif case == 'import-sources':
                check_import_sources(repo, args.fori.resolve())
            elif case == 'import-rollup':
                check_import_rollup(repo, args.fori.resolve())
            elif case == 'gc-filter':
                check_gc_filter(repo, args.fori.resolve())
            elif case in ('kept-layer', 'cruft-layer'):
                check_existing_bitmap(repo, args.fori.resolve(), case)
            elif case.startswith('layer-guard-'):
                check_layer_policy_guard(repo, args.fori.resolve(), case)
            elif case.startswith('layer-policy-'):
                check_incremental_policy(repo, args.fori.resolve(), case)
            elif case == 'append-bitmap':
                check_append_bitmap(repo, args.fori.resolve())
            elif case in ('rollup-reuse', 'rollup-reuse-bitmap'):
                check_rollup_reuse(repo, args.fori.resolve(), case.endswith('-bitmap'))
            elif case.startswith('rollup-rev-'):
                check_rollup_bases(repo, args.fori.resolve(), case.removeprefix('rollup-'))
            elif case.startswith('rollup-limit-'):
                check_rollup_limit(repo, args.fori.resolve(), case)
            elif case.startswith('pack-shared-'):
                check_shared_pack_input(repo, args.fori.resolve(), case)
            elif case.startswith('pack-input-'):
                check_pack_input(repo, args.fori.resolve(), case)
            elif case.startswith('sidecar-input-'):
                check_sidecar_input(repo, args.fori.resolve(), case)
            elif case.startswith('verify-special-'):
                check_verify_special(repo, args.fori.resolve(), case)
            elif case.startswith('verify-modules-'):
                check_verify_missing_modules(repo, args.fori.resolve(), case)
            elif case.startswith('display-address-'):
                check_display_address(repo, args.fori.resolve(), case)
            elif case.startswith('fsck-log-'):
                check_fsck_log(repo, args.fori.resolve(), case)
            elif case.startswith('fsck-label-'):
                check_fsck_log_labels(repo, args.fori.resolve(), case)
            elif case.startswith('fsck-stage-'):
                check_fsck_saved_stage(repo, args.fori.resolve(), case)
            elif case.startswith('fsck-promise-'):
                check_fsck_index_promise(repo, args.fori.resolve(), case)
            elif case.startswith('fsck-retain-'):
                check_fsck_log_retention(repo, args.fori.resolve(), case)
            elif case.startswith('fsck-recovery-'):
                check_fsck_recovery(repo, args.fori.resolve(), case)
            elif case.startswith('fsck-inventory-'):
                check_fsck_inventory(repo, args.fori.resolve(), case)
            elif case.startswith('fsck-delta-'):
                check_fsck_delta(repo, args.fori.resolve(), case)
            elif case.startswith('fsck-entry-'):
                check_fsck_entry(repo, args.fori.resolve(), case)
            elif case.startswith('fsck-frame-'):
                check_fsck_frame(repo, args.fori.resolve(), case)
            elif case.startswith('sidecar-scope-'):
                check_sidecar_scope(repo, args.fori.resolve(), case)
            elif case.startswith('chain-inspect-'):
                check_chain_inspection(repo, args.fori.resolve(), case)
            elif case.startswith('midx-frame-'):
                check_midx_frame(repo, args.fori.resolve(), case)
            elif case.startswith('verify-queued-'):
                check_verify_queued(repo, args.fori.resolve(), case)
            elif case.startswith('index-modules-'):
                check_index_modules(repo, args.fori.resolve(), case)
            elif case.startswith('verify-links-'):
                check_verify_links(repo, args.fori.resolve(), case)
            elif case.startswith(('verify-duplicate-', 'verify-catalog-')):
                check_verify_duplicate(repo, args.fori.resolve(), case)
            elif case.startswith('inspect-stderr-'):
                check_inspection_stderr(repo, args.fori.resolve(), case)
            elif case.startswith('storage-stderr-'):
                check_storage_stderr(repo, args.fori.resolve(), case)
            elif case.startswith('missing-order-'):
                check_missing_order(repo, args.fori.resolve(), case)
            elif case == 'repack-append':
                check_repack_append(repo, args.fori.resolve())
            elif case.startswith('layer-incomplete-'):
                check_layer_incomplete(repo, args.fori.resolve(), case)
            elif case.startswith('compact-middle-'):
                check_compact_middle(repo, args.fori.resolve(), case)
            elif case.startswith('compact-base-'):
                check_compact_base(repo, args.fori.resolve(), case)
            elif case in ('compact-plain', 'compact-bitmap', 'compact-root', 'compact-detached', 'compact-errors',
                          'compact-shorter', 'compact-preferred', 'compact-flat-plain', 'compact-flat-middle',
                          'compact-flat-prefix', 'compact-flat-preferred', 'compact-flat-isolated',
                          'compact-flat-incomplete'):
                check_compact(repo, args.fori.resolve(), case)
            elif case == 'incremental-midx':
                check_incremental_midx(repo, args.fori.resolve())
            elif case.startswith('collection-limit-'):
                check_collection_limit(repo, args.fori.resolve(), case)
            elif case.startswith('repack-limit-'):
                check_repack_limit(repo, args.fori.resolve(), case)
            elif case == 'split-bitmap':
                check_split_bitmap(repo, args.fori.resolve())
            elif case == 'limited-bitmap':
                check_limited_bitmap(repo, args.fori.resolve())
            elif case == 'named-bitmap':
                check_named_bitmap(repo, args.fori.resolve())
            elif case in ('live-flat', 'live-first', 'live-append', 'live-outside', 'live-detached', 'live-tag'):
                check_live_bitmap(repo, args.fori.resolve(), case)
            elif case == 'layer-sample-single':
                check_single_sample(repo, args.fori.resolve())
            elif case.startswith('layer-sample-'):
                check_sample_window(repo, args.fori.resolve(), case)
            elif case.startswith('layer-inline-'):
                check_inline_bitmap(repo, args.fori.resolve(), case)
            elif case.startswith('layer-dates-'):
                check_layer_dates(repo, args.fori.resolve(), case)
            elif case in ('layer-xor-append', 'layer-xor-fresh', 'layer-xor-limit', 'layer-xor-outside'):
                check_layer_xor(repo, args.fori.resolve(), case)
            elif case in ('detached-bitmap-fresh', 'detached-bitmap-adopt', 'detached-bitmap-lookup',
                          'detached-bitmap-groups', 'detached-bitmap-compact', 'detached-bitmap-compact-cache',
                          'detached-bitmap-wide'):
                check_detached_bitmap(repo, args.fori.resolve(), case)
            elif case.startswith('layer-external-'):
                check_external_bitmap(repo, args.fori.resolve(), case)
            elif case in ('layer-reverse', 'layer-reverse-adopt'):
                check_layer_reverse(repo, args.fori.resolve(), case)
            elif case in ('layer-cache', 'layer-cache-off', 'layer-cache-snapshot'):
                check_layer_cache(repo, args.fori.resolve(), case)
            elif case in ('layer-preference', 'layer-bitmap-preference', 'layer-base-preference',
                          'layer-empty-preference', 'flat-stem-preference'):
                check_layer_preference(repo, args.fori.resolve(), case)
            elif case in ('layer-snapshot-first', 'layer-snapshot-append', 'layer-snapshot-empty',
                          'layer-snapshot-errors', 'layer-snapshot-detached'):
                check_layer_snapshot(repo, args.fori.resolve(), case)
            elif case == 'snapshot-bitmap':
                check_snapshot_bitmap(repo, args.fori.resolve())
            elif case == 'loosen':
                check_loosen(repo, args.fori.resolve())
            elif case == 'pack-loose':
                check_pack_loose(repo, args.fori.resolve())
            elif case == 'repack-walk':
                check_repack_walk(repo, args.fori.resolve())
            elif case == 'repack-unpacked':
                check_repack_unpacked(repo, args.fori.resolve())
            elif case == 'pack-window':
                check_pack_window(repo, args.fori.resolve())
            elif case == 'combine-cruft':
                check_combine_cruft(repo, args.fori.resolve())
            elif case == 'combine-retained':
                check_combine_retained(repo, args.fori.resolve())
            elif case == 'combine-expiration':
                check_combine_expiration(repo, args.fori.resolve())
            elif case == 'cruft-rewrite':
                check_cruft_rewrite(repo, args.fori.resolve())
            elif case == 'cruft-windows':
                check_cruft_windows(repo, args.fori.resolve())
            elif case == 'cruft-tuning':
                check_cruft_tuning(repo, args.fori.resolve())
            elif case == 'stale-pack-bitmap':
                check_stale_pack_bitmap(repo, args.fori.resolve())
            elif case == 'midx-retune':
                check_midx_retune(repo, args.fori.resolve())
            elif case == 'bitmap-walk':
                check_bitmap_walk(repo, args.fori.resolve())
            elif case == 'pack-sources':
                check_pack_sources(repo, args.fori.resolve())
            elif case in ('pack-lazy', 'pack-lazy-filter'):
                check_pack_lazy(repo, args.fori.resolve(), case == 'pack-lazy-filter')
            elif case == 'pack-missing':
                check_pack_missing(repo, args.fori.resolve())
            elif case == 'pack-filters':
                check_pack_filters(repo, args.fori.resolve())
            elif case == 'cruft-geometry':
                check_cruft_geometry(repo, args.fori.resolve())
            elif case == 'local-cruft':
                check_local_cruft(repo, args.fori.resolve())
            elif case == 'precious':
                check_precious(repo, args.fori.resolve())
            elif case == 'server-order':
                check_server_order(repo, args.fori.resolve())
            elif case == 'graph-links':
                check_graph_links(repo, args.fori.resolve())
            elif case == 'crc-retirement':
                check_crc_retirement(repo, args.fori.resolve())
            elif case == 'offset-tables':
                check_offsets(repo, args.fori.resolve())
            elif case == 'named-bases':
                check_named_bases(repo, args.fori.resolve())
            elif case == 'bases':
                check_bases(repo, args.fori.resolve())
            elif case == 'bitmap-hashes':
                check_bitmap_hashes(repo, args.fori.resolve())
            elif case == 'bitmap-preferred':
                check_bitmap_preferred(repo, args.fori.resolve())
            elif case == 'bitmap-batches':
                check_bitmap_batches(repo, args.fori.resolve())
            elif case == 'borrowed-layers':
                check_borrowed_layers(repo, args.fori.resolve())
            elif case == 'foreign-publication':
                from pack_race import foreign_publication
                foreign_publication(repo, args.fori.resolve())
            elif case == 'sparse-roots':
                check_sparse_roots(repo, args.fori.resolve())
            elif case == 'gc-trace':
                check_gc_trace(repo, args.fori.resolve())
            elif case == 'filter-preflight':
                check_filter_preflight(repo, args.fori.resolve())
            elif case == 'kept-overlap':
                check_kept_overlap(repo, args.fori.resolve())
            elif case == 'empty-midx':
                check_empty_midx(repo, args.fori.resolve())
            elif case == 'retention':
                check_retention(repo, args.fori.resolve())
            elif case == 'batches':
                check_batches(repo, args.fori.resolve())
            elif case == 'cruft-refresh':
                check_cruft_refresh(repo, args.fori.resolve())
            elif case == 'repack-hook':
                check_repack_hook(repo, args.fori.resolve())
            elif case == 'recent-hook':
                check_recent_hook(repo, args.fori.resolve())
            elif case == 'gc-archive-refusal':
                check_gc_archive_refusal(repo, args.fori.resolve())
            elif case in ('prune-shallow', 'prune-partial'):
                check_boundary(repo, args.fori.resolve(), case)
            elif case in ('gc-shallow', 'gc-partial', 'gc-sequencer'):
                check_gc_retain(repo, args.fori.resolve(), case)
            elif case == 'operation-ages':
                check_operation_ages(repo, args.fori.resolve())
            elif case == 'cruft-expiry':
                check_cruft_expiry(repo, args.fori.resolve())
            elif case == 'source-pin':
                check_source_pin(repo, args.fori.resolve())
            elif case == 'strategy':
                check_strategy(repo, args.fori.resolve())
            elif case == 'auto-retention':
                check_auto_retention(repo, args.fori.resolve())
            elif case == 'loose':
                check_loose(repo, args.fori.resolve())
            elif case == 'loose-removal':
                check_loose_removal(repo, args.fori.resolve())
            elif case == 'detach':
                check_detach(repo, args.fori.resolve())
            elif case == 'cruft':
                check_cruft(repo, args.fori.resolve())
            else:
                check = check_bitmap if case in ('pack', 'multi', 'combined') else check_packs
                check(repo, args.fori.resolve(), case)
            print(args.kind, case, 'ok', flush=True)


if __name__ == '__main__':
    main()
