#!/usr/bin/env python3
"""Changes repositories step by step with upstream Git and ori in turns.

usage: interop.py [--upstream DIR] [--ori DIR] [--out DIR] [--jobs N] [--variant V]... [--chain C]... [workflows...]

workflows/<name> has lines "PHASE step [=EXIT] [machine]: script"; indented lines
continue the script. The chain says who is `git` in the phases A, B and C:

  GGG  upstream only: the reference        GOG  Git -> ori -> Git
  OOO  ori only                            OGO  ori -> Git -> ori

"PHASE @name" includes workflows/_name; @base is made here from the variant, a
line of matrix.tsv. A script runs in $W, the worktree; $R is the directory of
everything and $C the common Git directory. EXIT is the status that upstream must
have, 0 by default: a reference which does something else is an error. "machine"
marks standard output that is for programs.

All chains run at the same path with the same dates, so everything can be
compared as it is, except for what RULES lists. The table results.tsv has three
lines for each step, but only "ori" for the reference itself:

  run    status and output of the step, compared with the reference
  state  all files and what upstream says about them, compared with the reference
  ori    what ori says about them, compared with what upstream says

WORKFLOW-VARIANT.raw.jsonl.xz has everything that was compared, one object for each step of a chain:
"run" (status, output, standard error), "files" (mode and content below $R, by
RULES), "upstream" and "ori" (what each of them says: refs, reflogs, objects,
index, status, differences, ...). Bytes that are not UTF-8 are surrogates.

The classes are those of compat/harness/report.py. A chain ends at the first step
that is unsupported or leaves another state; the rest of its steps are "not-run".
Everything that ori does or starts is kept from upstream's programs, see Guard.
"""
import argparse, concurrent.futures as cf, difflib, hashlib, itertools, json, lzma, os, platform, re
import shutil, signal, stat, struct, subprocess, sys, tempfile, threading, time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path[:0] = [str(HERE.parent / "diff"), str(HERE.parent / "harness")]
sys.dont_write_bytecode = True
from report import CLASSES  # noqa: E402
from run import ENV, TABLE, WORK, index, tree  # noqa: E402  (compat/diff/run.py)

CHAINS = ["GGG", "GOG", "OGO", "OOO"]
CHECKS = ["run", "state", "ori"]

# Whatever is left out of a comparison, and why. The results count how often each rule was applied.
RULES = {
    "index-times": "the index has times and inode numbers of files; `index-stat` checks that they are right",
    "index-stat": "stat data in `ls-files --debug` is replaced by whether it is that of the file; an entry with size 0"
                  " counts as right, as the index is written like that when it is as young as the file",
    "split-index": "an entry goes to the index again, and at some number of them a new sharedindex.* is written, when a file"
                   " is as young as the index; the name is a hash over times. That both files exist and what the index has"
                   " besides entries is compared, and all entries by `ls-files`",
    "index-flags": "`ls-files --debug` shows flags that are never written, such as CE_UPDATE_IN_BASE",
    "reftable-name": "the names of tables end in a random number",
    "pack-name": "packs are named by a hash over their bytes; they are identified by the objects they have",
    "pack-bytes": "the bytes of packs, and so of .idx, .rev, .bitmap and multi-pack-index, depend on the choice of deltas"
                  " and on zlib; which files exist is compared, the content is checked by fsck and by reading all objects",
    "pack-list": "in objects/info/packs new packs are in the order of their addresses in memory: the lines are sorted",
    "mtimes": ".mtimes has the times at which objects were written",
}
applied, applied_lock = dict.fromkeys(RULES, 0), threading.Lock()


def rule(name, times=1):
    with applied_lock:
        applied[name] += times


class Broken(Exception):
    """The harness or a workflow is wrong, not one of the implementations."""


# --- what runs ---

SYSTEM_GIT = ["/usr/bin/git", "/usr/local", "/opt/homebrew", "/Library/Developer", "/Applications/Xcode.app"]


