"""Trace upkeep phases on the paired benchmark fixture, outside timed pairs."""

import argparse
from collections import Counter
import json
import os
from pathlib import Path
import re
from statistics import median
import subprocess as sp
import sys
from tempfile import TemporaryDirectory

import bench

sys.path.insert(0, str(bench.HERE.parent / "tests/compat"))
from upkeep_bench import snapshot


def read_trace(path):
    phases = Counter()
    stack = []
    total = None
    for line in path.read_text().splitlines():
        event = json.loads(line)
        if event["event"] == "exit":
            total = event["t_abs"]
        if event.get("category") != "fori-repack":
            continue
        label = event["label"]
        if event["event"] == "region_enter":
            stack.append(label)
        elif event["event"] == "region_leave":
            if not stack or stack.pop() != label:
                raise ValueError("unbalanced repack trace")
            # Exclusive durations also work if a phase later gains subregions.
            elapsed = event["t_rel"]
            phases[label] += elapsed
            if stack:
                phases[stack[-1]] -= elapsed
    required = {
        "source-check",
        "roots",
        "walk",
        "select",
        "copy",
        "index-install",
        "replacement-check",
        "retire",
    }
    if stack or not required.issubset(phases) or total is None:
        raise ValueError(
            f"incomplete trace: {stack}, {required.difference(phases)}, {total}"
        )
    phases["outside"] = total - sum(phases.values())
    phases["total"] = total
    return dict(phases)


def verify(ids):
    # Check the installed index as well as a completely independent strict
    # read of the pack. Keep the kernel pack out of the Python heap.
    (pack,) = Path(".git/objects/pack").glob("*.pack")
    listing = bench.git("verify-pack", "-v", pack.with_suffix(".idx"))
    rows = [
        line.split()
        for line in listing.splitlines()
        if re.match(rb"[0-9a-f]{40} ", line)
    ]
    depth = max(int(row[5]) if len(row) == 7 else 0 for row in rows)
    if depth > 50 or len(rows) != len(ids) or {row[0] for row in rows} != ids:
        raise ValueError("wrong object set or depth")
    with TemporaryDirectory() as bare, pack.open("rb") as source:
        bench.git("init", "--bare", "-q", bare)
        sp.run(
            [bench.A, "-C", bare, "index-pack", "--strict", "--stdin"],
            stdin=source,
            stdout=sp.DEVNULL,
            check=True,
        )
        bench.git(
            "-C",
            bare,
            "update-ref",
            "refs/heads/main",
            bench.git("rev-parse", "HEAD").strip(),
        )
        bench.git("-C", bare, "fsck", "--full", "--strict", "--no-dangling")
    return dict(objects=len(rows), depth=depth, pack_bytes=pack.stat().st_size)


def sync_sample(tool, cmd, path):
    # strace perturbs the schedule; never subtract this sample from Trace2.
    sp.run(
        [
            "strace",
            "-qq",
            "-f",
            "-T",
            "-e",
            "trace=fsync,fdatasync,syncfs",
            "-o",
            path,
            tool,
            *cmd,
        ],
        check=True,
    )
    durations = re.findall(
        r"(?:fsync|fdatasync|syncfs).*? = 0 <([0-9.]+)>", path.read_text()
    )
    return dict(calls=len(durations), seconds=sum(map(float, durations)))


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--upstream", type=Path, required=True)
    parser.add_argument("--fori", type=Path, required=True)
    parser.add_argument("--size", choices=("go", "linux"), required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument(
        "--check",
        action="store_true",
        help="one trace smoke test, no timing report or strace",
    )
    args = parser.parse_args()
    bench.A = args.upstream.resolve()
    tool = args.fori.resolve()
    out = args.out.resolve()
    out.mkdir(exist_ok=True)
    start = Path.cwd()
    with TemporaryDirectory() as temp:
        root = Path(temp).resolve()
        bench.environment(root)
        reset = snapshot(root, args.size)
        ids = set(
            bench.git(
                "rev-list", "--objects", "--no-object-names", "--all"
            ).splitlines()
        )
        commands = {"repack": ["repack", "-adqn"], "gc": ["gc", "--no-detach", "-q"]}
        if args.size == "go":
            commands["bitmap"] = ["repack", "-adqbn"]
        results = {}
        for name, cmd in commands.items():
            samples = []
            for i in range(1 if args.check else 3):
                reset()
                trace = out / f"{name}-{i}.jsonl"
                trace.unlink(missing_ok=True)
                env = dict(
                    os.environ,
                    GIT_TRACE2_EVENT=str(trace),
                    GIT_TRACE2_EVENT_NESTING="20",
                )
                sp.run([tool, *cmd], check=True, env=env)
                phases = read_trace(trace)
                if name == "bitmap" and not {"bitmap-build", "bitmap-encode"}.issubset(
                    phases
                ):
                    raise ValueError("missing bitmap phases")
                samples.append(dict(phases=phases, **verify(ids)))
            if args.check:
                print(name, "verified", len(ids), sorted(phases))
                continue
            sync = {}
            for side, binary in [("git", bench.A), ("fori", tool)]:
                reset()
                sync[side] = sync_sample(binary, cmd, out / f"{name}-{side}.strace")
                sync[side].update(verify(ids))
            results[name] = dict(samples=samples, sync=sync)
            (out / "summary.json").write_text(json.dumps(results, indent=2))
            print(f"### {args.size} {name}\n\nPhase | Trace2 median ms\n---|---:")
            for phase in phases:
                print(
                    f"{phase} | {1000 * median(row['phases'][phase] for row in samples):.3f}"
                )
            print("\nSeparate strace sample (not included in Trace2 times):")
            for side, row in sync.items():
                print(
                    f"- {side}: {row['calls']} sync calls, {1000 * row['seconds']:.3f} ms combined"
                )
        os.chdir(start)


if __name__ == "__main__":
    main()
