"""Check repeated pack ancestry and interleaved reads of distant objects."""

import contextlib
import hashlib
import json
import random
import subprocess as sp
import zlib
from pathlib import Path

import bench
import count
import transfer_profile


def distance(value):
    # OFS_DELTA uses a biased big-endian encoding, not a size varint.
    encoded = bytearray([value & 127])
    while value >= 128:
        value = (value >> 7) - 1
        encoded.append(128 | (value & 127))
    return bytes(reversed(encoded))


def fixture(groups, depth, siblings):
    bench.git('init', '-q', '-b', 'main', '--object-format=sha1')
    entries = groups * (1 + 2 * depth + siblings)
    pack = bytearray(b'PACK\0\0\0\2' + entries.to_bytes(4, 'big'))
    requests = []
    for group in range(groups):
        body = group.to_bytes(4, 'big')
        parent = len(pack)
        pack.extend(b'\x34' + zlib.compress(body))
        ancestors = []
        for i in range(depth + siblings):
            base = hashlib.sha1(f'blob {len(body)}\0'.encode() + body).digest()
            if i < depth:
                ancestors.append((base, body))
                # Separate ancestor headers by more than one page, without
                # depending on the upstream packer's choice of delta order.
                padding = (group * depth + i).to_bytes(4, 'big') * 2048
                pack.extend(b'\xb0\x80\x04' + zlib.compress(padding, 0))
            suffix = bytes([i]) * (1 + i % 3)
            child = body + suffix
            delta = bytes([len(body), len(child), 0x90, len(body), len(suffix)]) + suffix
            start = len(pack)
            if i % 2:
                pack.extend(bytes([0x70 + len(delta)]) + base)
            else:
                pack.extend(bytes([0x60 + len(delta)]) + distance(start - parent))
            pack.extend(zlib.compress(delta))
            if i < depth:
                parent, body = start, child
            else:
                oid = hashlib.sha1(f'blob {len(child)}\0'.encode() + child).digest()
                requests.append((oid, child))
        # A previously traversed intermediate is now itself a target.
        requests.extend(reversed(ancestors))
    pack.extend(hashlib.sha1(pack).digest())
    sp.run([bench.A, 'index-pack', '--strict', '--stdin'], input=pack, stdout=sp.DEVNULL, check=True)
    return requests


def ref_chain(depth, siblings, order):
    # REF deltas may point forward. Keep the same compressed entries and IDs
    # while changing only the order in which their bases appear in the pack.
    bench.git('init', '-q', '-b', 'main', '--object-format=sha1')
    body = b'base'
    entries = [b'\x34' + zlib.compress(body)]
    requests = []
    for i in range(depth + siblings):
        parent = hashlib.sha1(f'blob {len(body)}\0'.encode() + body).digest()
        delta = bytes([len(body), len(body) + 1, 0x90, len(body), 1, i])
        entries.append(b'\x76' + parent + zlib.compress(delta))
        child = body + bytes([i])
        if i < depth:
            body = child
        else:
            requests.append((hashlib.sha1(f'blob {len(child)}\0'.encode() + child).digest(), child))
    if order == 'forward':
        entries.reverse()
    elif order == 'turn':
        middle = depth // 2
        entries[:middle] = reversed(entries[:middle])
    elif order != 'backward':
        raise ValueError('unknown REF order')
    pack = b'PACK\0\0\0\2' + len(entries).to_bytes(4, 'big') + b''.join(entries)
    sp.run([bench.A, 'index-pack', '--strict', '--stdin'], input=pack + hashlib.sha1(pack).digest(),
           stdout=sp.DEVNULL, check=True)
    return requests


def check_directions(root, out, binary, check):
    depth, siblings = (8, 12) if check else (48, 128)
    original = None
    for order in ('backward', 'forward', 'turn'):
        folder = root / ('ref-' + order)
        folder.mkdir()
        with contextlib.chdir(folder):
            requests = ref_chain(depth, siblings, order)
            if original is not None and requests != original:
                raise ValueError('different REF targets')
            original = requests
            batches(root, out, binary, check, 'ref-' + order, requests)


def check_indexes(root, out, binary, check):
    # Keep offsets and query order identical. For SHA-1 only the index
    # changes: v1 interleaves offsets and IDs, v2 stores IDs together.
    length = 256 if check else 16384
    bodies = [i.to_bytes(8, 'big') for i in range(length)]
    pack = b'PACK\0\0\0\2' + length.to_bytes(4, 'big') + b''.join(b'\x38' + zlib.compress(b) for b in bodies)
    random.Random(38).shuffle(bodies)
    for algo, versions in [('sha1', (1, 2)), ('sha256', (2,))]:
        requests = [(hashlib.new(algo, b'blob 8\0' + b).digest(), b) for b in bodies]
        data = pack + hashlib.new(algo, pack).digest()
        for version in versions:
            order = f'index-{algo}-v{version}'
            folder = root / order
            folder.mkdir()
            with contextlib.chdir(folder):
                bench.git('init', '-q', '-b', 'main', f'--object-format={algo}')
                sp.run([bench.A, 'index-pack', '--strict', '--stdin', f'--index-version={version}'],
                       input=data, stdout=sp.DEVNULL, check=True)
                index, = Path('.git/objects/pack').glob('*.idx')
                with index.open('rb') as stream:
                    if (stream.read(8) == b'\xfftOc\0\0\0\2') != (version == 2):
                        raise ValueError('wrong pack index layout')
                check_misses(binary, order, requests)
                batches(root, out, binary, check, order, requests, modes=('--batch-check',))


