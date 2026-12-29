"""Diagnose initial checkout on the pinned Go packs. Not a speed gate."""

import argparse
import json
import os
from pathlib import Path
import random
import resource
import shutil
from statistics import median
import subprocess as sp
import tempfile
import time

import bench
import count


def layouts(repo, entries):
    # Hold blob order and mode fixed. Adjacent worker slices compete in one
    # directory for flat; fanout puts every 64 leaves under a separate parent.
    empty = sp.check_output(
        [bench.A, "hash-object", "-w", "--stdin"], input=b""
    ).strip()
    for layout in ("flat", "fanout", "empty"):
        index = repo.parent / "layout-index"
        index.unlink(missing_ok=True)
        data = bytearray()
        for i, (mode, oid) in enumerate(entries):
            parent = "src" if layout == "flat" else f"src/{i // 64:05}"
            blob = empty if layout == "empty" else oid
            data.extend(mode + b" " + blob + f"\t{parent}/{i:07}\n".encode())
        env = dict(os.environ, GIT_INDEX_FILE=str(index))
        sp.run(
            [bench.A, "update-index", "--index-info"], input=data, check=True, env=env
        )
        tree = sp.check_output([bench.A, "write-tree"], env=env).strip()
        yield layout, bench.git("commit-tree", tree, "-m", layout).strip().decode()


def execute(cmd, data):
    before = resource.getrusage(resource.RUSAGE_CHILDREN)
    start = time.perf_counter_ns()
    result = sp.run(cmd, input=data, stdout=sp.DEVNULL, stderr=sp.PIPE)
    elapsed = time.perf_counter_ns() - start
    after = resource.getrusage(resource.RUSAGE_CHILDREN)
    if result.returncode:
        raise RuntimeError((cmd, result.returncode, result.stderr[-1000:]))
    return dict(
        ms=elapsed / 1e6,
        user=1000 * (after.ru_utime - before.ru_utime),
        system=1000 * (after.ru_stime - before.ru_stime),
        voluntary=after.ru_nvcsw - before.ru_nvcsw,
        involuntary=after.ru_nivcsw - before.ru_nivcsw,
    )


def profile(args, repo, name, rev, blobs, log):
    target = repo.parent / "linked"
    clone = name == "clone-local"
    reading = name == "read-blobs"
    if reading:
        command = ["cat-file", "--batch"]
    elif clone:
        command = ["clone", str(repo), str(target)]
    else:
        command = ["worktree", "add", "--detach", str(target), rev]
    data = blobs if reading else b""
    expected = bench.git("rev-parse", rev + "^{tree}").strip()

    def cleanup(check):
        if reading:
            return
        if check:
            if bench.git("-C", target, "write-tree").strip() != expected:
                raise ValueError(f"{name}: wrong index tree")
            if bench.git("-C", target, "status", "--porcelain"):
                raise ValueError(f"{name}: dirty checkout")
        if clone:
            shutil.rmtree(target)
        else:
            bench.git("worktree", "remove", "--force", target)

    pairs = {}
    for workers in ["default"] if reading else args.workers:
        opts = [] if workers == "default" else ["-c", "checkout.workers=" + workers]
        pairs[workers] = {
            key: [binary, *opts, *command]
            for key, binary in [("git", args.a), ("fori", args.b)]
        }
    samples = {w: {"git": [], "fori": []} for w in pairs}
    rng = random.Random(3249)
    for i in range(args.rounds + 1):
        order = list(pairs)
        rng.shuffle(order)
        for w in order:
            for side in ["git", "fori"] if i % 2 else ["fori", "git"]:
                result = execute(pairs[w][side], data)
                cleanup(i == 0 or i == args.rounds)
                if i:
                    samples[w][side].append(result)
                    print(
                        json.dumps(
                            dict(case=name, workers=w, side=side, pair=i, **result)
                        ),
                        file=log,
                        flush=True,
                    )
    for w, arms in samples.items():

        def mid(side, key):
            return median(r[key] for r in arms[side])

        ratios = [a["ms"] / b["ms"] for a, b in zip(arms["git"], arms["fori"])]
        print(
            f'|{name}|{w}|{mid("git", "ms"):.2f}|{mid("fori", "ms"):.2f}|{median(ratios):.3f}|'
            f'{mid("git", "user"):.1f}/{mid("fori", "user"):.1f}|'
            f'{mid("git", "system"):.1f}/{mid("fori", "system"):.1f}|'
            f'{mid("git", "voluntary"):.0f}/{mid("fori", "voluntary"):.0f}|',
            flush=True,
        )
    if args.probes and not reading:
        for w, arms in pairs.items():
            if w not in ("default", "1", "0"):
                continue
            for side, cmd in arms.items():
                path = args.out / f"{name}-{w}-{side}.strace"
                execute(["strace", "-f", "-c", "-o", path, *cmd], data)
                cleanup(True)
        if name == "worktree-add":
            total = count.static_allocations(
                pairs["default"]["fori"], Path(os.devnull), lambda: None, repo.parent
            )
            cleanup(True)
            print(json.dumps(dict(case=name, allocations=total)), file=log, flush=True)
            print(
                f"fori default whole-operation allocation calls: {total}",
                file=os.sys.stderr,
            )


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--a", type=Path, required=True)
    parser.add_argument("--b", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--size", choices=["go", "go-200"], default="go")
    parser.add_argument("--rounds", type=int, default=7)
    parser.add_argument("--workers", nargs="+", default=["default", "1", "2", "4", "0"])
    parser.add_argument("--probes", action="store_true")
    args = parser.parse_args()
    if args.rounds < 1 or "default" not in args.workers:
        parser.error("need positive rounds and default workers")
    args.a, args.b, args.out = args.a.resolve(), args.b.resolve(), args.out.resolve()
    args.out.mkdir(parents=True, exist_ok=True)
    bench.A = args.a
    cache = Path.home() / ".cache/fori-packs"
    with tempfile.TemporaryDirectory() as tmp, (args.out / "checkout.jsonl").open(
        "w"
    ) as log:
        root = Path(tmp).resolve()
        bench.environment(root)
        repo = bench.fixture(args.size, root, cache)
        entries = []
        for line in bench.git("ls-tree", "-rz", "HEAD").split(b"\0"):
            if line:
                mode, kind, oid = line.split(b"\t", 1)[0].split()
                if kind != b"blob":
                    raise ValueError("expected file-only fixture")
                entries.append((mode, oid))
        blobs = b"".join(oid + b"\n" for _, oid in entries)
        print(
            f"### {args.size}: {len(entries)} files, {args.rounds} pairs after warmup, {os.cpu_count()} CPUs"
        )
        print(
            "CPU ms and voluntary switches are Git/fori. Read-blobs streams all objects to /dev/null; "
            "empty uses the fanout paths with one empty blob. Tracing is separate from timings.\n"
        )
        print(
            "|operation|workers|Git ms|fori ms|ratio|user|system|voluntary|\n|---|---|---:|---:|---:|---:|---:|---:|"
        )
        profile(args, repo, "read-blobs", "HEAD", blobs, log)
        if args.size == "go":
            profile(args, repo, "worktree-add", "HEAD", blobs, log)
            for layout, rev in layouts(repo, entries):
                profile(args, repo, layout, rev, blobs, log)
        else:
            profile(args, repo, "clone-local", "HEAD", blobs, log)
        os.chdir(args.out)


if __name__ == "__main__":
    main()
