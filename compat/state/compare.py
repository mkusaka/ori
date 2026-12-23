#!/usr/bin/env python3
"""Evaluates what run.py recorded.

usage: compare.py [--label LABEL] [--lane LANE] [--summary] [-v] [SCRIPT...]

A difference is found once, where it begins: the state of a path is reported
for the first test after which it differs, and again only if it was equal in
between.
"""
import argparse, collections, difflib, fnmatch, io, json, os, re, tarfile, zipfile, zlib
from pathlib import Path

import processes, snapshot

ROOT = Path(__file__).resolve().parents[2]
WORK = Path(os.environ.get("ORI_WORK", ROOT / ".work"))


class Run:
    def __init__(self, directory):
        self.result = json.loads((directory / "result.json").read_text())
        self.states = [json.loads(line) for line in open(directory / "states.jsonl")]
        log = zlib.decompress((directory / "log.z").read_bytes())
        self.processes = processes.read(log, [size for _, size, _, _ in self.states])
        self.tap = (directory / "tap").read_text(errors="surrogateescape").splitlines()


def split(line):
    """The normal form of a state and the hash of the bytes behind it."""
    normal, _, raw = line.partition(" | ")
    return normal, raw


def compare_states(a, b):
    """(kind, test, path, value of a, value of b)"""
    left, right, different = {}, {}, {}
    for (test, _, changed, removed), (test_b, _, changed_b, removed_b) in zip(a.states, b.states):
        if test != test_b:
            yield "state", test, "", test, test_b
            return
        for state, new, old in (left, changed, removed), (right, changed_b, removed_b):
            state.update(new)
            for path in old:
                state.pop(path, None)
        for path in sorted({*changed, *removed, *changed_b, *removed_b}):
            x, y = left.get(path, "-"), right.get(path, "-")
            kind = None if x == y else "layout" if split(x)[0] == split(y)[0] else "state"
            if kind and different.get(path) != kind:
                yield kind, test, path, x, y
            different[path] = kind
    if len(a.states) != len(b.states):
        yield "state", "end", "", f"{len(a.states)} tests", f"{len(b.states)} tests"


TEMPORARY = re.compile(r"(?<=/\.tmp-)\d+(?=-pack)|(?<=^--keep=fetch-pack )\d+(?= on )|(?<=^--keep=receive-pack )\d+(?= on )"
                       r"|(?<=/bitmap-ref-tips_)\w{6}$|(?<=^--keep-pack=\.tmp-)\d+(?=-pack)")
RANDOM = re.compile(r"(?<=\.merge_(?:file|link)_)\w{6}\b|(?<=/git-blob-)\w{6}(?=/)|(?<=sharedindex\.)[0-9a-f]{40,64}\b")


def name(process):
    program = process.argv[0] if process.argv else process.program
    return [program.rsplit("/", 1)[-1], *(RANDOM.sub("<>", TEMPORARY.sub("<>", a)) for a in process.argv[1:])]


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


def longest(a, b):
    """The positions of a longest common subsequence. SequenceMatcher looks for long blocks
    instead: of two processes that change places in a loop, it moves whole rounds."""
    start, x, y = 0, len(a), len(b)
    while start < min(x, y) and a[start] == b[start]:
        start += 1
    while min(x, y) > start and a[x - 1] == b[y - 1]:
        x, y = x - 1, y - 1
    found = [(i, i) for i in range(start)] + [(x + i, y + i) for i in range(len(a) - x)]
    if (x - start) * (y - start) > 4_000_000:
        blocks = difflib.SequenceMatcher(None, a[start:x], b[start:y], autojunk=False).get_matching_blocks()
        return sorted(found + [(start + m.a + i, start + m.b + i) for m in blocks for i in range(m.size)])
    # rows[i][j]: the length for a[i:x] and b[j:y]
    rows = [[0] * (y - start + 1)]
    for i in range(x - 1, start - 1, -1):
        row, below = [0] * (y - start + 1), rows[-1]
        for j in range(y - start - 1, -1, -1):
            row[j] = below[j + 1] + 1 if a[i] == b[start + j] else max(below[j], row[j + 1])
        rows.append(row)
    rows.reverse()
    i, j = 0, 0
    while i < x - start and j < y - start:
        if a[start + i] == b[start + j]:
            found.append((start + i, start + j))
            i, j = i + 1, j + 1
        elif rows[i + 1][j] >= rows[i][j + 1]:
            i += 1
        else:
            j += 1
    return sorted(found)


