#!/usr/bin/env python3
"""Run read-only commands on a real repository with ori and the pinned Git,
and require identical stdout, stderr and exit status.

The corpus is a clone of the pinned Git source checkout (`.build/git`), made
once with the reference Git and reused. Small test fixtures miss behavior that
only shows up in real history (detached clones, packed refs, deep merges, long
files), so this complements tests/upstream.py.
"""

from __future__ import annotations

import argparse
import concurrent.futures
import hashlib
import os
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
GIT = ROOT / ".build/git-install/bin/git"
SOURCE = ROOT / ".build/git"

CHECKS: list[list[str]] = [
    ["status"],
    ["status", "--short", "--branch"],
    ["status", "--porcelain=v2", "--branch"],
    ["log", "--oneline", "-n", "300"],
    ["log", "-n", "40", "--format=%H %P %an <%ae> %ad %s", "--date=iso"],
    ["log", "-n", "25", "--stat"],
    ["log", "-n", "15", "-p", "--", "Makefile"],
    ["log", "--graph", "--oneline", "-n", "120"],
    ["log", "--follow", "--oneline", "-n", "30", "--", "builtin/log.c"],
    ["log", "-n", "50", "--name-status", "--first-parent"],
    ["rev-list", "--count", "HEAD"],
    ["rev-list", "-n", "200", "--topo-order", "HEAD"],
    ["rev-list", "--objects", "-n", "30", "HEAD"],
    ["show", "--stat", "HEAD"],
    ["show", "HEAD~5"],
    ["show", "HEAD:Makefile"],
    ["diff", "HEAD~20", "HEAD", "--stat"],
    ["diff", "HEAD~3", "HEAD"],
    ["diff", "--name-status", "HEAD~50", "HEAD"],
    ["diff", "-M", "--summary", "HEAD~200", "HEAD"],
    ["diff-tree", "-r", "--root", "HEAD"],
    ["ls-tree", "-r", "HEAD"],
    ["ls-tree", "-l", "HEAD", "Documentation/"],
    ["ls-files", "-s"],
    ["ls-files", "--others", "--exclude-standard"],
    ["for-each-ref", "--format=%(refname) %(objectname) %(objecttype)"],
    ["branch", "-a", "-v"],
    ["tag", "-l", "v2.4*"],
    ["describe", "--tags", "HEAD"],
    ["describe", "--all", "HEAD~30"],
    ["name-rev", "HEAD~100"],
    ["merge-base", "HEAD~10", "HEAD~300"],
    ["shortlog", "-sn", "HEAD~500..HEAD"],
    ["blame", "--porcelain", "COPYING"],
    ["blame", "-L", "1,80", "Makefile"],
    ["grep", "-n", "strbuf_release", "--", "*.h"],
    ["cat-file", "-p", "HEAD"],
    ["cat-file", "-p", "HEAD^{tree}"],
    ["rev-parse", "HEAD", "HEAD~1^{tree}", "--abbrev-ref", "HEAD", "--show-toplevel"],
    ["count-objects", "-v"],
    ["fsck", "--connectivity-only"],
]


def environment(home: Path) -> dict[str, str]:
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env.update(
        HOME=str(home),
        LC_ALL="C",
        TZ="UTC",
        GIT_CONFIG_NOSYSTEM="1",
        GIT_PAGER="cat",
        PAGER="cat",
        GIT_AUTHOR_NAME="A U Thor",
        GIT_AUTHOR_EMAIL="author@example.com",
        GIT_COMMITTER_NAME="C O Mitter",
        GIT_COMMITTER_EMAIL="committer@example.com",
    )
    return env


def corpus(work: Path, env: dict[str, str]) -> Path:
    repo = work / "git-source"
    head = subprocess.run([str(GIT), "-C", str(SOURCE), "rev-parse", "HEAD"],
                          capture_output=True, check=True, env=env).stdout.strip()
    stamp = work / "git-source.head"
    if repo.exists() and stamp.exists() and stamp.read_bytes() == head:
        return repo
    subprocess.run(["rm", "-rf", "--", str(repo)], check=True)
    subprocess.run([str(GIT), "clone", "-q", str(SOURCE), str(repo)], check=True, env=env)
    stamp.write_bytes(head)
    return repo


def run(binary: Path, repo: Path, args: list[str], env: dict[str, str], timeout: int):
    try:
        p = subprocess.run([str(binary), *args], cwd=repo, env=env, stdin=subprocess.DEVNULL,
                           capture_output=True, timeout=timeout)
        return p.returncode, p.stdout, p.stderr
    except subprocess.TimeoutExpired:
        return "timeout", b"", b""


def first_difference(a: bytes, b: bytes) -> str:
    la, lb = a.splitlines(), b.splitlines()
    for i, (x, y) in enumerate(zip(la, lb)):
        if x != y:
            return f"line {i + 1}: git={x[:120]!r} ori={y[:120]!r}"
    return f"line {min(len(la), len(lb)) + 1}: git has {len(la)} lines, ori has {len(lb)}"


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--ori", type=Path, default=ROOT / "target/release/ori")
    ap.add_argument("--timeout", type=int, default=120)
    ap.add_argument("--jobs", type=int, default=4)
    args = ap.parse_args()

    key = hashlib.sha256(str(ROOT).encode()).hexdigest()[:12]
    work = Path(tempfile.gettempdir()) / f"ori-realrepo-{key}"
    home = work / "home"
    home.mkdir(parents=True, exist_ok=True)
    env = environment(home)
    repo = corpus(work, env)

    def check(argv: list[str]):
        want = run(GIT, repo, argv, env, args.timeout)
        got = run(args.ori.resolve(), repo, argv, env, args.timeout)
        return argv, want, got

    failures = 0
    with concurrent.futures.ThreadPoolExecutor(args.jobs) as pool:
        for argv, want, got in pool.map(check, CHECKS):
            name = "git " + " ".join(argv)
            if want == got:
                print(f"ok   {name}")
                continue
            failures += 1
            if want[0] != got[0]:
                detail = f"exit git={want[0]} ori={got[0]}"
            elif want[1] != got[1]:
                detail = "stdout " + first_difference(want[1], got[1])
            else:
                detail = "stderr " + first_difference(want[2], got[2])
            print(f"FAIL {name}: {detail}")
    print(f"{len(CHECKS) - failures}/{len(CHECKS)} commands match Git on the git.git corpus")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
