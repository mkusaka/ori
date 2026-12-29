"""Paired process measurements. Run in a disposable directory, never the checkout."""

import argparse, json, os, random, shutil, subprocess as sp, sys, tempfile
import cases
from itertools import islice
from statistics import median
from pathlib import Path

HERE = Path(__file__).resolve().parent
CONTROL = False
TINY = os.getenv("FORI_BENCH") == "tiny"
LINUX = sys.platform.startswith("linux")
SOURCES = {
    "go": ("golang/go", "6885bad7dd86880be6929c02085e5c7a67ff2887"),
    "linux": ("torvalds/linux", "ffc253263a1375a65fa6c9f62a893e9767fbebfa"),
}
# group, label, argv, fixture change, warm starts per batch
OPS = [
    ("Asked by tools", "head", "rev-parse HEAD", "", 10),
    *[
        ("Looking", "status-" + s, "status --porcelain=v2 -z", s, 1)
        for s in ("clean", "one", "hundred", "untracked")
    ],
    *[
        ("Recording", "add-" + s, "add -- bench-input", s, 1)
        for s in ("single", "thousand", "thousand-new", "large")
    ],
    ("Recording", "add-all", "add -A", "hundred", 1),
    ("Looking", "staged", "diff --cached --raw -z", "stage", 2),
    ("Recording", "commit", "commit -m record", "stage", 1),
    ("Asked by tools", "batch", "cat-file --batch", "batch", 1),
    ("Upkeep", "pack", "index-pack --stdin", "pack", 1),
    *cases.EXTRA,
]
LABELS = [op[1] for op in OPS]


def machine():
    if LINUX:
        model = sp.check_output(["lscpu"], text=True, env=dict(os.environ, LC_ALL="C"))
        cpu = next(
            (
                s.split(":", 1)[1].strip()
                for s in model.splitlines()
                if s.startswith("Model name:")
            ),
            os.uname().machine,
        )
    else:
        cpu = sp.check_output(
            ["sysctl", "-n", "machdep.cpu.brand_string"], text=True
        ).strip()
    return dict(cpu=cpu, load=os.getloadavg())


def git(*args):
    return sp.check_output([A, *args])


def files(folder, n, prefix=""):
    folder.mkdir()
    for i in range(n):
        (folder / str(i)).write_text(f"{prefix}{i}\n")


def environment(root):
    os.environ.update(
        HOME=str(root),
        PATH=str(A.parent) + os.pathsep + os.environ["PATH"],
        FORI_SERVER=str(A),
        GIT_CONFIG_NOSYSTEM="1",
        GIT_CONFIG_GLOBAL=os.devnull,
        LC_ALL="C",
        TZ="UTC",
    )
    for role in ("AUTHOR", "COMMITTER"):
        for k, v in dict(
            NAME="Test", EMAIL="test@example.org", DATE="2024-01-01T00:00:00Z"
        ).items():
            os.environ[f"GIT_{role}_{k}"] = v


def rooted_history(store, tip, length):
    # A depth-limited fetch alone is still shallow. Keep the actual sequence
    # of first-parent trees, but give the oldest one a genuine root commit.
    trees = git(
        "-C", store, "log", "--first-parent", f"-{length}", "--format=%T", tip
    ).splitlines()
    if len(trees) != length:
        raise ValueError(f"expected {length} source trees, got {len(trees)}")
    parents = []
    for i, tree in enumerate(reversed(trees)):
        commit = git(
            "-C", store, "commit-tree", tree, *parents, "-m", f"snapshot {i}"
        ).strip()
        parents = ["-p", commit]
    git("-C", store, "update-ref", "refs/heads/main", commit)
    git("-C", store, "repack", "-ad")
    return commit


