"""Record only selected commands; filter out setup and fixture resets in reports."""

import argparse, os, subprocess as sp, sys, tempfile
from pathlib import Path
import bench


def collect(args):
    bench.A = args.a
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        bench.environment(root)
        repo = bench.fixture("middle", root)
        for _, name, _, data, command, save in bench.workloads(repo, root, args.ops):
            restore = save("base")
            # Aim for hundreds of samples even on sub-millisecond commands.
            starts = {"head": 400, "staged": 40, "add-single": 20, "batch": 20}.get(
                name, 5
            )
            for _ in range(1 if bench.TINY else starts):
                restore()
                with data.open("rb") as f:
                    result = sp.run(
                        command(args.b), stdin=f, stdout=sp.DEVNULL, stderr=sp.PIPE
                    )
                    if result.returncode:
                        reason = result.stderr.decode(errors="replace")[:240]
                        if "not supported by fori yet" not in reason:
                            result.check_returncode()
                        print(name, reason, file=sys.stderr)
                        (args.out / (name + ".unsupported")).write_text(reason)
                        break
            restore()
        os.chdir(args.out)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--a", type=Path, required=True)
    parser.add_argument("--b", type=Path, required=True)
    parser.add_argument("--ops", nargs="+", choices=bench.LABELS, default=bench.LABELS)
    parser.add_argument("--out", type=Path, default=Path("profiles"))
    parser.add_argument("--collect", action="store_true")
    args = parser.parse_args()
    args.a = args.a.resolve()
    args.b = args.b.resolve()
    args.out = args.out.resolve()
    args.out.mkdir(exist_ok=True)
    if args.collect:
        collect(args)
        return
    for name in args.ops:
        data = args.out / (name + ".data")
        (args.out / (name + ".unsupported")).unlink(missing_ok=True)
        sp.run(
            [
                "perf",
                "record",
                "-g",
                "-e",
                "cpu-clock:u",
                "-F",
                "3999",
                "-o",
                data,
                "--",
                sys.executable,
                Path(__file__).resolve(),
                "--collect",
                "--out",
                args.out,
                "--a",
                args.a,
                "--b",
                args.b,
                "--ops",
                name,
            ],
            check=True,
        )
        unsupported = args.out / (name + ".unsupported")
        if unsupported.exists():
            print(f"### {name} — {unsupported.read_text()}")
            continue
        result = sp.check_output(
            [
                "perf",
                "report",
                "--stdio",
                "--no-children",
                "--call-graph",
                "none",
                "--comms",
                args.b.name,
                # The default denominator includes the filtered-out setup tools.
                "--percentage",
                "relative",
                "--sort",
                "symbol",
                "-i",
                data,
            ],
            text=True,
        )
        (args.out / (name + ".txt")).write_text(result)
        print(f"### {name} — share of {args.b.name} user CPU samples\n```text")
        print("\n".join(result.splitlines()[:35]))
        print("```")


if __name__ == "__main__":
    main()
