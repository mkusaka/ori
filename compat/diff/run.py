#!/usr/bin/env python3
"""Compares upstream Git and ori, one shell snippet at a time.

usage: run.py [--upstream DIR] [--ori DIR] [--jobs N] [--again N] [--record-known] [--dir DIR] [-v] [cases...]

Every line of cases/<name> is run by sh in a new directory prepared by
cases/<name>.setup, once with each implementation as `git`; upstream runs the
setup, which can include others by `. "$CASES/<name>.setup"`, and every run gets
a copy of the result at the same path. Exit status, standard output, standard
error and all files below the directory must be equal. Lines that start with `known:` have a
difference listed in docs/known-differences.md. cases/<name>.known holds, for each of
them, what differs, how upstream ended and exactly what ori did; anything else is
unexpected. --record-known writes these files: review the change as you would code.

With --again, upstream runs each line with an unexpected difference N more times, and the
report says whether upstream alone varies. It stays an unexpected difference.

If there is a file cases/<name>.env, all of this is repeated for each of its
lines, with the variables that the line assigns.

With --processes, the commands that git starts are compared as well: their arguments,
directory, changes to the environment, order and exit status, from GIT_TRACE and
GIT_TRACE2_EVENT, and the numbers of its fsyncs. Lines that set these themselves are not
affected; those that print the environment or run many processes at once can differ.
"""
import argparse, collections, concurrent.futures as cf, hashlib, json, os, re, shutil, stat, struct, subprocess, sys, tempfile, threading
from pathlib import Path

HERE = Path(__file__).resolve().parent
WORK = Path(os.environ.get("ORI_WORK", HERE.parents[1] / ".work"))
# The same dates everywhere: objects and reflogs must be identical.
ENV = {
    "LC_ALL": "C", "TZ": "UTC", "GIT_CONFIG_NOSYSTEM": "1", "GIT_PAGER": "cat", "EDITOR": ":",
    "GIT_AUTHOR_NAME": "A U Thor", "GIT_AUTHOR_EMAIL": "author@example.com",
    "GIT_AUTHOR_DATE": "1112911993 -0700",
    "GIT_COMMITTER_NAME": "C O Mitter", "GIT_COMMITTER_EMAIL": "committer@example.com",
    "GIT_COMMITTER_DATE": "1112911993 -0700",
    # Progress that is only shown when something takes long depends on the load.
    "GIT_PROGRESS_DELAY": "1000",
}


# Tables of reftable get random names.
TABLE = re.compile(rb"(-0x[0-9a-f]{12}-)[0-9a-f]{8}(\.(?:ref|log))")
# So do the files that "git unpack-file" makes, which end up in conflict markers.
UNPACKED = re.compile(rb"(<<<<<<<|\|{7}|>>>>>>>) \.merge_file_[A-Za-z0-9]{6}$", re.M)
# The token of the built-in file system monitor (number of flushes, process number, time and number
# of events), or the time in nanoseconds for a hook of version 1.
TOKEN = re.compile(rb"(builtin:\d+)\.\d+\.\d{8}T\d{6}\.\d{6}Z(:\d+\0)|^(\x00\x00\x00\x02)\d{19}(?=\0)")


def untracked_cache(data):
    """The parts of the extension UNTR that do not come from stat()."""
    size, at = data[0] & 127, 0
    while data[at] & 128:
        at += 1
        size = (size + 1 << 7) + (data[at] & 127)
    at += 1
    ident, rest = data[at:at + size], data[at + size:]
    # Two times stat data (36 bytes) and the flags of the directory walk.
    return ident + b" flags " + rest[72:76].hex().encode()


