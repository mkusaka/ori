#!/usr/bin/env python3
"""Evaluates what run.py recorded.

usage: compare.py [--label LABEL] [--lane LANE] [--summary] [-v] [SCRIPT...]

A difference is found where it begins: the state of a path is reported for the
first test after which it differs, and again after each test in which one side
changes it.
"""
import argparse, base64, collections, concurrent.futures as cf, contextlib, difflib, fnmatch, functools, hashlib, io, itertools, json, math, os, re, struct, sys, tarfile, zipfile, zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(1, str(ROOT / "compat"))
import events, local, parts, processes, programs, snapshot
from patterns import accepting

WORK = Path(os.environ.get("ORI_WORK", ROOT / ".work"))


def cut_short(result, states, tap, log):
    """Why a run did not come to its end or was not recorded completely, or "". Both sides can stop at the same place, and
    what is there is equal then."""
    number, plan = len(re.findall(r"^(?:not )?ok \d+", tap, re.M)), re.findall(r"^1\.\.(\d+)(?=$| # SKIP)", tap, re.M)
    if result.get("timeout"):
        return f"cut off after {result.get('limit', 'an unknown number of')} seconds, in the test after {states[-1] if states else 0}"
    if result.get("failure"):
        return result["failure"]
    if b"Resource temporarily unavailable" in log or "Resource temporarily unavailable" in tap:
        return "no process could be started"
    if states[-1:] != ["done"] or plan[-1:] != [str(number)] or len(states) != number + 1:
        return f"ended early, exit status {result.get('exit')}: {number} tests, planned {plan[-1] if plan else 'unknown'}, last state {states[-1] if states else 'none'}"
    return ""


