"""Lossless observations except for compressor-dependent coding of tiny fixtures."""
import hashlib
from pathlib import Path
import struct
import tempfile
import zlib


def require(condition):
    if not condition:
        raise ValueError('invalid interchange payload')


def inflate(data, bits):
    stream = zlib.decompressobj(bits)
    body = stream.decompress(data, 8 << 20)
    require(stream.eof and not stream.unconsumed_tail)
    return body, stream.unused_data


def gzip_records(data):
    # Only the single-member, fixed-header form emitted by git archive.
    require(data.startswith(b'\x1f\x8b\x08\0'))
    body, tail = inflate(data, 31)
    require(not tail)
    return data[:10], body, data[-8:]


def zip_records(data):
    # Keep both copies of each filename, timestamp, flags, extra fields,
    # CRC, uncompressed length, permissions, comments, and directory order.
    pos = 0
    local = []
    offsets = {}
    sizes = []
    while data.startswith(b'PK\x03\x04', pos):
        flags, method = struct.unpack_from('<HH', data, pos + 6)
        crc, size, raw, name, extra = struct.unpack_from('<IIIHH', data, pos + 14)
        require(flags in (0, 0x800) and method in (0, 8))
        start = pos + 30 + name + extra
        end = start + size
        require(end <= len(data))
        body = data[start:end]
        if method == 8:
            body, tail = inflate(body, -15)
            require(not tail)
        require(len(body) == raw and zlib.crc32(body) == crc)
        offsets[pos] = len(local)
        sizes.append(size)
        local.append((data[pos:pos+18], data[pos+22:start], body))
        pos = end
    directory = pos
    central = []
    seen = set()
    while data.startswith(b'PK\x01\x02', pos):
        name, extra, comment = struct.unpack_from('<HHH', data, pos + 28)
        size, = struct.unpack_from('<I', data, pos + 20)
        offset, = struct.unpack_from('<I', data, pos + 42)
        end = pos + 46 + name + extra + comment
        require(offset in offsets and offset not in seen and end <= len(data))
        seen.add(offset)
        index = offsets[offset]
        require(size == sizes[index])
        central.append((data[pos:pos+20], data[pos+24:pos+42], index, data[pos+46:end]))
        pos = end
    require(data.startswith(b'PK\x05\x06', pos))
    disk, first, here, count, size, offset, comment = struct.unpack_from('<HHHHIIH', data, pos + 4)
    require(disk == first == 0 and here == count == len(local) == len(central))
    require(size == pos - directory and offset == directory and pos + 22 + comment == len(data))
    return tuple(local), tuple(central), data[pos:pos+16], data[pos+20:]


def bundle_records(data, algo):
    header, sep, pack = data.partition(b'\n\n')
    require(sep and header.startswith((b'# v2 git bundle\n', b'# v3 git bundle\n')))
    width = hashlib.new(algo).digest_size
    require(pack.startswith(b'PACK') and hashlib.new(algo, pack[:-width]).digest() == pack[-width:])
    count, = struct.unpack_from('>I', pack, 8)
    rest = pack[12:-width]
    entries = []
    starts = {}
    while rest:
        start = len(pack)-width-len(rest)
        tag = (rest[0] >> 4) & 7
        require(1 <= tag <= 4 or tag == 6)
        size = rest[0] & 15
        n = 1
        while rest[n-1] & 128:
            require(n < 10 and n < len(rest))
            size |= (rest[n] & 127) << (4 + (n-1)*7)
            n += 1
        record = rest[:n]
        if tag == 6:
            # An OFS_DELTA points backwards across compressed records. Only
            # the distance can vary, not the base ordinal or delta program.
            require(n < len(rest))
            distance = rest[n] & 127
            n += 1
            while rest[n-1] & 128:
                require(n < len(rest) and distance < start)
                distance = ((distance+1) << 7) | (rest[n] & 127)
                n += 1
            require(start-distance in starts)
            record = record, starts[start-distance]
        body, rest = inflate(rest[n:], 15)
        require(len(body) == size)
        starts[start] = len(entries)
        entries.append((record, body))
    require(len(entries) == count)
    return header + sep, pack[:12], tuple(entries)


def verify_bundle(repo, data):
    # Fetch into an empty object database so the sender cannot rely on
    # objects already being present. Nothing is written in the tested repo.
    with tempfile.TemporaryDirectory() as tmp:
        source = Path(tmp) / 'series.bundle'
        source.write_bytes(data)
        dest = str(Path(tmp) / 'receiver')
        repo.setup('init', '-q', '--bare', '--object-format=' + repo.algo, dest)
        def git(*args):
            return repo.setup('-C', dest, '-c', 'maintenance.auto=false', '-c', 'gc.auto=0', *args)
        git('bundle', 'verify', str(source))
        git('fetch', '-q', str(source), 'HEAD:refs/heads/received')
        git('fsck', '--strict', '--full')
        return (git('rev-parse', 'refs/heads/received'),
                tuple(sorted(git('cat-file', '--batch-all-objects', '--batch-check').splitlines())))


def observe(repo, args, data):
    # An unsuccessful decode never discards evidence, including trailing bytes.
    try:
        if args[0] == 'archive' and '-0' not in args:
            if '--format=zip' in args:
                return zip_records(data)
            if '--format=tgz' in args:
                return gzip_records(data)
        if args[:2] == ('bundle', 'create') and '-' in args:
            # Validate each record, but compare the objects Git received.
            # Delta bases and physical ordering depend on pack construction.
            header, pack, _ = bundle_records(data, repo.algo)
            return header, pack, verify_bundle(repo, data)
    except (ValueError, struct.error, zlib.error, RuntimeError):
        pass
    return data
