"""Work counts, not timings. Reset even between probes of the same program."""

import argparse, collections, hashlib, json, os, re, statistics, subprocess as sp, tempfile, time
from pathlib import Path
import bench
from join import cell


def invoke(cmd, data, reset, **env):
    reset()
    with data.open("rb") as f:
        return sp.run(
            cmd, stdin=f, stdout=sp.DEVNULL, stderr=sp.PIPE, env=dict(os.environ, **env)
        )


def darwin(cmd, data, reset, root, *, startup_names=None, calls_only=False):
    samples = []
    for _ in range(0 if calls_only else 9):
        result = invoke(["/usr/bin/time", "-l", *cmd], data, reset)
        if result.returncode:
            return {
                "error": f"exit {result.returncode}: "
                + result.stderr.decode(errors="replace").partition("\n")[0]
            }
        retired = re.search(rb"(\d+)\s+instructions retired", result.stderr)
        if not retired:
            if startup_names is not None:
                break
            raise RuntimeError(
                "macOS does not expose instructions retired; use Linux Cachegrind"
            )
        samples.append(int(retired[1]))
    log = root / "calls"
    log.unlink(missing_ok=True)
    flags = {}
    if startup_names is not None:
        startup_names.unlink(missing_ok=True)
        flags["FORI_STARTUP_NAMES"] = str(startup_names)
    invoke(
        cmd,
        data,
        reset,
        **flags,
        DYLD_INSERT_LIBRARIES=str(root / "count.dylib"),
        FORI_COUNTERS=str(log),
    ).check_returncode()
    counts = dict(
        instructions=(
            round(statistics.mean(sorted(samples)[1:-1])) if len(samples) == 9 else None
        ),
        allocations=0,
        bytes_read=0,
        syscalls=collections.Counter(),
    )
    for line in log.read_text().splitlines():
        report = json.loads(line)
        for key in ("allocations", "bytes_read"):
            counts[key] += report[key]
        counts["syscalls"].update(report["syscalls"])
        if startup_names is not None:
            for key in ("getenv", "config_opens"):
                counts[key] = counts.get(key, 0) + report[key]
    return counts


def trace(lines):
    calls = collections.Counter()
    total = 0
    pending = {}
    for line in lines:
        m = re.match(r"(\d+)\s+(?:\d+\.\d+\s+)?(.*)", line)
        if not m:
            continue
        pid, text = m.groups()
        if "<unfinished ...>" in text:
            pending[pid] = text.split("(")[0]
            continue
        name = pending.pop(pid, "") if text.startswith("<...") else text.split("(")[0]
        if not name.isidentifier():
            continue
        calls[name] += 1
        if name in ("read", "readv", "pread64", "preadv", "preadv2"):
            result = re.search(r"\s+= (\d+)", text)
            if result:
                total += int(result[1])
    return dict(syscalls=dict(sorted(calls.items())), bytes_read=total)


def static_image(binary):
    headers = sp.check_output(["readelf", "-Wl", binary])
    return b"INTERP" not in headers


def allocation_calls(lines):
    # Static glibc has no malloc PLT for Memcheck to interpose. Count
    # calls to the public allocator entry points, not _int_malloc etc.
    total = 0
    allocator = False
    for line in lines:
        if line.startswith("cfn="):
            allocator = bool(
                re.fullmatch(
                    r"(?:__libc_)?(?:malloc|calloc|realloc|aligned_alloc|posix_memalign|memalign)(?:@.*)?",
                    line[4:].strip(),
                )
            )
        elif line.startswith("calls=") and allocator:
            total += int(line.split()[0].split("=")[1])
            allocator = False
    return total


def static_allocations(cmd, data, reset, root):
    with tempfile.TemporaryDirectory(dir=root) as d:
        invoke(
            [
                "valgrind",
                "--tool=callgrind",
                "--trace-children=yes",
                "--compress-strings=no",
                f"--callgrind-out-file={d}/alloc.%p",
                *cmd,
            ],
            data,
            reset,
        ).check_returncode()
        total = 0
        for p in Path(d).glob("alloc.*"):
            with p.open(errors="replace") as lines:
                total += allocation_calls(lines)
        if not total:
            raise RuntimeError("static allocator symbols unavailable")
        return total