def compare_processes(a, b, where):
    a, b = list(a), list(b)
    keys = [["\0".join(name(p)) for p in side] for side in (a, b)]
    matches = longest(*keys)
    pairs = [(a[i], b[j]) for i, j in matches]
    only = [[p for i, p in enumerate(side) if i not in used] for side, used in zip((a, b), map(set, zip(*matches) if matches else ((), ())))]
    moved = []
    for p in list(only[0]):
        q = next((q for q in only[1] if name(q) == name(p)), None)
        if q:
            only[0].remove(p)
            only[1].remove(q)
            pairs.append((p, q))
            if not any(r is not x and processes.overlap(r, x) for x, side in ((p, a), (q, b)) for r in side):
                moved.append(p)
    if moved:
        yield "order", moved[0].test, where, *("\n".join(" ".join(name(p)) for p in side) for side in (a, b))
    for side, values in zip(only, (("started", "-"), ("-", "started"))):
        for p in side:
            yield "started", p.test, f"{where} > {' '.join(name(p))}", *values
    for p, q in pairs:
        here = f"{where} > {' '.join(name(p))}" if where else " ".join(name(p))
        if p.status != q.status:
            yield "status", p.test, here, p.status, q.status
        if p.signals != q.signals:
            yield "signals", p.test, here, p.signals, q.signals
        for stream, kind in (1, "stdout"), (2, "stderr"):
            if p.observed and q.observed and p.streams[stream][1:] != q.streams[stream][1:]:
                yield kind, p.test, here, *(
                    data if len(data) == size else data + f"\n<cut, {size}, {hashed:x}>\n".encode()
                    for data, size, hashed in (p.streams[stream], q.streams[stream]))
        yield from compare_processes(children(p), children(q), here)


def compare_runs(a, b):
    for op, i1, i2, j1, j2 in difflib.SequenceMatcher(None, a.tap, b.tap, autojunk=False).get_opcodes():
        if op != "equal":
            yield "tap", 0, "", "\n".join(a.tap[i1:i2]), "\n".join(b.tap[j1:j2])
    yield from compare_states(a, b)
    tests = sorted({p.test for p in a.processes} | {p.test for p in b.processes})
    for test in tests:
        yield from compare_processes(*([p for p in r.processes if p.test == test] for r in (a, b)), "")


def examined():
    lines = Path(__file__).with_name("differences.tsv").read_text().splitlines()
    return [line.split("\t") for line in lines if line and not line.startswith("#")]


def racy(a, b):
    """Whether the lines differ only in the size 0 of entries that agree with their file."""
    pairs = [(x, y) for x, y in zip(a, b) if x != y]
    return len(a) == len(b) and all(
        re.sub(r"(?<=\tstat file size )\d+", "0", x) == re.sub(r"(?<=\tstat file size )\d+", "0", y)
        and "\tstat file size 0 " in x + y for x, y in pairs)


def explained(a, again, b):
    """Whether b differs from a only as the second run of upstream does: only lines are
    missing or additional that are so there, too, only words differ that differ there, too, or
    in both only entries of an index are marked as racy (size 0) or not. The arguments are lists
    of lines."""
    x, y, z = map(collections.Counter, (a, again, b))
    if all(min(x[line], y[line]) <= z[line] <= max(x[line], y[line]) for line in {*a, *again, *b}):
        return True
    if racy(a, again) and racy(a, b):
        return True
    words = [re.split(r"(\s+)", "\n".join(v)) for v in (a, again, b)]
    return len(set(map(len, words))) == 1 and all(x != y for x, y, z in zip(*words) if x != z)


def without(lines, value, store):
    return [line for line in text(value, store).splitlines() if not re.fullmatch(lines, line)]


EXAMINED = "environment", "display", "implementation", "proven", "finding"


