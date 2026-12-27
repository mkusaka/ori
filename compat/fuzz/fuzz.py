#!/usr/bin/env python3
"""Damages files of repositories at random, but the same way every time, and compares what
upstream and ori do with them.

usage: fuzz.py [--upstream DIR] [--ori DIR] [--jobs N] [--seeds FROM-TO] [--share K/N] [--results FILE] [--stderr] [targets or cases...]

A case is <target>:<hash>:<seed>; the three together determine the damage. Both programs run the
commands of the target one after the other on a copy of the damaged repository at the same path.
The exit status and the output of each command and all files afterwards must be equal. ori must
never panic, end by a signal that upstream does not get, or run for longer than the limit.

Upstream reads outside of its buffers for some of the files and may crash or run for ever; from that
command on only the second rule holds. known.tsv has the differences that are wanted: expressions for
the command and for a message of ori, and the reason; the commands that follow are still compared. A
fourth column names the files that may differ afterwards, although the status and the output are equal.
A build with debug assertions also finds arithmetic that overflows.
"""
import argparse, collections, concurrent.futures as cf, difflib, glob, hashlib, os, random, re, shutil, signal, struct
import subprocess, sys, tempfile, threading, zlib
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path[:0] = [str(HERE.parent / "diff"), str(HERE.parent)]
sys.dont_write_bytecode = True
import local
import run as diff

LIMIT = 100
# Some damage asks for billions of bytes. If Linux runs out of memory it ends the program that asked, and not this one or its container.
GREEDY = "echo 1000 >/proc/self/oom_score_adj\n" if sys.platform == "linux" else ""
TEMPORARY = re.compile(r"(tmp_[a-z]+_|\.tmp-)[A-Za-z0-9]+")
INTERESTING = [0, 1, 2, 0x7f, 0x80, 0xff, 0xffff, 0x7fffffff, 0x80000000, 0x80000001, 0xfffffffe, 0xffffffff]


def digest(algo, data):
    return hashlib.new(algo, data).digest()


def damage(rng, data, times=(1, 1, 1, 2, 3)):
    data = bytearray(data)
    for _ in range(rng.choice(times)):
        size = len(data)
        if not size:
            break
        # Headers, tables of contents and trailers are worth more than the rest.
        at = rng.choice([rng.randrange(size), rng.randrange(min(size, 120)), size - 1 - rng.randrange(min(size, 120))])
        kind = rng.randrange(12)
        if kind < 3:
            data[at] = rng.choice([rng.randrange(256), 0, 255, data[at] + 1 & 255, data[at] - 1 & 255, data[at] ^ 128])
        elif kind < 7:
            at = max(0, min(at & ~3, size - 4))
            old = int.from_bytes(data[at:at + 4], "big")
            new = rng.choice(INTERESTING + [old + 1, old - 1, old * 2, size, size - 1, rng.getrandbits(32)])
            data[at:at + 4] = (new & 0xffffffff).to_bytes(4, "big")
        elif kind == 7:
            at = max(0, min(at & ~3, size - 8))
            new = rng.choice([0, size, size - 1, 1 << 31, 1 << 32, (1 << 63) - 1, 1 << 63, (1 << 64) - 1, rng.getrandbits(64)])
            data[at:at + 8] = new.to_bytes(8, "big")
        elif kind == 8:
            del data[at:]
        elif kind == 9:
            del data[at:at + rng.choice([1, 2, 4, 20])]
        elif kind == 10:
            data[at:at] = rng.randbytes(rng.choice([1, 2, 4, 20]))
        else:
            length, to = rng.choice([1, 4, 8, 20, 32]), rng.randrange(size)
            data[to:to + length] = data[at:at + length]
    return bytes(data)


def summed(rng, data, algo):
    """Damaged; mostly with the right checksum at the end, so that the damage is not noticed there."""
    raw = hashlib.new(algo).digest_size
    if rng.randrange(4) == 0:
        return damage(rng, data)
    body = damage(rng, data[:-raw])
    return body + digest(algo, body)