def fixture(name, root, cache=None):
    repo = root / name
    repo.mkdir()
    os.chdir(repo)
    git("init", "-q", "-b", "main")
    git("config", "gc.auto", "0")
    git("config", "maintenance.auto", "false")
    if TINY or name in ("small", "middle"):
        files(Path("src"), 110 if TINY else 1200 if name == "small" else 12000)
        git("add", ".")
        git("commit", "-qm", "base")
        if name == "go-200":
            for i in range(3):
                Path("src/0").write_text(f"snapshot {i}\n")
                git("commit", "-qam", str(i))
            rooted_history(repo, "HEAD", 4)
        git("repack", "-ad")
    else:
        rooted = name == "go-200"
        project, oid = SOURCES["go" if rooted else name]
        store = cache / (oid + "-200" if rooted else oid)
        if not store.exists():
            store.mkdir(parents=True)
            git("-C", store, "init", "-q", "--bare")
            git(
                "-C",
                store,
                "fetch",
                "--quiet",
                "--depth=200" if rooted else "--depth=1",
                "--no-tags",
                "https://github.com/" + project,
                oid,
            )
            if rooted:
                rooted_history(store, oid, 200)
            else:
                git("-C", store, "update-ref", "refs/heads/main", oid)
                git("-C", store, "repack", "-ad")
        # Reuse the exact pack, without alternates or a network remote.
        for p in (store / "objects/pack").glob("pack-*"):
            shutil.copyfile(p, Path(".git/objects/pack") / p.name)
        if rooted:
            oid = git("-C", store, "rev-parse", "refs/heads/main").strip()
        else:
            shutil.copyfile(store / "shallow", ".git/shallow")
        git("reset", "-q", "--hard", oid)
        if rooted:
            if git("rev-list", "--count", "HEAD").strip() != b"200":
                raise ValueError("incomplete Go clone source")
            git("fsck", "--connectivity-only", "--no-dangling")
    return repo


def tracked_paths():
    paths = (Path(os.fsdecode(p)) for p in git("ls-files", "-z").split(b"\0") if p)
    return list(islice((p for p in paths if not p.is_symlink() and p.is_file()), 100))


def prepare(change, root, tracked):
    path = Path("bench-input")
    if change in ("one", "hundred"):
        for p in tracked[: 1 if change == "one" else 100]:
            with p.open("ab") as f:
                f.write(b"change\n")
    if change in ("single", "stage", "large"):
        path.write_bytes(b"x" * (10 if TINY or change != "large" else 32 << 20))
    if change in ("untracked", "thousand", "thousand-new"):
        if change == "untracked":
            for i in range(2 if TINY else 100):
                files(Path(f"untracked-{i}"), 5 if TINY else 100)
        else:
            # Plain numbers already exist in the synthetic fixture's pack.
            prefix = "bench-new-" if change == "thousand-new" else ""
            files(path, 10 if TINY else 1000, prefix)
    if change == "stage":
        git("add", "bench-input")
    if change == "batch":
        ids = git("ls-files", "-s", "-z").split(b"\0")[:5000]
        data = root / "ids"
        data.write_bytes(b"".join(x.split()[1] + b"\n" for x in ids if x))
        return data
    if change == "pack":
        pack = next(Path(".git/objects/pack").glob("*.pack")).absolute()
        (root / "receive").mkdir(exist_ok=True)
        os.chdir(root / "receive")
        git("init", "-q")
        return pack
    return Path(os.devnull)


def snapshot(root, ref):
    # Keep immutable pack files linked. Reset loose objects, refs, logs and index together.
    base = root / ref

    def copy(src, dst):
        if "/objects/pack/" in src:
            return os.link(src, dst)
        return shutil.copy2(src, dst)

    shutil.rmtree(base, ignore_errors=True)
    shutil.copytree(".git", base, copy_function=copy)

    def restore():
        shutil.rmtree(".git")
        shutil.copytree(base, ".git", copy_function=copy)

    return restore


def workloads(repo, root, selected):
    tracked = tracked_paths()
    made_history = False
    for group, label, argv, change, count in sorted(
        OPS, key=lambda op: op[3] == "history"
    ):
        if selected and label not in selected:
            continue
        os.chdir(repo)
        git("reset", "--hard", "-q", "HEAD")
        git("clean", "-qfdx")
        if change == "history" and not made_history and repo.name != "go-200":
            cases.history(git, TINY)
            made_history = True
        data = prepare(change, root, tracked)
        words = argv.split()
        with cases.setup(git, label, change, tracked, root, words) as (
            reset,
            directory,
        ):

            def command(binary):
                return cases.command(binary, words, label, directory)

            def save(ref):
                restore = snapshot(root, ref)

                def rewind():
                    restore()
                    reset()

                return rewind

            yield group, label, count, data, command, save


def launcher(root):
    exe = root / "run"
    sp.run(["cc", "-O2", HERE / "run.c", "-o", exe], check=True)
    return exe


class Failed(Exception):
    pass