def by_rules(rules, a, b):
    """The lines that rules explain, as an expression, and the class: the last one in EXAMINED
    of the rules that are needed, or empty if something is left. a and b are lists of lines."""
    for _, _, _, lines, rule, _ in rules:
        if lines == "*" or lines == "order" and sorted(a) == sorted(b):
            return "(?!)", rule
    rules = [r for r in rules if r[3] not in ("*", "order")]
    explained = "|".join(r[3] for r in rules) or "(?!)"
    left = [[line for line in lines if not re.fullmatch(explained, line)] for lines in (a, b)]
    changed = (collections.Counter(a) - collections.Counter(b)) + (collections.Counter(b) - collections.Counter(a))
    needed = [r[4] for r in rules if any(re.fullmatch(r[3], line) for line in changed)]
    return explained, max(needed, key=EXAMINED.index) if needed and left[0] == left[1] else ""


OBJECT = re.compile(r"((?:.*/)?objects/[0-9a-f]{2}/)(?:[0-9a-f]{38}|[0-9a-f]{62})$")


def shape(difference, store):
    """What only one side has, without object names and numbers, and which side it is. What a test
    names after an object with the time of the clock or a process id is new in each run."""
    (kind, test, where), a, b = difference
    if "-" not in (a, b) or kind not in ("state", "started"):
        return None
    what = text(b if a == "-" else a, store) if kind == "state" else ""
    if OBJECT.match(where):
        where = "<object>"
    else:
        where, what = (re.sub(r"\b[0-9a-f]{40,64}\b|\d+", "<>", v) for v in (where, what))
    return (kind, test, where, what), a == "-"


def shapes(compared, store):
    """The shapes of which both sides have the same number."""
    counts = collections.Counter(s for d in compared if (s := shape(d, store)))
    return {what for what, side in counts if counts[what, True] == counts[what, False]}


PAIRS = "", "-2", "-3"
CLOCK = "upstream-tick", "upstream-tock"  # see Recorder in run.py


def differences(out):
    """[(kind, test, where, upstream, ori, class)] of all pairs of runs, each difference
    once. The class is one of differences.tsv or
      nondeterministic  another run of upstream differs there in the same way
      clock             likewise, but only a run in which the clock was forced
      unclear           one differs there in another way
      proven            another pair does not have the difference, which is only the mark of racy
                        entries of an index: proofs.py shows that it depends on the clock
      not repeated      another pair does not have the difference; the cause is not known
    or empty, if it was in all pairs."""
    runs = {d.name: Run(d) for d in out.iterdir() if (d / "result.json").exists()}
    pairs = [(runs["upstream" + n], runs["ori" + n]) for n in PAIRS if "upstream" + n in runs and "ori" + n in runs]
    store = snapshot.Store(out.parents[1] / "contents")

    def compared(a, b):
        return [((kind, str(test), where), x, y) for kind, test, where, x, y in compare_runs(a, b)]
    all_pairs = [compared(*pair) for pair in pairs]
    rules = [r for r in examined() if fnmatch.fnmatch(out.name, r[0])]
    found, known = [], set()
    for (upstream, _), these in zip(pairs, all_pairs):
        def others(names):
            lists = [compared(upstream, runs[n]) for n in names if n in runs and runs[n] is not upstream] if these else []
            return [{key: v for key, _, v in found} for found in lists], set().union(*(shapes(found, store) for found in lists))
        (itself, varying), (forced, varying_forced) = others(["upstream" + n for n in PAIRS]), others(CLOCK)
        balanced, objects = shapes(these, store), {}
        for key, a, b in these:
            kind, test, where = key
            has_text = kind in ("state", "stdout", "stderr", "order")
            if key in known or has_text and text(a, store) == text(b, store):
                continue
            matching = [r for r in rules if (re.fullmatch(r[1], kind) if r[1] != "*" else has_text) and re.fullmatch(r[2], where, re.S)]
            lines, rule = by_rules(matching, *(text(v, store).splitlines() if has_text else [] for v in (a, b)))
            rest = without(lines, a, store), without(lines, b, store)
            only = shape((key, a, b), store)

            def same(runs, shapes):
                return any(key in r and explained(rest[0], without(lines, r[key], store), rest[1]) for r in runs) \
                    or only and only[0] in balanced & shapes
            if not rule:
                if same(itself, varying):
                    rule = "nondeterministic"
                elif same(forced, varying_forced):
                    rule = "clock"
                elif any(key in r for r in itself):
                    rule = "unclear"
                elif any(key not in {k for k, *_ in other} for other in all_pairs):
                    rule = "proven" if kind == "state" and racy(*rest) else "not repeated"
                if m := OBJECT.match(where):
                    objects[m[1]] = rule
            found.append((kind, test, where, a, b, rule))
        # The directories of such objects.
        found = [(*d[:5], objects.get(d[2], d[5]) if d[5] in UNEXPLAINED else d[5]) for d in found]
        known |= {key for key, *_ in these}
    return found