def reftable(rng, data, algo):
    footer = 68 if algo == "sha1" else 72
    if rng.randrange(4) == 0:
        return damage(rng, data)
    if rng.randrange(3):
        data = damage(rng, data[:-footer]) + data[-footer:]
    end = damage(rng, data[-footer:-4]) if rng.randrange(2) else data[-footer:-4]
    return data[:-footer] + end + zlib.crc32(end).to_bytes(4, "big")


def text(rng, data, algo):
    """Lines: also with words that mean something in some of the files."""
    if rng.randrange(2):
        return damage(rng, data)
    lines = data.split(b"\n")
    at = rng.randrange(len(lines))
    line = lines[at]
    word = rng.choice([b"", b" ", b"\0", b"\t", b"\r", b"^", b"#", b"ref: ", b"refs/heads/..", b"0" * 40, b"0" * 64, b"f" * 40,
                       b"/", b"-", b"@{", b".lock", b"\xff", b"99999999999999999999", b"-1", b"+9999", b"x" * 5000])
    where = rng.randrange(len(line) + 1)
    kind = rng.randrange(5)
    if kind == 0:
        lines[at] = line[:where] + word + line[where:]
    elif kind == 1:
        lines[at] = line[:where] + word
    elif kind == 2:
        lines.insert(at, rng.choice(lines))
    elif kind == 3:
        del lines[at]
    else:
        lines[at] = word
    return b"\n".join(lines)


def loose(rng, data, algo):
    if rng.randrange(4) == 0:
        return damage(rng, data)
    content = zlib.decompress(data)
    if rng.randrange(2):
        kind, size = content.split(b"\0")[0].split(b" ")
        head = rng.choice([kind, b"blob", b"tree", b"commit", b"tag", b"junk", b"", b"x" * 40]) + rng.choice([b" ", b"", b"  "]) + rng.choice(
            [size, b"0", b"", b"-1", b"1", b"00", b"+1", b"%d" % (int(size) + 1), b"%d" % (int(size) - 1), b"99999999999999999999", b"4294967296", b"18446744073709551615"])
        content = head + rng.choice([b"\0", b"\0", b"\0", b" ", b""]) + content[content.index(b"\0") + 1:]
    else:
        content = damage(rng, content)
    data = zlib.compress(content)
    return data + rng.choice([b"", b"", b"x"])


def entries(data, raw):
    """(offset, type, size, base, inflated data) of the objects in a pack"""
    at, count = 12, int.from_bytes(data[8:12], "big")
    for _ in range(count):
        start, byte = at, data[at]
        kind, size, shift = byte >> 4 & 7, byte & 15, 4
        at += 1
        while byte & 128:
            byte = data[at]
            size |= (byte & 127) << shift
            at, shift = at + 1, shift + 7
        base = None
        if kind == 7:
            base = data[at:at + raw]
            at += raw
        elif kind == 6:
            byte = data[at]
            offset, at = byte & 127, at + 1
            while byte & 128:
                byte = data[at]
                offset, at = (offset + 1 << 7) + (byte & 127), at + 1
            base = start - offset
        z = zlib.decompressobj()
        content = z.decompress(data[at:-raw])
        at = len(data) - raw - len(z.unused_data)
        yield start, kind, size, base, content


def rebuilt(rng, data, algo):
    """Damages objects in a pack before they are compressed; also returns their new offsets."""
    raw = hashlib.new(algo).digest_size
    found = list(entries(data, raw))
    # Mostly deltas.
    victims = {rng.choice(rng.choice([[e for e in found if e[1] > 4] or found, found]))[0] for _ in range(rng.choice([1, 1, 2]))}
    out, moved = bytearray(data[:12]), {}
    for start, kind, size, base, content in found:
        moved[start] = len(out)
        offset = len(out) - moved[base] if kind == 6 else None
        if start in victims:
            what = rng.randrange(6)
            if what < 4:
                changed = damage(rng, content)
                size = len(changed) if rng.randrange(4) else size
                content = changed
            elif what == 4:
                size = rng.choice([0, 1, size + 1, max(size - 1, 0), 1 << 31, 1 << 32, 1 << 60, rng.getrandbits(40)])
            elif kind == 6:
                offset = rng.choice([0, 1, offset + 1, len(out), len(out) + 1, len(out) - 12, 1 << 31, 1 << 56, 1 << 62])
            else:
                kind = rng.choice([0, 1, 2, 3, 4, 5])
        head, rest = kind << 4 | size & 15, size >> 4
        while rest:
            out.append(head | 128)
            head, rest = rest & 127, rest >> 7
        out.append(head)
        if kind == 7:
            out += base if isinstance(base, bytes) else bytes(raw)
        elif kind == 6:
            code = [offset & 127]
            while offset := offset >> 7:
                offset -= 1
                code.insert(0, 128 | offset & 127)
            out += bytes(code)
        out += zlib.compress(content)
    return bytes(out) + digest(algo, bytes(out)), moved