def measure(exe, cmd, data, count, cold, *, faults=False):
    wall = cpu = peak = minor = major = 0
    with data.open("rb") as f:
        if cold:
            os.sync()
            sp.run(
                ["sudo", "-n", "tee", "/proc/sys/vm/drop_caches"],
                input=b"3\n",
                stdout=sp.DEVNULL,
                check=True,
            )
        for _ in range(count):
            f.seek(0)
            p = sp.run([exe, *cmd], stdin=f, capture_output=True, check=True)
            status, elapsed, used, rss, soft, hard = p.stdout.split()
            if int(status):
                raise Failed(int(status), p.stderr.decode(errors="replace"))
            wall += int(elapsed)
            cpu += float(used)
            peak = max(peak, int(rss))
            if faults:
                minor += int(soft)
                major += int(hard)
    row = dict(wall_ns=wall / count, cpu_s=cpu / count, rss_bytes=peak)
    if faults:
        row.update(minor_faults=minor / count, major_faults=major / count)
    return row


def pack_members(result):
    # Different compression and delta choices are legal. Verify each pack and
    # compare the objects in it, not its compressed representation.
    with tempfile.TemporaryDirectory() as tmp:
        # Read back without access to the original bases. This is outside
        # the timed pairs, including the chain-depth and integrity checks.
        fmt = git("rev-parse", "--show-object-format").strip().decode()
        git("init", "-q", "--bare", "--object-format=" + fmt, tmp)
        command = [A, "-C", tmp]
        checked = sp.run(
            [*command, "index-pack", "--strict", "--stdin"],
            input=result.stdout,
            capture_output=True,
        )
        if checked.returncode:
            return checked
        checksum = checked.stdout.split()[-1].decode()
        idx = f"objects/pack/pack-{checksum}.idx"
        verified = sp.run([*command, "verify-pack", "-v", idx], capture_output=True)
        if verified.returncode:
            return verified
        for line in verified.stdout.splitlines():
            fields = line.split()
            if (
                len(fields) == 7
                and len(fields[0]) == len(checksum)
                and int(fields[5]) > 50
            ):
                return sp.CompletedProcess(
                    command, 1, b"", b"pack exceeds default depth"
                )
        fsck = sp.run(
            [*command, "fsck", "--strict", "--full", "--no-dangling"],
            capture_output=True,
        )
        if fsck.returncode:
            return fsck
        with (Path(tmp) / idx).open("rb") as index:
            rows = sp.check_output([*command, "show-index"], stdin=index).splitlines()
        result.stdout = b"".join(row.split()[1] + b"\n" for row in rows)
        return result


def run(row, commands, data, restore, args):
    outputs = []
    edits = []
    for cmd, reset in zip(commands, restore):
        reset()
        with data.open("rb") as f:
            result = sp.run(cmd, stdin=f, capture_output=True)
            if not result.returncode and "/pack-objects/" in row["name"]:
                row.setdefault("pack_bytes", []).append(len(result.stdout))
                result = pack_members(result)
            if (
                not result.returncode
                and row["name"].startswith("go-200/clone-")
                and not row["name"].startswith("go-200/clone-ssh-depth/")
            ):
                # A quiet clone prints nothing even if it loses history. Verify
                # the complete checkout before starting any timed pairs.
                actual = sp.run(
                    [A, "--no-lazy-fetch", "-C", "checkout", "rev-list", "--count", "HEAD"],
                    capture_output=True,
                )
                if (
                    actual.returncode
                    or actual.stdout.strip() != (b"4" if TINY else b"200")
                    or Path("checkout/.git/shallow").exists()
                ):
                    row.update(state="invalid", error=f"incomplete clone: {actual!r}")
                    return
            if not result.returncode and "/push-" in row["name"]:
                try:
                    cases.verify_push(A, row["name"])
                except (sp.CalledProcessError, ValueError) as error:
                    row.update(state="invalid", error=f"incomplete push: {error}")
                    return
            if not result.returncode and "/" in row["name"]:
                try:
                    edits.append(cases.check_edit(git, row["name"].split("/")[1], cmd))
                except (OSError, sp.CalledProcessError, ValueError) as error:
                    row.update(state="invalid", error=f"incorrect edit: {error}")
                    return
            outputs.append(result)
    if len(edits) == 2 and edits[0] != edits[1]:
        row.update(state="invalid", error=f"different resulting objects: {edits!r}")
        return
    a, b = outputs
    if a.returncode or b.returncode or a.stdout != b.stdout:
        row["state"] = (
            "not supported"
            if b.returncode and b"not supported by fori yet" in b.stderr
            else "invalid"
        )
        diff = ""
        if a.stdout != b.stdout:
            i = next(
                (i for i, (x, y) in enumerate(zip(a.stdout, b.stdout)) if x != y),
                min(len(a.stdout), len(b.stdout)),
            )
            diff = f" stdout byte {i}: {a.stdout[i:i+24]!r} vs {b.stdout[i:i+24]!r};"
        row["stderr"] = [p.stderr.decode(errors="replace") for p in outputs]
        row["statuses"] = [p.returncode for p in outputs]
        row["error"] = (
            f"exit {a.returncode}/{b.returncode};{diff} stderr: "
            + " / ".join(s[:240] for s in row["stderr"])
        )
        return
    pairs = row["pairs"] = []
    for i in range(args.pairs):
        if i % 2 == 0:
            first = random.randrange(2)
        else:
            first = 1 - first
        pair = {}
        for j in (first, 1 - first):
            restore[j]()
            try:
                pair["ab"[j]] = measure(
                    args.exe, commands[j], data, row["starts"], row["cold"]
                )
            except Failed as e:
                row.update(
                    state="invalid",
                    error=f'pair {i+1}, {"ab"[j]} exit {e.args[0]}: {e.args[1]}',
                )
                return
        pairs.append(pair)
    row["ratio"] = median(p["a"]["wall_ns"] / p["b"]["wall_ns"] for p in pairs)


