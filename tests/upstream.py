#!/usr/bin/env python3
"""Run Git's own t/*.sh suite with ori installed as `git` and keep a scoreboard.

The suite comes from a pinned Git checkout (default .build/git, built with
`make`). Only test-tool and the shell library come from that build; every
`git` invocation must reach ori. Any `git-*` program found on PATH is shadowed
by an audit shim, so a script that would fall back to C Git fails and is
reported instead of silently passing.

The baseline (compat/upstream-baseline.tsv) records which tests pass. A run
fails if any baseline test stops passing. --update-baseline rewrites it.
"""

from __future__ import annotations

import argparse
import concurrent.futures
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TAP = re.compile(r"^(ok|not ok) (\d+)\b(.*)$")


def parse_ranges(text: str) -> set[int]:
    result: set[int] = set()
    for part in filter(None, text.split(",")):
        lo, _, hi = part.partition("-")
        result.update(range(int(lo), int(hi or lo) + 1))
    return result


def format_ranges(numbers: set[int]) -> str:
    out, ordered, i = [], sorted(numbers), 0
    while i < len(ordered):
        j = i
        while j + 1 < len(ordered) and ordered[j + 1] == ordered[j] + 1:
            j += 1
        out.append(str(ordered[i]) if i == j else f"{ordered[i]}-{ordered[j]}")
        i = j + 1
    return ",".join(out)


def read_baseline(path: Path) -> dict[str, set[int]]:
    if not path.exists():
        return {}
    baseline = {}
    for line in path.read_text().splitlines()[1:]:
        script, _passed, _total, ranges = (line.split("\t") + [""] * 4)[:4]
        baseline[script] = parse_ranges(ranges)
    return baseline


def write_baseline(path: Path, results: dict[str, tuple[set[int], int]]) -> None:
    lines = ["script\tpassed\ttotal\tpassing_tests"]
    for script in sorted(results):
        passed, total = results[script]
        if passed:
            lines.append(f"{script}\t{len(passed)}\t{total}\t{format_ranges(passed)}")
    path.write_text("\n".join(lines) + "\n")


def prepare_bin(work: Path, ori: Path) -> tuple[Path, Path, Path]:
    bin_dir, audit_dir = work / "bin", work / "audit"
    audit_log = work / "audit.log"
    for d in (bin_dir, audit_dir):
        shutil.rmtree(d, ignore_errors=True)
        d.mkdir(parents=True)
    (bin_dir / "git").symlink_to(ori)
    shadowed = set()
    for entry in os.environ.get("PATH", "").split(os.pathsep):
        if os.path.isdir(entry):
            shadowed.update(n for n in os.listdir(entry) if n.startswith("git-"))
    for name in shadowed:
        shim = audit_dir / name
        shim.write_text(f'#!/bin/sh\necho "{name} $*" >> "{audit_log}"\nexit 127\n')
        shim.chmod(0o755)
    audit_log.unlink(missing_ok=True)
    return bin_dir, audit_dir, audit_log


def run_script(script: Path, env: dict[str, str], trash: Path, timeout: int):
    root = trash / script.stem
    shutil.rmtree(root, ignore_errors=True)
    try:
        proc = subprocess.run(
            ["sh", script.name, f"--root={root}"],
            cwd=script.parent,
            env=env,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            timeout=timeout,
        )
        out = proc.stdout.decode(errors="replace")
    except subprocess.TimeoutExpired as exc:
        out = (exc.stdout or b"").decode(errors="replace")
    shutil.rmtree(root, ignore_errors=True)
    passed, total = set(), 0
    for line in out.splitlines():
        m = TAP.match(line)
        if not m:
            continue
        number, rest = int(m.group(2)), m.group(3)
        total = max(total, number)
        if m.group(1) == "ok" and "# skip" not in rest and "# TODO" not in rest:
            passed.add(number)
    return script.name, passed, total


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--ori", type=Path, default=ROOT / "target/debug/ori")
    ap.add_argument("--git-src", type=Path, default=ROOT / ".build/git")
    ap.add_argument("--baseline", type=Path, default=ROOT / "compat/upstream-baseline.tsv")
    ap.add_argument("--jobs", type=int, default=os.cpu_count() or 4)
    ap.add_argument("--timeout", type=int, default=300)
    ap.add_argument("--update-baseline", action="store_true")
    ap.add_argument("patterns", nargs="*", default=["t[0-9]*.sh"])
    args = ap.parse_args()

    tdir = args.git_src.resolve() / "t"
    if not (args.git_src / "t/helper/test-tool").exists():
        sys.exit(f"build Git first: make -C {args.git_src}")
    work = ROOT / "target/upstream"
    bin_dir, audit_dir, audit_log = prepare_bin(work, args.ori.resolve())
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env.update(
        GIT_TEST_INSTALLED=str(bin_dir),
        PATH=os.pathsep.join([str(bin_dir), str(audit_dir), env.get("PATH", "")]),
    )
    scripts = sorted({p for pat in args.patterns for p in tdir.glob(pat)})
    results: dict[str, tuple[set[int], int]] = {}
    with concurrent.futures.ThreadPoolExecutor(args.jobs) as pool:
        futures = [pool.submit(run_script, s, env, work / "trash", args.timeout) for s in scripts]
        for fut in concurrent.futures.as_completed(futures):
            name, passed, total = fut.result()
            results[name] = (passed, total)

    baseline = read_baseline(args.baseline)
    regressions = {
        name: want - results[name][0]
        for name, want in baseline.items()
        if name in results and want - results[name][0]
    }
    audit = audit_log.read_text() if audit_log.exists() else ""
    passed = sum(len(p) for p, _ in results.values())
    total = sum(t for _, t in results.values())
    before = sum(len(baseline.get(n, set())) for n in results)
    print(f"{len(scripts)} scripts: {passed}/{total} tests pass (baseline {before})")
    for name, lost in sorted(regressions.items()):
        print(f"REGRESSION {name}: {format_ranges(lost)}")
    if audit:
        print("AUDIT: C Git programs were invoked:\n" + audit)
    if args.update_baseline and not audit and not regressions:
        merged = {n: (b, len(b)) for n, b in baseline.items()}
        merged.update(results)
        write_baseline(args.baseline, merged)
    return 1 if regressions or audit else 0


if __name__ == "__main__":
    sys.exit(main())