def pack_with_index(rng, path, algo):
    """The index gets the new offsets, and so finds the damaged objects."""
    raw = hashlib.new(algo).digest_size
    data, moved = rebuilt(rng, path.read_bytes(), algo)
    path.write_bytes(data)
    path = path.with_suffix(".idx")
    index = path.read_bytes()
    count = int.from_bytes(index[8 + 255 * 4:8 + 256 * 4], "big")
    at = 8 + 256 * 4 + count * (raw + 4)
    offsets = [moved[o] for o in struct.unpack(f">{count}I", index[at:at + 4 * count])]
    index = index[:at] + struct.pack(f">{count}I", *offsets) + data[-raw:]
    path.write_bytes(index + digest(algo, index))


def stream(rng, path, algo):
    data = path.read_bytes()
    path.write_bytes(rebuilt(rng, data, algo)[0] if rng.randrange(3) else summed(rng, data, algo))


def file(change):
    def apply(rng, path, algo):
        path.chmod(0o644)
        path.write_bytes(change(rng, path.read_bytes(), algo))
    return apply


READ = ["cat-file --batch-all-objects --batch-check='%(objectname) %(objecttype) %(objectsize) %(deltabase) %(objectsize:disk)'",
        "log --all --stat --format=%H", "rev-list --objects --all --count"]
BITMAP = ["rev-list --use-bitmap-index --count --objects --all", "rev-list --use-bitmap-index --count main~3..main",
          "rev-list --use-bitmap-index --objects --all --filter=blob:none --disk-usage", "rev-list --test-bitmap main",
          "pack-objects --all --stdout </dev/null | cksum", "rev-list --use-bitmap-index --objects main ^main~2 | sort | cksum"]
REFS = ["for-each-ref", "rev-parse main side v1", "show-ref --verify refs/heads/main", "for-each-ref refs/heads/b", "refs verify",
        "reflog show main", "update-ref -m x refs/heads/new main", "update-ref -d refs/heads/side", "symbolic-ref refs/heads/sym refs/heads/main",
        "pack-refs --all", "for-each-ref", "reflog expire --expire=now --all", "log -1 --format=%H --all"]
GRAPH = ["commit-graph verify", "log --all --topo-order --format='%H %P %ct'", "merge-base main side", "log --all --format=%h -- dir/3",
         "rev-list --count --all --since=1980-01-01", "tag --contains main~3", "log --graph --format=%h --all", "commit-graph write --reachable --split",
         "commit-graph write --reachable --changed-paths", "log --all --format=%h -- dir/3"]
MIDX = ["multi-pack-index verify", "fsck"]
MIDX_WRITE = ["multi-pack-index write --bitmap", "multi-pack-index expire", "multi-pack-index repack --batch-size=1000", "repack -d --geometric=2 --write-midx",
              "repack -adb"]
INDEX = ["ls-files --stage --debug | grep -v 'time:\\|ino:\\|size:'", "status --porcelain=v2", "diff-index --cached HEAD", "ls-files -v -o -t", "write-tree", "fsck",
         "update-index --refresh", "add .", "commit -m x", "ls-files --stage"]

