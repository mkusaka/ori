#!/usr/bin/env python3
"""Run Git's own t/*.sh suite with ori installed as `git` and keep a scoreboard.

The suite comes from a pinned Git checkout (default .build/git, built with
`make`). Only test-tool and the shell library come from that build; every
`git` invocation must reach ori. Any `git-*` program found on PATH is shadowed
by an audit shim that fails the call and logs it; a script that reached one
gets no passes counted, so a blocked fallback can never earn ori a pass.

The baseline (compat/upstream-baseline.tsv) records which tests pass. A run
fails if any baseline test stops passing. --update-baseline rewrites it.
"""

from __future__ import annotations

import argparse
import concurrent.futures
import os
import re
import shutil
import fcntl
import signal
import time
import tempfile
import hashlib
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
    # Git installs these server programs next to `git`; remote-side commands
    # (e.g. a test's fake ssh) run them by name.
    for name in ("git-upload-pack", "git-receive-pack", "git-upload-archive", "git-shell"):
        (bin_dir / name).symlink_to(ori)
    shadowed = set()
    for entry in os.environ.get("PATH", "").split(os.pathsep):
        if os.path.isdir(entry):
            shadowed.update(n for n in os.listdir(entry) if n.startswith("git-"))
    shadowed -= {p.name for p in bin_dir.iterdir()}
    for name in shadowed:
        shim = audit_dir / name
        shim.write_text(f'#!/bin/sh\necho "{name} $PWD $*" >> "{audit_log}"\nexit 127\n')
        shim.chmod(0o755)
    audit_log.unlink(missing_ok=True)
    return bin_dir, audit_dir, audit_log


SLOTS = Path(tempfile.gettempdir()) / "ori-upstream-slots"


def acquire_slot():
    """Machine-wide limit shared by every checkout's runner: one slot per CPU.

    Several worktrees run the suite at once; without a shared limit they
    oversubscribe the machine, tests time out, and fork fails with EAGAIN."""
    SLOTS.mkdir(exist_ok=True)
    while True:
        for i in range(os.cpu_count() or 4):
            handle = open(SLOTS / f"slot-{i}", "w")
            try:
                fcntl.flock(handle, fcntl.LOCK_EX | fcntl.LOCK_NB)
                return handle
            except BlockingIOError:
                handle.close()
        time.sleep(0.5)


def spawn(argv, **kwargs):
    for attempt in range(30):
        try:
            return subprocess.Popen(argv, **kwargs)
        except BlockingIOError:
            time.sleep(min(2.0, 0.1 * 2**attempt))
    return subprocess.Popen(argv, **kwargs)


def run_script(script: Path, env: dict[str, str], trash: Path, timeout: int, verbose: bool):
    slot = acquire_slot()
    try:
        return run_script_in_slot(script, env, trash, timeout, verbose)
    finally:
        slot.close()


