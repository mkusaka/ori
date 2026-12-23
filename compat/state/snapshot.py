"""The state of everything below a directory, in a form that can be compared.

Each path has one line: its kind, mode, number of links, and the hash of its
contents. The contents of files that Git writes are parsed here, independently
of both implementations, and brought into a text form, so that a difference can
be read. What a normal form leaves out is listed in NORMALISED; everything that
is not mentioned there is compared byte for byte.
"""
import hashlib, os, re, stat, struct, zlib
from pathlib import Path

NORMALISED = {
    "index-stat": "Times, device, inode and owner of the entries of an index differ between runs. Each entry shows "
                  "instead whether they are those of the file in the work tree (and which are not), all zero, or whether "
                  "there is no file; the size stays.",
    "index-untracked": "The same data and the system in the untracked cache.",
    "index-fsmonitor": "The token of the fsmonitor extension contains times and process ids of the daemon.",
    "index-ieot": "The number of blocks depends on the number of processors; only the presence is shown.",
    "shared-index-name": "The name of a shared index is the hash of a file with stat data; it is replaced by that of "
                         "the normal form, also in the link extension.",
    "pack-name": "A pack is named after the hash of its bytes, which depend on the choice of deltas. The normal form "
                 "is named after the set of its objects. The bytes of packs and their indexes are compared "
                 "separately (class layout).",
    "midx-name": "Contains the names of packs, therefore likewise.",
    "pack-mtimes": "Modification times of objects that were made during the run are shown as <now>.",
    "reflog-now": "Reflog entries that were made with the time of the clock are shown as <now>.",
    "loose-map": "The lines of loose-object-idx after the first one are sorted: upstream writes them in the order of "
                 "its hash table, ori sorted, and readers put them into a table.",
    "checkout-temporary": "The random part of the names .merge_file_XXXXXX and .merge_link_XXXXXX is replaced by the "
                          "hash of the contents and a number for those with the same contents.",
    "pack-temporary": "The random part of tmp_pack_XXXXXX and the like that are left after an error, as above.",
    "reftable-name": "The names of tables end in a random number; it is replaced by the hash of the normal form.",
}


class Corrupt(Exception):
    pass


def digest(data):
    return hashlib.sha1(data).hexdigest()


def algorithm(size):
    return hashlib.sha1 if size == 20 else hashlib.sha256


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


def parse_untracked(data, rawsz):
    def varint(r):
        return r.offset_varint()

    r = Reader(data)
    ident = r.take(varint(r))
    out = [f"untracked ident {len(ident)} bytes"]
    for name in "info/exclude", "excludesfile":
        r.take(36)
        out.append(f"untracked stat of {name}")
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
    bitmaps = [ewah(r) for _ in range(3)]  # valid, check_only, sha1_valid
    out += [f"untracked dir {name!r} valid {i in bitmaps[0]} check_only {i in bitmaps[1]} "
            f"exclude {i in bitmaps[2]} {files}" for i, (name, files) in enumerate(names)]
    return out


def ewah(r):
    bits, words = r.number(4), r.number(4)
    data = [r.number(8) for _ in range(words)]
    r.number(4)
    found, position, i = set(), 0, 0
    while i < words:
        marker = data[i]
        i += 1
        run, literal = (marker >> 1) & 0xffffffff, marker >> 33
        if marker & 1:
            found.update(range(position, min(position + 64 * run, bits)))
        position += 64 * run
        for word in data[i:i + literal]:
            found.update(position + b for b in range(64) if word >> b & 1)
            position += 64
        i += literal
    return found


def parse_index(data, worktrees, shared):
    """`shared` maps the name of a shared index to that of its normal form."""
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
    for _ in range(count):
        start = r.position
        fields = struct.unpack(">10I", r.take(40))
        ctime, ctime_ns, mtime, mtime_ns, dev, ino, mode, uid, gid, size = fields
        oid, flags = r.take(rawsz).hex(), r.number(2)
        extended = r.number(2) if flags & 0x4000 else 0
        if version == 4:
            strip = r.offset_varint()
            name = name[:len(name) - strip] + r.until(b"\0")
        else:
            name = r.until(b"\0")
            r.position = start + (r.position - 1 - start + 8) // 8 * 8
        recorded = (ctime, ctime_ns), (mtime, mtime_ns), dev, ino, uid, gid
        state = "zero" if not any(fields[:6] + fields[7:9]) else "no file"
        for worktree in worktrees if state != "zero" else ():
            try:
                current = stat_fields(os.lstat(os.path.join(os.fsencode(worktree), name)))
            except (OSError, ValueError):
                continue
            state = "file" + "".join(f"-{k}" for k, x, y in zip(STAT_FIELDS, current, recorded) if x != y)
            break
        out.append(f"{mode:06o} {oid} {flags >> 12 & 3} {show(name)}\tstat {state} size {size} "
                   f"valid {flags >> 15} extended {flags >> 14 & 1} flags {extended:04x} length {flags & 0xfff}")
    while r:
        kind, body = r.take(4), Reader(r.take(r.number(4)))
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
            out += parse_untracked(body.data, rawsz)
        elif kind == b"FSMN":
            v = body.number(4)
            token = body.take(8) if v == 1 else body.until(b"\0")
            body.number(4)
            shown = "<time>" if v == 1 else "<token>" if token else ""
            out.append(f"fsmonitor version {v} token {shown} dirty {sorted(ewah(body))}")
        elif kind in (b"EOIE", b"IEOT"):
            out.append(kind.decode())
        else:
            out.append(f"{show(kind)} {body.rest().hex()}")
    return "\n".join(out)