class Guard:
    """Keeps other implementations away from ori.

    PATH has ori and a directory of links to the programs of the system without
    those named git*. The trace2 events of all processes must show no other git.
    On macOS the kernel also refuses to run or read anything of upstream's build
    and to run any Git of the system."""

    def __init__(self, upstream, tools):
        self.upstream, self.sandbox = upstream, []
        if platform.system() == "Darwin":
            denied = "".join(f"(subpath {json.dumps(p)})" for p in [str(upstream), *SYSTEM_GIT])
            profile = f"(version 1)(allow default)(deny process-exec {denied})(deny file-read-data (subpath {json.dumps(str(upstream))}))"
            self.sandbox = ["/usr/bin/sandbox-exec", "-p", profile]
            done = subprocess.run([*self.sandbox, "/bin/sh", "-c", f'"{upstream}/git" version'], capture_output=True)
            if done.returncode != 126:
                raise Broken(f"the sandbox does not refuse upstream's git: {done}")

    def foreign(self, trace, prefix):
        """Programs in the trace that are a Git, but not ori."""
        found = set()
        for line in trace.read_text().splitlines() if trace.exists() else []:
            event = json.loads(line)
            argv = event.get("argv") or [""]
            if event["event"] in ("start", "child_start", "exec") and "/" in argv[0]:
                path = Path(os.path.realpath(argv[0]))
                if path.is_relative_to(self.upstream) or (
                        path.name.startswith("git") and not path.is_relative_to(prefix)):
                    found.add(argv[0])
        return sorted(found)


class Actor:
    """An implementation. `build` is given for upstream: then questions go to the
    program in it, without the shell script around it."""

    def __init__(self, name, bin_dir, tools, guard=None, build=None):
        self.name, self.bin, self.guard = name, bin_dir.resolve(), guard
        self.asked = (build or self.bin) / "git"
        self.asked_env = {"GIT_EXEC_PATH": str(build)} if build else {}
        self.path = f"{self.bin}:{tools}"
        # Without this check a missing build would silently select another Git.
        done = subprocess.run([self.bin / "git", "version"], capture_output=True, text=True,
                              env={"PATH": str(tools)})
        if not done.stdout.startswith("git version 2.98.0"):
            raise Broken(f"{self.bin}/git is not a build of 2.98.0: {done.stdout!r}")
        if guard:
            if (self.bin / "git").read_bytes()[:2] == b"#!":
                raise Broken(f"{self.bin}/git is a script, not ori")
            done = subprocess.run([self.bin / "git", "--exec-path"], capture_output=True, text=True,
                                  env={"PATH": str(tools)})
            if not Path(done.stdout.strip()).resolve().is_relative_to(self.bin.parent):
                raise Broken(f"the exec path of ori is outside of it: {done.stdout!r}")

    def run(self, argv, cwd, env):
        """(status, stdout, stderr, messages of what is not ported)"""
        log = Path(env["ORI_UNPORTED_LOG"])
        log.write_bytes(b"")  # ori only writes to a file that exists
        argv = [*(self.guard.sandbox if self.guard else []), *argv]
        p = subprocess.Popen(argv, cwd=cwd, env={**env, "PATH": self.path}, stdin=subprocess.DEVNULL,
                             stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True)
        try:
            out, err = p.communicate(timeout=900)
        except subprocess.TimeoutExpired:
            os.killpg(p.pid, signal.SIGKILL)
            out, err = p.communicate()
            return "timeout", out, err, []
        lines = log.read_text(errors="replace").splitlines()
        unported = [l.removeprefix("##unported ") for l in lines if l.startswith("##unported ")]
        log.unlink(missing_ok=True)
        return p.returncode, out, err, unported


def make_tools(directory):
    """Links to all programs of the system except for Git's."""
    directory.mkdir()
    for source in ("/bin", "/usr/bin", "/sbin", "/usr/sbin"):
        for name in os.listdir(source) if os.path.isdir(source) else []:
            if not name.startswith("git") and not (directory / name).is_symlink():
                (directory / name).symlink_to(f"{source}/{name}")
    return directory


# --- variants and workflows ---

def load_matrix():
    lines = [l.split("\t") for l in (HERE / "matrix.tsv").read_text().splitlines() if not l.startswith("#")]
    names, rows = lines[0], [dict(zip(lines[0], l)) for l in lines[1:]]
    for a, b in itertools.combinations(names[1:], 2):
        missing = {(r[a], s[b]) for r in rows for s in rows} - {(r[a], r[b]) for r in rows}
        if missing:
            raise Broken(f"matrix.tsv: no variant has {a}, {b} = {sorted(missing)}")
    return {r["variant"]: r for r in rows}


