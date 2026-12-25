"""The state of everything below a directory, in a form that can be compared.

Each path has one line: its kind, mode, number of links, and the hash of its
contents. The contents of files that Git writes are parsed here, independently
of both implementations, and brought into a text form, so that a difference can
be read. What a normal form leaves out is listed in NORMALISED; everything that
is not mentioned there is compared byte for byte.
"""
import bisect, contextlib, hashlib, os, re, stat, struct, subprocess, sys, tempfile, time, zlib
from pathlib import Path

sys.path.insert(1, str(Path(__file__).resolve().parents[1]))
import packs
from packs import Corrupt, algorithm, checksum
from patterns import accepting

NORMALISED = {
    "index-stat": "Times, device, inode and owner of the entries of an index differ between runs. Each entry shows "
                  "instead whether they are those of the file in the work tree (and which are not), all zero, or whether "
                  "there is no file; the size stays. The bytes have these data and the hash of them, so no hash is kept.",
    "index-untracked": "The same data of the directories in the untracked cache; "
                       "of core.excludesFile only whether they are zero, and the size.",
    "index-fsmonitor": "The token of the fsmonitor extension contains times and process ids of the daemon.",
    "shared-index-name": "The name of a shared index is the hash of a file with stat data; it is replaced by that of "
                         "the normal form, also in the link extension.",
    "pack": "The choice of deltas and the order depend on threads and times. A pack is named after the set of its objects, "
            "which upstream's git verify-pack must find in it, and the bytes are compared separately (class layout).",
    "pack-index": "Likewise; the names of the objects are shown, and git verify-pack checks the offsets and CRCs.",
    "pack-order": "The bits of a bitmap, the reverse indexes and the pack numbers of a multi-pack-index follow the order in the packs. "
                  "packs.py checks each against the packs and the objects that were read, and shows for each stored bitmap the "
                  "commit and a digest of its objects; which bitmap is stored as the difference to which is in the class layout.",
    "midx-name": "Contains the names of packs, therefore likewise; so do the lines of multi-pack-index-chain.",
    "pack-mtimes": "Modification times of objects that were made during the run are shown as <now>.",
    "commit-graph": "Times of the run are shown as <now>, and offsets of such commits are only checked. The fanout and the order of "
                    "the names are only checked. The hash of the bytes is kept if nothing in the file depends on the run.",
    "reftable": "Likewise. Restart points, indexes and lists of blocks by object are only checked, and their number is shown.",
    "reflog-now": "Reflog entries that were made with the time of the clock are shown as <now>.",
    "object-name": "Commits and tags with the time of the clock or a signature, and what contains the name of such an "
                   "object, have other names in each run. They are shown under the hash of their contents with <now> "
                   "and <PGP SIGNATURE> or the like there and with such names for the others, everywhere where at least 7 digits "
                   "of the name appear. Those that agree in all this are shown once: whether there are two "
                   "depends on whether they were made in the same second. The compressed bytes are not compared for them.",
    "commented signature": "In the message of a merge the signature of a tag, which git fmt-merge-msg adds as a comment, with the time or "
                           "the key that the program names there.",
    "committed names": "In blobs the random part of the names .merge_file_XXXXXX and .merge_link_XXXXXX, and an index in its normal form, without the sizes, which can be 0 to mark an entry as racy.",
    "nonce": "That of a push certificate in an object, if its time is one of the run.",
    "push-certificate": "The fingerprint of the key that the test makes.",
    "pack-stream": "Packs with such objects in the input and output of programs are shown as the list of their "
                   "objects; for the others there with the hash of the compressed bytes.",
    "date": "Likewise blobs with nothing but the output of the program date, as <date>.",
    "trace": "Blobs that are a trace: the lines about the place of the program, which upstream only writes if it is built with RUNTIME_PREFIX.",
    "large blob": "Blobs above 1 MiB in packs are not read for this; if they had such names, that would be reported.",
    "loose-map": "The lines of loose-object-idx after the first one are sorted: upstream writes them in the order of "
                 "its hash table, ori sorted, and readers put them into a table.",
    "checkout-temporary": "The random part of the names .merge_file_XXXXXX and .merge_link_XXXXXX is replaced by the "
                          "hash of the contents and a number for those with the same contents.",
    "pack-temporary": "The random part of tmp_pack_XXXXXX and the like that are left after an error, as above.",
    "reftable-name": "The names of tables end in a random number; it is replaced by the hash of the normal form.",
    "loose-directory": "objects/XX is shown for the names above that begin with these digits.",
    "cut": "Of contents above 4 MiB the first 64 KiB are kept, and the hash of all, so that any difference is reported.",
    "not compared": "Modification times of files, which are those of the run, except through the index; extended attributes, "
                    "access lists and flags, which Git never sets and macOS adds by itself; the number of links of directories.",
}


def digest(data):
    return hashlib.sha1(data).hexdigest()


HEX_NAME = re.compile(rb"(?<![0-9a-f])(?:[0-9a-f]{2}/(?:[0-9a-f]{62}|[0-9a-f]{38})|[0-9a-f]{7,64})(?![0-9a-f])")


class Names:
    """The names of objects that differ between runs, and those that are shown instead."""
    def __init__(self):
        self.shown, self.sorted = {}, []

    def add(self, names):
        for name in names:
            if name not in self.shown:
                bisect.insort(self.sorted, name)
        self.shown.update(names)

    def full(self, name):
        """What the name or unambiguous abbreviation stands for, or None."""
        i = bisect.bisect_left(self.sorted, name)
        if i == len(self.sorted) or not self.sorted[i].startswith(name) or \
                name != self.sorted[i] and i + 1 < len(self.sorted) and self.sorted[i + 1].startswith(name):
            return None
        return self.sorted[i]

    def get(self, name):
        """For an abbreviation the same number of digits."""
        full = self.full(name)
        return self.shown[full][:len(name)] if full else name

    def replace(self, data):
        def shown(m):
            if m[0][2:3] == b"/":
                name = self.get((m[0][:2] + m[0][3:]).decode()).encode()
                return name[:2] + b"/" + name[2:]
            name = m[0].decode()
            # In the protocol the length of the packet can stand before it.
            size = 4 if len(name) in (44, 68) and self.full(name[4:]) else 0
            return (name[:size] + self.get(name[size:])).encode()
        return HEX_NAME.sub(shown, data) if self.shown else data


