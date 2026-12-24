"""Pack indexes, reverse indexes, multi-pack-indexes and bitmaps, read without git.

Their bytes depend on deltas, on threads and on the times of packs. What they say is checked here instead: a
bitmap against the objects that can be reached according to the objects themselves, everything else against the
pack indexes. The normal forms do not depend on the order of the objects in packs.
"""
import hashlib, re, struct


class Corrupt(Exception):
    pass


def algorithm(size):
    return hashlib.sha1 if size == 20 else hashlib.sha256


def digest(lines):
    return hashlib.sha1("\n".join(lines).encode()).hexdigest()


def right(good):
    return "right" if good else "WRONG"


def checksum(data, rawsz):
    return "checksum " + ("valid" if algorithm(rawsz)(data[:-rawsz]).digest() == data[-rawsz:] else "WRONG")


def numbers(data, size=4):
    return list(struct.unpack(f">{len(data) // size}{'I' if size == 4 else 'Q'}", data[:len(data) // size * size]))


class Objects:
    """The kinds of objects and what they point to; filled with what is read of them, never from an index."""
    def __init__(self):
        self.links = {}

    def add(self, name, kind, data):
        rawsz = len(name) // 2
        below = []
        if data is None:  # too large to be read
            pass
        elif kind in (b"commit", b"tag"):
            pattern = rb"(?:tree|parent|object) ([0-9a-f]{%d})$" % (2 * rawsz)
            below = [bytes.fromhex(m[1].decode()) for line in data.partition(b"\n\n")[0].split(b"\n") if (m := re.match(pattern, line))]
        elif kind == b"tree":
            position = 0
            while position < len(data):
                end = data.find(b"\0", position)
                if end < 0:  # a damaged tree
                    break
                if not data.startswith(b"160000 ", position):
                    below.append(data[end + 1:end + 1 + rawsz])
                position = end + 1 + rawsz
        self.links[bytes.fromhex(name)] = kind, below


class Pack:
    """An index of a pack, version 2."""
    def __init__(self, data):
        if data[:4] != b"\xfftOc":
            raise Corrupt("pack index version")
        count = numbers(data[8:1032])[-1]
        for rawsz in 20, 32:
            table = 1032 + count * (rawsz + 8)
            if table <= len(data) - 2 * rawsz and (len(data) - 2 * rawsz - table) % 8 == 0 and checksum(data, rawsz).endswith("valid"):
                break
        else:
            raise Corrupt("pack index")
        self.lexical = [data[i:i + rawsz] for i in range(1032, 1032 + count * rawsz, rawsz)]
        large = numbers(data[table:-2 * rawsz], 8)
        self.offsets = [large[o & 0x7fffffff] if o >> 31 else o for o in numbers(data[table - 4 * count:table])]
        self.where = dict(zip(self.lexical, self.offsets))
        self.checksum = data[-2 * rawsz:-rawsz]
        self.order = sorted(range(count), key=self.offsets.__getitem__)
        self.bits = [self.lexical[i] for i in self.order]


class Layer:
    """A multi-pack-index; `below` is the one that it is based on. `reverse` is its .rev file, `packs` has the
    indexes by the names of packs, `shown` the names they are shown with."""
    def __init__(self, data, below, reverse, packs, shown):
        version, oid_version, chunks, bases = data[4:8]
        npacks, = struct.unpack_from(">I", data, 8)
        table = [(data[i:i + 4], int.from_bytes(data[i + 4:i + 12], "big")) for i in range(12, 12 + 12 * (chunks + 1), 12)]
        rawsz = 20 if oid_version == 1 else 32
        chunk = {k: data[a:b] for (k, a), (_, b) in zip(table, table[1:])}
        names = [name.decode("utf-8", "backslashreplace").removesuffix(".idx") for name in chunk[b"PNAM"].split(b"\0") if name]
        own = [chunk[b"OIDL"][i:i + rawsz] for i in range(0, len(chunk[b"OIDL"]), rawsz)]
        first = len(below.lexical) if below else 0  # positions count from the lowest one, packs do not
        places, large = numbers(chunk[b"OOFF"]), numbers(chunk.get(b"LOFF", b""), 8)
        pack = places[::2]
        offsets = [large[o & 0x7fffffff] if b"LOFF" in chunk and o >> 31 else o for o in places[1::2]]
        self.checksum = data[-rawsz:]
        self.lexical = (below.lexical if below else []) + own
        fanout = [0] * 256
        for oid in own:
            fanout[oid[0]] += 1
        for i in range(1, 256):
            fanout[i] += fanout[i - 1]
        known = [packs.get(name) for name in names]
        order = numbers(chunk[b"RIDX"]) if b"RIDX" in chunk else numbers(reverse[12:-2 * rawsz]) if reverse else None
        lines = [f"midx version {version} hash {oid_version} bases {bases} packs {npacks} above {first} objects",
                 "chunks " + " ".join(sorted(k.decode("latin-1") for k in chunk)), checksum(data, rawsz),
                 f"objects {right(table[-1] == (b"\0\0\0\0", len(data) - rawsz) and numbers(chunk[b'OIDF']) == fanout and own == sorted(set(own)) and len(pack) == len(own) and npacks == len(names))}",
                 f"offsets {right(all(known[p] is None or known[p].where.get(oid) == offset for oid, p, offset in zip(own, pack, offsets)))}"
                 + (f", {known.count(None)} packs not known" if None in known else "")]
        self.bits = None
        if order is not None:
            local = [i - first for i in order]
            good = sorted(local) == list(range(len(own)))
            if good and own:
                preferred = pack[local[0]]
                good = local == sorted(local, key=lambda i: (pack[i] != preferred, pack[i], offsets[i]))
            lines.append(f"reverse index {right(good)}" + ("" if b"RIDX" in chunk else " in a file"))
            if good and (not below or below.bits is not None):
                self.bits = (below.bits if below else []) + [own[i] for i in local]
            if b"BTMP" in chunk:
                table, wanted = numbers(chunk[b"BTMP"]), []
                for p in range(len(names)):
                    where = [n for n, i in enumerate(local) if pack[i] == p] if good else []
                    wanted += [first + where[0], len(where)] if where else [0, 0]
                lines.append(f"places of packs in the bitmap {right(good and table == wanted)}")
        self.lines = lines, sorted(shown.get(name, name) for name in names), \
            [(oid.hex(), shown.get(names[p], names[p])) for oid, p in zip(own, pack)]


def first_position(data):
    """The lowest position in the reverse index of a multi-pack-index: the number of objects below it."""
    table = [(data[i:i + 4], int.from_bytes(data[i + 4:i + 12], "big")) for i in range(12, 12 + 12 * (data[6] + 1), 12)]
    return next((min(numbers(data[a:b]), default=0) for (k, a), (_, b) in zip(table, table[1:]) if k == b"RIDX"), 0)


def layer_text(layer, names):
    head, packs, objects = layer.lines
    return "\n".join([*head, *packs, *sorted(f"{names.get(oid)} {pack}" for oid, pack in objects)])


def parse_reverse(data, owners, rawsz):
    """A .rev file; owners are the packs and multi-pack-indexes by their checksums."""
    owner = owners.get(data[-2 * rawsz:-rawsz])
    if owner is None:
        raise Corrupt("the checksum of no pack")
    order = numbers(data[12:-2 * rawsz])
    good = [owner.lexical[i] if i < len(owner.lexical) else None for i in order] == (owner.bits or [])[-len(order) or None:] and data[4:8] == b"\0\0\0\1" \
        and data[8:12] == (b"\0\0\0\1" if rawsz == 20 else b"\0\0\0\2")
    return f"reverse index of {len(order)} objects {right(good)}\n{checksum(data, rawsz)}"


class Bits:
    """Reads bitmaps as numbers."""
    def __init__(self, data, position):
        self.data, self.position = data, position

    def number(self, size):
        end = self.position + size
        if end > len(self.data):
            raise Corrupt("truncated")
        value = int.from_bytes(self.data[self.position:end], "big")
        self.position = end
        return value

    def ewah(self, exact=False):
        """C counts the bits of whole words, but for the types those up to the last one that is set."""
        bits, words = self.number(4), self.number(4)
        data = [self.number(8) for _ in range(words)]
        last, i, parts, marker = self.number(4), 0, [], 0
        while i < words:
            marker, word = i, data[i]
            run, literal = word >> 1 & 0xffffffff, word >> 33
            if run > bits // 64 + 1 or i + 1 + literal > words or word & 1 and not run:
                raise Corrupt("words of a bitmap")
            parts += [(b"\xff" if word & 1 else b"\0") * 8 * run, *(w.to_bytes(8, "little") for w in data[i + 1:i + 1 + literal])]
            i += 1 + literal
        if last != marker:
            raise Corrupt("last marker of a bitmap")
        whole = b"".join(parts)
        value = int.from_bytes(whole, "little")
        if bits != (value.bit_length() if exact else 8 * len(whole)):
            raise Corrupt("the number of bits in a bitmap")
        return value


def reachable(owner, objects):
    """A function that gives the bits of what can be reached from an object, and whether all of it is known."""
    if not hasattr(owner, "place"):
        owner.place, owner.reached = {oid: 1 << i for i, oid in enumerate(owner.bits)}, {}
    place, reached = owner.place, owner.reached

    def of(start):
        todo = [start]
        while todo:
            oid = todo[-1]
            if oid in reached:
                todo.pop()
                continue
            kind, below = objects.links.get(oid, (None, ()))
            if missing := [b for b in below if b not in reached]:
                todo += missing
                continue
            value, whole = place.get(oid, 0), kind is not None and oid in place
            for b in below:
                value |= reached[b][0]
                whole &= reached[b][1]
            reached[oid] = value, whole
            todo.pop()
        return reached[start]
    return of


OPTIONS = {1: "full-dag", 4: "hash-cache", 16: "lookup-table", 32: "pseudo-merges"}


def parse_bitmap(data, owners, objects, names):
    # Tests damage the checksum of the pack or multi-pack-index that it names; the rest is checked all the same.
    found = {(n, name) for n in (20, 32) for name in owners if len(name) == n and data[12 + n // 2:12 + n] == name[n // 2:]}
    if len(found) != 1:
        raise Corrupt("the checksum of its pack or multi-pack-index")
    (rawsz, name), = found
    owner, damaged = owners[name], [i + 1 for i in range(rawsz) if data[12 + i] != name[i]]
    if owner.bits is None:
        raise Corrupt("without a reverse index")
    version, options, count = struct.unpack_from(">HHI", data, 4)
    r, total = Bits(data, 12 + rawsz), len(owner.bits)
    of = reachable(owner, objects)

    def shown(value):
        return sorted(names.get(owner.bits[i].hex()) for i in range(total) if value >> i & 1)

    def judged(value, wanted, whole):
        if value == wanted:
            return "right" if whole else "right as far as the objects are known"
        return f"WRONG without {digest(shown(wanted & ~value))} and with {digest(shown(value & ~wanted))}" if value >> total == 0 else "WRONG beyond the objects"
    own = len(owner.order) if isinstance(owner, Pack) else len(owner.lines[2])
    kinds = dict.fromkeys((b"commit", b"tree", b"blob", b"tag"), 0)
    unknown = 0
    for i, oid in enumerate(owner.bits[total - own:], total - own):  # a type is only given for the objects of this layer
        kind = objects.links.get(oid, (None,))[0]
        if kind is None:
            unknown += 1
        else:
            kinds[kind] |= 1 << i
    types = [r.ewah(exact=True) for _ in range(4)]
    union = 0
    for t in types:
        union |= t
    good = union == (1 << total) - (1 << total - own) and sum(t.bit_count() for t in types) == own and \
        (types == list(kinds.values()) if not unknown else all(k & ~t == 0 for k, t in zip(kinds.values(), types)))
    lines = [f"bitmap version {version} options {' '.join(OPTIONS.get(1 << i, str(1 << i)) for i in range(16) if options >> i & 1)} of "
             + ("a pack" if isinstance(owner, Pack) else "a multi-pack-index") + f" with {total} objects {digest(sorted(names.get(o.hex()) for o in owner.lexical))}",
             checksum(data, rawsz) + (f", names it as {data[12:12 + damaged[-1]].hex()}..." if damaged else ""), f"types {right(good)}" + (f", {unknown} objects not known" if unknown else "")]
    entries, found = [], []
    for i in range(count):
        offset, position, xor, flags, value = r.position, r.number(4), r.number(1), r.number(1), r.ewah()
        if xor > min(i, 160) or position >= total:
            raise Corrupt("an entry of a bitmap")
        if xor:
            value ^= entries[i - xor][3]
        entries.append((position, offset, xor, value))
        oid = owner.lexical[position]
        found.append(f"commit {names.get(oid.hex())} flags {flags} {value.bit_count()} objects {judged(value, *of(oid))}")
    end = len(data) - rawsz
    if options & 4:
        end -= 4 * own
        hashes = [f"{names.get(oid.hex())} {h:08x}" for oid, h in zip(owner.lexical[-own:], numbers(data[end:end + 4 * own]))]
        lines.append(f"name hashes of {own} objects {digest(sorted(hashes))}")
    if options & 16:
        end -= 16 * count
        order = sorted(range(count), key=lambda i: entries[i][0])
        rows = {i: n for n, i in enumerate(order)}
        wanted = b"".join(struct.pack(">IQI", entries[i][0], entries[i][1], rows[i - entries[i][2]] if entries[i][2] else 0xffffffff) for i in order)
        lines.append(f"lookup table {right(data[end:end + 16 * count] == wanted)}")
    if options & 32:
        begin, merges, members = r.position, {}, {}
        merged, singles, table, size = struct.unpack_from(">IIQQ", data, end - 24)
        places = numbers(data[end - 24 - 8 * merged:end - 24], 8)
        if table > len(data) or any(place > len(data) for place in places):
            raise Corrupt("pseudo-merges outside the file")
        for offset in places:
            b = Bits(data, offset)
            commits, value = b.ewah(), b.ewah()
            wanted, whole = 0, True
            for i in range(total):
                if commits >> i & 1:
                    reached, known = of(owner.bits[i])
                    wanted, whole = wanted | reached, whole and known
                    members.setdefault(i, []).append(offset)
            found.append(f"pseudo-merge of {commits.bit_count()} commits {digest(shown(commits))} {value.bit_count()} objects {judged(value, wanted, whole)}")
        good, row, extended, listed = size == end - begin and singles == len(members), begin + table, begin + table + 12 * len(members), []
        for i, its in sorted(members.items()):
            position, offset = struct.unpack_from(">IQ", data, row)
            if offset >> 63:
                size = int.from_bytes(data[extended:extended + 4], "big")
                offsets = numbers(data[extended + 4:extended + 4 + 8 * size], 8)
                good &= offset & ~(1 << 63) == extended and size > 1
                extended += 4 + 8 * size
            else:
                offsets = [offset]
            good, row = good and position == i and set(offsets) == set(its), row + 12
            # A commit with two refs is there twice, also for the same pseudo-merge.
            listed.append(f"{names.get(owner.bits[i].hex())} {len(offsets)}")
        good &= extended == end - 24 - 8 * merged
        lines.append(f"table of pseudo-merges {right(good)} {digest(sorted(listed))}")
        end = begin
    if r.position != end:
        raise Corrupt("the length of a bitmap")
    return "\n".join([*lines, f"{count} commits", *sorted(found)])
