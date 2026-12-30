"""Decode Git reftable ref and log records without depending on block layout."""
import struct
import zlib


def geometric_weight(size, version):
    # Git subtracts the footer and all but one byte of the header.
    header = 24 if version == 1 else 28
    return size - (header + 44) - (header - 1)


def parent_stack(state, sizes):
    """Describe the recursive update's parent, without changing comparable state."""
    root = 'outer/.git/modules/parent/reftable/'
    listing = state.get(root + 'tables.list')
    if not isinstance(listing, tuple) or not isinstance(listing[1], bytes):
        return {'error': 'missing parent table list'}
    stack = []
    seen = set()
    for name in listing[1].splitlines():
        path = root + name.decode('ascii', 'replace')
        if path in seen:
            return {'error': 'duplicate parent table', 'position': len(stack)}
        seen.add(path)
        entry = state.get(path)
        if path not in sizes or not isinstance(entry, tuple) or not isinstance(entry[1], dict):
            return {'error': 'missing or invalid parent table', 'position': len(stack)}
        data = entry[1]
        weight = geometric_weight(sizes[path], data['version'])
        first, last = data['range']
        refs, logs = [], []
        for key, value in data.items():
            if not isinstance(key, tuple):
                continue
            ref = key[1].decode('utf-8', 'backslashreplace')
            if key[0] == 'ref':
                refs.append([first + value[0], ref, value[1]])
            else:
                message = None if value is None else value[-1].decode('utf-8', 'backslashreplace')
                logs.append([key[2], ref, message])
        stack.append(dict(range=[first, last], bytes=sizes[path], weight=weight, refs=refs, logs=logs))
    return stack


# Adapted from compat/state/snapshot.py (Reader and parse_reftable).
class Reader:
    def __init__(self, data):
        self.data = data
        self.pos = 0

    def take(self, n):
        if n > len(self.data)-self.pos:
            raise ValueError('truncated reftable record')
        self.pos += n
        return self.data[self.pos-n:self.pos]

    def varint(self):
        value = 0
        for _ in range(10):
            byte = self.take(1)[0]
            value = (value << 7) + (byte & 127)
            if byte < 128:
                return value
            value += 1
        raise ValueError('invalid reftable varint')

    def string(self):
        return self.take(self.varint())


def records(block, kind, width):
    count = int.from_bytes(block[-2:], 'big')
    if len(block) < 2+3*count:
        raise ValueError('short restart table')
    r = Reader(block[:len(block)-2-3*count])
    key = b''
    while r.pos < len(r.data):
        prefix, suffix = r.varint(), r.varint()
        if prefix > len(key):
            raise ValueError('bad prefix')
        key = key[:prefix] + r.take(suffix >> 3)
        tag = suffix & 7
        if kind == b'r':
            delta = r.varint()
            if tag > 3:
                raise ValueError('unknown reference type')
            target = r.string() if tag == 3 else tuple(r.take(width).hex() for _ in range(tag))
            yield ('ref',key), (delta,tag,target)
        else:
            name, _, update = key.partition(b'\0')
            if len(update)!=8 or tag > 1:
                raise ValueError('bad log key')
            sequence = (1<<64)-1-int.from_bytes(update,'big')
            value = None
            if tag:
                value = (r.take(width).hex(), r.take(width).hex(), r.string(), r.string(),
                         r.varint(), int.from_bytes(r.take(2),'big',signed=True), r.string())
            yield ('log',name,sequence), value


def table(data):
    version = data[4]
    size = {1:24, 2:28}[version]
    width = 20 if version==1 else {b'sha1':20,b's256':32}[data[24:28]]
    end = len(data)-size-44
    tail = data[end:]
    if (data[:4]!=b'REFT' or tail[:size]!=data[:size] or
            zlib.crc32(tail[:-4])!=int.from_bytes(tail[-4:],'big')):
        raise ValueError('invalid reftable footer')
    result = {'version':version,'width':width,'range':struct.unpack_from('>QQ',data,8)}
    pos = size
    while pos < end:
        kind = data[pos:pos+1]
        if kind == b'\0':
            pos += 1
            continue
        length = int.from_bytes(data[pos+1:pos+4],'big')
        start = 0 if pos==size else pos
        payload_size = length - (pos+4-start)
        if payload_size < 2 or kind not in (b'r',b'g',b'i',b'o'):
            raise ValueError('invalid reftable block')
        if kind == b'g':
            decoder = zlib.decompressobj()
            block = decoder.decompress(data[pos+4:end], payload_size+1)
            if not decoder.eof or len(block)!=payload_size:
                raise ValueError('invalid log block')
            pos = end-len(decoder.unused_data)
        else:
            block = data[pos+4:start+length]
            pos = start+length
            if pos > end:
                raise ValueError('short block')
        if kind in (b'r',b'g'):
            for key,value in records(block,kind,width):
                if key in result:
                    raise ValueError('duplicate key')
                result[key] = value
    return result
