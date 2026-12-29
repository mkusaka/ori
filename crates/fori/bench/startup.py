"""Compare fresh processes on one immutable fixture, including loader controls."""

import argparse
import json
import os
from pathlib import Path
import re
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
    "log-20": "log -20",
    "show": "show",
    "merge-base": "merge-base HEAD HEAD~24",
    "for-each-ref": "for-each-ref",
    "config-get": "config --get core.bare",
    "status-clean": "status --porcelain=v2 -z",
    "symbolic-ref": "symbolic-ref HEAD",
    "show-ref": "show-ref",
    "branch": "branch",
    "tag": "tag",
}
DEFAULT_OPS = list(COMMANDS)
COMMANDS.update({label: argv for _, label, argv, _, _ in bench.OPS if label in ('rev-list-count', 'log', 'log-path')})


def config_opens(lines):
    # Count attempts like the Darwin wrappers. Include failed opens; they
    # still cost a syscall but have no descriptor in the per-file table.
    opened = re.compile(
        r"\bopen(?:at2?)?\([^\"]*\"(?:[^\"]*/)?(?:config(?:\.worktree)?|\.gitconfig)\""
    )
    return sum(bool(opened.search(line)) for line in lines)


def probe(cmd, prefix, root, counts_only):
    # Loader diagnostics, allocations, instructions and file probes must not
    # perturb each other or the timed process. Never dump the environment.
    data = Path(os.devnull)

    def reset():
        pass

    if bench.LINUX:
        cache = prefix.with_suffix(".cg")
        row = count.linux(
            cmd, data, reset, root, cachegrind=cache, static=count.static_image(cmd[0])
        )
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
            lines.seek(0)
            row["config_opens"] = config_opens(lines)
        env = {"LD_DEBUG": "statistics"}
    else:
        row = count.darwin(
            cmd,
            data,
            reset,
            root,
            startup_names=prefix.with_suffix(".env-names"),
            calls_only=counts_only,
        )
        if counts_only:
            return row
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
        round(row["wall_ns"] / 1000, 1) if "wall_ns" in row else None,
    ]


def collect(args, root):
    bench.environment(root)
    repo = bench.fixture(args.size, root, root / "cache")
    os.chdir(repo)
    cases.history(bench.git, bench.TINY)
    bench.git("update-index", "--refresh")
    if not args.counts_only:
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
    if args.floor:
        import floor

        return floor.measure(args, root, exe, COMMANDS, probe, summarize)
    print(
        "|command|binary|Ir|allocs|calls|stats|read B|getenv|config opens|median µs|\n|---|---|---:|---:|---:|---:|---:|---:|---:|---:|"
    )
    rows = {}
    for name in args.ops:
        commands = {
            s: [b, *COMMANDS[name].split()]
            for s, b in [("git", bench.A), ("fori", args.b)]
        }
        if not args.counts_only:
            outputs = [
                sp.run(cmd, capture_output=True, check=True)
                for cmd in commands.values()
            ]
            if (outputs[0].stdout, outputs[0].stderr) != (
                outputs[1].stdout,
                outputs[1].stderr,
            ):
                raise RuntimeError(f"{name}: output differs")
        arms = {
            side: probe(cmd, args.out / f"{name}-{side}", root, args.counts_only)
            for side, cmd in commands.items()
        }
        if bench.LINUX:
            file_trace.report(
                args.out / f"{name}.tsv", [arm["files"] for arm in arms.values()]
            )
        for i in range(0 if args.counts_only else 1 if bench.TINY else 20):
            for side in ("git", "fori") if i % 2 == 0 else ("fori", "git"):
                elapsed = bench.measure(
                    exe, commands[side], Path(os.devnull), 1, False
                )["wall_ns"]
                arms[side].setdefault("samples_ns", []).append(elapsed)
        for side, row in arms.items():
            if not args.counts_only:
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
    parser.add_argument("--ops", nargs="+", choices=COMMANDS, default=DEFAULT_OPS)
    parser.add_argument("--out", type=Path, default=Path("startup"))
    parser.add_argument("--size", choices=("small", "go", "linux"), default="small")
    parser.add_argument(
        "--counts-only",
        action="store_true",
        help="skip timing and output checks; on Darwin use only the syscall probe",
    )
    parser.add_argument(
        "--floor",
        action="store_true",
        help="add empty C/Rust programs and report page faults",
    )
    parser.add_argument(
        "--static",
        type=Path,
        help="alternate static GNU executable for the floor experiment",
    )
    parser.add_argument(
        "--variant",
        type=Path,
        help="alternate binary with matching linkage for the floor experiment",
    )
    args = parser.parse_args()
    if args.variant:
        if not args.floor or args.static:
            parser.error(
                "--variant requires --floor and cannot be combined with --static"
            )
        args.variant = args.variant.resolve()
    if args.floor and args.counts_only:
        parser.error("--floor requires timing")
    if args.static:
        if not bench.LINUX or not args.floor:
            parser.error("--static requires Linux and --floor")
        args.static = args.static.resolve()
    bench.A = args.a.resolve()
    args.b = args.b.resolve()
    args.out = args.out.resolve()
    args.out.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as tmp:
        collect(args, Path(tmp).resolve())


if __name__ == "__main__":
    main()