class Reader:
    def __init__(self, data, position=0):
        self.data, self.position = data, position

    def take(self, n):
        part = self.data[self.position:self.position + n]
        if len(part) != n:
            raise Corrupt("truncated")
        self.position += n
        return part

    def number(self, n):
        return int.from_bytes(self.take(n), "big")

    def until(self, byte):
        end = self.data.find(byte, self.position)
        if end < 0:
            raise Corrupt("unterminated")
        part = self.data[self.position:end]
        self.position = end + 1
        return part

    def offset_varint(self):
        """The encoding of offsets in packs, index v4 and reftables."""
        c = self.number(1)
        value = c & 127
        while c & 128:
            c = self.number(1)
            value = ((value + 1) << 7) | (c & 127)
        return value

    def rest(self):
        return self.data[self.position:]

    def __bool__(self):
        return self.position < len(self.data)


def show(name):
    return name.decode("utf-8", "backslashreplace").replace("\n", "\\n").replace("\t", "\\t")


# The index

STAT_FIELDS = "ctime", "mtime", "dev", "ino", "uid", "gid"


def time_field(ns):
    return ns // 10**9 & 0xffffffff, ns % 10**9


def stat_fields(st):
    return (time_field(st.st_ctime_ns), time_field(st.st_mtime_ns), st.st_dev & 0xffffffff, st.st_ino & 0xffffffff, st.st_uid, st.st_gid)


def index_tree(data):
    r, out = Reader(data), []

    def node(prefix):
        name = prefix + show(r.until(b"\0"))
        count, subtrees = map(int, r.until(b"\n").split())
        out.append(f"tree {name or '.'} {count} {r.take(node.rawsz).hex() if count >= 0 else '-'}")
        for _ in range(subtrees):
            node(name + "/")
    return r, out, node


def parse_untracked(data, rawsz, worktrees):
    def varint(r):
        return r.offset_varint()

    r = Reader(data)
    ident = r.take(varint(r))
    out = [f"untracked ident {show(ident)}"]

    def recorded(name):
        *fields, size = struct.unpack(">9I", r.take(36))
        return f"{recorded_stat(fields, name, worktrees)} size {size}"
    out.append(f"untracked stat of info/exclude {recorded(b'.git/info/exclude')}")
    *fields, size = struct.unpack(">9I", r.take(36))
    out.append(f"untracked stat of excludesfile {'set' if any(fields) else 'zero'} size {size}")
    out.append(f"untracked flags {r.number(4):x}")
    out.append(f"untracked {r.take(rawsz).hex()} {r.take(rawsz).hex()}")
    out.append(f"untracked exclude per dir {show(r.until(bytes(1)))}")
    dirs = varint(r) if r else 0
    if not dirs:
        return out
    names = []

    def directory(prefix):
        untracked, below = varint(r), varint(r)
        name = prefix + show(r.until(b"\0"))
        names.append((name, [show(r.until(b"\0")) for _ in range(untracked)]))
        for _ in range(below):
            directory(name + "/")
    directory("")
    if len(names) != dirs:
        raise Corrupt("the number of directories in the untracked cache")
    bitmaps = [ewah(r) for _ in range(3)]  # valid, check_only, sha1_valid
    stats = {i: recorded(os.fsencode(names[i][0].lstrip("/"))) for i in sorted(bitmaps[0])}
    oids = {i: r.take(rawsz).hex() for i in sorted(bitmaps[2])}
    out += [f"untracked dir {name!r} valid {stats.get(i)} check_only {i in bitmaps[1]} "
            f"exclude {oids.get(i)} {files}" for i, (name, files) in enumerate(names)]
    if r.rest() != b"\0":
        raise Corrupt("the end of the untracked cache")
    return out


def recorded_stat(fields, name, worktrees, size=0):
    """What the times, the inode and so on in an index are, by the file itself; a size may also be 0."""
    ctime, ctime_ns, mtime, mtime_ns, dev, ino, uid, gid = fields
    if not any(fields):
        return "zero"
    for worktree in worktrees:
        try:
            st = os.lstat(os.path.join(os.fsencode(worktree), name))
        except (OSError, ValueError):
            continue
        return "file" + "".join(f"-{k}" for k, x, y in zip(STAT_FIELDS, stat_fields(st), ((ctime, ctime_ns), (mtime, mtime_ns), dev, ino, uid, gid)) if x != y) \
            + ("-size" if size not in (0, st.st_size & 0xffffffff) else "")
    return "no file"


def ewah(r):
    bits, words = r.number(4), r.number(4)
    data = [r.number(8) for _ in range(words)]
    last, start = r.number(4), 0
    found, position, i = set(), 0, 0
    while i < words:
        marker, start = data[i], i
        i += 1
        run, literal = (marker >> 1) & 0xffffffff, marker >> 33
        if i + literal > words or marker & 1 and not run:
            raise Corrupt("words of a bitmap")
        if marker & 1:
            found.update(range(position, min(position + 64 * run, bits)))
        position += 64 * run
        for word in data[i:i + literal]:
            found.update(position + b for b in range(64) if word >> b & 1)
            position += 64
        i += literal
    if last != start or bits != max(found, default=-1) + 1 or position != (bits + 63) // 64 * 64:
        raise Corrupt("a bitmap")
    return found