def linux(cmd, data, reset, root, *, cachegrind=None, static=False):
    log = root / "calls"
    result = invoke(["strace", "-f", "-s", "0", "-o", log, *cmd], data, reset)
    if result.returncode:
        if b"strace:" in result.stderr:
            result.check_returncode()
        return {
            "error": result.stderr.decode(errors="replace")[:200]
            or f"exit {result.returncode}"
        }
    with log.open() as f:
        counts = trace(f)
    # Hosted VMs often lack a PMU. Cachegrind Ir uses the same model on every host.
    for tool, key, pattern in [
        ("cachegrind", "instructions", r"I\s+refs:\s+([\d,]+)"),
        ("memcheck", "allocations", r"total heap usage:\s+([\d,]+) allocs"),
    ]:
        if static and key == "allocations":
            counts[key] = static_allocations(cmd, data, reset, root)
            continue
        opts = (
            [f"--cachegrind-out-file={cachegrind or os.devnull}"]
            if tool == "cachegrind"
            else ["--leak-check=no", "--undef-value-errors=no"]
        )
        p = invoke(
            ["valgrind", "--tool=" + tool, "--trace-children=yes", *opts, *cmd],
            data,
            reset,
        )
        matches = re.findall(pattern, p.stderr.decode(errors="replace"))
        if p.returncode or not matches:
            raise RuntimeError(p.stderr[-1500:])
        counts[key] = sum(int(x.replace(",", "")) for x in matches)
    return counts


def inflated(cmd, data, reset, root, side):
    log = root / "inflated"
    log.unlink(missing_ok=True)
    env = {"FORI_INFLATE_LOG": str(log)}
    if side == "git":
        library = root / ("inflate.so" if bench.LINUX else "inflate.dylib")
        if not library.exists():
            flags = (
                ["-shared", "-fPIC", "-ldl"] if bench.LINUX else ["-dynamiclib", "-lz"]
            )
            sp.run(
                ["cc", "-O2", bench.HERE / "inflate.c", *flags, "-o", library],
                check=True,
            )
        env["LD_PRELOAD" if bench.LINUX else "DYLD_INSERT_LIBRARIES"] = str(library)
    invoke(cmd, data, reset, **env).check_returncode()
    if not log.exists():
        # Worktree grep can read only plain files. Prove the same binary and
        # environment observe inflation when reading the fixture's HEAD blob
        # before reporting zero. Never add control bytes to the measurement.
        if list(cmd[1:]) == ["grep", "-F", "needle"]:
            control = [*cmd, "HEAD", "--", "bench-history"]
            result = invoke(control, data, reset, **env)
            if result.returncode == 0 and log.exists():
                observed = sum(map(int, log.read_text().splitlines()))
                if observed > 0:
                    return dict(bytes_inflated=0, control_bytes_inflated=observed)
        return {}
    return dict(bytes_inflated=sum(map(int, log.read_text().splitlines())))


def thread_control(root):
    # Equal thread creation and join overhead; vary only worker instructions.
    exe = root / "thread-probe"
    sp.run(
        ["cc", "-O2", "-pthread", bench.HERE / "thread_probe.c", "-o", exe], check=True
    )
    measure = linux if bench.LINUX else darwin
    counts = {}
    for active in (0, 1, 4):
        row = measure([exe, str(active)], Path(os.devnull), lambda: None, root)
        counts[active] = row["instructions"]
    one = counts[1] - counts[0]
    four = counts[4] - counts[0]
    print(
        f"Worker instruction control (idle / one / four): {counts[0]} / {counts[1]} / {counts[4]}\n"
    )
    if one < 10_000_000 or not 3.5 * one <= four <= 4.5 * one:
        raise RuntimeError(f"worker thread instruction control failed: {counts}")
    return counts