class Step:
    def __init__(self, phase, name, status, machine, script):
        self.phase, self.name, self.status, self.machine, self.script = phase, name, status, machine, script


def base(v):
    """The steps that make a repository of the variant with three commits; the last is loose."""
    init = {"normal": 'git init -q repo',
            "bare": 'git init -q --bare main.git && git -C main.git worktree add -q --orphan -b main ../repo',
            "worktree": 'git init -q -b trunk main && echo trunk >main/trunk && git -C main update-index --add trunk &&'
                        ' git -C main commit -q -m trunk && git -C main worktree add -q --orphan -b main ../repo'}
    skip = " && git update-index --skip-worktree skipped" if v["index"] == "3" else ""
    options = ((" --cruft --cruft-expiration=never" if v["cruft"] == "yes" else "")
               + (" --write-midx" if v["midx"] == "yes" else "")
               + (" --write-bitmap-index" if v["bitmap"] == "yes" else ""))
    return [
        ("init", f'cd "$R" && {init[v["place"]]}'),
        ("first", "mkdir -p dir/deep && seq 1 10 >a.txt && echo b >dir/b.txt && echo c >dir/deep/c.txt &&"
                  " echo skipped >skipped && printf '#!/bin/sh\\n' >run && chmod +x run && ln -s a.txt link &&"
                  " git update-index --add a.txt dir/b.txt dir/deep/c.txt skipped run link &&"
                  f" git commit -q -m first{skip}"),
        ("second", "echo two >two.txt && git update-index --add two.txt && git commit -q -m second &&"
                   " git tag -a -m 'one tag' v1"),
        ("store", "echo lost | git hash-object -w --stdin >/dev/null &&"
                  f" git repack -q -a -d{options}"
                  + (" && git commit-graph write --reachable" if v["graph"] == "yes" else "")),
        ("third", "echo three >three.txt && git update-index --add three.txt && git commit -q -m third"),
    ]


def config(v):
    yes = lambda name: "true" if v[name] == "yes" else "false"
    version = "[core]\n\tsplitIndex = true\n" if v["index"] == "split" else f"[index]\n\tversion = {v['index']}\n"
    return (f"[init]\n\tdefaultBranch = main\n{version}[core]\n\tcommitGraph = {yes('graph')}\n"
            f"[gc]\n\tautoDetach = false\n\twriteCommitGraph = {yes('graph')}\n\tcruftPacks = {yes('cruft')}\n"
            f"[maintenance]\n\tautoDetach = false\n[repack]\n\twriteBitmaps = {yes('bitmap')}\n"
            f"[pack]\n\twriteReverseIndex = {yes('rev')}\n"
            "[protocol \"file\"]\n\tallow = always\n")


def load(name, variant, phase=None):
    """The steps of a workflow; `phase` replaces those of an included one."""
    lines = []
    for line in (HERE / "workflows" / name).read_text().splitlines():
        if line[:1].isspace():
            lines[-1] += "\n" + line.strip()
        elif line and not line.startswith("#"):
            lines.append(line)
    steps = []
    for line in lines:
        if m := re.fullmatch(r"([ABC]) @(\w+)", line):
            if m[2] == "base":
                steps += [Step(phase or m[1], n, 0, False, s) for n, s in base(variant)]
            else:
                steps += load(f"_{m[2]}", variant, phase or m[1])
        elif m := re.fullmatch(r"([ABC]) ([\w-]+)(?: =(\d+))?( machine)?:\s(.*)", line, re.S):
            steps.append(Step(phase or m[1], m[2], int(m[3] or 0), bool(m[4]), m[5].strip()))
        else:
            raise Broken(f"{name}: {line!r}")
    if phase is None:
        if [k for k, _ in itertools.groupby(s.phase for s in steps)] != ["A", "B", "C"]:
            raise Broken(f"{name}: the phases must be A, B, C in this order")
        if len({s.name for s in steps}) != len(steps):
            raise Broken(f"{name}: two steps have the same name")
    return steps


# --- the state of a repository ---