# name: directory, file(s), how it is damaged, commands
TARGETS = {
    "pack": ("pack.git", "objects/pack/*.pack", file(summed), READ + ["verify-pack -v objects/pack/*.idx", "fsck", "repack -adf"]),
    "delta": ("pack.git", "objects/pack/*.pack", pack_with_index, READ + ["verify-pack -v objects/pack/*.idx", "fsck", "repack -ad", "repack -adf"]),
    "stream": ("pack.git", "../../home/ref.pack", stream,
               ["init -q --bare ../new", "-C ../new index-pack --stdin <../../home/ref.pack", "-C ../new unpack-objects -n <../../home/ref.pack",
                "-C ../new unpack-objects -r <../../home/ref.pack", "-C ../new index-pack --strict --stdin --fix-thin <../../home/ref.pack",
                "index-pack --verify -v ../../home/ref.pack 2>/dev/null"]),
    "ofs": ("pack.git", "../../home/ofs.pack", stream,
            ["init -q --bare ../new", "-C ../new index-pack --stdin <../../home/ofs.pack", "-C ../new unpack-objects <../../home/ofs.pack",
             "-C ../new index-pack --fsck-objects --stdin <../../home/ofs.pack"]),
    "idx": ("pack.git", "objects/pack/*.idx", file(summed), READ + ["show-index <$(ls objects/pack/*.idx)", "verify-pack -v objects/pack/*.idx", "fsck", "multi-pack-index write", "repack -adf"]),
    "rev": ("pack.git", "objects/pack/*.rev", file(summed), READ + ["fsck", "pack-objects --all --stdout </dev/null | cksum"]),
    "mtimes": ("cruft.git", "objects/pack/*.mtimes", file(summed), ["fsck", "prune -n --expire=now", "repack --cruft --cruft-expiration=never -d", "repack --cruft --cruft-expiration=now -d", "count-objects -v"]),
    "bitmap": ("single.git", "objects/pack/*.bitmap", file(summed), BITMAP + ["fsck", "repack -adb"]),
    "lookup": ("lookup.git", "objects/pack/*.bitmap", file(summed), BITMAP + ["fsck", "repack -adb"]),
    "midx": ("midx.git", "objects/pack/multi-pack-index", file(summed), READ + BITMAP + MIDX + MIDX_WRITE),
    "expire": ("midx.git", "objects/pack/multi-pack-index", file(summed), MIDX_WRITE[1:] + MIDX),
    "midx-bitmap": ("midx.git", "objects/pack/multi-pack-index-*.bitmap", file(summed), BITMAP + MIDX + MIDX_WRITE),
    "chain": ("chain.git", "objects/pack/multi-pack-index.d/*", file(lambda rng, data, algo: (text if data[:4].isalnum() and len(data) < 400 else summed)(rng, data, algo)),
              READ + BITMAP + MIDX + ["multi-pack-index write --incremental --bitmap", "multi-pack-index compact $(sed -n '1p;$p' objects/pack/multi-pack-index.d/multi-pack-index-chain)"]),
    "graph": ("single.git", "objects/info/commit-graph", file(summed), GRAPH),
    "graphs": ("graph.git", "objects/info/commit-graphs/graph-*", file(summed), GRAPH),
    "graph-chain": ("graph.git", "objects/info/commit-graphs/commit-graph-chain", file(text), GRAPH),
    "reftable": ("table.git", "reftable/*.ref", file(reftable), REFS),
    "tables-list": ("table.git", "reftable/tables.list", file(text), REFS),
    "packed-refs": ("packed.git", "packed-refs", file(text), REFS),
    "loose-ref": (".git", "refs/heads/*", file(text), REFS),
    "head": (".git", "HEAD", file(text), REFS),
    "reflog": (".git", "logs/refs/heads/main", file(text), REFS + ["reflog show main@{1}", "gc --prune=now"]),
    "loose": (".git", "objects/??/*", file(loose), READ + ["fsck", "cat-file --batch-all-objects --batch | cksum", "repack -ad", "prune --expire=now"]),
    "index": ("tree/.git", "index", file(summed), [f"-C .. {c}" for c in INDEX]),
}


def crashed(status):
    """By a signal, seen directly or by a shell; or it was stopped because it ran for too long."""
    return status == "timeout" or status < 0 or status - 128 in (signal.SIGILL, signal.SIGTRAP, signal.SIGABRT, signal.SIGFPE, signal.SIGBUS, signal.SIGSEGV, signal.SIGKILL)