def index(data, sizes=None):
    """The content of an index file without inode numbers and times; other data as it is.

    With a list for the sizes of the files in the entries, everything else is kept. interop.py
    calls this without it: there, `ls-files --debug` shows whether the data from stat() is right."""
    if data[:4] != b"DIRC":
        return data
    exact = sizes is not None
    version, count = struct.unpack(">II", data[4:12])
    for rawsz in 20, 32:
        try:
            found, seen, pos, name = [b"version %d" % version], [], 12, b""
            for _ in range(count):
                stats = struct.unpack(">10I", data[pos:pos + 40])
                mode, uid, gid, size = stats[6:]
                # An entry that was never compared with a file has no times at all.
                known = b"stat" if any(stats[:4]) else b"none"
                oid = data[pos + 40:pos + 40 + rawsz].hex().encode()
                at = pos + 40 + rawsz
                flags, = struct.unpack(">H", data[at:at + 2])
                at += 2
                extended = 0
                if flags & 0x4000:
                    extended, = struct.unpack(">H", data[at:at + 2])
                    at += 2
                if version == 4:
                    strip = data[at] & 127
                    while data[at] & 128:
                        at += 1
                        strip = (strip + 1 << 7) + (data[at] & 127)
                    at += 1
                end = data.index(b"\0", at)
                name = name[:len(name) - strip] + data[at:end] if version == 4 else data[at:end]
                pos = end + 1 if version == 4 else pos + (end - pos + 8 & ~7)
                found.append(b"%o %s %x %x %s" % (mode, oid, flags & 0xf000, extended, name)
                             + (b" %s %d %d" % (known, uid, gid) if exact else b""))
                seen.append(size)
            while pos < len(data) - rawsz:
                signature, size = data[pos:pos + 4], int.from_bytes(data[pos + 4:pos + 8], "big")
                assert signature.isalnum()
                content = data[pos + 8:pos + 8 + size]
                if not exact:
                    content = content if signature in (b"TREE", b"REUC", b"sdir") else b""
                elif signature == b"link":
                    content = content[rawsz:]  # after the name of the shared index, a hash over times
                elif signature == b"UNTR" and content:
                    content = untracked_cache(content)
                elif signature == b"FSMN" and content[:4] == b"\0\0\0\1":
                    content = content[:4] + content[12:]  # after the time
                elif signature == b"FSMN":
                    content = TOKEN.sub(rb"\1\3.X\2", content)
                elif signature == b"EOIE" and any(e.startswith(b"FSMN") for e in found):
                    content = content[:4]  # before a hash over sizes, which depend on the process number
                found.append(signature + content)
                pos += 8 + size
            assert pos == len(data) - rawsz
            trailer = data[pos:]
            algorithm = hashlib.sha1 if rawsz == 20 else hashlib.sha256
            found.append(b"no checksum" if not any(trailer) else
                         b"checksum" if trailer == algorithm(data[:pos]).digest() else b"WRONG checksum")
            if exact:
                sizes += seen
            return b"\n".join(found)
        except (AssertionError, ValueError, struct.error, IndexError):
            pass
    # Damaged by a case; nobody knows which bytes of it are times.
    return b"unknown index of %d bytes" % len(data)


def tree(root, sizes=None):
    """What is below root. `sizes` gets those of index files, see index(); with it, more is compared."""
    exact = sizes is not None
    found = {".": b"%o" % root.lstat().st_mode} if exact else {}

    def unreadable(error):
        found[os.path.relpath(error.filename, root)] += f" unreadable: {error.strerror}".encode()

    for base, dirs, files in os.walk(root, onerror=unreadable):
        for name in dirs + files:
            path = Path(base, name)
            info = path.lstat()
            mode = info.st_mode
            key = os.fsdecode(TABLE.sub(rb"\1X\2", os.fsencode(path.relative_to(root))))
            if name.startswith("sharedindex."):
                key = os.path.join(os.path.dirname(key), "sharedindex.X")  # named by a hash over times
            if stat.S_ISLNK(mode):
                data = b"link " + os.fsencode(os.readlink(path))
            elif stat.S_ISREG(mode):
                if not mode & 0o400:
                    path.chmod(stat.S_IMODE(mode) | 0o400)  # `mode` is compared; see also what is in it
                data = index(path.read_bytes(), sizes.setdefault(key, []) if exact and key not in sizes else None)
                data = (b"%o" % stat.S_IMODE(mode) + (b" links %d" % info.st_nlink if exact else b"") + b"\n"
                        + UNPACKED.sub(rb"\1 .merge_file_X", TABLE.sub(rb"\1X\2", data)))
                if name.startswith("sharedindex."):
                    # There can be several; whether equal entries get the same name depends on times.
                    data = b"\n\n".join(sorted({data, *found.get(key, data).split(b"\n\n")}))
            else:
                data = b"%o" % mode
            while exact and key in found and not name.startswith("sharedindex."):
                key += "'"  # another table of the same updates
            found[key] = data
    return found


def same_sizes(a, b):
    """The size is 0 if the file was changed in the second in which the index was written."""
    return len(a) == len(b) and all(x == y or not x or not y for x, y in zip(a, b))


