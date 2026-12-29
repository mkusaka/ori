"""Check the stats archive produced by the diagnose fault fixture."""
import io
import os
import re
import struct
import time
import zipfile
import zlib

PATH = 'repo/out/git-diagnostics-fixture.zip'
NAMES = ['diagnostics.log', 'packs-local.txt', 'objects-local.txt']


def contents(raw, start, end):
    # ZIP timestamps and compressed offsets depend on the invocation. Validate
    # both headers, the streams and the complete directory before decoding.
    with zipfile.ZipFile(io.BytesIO(raw)) as archive:
        if archive.namelist() != NAMES or archive.comment:
            raise RuntimeError('unexpected diagnostic archive members')
        directory = archive.start_dir
        offset = 0
        result = []
        stamp = None
        for info in archive.infolist():
            if (info.header_offset != offset or info.file_size > 65536 or info.comment
                    or len(info.extra) != 9 or not info.extra.startswith(b'UT\x05\x00\x01')):
                raise RuntimeError('invalid diagnostic archive entry')
            seconds = int.from_bytes(info.extra[5:], 'little')
            if not start <= seconds <= end or (stamp is not None and stamp != seconds):
                raise RuntimeError('unexpected diagnostic archive timestamp')
            stamp = seconds
            year, month, day, hour, minute, second = time.gmtime(seconds)[:6]
            date = (year - 1980) * 512 + month * 32 + day
            clock = hour * 2048 + minute * 32 + second // 2
            name = info.filename.encode()
            header = struct.pack('<5H3I2H', 10, 0, info.compress_type, clock, date, info.CRC,
                                 info.compress_size, info.file_size, len(name), len(info.extra))
            local = b'PK\x03\x04' + header + name + info.extra
            central = (b'PK\x01\x02' + struct.pack('<H', info.create_version) + header
                       + struct.pack('<HHHII', 0, 0, info.internal_attr, info.external_attr, offset) + name + info.extra)
            if not raw.startswith(local, offset) or not raw.startswith(central, directory):
                raise RuntimeError('inconsistent diagnostic ZIP headers')
            directory += len(central)
            offset += len(local)
            packed = raw[offset:offset + info.compress_size]
            offset += info.compress_size
            data = archive.read(info)  # Includes CRC verification.
            if info.compress_type == zipfile.ZIP_DEFLATED:
                stream = zlib.decompressobj(-15)
                if stream.decompress(packed, 65537) != data or not stream.eof or stream.unused_data:
                    raise RuntimeError('invalid diagnostic compressed stream')
            elif info.compress_type != zipfile.ZIP_STORED or packed != data:
                raise RuntimeError('invalid diagnostic stored stream')
            if len(data) != info.file_size:
                raise RuntimeError('incorrect diagnostic member length')
            result.append(((info.create_version, info.internal_attr, info.external_attr, info.compress_type), data))
        trailer = struct.pack('<4s4H2IH', b'PK\x05\x06', 0, 0, 3, 3, directory - offset, offset, 0)
        if offset != archive.start_dir or raw[directory:] != trailer:
            raise RuntimeError('invalid diagnostic ZIP directory or trailer')
        return result


def controls(raw, start, end):
    broken = bytearray(raw)
    broken[30 + len(NAMES[0]) + 9] ^= 1
    for sample, earliest in ((raw[:-1], start), (raw + b'x', start), (raw, end + 1),
                             (bytes(broken), start), (raw.replace(b'objects-local.txt', b'objects-other.txt'), start)):
        try:
            contents(sample, earliest, end)
        except (RuntimeError, zipfile.BadZipFile, zlib.error):
            continue
        raise RuntimeError('accepted damaged diagnostic archive')
    print('PASS diagnostic archive controls: truncation, trailing data, timestamp, body and names rejected')


def check(r, image, output, start, end):
    mode, raw = image[PATH]
    entries = contents(raw, start, end)
    (_, log), (_, packs), (_, loose) = entries
    root = os.fsencode(r.root)
    prefix, sep, free = log.rpartition(b'\nAvailable space')
    if log != output or not sep or not prefix.endswith(b'\nRepository root: ' + root):
        raise RuntimeError('diagnostic log does not match stdout and repository')
    if match := re.fullmatch(rb': (\d+) bytes\n', free):
        stat = os.statvfs(r.root)
        count = int(match[1])
        if count % stat.f_frsize or count > stat.f_blocks * stat.f_frsize:
            raise RuntimeError('invalid available block count')
        free = b': <available> bytes\n'
    else:
        # Git reports human-readable space and mount flags instead of bytes.
        match = re.fullmatch(rb" on '" + re.escape(root) + rb"': [0-9]+(?:\.[0-9]+)? (?:[KMGT]iB|bytes)( \(mount flags 0x[0-9a-f]+\)\n)", free)
        if not match:
            raise RuntimeError('invalid diagnostic disk statistics')
        free = b' on <root>: <available>' + match[1]
    objects = root + b'/.git/objects'
    if packs != b'Contents of ' + objects + b':\n' or not loose.startswith(b'Object directory stats for ' + objects + b':\n'):
        raise RuntimeError('wrong diagnostic object inventory root')
    dirs = {d.name: sum(p.is_file() for p in d.iterdir()) for d in (r.dot/'objects').iterdir()
            if d.is_dir() and re.fullmatch('[0-9a-f]{2}', d.name)}
    rows = [f'{name} : {count:7} files'.encode() for name, count in dirs.items()]
    lines = loose.split(b'\n')
    if sorted(lines[1:-1]) != sorted(rows) or lines[-1] != f'Total: {sum(dirs.values())} loose objects'.encode():
        raise RuntimeError('wrong diagnostic object counts')
    entries[0] = entries[0][0], prefix + sep + free
    image[PATH] = mode, [(metadata, data.replace(root, b'<root>')) for metadata, data in entries]
