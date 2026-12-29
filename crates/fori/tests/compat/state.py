"""Comparable repository state.
Normalize fixture roots (absolute paths), reftable filename salts (random),
reftable blocking and compression (compare every ref/log record instead),
fixture paths inside decoded reflog messages (clone records the absolute source),
nested index stat correspondence against its own worktree (distinct clone inodes),
nested loose objects by verified uncompressed bytes (zlib encoders differ),
temporary object/pack/index suffixes (mkstemp; run.py also allows only
upstream to leave extra temporary object files on error, not published data),
object placement/compression (storage choice), and index timestamps/device/
inode to correspondence with the local file (independent filesystems).
Index checksum becomes validity because stat fields feed it. Ignore empty
object fanout directories and directory timestamps (allocation history).
"""
import hashlib
import io
import os
import re
import stat
import struct
import subprocess
import zlib

from tables import table


TABLE = re.compile(rb'(0x[0-9a-f]{12}-0x[0-9a-f]{12}-)[0-9a-f]{8}\.ref')
TEMP = re.compile(r'/objects/(?:pack/|[0-9a-f]{2}/)?tmp_(?:pack|idx|obj)_\w{6}$')
FANOUT = re.compile(r'repo/\.git/objects/[0-9a-f]{2}')


def object_path(algo):
    size = hashlib.new(algo).digest_size*2
    return re.compile(rf'repo/\.git/objects/(?:[0-9a-f]{{2}}/[0-9a-f]{{{size-2}}}|'
                      rf'pack/pack-[0-9a-f]{{{size}}}\.(?:pack|idx|rev))')


def loose_object(data, oid, algo):
    # Nested repositories are not covered by the primary cat-file scan.
    # Keep corrupt, trailing and oversize encodings as raw bytes.
    inflater = zlib.decompressobj()
    try:
        raw = inflater.decompress(data, 128 << 20)
    except zlib.error:
        return data
    if (inflater.eof and not inflater.unused_data and not inflater.unconsumed_tail
            and hashlib.new(algo, raw).hexdigest() == oid):
        return 'loose', raw
    return data


def cache_tree(data, oid_size):
    """Keep raw bytes alongside decoded rows so malformed or reordered trees differ."""
    rows = []
    p = 0
    while p < len(data):
        nul = data.index(b'\0', p)
        end = data.index(b'\n', nul+1)
        count, children = map(int, data[nul+1:end].split())
        oid = data[end+1:end+1+oid_size] if count >= 0 else b''
        if count >= 0 and len(oid) != oid_size:
            raise ValueError('short cache-tree object ID')
        rows.append((data[p:nul], count, children, oid.hex()))
        p = end+1+len(oid)
    return tuple(rows), data


def fsmonitor(payload):
    # FSMN tokens contain timestamps or daemon IDs that differ between independent runs.
    version = int.from_bytes(payload[:4], 'big')
    if version == 1:
        end = 12
    elif version == 2:
        nul = payload.find(b'\0', 4)
        if nul <= 4:
            return payload
        end = nul + 1
    else:
        return payload
    if len(payload) < end+24 or int.from_bytes(payload[end:end+4], 'big') != len(payload)-end-4:
        return payload
    token = bytes(8) if version == 1 else b'<token>\0'
    return payload[:4] + token + payload[end:]