def parse_index(data, worktrees, shared, marked=None):
    """`shared` maps the name of a shared index to that of its normal form. `marked` gets the entries whose size is 0 to mark
    them as racy, with the second of their file and whether the file has a CRLF, so that git add may convert it."""
    # The names of the objects have the length for which the end of the file is
    # its hash. With index.skipHash it is zero.
    for rawsz in 20, 32:
        if data[-rawsz:] == algorithm(rawsz)(data[:-rawsz]).digest():
            end = "valid"
            break
    else:
        end = "zero" if not any(data[-20:]) else "WRONG"
        rawsz = 32 if not any(data[-32:]) else 20
    r = Reader(data[:-rawsz], 4)
    version, count = r.number(4), r.number(4)
    out, name = [f"index version {version} entries {count} hash {end}"], b""
    starts = []
    for _ in range(count):
        start = r.position
        starts.append(start)
        fields = struct.unpack(">10I", r.take(40))
        mode, size, more = fields[6], fields[9], ""
        oid, flags = r.take(rawsz).hex(), r.number(2)
        extended = r.number(2) if flags & 0x4000 else 0
        if version == 4:
            strip = r.offset_varint()
            name, more = name[:len(name) - strip] + r.until(b"\0"), f" stripped {strip}"
        else:
            name = r.until(b"\0")
            if any(r.take((start - r.position) % 8)):
                raise Corrupt("padding")
        state = recorded_stat((*fields[:6], *fields[7:9]), name, worktrees if name else (), size)
        if marked is not None and not size and state == "file":
            for worktree in worktrees:
                try:
                    path = os.path.join(os.fsencode(worktree), name)
                    if (st := os.lstat(path)).st_size and stat.S_ISREG(st.st_mode):
                        marked[show(name)] = [st.st_mtime_ns // 10 ** 9, b"\r\n" in Path(os.fsdecode(path)).read_bytes()]
                    break
                except OSError:
                    continue
        out.append(f"{mode:06o} {oid} {flags >> 12 & 3} {show(name)}\tstat {state} size {size} "
                   f"valid {flags >> 15} extended {flags >> 14 & 1} flags {extended:04x} length {flags & 0xfff}{more}")
    entries_end, headers = r.position, b""
    while r:
        kind, body = r.take(4), Reader(r.take(r.number(4)))
        if kind == b"EOIE":
            offset, checksum = body.number(4), body.rest()
            out.append(f"EOIE offset {'valid' if offset == entries_end else 'WRONG'} "
                       f"hash {'valid' if checksum == algorithm(rawsz)(headers).digest() else 'WRONG'}")
        headers += kind + len(body.data).to_bytes(4, "big")
        if kind == b"TREE":
            body, lines, node = index_tree(body.data)
            node.rawsz = rawsz
            node("")
            out += lines
        elif kind == b"REUC":
            while body:
                path = show(body.until(b"\0"))
                modes = [int(body.until(b"\0"), 8) for _ in range(3)]
                out.append(f"resolved {path} " + " ".join(f"{m:o} {body.take(rawsz).hex()}" if m else "-" for m in modes))
        elif kind == b"link":
            base = body.take(rawsz).hex()
            bitmaps = [sorted(ewah(body)) for _ in range(2)] if body else []
            out.append(f"link {shared.get(base, base)} delete, replace {bitmaps}")
        elif kind == b"UNTR":
            out += parse_untracked(body.data, rawsz, worktrees)
        elif kind == b"FSMN":
            v = body.number(4)
            token = body.take(8) if v == 1 else body.until(b"\0")
            size, start = body.number(4), body.position
            shown, dirty = "<time>" if v == 1 else "<token>" if token else "", sorted(ewah(body))
            if size != body.position - start or body:
                raise Corrupt("the size of the fsmonitor bitmap")
            out.append(f"fsmonitor version {v} token {shown} dirty {dirty}")
        elif kind == b"IEOT":
            ieot, blocks = body.number(4), []
            while body:
                offset, number = body.number(4), body.number(4)
                blocks.append(f"{number} at {starts.index(offset) if offset in starts else 'WRONG'}")
            out.append(f"IEOT version {ieot} entries {', '.join(blocks)}")
        elif kind != b"EOIE":
            out.append(f"{show(kind)} {body.rest().hex()}")
    return "\n".join(out)


# Packs

def parse_pack(data, names):
    """The objects of a pack, or None if it is not a whole one."""
    rawsz = next((n for n in (20, 32) if algorithm(n)(data[:-n]).digest() == data[-n:]), None)
    if data[:4] != b"PACK" or not rawsz:
        return None
    r, out, shown = Reader(data[:-rawsz], 8), [], {}
    count = r.number(4)
    for _ in range(count):
        start = r.position
        c = r.number(1)
        kind, size, shift = c >> 4 & 7, c & 15, 4
        while c & 128:
            c = r.number(1)
            size, shift = size | (c & 127) << shift, shift + 7
        base = f" of {names.get(r.take(rawsz).hex())}" if kind == 7 else \
            f" of {shown.get(start - r.offset_varint(), 'an unknown one')}" if kind == 6 else ""
        inflate = zlib.decompressobj()
        content = inflate.decompress(r.rest())
        packed = r.rest()[:len(r.rest()) - len(inflate.unused_data)]
        r.position += len(packed)
        if base:
            shown[start] = name = f"delta {digest(content)}"
        else:
            kind = b"commit", b"tree", b"blob", b"tag"
            real = algorithm(rawsz)(b"%s %d\0" % (kind[(data[start] >> 4 & 7) - 1], size) + content).hexdigest()
            shown[start] = name = names.get(real)
            if name != real:
                out.append(f"{name}")
                continue
        out.append(f"{name}{base} size {size} compressed {digest(packed)}")
    return "\n".join([f"pack of {count} objects", *out]) + "\n"


def parse_graph(data, names, now):
    """A commit-graph. The positions of parents become names, except in a lower layer."""
    version, hash_version, chunks, bases = data[4:8]
    rawsz = 20 if hash_version == 1 else 32
    table = [(data[i:i + 4], int.from_bytes(data[i + 4:i + 12], "big")) for i in range(8, 8 + 12 * (chunks + 1), 12)]
    chunk = {k: data[a:b] for (k, a), (_, b) in zip(table, table[1:])}
    oids = [chunk[b"OIDL"][i:i + rawsz].hex() for i in range(0, len(chunk[b"OIDL"]), rawsz)]
    below = [chunk.get(b"BASE", b"")[i:i + rawsz].hex() for i in range(0, len(chunk.get(b"BASE", b"")), rawsz)]

    def numbers(name, size=4):
        return [int.from_bytes(chunk[name][i:i + size], "big") for i in range(0, len(chunk.get(name, b"")), size)]
    edges, offsets, blooms = numbers(b"EDGE"), numbers(b"GDA2"), numbers(b"BIDX")
    # With lower layers the positions begin after their commits, whose number is not in this file.
    positions = [struct.unpack_from(">II", chunk[b"CDAT"], i * (rawsz + 16) + rawsz) for i in range(len(oids))]

    def parent(p):
        return "-" if p == 0x70000000 else f"position {p}" if below else names.get(oids[p])
    lines, large = [], numbers(b"GDO2", 8)
    times = [int.from_bytes(chunk[b"CDAT"][i:i + 8], "big") & 0x3ffffffff for i in range(rawsz + 8, len(chunk[b"CDAT"]), rawsz + 16)]
    offsets = [large[o & 0x7fffffff] if o & 0x80000000 else o for o in offsets]
    for i, oid in enumerate(oids):
        start, (one, two) = i * (rawsz + 16), positions[i]
        parents = [one]
        if two & 0x80000000:
            for edge in edges[two & 0x7fffffff:]:
                parents.append(edge & 0x7fffffff)
                if edge & 0x80000000:
                    break
        else:
            parents.append(two)
        high = int.from_bytes(chunk[b"CDAT"][start + rawsz + 8:start + rawsz + 12], "big")
        line = f"{names.get(oid)} tree {names.get(chunk[b'CDAT'][start:start + rawsz].hex())} " \
               f"parents {' '.join(map(parent, parents))} generation {high >> 2} time {now(times[i])}"
        if offsets:
            # A commit made in the second of its parent has a later date in this sense.
            above = [times[p] + offsets[p] + 1 - times[i] for p in parents if p != 0x70000000 and not below]
            line += " offset " + (f"{offsets[i]}" if now(times[i]) != "<now>" or below else
                                  "as it must be" if offsets[i] == max([0, *above]) else "WRONG")
        if blooms:
            line += " paths " + chunk[b"BDAT"][12 + (blooms[i - 1] if i else 0):12 + blooms[i]].hex()
        lines.append(line)
    first = [int(oid[:2], 16) for oid in oids]
    good = numbers(b"OIDF") == [bisect.bisect_right(first, i) for i in range(256)] and oids == sorted(set(oids)) and table[-1] == (bytes(4), len(data) - rawsz) \
        and table[0][1] == 8 + 12 * (chunks + 1) and blooms == sorted(blooms) and (not blooms or blooms[-1] == len(chunk[b"BDAT"]) - 12)
    return "\n".join([f"commit-graph version {version} hash {hash_version} bases {bases} {below} fanout {packs.right(good)}", checksum(data, rawsz),
                      "chunks " + " ".join(f"{show(k)}" for k in chunk), "paths " + chunk.get(b"BDAT", b"")[:12].hex(),
                      *sorted(lines)])


# Reftables

def parse_reftable(data, now):
    version = data[4]
    r = Reader(data, 4)
    r.number(1)
    size, low, high = r.number(3), r.number(8), r.number(8)
    rawsz, header, footer = 20, 24, 68
    if version == 2:
        rawsz, header, footer = {b"sha1": 20, b"s256": 32}[r.take(4)], 28, 72
    out = [f"reftable version {version} block size {size} updates {low}-{high}"]
    position, end, blocks, objects, indexed = header, len(data) - footer, {}, {}, {}

    def string(r):
        return show(r.take(r.offset_varint()))
    while position < end:
        kind = data[position:position + 1]
        if kind == b"\0":
            position += 1
            continue
        length = int.from_bytes(data[position + 1:position + 4], "big")
        first = position == header
        start = 0 if first else position  # the first block includes the header
        if kind == b"g":
            inflate = zlib.decompressobj()
            block = data[start:position + 4] + inflate.decompress(data[position + 4:])
            following = len(data) - len(inflate.unused_data)
        else:
            block, following = data[start:start + length], start + length
        if following <= position or following > end or kind not in b"rgio":
            raise Corrupt("a block of a reftable")
        restarts = int.from_bytes(block[length - 2:length], "big")
        b, key, whole = Reader(block[:length - 2 - 3 * restarts], position - start + 4), b"", set()
        number = 0
        while b:
            place, number = b.position, number + 1
            prefix, more = b.offset_varint(), b.offset_varint()
            if prefix > len(key) or kind == b"i" and more & 7:
                raise Corrupt("a key of a reftable")
            key, value = key[:prefix] + b.take(more >> 3), more & 7
            if not prefix:
                whole.add(place)
            if kind == b"i":
                indexed[b.offset_varint()] = key
                continue
            if kind == b"o":
                value = value or b.offset_varint()
                places = [b.offset_varint() for _ in range(value)]
                indexed[key] = [sum(places[:i + 1]) for i in range(value)]
                continue
            if kind == b"r":
                line = f"ref {show(key)} at +{b.offset_varint()}"
                if value in (1, 2):
                    oids = [b.take(rawsz) for _ in range(value)]
                    for oid in oids:
                        objects.setdefault(oid, set()).add(start)
                    line += " " + " ".join(oid.hex() for oid in oids)
                elif value == 3:
                    line += " -> " + string(b)
                else:
                    line += " deleted"
            else:
                name, _, update = key.partition(b"\0")
                line = f"log {show(name)} {2**64 - 1 - int.from_bytes(update, 'big')}"
                if value:
                    line += f" {b.take(rawsz).hex()} {b.take(rawsz).hex()} {string(b)} <{string(b)}>"
                    line += f" {now(b.offset_varint())} {struct.unpack('>h', b.take(2))[0]} {string(b)}"
                else:
                    line += " deleted"
            out.append(line)
        # The last key of the block is that in the index, and only whole names can be found by a binary search.
        blocks[start] = key
        points = {int.from_bytes(block[i:i + 3], "big") for i in range(length - 2 - 3 * restarts, length - 2, 3)}
        out.append(f"block {show(kind)} of {number}, {restarts} restarts {packs.right(points <= whole and len(points) == restarts)}")
        position = following
    tail = data[end:]
    refs, *others = struct.unpack_from(">5Q", tail, header)
    out.append(f"footer {'as' if tail[:header] == data[:header] else 'NOT AS'} the header, checksum "
               f"{'valid' if zlib.crc32(tail[:-4]) == int.from_bytes(tail[-4:], 'big') else 'WRONG'}")
    # What refers to blocks; an object that is in too many of them has none.
    prefixes = {key: sorted(set().union(*(at for oid, at in objects.items() if oid.startswith(key)))) for key in indexed if isinstance(key, bytes)}
    good = all(blocks.get(k) == v if isinstance(k, int) else v in ([], prefixes[k]) for k, v in indexed.items()) \
        and (not prefixes or all(any(oid.startswith(key) for key in prefixes) for oid in objects))
    out.append(f"{len(indexed)} references to blocks {packs.right(good)}")
    out.append(f"blocks at {refs} {others}, objects abbreviated to {others[0] & 31}")
    return "\n".join(out)


REFLOG = re.compile(rb"(> )(\d+)( [+-]\d{4}(?:\t|$))", re.M)
SHARED = re.compile(r"sharedindex\.([0-9a-f]{40}|[0-9a-f]{64})$")
PACK = re.compile(r"(pack-[0-9a-f]{40,64})\.(\w+)$")
MIDX = re.compile(r"multi-pack-index-([0-9a-f]{40,64})\.(\w+)$")
TABLE = re.compile(r"(0x[0-9a-f]{12}-0x[0-9a-f]{12}-)[0-9a-f]{8}\.ref$")
TEMPORARY = re.compile(r"(.*/)?(\.merge_(file|link)|tmp_(pack|idx|rev|mtimes|bitmap|midx|obj|graph))_\w{6}$")
LOOSE = re.compile(r"objects/([0-9a-f]{2})/([0-9a-f]{38}|[0-9a-f]{62})$")


class Store:
    """Contents by hash, as files."""
    def __init__(self, directory):
        self.directory = Path(directory)
        self.directory.mkdir(parents=True, exist_ok=True)
        self.known, self.temporary = set(), {}

    def put(self, data):
        name = digest(data)
        if name not in self.known:
            self.known.add(name)
            path = self.directory / name[:2] / name[2:]
            if not path.exists():
                path.parent.mkdir(exist_ok=True)
                kept = data if len(data) <= 1 << 22 else data[:1 << 16] + f"\n<cut, {name}>\n".encode()
                temporary = path.with_name(f"{path.name}.{os.getpid()}")
                temporary.write_bytes(zlib.compress(kept, 1))
                temporary.rename(path)
        return name

    def replaced(self, name, names):
        """The contents with other names of objects; not written to the disk."""
        data = self.get(name)
        if (shown := names.replace(data)) == data:
            return name
        self.temporary[digest(shown)] = shown
        return digest(shown)

    def get(self, name):
        if name in self.temporary:
            return self.temporary[name]
        return zlib.decompress((self.directory / name[:2] / name[2:]).read_bytes())


SIGNATURE = re.compile(rb"-----BEGIN (PGP SIGNATURE|PGP MESSAGE|SSH SIGNATURE|SIGNED MESSAGE)-----\n(.*?)-----END \1-----", re.S)
DATE = re.compile(rb"(?:Mon|Tue|Wed|Thu|Fri|Sat|Sun) (?:Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec) [ \d]\d "
                  rb"\d\d:\d\d:\d\d \w+ \d{4}\n")
def signature(m):
    return b"<%s%s>" % (b"" if m[2].strip() else b"empty ", m[1])


# Upstream writes them only if it is built with RUNTIME_PREFIX; t3701 commits the file.
EXECUTABLE = re.compile(rb"^trace: resolved executable (?:path from Darwin stack|dir): /.*\n", re.M)
# The test makes the key. The nonce is not left out: with the same clock it is the same.
PUSHER = re.compile(rb"^(pusher )SHA256:[A-Za-z0-9+/]{43}(?= )", re.M)
# The nonce of a push certificate: the time, and a hash of that. git receive-pack checks it when it comes back.
NONCE = re.compile(rb"^nonce (\d+)-[0-9a-f]{40}$", re.M)
# git fmt-merge-msg puts the signature of a tag and what the program says of it into the message, as a comment
COMMENTED = re.compile(rb"^# -----BEGIN (PGP SIGNATURE|PGP MESSAGE|SSH SIGNATURE|SIGNED MESSAGE)-----\n(?:#.*\n)*?# -----END \1-----$", re.M)
SAID = re.compile(rb"^(# (?:gpg|gpgsm): Signature made ).+$|^(# Good \"git\" signature .*with \S+ key SHA256:)[A-Za-z0-9+/]{43}$", re.M)
MERGED = re.compile(rb"(?<=\.merge_file_)\w{6}\b|(?<=\.merge_link_)\w{6}\b")
STAT = re.compile(rb"(?<=\tstat )(?:zero|no file|file[-a-z]*)(?= size \d+ valid )")
AUTHOR = re.compile(rb"^( ?(?:author|committer|tagger) .*> )(\d+)(?= [+-]\d{4}$)", re.M)


for pattern in REFLOG, SIGNATURE, DATE, EXECUTABLE, PUSHER, NONCE, COMMENTED, SAID, MERGED, STAT, AUTHOR, HEX_NAME:
    accepting(pattern.pattern, pattern.flags, "snapshot.py")

GONE = FileNotFoundError, NotADirectoryError  # also if a directory above it has gone


class Snapshots:
    """`git` reads the objects in packs; it is not one of the programs under test."""
    def __init__(self, root, store, since, git):
        self.root, self.store, self.since, self.git = str(root), store, since, git
        self.cache, self.state, self.shared = {}, {}, {}
        self.names, self.seen, self.normal, self.directories = Names(), set(), {}, {}
        self.racy, self.usual, self.marked = [], None, {}
        # What packs.py checks bitmaps and indexes against; it is kept when the files go.
        self.objects, self.indexes, self.owners = packs.Objects(), {}, {}

    def loose_object(self, path):
        """(name, kind, contents) or None"""
        m = LOOSE.search(path)
        try:
            whole = zlib.decompress(Path(self.root, path).read_bytes())
        except (OSError, zlib.error):
            return None
        name, header = "".join(m.groups()), whole.partition(b"\0")[0]
        if algorithm(len(name) // 2)(whole).hexdigest() != name:
            return None
        return name, header.split()[0], whole[len(header) + 1:]

    def packed_objects(self, path, oids):
        """The same for a pack, but no blobs above 1 MB."""
        rawsz = len(oids[0]) // 2
        with tempfile.TemporaryDirectory() as d:
            env = {"PATH": "/usr/bin:/bin", "HOME": d, "GIT_CONFIG_NOSYSTEM": "1"}

            def git(*arguments, lines=()):
                return subprocess.run([self.git, "--git-dir", d + "/g", *arguments], input="\n".join(lines).encode(), env=env,
                                      capture_output=True).stdout
            git("init", "-q", "--bare", "--ref-format=files", f"--object-format={'sha1' if rawsz == 20 else 'sha256'}")
            os.makedirs(d + "/g/objects/pack", exist_ok=True)
            for suffix in "pack", "idx":
                os.symlink(os.path.join(self.root, path[:-3] + suffix), f"{d}/g/objects/pack/pack-{'1' * 40}.{suffix}")
            sizes = [line.split() for line in git("cat-file", "--batch-check", "--buffer", lines=oids).splitlines()]
            data = git("cat-file", "--batch", "--buffer",
                       lines=[s[0].decode() for s in sizes if len(s) == 3 and (s[1] != b"blob" or int(s[2]) <= 1 << 20)])
        for name, kind, size in (s for s in sizes if len(s) == 3 and s[1] == b"blob" and int(s[2]) > 1 << 20):
            self.objects.add(name.decode(), kind, None)
        position = 0
        while position < len(data):
            end = data.index(b"\n", position)
            name, kind, *size = data[position:end].split()
            if not size:
                return
            position = end + 1 + int(size[0])
            if algorithm(rawsz)(b"%s %s\0" % (kind, size[0]) + data[end + 1:position]).hexdigest() == name.decode():
                yield name.decode(), kind, data[end + 1:position]
            position += 1

    def name_objects(self, found):
        """Finds the names that new objects are shown with."""
        new = {}
        for path, st in found.items():
            if isinstance(st, str) or not stat.S_ISREG(st.st_mode):
                continue
            if m := LOOSE.search(path):
                if "".join(m.groups()) not in self.seen and (o := self.loose_object(path)):
                    new[o[0]] = o[1:]
            elif (m := PACK.match(path.rsplit("/", 1)[-1])) and m[2] == "idx" and (key := (path, st.st_ino, st.st_mtime_ns)) not in self.seen:
                self.seen.add(key)
                try:
                    oids = [oid.hex() for oid in packs.Pack(Path(self.root, path).read_bytes()).lexical]
                except (Corrupt, OSError, struct.error, IndexError):
                    continue
                if oids := [oid for oid in oids if oid not in self.seen]:
                    new.update((o[0], o[1:]) for o in self.packed_objects(path, oids))
        self.seen.update(new)
        for name, (kind, data) in new.items():
            self.objects.add(name, kind, data)
        if not self.names.shown and all(kind == b"tree" or kind == b"blob" and self.blob(data) == data or kind not in (b"tree", b"blob") and self.message(data) == data
                                        for kind, data in new.values()):
            return {}
        shown, done, todo = {}, set(), list(new)
        full = Names()  # finds the names for abbreviations
        full.add({name: name for name in new})
        while todo:
            name = todo[-1]
            kind, data = new[name]
            if name not in done:
                # First the objects whose names it contains.
                done.add(name)
                below = re.findall(rb"(?<!^)\0(.{%d})" % (len(name) // 2), data, re.S) if kind == b"tree" else HEX_NAME.findall(data)
                for n in below:
                    n = full.full(n.hex() if kind == b"tree" else n.replace(b"/", b"").decode())
                    if n in new and n not in done:
                        todo.append(n)
                if todo[-1] != name:
                    continue
            todo.pop()
            if name in shown:
                continue
            try:
                value = self.tree(data, len(name) // 2) if kind == b"tree" else \
                    self.names.replace(self.blob(data) if kind == b"blob" else self.message(data))
            except (Corrupt, ValueError):
                continue
            if value != data:
                self.normal[name] = whole = b"%s %d\0" % (kind, len(value)) + value
                shown[name] = algorithm(len(name) // 2)(whole).hexdigest()
                self.names.add({name: shown[name]})
        return shown

    def blob(self, data):
        """The output of the program date, a push certificate as message() does it, an index in its normal form, a trace
        without what depends on the build, and otherwise only without the random part of the names of temporary files."""
        if data.startswith(b"certificate version "):
            head, separator, rest = data.partition(b"\n\n")
            head = re.sub(rb"(?m)^(pusher .* )(\d+)(?= [+-]\d{4}$)", lambda m: m[1] + self.now(int(m[2])).encode(), head)
            head = NONCE.sub(lambda m: b"nonce <now>-<>" if self.now(int(m[1])) == "<now>" else m[0], head)
            return PUSHER.sub(rb"\1<>", head) + separator + SIGNATURE.sub(signature, rest)
        if data[:4] == b"DIRC" and len(data) >= 32:
            with contextlib.suppress(Corrupt, ValueError, IndexError, struct.error):
                # The size can be 0 to mark an entry as racy.
                return re.sub(r" size \d+ (?=valid )", " size <> ", parse_index(data, [], self.shared)).encode()
        return b"<date>\n" if len(data) == 29 and DATE.fullmatch(data) else EXECUTABLE.sub(b"", data) if data[:6] == b"trace:" else MERGED.sub(b"<>", data)

    def message(self, data):
        """A commit or tag without the time of the clock and signatures, also where they are comments."""
        head, separator, message = data.partition(b"\n\n")
        head = SIGNATURE.sub(signature, AUTHOR.sub(lambda m: m[1] + self.now(int(m[2])).encode(), head))
        # That of a tag is the end of the message.
        if head.startswith(b"object ") and (all_of_them := list(SIGNATURE.finditer(message))) and not message[all_of_them[-1].end():].strip():
            last = all_of_them[-1]
            message = message[:last.start()] + signature(last) + message[last.end():]
        elif COMMENTED.search(message):
            message = SAID.sub(lambda m: (m[1] or m[2]) + b"<>", COMMENTED.sub(rb"# <\1>", message))
        return head + separator + message

    def tree(self, data, rawsz):
        r, out = Reader(data), []
        while r:
            out += [r.until(b"\0"), b"\0", bytes.fromhex(self.names.get(r.take(rawsz).hex()))]
        return b"".join(out)

    def now(self, seconds):
        return "<now>" if self.since <= seconds <= self.until else str(seconds)

    def walk(self):
        """All paths with their status; directories that cannot be read are marked."""
        found, todo = {}, [""]
        while todo:
            directory = todo.pop()
            try:
                with os.scandir(os.path.join(self.root, directory)) as entries:
                    names = [e.name for e in entries]
            except OSError as e:
                if isinstance(e, GONE) and not os.path.lexists(os.path.join(self.root, directory)):
                    found.pop(directory, None)
                else:
                    found[directory + "/?"] = e.strerror
                continue
            for name in names:
                path = os.path.join(directory, name)
                try:
                    st = os.lstat(os.path.join(self.root, path))
                except GONE:
                    continue
                except OSError as e:
                    found[path] = e.strerror
                    continue
                found[path] = st
                if stat.S_ISDIR(st.st_mode):
                    todo.append(path)
        return found

    def contents(self, path, st):
        """(kind, normal form or None, bytes); an error of GONE if a process in the background has removed it."""
        try:
            data = Path(self.root, path).read_bytes()
        except OSError as e:
            if isinstance(e, GONE) and not os.path.lexists(os.path.join(self.root, path)):
                raise
            return "unreadable", None, e.strerror.encode()
        loose = LOOSE.search(path)
        try:
            if loose:
                whole = zlib.decompress(data)
                name = "".join(loose.groups())
                if algorithm(len(name) // 2)(whole).hexdigest() == name:
                    return "object", self.normal.get(name, whole[:whole.index(b"\0")]), data
            elif data[:4] == b"DIRC" and len(data) >= 32:
                return "index", parse_index(data, self.worktrees(path), self.shared, self.marked.setdefault(path, {})).encode(), data
            elif data[:4] == b"REFT":
                return "reftable", parse_reftable(data, self.now).encode(), data
            elif data[:4] == b"MIDX":
                rawsz = 20 if data[5] == 1 else 32
                if data[-rawsz:] not in self.owners:
                    raise Corrupt("multi-pack-index")
                return "midx", packs.layer_text(self.owners[data[-rawsz:]], self.names).encode(), data
            elif data[:4] == b"BITM":
                return "bitmap", packs.parse_bitmap(data, self.owners, self.objects, self.names).encode(), data
            elif data[:4] == b"RIDX":
                return "rev", packs.parse_reverse(data, self.owners, 20 if data[8:12] == b"\0\0\0\1" else 32).encode(), data
            elif data[:4] == b"CGPH":
                return "commit-graph", parse_graph(data, self.names, self.now).encode(), data
            elif data[:4] == b"MTME":
                times = struct.unpack_from(f">{(len(data) - 12) // 4}I", data, 12)
                rawsz = 20 if data[8:12] == b"\0\0\0\1" else 32
                times = times[:len(times) - 2 * rawsz // 4]
                text = f"{' '.join(map(self.now, times))}\npack {data[-2 * rawsz:-rawsz].hex()}\n{checksum(data, rawsz)}"
                return "mtimes", text.encode(), data
            elif path.endswith("objects/loose-object-idx"):
                first, *rest = data.splitlines(keepends=True)
                # The other name of an object whose name differs between runs does so, too.
                rest = [re.sub(rb"^([0-9a-f]+) [0-9a-f]+$", rb"\1 <>", line, flags=re.M) if self.names.full(line.split()[0].decode()) else line for line in rest]
                return "loose-map", b"".join([first, *sorted(rest)]), data
            elif "logs/" in path:
                return "reflog", REFLOG.sub(lambda m: m[1] + self.now(int(m[2])).encode() + m[3], data), data
        except (Corrupt, ValueError, IndexError, KeyError, zlib.error, struct.error) as e:
            return f"corrupt({type(e).__name__})", None, data
        return "file", None, data

    def worktrees(self, path):
        """Directories to which the names in an index may belong."""
        gitdir = Path(self.root, path).parent
        found = [gitdir.parent]
        for file, up in ("gitdir", 1), ("config", 0):
            try:
                text = (gitdir / file).read_text(errors="replace")
            except OSError:
                continue
            if up:
                found.insert(0, Path(text.strip()).parent)
            elif m := re.search(r"^\s*worktree = (.*)$", text, re.M):
                found.insert(0, gitdir / m[1])
        return [*found, Path(self.root)]

    def name_files(self, found):
        """Normal names of packs and shared indexes, by their real names. Returns names for packs
        that differ because those of their objects do."""
        self.packs, self.shared, shown = {}, {}, {}
        for path, st in found.items():
            base = path.rsplit("/", 1)[-1]
            if isinstance(st, str) or not stat.S_ISREG(st.st_mode):
                continue
            key = path, st.st_ino, st.st_mtime_ns, st.st_size
            if (m := PACK.match(base)) and m[2] == "idx":
                if key not in self.cache:
                    try:
                        pack = packs.Pack(Path(self.root, path).read_bytes())
                        self.indexes[m[1]] = self.owners[pack.checksum] = pack
                        oids = [oid.hex() for oid in pack.lexical]
                        text = "\n".join(sorted(map(self.names.get, oids))).encode()
                        self.cache[key] = "pack-{" + digest(text)[:16] + "}", text
                        if any(oid in self.names.shown for oid in oids):
                            shown[m[1][5:]] = digest(text).ljust(len(m[1]) - 5, "0")
                    except (Corrupt, OSError, struct.error, IndexError):
                        self.cache[key] = m[1], b"corrupt"
                self.packs[m[1]] = self.cache[key][0]
            elif base.endswith(".idx") and key not in self.cache:  # tests give them other names
                self.cache[key] = None
                try:
                    pack = packs.Pack(Path(self.root, path).read_bytes())
                    self.indexes[base[:-4]] = self.owners[pack.checksum] = pack
                except (Corrupt, OSError, struct.error, IndexError):
                    pass
            elif m := SHARED.match(base):
                if key not in self.cache:
                    try:
                        self.cache[key] = digest(STAT.sub(b"<>", self.contents(path, st)[1] or b""))
                    except GONE:
                        continue
                self.shared[m[1]] = "{" + self.cache[key][:16] + "}"
        self.names.add(shown)
        for path, st in found.items():
            if not isinstance(st, str) and stat.S_ISREG(st.st_mode) and re.search(r"(^|/)multi-pack-index(-[0-9a-f]{40,64}\.midx)?$", path):
                self.layer(path, (path, st.st_ino, st.st_mtime_ns, st.st_size, "layer"))
        return shown

    def layer(self, path, key=None):
        """Reads a multi-pack-index with those below it, for what refers to it."""
        if key in self.cache:
            return self.cache[key]
        layer = None
        try:
            data, directory = Path(self.root, path).read_bytes(), Path(self.root, path).parent
            rawsz = 20 if data[5] == 1 else 32
            if data[:4] == b"MIDX" and checksum(data, rawsz).endswith("valid"):
                below, name = None, data[-rawsz:].hex()
                if path.endswith(".midx"):
                    try:
                        chain = (directory / "multi-pack-index-chain").read_text().split()
                    except OSError:
                        chain = []

                    def of(other):
                        return self.owners.get(bytes.fromhex(other)) or self.layer(f"{path.rpartition('/')[0]}/multi-pack-index-{other}.midx")
                    if name not in chain:
                        # The file does not name its base. Its positions begin after the objects of that; Layer checks them.
                        first = packs.first_position(data)
                        below = next((layer for other in reversed(chain) if (layer := of(other)) and len(layer.lexical) == first), None) if first else None
                    elif n := chain.index(name):
                        below = of(chain[n - 1])
                try:
                    reverse = (directory / f"multi-pack-index-{name}.rev").read_bytes()
                except OSError:
                    reverse = None
                layer = self.owners[data[-rawsz:]] = packs.Layer(data, below, reverse, self.indexes, self.packs)
        except (Corrupt, OSError, ValueError, IndexError, KeyError, struct.error):
            pass
        if key:
            self.cache[key] = layer
        return layer

    def fanout(self, path, found):
        """The names that a directory is shown with. An empty one keeps those that it had."""
        if not re.search(r"(^|/)objects/[0-9a-f]{2}$", path) or not self.names.shown:
            return [path]
        names = {self.names.replace(other[-n:].encode()).decode()[:2] for other in found if other.startswith(path + "/")
                 and (n := 65 if len(other) - len(path) == 63 else 41)}
        if names:
            self.directories[path] = [path[:-2] + name for name in sorted(names)]
        return self.directories.get(path, [path])

    def take(self):
        """The changes since the last call: (new lines by path, removed paths, new names of objects, racy entries of
        each new index, see parse_index())."""
        self.marked = {}
        self.until = int(time.time()) + 1
        if os.path.isdir(self.root):
            root = os.stat(self.root)
            self.usual = root.st_uid, root.st_gid
        # A file that changed shortly before it was read can change again without another time: those of Linux
        # go on in steps of up to 10 ms. It is read again.
        for key in self.racy:
            self.cache.pop(key, None)
            self.seen.discard(key)
        safe = time.time_ns() - 50_000_000
        found = self.walk()
        self.racy = [key[:n] + more for path, st in found.items() if not isinstance(st, str) and st.st_ctime_ns >= safe
                     for key in [(path, st.st_ino, st.st_mtime_ns, st.st_ctime_ns, st.st_size)]
                     for n, more in ((5, ()), (3, ()), (3, key[4:]))]
        names = self.name_objects(found)
        names |= self.name_files(found)
        new = {}
        for path, st in found.items():
            if isinstance(st, str):
                new[path] = st
                continue
            mode, kind = stat.S_IMODE(st.st_mode), stat.S_IFMT(st.st_mode)
            if kind == stat.S_IFDIR:
                # Those of loose objects have the first digits of their shown names.
                for shown in self.fanout(path, found):
                    new[shown + "/"] = f"dir {mode:o}" + self.owner(st)
            elif kind == stat.S_IFLNK:
                try:
                    new[path] = "link " + os.readlink(os.path.join(self.root, path))
                except GONE:
                    continue
            elif kind != stat.S_IFREG:
                new[path] = f"special {kind:o} {mode:o}"
            else:
                key = path, st.st_ino, st.st_mtime_ns, st.st_ctime_ns, st.st_size
                # What an index is compared with, the files in the work tree, can change without it.
                if (old := self.cache.get(key)) is None or old[1].startswith("index "):
                    marks = self.marked.get(path)
                    try:
                        self.cache[key] = self.file(path, st)
                    except GONE:
                        continue
                    if old:  # the marks are those of the time when it was written
                        self.marked[path] = marks
                name, line, raw = self.cache[key]
                if TEMPORARY.match(path):
                    name = f"{path[:-6]}{{{line.split()[1][:16]}}}"
                    name += f" {sum(other.startswith(name) for other in new)}"
                new[name] = f"{line} {mode:o} links {st.st_nlink}" + self.owner(st) + (f" | {raw}" if raw else "")
        changed = {p: line for p, line in new.items() if self.state.get(p) != line}
        removed = [p for p in self.state if p not in new]
        self.state = new
        return changed, removed, names, {path: entries for path, entries in self.marked.items() if entries}

    def owner(self, st):
        """Only if it is not that of the trash directory."""
        return "" if (st.st_uid, st.st_gid) == self.usual else f" owner {st.st_uid} {st.st_gid}"

    def verified(self, path, pack):
        """Whether the objects in a pack are those of its index."""
        with tempfile.TemporaryDirectory() as d:
            p = subprocess.run([self.git, "verify-pack", f"--object-format={'sha1' if len(pack.checksum) == 20 else 'sha256'}", os.path.join(self.root, path)],
                               cwd=d, env={"PATH": "/usr/bin:/bin", "HOME": d, "GIT_CONFIG_NOSYSTEM": "1"}, capture_output=True)
        return "right" if p.returncode == 0 else "WRONG"

    def file(self, path, st):
        """Normal name, contents, and the hash of the bytes if they are not the same."""
        kind, normal, data = self.contents(path, st)
        directory, slash, base = path.rpartition("/")
        directory += slash
        raw, copy = "", ".bak" if base.endswith(".bak") else ""
        base = base.removesuffix(copy)
        if (m := PACK.match(base)) and m[1] in self.packs:
            base = f"{self.packs[m[1]]}.{m[2]}"
            if m[2] == "idx" and m[1] in self.indexes:
                kind, normal = "idx", next(v[1] for v in self.cache.values() if isinstance(v, tuple) and v[0] == self.packs[m[1]])
            elif m[2] == "pack" and not copy and m[1] in self.indexes:
                kind, normal = "pack", self.verified(path, self.indexes[m[1]]).encode()
        elif m := SHARED.match(base):
            base = "sharedindex." + self.shared[m[1]]
        elif m := MIDX.match(base):
            if m[2] == "midx":
                base = "multi-pack-index-{" + digest(normal or data)[:16] + "}.midx"
            else:
                # Of layers there are several.
                layer = self.owners.get(bytes.fromhex(m[1])) if directory.endswith("multi-pack-index.d/") else None
                base = "multi-pack-index-{" + (packs.digest([packs.layer_text(layer, self.names)])[:16] if layer else "") + "}." + m[2]
        elif m := TABLE.match(base):
            base = m[1] + "{" + digest(normal or data)[:16] + "}.ref"
        elif base == "tables.list":
            names = []
            for name in data.decode(errors="replace").splitlines():
                try:
                    part, text, whole = self.contents(directory + name, None)
                    names.append(TABLE.sub(lambda m: m[1] + "{" + digest(text or whole)[:16] + "}.ref", name))
                except OSError:
                    names.append(TABLE.sub(r"\1{missing}.ref", name))
            normal = "\n".join(names).encode()
        elif base == "multi-pack-index-chain":
            layers = [self.owners.get(bytes.fromhex(name)) if re.fullmatch("([0-9a-f]{2})+", name) else None for name in data.decode(errors="replace").splitlines()]
            normal, raw = "\n".join(packs.digest([packs.layer_text(layer, self.names)]) if layer else "not known" for layer in layers).encode(), digest(data)
        elif m := LOOSE.search(path):
            directory, base = path[:m.start()], self.names.replace(m[0].encode()).decode()
        if kind == "object" and directory + base == path or kind in ("reftable", "mtimes", "commit-graph") \
                and b"<now>" not in normal and self.names.replace(normal) == normal:
            # Nothing in it depends on the run.
            raw = digest(data)
        if kind in ("pack", "idx", "rev", "bitmap", "midx"):  # the order of the objects and the deltas
            raw = digest(data)
        return directory + base + copy, f"{kind} {self.store.put(data if normal is None else normal)}", raw