def pack_objects(idx):
    """A name for a pack: a hash over the object names in its index."""
    if idx[:8] != b"\xfftOc\0\0\0\2":
        return "unknown-index"
    count, = struct.unpack(">I", idx[8 + 255 * 4:8 + 256 * 4])
    # The rest has CRCs, offsets and two hashes: 8 bytes for each object, more only for packs above 2 GB.
    rawsz = 32 if len(idx) - 1032 == count * 40 + 64 else 20
    return hashlib.sha1(idx[1032:1032 + count * rawsz]).hexdigest()


ENTRY = re.compile(rb"\d+ [0-9a-f]{40,64} ")
PACK = re.compile(r"(.*objects/pack/)(pack-[0-9a-f]+|multi-pack-index-[0-9a-f]+|multi-pack-index)(\.\w+)?")


def files(root):
    """All files below root, by the rules."""
    found, packs, result = tree(root), {}, {}
    for key, data in found.items():
        if key.endswith(".idx") and PACK.fullmatch(key):
            packs[key[:-4]] = pack_objects(data.split(b"\n", 1)[1])
    for key, data in found.items():
        name = os.path.basename(key)
        rule("index-times", name == "index")
        if name.startswith("sharedindex.") or name == "index" and b"\nlink" in data:
            rule("split-index")
            data = b"\n".join(l for l in data.split(b"\n") if not ENTRY.match(l) and name == "index")
        rule("reftable-name", "/reftable/0x" in key)
        if m := PACK.fullmatch(key):
            mode = data.split(b"\n", 1)[0]
            rule("mtimes" if m[3] == ".mtimes" else "pack-bytes")
            if m[2].startswith("pack-"):
                rule("pack-name")
                key = f"{m[1]}pack-{packs.get(m[1] + m[2], 'without-index')}{m[3] or ''}"
            else:
                key = f"{m[1]}multi-pack-index{m[3] or ''}"
            data = result.get(key, b"") + mode + b"\n"
        elif key.endswith("objects/info/packs"):
            rule("pack-list")
            prefix = key.removesuffix("info/packs") + "pack/"
            known = lambda m: b"P pack-" + packs.get(prefix + m[1].decode(), m[1].decode()).encode() + b".pack"
            data = b"\n".join(sorted(re.sub(rb"P (pack-[0-9a-f]+)\.pack", known, data).split(b"\n")))
        result[key] = data
    return result


class Site:
    """A worktree or a bare repository below the root."""

    def __init__(self, path, root):
        self.path, self.name = path, str(path.relative_to(root))
        dot = path / ".git"
        self.worktree = dot.exists()
        self.gitdir = path
        if dot.is_dir():
            self.gitdir = dot
        elif dot.is_file():
            self.gitdir = path / dot.read_text().removeprefix("gitdir: ").rstrip("\n")
        common = self.gitdir / "commondir"
        self.common = (self.gitdir / common.read_text().strip() if common.is_file() else self.gitdir).resolve()


def sites(root):
    found = []
    for directory, dirs, names in os.walk(root):
        dirs.sort()
        if ".git" in dirs or ".git" in names:
            found.append(Site(Path(directory), root))
            dirs[:] = [d for d in dirs if d != ".git"]
        elif "HEAD" in names and "objects" in dirs:
            found.append(Site(Path(directory), root))
            dirs.clear()
    return found


def stat_data(output, top):
    """Rule index-stat."""
    result, path = [], None
    for line in output.decode(errors="surrogateescape").splitlines():
        m = re.fullmatch(r"  (ctime|mtime|dev|uid|size): .*", line)
        if not m:
            path = line.split("\t", 1)[-1]
            result.append(line)
        elif m[1] == "ctime":
            ctime = line
        elif m[1] == "mtime":
            mtime = line
        elif m[1] == "dev":
            ino = line
        elif m[1] == "size":
            size, flags = re.fullmatch(r"  size: (\d+)\tflags: (\w+)", line).groups()
            rule("index-stat")
            try:
                st = os.lstat(os.path.join(top, path))
                right = (ctime == f"  ctime: {st.st_ctime_ns // 10**9}:{st.st_ctime_ns % 10**9}"
                         and mtime == f"  mtime: {st.st_mtime_ns // 10**9}:{st.st_mtime_ns % 10**9}"
                         and ino == f"  dev: {st.st_dev & 0xffffffff}\tino: {st.st_ino & 0xffffffff}"
                         and int(size) in (0, st.st_size))
                empty = ctime == "  ctime: 0:0"
            except OSError:
                right, empty = False, ctime == "  ctime: 0:0"
            rule("index-flags", int(flags, 16) & ~0x6000ffff != 0)
            result.append(f"  stat {'right' if right else 'none' if empty else 'stale'} flags {int(flags, 16) & 0x6000ffff:x}")
    return "\n".join(result).encode(errors="surrogateescape")