def stabilize_indexes(label):
    # A freshly checked-out file can have the same whole-second timestamp
    # as its index. The number of such files varies with checkout speed.
    # Only advance disposable indexes, never the tracked files themselves.
    indexes = [Path(".git/index")]
    if label in bench.cases.PARALLEL:
        linked = list(Path(".git/worktrees").glob("*/index"))
        if len(linked) != 20:
            raise RuntimeError(f"expected 20 linked indexes, found {len(linked)}")
        indexes.extend(linked)
    future = time.time() + 2
    for index in indexes:
        if index.exists():
            os.utime(index, (future, future))


def reset_remove_index(racy):
    # Rewind creates the linked checkout after restoring the saved main index.
    indexes = list(Path('.git/worktrees').glob('*/index'))
    if len(indexes) != 1:
        raise RuntimeError(f'expected one linked index, found {len(indexes)}')
    stamp = 1 if racy else time.time() + 2
    os.utime(indexes[0], (stamp, stamp))


def check_template(repo):
    # Git v2.98.0 templates/info/exclude is read once per linked status or add in fori.
    exclude = repo / '.git/info/exclude'
    expected = '6671fe83b7a07c8932ee89164d1f2793b2318058eb8b98dc5c06ee0a5a3b0ec1'
    if not exclude.is_file() or hashlib.sha256(exclude.read_bytes()).hexdigest() != expected:
        raise RuntimeError('missing or modified .git/info/exclude; check the Git 2.98.0 template installation')


def generate(args, root, current):
    bench.environment(root)
    if not bench.LINUX:
        sp.run(
            [
                "cc",
                "-O2",
                "-dynamiclib",
                bench.HERE / "darwin.c",
                "-o",
                root / "count.dylib",
            ],
            check=True,
        )
    static = bench.LINUX and static_image(args.b)
    if static:
        current["allocation_probe"] = "callgrind-static"
    if args.verify_threads:
        current["worker_instructions"] = thread_control(root)
    for size in args.sizes:
        repo = bench.fixture(size, root)
        check_template(repo)
        for _, label, _, data, command, save in bench.workloads(repo, root, args.ops):
            stabilize_indexes(label)
            restore = save("base")
            for racy in (False, True) if label == 'worktree-remove' else (False,):
                def rewind():
                    restore()
                    if label == 'worktree-remove':
                        reset_remove_index(racy)

                arms = {}
                for side, binary in [("git", bench.A), ("fori", args.b)]:
                    cmd = command(binary)
                    if bench.LINUX:
                        arms[side] = linux(
                            cmd, data, rewind, root, static=static and side == "fori"
                        )
                    else:
                        arms[side] = darwin(cmd, data, rewind, root)
                    if label in ("grep", "blame") and "error" not in arms[side]:
                        probe = (
                            command(args.probe) if side == "fori" and args.probe else cmd
                        )
                        arms[side].update(inflated(probe, data, rewind, root, side))
                rewind()
                yield size + "/" + label + ('-racy' if racy else ''), arms


def flatten(row):
    return {
        **{k: v for k, v in row.items() if k != "syscalls"},
        "syscalls": sum(row["syscalls"].values()),
        **{"syscalls." + k: v for k, v in row["syscalls"].items()},
    }


# Thread scheduling and allocator page reclamation vary even on identical
# inputs. Keep these visible in deltas without gating on their timing.
VOLATILE = {
    "syscalls." + name for name in ("futex", "munmap", "madvise", "brk", "sched_yield")
}


