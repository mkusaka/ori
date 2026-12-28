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
        tracked = bench.tracked_paths()
        for _, name, argv, change, _ in bench.OPS:
            if name not in args.ops:
                continue
            os.chdir(repo)
            bench.git("reset", "--hard", "-q", "HEAD")
            bench.git("clean", "-qfdx")
            data = bench.prepare(change, root, tracked)
            restore = bench.snapshot(root, "base")
            # Aim for hundreds of samples even on sub-millisecond commands.
            starts = {"head": 400, "staged": 40, "add-single": 20, "batch": 20}.get(
                name, 5
            )
            for _ in range(1 if bench.TINY else starts):
                restore()
                with data.open("rb") as f:
                    sp.run(
                        [args.b, *argv.split()], stdin=f, stdout=sp.DEVNULL, check=True
                    )
            restore()
        os.chdir(args.out)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--a", type=Path, required=True)
    parser.add_argument("--b", type=Path, required=True)
    parser.add_argument(
        "--ops", nargs="+", choices=[x[1] for x in bench.OPS], required=True
    )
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