LOG = "%gd%x00%H%x00%gn%x00%ge%x00%gs"
REF = "%(refname) %(objectname) %(objecttype) %(*objectname)"


def views(site, reflogs, first):
    """What both implementations are asked about a site: (name, arguments).
    `reflogs` gets the names of the reflogs, when upstream was asked for them."""
    yield "refs", ["for-each-ref", "--include-root-refs", "--format=" + REF]
    # Not together with the root refs: see %(symref) in docs/known-differences.md.
    yield "symrefs", ["for-each-ref", "--format=%(refname) %(symref)"]
    yield "HEAD", ["symbolic-ref", "HEAD"]
    yield "reflogs", ["reflog", "list"]
    if reflogs.get(site.name):
        yield "reflog entries", ["log", "-g", "--date=raw", "--format=" + LOG, *reflogs[site.name], "--"]
    if first:  # once for each repository
        yield "objects", ["cat-file", "--batch-all-objects", "--batch-check"]
        yield "worktrees", ["worktree", "list", "--porcelain", "-z"]
        yield "fsck", ["fsck", "--full", "--strict", "--no-progress"]
    if site.worktree:
        yield "index", ["ls-files", "--stage", "-v", "--debug"]
        yield "status", ["status", "--porcelain=v2", "-z", "--branch", "--show-stash", "--ignored", "-uall"]
        yield "unstaged", ["diff", "--binary", "--full-index"]
        yield "staged", ["diff", "--cached", "--binary", "--full-index"]


class Area:
    """A place where the chains run one after the other."""

    def __init__(self, scratch):
        self.top = Path(tempfile.mkdtemp(dir=scratch))
        self.root = self.top / "w"

    def env(self, variant, number):
        date = f"{1112911993 + 60 * number} -0700"
        place = {"normal": "repo/.git", "bare": "main.git", "worktree": "main/.git"}[variant["place"]]
        return {**ENV, "GIT_AUTHOR_DATE": date, "GIT_COMMITTER_DATE": date,
                "GIT_DEFAULT_HASH": variant["hash"], "GIT_DEFAULT_REF_FORMAT": variant["refs"],
                "HOME": str(self.top / "home"), "R": str(self.root), "W": str(self.root / "repo"),
                "C": str(self.root / place), "ORI_UNPORTED_LOG": str(self.top / "unported")}

    def ask(self, actor, env, reflogs):
        """What an implementation says: {(site, view): (status, stdout, stderr)}, and what it lacks."""
        said, unported, repositories = {}, {}, set()
        for site in sites(self.root):
            # Looking must change nothing, so a partial clone may not get objects either.
            here = {**env, **actor.asked_env, "GIT_OPTIONAL_LOCKS": "0", "GIT_NO_LAZY_FETCH": "1"}
            original = site.gitdir / "index"
            if site.worktree and original.exists():
                # Some commands refresh the index: they get a copy.
                shutil.copy2(original, self.top / "index")
                here["GIT_INDEX_FILE"] = str(self.top / "index")
            cwd = site.path if site.path.is_dir() else self.root
            for name, args in views(site, reflogs, site.common not in repositories):
                status, out, err, lacks = actor.run([actor.asked, *args], cwd, here)
                key = f"{site.name}: {name}"
                if name == "index":
                    out = stat_data(out, site.path)
                if name == "reflogs" and actor.name == "upstream":
                    reflogs[site.name] = out.decode().split()
                if lacks:
                    unported[key] = lacks
                said[key] = status, out, err
            repositories.add(site.common)
        return said, unported


# --- comparison ---

