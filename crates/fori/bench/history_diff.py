"""Separate worktree scanning, rename selection and patch generation costs."""

import argparse
import json
import os
from pathlib import Path
import statistics
import subprocess as sp
import tempfile

import bench
import cases


def workloads(root):
    tracked = bench.tracked_paths()
    bench.prepare("hundred", root, tracked)
    yield "work-raw", ["--raw"]
    yield "work-patch", ["-p"]
    bench.git("reset", "--hard", "-q", "HEAD")
    cases.history(bench.git, bench.TINY)
    for label, flag in [("many-raw", "--raw"), ("many-patch", "-p")]:
        yield label, [flag, "HEAD~24", "HEAD"]

    # Different basenames force inexact candidates through the score matrix.
    count = 8 if bench.TINY else 192
    lines = 40 if bench.TINY else 200000
    folder = Path("diff-input")
    folder.mkdir()
    for i in range(count):
        (folder / f"a{i}").write_bytes(f"row {i} unchanged\n".encode() * 256)
    big = Path("diff-large")
    big.write_bytes(b"".join(f"line {i}\n".encode() for i in range(lines)))
    bench.git("add", folder, big)
    before = bench.git("write-tree").strip().decode()
    for i in range(count):
        (folder / f"a{i}").rename(folder / f"b{i}")
    bench.git("add", "-A", folder)
    exact = bench.git("write-tree").strip().decode()
    for i in range(count):
        with (folder / f"b{i}").open("ab") as stream:
            stream.write(b"a change\n")
    big.write_bytes(
        b"".join(
            f"{'edit' if i % 23 == 0 else 'line'} {i}\n".encode() for i in range(lines)
        )
    )
    bench.git("add", folder, big)
    after = bench.git("write-tree").strip().decode()
    # All three trees must survive packing even though they are not commits.
    bench.git("update-ref", "refs/bench/before", before)
    bench.git("update-ref", "refs/bench/exact", exact)
    bench.git("update-ref", "refs/bench/after", after)
    bench.git("repack", "-adq")
    yield "rename-off", [
        "--no-renames",
        "--name-status",
        before,
        after,
        "--",
        str(folder),
    ]
    yield "rename-exact", ["-M", "--name-status", before, exact, "--", str(folder)]
    yield "rename-edited", ["-M", "--name-status", before, after, "--", str(folder)]
    yield "rename-patch", ["-M", "-p", before, after, "--", str(folder)]
    yield "large-stat", ["--stat", before, after, "--", str(big)]
    yield "large-patch", ["-p", before, after, "--", str(big)]


def profile(command, output, elapsed):
    # Record repeated executions but report only samples in the client.
    count = max(3, min(100, int(500000000 / max(1, elapsed))))
    data = output.with_suffix(".data")
    sp.run(
        [
            "perf",
            "record",
            "-q",
            "-e",
            "cpu-clock:u",
            "-F",
            "997",
            "-o",
            data,
            "--",
            "bash",
            "-c",
            'n=$1; shift; for ((i=0;i<n;i++)); do "$@" || exit; done',
            "repeat",
            str(count),
            *command,
        ],
        check=True,
        stdout=sp.DEVNULL,
    )
    with output.with_suffix(".perf.txt").open("wb") as stream:
        sp.run(
            [
                "perf",
                "report",
                "--stdio",
                "--no-children",
                "--comms",
                command[0].name,
                "--sort",
                "symbol",
                "-i",
                data,
            ],
            check=True,
            stdout=stream,
        )
    data.unlink()


def collect(args, root):
    bench.environment(root)
    bench.fixture(args.size, root, root / "cache")
    run = bench.launcher(root)
    rows = {}
    print(
        "|case|bytes|Git ms|fori ms|Git/fori|fori one CPU ms|fori CPU/wall|\n|---|---:|---:|---:|---:|---:|---:|"
    )
    for name, flags in workloads(root):
        commands = {
            key: [binary, "diff", *flags]
            for key, binary in [("git", bench.A), ("fori", args.b)]
        }
        a, b = [sp.check_output(cmd) for cmd in commands.values()]
        if a != b:
            raise RuntimeError(
                f"{name}: output differs, Git {len(a)} vs fori {len(b)} bytes"
            )
        if (
            name.startswith("rename-")
            and name not in ("rename-off", "rename-patch")
            and not a.startswith(b"R")
        ):
            raise RuntimeError("fixture failed to select renames")
        # The timing launcher uses posix_spawn, not PATH lookup. Inherit
        # affinity so neither the timer nor the samples include a wrapper.
        cpus = os.sched_getaffinity(0) if hasattr(os, "sched_getaffinity") else None
        if cpus:
            commands["single"] = commands["fori"]
        samples = {k: [] for k in commands}
        for i in range(1 if bench.TINY else 12):
            for key in list(commands) if i % 2 == 0 else reversed(commands):
                if key == "single":
                    os.sched_setaffinity(0, {min(cpus)})
                try:
                    samples[key].append(
                        bench.measure(run, commands[key], Path(os.devnull), 1, False)
                    )
                finally:
                    if key == "single":
                        os.sched_setaffinity(0, cpus)
        medians = {
            key: statistics.median(x["wall_ns"] for x in values)
            for key, values in samples.items()
        }
        g, f = medians["git"], medians["fori"]
        single = medians.get("single", 0)
        busy = statistics.median(
            x["cpu_s"] * 1e9 / x["wall_ns"] for x in samples["fori"]
        )
        print(
            f"|{name}|{len(a)}|{g/1e6:.3f}|{f/1e6:.3f}|{g/f:.3f}|{single/1e6:.3f}|{busy:.2f}|",
            flush=True,
        )
        rows[name] = dict(bytes=len(a), flags=flags, samples=samples)
        (args.out / "diff.json").write_text(json.dumps(rows, indent=2) + "\n")
        if not bench.TINY:
            profile(commands["fori"], args.out / name, f)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--a", type=Path, required=True)
    parser.add_argument("--b", type=Path, required=True)
    parser.add_argument("--size", choices=("small", "go", "linux"), default="small")
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    bench.A = args.a.resolve()
    args.b = args.b.resolve()
    args.out = args.out.resolve()
    args.out.mkdir(parents=True, exist_ok=True)
    cwd = Path.cwd()
    with tempfile.TemporaryDirectory() as tmp:
        try:
            collect(args, Path(tmp).resolve())
        finally:
            os.chdir(cwd)


if __name__ == "__main__":
    main()