def shell(first, script, root, variables, cases=HERE / "cases"):
    path = f"{first}:/usr/bin:/bin:/usr/sbin:/sbin"
    env = {**ENV, **variables, "HOME": str(root / "home"), "PATH": path, "CASES": str(cases)}
    return subprocess.run(["/bin/sh", "-c", script], cwd=root / "repo", env=env,
                          stdin=subprocess.DEVNULL, capture_output=True, timeout=300)


def processes(trace, prefix, root):
    """What was traced, for each process with the commands that it starts in order."""
    found = collections.Counter()

    def clean(value):
        value = str(value).replace(str(prefix), "<prefix>").replace(str(root), "<root>")
        value = re.sub(r"((?:tmp|ref-tips|merge_file|git-blob|git-difftool)[\w.-]*[-_.])[A-Za-z0-9]{6}\b", r"\1XXXXXX", value)
        return re.sub(r"\b\d{3,}\b", "N", value)

    for path in (trace / "events").iterdir():
        lines, name = [], None
        for line in path.read_text(errors="replace").splitlines():
            e = json.loads(line)
            if e["event"] == "start":
                name = [os.path.basename(e["argv"][0]), *e["argv"][1:]]
            elif e["event"] in ("child_start", "exec"):
                lines.append(clean([e.get(k) for k in ("event", "child_class", "hook_name", "cd", "use_shell", "exe", "argv")]))
            elif e["event"] == "child_exit":
                lines.append(f"child_exit {e['code']}")
            elif e["event"] in ("exit", "signal"):
                lines.append(f"{e['event']} {e.get('code', e.get('signo'))}")
            elif e["event"] == "counter" and e["category"] == "fsync":
                lines.append(f"fsync {e['name']} {e['count']}")
        found[clean(name) + "".join("\n      " + l for l in lines)] += 1
    if (trace / "commands").exists():
        for line in (trace / "commands").read_text(errors="replace").splitlines():
            if line.startswith("trace: run_command:"):
                found[clean(line)] += 1
    return found


def prepare(upstream, setup, variables, root, cases):
    """Runs the setup in `root`, which is part of the output of some commands,
    and moves the result away."""
    (root / "home").mkdir(parents=True)
    (root / "repo").mkdir()
    prepared = shell(upstream, setup, root, variables, cases)
    # Only the last status is that of the script; a command that dies on the way leaves cases that test nothing.
    if prepared.returncode or prepared.stderr.startswith(b"fatal: ") or b"\nfatal: " in prepared.stderr:
        sys.exit(f"setup failed: {prepared.stderr.decode()}")
    root.rename(root.with_name("prepared"))