def excerpt(a, b):
    text = [v.decode(errors="backslashreplace") if isinstance(v, bytes) else str(v) for v in (a, b)]
    lines = list(difflib.unified_diff(*(t.replace("\0", "\\0\n").splitlines() for t in text), lineterm="", n=1))[2:]
    return "".join(f"    {l:.300}\n" for l in lines[:20]) or f"    {text[0]!r:.300}\n    {text[1]!r:.300}\n"


def compare_run(step, a, b):
    """(class, what differs) of two results of a script."""
    where = [(n, x, y) for n, x, y in zip(("status", "stdout", "stderr"), a, b) if x != y]
    severe = a[0] != b[0] or step.machine and a[1] != b[1]
    return "different" if severe else "display" if where else "match", where


def compare_said(a, b):
    cls, where = "match", []
    for key in sorted(a.keys() | b.keys()):
        x, y = a.get(key, ("absent", b"", b"")), b.get(key, ("absent", b"", b""))
        if x != y:
            severe = x[:2] != y[:2]
            cls = "different" if severe or cls == "different" else "display"
            where += [(f"{key} {n}", i, j) for n, i, j in zip(("status", "stdout", "stderr"), x, y) if i != j]
    return cls, where


def compare_files(a, b):
    return [(f"file {k}", a.get(k, "absent"), b.get(k, "absent")) for k in sorted(a.keys() | b.keys()) if a.get(k) != b.get(k)]


def realized(v, root):
    """The repository made by base() must be of the variant."""
    repo, = [s for s in sites(root) if s.name == "repo"]
    entries = index((repo.gitdir / "index").read_bytes()).split(b"\n")
    config_file = (repo.common / "config").read_text()
    names = [str(p.relative_to(repo.common / "objects")) for p in (repo.common / "objects").rglob("*")]
    found = {
        "hash": "sha256" if "objectformat = sha256" in config_file.lower() else "sha1",
        "refs": "reftable" if (repo.common / "reftable").exists() else "files",
        "place": "normal" if repo.common == repo.gitdir.resolve() else "bare" if "bare = true" in config_file else "worktree",
        "index": "split" if b"link" in entries else entries[0].decode().removeprefix("version "),
        "graph": "info/commit-graph" in names or "info/commit-graphs" in names,
        "midx": any("multi-pack-index" in n for n in names),
        "bitmap": any(n.endswith(".bitmap") for n in names),
        "cruft": any(n.endswith(".mtimes") for n in names),
        "rev": any(n.endswith(".rev") for n in names),
    }
    for name, value in found.items():
        value = {True: "yes", False: "no"}.get(value, value) if isinstance(value, bool) else value
        if value != v[name]:
            raise Broken(f"{v['variant']}: {name} is {value} instead of {v[name]}")


def readable(value):
    if isinstance(value, dict):
        return {os.fsencode(k).decode(errors="surrogateescape"): readable(v) for k, v in value.items()}
    if isinstance(value, tuple):
        return [readable(v) for v in value]
    return value.decode(errors="surrogateescape") if isinstance(value, bytes) else value