def run_script_in_slot(script: Path, env: dict[str, str], trash: Path, timeout: int, verbose: bool):
    root = trash / script.stem
    shutil.rmtree(root, ignore_errors=True)
    proc = spawn(
        ["sh", script.name, f"--root={root}", *(["-v"] if verbose else [])],
        cwd=script.parent,
        env=env,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        start_new_session=True,
    )
    try:
        raw_out, raw_err = proc.communicate(timeout=timeout)
        suffix = ""
    except subprocess.TimeoutExpired:
        # Kill the whole session so the script's children do not linger.
        os.killpg(proc.pid, signal.SIGKILL)
        raw_out, raw_err = proc.communicate()
        suffix = f"\nTIMEOUT after {timeout}s\n"
    out = raw_out.decode(errors="replace")
    err = raw_err.decode(errors="replace") + suffix
    if verbose:
        print(out + err)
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
    ap.add_argument("--floor", type=Path, default=ROOT / "compat/upstream-floor.tsv")
    ap.add_argument("--update-baseline", action="store_true")
    ap.add_argument(
        "--accept-loss",
        action="append",
        default=[],
        metavar="SCRIPT:TESTS",
        help="drop a baseline pass that was false (e.g. a test_must_fail passing only "
        "because ori lacked the command); needs --reason, recorded in compat/upstream-losses.tsv",
    )
    ap.add_argument(
        "--accept-vacuous",
        action="store_true",
        help="with --update-baseline: also drop lost tests that pass with the null candidate "
        "(they never exercised ori); needs --reason, recorded like --accept-loss",
    )
    ap.add_argument("--reason", default="")
    ap.add_argument("--verbose", action="store_true", help="run with -v and print each script's output")
    ap.add_argument("patterns", nargs="*", default=["t[0-9]*.sh"])
    args = ap.parse_args()
    if args.update_baseline and os.environ.get("ORI_COORDINATOR") != "1":
        sys.exit(
            "--update-baseline is reserved for the coordinator (set ORI_COORDINATOR=1); "
            "report losses instead of editing the baseline"
        )

    tdir = args.git_src.resolve() / "t"
    if not (args.git_src / "t/helper/test-tool").exists():
        sys.exit(f"build Git first: make -C {args.git_src}")
    # Trash repositories live outside any checkout, so a discovery bug in ori
    # can never reach this repository.
    key = hashlib.sha256(str(ROOT).encode()).hexdigest()[:12]
    work = Path(tempfile.gettempdir()) / f"ori-upstream-{key}"
    bin_dir, audit_dir, audit_log = prepare_bin(work, args.ori.resolve())
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env.update(
        GIT_TEST_INSTALLED=str(bin_dir),
        PATH=os.pathsep.join([str(bin_dir), str(audit_dir), env.get("PATH", "")]),
    )
    scripts = sorted({p for pat in args.patterns for p in tdir.glob(pat)})
    results: dict[str, tuple[set[int], int]] = {}
    with concurrent.futures.ThreadPoolExecutor(args.jobs) as pool:
        futures = [pool.submit(run_script, s, env, work / "trash", args.timeout, args.verbose) for s in scripts]
        for fut in concurrent.futures.as_completed(futures):
            name, passed, total = fut.result()
            results[name] = (passed, total)

    audit = audit_log.read_text() if audit_log.exists() else ""
    tainted = set(re.findall(r"/trash/(t\d{4}[^/]*)/", audit))
    for name in tainted:
        results[name + ".sh"] = (set(), results.get(name + ".sh", (set(), 0))[1])
    baseline = read_baseline(args.baseline)
    accepted: dict[str, set[int]] = {}
    for item in args.accept_loss:
        script, _, tests = item.partition(":")
        accepted.setdefault(script, set()).update(parse_ranges(tests))
    if accepted and not args.reason:
        sys.exit("--accept-loss requires --reason")
    for script, tests in accepted.items():
        baseline[script] = baseline.get(script, set()) - tests
    floor = read_baseline(args.floor) if args.floor.exists() else {}

    def lost() -> dict[str, set[int]]:
        return {
            name: want - results[name][0]
            for name, want in baseline.items()
            if name in results and want - results[name][0]
        }

    # Tests can be flaky under full parallel load. Rerun scripts with losses
    # serially; a test counts as passing if any attempt passed.
    # Only losses outside the null floor can be flaky ori behavior worth a
    # retry; reruns use a smaller pool so they run under less load.
    for _ in range(2):
        retry = [n for n, t in lost().items() if t - floor.get(n, set())]
        with concurrent.futures.ThreadPoolExecutor(max(1, args.jobs // 4)) as pool:
            reruns = pool.map(
                lambda n: run_script(tdir / n, env, work / "trash", args.timeout, args.verbose),
                retry,
            )
            for name, passed_again, _ in reruns:
                results[name] = (results[name][0] | passed_again, results[name][1])
    regressions = lost()
    if args.accept_vacuous:
        if not args.reason:
            sys.exit("--accept-vacuous requires --reason")
        for name, tests in list(regressions.items()):
            vacuous = tests & floor.get(name, set())
            if vacuous:
                accepted.setdefault(name, set()).update(vacuous)
                baseline[name] -= vacuous
        regressions = lost()
    passed = sum(len(p) for p, _ in results.values())
    total = sum(t for _, t in results.values())
    before = sum(len(baseline.get(n, set())) for n in results)
    attributable = sum(len(p - floor.get(n, set())) for n, (p, _) in results.items())
    print(
        f"{len(scripts)} scripts: {passed}/{total} tests pass (baseline {before}); "
        f"{attributable} above the null-candidate floor"
    )
    for name, lost in sorted(regressions.items()):
        vacuous = lost & floor.get(name, set())
        real = lost - vacuous
        detail = f"real {format_ranges(real) or '-'}; vacuous {format_ranges(vacuous) or '-'}"
        print(f"REGRESSION {name}: {format_ranges(lost)} ({detail})")
    if tainted:
        print("AUDIT: passes discarded for scripts that reached a C git-* program: " + " ".join(sorted(tainted)))
    if args.update_baseline and not regressions:
        merged = {n: (b, len(b)) for n, b in baseline.items()}
        merged.update(results)
        write_baseline(args.baseline, merged)
        if accepted:
            losses = ROOT / "compat/upstream-losses.tsv"
            new = not losses.exists()
            with losses.open("a") as f:
                if new:
                    f.write("script\ttests\treason\n")
                for script, tests in sorted(accepted.items()):
                    f.write(f"{script}\t{format_ranges(tests)}\t{args.reason}\n")
    return 1 if regressions else 0


if __name__ == "__main__":
    sys.exit(main())
