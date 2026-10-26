#!/usr/bin/env python3
"""Reproducible, stdout-checked performance comparison for ori and Git.

Requires only Python's standard library. By default this builds ori in release
mode, makes isolated corpus copies using the pinned reference Git, warms each
command once, then measures each side in an interleaved schedule.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
REFERENCE_GIT = ROOT / ".build/git-install/bin/git"
SOURCE_REPO = ROOT / ".build/git"
ORI = ROOT / "target/release/ori"
REPEATS = 7


COMMAND_TIMEOUT = 180


def command(args: list[str], *, cwd: Path | None = None, env: dict[str, str] | None = None,
            timeout: int | None = None) -> subprocess.CompletedProcess[bytes]:
    try:
        return subprocess.run(args, cwd=cwd, env=env, stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE, timeout=timeout or COMMAND_TIMEOUT,
                              check=False)
    except subprocess.TimeoutExpired as error:
        stdout = error.stdout or b""
        stderr = error.stderr or b""
        if isinstance(stdout, str):
            stdout = stdout.encode()
        if isinstance(stderr, str):
            stderr = stderr.encode()
        return subprocess.CompletedProcess(args, 124, stdout,
                                           stderr + b"\nbenchmark command timed out\n")


def checked(args: list[str], *, cwd: Path | None = None,
            env: dict[str, str] | None = None) -> bytes:
    result = command(args, cwd=cwd, env=env)
    if result.returncode:
        raise RuntimeError(
            f"command failed ({result.returncode}): {args!r}\n"
            f"stdout: {result.stdout[-2000:]!r}\nstderr: {result.stderr[-4000:]!r}"
        )
    return result.stdout


def environment(home: Path) -> dict[str, str]:
    home.mkdir(parents=True, exist_ok=True)
    xdg = home / ".config"
    xdg.mkdir(exist_ok=True)
    env = os.environ.copy()
    env.update({
        "HOME": str(home),
        "XDG_CONFIG_HOME": str(xdg),
        "GIT_CONFIG_NOSYSTEM": "1",
        "GIT_CONFIG_GLOBAL": "/dev/null",
        "GIT_TERMINAL_PROMPT": "0",
        "GIT_PAGER": "cat",
        "PAGER": "cat",
        "LC_ALL": "C",
        "LANG": "C",
        "TZ": "UTC",
    })
    return env


def git(env: dict[str, str], *args: str, cwd: Path | None = None) -> bytes:
    return checked([str(REFERENCE_GIT), *args], cwd=cwd, env=env)


def clone(source: Path, destination: Path, env: dict[str, str]) -> None:
    checked([str(REFERENCE_GIT), "clone", "--quiet", "--no-hardlinks",
             str(source), str(destination)], env=env)


def commit(repo: Path, message: str, number: int, env: dict[str, str]) -> None:
    date = f"2001-01-{number:02d}T12:00:00+00:00"
    commit_env = env.copy()
    commit_env.update({"GIT_AUTHOR_DATE": date, "GIT_COMMITTER_DATE": date})
    checked([str(REFERENCE_GIT), "add", "-A"], cwd=repo, env=commit_env)
    checked([str(REFERENCE_GIT), "commit", "--quiet", "--no-gpg-sign", "-m", message],
            cwd=repo, env=commit_env)


def make_fixture(path: Path, env: dict[str, str], *, many_files: bool) -> str:
    checked([str(REFERENCE_GIT), "init", "--quiet", "--initial-branch=main", str(path)],
            env=env)
    git(env, "config", "user.name", "Benchmark Fixture", cwd=path)
    git(env, "config", "user.email", "bench@example.invalid", cwd=path)
    git(env, "config", "commit.gpgSign", "false", cwd=path)
    path.mkdir(parents=True, exist_ok=True)

    file_count = 5000 if many_files else 8
    files = path / "files"
    files.mkdir()
    for index in range(file_count):
        (files / f"file-{index:05d}.txt").write_text(
            f"the common word appears in fixture file {index:05d}\n", encoding="utf-8"
        )
    lines = [f"{line:05d}: the quick brown fox jumps over the lazy dog.\n"
             for line in range(6000 if many_files else 1200)]
    (path / "large.txt").write_text("".join(lines), encoding="utf-8")
    (path / "history.txt").write_text("initial: the corpus history\n", encoding="utf-8")
    commit(path, "fixture initial", 1, env)

    # Ten follow-up commits make HEAD~10 available and give blame meaningful history.
    for number in range(2, 12):
        with (path / "history.txt").open("a", encoding="utf-8") as stream:
            stream.write(f"revision {number}: the history grows\n")
        # Modify one existing file per revision in the large corpus.
        if many_files:
            target = files / f"file-{number:05d}.txt"
            target.write_text(
                f"the common word appears in fixture file {number:05d}, revision {number}\n",
                encoding="utf-8",
            )
        commit(path, f"fixture revision {number}", number, env)
    return "large.txt"


def source_blame_path(repo: Path, env: dict[str, str]) -> str:
    listing = git(env, "ls-files", "-z", cwd=repo)
    candidates: list[tuple[int, bytes]] = []
    for raw_path in listing.split(b"\0"):
        if not raw_path:
            continue
        path = repo / os.fsdecode(raw_path)
        try:
            size = path.stat().st_size
        except (OSError, ValueError):
            continue
        if path.is_file():
            candidates.append((size, raw_path))
    if not candidates:
        raise RuntimeError(f"no regular tracked files found in {repo}")
    # Source-history blame is intentionally the stable, non-renamed COPYING
    # file; the large-file workload is exercised on both generated corpora.
    if b"COPYING" in listing.split(b"\0") and (repo / "COPYING").is_file():
        return "COPYING"
    # Prefer a genuinely large file with a short same-path history. That keeps
    # the fallback blame case realistic without traversing a decades-old catalog.
    for size, raw_path in sorted(candidates, reverse=True):
        if size < 256_000 or size > 2_000_000:
            continue
        candidate = os.fsdecode(raw_path)
        count = int(git(env, "-C", str(repo), "rev-list", "--count", "HEAD", "--", candidate))
        if count <= 3:
            return candidate
    _, selected = max(candidates)
    return os.fsdecode(selected)


def load_average() -> str:
    try:
        return ", ".join(f"{value:.2f}" for value in os.getloadavg())
    except (AttributeError, OSError):
        return "unavailable"


def machine_info() -> dict[str, str | int]:
    cpu_count = os.cpu_count() or 0
    if sys.platform == "darwin":
        try:
            result = subprocess.run(["sysctl", "-n", "hw.ncpu"], check=True,
                                    stdout=subprocess.PIPE, text=True)
            cpu_count = int(result.stdout.strip())
        except (OSError, subprocess.SubprocessError, ValueError):
            pass
    return {
        "machine": platform.machine(),
        "processor": platform.processor() or "unknown",
        "os": platform.platform(),
        "cpu_count": cpu_count,
        "load_average_1_5_15": load_average(),
    }


def setup_corpora(base: Path, env: dict[str, str]) -> dict[str, tuple[Path, str]]:
    seeds = base / "seeds"
    seeds.mkdir()
    source_seed = seeds / "git-source"
    clone(SOURCE_REPO, source_seed, env)
    source_commit = git(env, "-C", str(SOURCE_REPO), "rev-parse", "HEAD").decode().strip()
    git(env, "checkout", "--quiet", "--detach", source_commit, cwd=source_seed)
    source_blame = source_blame_path(source_seed, env)

    small_seed = seeds / "small"
    small_blame = make_fixture(small_seed, env, many_files=False)
    many_seed = seeds / "many-files"
    many_blame = make_fixture(many_seed, env, many_files=True)

    result: dict[str, tuple[Path, str]] = {}
    for corpus, seed, blame_path in (
        ("git-source", source_seed, source_blame),
        ("small", small_seed, small_blame),
        ("many-files", many_seed, many_blame),
    ):
        for side in ("ori", "git-stock", "git-tuned"):
            destination = base / "copies" / corpus / side
            destination.parent.mkdir(parents=True, exist_ok=True)
            clone(seed, destination, env)
            head = git(env, "rev-parse", "HEAD", cwd=seed).decode().strip()
            git(env, "checkout", "--quiet", "--detach", head, cwd=destination)
            # Keep Git's diffstat edit script identical to ori's deterministic
            # minimal-diff default on every side; this is a common comparison
            # setting, not an extra Git-only optimization.
            git(env, "config", "diff.algorithm", "minimal", cwd=destination)
            if side == "git-tuned":
                for key, value in (
                    ("core.untrackedCache", "true"),
                    ("feature.manyFiles", "true"),
                    ("index.version", "4"),
                    ("core.preloadIndex", "true"),
                ):
                    git(env, "config", "--local", key, value, cwd=destination)
                # Ensure this clone's on-disk index uses the configured v4 format.
                git(env, "update-index", "--index-version", "4", cwd=destination)
            if side == "ori":
                result[corpus] = (destination, blame_path)
            # Keep all side paths under the corpus key for the runner.
            result[f"{corpus}:{side}"] = (destination, blame_path)
        print(f"prepared {corpus}: {blame_path}", flush=True)
    print(f"Git source corpus commit: {source_commit}", flush=True)
    return result


COMMANDS: tuple[tuple[str, tuple[str, ...]], ...] = (
    ("status", ("status",)),
    ("status-porcelain-v2-uall", ("status", "--porcelain=v2", "-uall")),
    ("diff-head-10-stat", ("diff", "HEAD~10", "--stat")),
    ("log-oneline-2000", ("log", "--oneline", "-n", "2000")),
    ("rev-list-count", ("rev-list", "--count", "HEAD")),
    ("ls-files", ("ls-files",)),
    ("cat-file-batch-check-all-objects",
     ("cat-file", "--batch-check", "--batch-all-objects")),
    ("blame", ("blame",)),
    ("grep-common-word", ("grep", "-n", "-F", "the")),
)
SIDES = ("ori", "git-stock", "git-tuned")


def executable(side: str) -> Path:
    return ORI if side == "ori" else REFERENCE_GIT


def timed_one(side: str, repo: Path, args: tuple[str, ...], env: dict[str, str]) -> tuple[float, bytes, bytes, int]:
    start = time.perf_counter()
    result = command([str(executable(side)), *args], cwd=repo, env=env)
    elapsed = time.perf_counter() - start
    return elapsed, result.stdout, result.stderr, result.returncode


def digest(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()[:16]


def run_bench(corpora: dict[str, tuple[Path, str]], env: dict[str, str], repeats: int,
              output_json: Path | None) -> tuple[dict, int]:
    measurements: dict[str, dict[str, list[float]]] = {}
    failures = 0
    nonzero_exits = 0
    stdout_mismatches = 0
    output_bytes: dict[str, int] = {}

    # Warm every command/side once, in the same interleaved order as measurements.
    for corpus in ("git-source", "small", "many-files"):
        for name, command_args in COMMANDS:
            if name == "blame":
                command_args = (*command_args, corpora[f"{corpus}:ori"][1])
            outputs: dict[str, bytes] = {}
            for side in SIDES:
                repo = corpora[f"{corpus}:{side}"][0]
                _, stdout, stderr, returncode = timed_one(side, repo, command_args, env)
                outputs[side] = stdout
                if returncode:
                    failures += 1
                    nonzero_exits += 1
                    print(f"ERROR warmup exit={returncode} {corpus}/{name}/{side}: "
                          f"{stderr[-500:]!r}", flush=True)
            for side in ("git-stock", "git-tuned"):
                if outputs["ori"] != outputs[side]:
                    failures += 1
                    stdout_mismatches += 1
                    print(f"ERROR warmup stdout mismatch {corpus}/{name}: ori vs {side} "
                          f"({digest(outputs['ori'])} != {digest(outputs[side])})", flush=True)
    print("warmup complete", flush=True)

    for corpus in ("git-source", "small", "many-files"):
        for name, base_args in COMMANDS:
            args = (*base_args, corpora[f"{corpus}:ori"][1]) if name == "blame" else base_args
            key = f"{corpus}/{name}"
            measurements[key] = {side: [] for side in SIDES}
            for repetition in range(repeats):
                # Three-way round-robin interleaving: A,B,C,A,B,C... reduces drift bias.
                for side in SIDES:
                    repo = corpora[f"{corpus}:{side}"][0]
                    elapsed, stdout, stderr, returncode = timed_one(side, repo, args, env)
                    measurements[key][side].append(elapsed)
                    output_bytes[key] = len(stdout)
                    if returncode:
                        failures += 1
                        nonzero_exits += 1
                        print(f"ERROR exit={returncode} {key}/{side} run={repetition + 1}: "
                              f"{stderr[-500:]!r}", flush=True)
                    if side == "ori":
                        ori_stdout = stdout
                    else:
                        if ori_stdout != stdout:
                            failures += 1
                            stdout_mismatches += 1
                            print(f"ERROR stdout mismatch {key}: ori vs {side} "
                                  f"run={repetition + 1} ({digest(ori_stdout)} != {digest(stdout)})",
                                  flush=True)
            stats = []
            for side in SIDES:
                values = measurements[key][side]
                stats.append(f"{side} median={statistics.median(values):.6f}s "
                             f"range={min(values):.6f}..{max(values):.6f}s")
            print(f"{key}: " + " | ".join(stats), flush=True)

    result = {
        "machine": machine_info(),
        "repeats_per_side": repeats,
        "warmups_per_side": 1,
        "corpus_commits": {
            name: git(env, "rev-parse", "HEAD", cwd=corpora[f"{name}:ori"][0]).decode().strip()
            for name in ("git-source", "small", "many-files")
        },
        "source_commit": git(env, "-C", str(SOURCE_REPO), "rev-parse", "HEAD").decode().strip(),
        "commands": [name for name, _ in COMMANDS],
        "blame_paths": {
            name: corpora[f"{name}:ori"][1]
            for name in ("git-source", "small", "many-files")
        },
        "measurements_seconds": measurements,
        "stdout_bytes": output_bytes,
        "errors": {
            "total": failures,
            "nonzero_exits": nonzero_exits,
            "stdout_mismatches": stdout_mismatches,
        },
    }
    print(f"errors: total={failures}, nonzero exits={nonzero_exits}, "
          f"stdout mismatches={stdout_mismatches}", flush=True)
    if output_json is not None:
        output_json.parent.mkdir(parents=True, exist_ok=True)
        output_json.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
        print(f"wrote {output_json}", flush=True)
    return result, failures


def main() -> int:
    global ORI, COMMAND_TIMEOUT
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repeats", type=int, default=REPEATS,
                        help=f"timed runs per command and side (minimum {REPEATS})")
    parser.add_argument("--keep-temp", action="store_true",
                        help="keep temporary corpus copies for profiling")
    parser.add_argument("--json", type=Path, help="write raw timing data as JSON")
    parser.add_argument("--ori-bin", type=Path, default=ORI,
                        help="ori executable to benchmark (default: target/release/ori)")
    parser.add_argument("--timeout", type=int, default=COMMAND_TIMEOUT,
                        help="per-command timeout; timeouts count as errors")
    args = parser.parse_args()
    ORI = args.ori_bin.resolve()
    COMMAND_TIMEOUT = args.timeout
    if args.repeats < REPEATS:
        parser.error(f"--repeats must be at least {REPEATS}")
    if not REFERENCE_GIT.is_file() or not SOURCE_REPO.is_dir():
        parser.error("missing pinned .build/git-install/bin/git or .build/git")
    pinned = subprocess.run([str(REFERENCE_GIT), "-C", str(SOURCE_REPO), "rev-parse", "HEAD"],
                            check=True, stdout=subprocess.PIPE, text=True).stdout.strip()
    print(f"expected claim: compare release ori with stock and explicitly tuned Git; "
          f"medians/ranges per command over {args.repeats} interleaved runs, "
          f"with exact stdout parity and no non-zero exits", flush=True)
    print(f"machine before setup: {json.dumps(machine_info(), sort_keys=True)}", flush=True)
    print(f"pinned Git source commit: {pinned}", flush=True)
    build = subprocess.run(["cargo", "build", "--release"], cwd=ROOT, check=False)
    if build.returncode:
        return build.returncode
    if not ORI.is_file():
        raise RuntimeError(f"release binary missing: {ORI}")

    temporary = None
    if args.keep_temp:
        base = Path(tempfile.mkdtemp(prefix="ori-p1-perf-"))
    else:
        temporary = tempfile.TemporaryDirectory(prefix="ori-p1-perf-")
        base = Path(temporary.name)
    env = environment(base / "home")
    print(f"temporary benchmark directory: {base}", flush=True)
    corpora = setup_corpora(base, env)
    result, failures = run_bench(corpora, env, args.repeats, args.json)
    print(f"machine after benchmark: {json.dumps(machine_info(), sort_keys=True)}", flush=True)
    if temporary is not None:
        temporary.cleanup()
    elif args.keep_temp:
        print("kept corpus copies (--keep-temp)", flush=True)
    return 1 if failures else 0


if __name__ == "__main__":
    raise SystemExit(main())
