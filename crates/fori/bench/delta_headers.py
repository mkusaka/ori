"""Check repeated pack ancestry and interleaved reads of distant objects."""

import hashlib
import json
import random
import subprocess as sp
import zlib
from pathlib import Path

import bench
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


def check_batches(root, out, binary, check):
    requests = fixture(2, 6, 12) if check else fixture(32, 16, 128)
    batches(root, out, binary, check, 'delta', requests)


def batches(root, out, binary, check, order, requests):
    names = root / 'delta-ids'
    names.write_bytes(b''.join(oid.hex().encode() + b'\n' for oid, _ in requests))
    for mode in ('--batch-check', '--batch'):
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
            (out / f'{order}-{mode[2:]}-{label}.json').write_text(json.dumps(row, indent=2))
        print(mode, len(requests), 'shared delta' if order == 'delta' else order, 'requests equal')