def index(data, root, algo):
    n = hashlib.new(algo).digest_size
    magic, version, count = struct.unpack_from('>4sII', data)
    if magic != b'DIRC' or version not in (2, 3, 4):
        raise ValueError('bad index header')
    result = {'version': version, 'checksum': hashlib.new(algo, data[:-n]).digest() == data[-n:]}
    p, name = 12, b''
    for i in range(count):
        start = p
        fields = struct.unpack_from('>10I', data, p)
        oid = data[p+40:p+40+n].hex()
        p += 40+n
        flags, = struct.unpack_from('>H', data, p)
        p += 2
        extra = None
        if flags & 0x4000:
            extra, = struct.unpack_from('>H', data, p)
            p += 2
        prefix = b''
        if version == 4:
            cut = 0
            while True:
                byte = data[p]
                p += 1
                cut = (cut << 7) + (byte & 127)
                if not byte & 128:
                    break
                cut += 1
            if cut > len(name):
                raise ValueError('bad index prefix')
            prefix = name[:len(name)-cut]
        end = data.index(b'\0', p)
        name = prefix + data[p:end]
        p = end+1 if version == 4 else start + ((end-start+8)//8)*8
        try:
            s = (root / os.fsdecode(name)).lstat()
            expected = (*divmod(s.st_ctime_ns, 10**9), *divmod(s.st_mtime_ns, 10**9),
                        s.st_dev, s.st_ino, s.st_mode, s.st_uid, s.st_gid, s.st_size)
        except (FileNotFoundError, NotADirectoryError):
            expected = (-1,)*10
        def classify(start, stop):
            actual = fields[start:stop]
            if actual == tuple(y & 0xffffffff for y in expected[start:stop]):
                return 'match'
            return 'stale' if any(actual) else 'zero'

        correspondence = (classify(0,2), classify(2,4), *(classify(j,j+1) for j in range(4,10)))
        result[i] = dict(path=name, stage=flags >> 12 & 3, flags=(flags, extra),
                         mode=oct(fields[6]), oid=oid, stat=correspondence, metadata=fields[7:])
    offset = p
    while p < len(data)-n:
        tag, length = struct.unpack_from('>4sI', data, p)
        payload = data[p+8:p+8+length]
        if tag == b'FSMN':
            payload = fsmonitor(payload)
        result['extension', offset, tag] = cache_tree(payload, n) if tag == b'TREE' else payload
        offset += 8+len(payload)
        p += 8+length
    if p != len(data)-n:
        raise ValueError('bad index length')
    return result


def objects(git, root, env):
    proc = subprocess.run([git, '--no-replace-objects', 'cat-file', '--batch-all-objects', '--batch'],
                          cwd=root, env=env, capture_output=True, timeout=30)
    if proc.returncode or proc.stderr:
        return {'error': (proc.returncode, proc.stdout, proc.stderr)}
    stream = io.BytesIO(proc.stdout)
    items = {}
    while header := stream.readline():
        oid, kind, size = header.split()
        items[oid] = kind, stream.read(int(size))
        if stream.read(1) != b'\n':
            raise ValueError('short object')
    return items


def references(git, root, env):
    # Keep the backing records too: enumeration alone misses unborn HEAD,
    # dangling symrefs and the old side of reflog entries.
    proc = subprocess.run([git, '--no-replace-objects', 'for-each-ref', '--include-root-refs',
                           '--format=%(refname)%00%(symref)%00%(objectname)%00%(*objectname)'],
                          cwd=root, env=env, capture_output=True, timeout=30)
    refs = {}
    for line in proc.stdout.split(b'\n'):
        if line:
            name, target, oid, peeled = line.split(b'\0')
            refs[name] = (target, oid, peeled)
    if proc.returncode or proc.stderr:
        refs['error'] = proc.returncode, proc.stderr.replace(os.fsencode(root.parent), b'<ROOT>')
    return refs


def snapshot(git, base, env, algo, raw=False, held=None):
    root = base / 'repo'
    storage = object_path(algo)
    suffix = hashlib.new(algo).digest_size*2-2
    nested_loose = re.compile(rf'.+/\.git/objects/([0-9a-f]{{2}})/([0-9a-f]{{{suffix}}})')
    links = {}
    result = {}
    if not raw:
        result['objects'] = objects(git, root, env)
        result['references'] = references(git, root, env)
    for path in base.rglob('*'):
        rel = str(path.relative_to(base))
        info = path.lstat()
        mode = info.st_mode
        if raw:
            # Same fixture before and after rejection: even a rewrite of the
            # same bytes or creation and removal of a lock is observable.
            result[rel, 'identity'] = (info.st_ino, info.st_mtime_ns, info.st_ctime_ns)
        if stat.S_ISDIR(mode):
            if raw or not FANOUT.fullmatch(rel):
                result[rel] = mode
            continue
        if path.is_symlink():
            result[rel] = mode, os.readlink(path)
            continue
        if not stat.S_ISREG(mode):
            result[rel] = mode
            continue
        if info.st_nlink > 1 and '/.git/' not in rel:
            links.setdefault((info.st_dev,info.st_ino),[]).append(rel)
        if not mode & 0o444:
            # Read through the descriptor retained before denying access.
            # chmod here would invalidate the cached ctime.
            if not held or path not in held or not os.path.samestat(path.stat(), os.fstat(held[path].fileno())):
                raise ValueError(f'unexpected unreadable file: {rel}')
            held[path].seek(0)
            result[rel] = mode, held[path].read()
            continue
        data = path.read_bytes()
        if not raw and rel.endswith('/.git'):
            data = data.replace(os.fsencode(base), b'<ROOT>')
        if not raw and '/.git/' in rel:
            if TEMP.search(rel):
                key = rel[:-6] + '<random>'
                result.setdefault(key, []).append((mode,data))
                result[key].sort()
                continue
            if storage.fullmatch(rel) and 'error' not in result['objects']:
                # Without its index a pack is invisible to batch-all-objects.
                # Do not hide abandoned pack components as storage choices.
                if path.parent.name != 'pack' or (path.with_suffix('.idx').is_file()
                                                   and path.with_suffix('.pack').is_file()):
                    continue
            if not rel.startswith('repo/.git/objects/') and (loose := nested_loose.fullmatch(rel)):
                result[rel] = mode, loose_object(data, ''.join(loose.groups()), algo)
                continue
            if '/reftable/' in rel:
                rel = TABLE.sub(rb'\1SALT.ref', rel.encode()).decode()
                if TABLE.fullmatch(os.fsencode(path.name)):
                    try:
                        data = table(data)
                        for key, value in data.items():
                            if key[0] == 'log' and value is not None:
                                message = value[-1].replace(os.fsencode(base), b'<ROOT>')
                                data[key] = (*value[:-1], message)
                    except (ValueError, IndexError, KeyError, struct.error, zlib.error):
                        # Preserve malformed tables byte for byte.
                        pass
                if path.name == 'tables.list':
                    data = TABLE.sub(rb'\1SALT.ref', data)
            if path.name == 'index' and data.startswith(b'DIRC'):
                tree = base / path.parent.name if path.parent.parent.name == 'worktrees' else root
                if path.parent.name == '.git':
                    tree = path.parent.parent
                elif path.parent.parent.name == 'modules':
                    tree = root / path.parent.name
                data = index(data, tree, algo)
            elif not rel.endswith('.ref'):
                data = data.replace(os.fsencode(base), b'<ROOT>')
        result[rel] = mode, data
    result['hardlinks'] = sorted(tuple(sorted(names)) for names in links.values())
    return result
