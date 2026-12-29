#!/usr/bin/env python3
"""Controls for the opt-in archive and bundle observations in patches.py."""
import gzip
import hashlib
import io
import struct
import tarfile
import zipfile
import zlib

from run import difference
from scenarios._patch_payload import bundle_records, gzip_records, observe, zip_records


def archive(kind, rows, level):
    output = io.BytesIO()
    if kind == 'zip':
        with zipfile.ZipFile(output, 'w') as z:
            z.comment = b'commit'
            for name, mode, body in rows:
                entry = zipfile.ZipInfo(name)
                entry.external_attr = mode << 16
                z.writestr(entry, body, compress_type=zipfile.ZIP_DEFLATED, compresslevel=level)
        return output.getvalue()
    with tarfile.open(fileobj=output, mode='w') as tar:
        for name, mode, body in rows:
            entry = tarfile.TarInfo(name)
            entry.mode = mode
            entry.size = len(body)
            tar.addfile(entry, io.BytesIO(body))
    return gzip.compress(output.getvalue(), compresslevel=level, mtime=0)


def bundle(rows, level):
    def oid(kind, data):
        return hashlib.sha1(kind + b' ' + str(len(data)).encode() + b'\0' + data).digest()
    tree = b''
    blobs = []
    for name, mode, body in rows:
        blobs.append((3, body))
        tree += b'%o %s\0' % (mode, name.encode()) + oid(b'blob', body)
    header = b'# v2 git bundle\n' + oid(b'tree', tree).hex().encode() + b' refs/tags/tree\n\n'
    records = [(2, tree), *blobs]
    pack = b'PACK' + struct.pack('>II', 2, len(records))
    for kind, data in records:
        size = len(data)
        byte = kind << 4 | size & 15
        size >>= 4
        while size:
            pack += bytes([byte | 128])
            byte, size = size & 127, size >> 7
        pack += bytes([byte]) + zlib.compress(data, level)
    return header + pack + hashlib.sha1(pack).digest()


def main():
    first = b'one two three\n' * 200
    second = b'second\n' * 100
    a = ('a', 0o100644, first)
    b = ('b', 0o100755, second)
    changes = {'content': [('a', a[1], b'O' + first[1:]), b],
               'name': [('A', *a[1:]), b], 'mode': [('a', b[1], first), b], 'order': [b, a]}
    for kind, read in [('zip', zip_records), ('tgz', gzip_records),
                       ('bundle', lambda data: bundle_records(data, 'sha1'))]:
        def encode(rows, level):
            return bundle(rows, level) if kind == 'bundle' else archive(kind, rows, level)
        data = encode([a, b], 2)
        reference = read(data)
        assert read(encode([a, b], 6)) == reference, kind
        for field, rows in changes.items():
            altered = read(encode(rows, 2))
            if kind == 'bundle':
                # Ignore even the changed advertised ID here: the records
                # themselves must discriminate the object changes and order.
                assert difference(reference[2], altered[2]), field
            assert difference(reference, altered), field
            print(kind, field, 'detected')
        if kind != 'bundle':
            args = ('archive', '--format=' + kind, 'HEAD')
            for bad in (data + b'extra', data[:-1], data[:9]):
                assert observe(None, args, bad) == bad
            assert observe(None, args + ('-0',), data) == data
        else:
            for bad in (data + b'extra', data[:-1], data[:9]):
                try:
                    read(bad)
                except ValueError:
                    continue
                raise AssertionError('malformed bundle accepted')


if __name__ == '__main__':
    main()