class Run:
    def __init__(self, directory, store):
        self.store = store
        self.result = json.loads((directory / "result.json").read_text())
        self.states = [json.loads(line) for line in open(directory / "states.jsonl")]
        log = zlib.decompress((directory / "log.z").read_bytes())
        self.processes = processes.read(log, [size for _, size, *_ in self.states])
        self.tap = (directory / "tap").read_text(errors="surrogateescape").splitlines()
        self.cut = cut_short(self.result, [state[0] for state in self.states], "\n".join(self.tap), log)
        self.names = snapshot.Names()
        for _, _, _, _, names, *_ in self.states:
            self.names.add(names)
        if self.names.shown:
            self.rename(store)
        self.states[:] = bundles(self.states)

    def rename(self, store):
        """Shows objects whose names differ between runs under those that snapshot.py found."""
        def shown(text):
            return self.names.replace(text.encode(errors="surrogateescape")).decode(errors="surrogateescape")

        @functools.cache
        def value(line):
            if m := re.match(r"(\S+) ([0-9a-f]{40})( .*)", line, re.S):
                return f"{m[1]} {store.replaced(m[2], self.names)}{m[3]}"
            return shown(line)
        for state in self.states:
            state[2] = {shown(path): value(line) for path, line in state[2].items()}
            state[3] = [shown(path) for path in state[3]]
        self.tap = [shown(line) for line in self.tap]
        todo = list(self.processes)
        while todo:
            p = todo.pop()
            todo += p.children
            p.argv, p.variables, p.cwd = [shown(a) for a in p.argv], [shown(v) for v in p.variables], shown(p.cwd)
            for stream in p.streams.values():
                data = self.names.replace(stream[0])
                if data[:4] == b"PACK":
                    try:
                        data = (snapshot.parse_pack(stream[0], self.names) or "").encode() or data
                    except (snapshot.Corrupt, zlib.error):
                        pass
                if data != stream[0]:
                    whole = len(stream[0]) == stream[1]
                    stream[:] = (data, len(data), zlib.crc32(data)) if whole else (data, *stream[1:])

    @functools.cached_property
    def levels(self):
        """{(test, where): {numbered name: (position, process)}} for the children of each process."""
        found = {}

        def walk(level, test, where):
            level = list(level)
            if len(level) > 1:
                found[test, where] = {n: (i, p) for i, (n, p) in enumerate(zip(numbered(level), level))}
            for n, p in zip(numbered(level), level):
                if p.children:
                    walk(children(p), test, f"{where} > {n}" if where else n)
        for test in {p.test for p in self.processes}:
            walk([p for p in self.processes if p.test == test], test, "")
        return found

    def outcome(self, test):
        """The results of a test, or of all for what comes after them."""
        results = [m for line in self.tap if (m := re.match(r"((?:not )?ok) (\d+)(?:.*(# skip|# TODO))?", line))]
        return [m.group(1, 3) for m in results if m[2] == test or not test.isdigit()]

    def raced(self, test, path, entry):
        """Whether what makes Git mark an entry as racy, see "converted" in proofs.py, was so when that happened: an index was
        written in the second of the file, and again later, and the file has a CRLF, so that it can be converted to another
        object than before. Without these data, which older recordings do not have, no."""
        found = None
        for number, _, _, _, _, *marked in self.states:
            found = marked[0].get(path, {}).get(entry, found) if marked else None
            if number == test:
                break
        writes, todo = [], list(self.processes)
        while todo:
            p = todo.pop()
            todo += p.children
            if not test.isdigit() or p.test <= int(test):
                writes += [(when, ns) for when, file, ns in p.indexes if file.endswith("/" + path)]
        return bool(found and found[1] and any(ns // 10 ** 9 == found[0] for _, ns in sorted(writes)[:-1]))

    def value(self, test, path):
        """The state of a path after a test."""
        value = "-"
        for number, _, changed, removed, *_ in self.states:
            value = changed.get(path, "-" if path in removed else value)
            if number == test:
                break
        return value


BUNDLE = re.compile(r"(?<=/objects/bundles/tmp_uri_)\w{6}(?=(?:\.temp)?$)"  # .temp: http_get_file() writes there first
                    r"|(?<=\.git/\.gitsendemail\.msg\.)\w{6}$")


def bundles(states):
    """States in which what git clone --bundle-uri leaves in objects/bundles has names made from the contents, with a number
    for the second file with the same ones."""
    live = {}
    for number, size, changed, removed, *more in states:
        gone = {live.pop(path, path) for path in removed}
        shown = {path: line for path, line in changed.items() if not BUNDLE.search(path)}
        for path, line in changed.items():
            if path in shown:
                continue
            if path in live:
                gone.add(live.pop(path))
            digest, count = hashlib.sha1(line.encode(errors="surrogateescape")).hexdigest()[:16], 1
            while (name := BUNDLE.sub(f"{{{digest}}} {count}", path)) in live.values():
                count += 1
            live[path] = name
            shown[name] = line
        yield [number, size, shown, sorted(gone - shown.keys()), *more]


def split(line):
    """The normal form of a state and the hash of the bytes behind it."""
    normal, _, raw = line.partition(" | ")
    return normal, raw


def compare_states(a, b):
    """(kind, test, path, value of a, value of b)"""
    left, right, different = {}, {}, {}
    for (test, _, changed, removed, *_), (test_b, _, changed_b, removed_b, *_) in zip(a.states, b.states):
        if test != test_b:
            yield "state", test, "", test, test_b
            return
        for state, new, old in (left, changed, removed), (right, changed_b, removed_b):
            state.update(new)
            for path in old:
                state.pop(path, None)
        for path in sorted({*changed, *removed, *changed_b, *removed_b}):
            x, y = left.get(path, "-"), right.get(path, "-")
            normal, raw = zip(split(x), split(y))
            if x[:7] == y[:7] == "object " and not all(raw):
                # The name is the hash of the normal form, which only one side may have needed.
                x, y = (" ".join(["object", *v.split()[2:]]) for v in normal)
                normal = x, y
            kind, values = (None, ()) if x == y else ("layout", (x, y)) if normal[0] == normal[1] else ("state", normal)
            if kind and different.get(path) != values:
                yield kind, test, path, x, y
            different[path] = values
    for command in sorted({*a.result.get("left", ()), *b.result.get("left", ())}):
        x, y = ("still running" if command in r.result.get("left", ()) else "-" for r in (a, b))
        if x != y:
            yield "left", "end", command, x, y
    if len(a.states) != len(b.states):
        yield "state", "end", "", f"{len(a.states)} tests", f"{len(b.states)} tests"
    if a.result.get("exit") != b.result.get("exit"):
        yield "exit", "end", "", a.result.get("exit"), b.result.get("exit")


TEMPORARY = re.compile(r"(?<=/\.tmp-)\d+(?=-pack)|(?<=^--keep=fetch-pack )\d+(?= on )|(?<=^--keep=receive-pack )\d+(?= on )"
                       r"|(?<=/bitmap-ref-tips_)\w{6}$|(?<=^--keep-pack=\.tmp-)\d+(?=-pack)")
RANDOM = re.compile(r"(?m)(?<=\.merge_(?:file|link)_)\w{6}\b|(?<=/git-blob-)\w{6}(?=/)|(?<=sharedindex\.)[0-9a-f]{40,64}\b"
                    r"|(?<=/ref_migration\.)\w{6}\b|(?<=/\.git_signing_key_tmp)\w{6}\b|(?<=/\.git_signing_buffer_tmp)\w{6}\b"
                    r"|(?<=/\.git_vtag_tmp)\w{6}\b|(?<=/tmp_objdir-incoming-)\w{6}\b"
                    r"|(?<=/objects/bundles/tmp_uri_)\w{6}\b|(?<=/shallow_)\w{6}(?=$|[\" ])"
                    # git maintenance start: the file for crontab
                    r"|(?<=/\.git_cron_edit_tmp)\w{6}(?=$|\")"
                    # and for schtasks, and the copy that the test makes
                    r"|(?:(?<=/schedule_hourly_)|(?<=/schedule_daily_)|(?<=/schedule_weekly_))\w{6}(?=(?:\.xml)?(?:$|[\" ]))"
                    r"|(?<=\bgit-difftool\.)\w{6}(?=/|$)"
                    # mktemp -d without a template, on Linux
                    r"|(?<=/tmp/tmp\.)\w{10}(?=/|$)"
                    # git send-email: File::Temp with the directory of the system or a template
                    r"|(?:(?<=^/var/folders/\w\w/\w{30}/T/)|(?<=^/private/var/folders/\w\w/\w{30}/T/)|(?<=^/var/tmp/)|(?<=^/tmp/))\w{10}(?=$|/)|(?<=/\.gitsendemail\.msg\.)\w{6}$|(?<=/\.gitsendemail\.header\.)\w{6}$")

# A public key as ssh-keygen makes it for a test, after the type and what every key of that type begins with
SSH_KEY = re.compile(r"(?<=ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI)[A-Za-z0-9+/]{43}(?= |$)"
                     r"|(?<=ecdsa-sha2-nistp256 AAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAAIbmlzdHAyNTYAAABB)[A-Za-z0-9+/]{87}=(?= |$)")

# test-tool dump-split-index: the hash of the shared index, which has times
SPLIT_BASE = re.compile(r"(?m)(?<=^base )[0-9a-f]{40}(?=\n(?:\d{6} [0-9a-f]{40} \d\t.*\n)*replacements:)")


# The programs are installed in the directory git beside that of the test, see run.py.
EXEC_PATH = re.compile(re.escape(str(WORK / "state/run")) + "/[^/]*/git/libexec/git-core/")


# The same arguments and variables come again and again in the pairs of a script.
@functools.lru_cache(1 << 17)
def argument(a):
    return SSH_KEY.sub("<>", RANDOM.sub("<>", TEMPORARY.sub("<>", a)))


@functools.lru_cache(1 << 17)
def variable(v):
    return RANDOM.sub("<>", SESSION.sub("<session>", v))


@functools.lru_cache(1 << 10)
def program(path):
    return EXEC_PATH.sub("", path)


def name(process):
    first = process.argv[0] if process.argv else process.program
    return [first.rsplit("/", 1)[-1], *map(argument, process.argv[1:])]


# What a script starts to read git-sh-setup.
SH_SETUP = [["--exec-path"], ["rev-parse", "--git-path", "objects"]]


def children(process):
    """See "git-submodule" and "scripts" in NORMALISED."""
    for child in process.children:
        if not process.observed and name(child)[1:] in SH_SETUP:
            continue
        if name(child)[0] == "git-submodule":
            yield from children(child)
        else:
            yield child


def numbered(processes):
    """The names, with a number from the second one with the same name on."""
    counts, found = collections.Counter(), []
    for process in processes:
        shown = " ".join(name(process))
        counts[shown] += 1
        found.append(shown + (f" #{counts[shown]}" if counts[shown] > 1 else ""))
    return found


def plain(where):
    return re.sub(r" #\d+(?= > |$)", "", where)


# longest() needs a time that grows with the product of the numbers of lines, about 10 s for this one, explained() one
# that grows with the lines that it looks at. What needs more is no match and not explained: it is shown as a difference.
PRODUCT, LOOKED_AT = 100_000_000_000, 50_000_000


def middle(a, b):
    """Where the lines begin and end that are left without those that both have at their begin and end."""
    start, x, y = 0, len(a), len(b)
    while start < min(x, y) and a[start] == b[start]:
        start += 1
    while min(x, y) > start and a[x - 1] == b[y - 1]:
        x, y = x - 1, y - 1
    return start, x, y


def longest(a, b):
    """The positions of a longest common subsequence. SequenceMatcher looks for long blocks
    instead: of two processes that change places in a loop, it moves whole rounds. Beyond PRODUCT only what both have
    at their begin and end."""
    start, x, y = middle(a, b)
    found = [(i, i) for i in range(start)] + [(x + i, y + i) for i in range(len(a) - x)]
    height, width = x - start, y - start
    if height * width > PRODUCT:
        return found
    # Row i has a bit for each line of b[start:y], the last one in the lowest: 0 where the longest common subsequence of
    # a[start + i:x] and the lines from there on is longer than without that line (Hyyro, "Bit-Parallel LCS-length
    # Computation Revisited"). Only every step-th row is kept; the rows between them are made again on the way.
    full, places = (1 << width) - 1, {line: [] for line in a[start:x]}
    for j in range(width):
        if (here := places.get(b[start + j])) is not None:
            here.append(width - 1 - j)

    @functools.lru_cache(1 + 500_000_000 // (width + 1))  # 64 MB
    def bits(line):
        out = bytearray(width // 8 + 1)
        for place in places[line]:
            out[place >> 3] |= 1 << (place & 7)
        return int.from_bytes(out, "little")

    def above(i, row):
        """Row i, from the one below."""
        common = row & bits(a[start + i])
        return (row + common | row - common) & full

    def length(row, j):
        return width - j - (row & (1 << width - j) - 1).bit_count()
    step = math.isqrt(height) + 1
    kept, row = {height: full}, full
    for i in range(height - 1, -1, -1):
        row = above(i, row)
        if i % step == 0:
            kept[i] = row
    i, j, rows = 0, 0, {}
    while i < height and j < width:
        if i not in rows or i + 1 not in rows:
            last = min(i - i % step + step, height)
            rows = {last: kept[last]}
            for k in range(last - 1, i - 1, -1):
                rows[k] = above(k, rows[k + 1])
        if a[start + i] == b[start + j]:
            found.append((start + i, start + j))
            i, j = i + 1, j + 1
        elif length(rows[i + 1], j) >= length(rows[i], j + 1):
            i += 1
        else:
            j += 1
    return sorted(found)


def worker_items(data):
    """What git checkout sends to git checkout--worker: packets with the fields of an item, which upstream
    copies as a C structure and ori without its gaps. None if they are something else."""
    out, position = [], 0
    while position < len(data):
        if not re.fullmatch(rb"[0-9a-f]{4}", data[position:position + 4]):
            return None
        size = int(data[position:position + 4], 16)
        item = data[position + 4:position + size]
        if size == 0:
            out.append("flush")
        elif size < 4 or position + size > len(data):
            return None
        else:
            for layout in "=Q32sIIIiQQ", "=QB32sIBBI":
                if len(item) < (length := struct.calcsize(layout)):
                    continue
                number, *rest = struct.unpack_from(layout, item)
                if layout.count("Q") == 3:
                    oid, algorithm, mode, crlf, ident, encoding, path = rest
                    if len(item) != length + encoding + path:
                        continue
                else:
                    algorithm, oid, mode, crlf, ident, encoding = rest
                if algorithm in (1, 2) and mode in (0o100644, 0o100755, 0o120000) and length + encoding < len(item):
                    out.append(f"{number} {algorithm} {oid.hex()} {mode:o} crlf {crlf} ident {ident} "
                               f"{item[length:length + encoding]} {item[length + encoding:]}")
                    break
            else:
                return None
        position += max(size, 4)
    return "\n".join(out)


def compare_processes(a, b, where, test=0, runs=()):
    """a and b are the children of the same process or what the same test starts; `runs` are those
    of upstream, which show what may run at the same time."""
    a, b = list(a), list(b)
    keys = [["\0".join(name(p)) for p in side] for side in (a, b)]
    names = [numbered(side) for side in (a, b)]
    matches = longest(*keys)
    used = [set(side) for side in zip(*matches)] or [set(), set()]
    only = [[i for i in range(len(side)) if i not in u] for side, u in zip((a, b), used)]
    moved = []
    for i in list(only[0]):
        j = next((j for j in only[1] if keys[1][j] == keys[0][i]), None)
        if j is not None:
            only[0].remove(i)
            only[1].remove(j)
            moved.append((i, j))
    matches += moved
    levels = [level for run in runs if (level := run.levels.get((test, where)))]

    def parallel(i, k):
        """Whether upstream ran both at the same time or, in different runs, in either order."""
        if processes.overlap(a[i], a[k]):
            return True
        for level in levels:
            p, q = level.get(names[0][i]), level.get(names[0][k])
            if p and q and (processes.overlap(p[1], q[1]) or (p[0] < q[0]) != (i < k)):
                return True
        return False
    if any((i < k) != (j < m) and not parallel(i, k) for i, j in moved for k, m in matches):
        yield "order", a[moved[0][0]].test, where, *("\n".join(" ".join(name(p)) for p in side) for side in (a, b))
    for side, shown, positions, values in zip((a, b), names, only, (("started", "-"), ("-", "started"))):
        for i in positions:
            yield "started", side[i].test, f"{where} > {shown[i]}" if where else shown[i], *values
    for i, j in matches:
        p, q, here = a[i], b[j], f"{where} > {names[0][i]}" if where else names[0][i]
        if p.status != q.status:
            yield "status", p.test, here, p.status, q.status
        if p.signals != q.signals:
            yield "signals", p.test, here, p.signals, q.signals
        if p.observed != q.observed:
            yield "program", p.test, here, *("one of the implementation" if x.observed else "another one" for x in (p, q))
        else:
            for x, y in (p.program, q.program), (p.argv[0] if p.argv else "", q.argv[0] if q.argv else ""):
                x, y = program(x), program(y)
                if x and y and x != y:
                    yield "program", p.test, here, x, y
        if p.observed and q.observed:
            if argument(p.cwd) != argument(q.cwd):
                yield "directory", p.test, here, p.cwd, q.cwd
            variables = ["\n".join(map(variable, x.variables)) for x in (p, q)]
            if variables[0] != variables[1]:
                yield "variables", p.test, here, *variables
            # How much of it a program reads before it ends depends on its buffers.
            read = [x.streams[0][0] for x in (p, q)]
            if p.argv[1:] and p.argv[1] == "checkout--worker" and None not in (items := [worker_items(r) for r in read]):
                read = [item.encode() for item in items]
            if len({r[:min(map(len, read))] for r in read}) > 1:
                yield "stdin", p.test, here, *read
            if p.lost or q.lost:
                yield "lost", p.test, here, p.lost, q.lost
        for stream, kind in (1, "stdout"), (2, "stderr"):
            if p.observed and q.observed and p.streams[stream][1:] != q.streams[stream][1:]:
                yield kind, p.test, here, *(
                    data if len(data) == size else data + f"\n<cut, {size}, {hashed:x}>\n".encode()
                    for data, size, hashed in (p.streams[stream], q.streams[stream]))
        yield from compare_processes(children(p), children(q), here, test, runs)


def compare_runs(a, b, runs=(), only=()):
    for op, i1, i2, j1, j2 in difflib.SequenceMatcher(None, a.tap, b.tap, autojunk=False).get_opcodes():
        if op != "equal":
            yield "tap", 0, f"line {i1 + 1}", "\n".join(a.tap[i1:i2]), "\n".join(b.tap[j1:j2])
    yield from compare_states(a, b)
    tests = sorted({p.test for p in a.processes} | {p.test for p in b.processes})
    for test in tests:
        if only and str(test) not in only:
            continue
        yield from compare_processes(*([p for p in r.processes if p.test == test] for r in (a, b)), "", test, runs)


# Read once: a run that takes hours must not get rules that its code does not know.
DIFFERENCES = Path(__file__).with_name("differences.tsv")
LOCAL = local.added("compat/state/differences.tsv")
SYSTEMS = {"darwin": ("darwin",), "linux": ("linux",), "both": ("darwin", "linux")}


WRITTEN, BEGIN = "written for ", "begin"
# What proofs.py indexes prints: by the index, what is made from it.
TABLE = {name: dict(zip(columns[0], columns[n])) for columns in [list(zip(*(line.split("\t") for line in
         Path(__file__).with_name("bitmaps.tsv").read_text().splitlines() if not line.startswith("#"))))]
         for n, name in enumerate(("index", "bitmap", "rev", "list", "objects", "tagged", "more-list", "more-objects", "more-tagged"))}
WAYS = "each ", "block ", "order of ", "order but ", "order in ", "distinct but ", "words "


def patterns(lines):
    """The regular expressions in a field "lines"."""
    if lines in ("*", "order", "marks", BEGIN, *FORMS):
        return []
    if lines.startswith(WRITTEN):
        if not re.fullmatch(rf"\S+( ({'|'.join(TABLE)})|( [0-9a-f]{{12}}=[0-9a-f]{{12}})+)", lines[len(WRITTEN):]):
            raise SystemExit(f"{DIFFERENCES.name}: {lines}: not a file and its results")
        return []
    return [next((lines[len(way):] for way in WAYS if lines.startswith(way)), lines)]


def read_rules(content, system=None):
    """[script, kind, where, lines, class, reason] of the rules for a system, or of all. Each rule must say for which it is."""
    found = []
    for number, line in enumerate(content.splitlines(), 1):
        if not line or line.startswith("#"):
            continue
        fields = line.split("\t")
        if len(fields) != 7 or fields[1] not in SYSTEMS:
            raise SystemExit(f"{DIFFERENCES.name}:{number}: a rule needs seven fields, the second one of {', '.join(SYSTEMS)}")
        place = f"{DIFFERENCES.name}:{number}"
        if not all(fields):
            raise SystemExit(f"{place}: an empty field")
        for pattern in patterns(fields[4]):
            accepting(pattern, where=place)
        if system is None or system in SYSTEMS[fields[1]]:
            found.append([fields[0], *fields[2:]])
    return found




def examined():
    return RULES


RACY = re.compile(r"(?<=\tstat file size )\d+")


def racy(a, b):
    """Whether the lines differ only in the size 0 of entries that agree with their file."""
    pairs = [(x, y) for x, y in zip(a, b) if x != y]
    return bool(pairs) and len(a) == len(b) and all(
        RACY.sub("0", x) == RACY.sub("0", y) and "\tstat file size 0 " in x + y for x, y in pairs)


STAMPED = re.compile(r"(\d{6} [0-9a-f]+ \d .*\tstat |untracked dir '.*' valid )file((?:-ctime)?(?:-mtime)?)((?:-ino)?)((?:-size)? size )(\d+)(.*)")


def stamps(line):
    """Whether an entry of an index has the times of its file, whether it has its inode, and the size, by the rest of the line."""
    m = STAMPED.fullmatch(line)
    return ((m[1], m[4], m[6]), (m[2], m[3], m[5])) if m else (line, None)


def stamped(a, b, others):
    """Whether the lines of two indexes differ only in that, and for each entry both forms are also in the others, those of upstream alone.
    See proofs.py ticks: a file that is written twice within a tick of the clock of Linux has the same times, and one that is made
    after another was removed can have its inode. The size may be 0 on one side, as in racy(), which has a stricter rule for what differs only in that."""
    if a == b or len(a) != len(b):
        return False
    seen = {}
    for line in itertools.chain.from_iterable(others):
        entry, found = stamps(line)
        if found:
            for what, value in enumerate(found):
                seen.setdefault((entry, what), set()).add(value)
    for x, y in zip(a, b):
        (entry, found), (other, also) = stamps(x), stamps(y)
        if entry != other or x != y and any(u != v and (not {u, v} <= seen.get((entry, what), set()) or what == 2 and "0" not in (u, v))
                                            for what, (u, v) in enumerate(zip(found, also))):
            return False
    return True


VARIABLE = re.compile(r"((?<=SHA256:)[A-Za-z0-9+/]{43}|[A-Z][a-z]{2} [A-Z][a-z]{2} [ \d]\d \d\d:\d\d:\d\d(?: [A-Z]+)? \d{4}"
                      r"|(?:\d{4}-\d\d-\d\d[ T])?\d\d:\d\d:\d\d|[0-9a-f]{7,64}|\d+)")


def similar(x, y, z):
    """Whether the line z has everything that x and y have in common, and where they do not a number
    or something else in the same place that VARIABLE names, with the same length."""
    x, y, z = (VARIABLE.split(line) for line in (x, y, z))
    return len(x) == len(y) == len(z) and all(
        w == u if u == v else w in (u, v) or i % 2 and any(
            w.isdigit() and t.isdigit() or len(w) == len(t) >= 7 for t in (u, v))
        for i, (u, v, w) in enumerate(zip(x, y, z)))


def within(short, long):
    """Whether short is a subsequence."""
    rest = iter(long)
    return all(line in rest for line in short)


@functools.lru_cache(64)
def segments(a, b):
    """[(equal, lines of a, lines of b)]"""
    found, i, j, same = [], 0, 0, 0
    for k, m in [*longest(a, b), (len(a), len(b))]:
        if (k, m) != (i, j) or k == len(a):
            if same < i:
                found.append((True, a[same:i], ()))
            if (k, m) != (i, j):
                found.append((False, a[i:k], b[j:m]))
            same = k
        i, j = k + 1, m + 1
    return found


def explained(a, again, b):
    """Whether b differs from a only where the second run of upstream does. What both have in common
    b has in the same order. In between it has the lines of one of them, some of the additional
    ones of the longer, or as many that are similar(). No line is missing that both have.
    The arguments are lists of lines. What is too much to find out is not explained, see LOOKED_AT."""
    a, again, b = map(tuple, (a, again, b))
    if a == again or b == again:
        return b == again
    x, y, z = map(collections.Counter, (a, again, b))
    if not all(min(x[line], y[line]) <= z[line] <= max(x[line], y[line]) for line in {*a, *again}):
        return False

    def allowed(x, y, z):
        short, long = sorted((x, y), key=len)
        return z in (x, y) or within(short, z) and within(z, long) \
            or len(x) == len(y) == len(z) and all(map(similar, x, y, z))
    start, i, j = middle(a, again)
    if (i - start) * (j - start) > PRODUCT:
        return False
    ends, parts, looked_at = {0}, segments(a, again), 0
    for i, (equal, x, y) in enumerate(parts):
        looked_at += len(ends) * len(x)
        if equal:
            ends = {p + len(x) for p in ends if b[p:p + len(x)] == x}
        else:
            following, before, ends = parts[i + 1][1][0] if i + 1 < len(parts) else None, ends, set()
            for p in before:
                last = min(len(b), p + max(len(x), len(y)))
                looked_at += last - p
                for n in range(p, last + 1):
                    if n not in ends and (n == len(b) if following is None else b[n:n + 1] == (following,)):
                        looked_at += len(x) + len(y) + n - p
                        if looked_at > LOOKED_AT:
                            return False
                        if allowed(x, y, b[p:n]):
                            ends.add(n)
        if looked_at > LOOKED_AT:
            return False
    return len(b) in ends


def without(lines, value, store):
    return [line for line in text(value, store).splitlines() if not re.fullmatch(lines, line)]


EXAMINED = "environment", "display", "implementation", "proven", "finding"


def changes(a, b):
    a, b = collections.Counter(a), collections.Counter(b)
    return (a - b) + (b - a)


def about(rules, kind, where, test=""):
    return [r for r in rules if (":" not in r[0] or test in r[0].partition(":")[2].split(",")) and (re.fullmatch(r[1], kind) if r[1] != "*" else kind in WITH_TEXT) and re.fullmatch(r[2], plain(where), re.S)]


def bytes_of(lines):
    """Everything but the bytes, for a file of which the state has what is in it, and the start of the hash of the bytes."""
    if len(lines) == 1 and " | " in lines[0]:
        shown, _, digest = lines[0].rpartition(" | ")
        return shown, digest[:12]
    head = lines[:1] if lines and re.fullmatch(r"file \d+ links \d+", lines[0]) else []
    return head, hashlib.sha1("".join(f"{line}\n" for line in lines[len(head):]).encode("utf-8", "surrogateescape")).hexdigest()[:12]


def written(lines, a, b, beside):
    """Whether each side has the bytes that a proof shows for those of the file from which they were made."""
    path, *known = lines[len(WRITTEN):].split(" ")
    results = TABLE.get(known[0]) or dict(k.split("=") for k in known)
    (x, own), (y, theirs) = bytes_of(a), bytes_of(b)
    return x == y and all(results.get(bytes_of([beside(side, path)])[1]) == value for side, value in enumerate((own, theirs)))


def by_rules(rules, a, b, raced=None, beside=None):
    """The lines that rules explain, as an expression, and the class: the last one in EXAMINED
    of the rules that are needed, or empty if something is left. a and b are lists of lines. `raced` says of a side, 0 or 1, and an
    entry of an index whether it could be marked, `beside` the value of another path in the same state."""
    simple = [r for r in rules if r[3] not in ("*", "order", "marks", BEGIN, *FORMS) and not r[3].startswith((*WAYS, WRITTEN))]
    explained = "|".join(r[3] for r in simple) or "(?!)"
    left = [[line for line in lines if not re.fullmatch(explained, line)] for lines in (a, b)]
    needed = [r[4] for r in simple if any(re.fullmatch(r[3], line) for line in changes(a, b))]
    for _, _, _, lines, rule, _ in rules:
        if lines == "marks":  # of racy entries: one side has the size of the file, see snapshot.py, the other 0
            if left[0] != left[1] and racy(*left) and raced and all(
                    raced(side, re.sub(r"^\d+ [0-9a-f]+ \d ", "", lines[side].partition("\tstat ")[0]))
                    for lines in zip(*left) if lines[0] != lines[1] for side in (0, 1) if "\tstat file size 0 " in lines[side]):
                return "(?!)", max(needed + [rule], key=EXAMINED.index)
            continue
        if lines.startswith(WRITTEN):
            if beside and written(lines, a, b, beside):
                return "(?!)", rule
            continue
        if lines == BEGIN:
            if 0 < min(map(len, (a, b))) and [*a][:len(b)] == [*b][:len(a)]:
                return "(?!)", rule
            continue
        if lines in FORMS:
            shown = [FORMS[lines](side) for side in (a, b)]
            if shown[0] == shown[1]:
                return "(?!)", rule
            continue
        way, _, besides = lines.partition(" but ") if lines.startswith(("order but ", "distinct but ")) else (lines, "", "(?!)")
        rest = [[x for x in side if not re.fullmatch(besides, x)] for side in (a, b)]
        some = way.startswith("order of ") and [[x for x in side if not re.fullmatch(way[9:], x)] for side in (a, b)]
        if way.startswith("each "):
            each = [[re.fullmatch(way[5:], x) is not None or x for x in side] for side in left]
            if left[0] != left[1] and each[0] == each[1]:
                return "(?!)", max(needed + [rule], key=EXAMINED.index)
            continue
        if way.startswith("order in "):  # of groups of lines, of which there is nothing else
            groups = [[m[0] for m in re.finditer(rf"(?:{way[9:]})\n", "\n".join([*side, ""]))] for side in (a, b)]
            if sorted(groups[0]) == sorted(groups[1]) and all("".join(g) == "\n".join([*side, ""]) for g, side in zip(groups, (a, b))):
                return "(?!)", rule
            continue
        if way.startswith("block "):  # some lines that only occur together
            whole = [re.sub(rf"(?m)^(?:{way[6:]})\n", "", "\n".join([*side, ""])) for side in (a, b)]
            if whole[0] == whole[1]:
                return "(?!)", rule
            continue
        if lines == "*" or way == "order" and sorted(rest[0]) == sorted(rest[1]) or way == "distinct" and set(rest[0]) == set(rest[1]) or (
                some and some[0] == some[1] and sorted(a) == sorted(b)) or lines.startswith("words ") and all(
                re.fullmatch(lines[6:], word) for word in changes(" ".join(a).split(), " ".join(b).split())):
            return "(?!)", rule
    return explained, max(needed, key=EXAMINED.index) if needed and left[0] == left[1] else ""


SSH_ARMOUR = "-----BEGIN SSH SIGNATURE-----", "-----END SSH SIGNATURE-----"
ARMOUR = "-----BEGIN PGP SIGNATURE-----", "-----END PGP SIGNATURE-----"
FILE_ARMOUR = "-----BEGIN PGP ARMORED FILE-----", "-----END PGP ARMORED FILE-----"
CMS_ARMOUR = "-----BEGIN SIGNED MESSAGE-----", "-----END SIGNED MESSAGE-----"


def checksum(data):
    """That of the armour of OpenPGP."""
    value = 0xb704ce
    for byte in data:
        value ^= byte << 16
        for _ in range(8):
            value = value << 1 ^ (0x1864cfb if value & 0x800000 else 0)
    return value.to_bytes(3)


def signature_packets(data):
    """One or more signatures of OpenPGP, as signature_packet() shows them."""
    shown = []
    while data or not shown:
        what, data = signature_packet(data)
        shown.append(what)
    return "; ".join(shown)


def signature_packet(data):
    """A signature of OpenPGP (RFC 4880, 5.2) without what differs between two signatures of one key for the
    same data: the time, the first bits of the hash, which covers the time, and the numbers of the signature itself. And what is behind it."""
    def lengths(data, i):
        """Length and start of a subpacket."""
        first = data[i]
        if first < 192:
            return first, i + 1
        return ((first - 192 << 8) + data[i + 1] + 192, i + 2) if first < 255 else (int.from_bytes(data[i + 1:i + 5]), i + 5)
    tag = data[0]
    if tag & 0xc0 == 0xc0:
        length, start = lengths(data, 1)
    else:
        size = 1 << (tag & 3)
        length, start = int.from_bytes(data[1:1 + size]), 1 + size
    body, data = data[start:start + length], data[start + length:]
    if (tag & 0x3f if tag & 0x40 else tag >> 2 & 15) != 2 or tag & 0xc3 == 0x83 or len(body) != length or body[0] != 4:
        raise ValueError("not one signature of version 4")
    shown, i = [f"type {body[1]} key algorithm {body[2]} hash {body[3]}"], 4
    for part in "hashed", "unhashed":
        end = i + 2 + int.from_bytes(body[i:i + 2])
        i += 2
        while i < end:
            size, i = lengths(body, i)
            kind, value = body[i], body[i + 1:i + size]
            shown.append(f"{part} {kind} {'<time>' if kind == 2 and len(value) == 4 else value.hex()}")
            i += size
        if i != end:
            raise ValueError("wrong length")
    i, numbers = i + 2, 0
    while i < len(body):
        i += 2 + (int.from_bytes(body[i:i + 2]) + 7) // 8
        numbers += 1
    if i != len(body) or not numbers:
        raise ValueError("wrong length")
    return "; ".join([*shown, f"{numbers} numbers"]), data


def cms(data):
    """A signature of gpgsm (RFC 5652) with everything that is in it, also the certificates, but without the time of the signature
    and the number that is the signature itself."""
    def node(data):
        """(tag, contents or the nodes in it) and what is behind it."""
        tag, length, data = data[0], data[1], data[2:]
        if length > 0x80:
            size = length & 0x7f
            length, data = int.from_bytes(data[:size]), data[size:]
        elif length == 0x80:  # to the next node of two zeros
            inside = []
            while data[:2] != b"\0\0":
                child, data = node(data)
                inside.append(child)
            return (tag, [*inside, "without a length"]), data[2:]
        if len(data) < length:
            raise ValueError("wrong length")
        body, data = data[:length], data[length:]
        if not tag & 0x20:
            return (tag, body), data
        inside = []
        while body:
            child, body = node(body)
            inside.append(child)
        return (tag, inside), data

    def shown(node):
        if isinstance(node, str):
            return node
        tag, inside = node
        if isinstance(inside, str):
            return inside
        return f"{tag:x}:{inside.hex()}" if isinstance(inside, bytes) else f"{tag:x}({' '.join(map(shown, inside))})"
    (tag, whole), rest = node(data)
    if rest or tag != 0x30 or whole[0] != (6, bytes.fromhex("2a864886f70d010702")):
        raise ValueError("no signed data")
    signers = [node for node in whole[1][1][0][1] if node[0] == 0x31][-1][1]
    if not signers:
        raise ValueError("no signature")
    for _, signer in signers:
        for place in [i for i, (tag, _) in enumerate(signer) if tag == 4]:
            signer[place] = 4, f"<{len(signer[place][1])} bytes>"
        for _, attribute in next((inside for tag, inside in signer if tag == 0xa0), ()):
            if attribute[0] == (6, bytes.fromhex("2a864886f70d010905")):
                (tag, times), = attribute[1:]
                attribute[1] = tag, [(kind, "<time>") if kind in (0x17, 0x18) else (kind, value) for kind, value in times]
    return shown((tag, whole))


def ssh_signature(data):
    """A signature of ssh-keygen (PROTOCOL.sshsig) without the numbers of the key and of the signature itself."""
    def string(data):
        size = int.from_bytes(data[:4])
        if len(data) < 4 + size:
            raise ValueError("wrong length")
        return data[4:4 + size], data[4 + size:]
    if data[:10] != b"SSHSIG\0\0\0\1":
        raise ValueError("no signature of version 1")
    fields, data = [], data[10:]
    for _ in range(5):
        field, data = string(data)
        fields.append(field)
    key, namespace, reserved, algorithm, signature = fields
    shown = [f"namespace {namespace.decode()}", f"reserved {reserved.hex()}", f"hash {algorithm.decode()}"]
    for name, part in ("key", key), ("signature", signature):
        kind, part = string(part)
        shown.append(f"{name} {kind.decode()} {len(part)} bytes")
    if data:
        raise ValueError("wrong length")
    return "; ".join(shown)


# What GnuPG says of a signature: its time, which is also in the first word after SIG_ID; gpgsm writes it as 20261226T204259
STATUS = re.compile(r"(?<=\[GNUPG:\] )(SIG_ID )[A-Za-z0-9+/]{27} \d{4}-\d\d-\d\d \d+$|(?<=\[GNUPG:\] )(VALIDSIG [0-9A-F]{40} )\d{4}-\d\d-\d\d (?:\d+|\d{8}T\d{6})(?= )"
                    r"|((?:^|(?<=^# ))(?:gpg|gpgsm): Signature made )(?:[A-Z][a-z]{2} [A-Z][a-z]{2} [ \d]\d \d\d:\d\d:\d\d \d{4}|\d{4}-\d\d-\d\d \d\d:\d\d:\d\d)(?= )")


def signatures(lines):
    """Lines with each complete signature of GnuPG as what signature_packet() or cms() says, or of ssh-keygen as ssh_signature() does, and
    without the time of a signature where GnuPG names it; anything else stays as it is."""
    out, i, lines = [], 0, [STATUS.sub(lambda m: (m[1] or m[2] or m[3]) + "<>", line) for line in lines]
    while i < len(lines):
        prefix, begin, rest = lines[i].partition(SSH_ARMOUR[0])
        prefix = re.sub("^gpgsig(-sha256)? $", " ", prefix)
        end = next((k for k in range(i + 1, len(lines)) if lines[k] == prefix + SSH_ARMOUR[1]), 0) if begin and not rest else 0
        block = [line[len(prefix):] for line in lines[i + 1:end] if line.startswith(prefix)]
        if end and len(block) == end - i - 1:
            # Lines of 70 characters, as ssh-keygen writes them
            with contextlib.suppress(ValueError):
                shown = ssh_signature(base64.b64decode("".join(block), validate=True))
                if all(len(line) == 70 for line in block[:-1]):
                    out += [lines[i], f"{prefix}<{shown}>", lines[end]]
                    i = end + 1
                    if i < len(lines):  # what ssh-keygen says of it
                        lines[i] = re.sub(r"(?<= key SHA256:)[A-Za-z0-9+/]{43}$", "<>", lines[i])
                    continue
        prefix, begin, rest = lines[i].partition(CMS_ARMOUR[0])
        prefix = re.sub("^gpgsig(-sha256)? $", " ", prefix)
        end = next((k for k in range(i + 1, len(lines)) if lines[k] == prefix + CMS_ARMOUR[1]), 0) if begin and not rest else 0
        block = [line[len(prefix):] for line in lines[i + 1:end] if line.startswith(prefix)]
        if end and len(block) == end - i - 1:
            with contextlib.suppress(ValueError, IndexError, TypeError):
                shown = cms(base64.b64decode("".join(block), validate=True))
                if all(len(line) == 64 for line in block[:-1]):
                    out += [lines[i], f"{prefix}<{shown}>", lines[end]]
                    i = end + 1
                    continue
        begin, last = FILE_ARMOUR if lines[i] == FILE_ARMOUR[0] else ARMOUR
        prefix, begin, rest = lines[i].partition(begin)
        prefix = re.sub("^gpgsig(-sha256)? $", " ", prefix)
        end = next((k for k in range(i + 1, len(lines)) if lines[k] == prefix + last), 0) if begin and not rest else 0
        # In a comment the empty line is only "#".
        block = [line[len(prefix):] for line in lines[i + 1:end] if line.startswith(prefix) or prefix == "# " and line == "#"]
        try:
            if not end or len(block) != end - i - 1 or "" not in block:
                raise ValueError("incomplete")
            empty = block.index("")
            *data, check = block[empty + 1:]
            if not re.fullmatch(r"=[A-Za-z0-9+/]{4}", check):
                raise ValueError("no checksum")
            packet = base64.b64decode("".join(data), validate=True)
            if checksum(packet) != base64.b64decode(check[1:], validate=True):
                raise ValueError("wrong checksum")
            packet = signature_packets(packet)
        except (ValueError, IndexError):
            out.append(lines[i])
            i += 1
            continue
        out += [lines[i], *(prefix + line for line in block[:empty + 1]), f"{prefix}<{packet}>", lines[end]]
        i = end + 1
    return out


FRAMING = re.compile(r"((?:\S+ +)*)<= Recv header: (Transfer-Encoding: chunked|Content-Length: (\d+))")
JOINED = re.compile(r"((?:\S+ +)*)<= Recv data, (\d+) bytes: (.*)")


def bodies(lines):
    """Lines of a trace of curl (after the normal form "curl") in which the body of an answer is the same whether the
    server sends it with its length or in chunks of any size. The trace has one character for each byte."""
    out, framing = [], None
    for line in lines:
        if m := FRAMING.fullmatch(line):
            framing = len(out), m[3]
        elif re.search(r"<= Recv header: HTTP/|=> Send header", line):
            framing = None
        elif framing and (m := JOINED.fullmatch(line)):
            at, length = framing
            data, body = m[3], ""
            if length is None:
                while part := re.match(r"([0-9a-f]+)\.\.", data):
                    size = int(part[1], 16)
                    chunk, end, data = data[part.end():part.end() + size], data[part.end() + size:part.end() + size + 2], data[part.end() + size + 2:]
                    if len(chunk) != size or end != "..":
                        body = None
                        break
                    body += chunk
                    if not size:
                        break
                else:
                    body = None
            else:
                body, data = data, ""
            # Everything must have arrived, and nothing else.
            if body is not None and not data and int(m[2]) == len(m[3]) and (length is None or int(length) == len(body)):
                # The line before a header has its size.
                sized = at and re.search(r"<= Recv header, \d+ bytes \(0x[0-9a-f]+\)$", out[at - 1])
                del out[at - bool(sized):at + 1]
                line = f"{m[1]}<= body of {len(body)} bytes: {body}"
            framing = None
        out.append(line)
    return out


RECORDS = re.compile(r"(?:(?:\S+ +)*<= Recv SSL data, \d+ bytes \(0x[0-9a-f]+\)\n(?:(?:\S+ +)*<= Recv SSL data: <>\n)*)+")


def records(lines):
    """Lines of a trace of curl with TLS: data that arrives without anything else in between is one piece, in however many frames and
    records. That a request is sent libcurl says when it has looked again: how often is shown, not where."""
    out, sent = [], [line for line in lines if line.endswith("== Info: Request completely sent off")]
    lines = [line for line in lines if not line.endswith("== Info: Request completely sent off")]
    for line in RECORDS.sub("", "\n".join([*lines, ""])).splitlines():
        if out and (m := JOINED.fullmatch(line)) and (n := JOINED.fullmatch(out[-1])) and m[1] == n[1] and all(int(x[2]) == len(x[3]) for x in (m, n)):
            out[-1] = f"{m[1]}<= Recv data, {int(n[2]) + int(m[2])} bytes: {n[3]}{m[3]}"
        else:
            out.append(line)
    return out + sorted(sent)


def apart(lines):
    """Lines of a trace that git remote-http and its caller write at the same time: those of GIT_TRACE_PACKET by program and those of GIT_TRACE_CURL
    with bodies(), each in their order. One can stand within a piece of data of the other."""
    packet = sorted((line for line in lines if PACKET.match(line)), key=lambda line: PACKET.match(line)[1])
    rest = RECEIVED.sub(received, "\n".join([*(line for line in lines if not PACKET.match(line)), ""]))
    return packet + bodies(records(rest.splitlines()))


SAYS = re.compile(r"(<> \[cgi:error\] <> \[client 127\.0\.0\.1:<>\] AH01215: stderr from /.*/git-http-backend: )(.*)")


def pieces(lines):
    """Lines of the log of Apache in which what a program wrote to its standard error is one line for all that come one after another: Apache makes
    one of each piece that it reads."""
    out = []
    for line in lines:
        m, before = SAYS.fullmatch(line), SAYS.fullmatch(out[-1]) if out else None
        if m and before and m[1] == before[1]:
            out[-1] += m[2]
        else:
            out.append(line)
    return out


def listed(lines):
    """The output of git verify-pack -v without what depends on order and deltas: objects with their types. The size is that
    of the delta, if there is one."""
    out = []
    for line in lines:
        if m := re.match(r"([0-9a-f]{40,64} (?:commit|tree|blob|tag)) +\d+ \d+ \d+(?: \d+ [0-9a-f]{40,64})?$", line):
            out.append(m[1])
        elif not re.fullmatch(r"(non delta|chain length = \d+): \d+ objects?", line):
            out.append(re.sub(r"(?<=/pack-)[0-9a-f]{40,64}(?=\.pack: )", "<>", line))
    return sorted(out)


def by_client(lines):
    """What test-tool simple-ipc multiple wrote, by thread: the lines of each have its letter and count up. The last line has the sums."""
    names = [m[1] if (m := re.fullmatch(r"sent:([A-Z]\d{8}) rcvd:\1", line)) else "" for line in lines[1:-1]]
    own = {name[:1]: [n for n in names if n[:1] == name[:1]] for name in names}
    return [lines[0], *sorted(own.items()), lines[-1]] if all(names) and all(n == sorted(n) for n in own.values()) and lines else lines


# Rules whose third field is one of these names apply if both sides are the same in that form.
FORMS = {"signatures": signatures, "bodies": bodies, "listed": listed, "by client": by_client, "records": records, "apart": apart, "pieces": pieces}
RULES = read_rules(DIFFERENCES.read_text() + LOCAL, sys.platform)


OBJECT = re.compile(r"(?:.*/)?objects/[0-9a-f]{2}/(?:[0-9a-f]{38}|[0-9a-f]{62})?$")


def shape(difference, store):
    """What only one side has, without object names, random names and numbers, and which side it is: a test may
    name something after a process id. Objects have the same names in all runs, see snapshot.py."""
    (kind, test, where), a, b = difference
    if "-" not in (a, b) or kind not in ("state", "started") or OBJECT.match(where):
        return None
    what = text(b if a == "-" else a, store) if kind == "state" else ""
    mode = re.match(r"(?:[a-z]+ [0-7]{3}\b)?", what)[0]
    where, what = (re.sub(r"\b[0-9a-f]{40,64}\b|\d+", "<>", RANDOM.sub("<>", v)) for v in (where, what[len(mode):]))
    return (kind, test, where, mode, what), a == "-"


def shapes(compared, store):
    """The shapes of which both sides have the same number."""
    counts = collections.Counter(s for d in compared if (s := shape(d, store)))
    return {what for what, side in counts if counts[what, True] == counts[what, False]}


def renamed(difference, these, store):
    """What is the same in all runs of an object that only one side has and whose name depends on the time, as that of a
    push certificate; a directory counts as the object in it."""
    key, a, b = difference
    if "-" not in (a, b) or key[0] != "state" or not OBJECT.match(key[2]):
        return None
    if key[2].endswith("/"):
        inside = [d for d in these if d[0][:2] == key[:2] and d[0][2] != key[2] and d[0][2].startswith(key[2]) and (d[1] == "-") == (a == "-")]
        return renamed(inside[0], these, store) if inside else None
    where, what = (re.sub(r"[0-9a-f]{38,64}|\d+", "<>", v) for v in (key[2], text(b if a == "-" else a, store)))
    return key[1], re.sub(r"/[0-9a-f<>]*/<>$", "", where), what, a == "-"


PAIRS = "", "-2", "-3"
WITH_TEXT = "state", "stdin", "stdout", "stderr", "order", "variables"
CLOCK = "-tick", "-tock", "-tick2", "-tock2"  # see Recorder in run.py
SAME = "-same", "-same2"


class Both(snapshot.Store):
    """The contents of a store, or else of another one."""
    def __init__(self, directory, other):
        super().__init__(directory)
        self.other = other

    def get(self, name):
        here = name in self.temporary or (self.directory / name[:2] / name[2:]).exists()
        return super().get(name) if here else self.other.get(name)


def upstream_more(out):
    """Where more.py keeps further runs of upstream alone of a script. They count for all labels with this upstream."""
    directory = out.parents[2] / "upstream-more" / out.parent.name / out.name
    builds = [json.loads(path.read_text()) if (path := base / "build.json").exists() else {} for base in (out.parents[1], directory.parents[1])]
    return directory if builds[0].get("upstream") == builds[1].get("upstream") else directory / "of another upstream"


def contents(out):
    return snapshot.Store(out.parents[1] / "contents")


def differences(out, store=None):
    """[(kind, test, where, upstream, ori, class)] of all pairs of runs, each difference once, with
    the worst of its classes. The class is one of differences.tsv or
      nondeterministic  another run of upstream differs there in the same way
      clock             likewise, but only a run in which the clock was forced
      timing            it is in all pairs, but gone or explained in those in which both sides have the same clock
                        and one processor, and there the test has the same result
      proven            only the marks of racy entries of an index, which depend on the clock: both programs
                        gave both results in their runs, and the same ones when the clock was forced
                        Or only whether the times or the inode in an index are those of the file, if upstream alone had both forms
                        of each entry in its runs, see stamped()
      seen              one of the further runs of upstream alone, see more.py, has all differences of the test that nothing else
                        explains, together and with the same contents
      not repeated      another pair does not have the difference, or it is one in marks of racy entries
                        without that proof; the cause is not known
      unclear           another run of upstream differs there in another way
      not run (...)     the last of the repeated runs of a script in ../events.tsv met a new start of fseventsd, too, or
                        a run of either side was cut short, see cut_short(); later ones of these say nothing about others
    or empty, if it was in all pairs or in one with the same forced clock. An object counts as the same under another
    name if only times and object names in it differ.
    What differs only in these is judged by them alone.
    The store has the contents with other names of objects afterwards, which are not on the disk: whoever shows a difference needs it."""
    store = store or contents(out)
    runs = {d.name: Run(d, store) for d in out.iterdir() if (d / "result.json").exists()}
    cut = [("run", "end", n, run.cut, "-", CUT) for n, run in sorted(runs.items()) if run.cut]
    runs = {n: run for n, run in runs.items() if not run.cut or n in ("upstream", "ori")}
    further = [run for d in sorted(upstream_more(out).glob("*/result.json")) if not (run := Run(d.parent, Both(upstream_more(out).parents[1] / "contents", store))).cut]
    pairs = [(n, runs["upstream" + n], runs["ori" + n]) for n in (*PAIRS, *CLOCK, *SAME) if "upstream" + n in runs and "ori" + n in runs]
    upstream_runs = [r for n, r in runs.items() if n.startswith("upstream")]

    def compared(a, b):
        return [((kind, str(test), where), x, y) for kind, test, where, x, y in compare_runs(a, b, upstream_runs)]
    all_pairs = {n: compared(a, b) for n, a, b in pairs}
    keys = {n: {key for key, *_ in these} for n, these in all_pairs.items()}
    all_shapes = {n: {shape(d, store) for d in these} for n, these in all_pairs.items()}
    all_renamed = {n: {renamed(d, these, store) for d in these} for n, these in all_pairs.items()}
    rules = [r for r in examined() if fnmatch.fnmatch(out.name, r[0].partition(":")[0])]
    threads = [[*r[:4], r[4].removesuffix(" threads"), r[5]] for r in rules if r[4].endswith(" threads")]
    rules = [r for r in rules if not r[4].endswith(" threads")]

    def given(upstream, run, test, these, itself):
        """Whether another run of upstream has all that is not explained in a test, together, as ori has it. What else it has of its own
        there must differ between the other runs of upstream, too."""
        if run.outcome(test) != upstream.outcome(test):
            return False
        there = {(kind, test, where): y for kind, n, where, x, y in compare_runs(upstream, run, upstream_runs, (test,))
                 if str(n) == test and not (kind in WITH_TEXT and text(x, store) == text(y, run.store))}
        open_ = {key: b for key, (_, b, rule) in these.items() if key[1] == test and rule in UNEXPLAINED}
        return all(key in there and (there[key] == b or key[0] in WITH_TEXT and text(there[key], run.store) == text(b, store)) for key, b in open_.items()) \
            and all(key in these or any(key in r for r in itself) for key in there)
    judged = {False: ({}, {}), True: ({}, {})}  # by whether the pair is one of SAME
    (found, _), (pinned, _) = judged[False], judged[True]
    twins = [run for n, run in runs.items() if n.endswith(SAME)]

    def gone(key, a, b):
        """Whether a difference is not there in the pairs of SAME. Something that only one side has could be there
        under another name."""
        left = [k for k, d in pinned.items() if d[-1] in UNEXPLAINED and (k == key or k[:2] == key[:2] and "-" in d[3:5] and "-" in (a, b))]
        return not left and all(run.outcome(key[1]) == runs[side].outcome(key[1]) for run in twins for side in ("upstream", "ori"))

    def fresh(number, test, path, lines):
        """The entries whose marks begin to differ with this test in a pair of runs, and those that
        differed before; without the lines that rules explain."""
        def differing(test):
            sides = [without(lines, runs[side + number].value(test, path), store) for side in ("upstream", "ori")] if test else ([], [])
            return {(x, y) for x, y in zip(*sides) if x != y} if racy(*sides) else set()
        tests = [state[0] for state in runs["upstream" + number].states]
        position = tests.index(test)
        now, before = differing(test), differing(tests[position - 1] if position else None)
        return [{RACY.sub("0", x) for x, _ in found} for found in (now - before, now & before)]

    def marks(side, test, path, entries):
        """For each entry whether it was marked as racy in the runs of a side."""
        seen = {entry: set() for entry in entries}
        for n, run in runs.items():
            if n.startswith(side):
                for line in text(run.value(test, path), store).splitlines():
                    if (entry := RACY.sub("0", line)) in seen:
                        seen[entry].add(line == entry)
        return seen

    for number, upstream, _ in sorted(pairs, key=lambda pair: pair[0] not in SAME):
        these = all_pairs[number]
        judgement, done = judged[number in SAME]
        group = SAME if number in SAME else (*PAIRS, *CLOCK)
        forced = set(map(str, upstream.result.get("forced", ())))

        def others(names):
            lists = [compared(upstream, runs[n]) for n in names if n in runs and runs[n] is not upstream] if these else []
            return [{key: v for key, _, v in found} for found in lists], set().union(*(shapes(found, store) for found in lists))
        (itself, varying), (clock, varying_clock) = (others(["upstream" + n for n in names]) for names in ((SAME, ()) if number in SAME else (PAIRS, CLOCK)))
        balanced = shapes(these, store)
        judged_here = {}
        for key, a, b in these:
            kind, test, where = key
            if done.get(key) == (a, b):
                continue
            done[key] = a, b
            has_text = kind in WITH_TEXT
            if has_text and text(a, store) == text(b, store):
                continue
            # Pairs with one processor have only one thread, and must be equal.
            more = threads if number not in SAME and len(twins) == 4 and gone(key, a, b) else []
            matching = about((*rules, *more), kind, where, test)

            def raced(side, entry):
                return runs[("upstream", "ori")[side] + number].raced(test, where, entry)

            def beside(side, path):
                return runs[("upstream", "ori")[side] + number].value(test, path)
            lines, rule = by_rules(matching, *(text(v, store).splitlines() if has_text else [str(v)] for v in (a, b)), raced, beside)
            rest = without(lines, a, store), without(lines, b, store)
            only = shape((key, a, b), store)

            def same(runs, shapes):
                values = [r[key] for r in runs if key in r]
                return any(explained(rest[0], without(lines, v, store), rest[1]) if has_text else v == b for v in values) \
                    or only and only[0] in balanced & shapes
            if not rule:
                other = renamed((key, a, b), these, store)
                repeated = all(key in keys[n] or only and only in all_shapes[n] or other and other in all_renamed[n] for n in keys if n in group)
                if kind == "state" and racy(*rest):
                    entries, carried = fresh(number, test, where, lines)
                    if not entries and carried:
                        # They were reported where they began; what rules explain may be new.
                        sides = [[same if (same := RACY.sub("0", line)) in carried else line for line in text(v, store).splitlines()]
                                 for v in (a, b)]
                        if rule := by_rules(matching, *sides, raced)[1]:
                            if key not in judgement:
                                judged_here[key] = a, b, rule
                        continue
                    entries = entries or {RACY.sub("0", x) for x, y in zip(*rest) if x != y}
                    seen = list(zip(*(marks(side, test, where, entries).values() for side in ("upstream", "ori"))))
                    both, never = all(len(x) == len(y) == 2 for x, y in seen), any(x.isdisjoint(y) for x, y in seen)
                    at_forced = [bool(entries & fresh(n, test, where, lines)[0]) for n in CLOCK
                                 if n in keys and test in map(str, runs["upstream" + n].result.get("forced", ()))]
                    rule = "" if any(at_forced) else "proven" if both and at_forced \
                        else "" if never else "not repeated"
                elif kind == "state" and stamped(*rest, [without(lines, run.value(test, where), run.store) for run in (*upstream_runs, *further)]):
                    rule = "proven"
                elif same(itself, varying):
                    rule = "nondeterministic"
                elif test not in forced and same(clock, varying_clock):
                    rule = "clock"
                elif test in forced:
                    rule = ""
                elif any(key in r for r in itself):
                    rule = "unclear"
                elif not repeated:
                    rule = "not repeated"
            judged_here[key] = a, b, rule
        for test in {key[1] for key, d in judged_here.items() if d[-1] in UNEXPLAINED} if further else ():
            if any(given(upstream, run, test, judged_here, itself) for run in further):
                judged_here.update({key: (a, b, SEEN) for key, (a, b, rule) in judged_here.items() if key[1] == test and rule in UNEXPLAINED})
        for key, (a, b, rule) in judged_here.items():
            if key not in judgement or CLASSES.index(rule) > CLASSES.index(judgement[key][-1]):
                judgement[key] = *key, a, b, rule
    if len(twins) > 1:
        for key, (*difference, a, b, rule) in list(found.items()):
            marks = key[0] == "state" and racy(text(a, store).splitlines(), text(b, store).splitlines())
            if rule in ("", "unclear") and not marks:
                if gone(key, a, b):
                    found[key] = *difference, a, b, "timing"
                elif key in pinned:  # what is left, without the times
                    found[key] = *difference, *pinned[key][3:5], rule
    result = {**pinned, **found}
    return [*result.values(), *cut, *lost(out)]


def lost(out):
    """Whatever else is found, the script counts as open."""
    record = out / "events.json"
    if record.exists() and json.loads(record.read_text())["lost"]:
        return [("events", "", "", "-", "-", events.LOST)]
    return []


CUT = "not run (cut short)"
SEEN = "seen"
UNEXPLAINED = "", "unclear", "not repeated", events.LOST, CUT
CLASSES = *EXAMINED, "nondeterministic", SEEN, "clock", "timing", *UNEXPLAINED[::-1]


def is_open(found):
    return any(d[-1] in ("", "unclear") for d in found)


def count(found):
    counts = {}
    for kind, _, _, _, _, rule in found:
        counts[rule or kind] = counts.get(rule or kind, 0) + 1
    return " ".join(f"{k} {n}" for k, n in sorted(counts.items())) or "equal"


NORMALISED = {
    "trace2-time": "Times and durations in the output of the three targets of trace2.",
    "git-submodule": "The process of upstream's script git-submodule is left out, its children count as those of "
                     "the command that started it.",
    "side-band": "The protocol over a pipe: how much of the output of another program is sent in one packet depends on "
                 "its writes and on the time. Successive packets of the same side band are put together, and those of a "
                 "pack that git send-pack writes for git remote-http.",
    "httpd": "In the logs of Apache: the date, its process ids and the port of the client; the size of the answers of "
             "git receive-pack, which depends on the number of packets, see side-band, and of those to PROPFIND, which "
             "have inode numbers and times; the temporary names of git http-push, which have the hash of the token "
             "that Apache makes for the lock.",
    "curl": "In GIT_CURL_VERBOSE and GIT_TRACE_CURL: the date of an answer, the time of a file in the ETag of Apache and the address of a structure of libcurl. Data "
            "that arrives is shown in the pieces in which it could be read, which depends on the time; successive ones are "
            "put together, with their size. What is sent stays as it is. "
            "Of the records of TLS only the sizes, and not the dates of the certificate that the test makes.",
    "progress": "The rate in the progress of transfers, which is an amount for a time.",
    "scripts": "Shell scripts of upstream are programs in ori. They need no git to find git-sh-setup, and their own "
               "output is only known in ori; that of the programs they start is compared.",
    "temporary-name": "In arguments: the process id in the name of the temporary packs of git repack and in the reason "
                      "for the .keep file of git index-pack, and the random part of the name bitmap-ref-tips_XXXXXX. "
                      "Everywhere: that of the names .merge_file_XXXXXX, .merge_link_XXXXXX, git-blob-XXXXXX, shallow_XXXXXX, tmp_objdir-incoming-XXXXXX and objects/bundles/tmp_uri_XXXXXX (also with .temp), .gitsendemail.msg.XXXXXX, .gitsendemail.header.XXXXXX, the directories tmp.XXXXXXXXXX of mktemp and XXXXXXXXXX of git send-email, and "
                      "the hash in the name of shared indexes, which contain stat data, also in what test-tool dump-split-index shows.",
    "program-path": "A program in the directory of git's own ones is the same with or without the path: upstream's scripts "
                    "find it with $PATH, ori has no such scripts.",
    "trace-packet": "Lines of GIT_TRACE_PACKET that follow each other are shown one program after the other: a client and "
                    "its server write at the same time.",
    "trace2-format": "The conversions in the field fmt of the events of messages: ori has %s for all of them.",
    "trace2-process": "Events of trace2: the names of sessions and processes contain times and process ids; they are "
                      "numbered, in an order that depends on their events only. The lines of processes and threads that run at the same time come in any order; they "
                      "are shown one after the other. In the format of GIT_TRACE2_PERF, which has no names of sessions, the "
                      "lines are grouped by their depth and thread. Threads get "
                      "their numbers in the order in which they come to start; they are shown without them, sorted by "
                      "their events. The clients of the simple-ipc server are sorted too: any of its workers takes the next one.",
    "trace2-ancestry": "In the list of parents of a process: what started the script of the test.",
    "trace2-fsmonitor": "Tokens of the fsmonitor in events and in GIT_TRACE_FSMONITOR, and the names of its cookies there: the time, also where it stands alone, and the process id in them; the numbers of the "
                        "session and of the event are compared.",
    "ssh-key": "In arguments: the public keys that the test has made with ssh-keygen. The type and the comment stay; two keys "
               "of the same type and comment look the same. Which key signed is in the results of the tests.",
    "ssh-signature": "A file that is one whole binary signature of ssh-keygen: the numbers of the key and of the signature. Its "
                     "namespace, hash, kinds and lengths are compared.",
    "gpg-signature": "Likewise one of GnuPG: the time, and the numbers that follow from it.",
    "gzip": "The time in the header of what gzip has written; that there is none is shown.",
    "cron": "The name of the temporary file that git maintenance gives to crontab ends in random characters.",
    "tar": "Tar files in the trash directory are shown as the list of their members with everything in the headers.",
    "stdin": "Of what a program reads from its standard input only the part is compared that both have read; "
             "without a difference in buffers that is everything.",
    "worker": "What git checkout sends to its git checkout--worker is shown field by field: upstream sends a C structure, ori "
              "the same fields without the gaps. All fields are compared.",
    "order": "Two children may start in any order if they ran at the same time in a run of upstream, or in both orders "
             "in different ones.",
    "trace2-place": "Names and numbers of source lines there; both programs name their own source.",
    "zip": "Zip files are shown as the list of their members with everything in the directory and with their "
           "contents, indexes in their normal form.",
}
TRACE = [
    (re.compile(r"^\d\d:\d\d:\d\d\.\d{6} [^\s|]+:\d+(?=\|)", re.M), "<time> <place>"),
    (re.compile(r"(?<=\|)\d+\.\d{6}(?=\|)"), "<time>"),
    (re.compile(r"^\d\d:\d\d:\d\d\.\d{6} \S+:\d+ +(?=\S)", re.M), "<time> <place> "),
    (re.compile(r"(?<=\|) +\d+\.\d{6} (?=\|)"), " <time> "),
    (re.compile(r"(?<= elapsed:)\d+\.\d{6}"), "<time>"),
    (re.compile(r'"time":"[^"]*"'), '"time":"<time>"'),
    (re.compile(r'"file":"[^"]*","line":\d+'), '"file":"<place>"'),
    (re.compile(r'(?<="fmt":")(?:[^"\\]|\\.)*'), lambda m: re.sub(r"%[-+ 0#]*[\d*]*(?:\.[\d*]*)?(?:hh?|ll?|[jzt])?[a-zA-Z]", "%s", m[0])),
    (re.compile(r'"pid":\d+'), '"pid":"<pid>"'),
    (re.compile(r"(?m)^(<time> <place> \| d\d+ \|.*\| \[ch\d+\] pid:)\d+(?= (?:code:-?\d+|ready:\w+)$)"), r"\1<pid>"),
    # The time when the index was read or the daemon started, and its process
    (re.compile(r'("category":"(?:fsm_client","key":"query/command|fsmonitor","key":"request)","value":")\d{19}(?="\}$)', re.M), r"\1<time>"),
    (re.compile(r'(?<=:"builtin:)(\d+)\.\d+\.\d{8}T\d{6}\.\d{6}Z(?=:\d+"\}$)', re.M), r"\1.<pid>.<time>"),
    (re.compile(r'(?<="--keep=)((?:fetch|receive)-pack )\d+(?= on )'), r"\1<pid>"),
    (re.compile(r'"(t_abs|t_rel|t_total|t_min|t_max|ns_total|ns_min|ns_max)":[\d.]+'), r'"\1":"<time>"'),
]
HTTPD = re.compile(r"(?m)(?<=^127\.0\.0\.1 - )(\S+ )\[\d\d/[A-Z][a-z]{2}/\d{4}:\d\d:\d\d:\d\d \+0000\](?= \")"
                   r"|((?:POST \S+/git-receive-pack HTTP/1\.1\" 200|\"PROPFIND \S+ HTTP/1\.1\" 207) )\d+$"
                   r"|((?:PUT|MOVE) /\S+/objects/[0-9a-f]{2}/[0-9a-f]{38}_)[0-9a-f]{40}(?= )"
                   r"|^\[[A-Z][a-z]{2} [A-Z][a-z]{2} \d\d \d\d:\d\d:\d\d\.\d{6} \d{4}\](?= \[\w+:\w+\])"
                   r"|(?<=:(?:warn|info)\] )\[pid \d+(?::tid \d+)?\]|(?<=:notice\] )\[pid \d+(?::tid \d+)?\]|(?<=:error\] )\[pid \d+(?::tid \d+)?\]|(?<=\[client 127\.0\.0\.1:)\d+(?=\])")
CURL = re.compile(r"(?m)(?<=<= Recv header: [Dd]ate: )[A-Z][a-z]{2}, \d\d [A-Z][a-z]{2} \d{4} \d\d:\d\d:\d\d(?= GMT$)"
                  r"|(<= Recv header: ETag: (?:W/)?\"[0-9a-f]+-)[0-9a-f]+(?=\"$)"
                  r"|(?<=== Info: Found bundle for host: )0x[0-9a-f]+(?= )"
                  # The certificate of the test's server and the records of TLS, which depend on random numbers; not their sizes
                  r"|(?:(?<=^== Info:  start date: )|(?<=^== Info:  expire date: ))[A-Z][a-z]{2} [ \d]\d \d\d:\d\d:\d\d \d{4} GMT$"
                  r"|(?:(?<=^=> Send SSL data: )|(?<=^<= Recv SSL data: )).+$"
                  r"|(?<=(?:iB|es) \| )(?:\d+\.\d\d [KMGT]iB|\d+ bytes?)(?=/s)")
RECEIVED = re.compile(r"(?:^((?:\d\d:\d\d:\d\d\.\d{6} \S+ +)?)<= Recv data, \d+ bytes \(0x[0-9a-f]+\)\n(?:^(?:\d\d:\d\d:\d\d\.\d{6} \S+ +)?<= Recv data: .*\n)+)+", re.M)
# What started the script of the test, that is run.py and what it runs below
STARTED = re.compile(r"""(?m)(?:(?<="ancestry":\[)|(?<=\| ancestry:\[))((?:.*[, ])?"?bash"?[, ])"?[Pp]ython[^\]]*""")
# GIT_TRACE2_PERF: depth and thread
PERF = re.compile(r"<time> <place> \| (d\d+) \| (\S+) +\|")
PERFS = re.compile(r"(?:^<time> <place> \| d\d+ \| \S+ +\|.*\n)+", re.M)
# GIT_TRACE_FSMONITOR: the process id in the names of its cookies and tokens, and times that stand for a token
FSMONITOR = re.compile(r"(?m)(?:(?<=^cookie-wait: ')|(?<=^cookie-seen: ')|(?<=/\.git/fsmonitor--daemon/cookies/))\d+(?=-\d+')"
                       r"|(?:(?<=^requested token: )|(?<=^fsmonitor: unsupported V1 protocol '))\d{19}(?='?$)"
                       r"|(?:(?<=^requested token: builtin:\d)|(?<=^response token: builtin:\d))\.\d+\.\d{8}T\d{6}\.\d{6}Z(?=:\d+$)"
                       r"|(?<=^Truncate: mark \(\d,)\d{10}(?=\)$)")
IS_TRACE = re.compile(r'^\d\d:\d\d:\d\d\.\d{6} [^\s|]+:\d+[ |]|^\{"event":', re.M)


PACKET = re.compile(r"(?:\d\d:\d\d:\d\d\.\d{6} \S+ +)?packet: +(\S+)[<>]")
PACKETS = re.compile(rf"(?:^{PACKET.pattern.replace('(\\S+)', '\\S+')}.*\n)+", re.M)
SESSION = re.compile(r"\d{8}T\d{6}\.\d{6}Z-[^-/\"]*-P[0-9a-f]{8}")


def unnumbered(thread, lines):
    """The lines of a thread that got its number when it started, which varies; those of a worker of the
    simple-ipc server in pieces, one for each client."""
    if not (m := re.match(r"th\d+:(.*)", thread or "")):
        return None
    lines = [line.replace(thread, f"th<>:{m[1]}", 1) for line in lines]
    starts = [0, *(i for i, line in enumerate(lines) if i and m[1] == "ipc-worker" and re.match(
        r'\{"event":"region_enter".*"label":"handle_client"\}$|.*\| region_enter \|.*\| label:handle_client$', line)), len(lines)]
    return ["".join(lines[i:j]) for i, j in itertools.pairwise(starts)]


def by_depth(value):
    """The lines of GIT_TRACE2_PERF by depth and thread."""
    groups, out = {}, []
    for line in value.splitlines(keepends=True):
        groups.setdefault(PERF.match(line).groups(), []).append(re.sub(r"(\| d\d+ \| th\d+:\S+) +", r"\1 ", line))
    for (depth, thread), lines in groups.items():
        pieces = unnumbered(thread, lines)
        out += [(depth, 0, "".join(lines))] if pieces is None else [(depth, 1, piece) for piece in pieces]
    return "".join(piece for *_, piece in sorted(out))


def by_process(value):
    """Numbers instead of the names of the sessions in events, and the lines of each together: those of a
    process, then its children, sorted by their events. Threads get their numbers when they start and
    are sorted likewise; the workers of the simple-ipc server share the clients."""
    groups, below, numbers = {}, {}, {}
    for line in value.splitlines(keepends=True):
        m = re.match(r'\{"event":"[^"]*","sid":"([^"]*)","thread":"([^"]*)"', line)
        groups.setdefault(tuple(m[1].split("/")) if m else (), {}).setdefault(m and m[2], []).append(line)
    for session in list(groups):
        for n in range(len(session)):  # the parent may write to another file
            if session[:n + 1] not in below.setdefault(session[:n], []):
                below[session[:n]].append(session[:n + 1])

    def by_thread(session):
        parts = []
        for thread, lines in groups.get(session, {}).items():
            if (pieces := unnumbered(thread, lines)) is None:
                yield from lines
            else:
                parts += pieces
        yield from sorted(parts, key=lambda part: SESSION.sub("<>", part))

    @functools.cache
    def events(session):
        own = "".join(by_thread(session))
        return SESSION.sub("<>", own), tuple(sorted(map(events, below.get(session, ())))), own

    def shown(session):
        yield events(session)[2]
        for child in sorted(below.get(session, ()), key=lambda s: events(s)[:2]):
            numbers.setdefault(child[-1], len(numbers))
            yield from shown(child)
    return SESSION.sub(lambda m: f"<{numbers.setdefault(m[0], len(numbers))}>", "".join(shown(())))


def decoded(data):
    """Other bytes than UTF-8 become surrogates, which no text has."""
    return snapshot.parse_index(data, [], {}) if data[:4] == b"DIRC" else data.decode(errors="surrogateescape")


def extra_time(m):
    """The field "extended timestamp" of a member with the time as a number, as numbers count as such."""
    return f"{m[1]} <{int.from_bytes(bytes.fromhex(m[2]), 'little')}>"


def members(data):
    """The members of the zip file in the data, which may have a text before it."""
    start, out = data.index(b"PK\3\4"), io.BytesIO()
    out.write(data[start:])
    with zipfile.ZipFile(out) as z:
        parts, comment = [(i, z.read(i)) for i in z.infolist()], z.comment
    shown = [f"== {i.filename} mode {i.external_attr >> 16:o} attributes {i.external_attr & 0xffff:x} {i.internal_attr:x} "
             f"time {i.date_time} method {i.compress_type} flags {i.flag_bits:x} versions {i.create_system} {i.create_version} "
             f"{i.extract_version} extra {re.sub('^(555405000[1-7])([0-9a-f]{8})$', extra_time, i.extra.hex())} comment {i.comment!r}\n{decoded(d)}" for i, d in parts]
    return "\n".join([decoded(data[:start]) + f"zip comment {comment!r}", *shown])


def archive(data):
    """The members of a tar file."""
    with tarfile.open(fileobj=io.BytesIO(data)) as t:
        parts = [(i, t.extractfile(i).read() if i.isreg() else b"") for i in t]
        common = t.pax_headers
    return "\n".join([f"tar {len(data)} bytes {sorted(common.items())}",
                      *(f"== {i.name} type {i.type!r} mode {i.mode:o} time {i.mtime} owner {i.uid} {i.gid} {i.uname} {i.gname} "
                        f"device {i.devmajor} {i.devminor} link {i.linkname} {sorted(i.pax_headers.items())}\n{decoded(d)}"
                        for i, d in parts)])


def packets(data):
    """The packets of the protocol, or None. Each begins a line with "= ", the lines that it has after
    that begin with "+ ", and those without contents are "# 0000" etc. Successive parts of
    a side band are put together, and all of one while a pack is sent: what git pack-objects writes to its two
    pipes comes in any order."""
    out, position, pack = [], 0, {}
    while position < len(data):
        if not re.fullmatch(rb"[0-9a-f]{4}", header := data[position:position + 4]):
            if not out or out[-1][1] != "# 0000":
                return None
            # What git send-pack --helper-status writes for git remote-http
            out.append((None, "= " + readable(data[position:])))
            break
        size = int(header, 16)
        if size < 4:
            out.append((None, f"# {header.decode()}"))
            pack = {}
        elif position + size > len(data):
            return None
        else:
            line = data[position + 4:position + size]
            band = line[:1] if len(line) > 1 and line[0] in (1, 2) else b""
            if line[:4] == b"PACK" or out and out[-1][0] == b"PACK":
                band, line = b"PACK", b" " + line
            if band and out and out[-1][0] == band:
                out[-1] = band, out[-1][1] + line[1:]
            elif pack and band in pack:
                out[pack[band]] = band, out[pack[band]][1] + line[1:]
            else:
                if band and not pack and line[1:5] == b"PACK" and out and out[-1][0] == b"\2":
                    pack[b"\2"] = len(out) - 1
                if band and (pack or line[1:5] == b"PACK"):
                    pack[band] = len(out)
                out.append((band, line))
        position += max(size, 4)
    return "\n".join(shown if band is None else "= " + readable(shown[1:] if band == b"PACK" else shown).replace("\n", "\n+ ")
                     for band, shown in out)


def received(m):
    """One piece of data with the total of the sizes."""
    lines = [line.partition("<= Recv data")[2] for line in m[0].splitlines()]
    size = sum(int(line.split()[1]) for line in lines if line.startswith(", "))
    return f"{m[1]}<= Recv data, {size} bytes: {''.join(line[2:] for line in lines if line.startswith(': '))}\n"


def readable(value, is_file=False):
    if b"PK\3\4" in value and b"PK\5\6" in value:
        try:
            return members(value)
        except (zipfile.BadZipFile, ValueError, OSError):
            pass
    if value[257:262] == b"ustar" and is_file:
        try:
            return archive(value)
        except (tarfile.TarError, EOFError):
            pass
    if value[:3] == b"\x1f\x8b\x08" and any(value[4:8]):
        value = value[:4] + b"<time>" + value[8:]
    if value[:1] in (b"\x88", b"\x89") and is_file:
        with contextlib.suppress(ValueError, IndexError):
            return f"binary signature: {signature_packets(value)}\n"
    if value.startswith(b"SSHSIG") and is_file:
        try:
            return f"binary SSH signature: {ssh_signature(value)}\n"
        except ValueError:
            pass
    value = SPLIT_BASE.sub("<>", RANDOM.sub("<>", value.decode(errors="surrogateescape")))
    value = FSMONITOR.sub("<>", value)
    value = HTTPD.sub(r"\g<1>\g<2>\g<3><>", value)
    value = RECEIVED.sub(received, CURL.sub(r"\g<1><>", value))
    value = PACKETS.sub(lambda m: "".join(sorted(m[0].splitlines(keepends=True), key=lambda line: PACKET.match(line)[1])), value)
    if IS_TRACE.search(value):
        for pattern, replacement in TRACE:
            value = pattern.sub(replacement, value)
        value = STARTED.sub(r"\1<run.py>", value)
        value = PERFS.sub(lambda m: by_depth(m[0]), value)
        value = by_process(value)
    return value


def text(value, store):
    return shown_text(value, store) if isinstance(value, (str, bytes)) else str(value)


@functools.lru_cache(1 << 9)
def shown_text(value, store):
    head = ""
    if isinstance(value, str) and (m := re.match(r"(\S+) ([0-9a-f]{40}) (.*)", value)):
        head, value = f"{m[1]} {m[3]}\n", store.get(m[2])
    if not isinstance(value, bytes):
        return str(value)
    # What git remote-http answers before it hands the connection over
    helper = re.match(rb"stateless-connect\n(?:[a-z-]*\n)+(?=[0-9a-f]{4})|", value)[0]
    found = packets(value[len(helper):]) if value else None
    return head + (readable(value, head.startswith("file ")) if found is None else helper.decode() + found)


def show(difference, store, verbose):
    kind, test, where, a, b, rule = difference
    print(f"{rule + ' ' if rule else ''}{kind} .{test} {where[:400]}")
    lines = list(difflib.unified_diff(text(a, store).splitlines(), text(b, store).splitlines(), "upstream", "ori",
                                      lineterm="", n=1 if verbose else 0))[2:]
    for line in lines[:None if verbose else 8]:
        print("    " + line[:None if verbose else 300])


def fields(a, b, store):
    """What differs, short: the first words of the lines and the words that are not the same."""
    x, y = (text(v, store).splitlines() for v in (a, b))
    if len(x) != len(y):
        return f"{len(x)} lines, {len(y)} lines"
    shown = []
    for one, two in zip(x, y):
        p, q = one.split(), two.split()
        if p != q:
            words = [f"{p[i - 1] if i else ''} {v} -> {w}" for i, (v, w) in enumerate(zip(p, q)) if v != w]
            name = one.split("\t")[0].split(" ")[-1] if "\tstat " in one else ""
            shown.append(f"{name}: {', '.join(words)}" if len(p) == len(q) else f"{one} -> {two}")
    more = f"; and {len(shown) - 5} more lines" if len(shown) > 5 else ""
    return repr("; ".join(shown[:5])[:300])[1:-1] + more


def recorded(label, lane):
    """The directories of a label, that is of its parts (parts.py), if they belong together, and what is wrong otherwise."""
    state, problems, seen = label.parent, [], {}
    bases = [base for base in [label, *sorted(state.glob(f"{label.name}.*"))] if (base / "build.json").exists()]
    builds = {base: json.loads((base / "build.json").read_text()) for base in bases}
    for base in bases:
        if differing := [key for key in ("upstream", "ori", "harness") if builds[base].get(key) != builds[bases[0]].get(key)]:
            problems.append(f"{base.name} has other {', '.join(differing)} than {bases[0].name}")
        if builds[base].get("left out") != builds[bases[0]].get("left out") and not base.name.endswith(".t1517"):
            problems.append(f"{base.name} left out other programs than {bases[0].name}")
        for done in (base / lane).glob("*/done"):
            if (first := seen.setdefault(done.parent.name, base)) is not base:
                problems.append(f"{done.parent.name} is in {first.name} and {base.name}")
    return bases, problems


def many(function, outs, jobs):
    """map(function, outs), with this number of processes."""
    if jobs == 1:
        return map(function, outs)
    with cf.ProcessPoolExecutor(jobs) as pool:
        return list(pool.map(function, outs))


def listing(out, found, store, everything=False, kind=None, verbose=True):
    """What is not explained in a script, or everything."""
    with contextlib.redirect_stdout(io.StringIO()) as shown:
        print(f"== {out.name}: {count(found)}{'' if (out / 'done').exists() else ', NOT COMPLETE'}")
        for d in found:
            if (everything or d[-1] in UNEXPLAINED) and kind in (None, d[0]):
                show(d, store, verbose)
    return shown.getvalue()


def evaluated(out):
    """The line of a script in the summary, its listing(), and for the end of the summary the lines of its differences,
    what it left running and the programs whose end is not known."""
    store = contents(out)
    upstream, ori, total, servers, unknown = Run(out / "upstream", store), Run(out / "ori", store), 0, set(), {}
    todo = list(ori.processes)
    while todo:
        process = todo.pop()
        total += 1
        todo += process.children
        if process.observed and process.status is None:
            unknown.setdefault((out.name, process.test, " ".join(process.argv)[:200]), None)
    for side in "upstream", "ori":
        servers.update((out.name, side, command) for run in out.glob(f"{side}*/result.json")
                       for command in json.loads(run.read_text()).get("left", ()))
    found, lines = differences(out, store), []
    for kind, test, where, a, b, rule in found:
        if rule in (*UNEXPLAINED, SEEN, "clock", "timing", *EXAMINED[2:]):
            shown = fields(a, b, store) if kind in WITH_TEXT else f"{a} -> {b}"
            lines.append("\t".join((out.name, str(test), rule or "always", kind, repr(where)[1:-1].replace(str(WORK), "<work>")[:300],
                                    shown.replace(str(WORK), "<work>"))))
    row = "\t".join(map(str, (out.name, len(ori.states), total, "timeout" if ori.result["timeout"] else ori.result["exit"], count(found))))
    return row, listing(out, found, store), lines, servers, unknown


@functools.cache
def rules_and_programs():
    """The sum of all that the evaluation consists of."""
    here = Path(__file__).parent
    return hashlib.sha256("".join(f"{path.name} {hashlib.sha256(path.read_bytes()).hexdigest()}\n" for directory in (here, here.parent)
                                  for path in sorted(directory.glob("*.[pt][ys]*"))).encode()).hexdigest()


def saved(out):
    """evaluated(), which is kept for a script that is complete, until a program, a table or a recording changes."""
    base = out.parents[1]
    key = [rules_and_programs(), sys.platform, str(WORK), str(out), (base / "build.json").read_text() if (base / "build.json").exists() else ""]
    for directory in out, upstream_more(out):
        key += sorted(f"{path.relative_to(directory)} {(st := path.stat()).st_size} {st.st_mtime_ns}" for path in directory.rglob("*") if path.is_file()), "|"
    key = hashlib.sha256(json.dumps(key).encode()).hexdigest()
    path = base / "evaluated" / out.parent.name / out.name
    if path.exists() and (kept := json.loads(path.read_text()))[0] == key:
        row, listed, lines, servers, unknown = kept[1]
        return row, listed, lines, set(map(tuple, servers)), dict.fromkeys(map(tuple, unknown))
    row, listed, lines, servers, unknown = result = evaluated(out)
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_name(f"{path.name}.{os.getpid()}")
    temporary.write_text(json.dumps([key, [row, listed, lines, sorted(servers), list(unknown)]]))
    temporary.rename(path)
    return result


def described(out, everything=False, kind=None, verbose=True):
    if (out / "done").exists() and (everything, kind, verbose) == (False, None, True):
        return saved(out)[1]
    store = contents(out)
    return listing(out, differences(out, store), store, everything, kind, verbose)


def summary(bases, lane, jobs=1, texts=None):
    base, build = bases[0], json.loads((bases[0] / "build.json").read_text())
    for name in "upstream", "ori":
        version = dict(line.split(": ", 1) for line in build[name]["version"].splitlines() if ": " in line)
        print(f"# {name}: commit {version.get('built from commit', 'unknown')}, sha256 of git {build[name]['programs']['bin/git']}")
    print(f"# lane {lane}")
    # The same recordings have other classes with other rules.
    evaluation = ("compare.py", "processes.py", "snapshot.py", "packs.py", "differences.tsv", "bitmaps.tsv")
    print(f"# evaluated with {' '.join(f'{name} {hashlib.sha256(Path(__file__).with_name(name).read_bytes()).hexdigest()[:16]}' for name in evaluation)}")
    if LOCAL:
        print(f"# and with {len(LOCAL.splitlines())} rules that are not in the repository, {hashlib.sha256(LOCAL.encode()).hexdigest()[:16]}")
    print(f"# parts: {' '.join(b.name for b in bases)}")
    done = {p.parent.name for b in bases for p in b.glob(f"{lane}/*/done")}
    missing = [name[:-3] for name in parts.in_scope(WORK / "upstream/t") if name[:-3] not in done]
    print(f"# in scope and NOT RECORDED: {len(missing)} {' '.join(missing)}" if missing else "# all scripts in scope are recorded")
    for b in bases:
        if b is base or b.name.endswith(".t1517"):
            print(f"# left out on both sides in {b.name}: {' '.join(json.loads((b / 'build.json').read_text()).get('left out', [])) or 'nothing'}")
    for name, found in programs.one_sided(build).items():
        print(f"# only {name} has: {' '.join(found) or 'nothing'}")
    print("# script\ttests\tprocesses\tstatus of ori\tdifferences")
    unexplained, servers, unknown = [], set(), {}
    for row, listed, *more in many(saved, sorted((p.parent for b in bases for p in b.glob(f"{lane}/*/done")), key=lambda out: out.name), jobs):
        print(row, flush=True)
        if texts:
            print(listed, end="", file=texts)
        unexplained += more[0]
        servers |= more[1]
        unknown.update(more[2])
    print("# script\truns before the last one, repeated since fseventsd started again meanwhile, see events.py")
    for out in sorted((p for b in bases for p in b.glob(f"repeated/{lane}/*")), key=lambda out: out.name):
        print(out.name.replace(".", "\t"), count(differences(out)), sep="\t")
    print("# script\truns before the last one, repeated with --again since they were cut short")
    for out in sorted((p for b in bases for p in b.glob(f"cut/{lane}/*")), key=lambda out: out.name):
        print(out.name.replace(".", "\t"), count(differences(out)), "; ".join(f"{d[2]}: {d[3]}" for d in differences(out) if d[-1] == CUT), sep="\t")
    print("# script\tprogram that a run of this side left running, also if both did")
    for name, side, command in sorted(servers):
        print(name, side, command[:300].replace(str(WORK), "<work>"), sep="\t")
    print("# script\ttest\tprogram of ori started by a shell that did not call exit(): a signal, or it was still running. If upstream's did, that is a difference")
    for place in unknown:
        print(*(str(v).replace(str(WORK), "<work>") for v in place), sep="\t")
    print("# script\ttest\tclass\tkind\twhere\tupstream -> ori")
    for line in unexplained:
        print(line)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--label", default="state", help="with all its parts, LABEL.*")
    ap.add_argument("--lane", default="sha1-files")
    ap.add_argument("--kind")
    ap.add_argument("--summary", action="store_true", help="one line for each script, to be committed")
    ap.add_argument("--text", help="with --summary: a file for what -v prints, of the scripts that are complete")
    ap.add_argument("--jobs", type=int, default=1)
    ap.add_argument("--all", action="store_true", help="also what is classified")
    ap.add_argument("-v", "--verbose", action="store_true")
    ap.add_argument("scripts", nargs="*")
    a = ap.parse_args()
    sys.stdout.reconfigure(errors="backslashreplace")
    bases, problems = recorded(WORK / "state" / a.label, a.lane)
    if problems or not bases:
        sys.exit("\n".join(problems) or f"nothing is recorded as {a.label}")
    if a.summary:
        with open(a.text, "w", errors="backslashreplace") if a.text else contextlib.nullcontext() as texts:
            summary(bases, a.lane, a.jobs, texts)
        return
    outs = sorted((out for b in bases for out in b.glob(f"{a.lane}/*") if (out / "ori/result.json").exists() and
                   (not a.scripts or any(out.name.startswith(s) for s in a.scripts))), key=lambda out: out.name)
    for listed in many(functools.partial(described, everything=a.all, kind=a.kind, verbose=a.verbose), outs, a.jobs):
        print(listed, end="", flush=True)


for pattern in TEMPORARY, RANDOM, SSH_KEY, EXEC_PATH, HTTPD, CURL, SESSION, *(p for p, _ in TRACE):
    accepting(pattern.pattern, pattern.flags, "compare.py")


if __name__ == "__main__":
    main()