class Runner:
    def __init__(self, args, scratch):
        self.args, self.scratch, self.thread = args, scratch, threading.local()
        self.known = [l.split("\t") for l in ((HERE / "known.tsv").read_text() + local.added("compat/fuzz/known.tsv")).splitlines() if l and l[0] != "#"]
        self.prepared = {}
        for algo in "sha1", "sha256":
            root = scratch / algo / "w"
            diff.prepare(args.upstream / "bin-wrappers", (HERE / "setup.sh").read_text(), {"GIT_DEFAULT_HASH": algo}, root, diff.HERE / "cases")
            self.prepared[algo] = root.with_name("prepared")

    def area(self, algo):
        areas = self.thread.__dict__.setdefault("areas", {})
        if algo not in areas:
            areas[algo] = Path(tempfile.mkdtemp(dir=self.scratch)) / "w"
            subprocess.run(["cp", "-Rp", self.prepared[algo], areas[algo].with_name("prepared")], check=True)
        return areas[algo]

    def execute(self, bin_dir, root, directory, commands, algo):
        """The status and the output of each command, and the files afterwards"""
        env = {**diff.ENV, "GIT_DEFAULT_HASH": algo, "HOME": str(root / "home"), "PATH": f"{bin_dir}:/usr/bin:/bin:/usr/sbin:/sbin",
               "GIT_CONFIG_GLOBAL": "/dev/null", "RUST_BACKTRACE": "0"}
        results = []
        for command in commands:
            # The status of the first that fails: a filter fails as well if git crashes.
            script = GREEDY + f'git {command}\nfor s in ${{PIPESTATUS[@]}}; do [ $s = 0 ] || exit $s; done'
            done = subprocess.Popen(["/bin/bash", "-c", script], cwd=root / "repo" / directory, env=env, stdin=subprocess.DEVNULL,
                                    stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True)
            try:
                out, err = done.communicate(timeout=LIMIT)
                status = done.returncode
            except subprocess.TimeoutExpired:
                os.killpg(done.pid, signal.SIGKILL)
                out, err = done.communicate()
                out, status = b"", "timeout"
            results.append((status, out, err))
        files = {}
        for name, data in diff.tree(root).items():
            files.setdefault(TEMPORARY.sub(r"\1X", name), []).append(data)
        files = {name: sorted(data) for name, data in files.items()}
        subprocess.run(["chmod", "-R", "u+rwx", root], stderr=subprocess.DEVNULL)
        shutil.rmtree(root)
        return results, files

    def case(self, name):
        target, algo, seed = name.split(":")
        directory, pattern, change, commands = TARGETS[target]
        root = self.area(algo)
        reports = []
        for bin_dir in self.args.upstream / "bin-wrappers", self.args.ori / "bin":
            subprocess.run(["cp", "-Rp", root.with_name("prepared"), root], check=True)
            rng = random.Random(name)
            change(rng, Path(rng.choice(sorted(glob.glob(str(root / "repo" / directory / pattern))))), algo)
            reports.append(self.execute(bin_dir, root, directory, commands, algo))
        (up, up_files), (ori, ori_files) = reports
        found, compared, known = [], True, False
        for command, a, b in zip(commands, up, ori):
            if b"panicked at" in b[2] or b"memory allocation of" in b[2] or b"not ported" in b[2]:
                line = next(l for l in b[2].split(b"\n") if re.search(rb"panicked at|memory allocation|not ported", l))
                found.append(("panic", command, line.decode(errors="replace"), a, b))
            elif b[0] == "timeout" or crashed(b[0]) and not crashed(a[0]):
                found.append(("crash", command, f"{a[0]} {b[0]}", a, b))
            if crashed(a[0]):
                compared = False
            if a[:2] != b[:2] and any(re.search(c, command) and re.search(m.encode(), b[2], re.M) for c, m, *_ in self.known):
                known = True
            elif compared and a[:2] != b[:2] and b[0] != "timeout" and not crashed(b[0]):
                found.append(("differs", command, f"status {a[0]} {b[0]}", a, b))
                compared = False
            elif compared and self.args.stderr and a[2] != b[2]:
                found.append(("message", command, "", a, b))
        if compared and up_files != ori_files:
            changed = sorted(k for k in up_files.keys() | ori_files.keys() if up_files.get(k) != ori_files.get(k))
            # Only what a rule names, and only if a command had its message with ori and not with upstream.
            wanted = [f for c, m, _, *files in self.known for f in files for command, a, b in zip(commands, up, ori)
                      if re.search(c, command) and re.search(m.encode(), b[2], re.M) and not re.search(m.encode(), a[2], re.M)]
            if all(any(re.fullmatch(f, k) for f in wanted) for k in changed):
                known = True
            else:
                found.append(("files", "", " ".join(changed[:4]), None, None))
        return name, found, known, any(crashed(r[0]) for r in up)


