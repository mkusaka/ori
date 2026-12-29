"""Compare sidecars that refer to differently encoded packs in mixed series."""
import hashlib
from itertools import accumulate
import re
import struct


PREFIX = 'repo/.git/objects/pack/'


def member(repo, name):
    """Return the verified pack checksum and index rows in object ID order."""
    width = hashlib.new(repo.algo).digest_size
    if not re.fullmatch(r'pack-[0-9a-f]{'+str(2*width)+r'}\.idx', name):
        raise ValueError(name)
    path = repo.base/PREFIX/name
    index = path.read_bytes()
    checksum = bytes.fromhex(name[5:-4])
    pack = path.with_suffix('.pack').read_bytes()
    if (index[-2*width:-width] != checksum or pack[-width:] != checksum or
            hashlib.new(repo.algo, pack[:-width]).digest() != checksum):
        raise ValueError(name)
    repo.setup('verify-pack', str(path))
    lines = repo.setup('show-index', data=index).splitlines()
    rows = []
    for line in lines:
        offset, oid, *_ = line.split()
        rows.append((bytes.fromhex(oid.decode()), int(offset)))
    return checksum, rows


def verified_index(repo, raw):
    # Rebuild the four standard v1 chunks from disjoint pack indexes. Only
    # the order induced by the pack checksums may change between fixtures.
    version = 1 if repo.algo == 'sha1' else 2
    if not raw.startswith(b'MIDX'+bytes([1, version, 4, 0])):
        return raw
    head = raw[:12]
    count, = struct.unpack_from('>I', raw, 8)
    size = 10 + 2*hashlib.new(repo.algo).digest_size
    names = raw[72:72+count*size].split(b'\0')
    if not count or len(names) != count+1 or names[-1] or names[:-1] != sorted(set(names[:-1])):
        return raw
    pnam = b'\0'.join(names)
    groups, rows = [], []
    for i, name in enumerate(names[:-1]):
        _, entries = member(repo, name.decode())
        groups.append(tuple(oid for oid, _ in entries))
        rows.extend((oid, i, offset) for oid, offset in entries)
    rows.sort()
    if any(a[0] == b[0] for a, b in zip(rows, rows[1:])):
        return raw
    counts = [0]*256
    for oid, _, _ in rows:
        counts[oid[0]] += 1
    chunks = [(b'PNAM', pnam+bytes(-len(pnam) % 4)), (b'OIDF', struct.pack('>256I', *accumulate(counts))),
              (b'OIDL', b''.join(oid for oid, _, _ in rows)),
              (b'OOFF', b''.join(struct.pack('>II', i, offset) for _, i, offset in rows)),
              (bytes(4), b'')]
    table = bytearray(head)
    payload = bytearray()
    for tag, data in chunks:
        table.extend(struct.pack('>4sQ', tag, 72+len(payload)))
        payload.extend(data)
    body = table+payload
    if body+hashlib.new(repo.algo, body).digest() != raw:
        return raw
    repo.setup('-C', str(repo.root), 'multi-pack-index', 'verify')
    return head, tuple(sorted(groups))


def advertised_subset(repo, listing, expected, previous=None):
    # index-pack can add a pack without refreshing the preceding server-info
    # listing. Retain its precise coverage, not just the packs' existence.
    lines = listing[:-1].splitlines(True)
    if (not lines or not listing.endswith(b'\n\n') or len(set(lines)) != len(lines)
            or not set(lines) < set(expected)):
        return listing
    groups = []
    try:
        for line in lines:
            stem = line.removeprefix(b'P ').removesuffix(b'.pack\n')
            _, rows = member(repo, stem.decode()+'.idx')
            groups.append(tuple(oid for oid, _ in rows))
    except (OSError, RuntimeError, ValueError):
        return listing
    # A previously complete advertisement was already compared without
    # ordering. Adding an unadvertised pack cannot make that old ordering
    # significant. Keep the order check for any rewritten subset.
    if listing == previous:
        return 'retained subset', tuple(sorted(groups))
    return 'advertised subset', tuple(groups)


def normalize(repo, state):
    # Invalid, unrecognized or incomplete records remain byte comparisons.
    cruft = []
    for key in list(state):
        if not isinstance(key, str) or not key.startswith(PREFIX):
            continue
        name = key[len(PREFIX):]
        try:
            mode, raw = state[key]
            if not isinstance(raw, bytes):
                continue
            if name == 'multi-pack-index':
                state[key] = mode, verified_index(repo, raw)
            elif name.endswith('.mtimes'):
                checksum, rows = member(repo, name[:-7]+'.idx')
                header = struct.pack('>4sII', b'MTME', 1, 1 if repo.algo == 'sha1' else 2)
                ages = raw[12:12+4*len(rows)]
                body = header+ages+checksum
                if len(ages) == 4*len(rows) and raw == body+hashlib.new(repo.algo, body).digest():
                    cruft.append((mode, header, tuple(oid for oid, _ in rows), ages))
                    del state[key]
        except (OSError, RuntimeError, ValueError, struct.error):
            continue
    if cruft:
        state[('verified', 'cruft packs')] = tuple(sorted(cruft))