UNEXPLAINED = "", "unclear", "not repeated"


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
                 "its writes and on the time. Successive packets of the same side band are put together.",
    "scripts": "Shell scripts of upstream are programs in ori. They need no git to find git-sh-setup, and their own "
               "output is only known in ori; that of the programs they start is compared.",
    "temporary-name": "In arguments: the process id in the name of the temporary packs of git repack and in the reason "
                      "for the .keep file of git index-pack, and the random part of the name bitmap-ref-tips_XXXXXX. "
                      "Everywhere: that of the names .merge_file_XXXXXX, .merge_link_XXXXXX and git-blob-XXXXXX, and "
                      "the hash in the name of shared indexes, which contain stat data.",
    "trace2-format": "The conversions in the field fmt of the events of messages: ori has %s for all of them.",
    "trace2-process": "Events of trace2: the names of sessions and processes contain times and process ids; they are "
                      "numbered. The lines of processes and threads that run at the same time come in any order; they "
                      "are shown one after the other.",
    "tar": "Tar files in the trash directory are shown as the list of their members; times, owners and the files "
           "for extended attributes of macOS (._*) are left out.",
    "order": "Children that ran at the same time may start in any order.",
    "trace2-place": "Names and numbers of source lines there; both programs name their own source.",
    "zip": "Zip files that contain the time of the clock are shown as the list of their members with their contents, "
           "indexes in their normal form.",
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
    (re.compile(r'"(t_abs|t_rel|t_total|t_min|t_max|ns_total|ns_min|ns_max)":[\d.]+'), r'"\1":"<time>"'),
]
IS_TRACE = re.compile(r'^\d\d:\d\d:\d\d\.\d{6} [^\s|]+:\d+[ |]|^\{"event":', re.M)


SESSION = re.compile(r"\d{8}T\d{6}\.\d{6}Z-[^-/\"]*-P[0-9a-f]{8}")


def by_process(value):
    """Numbers instead of the names of the sessions in events, and the lines of each together."""
    numbers, groups = {}, {}
    for line in value.splitlines(keepends=True):
        line = SESSION.sub(lambda m: f"<{numbers.setdefault(m[0], len(numbers))}>", line)
        m = re.match(r'\{"event":"[^"]*","sid":"([^"]*)","thread":"([^"]*)"', line)
        groups.setdefault(m and m.groups(), []).append(line)
    return "".join(line for lines in groups.values() for line in lines)


def members(data):
    """The members of the zip file in the data, which may have a text before it."""
    start, out = data.index(b"PK\3\4"), io.BytesIO()
    out.write(data[start:])
    with zipfile.ZipFile(out) as z:
        parts = [(i, z.read(i)) for i in z.infolist()]
    shown = [f"== {i.filename} {i.external_attr >> 16:o}\n"
             f"{snapshot.parse_index(d, [], {}) if d[:4] == b'DIRC' else d.decode(errors='backslashreplace')}" for i, d in parts]
    return data[:start].decode(errors="backslashreplace") + "\n".join(shown)


def packets(data):
    """The lines of the protocol with successive parts of a side band put together, or None."""
    out, position, band = [], 0, None
    while position < len(data):
        if not re.fullmatch(rb"[0-9a-f]{4}", header := data[position:position + 4]):
            return None
        size = int(header, 16)
        if size < 4:
            out.append(header)
        elif position + size > len(data):
            return None
        else:
            line = data[position + 4:position + size]
            if band and line[:1] == band:
                out[-1] += line[1:]
            else:
                out.append(line)
        band = line[:1] if size > 4 and line[0] in (1, 2) else None
        position += max(size, 4)
    return b"\n".join(out)


