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


def darwin(cmd, data, reset, root):
    samples = []
    for _ in range(9):
        result = invoke(["/usr/bin/time", "-l", *cmd], data, reset)
        if result.returncode:
            return {
                "error": f"exit {result.returncode}: "
                + result.stderr.decode(errors="replace").partition("\n")[0]
            }
        samples.append(
            int(re.search(rb"(\d+)\s+instructions retired", result.stderr)[1])
        )
    log = root / "calls"
    log.unlink(missing_ok=True)
    invoke(
        cmd,
        data,
        reset,
        DYLD_INSERT_LIBRARIES=str(root / "count.dylib"),
        FORI_COUNTERS=str(log),
    ).check_returncode()
    counts = dict(
        instructions=round(statistics.mean(sorted(samples)[1:-1])),
        allocations=0,
        bytes_read=0,
        syscalls=collections.Counter(),
    )
    for line in log.read_text().splitlines():
        report = json.loads(line)
        for key in ("allocations", "bytes_read"):
            counts[key] += report[key]
        counts["syscalls"].update(report["syscalls"])
    return counts


def trace(lines):
    calls = collections.Counter()
    total = 0
    pending = {}
    for line in lines:
        m = re.match(r"(\d+)\s+(.*)", line)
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


def linux(cmd, data, reset, root):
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
        opts = (
            ["--cachegrind-out-file=/dev/null"]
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


def generate(args, root):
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
    for size in args.sizes:
        repo = bench.fixture(size, root)
        tracked = bench.tracked_paths()
        for _, label, argv, change, _ in bench.OPS:
            if args.ops and label not in args.ops:
                continue
            os.chdir(repo)
            bench.git("reset", "--hard", "-q", "HEAD")
            bench.git("clean", "-qfdx")
            data = bench.prepare(change, root, tracked)
            # Keep second-resolution index checks away from the racy boundary.
            # Only this disposable index changes; worktree timestamps stay real.
            if Path(".git/index").exists():
                future = time.time() + 2
                os.utime(".git/index", (future, future))
            restore = bench.snapshot(root, "base")
            arms = {}
            for side, binary in [("git", bench.A), ("fori", args.b)]:
                cmd = [binary, *argv.split()]
                arms[side] = (linux if bench.LINUX else darwin)(
                    cmd, data, restore, root
                )
            restore()
            yield size + "/" + label, arms


def flatten(row):
    return {
        **{k: v for k, v in row.items() if k != "syscalls"},
        **{"syscalls." + k: v for k, v in row["syscalls"].items()},
    }


def report(current, previous, limits):
    enforce = previous.get("limits") == current["limits"]
    failures = []
    print("### Work counts — " + current["platform"])
    print(
        "Parent: "
        + (
            "compared"
            if enforce
            else "limits changed; comparison only" if previous else "no artifact"
        )
        + "\n"
    )
    print(
        "|operation|binary|instructions|allocations|bytes read|calls by kind (Δ vs parent)|\n|---|---|---:|---:|---:|---|"
    )
    for name, arms in current["rows"].items():
        for side, row in arms.items():
            old = previous.get("rows", {}).get(name, {}).get(side, {})
            prefix = f"|{name}|{side}|"
            if "error" in row:
                print(prefix + "—|—|—|" + cell(row["error"]) + "|")
                if enforce and "instructions" in old:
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
                        enforce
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
                        calls,
                    ]
                )
                + "|"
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
        "--sizes", nargs="+", choices=["small", "middle"], default=["small", "middle"]
    )
    p.add_argument("--ops", nargs="+", choices=[x[1] for x in bench.OPS])
    args = p.parse_args()
    bench.A = args.a.resolve()
    args.b = args.b.resolve()
    limits = (bench.HERE / "limits.json").read_bytes()
    current = dict(
        limits=hashlib.sha256(limits).hexdigest(),
        platform=os.uname().sysname + " " + os.uname().machine,
    )
    previous = json.loads(args.previous.read_text()) if args.previous else {}
    original = Path.cwd()
    with tempfile.TemporaryDirectory() as tmp:
        try:
            current["rows"] = dict(generate(args, Path(tmp).resolve()))
        finally:
            os.chdir(original)
    args.json.write_text(json.dumps(current, indent=2) + "\n")
    report(current, previous, json.loads(limits))


if __name__ == "__main__":
    main()