def report(current, previous, limits):
    enforce = previous.get("limits") == current["limits"]
    failures = []
    print("### Work counts — " + current["platform"])
    linux = current["platform"].startswith("Linux ")
    if not linux:
        print("Darwin retired instructions exclude child processes; hosted Linux Git-relative ceilings do not apply.\n")
    print(
        "Baseline: "
        + (
            "compared"
            if enforce
            else "limits changed; comparison only" if previous else "no artifact"
        )
        + "\n"
    )
    print(
        "|operation|binary|instructions|allocations|bytes read|bytes inflated|calls|calls by kind (Δ vs baseline)|\n|---|---|---:|---:|---:|---:|---:|---|"
    )
    for name, arms in current["rows"].items():
        for side, row in arms.items():
            old = previous.get("rows", {}).get(name, {}).get(side, {})
            gate = enforce and side == "fori"
            prefix = f"|{name}|{side}|"
            if "error" in row:
                print(prefix + "—|—|—|—|—|" + cell(row["error"]) + "|")
                if gate and "instructions" in old:
                    failures.append(name + " " + side + " missing")
                continue
            before = flatten(old) if "instructions" in old else {}
            values = {}
            now = flatten(row)
            for key in sorted(now.keys() | before.keys()):
                v = now.get(key, 0)
                base = before.get(key, 0) if before else None
                values[key] = str(v)
                if base is not None and base != v:
                    values[key] += f" ({v-base:+})"
                    if (
                        gate
                        and key not in VOLATILE
                        and (not key.startswith("syscalls.") or v - base > 10)
                        and key.split(".")[0] in limits["metrics"]
                        and 100 * (v - base) > limits["max_growth_percent"] * base
                    ):
                        failures.append(f"{name} {side} {key}: {base} → {v}")
            calls = ", ".join(
                k.split(".")[1] + ": " + v
                for k, v in values.items()
                if k.startswith("syscalls.")
            )
            print(
                prefix
                + "|".join(
                    [
                        values["instructions"],
                        values["allocations"],
                        values["bytes_read"],
                        (
                            values.get("bytes_inflated", "—")
                            if "bytes_inflated" in row
                            else "—"
                        ),
                        values["syscalls"],
                        calls,
                    ]
                )
                + "|"
            )
    # Cachegrind follows child processes on Linux; Darwin time -l does not.
    # The same Linux run counts Git too, so no earlier artifact is needed.
    ceilings = limits["git_instructions_percent"]
    local_ceilings = limits.get("git_instructions_percent_by_platform", {}).get(current["platform"], {})
    for name, arms in (current["rows"].items() if linux else ()):
        ours, git = (arms.get(s, {}).get("instructions") for s in ("fori", "git"))
        if ours and git:
            limit = ceilings.get(name, ceilings["default"])
            limit = min(limit, local_ceilings.get(name, limit))
            if 100 * ours > limit * git:
                failures.append(
                    f"{name} instructions: {100 * ours / git:.0f}% of Git, limit {limit}%"
                )
    if failures:
        raise SystemExit("Growth above limit:\n" + "\n".join(failures))


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--a", type=Path, required=True)
    p.add_argument("--b", type=Path, required=True)
    p.add_argument("--json", type=Path, default=Path("counts.json"))
    p.add_argument("--previous", type=Path)
    p.add_argument(
        "--verify-threads",
        action="store_true",
        help="verify that counters include worker threads",
    )
    p.add_argument(
        "--probe",
        type=Path,
        help="fori built with fori-odb/inflate-count; inflation pass only",
    )
    p.add_argument(
        "--sizes", nargs="+", choices=["small", "middle"], default=["small", "middle"]
    )
    p.add_argument("--ops", nargs="+", choices=bench.LABELS)
    args = p.parse_args()
    bench.A = args.a.resolve()
    args.b = args.b.resolve()
    if args.probe:
        args.probe = args.probe.resolve()
    limits = (bench.HERE / "limits.json").read_bytes()
    current = dict(
        limits=hashlib.sha256(limits).hexdigest(),
        platform=os.uname().sysname + " " + os.uname().machine,
    )
    previous = json.loads(args.previous.read_text()) if args.previous else {}
    original = Path.cwd()
    with tempfile.TemporaryDirectory() as tmp:
        try:
            current["rows"] = dict(generate(args, Path(tmp).resolve(), current))
        finally:
            os.chdir(original)
    args.json.write_text(json.dumps(current, indent=2) + "\n")
    report(current, previous, json.loads(limits))


if __name__ == "__main__":
    main()