def archive(data):
    """The members of a tar file, without their times and owners."""
    with tarfile.open(fileobj=io.BytesIO(data)) as t:
        parts = [(i, t.extractfile(i).read() if i.isreg() else i.linkname.encode()) for i in t]
    return "\n".join(f"== {i.name} {i.type.decode()} {i.mode:o}\n"
                     f"{snapshot.parse_index(d, [], {}) if d[:4] == b'DIRC' else d.decode(errors='backslashreplace')}"
                     for i, d in parts if not i.name.rpartition("/")[2].startswith("._"))


def text(value, store):
    head = ""
    if isinstance(value, str) and (m := re.match(r"(\S+) ([0-9a-f]{40}) (.*)", value)):
        head, value = f"{m[1]} {m[3]}\n", store.get(m[2])
    if not isinstance(value, bytes):
        return str(value)
    if (found := packets(value)) is not None:
        value = found
    if b"PK\3\4" in value and b"PK\5\6" in value:
        try:
            return head + members(value)
        except (zipfile.BadZipFile, ValueError, OSError):
            pass
    if value[257:262] == b"ustar" and head.startswith("file "):
        try:
            return head + archive(value)
        except (tarfile.TarError, EOFError):
            pass
    value = RANDOM.sub("<>", value.decode(errors="backslashreplace"))
    if IS_TRACE.search(value):
        for pattern, replacement in TRACE:
            value = pattern.sub(replacement, value)
        value = by_process(value)
    return head + value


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


def summary(base, lane):
    build = json.loads((base / "build.json").read_text())
    for name in "upstream", "ori":
        version = dict(line.split(": ", 1) for line in build[name]["version"].splitlines() if ": " in line)
        print(f"# {name}: commit {version.get('built from commit', 'unknown')}, sha256 of git {build[name]['programs']['bin/git']}")
    print(f"# lane {lane}")
    print("# script\ttests\tprocesses\tstatus of ori\tdifferences")
    store, unexplained = snapshot.Store(base / "contents"), []
    for out in sorted((base / lane).iterdir()):
        if not (out / "done").exists():
            continue
        ori, total = Run(out / "ori"), 0
        todo = list(ori.processes)
        while todo:
            process = todo.pop()
            total += 1
            todo += process.children
        problem = ori.result["failure"] or Run(out / "upstream").result["failure"]
        found = differences(out)
        print(out.name, len(ori.states), total, "timeout" if ori.result["timeout"] else ori.result["exit"],
              count(found) + (f" NOT RECORDED: {problem}" if problem else ""), sep="\t")
        unexplained += [(out.name, *d) for d in found if d[-1] in (*UNEXPLAINED, "clock", *EXAMINED[2:])]
    print("# script\ttest\tclass\tkind\twhere\tupstream -> ori")
    for name, kind, test, where, a, b, rule in unexplained:
        shown = fields(a, b, store) if kind in ("state", "stdout", "stderr", "order") else f"{a} -> {b}"
        print(name, test, rule or "always", kind, repr(where)[1:-1].replace(str(WORK), "<work>")[:300],
              shown.replace(str(WORK), "<work>"), sep="\t")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--label", default="state")
    ap.add_argument("--lane", default="sha1-files")
    ap.add_argument("--kind")
    ap.add_argument("--summary", action="store_true", help="one line for each script, to be committed")
    ap.add_argument("--all", action="store_true", help="also what is classified")
    ap.add_argument("-v", "--verbose", action="store_true")
    ap.add_argument("scripts", nargs="*")
    a = ap.parse_args()
    base = WORK / "state" / a.label
    store = snapshot.Store(base / "contents")
    if a.summary:
        summary(base, a.lane)
        return
    for out in sorted((base / a.lane).iterdir()):
        if a.scripts and not any(out.name.startswith(s) for s in a.scripts) or not (out / "ori/result.json").exists():
            continue
        found = differences(out)
        print(f"== {out.name}: {count(found)}")
        for d in found:
            if (a.all or d[-1] in UNEXPLAINED) and a.kind in (None, d[0]):
                show(d, store, a.verbose)


if __name__ == "__main__":
    main()
