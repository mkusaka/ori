"""Compare fresh processes on one immutable, small fixture, including loader controls."""

import argparse
import json
import os
from pathlib import Path
import statistics
import subprocess as sp
import tempfile

import bench
import cases
import count
import file_trace

COMMANDS = {
    "version": "--version",
    "discover": "rev-parse --git-dir",
    "head": "rev-parse HEAD",
    "log-1": "log -1",
    "show": "show",
    "merge-base": "merge-base HEAD HEAD~24",
    "for-each-ref": "for-each-ref",
    "config-get": "config --get core.bare",
    "status-clean": "status --porcelain=v2 -z",
}


def probe(cmd, prefix, root):
    # Loader diagnostics, allocations, instructions and file probes must not
    # perturb each other or the timed process. Never dump the environment.
    data = Path(os.devnull)

    def reset():
        pass

    if bench.LINUX:
        cache = prefix.with_suffix(".cg")
        row = count.linux(cmd, data, reset, root, cachegrind=cache)
        with prefix.with_suffix(".functions").open("wb") as out:
            sp.run(
                ["cg_annotate", "--auto=no", "--threshold=0", cache],
                stdout=out,
                check=True,
            )
        trace = prefix.with_suffix(".strace")
        count.invoke(
            ["strace", "-f", "-ttt", "-T", "-yy", "-o", trace, *cmd], data, reset
        ).check_returncode()
        with trace.open(errors="replace") as lines:
            row["files"] = file_trace.files(lines, Path.cwd())
        env = {"LD_DEBUG": "statistics"}
    else:
        row = count.darwin(
            cmd, data, reset, root, startup_names=prefix.with_suffix(".env-names")
        )
        env = {"DYLD_PRINT_STATISTICS": "1", "DYLD_PRINT_LIBRARIES": "1"}
    info = count.invoke(cmd, data, reset, **env)
    info.check_returncode()
    prefix.with_suffix(".loader").write_bytes(info.stderr)
    return row


def summarize(row):
    calls = row["syscalls"]
    stats = sum(
        v
        for k, v in calls.items()
        if k in ("stat", "lstat", "fstat", "fstatat", "newfstatat", "statx")
    )
    total = calls["unix"] + calls["mach"] if "unix" in calls else sum(calls.values())
    return [
        row["instructions"],
        row["allocations"],
        total,
        stats,
        row["bytes_read"],
        row.get("getenv"),
        row.get("config_opens"),
        round(row["wall_ns"] / 1000, 1),
    ]


def collect(args, root):
    bench.environment(root)
    repo = bench.fixture("small", root)
    os.chdir(repo)
    cases.history(bench.git, bench.TINY)
    bench.git("update-index", "--refresh")
    exe = bench.launcher(root)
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
    print(
        "|command|binary|Ir|allocs|calls|stats|read B|getenv|config opens|median µs|\n|---|---|---:|---:|---:|---:|---:|---:|---:|---:|"
    )
    rows = {}
    for name in args.ops:
        commands = {
            s: [b, *COMMANDS[name].split()]
            for s, b in [("git", bench.A), ("fori", args.b)]
        }
        outputs = [
            sp.run(cmd, capture_output=True, check=True) for cmd in commands.values()
        ]
        if (outputs[0].stdout, outputs[0].stderr) != (
            outputs[1].stdout,
            outputs[1].stderr,
        ):
            raise RuntimeError(f"{name}: output differs")
        arms = {
            side: probe(cmd, args.out / f"{name}-{side}", root)
            for side, cmd in commands.items()
        }
        if bench.LINUX:
            file_trace.report(
                args.out / f"{name}.tsv", [arm["files"] for arm in arms.values()]
            )
        for i in range(1 if bench.TINY else 20):
            for side in ("git", "fori") if i % 2 == 0 else ("fori", "git"):
                elapsed = bench.measure(
                    exe, commands[side], Path(os.devnull), 1, False
                )["wall_ns"]
                arms[side].setdefault("samples_ns", []).append(elapsed)
        for side, row in arms.items():
            row["wall_ns"] = statistics.median(row["samples_ns"])
            print(
                "|"
                + "|".join(
                    str(v) if v is not None else "—"
                    for v in [name, side, *summarize(row)]
                )
                + "|",
                flush=True,
            )
        rows[name] = arms
        (args.out / "startup.json").write_text(json.dumps(rows, indent=2) + "\n")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--a", type=Path, required=True)
    parser.add_argument("--b", type=Path, required=True)
    parser.add_argument("--ops", nargs="+", choices=COMMANDS, default=list(COMMANDS))
    parser.add_argument("--out", type=Path, default=Path("startup"))
    args = parser.parse_args()
    bench.A = args.a.resolve()
    args.b = args.b.resolve()
    args.out = args.out.resolve()
    args.out.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as tmp:
        collect(args, Path(tmp).resolve())


if __name__ == "__main__":
    main()