# Packs

def index_of_pack(data):
    """The sorted object names of a pack index of version 2."""
    if data[:4] != b"\xfftOc":
        raise Corrupt("pack index version")
    n = struct.unpack_from(">I", data, 8 + 255 * 4)[0]
    for rawsz in 20, 32:
        table = 8 + 1024 + n * (rawsz + 8)
        if table <= len(data) - 2 * rawsz and (len(data) - 2 * rawsz - table) % 8 == 0 \
                and data[-rawsz:] == algorithm(rawsz)(data[:-rawsz]).digest():
            return [data[i:i + rawsz].hex() for i in range(1032, 1032 + n * rawsz, rawsz)]
    raise Corrupt("pack index")


def parse_midx(data, packs):
    r = Reader(data, 4)
    version, oid_version, chunks, bases, npacks = r.number(1), r.number(1), r.number(1), r.number(1), r.number(4)
    table = [(r.take(4), r.number(8)) for _ in range(chunks + 1)]
    rawsz = 20 if oid_version == 1 else 32
    chunk = {k: data[a:b] for (k, a), (_, b) in zip(table, table[1:])}
    names = [show(name).replace(".idx", "") for name in chunk[b"PNAM"].split(b"\0") if name]
    names = [packs.get(name, name) for name in names]
    oids = [chunk[b"OIDL"][i:i + rawsz].hex() for i in range(0, len(chunk[b"OIDL"]), rawsz)]
    where = [struct.unpack_from(">I", chunk[b"OOFF"], 8 * i)[0] for i in range(len(oids))]
    return "\n".join([f"midx version {version} hash {oid_version} bases {bases} packs {npacks}",
                      "chunks " + " ".join(sorted(show(k) for k in chunk)), *sorted(names),
                      *(f"{oid} {names[w]}" for oid, w in zip(oids, where))])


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
    position, end = header, len(data) - footer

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
        restarts = int.from_bytes(block[length - 2:length], "big")
        b, key = Reader(block[:length - 2 - 3 * restarts], position - start + 4), b""
        while b and kind in b"rg":
            prefix, more = b.offset_varint(), b.offset_varint()
            key, value = key[:prefix] + b.take(more >> 3), more & 7
            if kind == b"r":
                line = f"ref {show(key)} at +{b.offset_varint()}"
                if value in (1, 2):
                    line += " " + " ".join(b.take(rawsz).hex() for _ in range(value))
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
        position = following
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
        self.known = set()

    def put(self, data):
        name = digest(data)
        if name not in self.known:
            self.known.add(name)
            path = self.directory / name[:2] / name[2:]
            if not path.exists():
                path.parent.mkdir(exist_ok=True)
                kept = data if len(data) <= 1 << 20 else data[:1 << 16] + f"\n<cut, {name}>\n".encode()
                temporary = path.with_name(f"{path.name}.{os.getpid()}")
                temporary.write_bytes(zlib.compress(kept, 1))
                temporary.rename(path)
        return name

    def get(self, name):
        return zlib.decompress((self.directory / name[:2] / name[2:]).read_bytes())