def all_cases(targets, first, last):
    return [f"{t}:{algo}:{seed}" for t in targets for seed in range(first, last + 1) for algo in ("sha1", "sha256")]


def main():
    ap = argparse.ArgumentParser(usage=__doc__.split("\n\n")[1].removeprefix("usage: "))
    ap.add_argument("--upstream", default=diff.WORK / "upstream", type=Path)
    ap.add_argument("--ori", default=diff.WORK / "ori-install", type=Path)
    ap.add_argument("--jobs", type=int, default=3)
    ap.add_argument("--seeds", default="1-20")
    ap.add_argument("--share", default="1/1", metavar="K/N", help="each N-th case, from the K-th")
    ap.add_argument("--results", type=Path, metavar="FILE", help="one line for each case: its name, whether upstream crashed, known, and what was found")
    ap.add_argument("--stderr", action="store_true", help="also compare the messages")
    ap.add_argument("names", nargs="*")
    args = ap.parse_args()
    args.upstream, args.ori = args.upstream.absolute(), args.ori.absolute()
    for path in args.upstream / "bin-wrappers/git", args.ori / "bin/git":
        version = subprocess.run([path, "version"], capture_output=True, text=True).stdout
        if not version.startswith("git version 2.98.0"):
            sys.exit(f"{path} is not a build of 2.98.0: {version!r}")
    first, last = map(int, args.seeds.split("-"))
    single = [n for n in args.names if ":" in n]
    targets = [n for n in args.names if ":" not in n] or ([] if single else list(TARGETS))
    k, n = map(int, args.share.split("/"))
    if not 1 <= k <= n:
        ap.error(f"{args.share}: not a share")
    cases = (single + all_cases(targets, first, last))[k - 1::n]
    results = open(args.results, "w") if args.results else None
    counts = collections.Counter()
    with tempfile.TemporaryDirectory(prefix="ori-fuzz-") as scratch, cf.ThreadPoolExecutor(args.jobs) as pool:
        runner = Runner(args, Path(scratch).resolve())
        for name, found, known, upstream_crashed in pool.map(runner.case, cases):
            counts["cases"] += 1
            if results:
                print(name, int(upstream_crashed), int(known), *([f"{kind}: {command:.60} {what}" for kind, command, what, _, _ in found] or ["equal"]), sep="\t", file=results, flush=True)
            counts["upstream crashed or ran too long"] += upstream_crashed
            counts["with known differences"] += known
            for kind, command, what, a, b in found:
                counts[kind] += 1
                command = f"{command:.60}"
                print(f"{kind}\t{name}\t{command}\t{what}", flush=True)
                if single and a:
                    for x, y in zip(a, b):
                        if x != y:
                            x, y = ([str(v)] if isinstance(v, (int, str)) else v.decode(errors="backslashreplace").splitlines() for v in (x, y))
                            print(*(f"    {l:.300}" for l in difflib.unified_diff(x, y, "upstream", "ori", "", "", 0, "")), sep="\n")
            counts["equal"] += not found
    print(", ".join(f"{v} {k}" for k, v in counts.items()))
    sys.exit(any(counts[k] for k in ("panic", "crash", "differs", "files", "message")))


if __name__ == "__main__":
    main()