def run_chain(area, chain, steps, variant, actors, reference, keep):
    """Yields (step, check, class, what differs). Fills `reference` when the chain is GGG.
    `keep` gets the raw results."""
    shutil.rmtree(area.top, ignore_errors=True)
    area.root.mkdir(parents=True)
    (area.top / "home").mkdir()
    (area.top / "home" / ".gitconfig").write_text(config(variant))
    upstream, ori = actors["G"], actors["O"]
    ended = None
    for number, step in enumerate(steps):
        if ended:
            for check in CHECKS if chain != "GGG" else ["ori"]:
                yield step, check, "not-run", [(ended, "", "")]
            continue
        actor = actors[chain["ABC".index(step.phase)]]
        env = area.env(variant, number)
        trace = area.top / "trace"
        cwd = area.root / "repo"
        done = actor.run(["/bin/sh", "-c", step.script], cwd if cwd.is_dir() else area.root,
                         {**env, "GIT_TRACE2_EVENT": str(trace)})
        foreign = actor.guard.foreign(trace, actor.bin.parent) if actor.guard else []
        if actor.guard and not trace.exists() and "git " in step.script:
            raise Broken(f"{chain} {step.name}: ori wrote no trace")
        trace.unlink(missing_ok=True)
        result, unported = done[:3], done[3]
        before = files(area.root)
        said, _ = area.ask(upstream, env, reflogs := {})
        # In self_test.py both can be the same.
        ori_said, ori_lacks = area.ask(ori, env, reflogs) if ori is not upstream else (said, {})
        after = files(area.root)
        if before != after:
            raise Broken(f"{chain} {step.name}: looking at the state changes it: {compare_files(before, after)!r:.1000}")
        keep({"chain": chain, "step": step.name, "variant": variant["variant"], "git": actor.name, "script": step.script,
              "run": readable(result), "files": readable(before), "upstream": readable(said), "ori": readable(ori_said)})
        if chain == "GGG":
            if result[0] != step.status:
                raise Broken(f"{step.name}: the reference exits with {result[0]}: {result[2].decode()}")
            if number + 1 < len(steps) and [step.name, steps[number + 1].name] == ["store", "third"]:
                realized(variant, area.root)
            reference.append((result, said, before))
        want, want_said, want_files = reference[number]
        cls, where = compare_run(step, want, result)
        if foreign:
            cls, where = "different", [("another git was started", "", " ".join(foreign)), *where]
        if unported:
            cls, where = "unsupported", [("; ".join(unported), "", "")]
        if chain != "GGG":
            yield step, "run", cls, where
        state, state_where = compare_said(want_said, said)
        if other := compare_files(want_files, before):
            state, state_where = "different", other + state_where
        if unported:
            state, state_where = "not-run", [("the step is unsupported", "", "")]
        if chain != "GGG":
            yield step, "state", state, state_where
        if unported:
            yield step, "ori", "not-run", state_where
        else:
            lacking = {k: v for k, v in ori_said.items() if k not in ori_lacks}
            view, view_where = compare_said({k: v for k, v in said.items() if k not in ori_lacks}, lacking)
            if ori_lacks and view != "different":
                view = "unsupported"
            view_where = [(f"{k}: {'; '.join(v)}", "", "") for k, v in ori_lacks.items()] + view_where
            yield step, "ori", view, view_where
        if unported or state == "different" or foreign or cls == "different":
            ended = f"ended by {'unsupported' if unported else 'a difference'} in {step.name}"


# --- main ---

def load_differences():
    rows = [l.split("\t") for l in (HERE / "differences.tsv").read_text().splitlines() if l and not l.startswith("#")]
    for r in rows:
        if len(r) != 6 or r[4] not in ("environment", "display") or not r[5]:
            raise Broken(f"differences.tsv: {r}")
    return {tuple(r[:4]): r[4] for r in rows}


def execute(workflows, variants, chains, actors, jobs, examined=None, out=None):
    """[(chain, workflow, step, variant, check, class, what differs)] in a fixed order.
    The raw results are written to a file for each pair in the directory `out`."""
    matrix, examined = load_matrix(), examined or {}
    work = [(w, v, load(w, matrix[v])) for w in workflows for v in variants]
    local = threading.local()

    def one(item):
        workflow, v, steps = item
        area = local.__dict__.setdefault("area", None) or Area(scratch)
        local.area = area
        rows, reference, raw = [], [], []
        keep = lambda record: raw.append(json.dumps({"workflow": workflow, **record}) + "\n")
        for chain in ["GGG", *(c for c in chains if c != "GGG")]:
            try:
                for step, check, cls, where in run_chain(area, chain, steps, matrix[v], actors, reference, keep if out else lambda _: None):
                    if cls in ("different", "display"):
                        cls = examined.get((workflow, step.name, v, check)) or examined.get(
                            (workflow, step.name, "*", check)) or cls
                    rows.append((chain, workflow, step.name, v, check, cls, where))
            except Broken as e:
                raise Broken(f"{workflow} {v}: {e}") from None
        if out:
            with lzma.open(out / f"{workflow}-{v}.raw.jsonl.xz", "wt") as f:
                f.writelines(raw)
        subprocess.run(["chmod", "-R", "u+rwx", area.top], stderr=subprocess.DEVNULL)
        print(f"{workflow} {v}: done", file=sys.stderr, flush=True)
        return rows

    with tempfile.TemporaryDirectory(prefix="ori-interop-") as scratch, cf.ThreadPoolExecutor(jobs) as pool:
        scratch = Path(scratch).resolve()
        futures = [pool.submit(one, item) for item in work]
        try:
            return [row for f in futures for row in f.result()]
        except BaseException:
            pool.shutdown(cancel_futures=True)
            raise