class Snapshots:
    def __init__(self, root, store, since):
        self.root, self.store, self.since = str(root), store, since
        self.cache, self.state = {}, {}

    def now(self, seconds):
        return "<now>" if self.since <= seconds else str(seconds)

    def walk(self):
        """All paths with their status; directories that cannot be read are marked."""
        found, todo = {}, [""]
        while todo:
            directory = todo.pop()
            try:
                with os.scandir(os.path.join(self.root, directory)) as entries:
                    names = [e.name for e in entries]
            except OSError as e:
                found[directory + "/?"] = e.strerror
                continue
            for name in names:
                path = os.path.join(directory, name)
                try:
                    st = os.lstat(os.path.join(self.root, path))
                except OSError:
                    continue
                found[path] = st
                if stat.S_ISDIR(st.st_mode):
                    todo.append(path)
        return found

    def contents(self, path, st):
        """(kind, normal form or None, bytes)"""
        try:
            data = Path(self.root, path).read_bytes()
        except OSError as e:
            return "unreadable", None, e.strerror.encode()
        loose = LOOSE.search(path)
        try:
            if loose:
                whole = zlib.decompress(data)
                name = "".join(loose.groups())
                if algorithm(len(name) // 2)(whole).hexdigest() == name:
                    return "object", whole[:whole.index(b"\0")], data
            elif data[:4] == b"DIRC" and len(data) >= 32:
                return "index", parse_index(data, self.worktrees(path), self.shared).encode(), data
            elif data[:4] == b"REFT":
                return "reftable", parse_reftable(data, self.now).encode(), data
            elif data[:4] == b"MIDX":
                return "midx", parse_midx(data, self.packs).encode(), data
            elif data[:4] == b"MTME":
                times = struct.unpack_from(f">{(len(data) - 12) // 4}I", data, 12)
                rawsz = 20 if data[8:12] == b"\0\0\0\1" else 32
                times = times[:len(times) - 2 * rawsz // 4]
                return "mtimes", " ".join(map(self.now, times)).encode(), data
            elif path.endswith("objects/loose-object-idx"):
                first, *rest = data.splitlines(keepends=True)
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

    def names(self, found):
        """Normal names of packs and shared indexes, by their real names."""
        self.packs, self.shared = {}, {}
        for path, st in found.items():
            base = path.rsplit("/", 1)[-1]
            if isinstance(st, str) or not stat.S_ISREG(st.st_mode):
                continue
            key = path, st.st_ino, st.st_mtime_ns, st.st_size
            if (m := PACK.match(base)) and m[2] == "idx":
                if key not in self.cache:
                    try:
                        oids = index_of_pack(Path(self.root, path).read_bytes())
                        text = "\n".join(oids).encode()
                        self.cache[key] = "pack-{" + digest(text)[:16] + "}", text
                    except (Corrupt, OSError, struct.error):
                        self.cache[key] = m[1], b""
                self.packs[m[1]] = self.cache[key][0]
            elif m := SHARED.match(base):
                if key not in self.cache:
                    self.cache[key] = digest(self.contents(path, st)[1] or b"")
                self.shared[m[1]] = "{" + self.cache[key][:16] + "}"

    def take(self):
        """The changes since the last call: (new lines by path, removed paths)."""
        found = self.walk()
        self.names(found)
        new = {}
        for path, st in found.items():
            if isinstance(st, str):
                new[path] = st
                continue
            mode, kind = stat.S_IMODE(st.st_mode), stat.S_IFMT(st.st_mode)
            if kind == stat.S_IFDIR:
                new[path + "/"] = f"dir {mode:o}"
            elif kind == stat.S_IFLNK:
                new[path] = "link " + os.readlink(os.path.join(self.root, path))
            elif kind != stat.S_IFREG:
                new[path] = f"special {kind:o} {mode:o}"
            else:
                key = path, st.st_ino, st.st_mtime_ns, st.st_ctime_ns, st.st_size
                if key not in self.cache:
                    self.cache[key] = self.file(path, st)
                name, line, raw = self.cache[key]
                if TEMPORARY.match(path):
                    name = f"{path[:-6]}{{{line.split()[1][:16]}}}"
                    name += f" {sum(other.startswith(name) for other in new)}"
                new[name] = f"{line} {mode:o} links {st.st_nlink}" + (f" | {raw}" if raw else "")
        changed = {p: line for p, line in new.items() if self.state.get(p) != line}
        removed = [p for p in self.state if p not in new]
        self.state = new
        return changed, removed

    def file(self, path, st):
        """Normal name, contents, and the hash of the bytes if they are not the same."""
        kind, normal, data = self.contents(path, st)
        directory, slash, base = path.rpartition("/")
        directory += slash
        raw = ""
        if (m := PACK.match(base)) and m[1] in self.packs:
            base = f"{self.packs[m[1]]}.{m[2]}"
            if m[2] in ("pack", "idx", "rev", "bitmap"):
                raw, kind = digest(data), m[2]
                normal = next(v[1] for k, v in self.cache.items() if isinstance(v, tuple) and v[0] == self.packs[m[1]]) \
                    if m[2] == "idx" else b""
        elif m := SHARED.match(base):
            base = "sharedindex." + self.shared[m[1]]
        elif m := MIDX.match(base):
            if m[2] == "midx":
                base = "multi-pack-index-{" + digest(normal or data)[:16] + "}.midx"
            else:
                base, raw, normal = "multi-pack-index-{}." + m[2], digest(data), b""
        elif m := TABLE.match(base):
            base = m[1] + "{" + digest(normal or data)[:16] + "}.ref"
        elif base == "tables.list":
            names = []
            for name in data.decode(errors="replace").splitlines():
                try:
                    part, text, whole = self.contents(directory + name, None)
                    names.append(TABLE.sub(lambda m: m[1] + "{" + digest(text or whole)[:16] + "}.ref", name))
                except OSError:
                    names.append(name)
            normal = "\n".join(names).encode()
        elif base == "multi-pack-index-chain":
            normal, raw = str(data.count(b"\n")).encode(), digest(data)
        return directory + base, f"{kind} {self.store.put(data if normal is None else normal)}", raw