def main():
    global A
    parser = argparse.ArgumentParser()
    for key in ("a", "b", "json"):
        parser.add_argument("--" + key, type=Path, required=True)
    parser.add_argument("--pairs", type=int, default=2 if TINY else 20)
    parser.add_argument("--cache", type=Path, default=Path.home() / ".cache/fori-packs")
    parser.add_argument("--cold", action="store_true")
    parser.add_argument("--ops", nargs="+", choices=LABELS)
    parser.add_argument("--sizes", nargs="+", choices=["small", *SOURCES, "go-200"])
    args = parser.parse_args()
    if args.pairs < (1 if TINY else 20):
        parser.error("need 20 pairs")
    A = args.a.absolute()
    B = args.b.absolute()
    output = args.json.absolute()
    cache = args.cache.absolute()
    sizes = args.sizes or (["small"] if TINY else ["small", *SOURCES, "go-200"])
    if (
        sizes == ["go-200"]
        and args.ops
        and any(not x.startswith("clone-") for x in args.ops)
    ):
        parser.error("go-200 is a clone-only fixture")
    host = machine()
    rows = []
    original = Path.cwd()
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        args.exe = launcher(root)
        environment(root)
        for size in sizes:
            selected = args.ops or LABELS
            if size == "go-200":
                selected = [label for label in selected if label.startswith("clone-")]
                if not selected:
                    continue
            repo = fixture(size, root, cache)
            if not TINY and not args.ops:
                skip = {"pack"} if size == "small" else {"add-thousand-new", *cases.PARALLEL}
                if size in SOURCES:
                    skip.update(cases.LIMITED_CLONES)
                selected = [label for label in selected if label not in skip]
            for group, label, count, data, command, save in workloads(
                repo, root, selected
            ):
                storage = (
                    os.getenv("GIT_DEFAULT_HASH", "sha1"),
                    os.getenv("GIT_DEFAULT_REF_FORMAT", "files"),
                )
                actual = git("rev-parse", "--show-object-format", "--show-ref-format")
                if actual.decode().split() != list(storage):
                    raise ValueError(f"{label}: expected {storage}, got {actual!r}")
                cacheable = label in (
                    "status-clean",
                    "status-one",
                    "status-hundred",
                    "status-untracked",
                    "add-all",
                )
                for ref in (
                    ["plain", "untrackedCache"]
                    if cacheable and not CONTROL
                    else ["plain"]
                ):
                    # Populate the optional extension before taking the snapshot.
                    if ref != "plain":
                        git("config", "core.untrackedCache", "true")
                        git("status", "--porcelain=v2", "-z")
                    restore = save(ref)
                    if ref == "plain":
                        plain = restore
                    for cold in (
                        [False, True]
                        if LINUX and args.cold and label in ("head", "status-clean")
                        else [False]
                    ):
                        reference = ref
                        if storage != ("sha1", "files"):
                            reference = "-".join((*storage, ref))
                        name = f"{size}/{label}/{reference}" + ("/cold" if cold else "")
                        print(f"measuring {name}", file=sys.stderr, flush=True)
                        row = dict(
                            host=host,
                            name=name,
                            group=group,
                            reference=reference,
                            cold=cold,
                            starts=1 if TINY or cold else count,
                            state="ok",
                        )
                        run(
                            row,
                            [command(p) for p in (A, B)],
                            data,
                            (restore, plain),
                            args,
                        )
                        plain()
                        rows.append(row)
                        output.write_text(json.dumps(rows))

        os.chdir(original)


if __name__ == "__main__":
    main()