def run(bin_dir, line, variables, root, cases, traced=False):
    subprocess.run(["cp", "-Rp", root.with_name("prepared"), root], check=True)
    trace = root.with_name("trace")
    if traced:
        (trace / "events").mkdir(parents=True)
        variables = {**variables, "GIT_TRACE2_EVENT": str(trace / "events"), "GIT_TRACE2_EVENT_NESTING": "1",
                     "GIT_TRACE": str(trace / "commands"), "GIT_TRACE_BARE": "1"}
    done = shell(bin_dir, line, root, variables, cases)
    sizes = {}
    result = {"status": done.returncode, "stdout": done.stdout, "stderr": done.stderr, "files": tree(root, sizes),
              "sizes": sizes}
    result["processes"] = processes(trace, bin_dir.parent, root) if traced else collections.Counter()
    shutil.rmtree(trace, ignore_errors=True)
    subprocess.run(["chmod", "-R", "u+rwx", root], stderr=subprocess.DEVNULL)
    shutil.rmtree(root)
    return result


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--upstream", default=WORK / "upstream", type=Path, help="build directory")
    ap.add_argument("--ori", default=WORK / "ori-install", type=Path)
    ap.add_argument("--jobs", type=int, default=6)
    ap.add_argument("--again", type=int, default=0, metavar="N")
    ap.add_argument("--record-known", action="store_true")
    ap.add_argument("--dir", default=HERE / "cases", type=Path, help="directory with the cases")
    ap.add_argument("-v", action="store_true", help="show the values that differ")
    ap.add_argument("--processes", action="store_true", help="also compare the commands that git starts")
    ap.add_argument("cases", nargs="*")
    args = ap.parse_args()
    # The cases run elsewhere: with relative directories PATH would select the system's Git.
    args.upstream, args.ori, args.dir = args.upstream.absolute(), args.ori.absolute(), args.dir.absolute()
    upstream_bin, ori_bin = args.upstream / "bin-wrappers", args.ori / "bin"
    # Without this check a missing build would silently select the system's Git.
    for path in (upstream_bin, ori_bin):
        version = subprocess.run([path / "git", "version"], capture_output=True, text=True).stdout
        if not version.startswith("git version 2.98.0"):
            sys.exit(f"{path}/git is not a build of 2.98.0: {version!r}")
    # Both read upstream's translations; they only matter with another locale than C.
    ENV["GIT_TEXTDOMAINDIR"] = str(args.upstream / "po/build/locale")
    names = args.cases or sorted(p.name for p in args.dir.iterdir() if not p.suffix)
    jobs = []
    for name in names:
        setup = args.dir / f"{name}.setup"
        setup = setup.read_text() if setup.exists() else ""
        variants = args.dir / f"{name}.env"
        variants = variants.read_text().splitlines() if variants.exists() else [""]
        lines = (args.dir / name).read_text().splitlines()
        jobs += [(name, setup, line, variant) for variant in variants for line in lines
                 if line and not line.startswith("#")]

    def normalize(value, prefix):
        return value.replace(os.fsencode(prefix), b"<prefix>") if isinstance(value, bytes) else value

    def differences(up, ori):
        found = {}
        for key in ("status", "stdout", "stderr"):
            a, b = normalize(up[key], WORK / "upstream-install"), normalize(ori[key], args.ori)
            if a != b:
                found[key] = a, b
        for path in sorted(up["files"].keys() | ori["files"].keys()):
            a, b = up["files"].get(path), ori["files"].get(path)
            if a != b:
                found[f"file {path}"] = a, b
            elif not same_sizes(up["sizes"].get(path, []), ori["sizes"].get(path, [])):
                found[f"sizes in {path}"] = up["sizes"].get(path), ori["sizes"].get(path)
        return found

    def compare(job):
        name, setup, line, variant = job
        variables = dict(word.split("=", 1) for word in variant.split())
        script = line.removeprefix("known:")
        # Every thread prepares each area once.
        areas = thread.__dict__.setdefault("areas", {})
        root = areas.get((name, variant))
        if root is None:
            root = areas[name, variant] = Path(tempfile.mkdtemp(dir=scratch)) / "w"
            prepare(upstream_bin, setup, variables, root, args.dir)
        up, ori = (run(p, script, variables, root, args.dir, args.processes) for p in (upstream_bin, ori_bin))
        found = differences(up, ori)
        record = None
        if line.startswith("known:"):
            text = {key: normalize(ori[key], args.ori).decode(errors="backslashreplace").replace(str(root), "<root>")
                    for key in ("stdout", "stderr")}
            record = {"differs": list(found), "upstream status": up["status"], "status": ori["status"], **text}
        report = [f"  {key}:\n    - {a!r:.1500}\n    + {b!r:.1500}" for key, (a, b) in found.items()]
        for sign, only in ("-", up["processes"] - ori["processes"]), ("+", ori["processes"] - up["processes"]):
            report += [f"  process {sign} {p}" for p in only]
        if report and record is None and args.again:
            varies = sum(bool(differences(up, run(upstream_bin, script, variables, root, args.dir))) for _ in range(args.again))
            report.append(f"  upstream differs from itself in {varies} of {args.again} runs")
        return name, variant, line, report, record

    differ = known = 0
    recorded = {}
    thread = threading.local()
    with tempfile.TemporaryDirectory(prefix="ori-diff-") as scratch, cf.ThreadPoolExecutor(args.jobs) as pool:
        scratch = Path(scratch).resolve()
        for name, variant, line, report, record in pool.map(compare, jobs):
            if record:
                key = " ".join([line.removeprefix("known:").strip(), *variant.split()])
                if report:
                    recorded.setdefault(name, {})[key] = record
                path = args.dir / f"{name}.known"
                expected = json.loads(path.read_text()).get(key) if path.exists() else None
                if report and (args.record_known or record == expected):
                    known += 1
                    continue
                report = [f"  expected: {json.dumps(expected)}", f"  found:    {json.dumps(record)}"]
            if report:
                differ += 1
                print(f"{' '.join([name, *variant.split()])}: {line}", *(report if args.v else []), sep="\n", flush=True)
                if record:
                    print("  not the difference in the .known file")
    if args.record_known:
        for name, records in recorded.items():
            (args.dir / f"{name}.known").write_text(json.dumps(records, indent=1) + "\n")
    print(f"{len(jobs)} cases: {len(jobs) - differ - known} equal, {known} known differences, {differ} unexpected")
    sys.exit(differ != 0)


if __name__ == "__main__":
    main()