def check_misses(binary, order, requests):
    # Exercise the final byte after an exact prefix hit. Keep negative
    # lookups (including catalog refresh) out of the instruction counts.
    absent = [oid[:-1] + bytes([oid[-1] ^ 1]) for oid, _ in requests[:16]]
    if set(absent).intersection(oid for oid, _ in requests):
        raise ValueError('negative control names an existing object')
    names = b''.join(oid.hex().encode() + b'\n' for oid in absent)
    expected = b''.join(oid.hex().encode() + b' missing\n' for oid in absent)
    for exe in (bench.A, binary):
        if sp.check_output([exe, 'cat-file', '--batch-check'], input=names) != expected:
            raise ValueError(f'{order}: last-byte misses differ')


def streams(length):
    # Fixed-size stored blocks put two independent runs in the same pack.
    # No dependence on pack-objects heuristics, compression ratio or hash order.
    bench.git('init', '-q', '-b', 'main', '--object-format=sha1')
    pack = bytearray(b'PACK\0\0\0\2' + (2 * length).to_bytes(4, 'big'))
    objects = []
    for i in range(2 * length):
        body = i.to_bytes(4, 'big') * 512
        pack.extend(b'\xb0\x80\x01' + zlib.compress(body, 0))
        objects.append((hashlib.sha1(b'blob 2048\0' + body).digest(), body))
    pack.extend(hashlib.sha1(pack).digest())
    sp.run([bench.A, 'index-pack', '--strict', '--stdin'], input=pack, stdout=sp.DEVNULL, check=True)
    return objects


def check_streams(root, out, binary, check):
    length = 96 if check else 2048
    objects = streams(length)
    # Match the requests exactly, changing only their order.
    ordered = objects[:length:3] + objects[length::3]
    middle = len(ordered) // 2
    interleaved = [entry for pair in zip(ordered[:middle], ordered[middle:], strict=True) for entry in pair]
    shuffled = ordered.copy()
    random.Random(28).shuffle(shuffled)
    for order, requests in [('ascending', ordered), ('descending', ordered[::-1]),
                            ('interleaved', interleaved), ('shuffled', shuffled)]:
        batches(root, out, binary, check, order, requests)

    # The second object promotes a scan. The other group starts 98,976
    # bytes later: beyond one span but within the two-span scan radius.
    first, second = objects[2:9], objects[50:57]
    alternating = [item for pair in zip(first, second, strict=True) for item in pair]
    batches(root, out, binary, check, 'near-linear', objects[:1] + first + second)
    batches(root, out, binary, check, 'near-alternating', objects[:1] + alternating)

    # Return to the lower span before advancing into the gap. The last
    # complete object in the upper span must still be there afterwards.
    for label, high in [('narrow', 36), ('middle', 50), ('wide', 65)]:
        for prefix, last in [('gap-', high + 30), ('overrun-', high + 31)]:
            rows = [0, 2, high, 3, 34, last, 35, high + 1, 34, last]
            batches(root, out, binary, check, prefix + label, [objects[i] for i in rows])
    # A continuous body stream crosses both joins. One more object at the
    # far end forces a real continuation instead of ending inside the cache.
    batches(root, out, binary, check, 'gap-cross', objects[:1] + [objects[2], objects[50]] + objects[3:82])


def check_batches(root, out, binary, check):
    requests = fixture(2, 6, 12) if check else fixture(32, 16, 128)
    batches(root, out, binary, check, 'delta', requests)


def batches(root, out, binary, check, order, requests, *, modes=('--batch-check', '--batch')):
    names = root / 'delta-ids'
    names.write_bytes(b''.join(oid.hex().encode() + b'\n' for oid, _ in requests))
    for mode in modes:
        expected = b''.join(f'{oid.hex()} blob {len(body)}\n'.encode() + (body + b'\n' if mode == '--batch' else b'')
                            for oid, body in requests)
        for label, exe in [('git', bench.A), ('fori', binary)]:
            cmd = [exe, 'cat-file', mode]
            with names.open('rb') as stream:
                if sp.check_output(cmd, stdin=stream) != expected:
                    raise ValueError(f'{label} {mode}: {order} batch differs')
            if check:
                continue
            trace = root / 'delta-trace'
            with names.open('rb') as stream:
                sp.run(['strace', '-qq', '-f', '-r', '-y', '-e', 'trace=pread64', '-o', trace, *cmd],
                       stdin=stream, stdout=sp.DEVNULL, check=True)
            with trace.open() as lines:
                row = transfer_profile.fetch_reads(lines, Path.cwd())
            if label == 'fori' and not row['.pack']['bytes']:
                raise RuntimeError('missing packed read observations')
            row['requests'] = len(requests)
            if order.startswith(('ref-', 'index-')):
                work = count.linux(cmd, names, lambda: None, root, static=count.static_image(exe))
                row.update(instructions=work['instructions'], allocations=work['allocations'])
                print(order, mode, label, row['instructions'], 'instructions', row['allocations'], 'allocations')
            (out / f'{order}-{mode[2:]}-{label}.json').write_text(json.dumps(row, indent=2))
        print(mode, len(requests), 'shared delta' if order == 'delta' else order, 'requests equal')