def summary(rows):
    lines = [f"{'chain':7}{'check':7}{'total':>7}" + "".join(f"{c:>13}" for c in CLASSES)]
    for chain in CHAINS:
        for check in CHECKS:
            classes = [r[5] for r in rows if r[0] == chain and r[4] == check]
            if classes:
                lines.append(f"{chain:7}{check:7}{len(classes):7}" + "".join(f"{classes.count(c):13}" for c in CLASSES))
    lines.append("")
    lines.append(f"{'workflow':22}{'total':>7}" + "".join(f"{c:>13}" for c in CLASSES))
    for workflow in dict.fromkeys(r[1] for r in rows):
        classes = [r[5] for r in rows if r[1] == workflow]
        lines.append(f"{workflow:22}{len(classes):7}" + "".join(f"{classes.count(c):13}" for c in CLASSES))
    return "\n".join(lines)


def names():
    return sorted(p.name for p in (HERE / "workflows").iterdir() if not p.name.startswith("_"))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--upstream", default=WORK / "upstream", type=Path, help="build directory")
    ap.add_argument("--ori", default=WORK / "ori-install", type=Path)
    ap.add_argument("--out", default=WORK / "interop", type=Path, help="directory for the results")
    ap.add_argument("--jobs", type=int, default=3)
    ap.add_argument("--variant", action="append")
    ap.add_argument("--chain", action="append", choices=CHAINS)
    ap.add_argument("workflows", nargs="*")
    a = ap.parse_args()
    a.upstream, a.ori = a.upstream.resolve(), a.ori.resolve()
    a.out.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="ori-tools-") as tools:
        tools = make_tools(Path(tools).resolve() / "bin")
        guard = Guard(a.upstream, tools)
        actors = {"G": Actor("upstream", a.upstream / "bin-wrappers", tools, build=a.upstream), "O": Actor("ori", a.ori / "bin", tools, guard)}
        binary = hashlib.sha256((a.ori / "bin/git").read_bytes()).hexdigest()
        started, began = time.strftime("%FT%T%z"), time.time()
        rows = execute(a.workflows or names(), a.variant or list(load_matrix()), a.chain or CHAINS, actors, a.jobs,
                       load_differences(), a.out)
    git = lambda *args: subprocess.run(["git", "-C", HERE, *args], capture_output=True, text=True).stdout.strip()
    meta = {"started": started, "seconds": round(time.time() - began), "os": platform.system(),
            "release": platform.release(), "machine": platform.machine(), "binary_sha256": binary,
            "harness_commit": git("rev-parse", "HEAD"), "harness_dirty": bool(git("status", "--porcelain")),
            "sandbox": bool(guard.sandbox), "rules": {n: {"applied": applied[n], "reason": r} for n, r in RULES.items()}}
    (a.out / "meta.json").write_text(json.dumps(meta, indent=1) + "\n")
    with open(a.out / "results.tsv", "w") as table, open(a.out / "details.txt", "w", errors="backslashreplace") as details:
        print("# chain\tworkflow\tstep\tvariant\tcheck\tclass\tdetail", file=table)
        for *row, where in rows:
            detail = "; ".join(w[0] for w in where)
            print(*row, re.sub(r"\s+", " ", detail)[:200], sep="\t", file=table)
            if row[-1] not in ("match", "not-run"):
                print(*row, file=details)
                for name, x, y in where:
                    print(f"  {name}\n{excerpt(x, y) if x != y else ''}", end="", file=details)
    print(summary(rows))
    print(f"binary {binary[:16]}, sandbox {'on' if guard.sandbox else 'off'}, results in {a.out}")
    sys.exit(any(r[5] not in ("match", "environment", "display") for r in rows))


if __name__ == "__main__":
    try:
        main()
    except Broken as e:
        sys.exit(f"harness: {e}")
