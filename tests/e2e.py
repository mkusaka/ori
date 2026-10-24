#!/usr/bin/env python3
"""ori <-> Git differential tests; Python standard library only.

This runner deliberately has no code path that substitutes the oracle for an
unimplemented ori command. Setup always uses the explicit --git path, and only
the action under test uses --candidate. It compares byte outputs, return codes,
logical repository state, and records the toolchain and case for reproduction.
"""
from __future__ import annotations

import argparse
import dataclasses
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import stat
import subprocess
import sys
import tempfile
import traceback
import zlib

MAX_CAPTURE = 16 * 1024 * 1024


@dataclasses.dataclass(frozen=True)
class Case:
    name: str
    fixture: str
    argv: tuple[str, ...]
    stdin: bytes = b""
    snapshot: str = "full"
    normalize_path: bool = False


CASES = [
    Case("init_worktree", "empty", ("init", "-q", "--initial-branch=main"), snapshot="init"),
    Case("init_bare", "empty", ("init", "-q", "--bare", "--initial-branch=main"), snapshot="init_bare"),
    Case("hash_stdin", "empty_repo", ("hash-object", "--stdin"), b"hello\n"),
    Case("hash_binary", "empty_repo", ("hash-object", "--stdin"), b"\0\r\n\xff"),
    Case("hash_write", "empty_repo", ("hash-object", "-w", "--stdin"), b"hello\n"),
    Case("hash_file", "empty_repo", ("hash-object", "sample.txt")),
    Case("blob_type", "commit", ("cat-file", "-t", "BLOB")),
    Case("blob_size", "commit", ("cat-file", "-s", "BLOB")),
    Case("blob_pretty", "commit", ("cat-file", "-p", "BLOB")),
    Case("blob_raw", "commit", ("cat-file", "blob", "BLOB")),
    Case("commit_pretty", "commit", ("cat-file", "-p", "HEAD")),
    Case("tree_pretty", "commit", ("cat-file", "-p", "HEAD^{tree}")),
    Case("packed_blob", "packed", ("cat-file", "-p", "BLOB")),
    Case("packed_commit", "packed", ("cat-file", "-p", "HEAD")),
    Case("packed_tree", "packed", ("cat-file", "-p", "HEAD^{tree}")),
    Case("show_ref", "commit", ("show-ref",)),
    Case("show_ref_head", "commit", ("show-ref", "--head")),
    Case("show_ref_heads", "commit", ("show-ref", "--heads")),
    Case("rev_head", "commit", ("rev-parse", "HEAD")),
    Case("rev_tree", "commit", ("rev-parse", "HEAD^{tree}")),
    Case("rev_is_worktree", "commit", ("rev-parse", "--is-inside-work-tree")),
    Case("rev_gitdir", "commit", ("rev-parse", "--git-dir")),
    Case("rev_toplevel", "commit", ("rev-parse", "--show-toplevel"), normalize_path=True),
    Case("sha256_hash", "sha256", ("hash-object", "--stdin"), b"hello\n"),
    Case("sha256_blob", "sha256", ("cat-file", "-p", "BLOB")),
]


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def fixed_environment(home: Path) -> dict[str, str]:
    env = dict(os.environ)
    env.update({
        "HOME": str(home),
        "XDG_CONFIG_HOME": str(home / "xdg"),
        "GIT_CONFIG_NOSYSTEM": "1",
        "GIT_CONFIG_GLOBAL": os.devnull,
        "GIT_AUTHOR_NAME": "Ori Test",
        "GIT_AUTHOR_EMAIL": "ori@example.invalid",
        "GIT_COMMITTER_NAME": "Ori Test",
        "GIT_COMMITTER_EMAIL": "ori@example.invalid",
        "GIT_AUTHOR_DATE": "2001-02-03T04:05:06 +0000",
        "GIT_COMMITTER_DATE": "2001-02-03T04:05:06 +0000",
        "GIT_OPTIONAL_LOCKS": "0",
        "GIT_TERMINAL_PROMPT": "0",
        "LC_ALL": "C",
        "LANG": "C",
        "TZ": "UTC",
        "GIT_PAGER": "cat",
        "GIT_EDITOR": "true",
        "GIT_CONFIG_COUNT": "0",
    })
    for key in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_OBJECT_DIRECTORY", "GIT_COMMON_DIR",
                "GIT_ALTERNATE_OBJECT_DIRECTORIES", "GIT_NAMESPACE", "GIT_TRACE", "GIT_TRACE2_EVENT"]:
        env.pop(key, None)
    return env


def execute(binary: str, argv: tuple[str, ...], cwd: Path, env: dict[str, str],
            stdin: bytes = b"", timeout: int = 25) -> dict:
    try:
        p = subprocess.run([binary, *argv], cwd=str(cwd), input=stdin, env=env,
                           stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=timeout,
                           check=False)
    except subprocess.TimeoutExpired:
        return {"exit": "TIMEOUT", "stdout": b"", "stderr": b""}
    return {"exit": p.returncode, "stdout": p.stdout[:MAX_CAPTURE], "stderr": p.stderr[:MAX_CAPTURE]}


def git_ok(git: str, argv: tuple[str, ...], cwd: Path, env: dict[str, str], stdin: bytes = b"") -> bytes:
    result = execute(git, argv, cwd, env, stdin)
    if result["exit"] != 0:
        raise RuntimeError(f"fixture command failed: {argv}: {result['stderr']!r}")
    return result["stdout"]


def prepare_fixture(name: str, git: str, root: Path, env: dict[str, str]) -> dict:
    root.mkdir(parents=True, exist_ok=True)
    if name == "empty":
        return {}
    if name == "sha256":
        git_ok(git, ("init", "-q", "--object-format=sha256", "--initial-branch=main"), root, env)
        blob = git_ok(git, ("hash-object", "-w", "--stdin"), root, env, b"hello\n").decode().strip()
        return {"BLOB": blob}
    git_ok(git, ("init", "-q", "--initial-branch=main"), root, env)
    if name == "empty_repo":
        (root / "sample.txt").write_bytes(b"sample content\n")
        return {}
    (root / "README.txt").write_bytes(b"hello\n")
    (root / "nested").mkdir()
    (root / "nested" / "file.txt").write_bytes(b"another file\n")
    git_ok(git, ("add", "."), root, env)
    git_ok(git, ("commit", "-q", "-m", "Seed commit"), root, env)
    git_ok(git, ("branch", "feature"), root, env)
    git_ok(git, ("tag", "v1"), root, env)
    blob = git_ok(git, ("rev-parse", "HEAD:README.txt"), root, env).decode().strip()
    if name == "packed":
        git_ok(git, ("gc", "--prune=now"), root, env)
    return {"BLOB": blob}


def logical_snapshot(root: Path, mode: str) -> dict:
    git_dir = root if mode == "init_bare" else root / ".git"
    state: dict = {}
    if git_dir.is_dir():
        state["initialized"] = True
        head = git_dir / "HEAD"
        state["HEAD"] = head.read_bytes().hex() if head.is_file() else None
        config = git_dir / "config"
        if mode.startswith("init"):
            # Git init templates and defaults can be host-dependent. Compare the
            # compatibility-relevant settings, not optional template inventory.
            import configparser
            parser = configparser.ConfigParser(interpolation=None)
            parser.read(config, encoding="utf-8")
            state["core"] = {
                key: parser.get("core", key, fallback="MISSING")
                for key in ["repositoryformatversion", "filemode", "bare", "logallrefupdates"]
                if key != "logallrefupdates" or mode == "init"
            }
        else:
            state["config"] = config.read_bytes().hex() if config.is_file() else None
            for name in ["index", "packed-refs", "logs/HEAD"]:
                p = git_dir / name
                if p.exists() and p.is_file():
                    state[name] = sha256(p.read_bytes())
            refs: dict[str, str] = {}
            for p in (git_dir / "refs").rglob("*"):
                if p.is_file(): refs[str(p.relative_to(git_dir))] = p.read_bytes().hex()
            state["refs"] = refs
            objects: dict[str, str] = {}
            for p in (git_dir / "objects").glob("[0-9a-f][0-9a-f]/*"):
                if p.is_file() and len(p.name) in (38, 62):
                    try:
                        objects[p.parent.name + p.name] = {
                            "contents_sha256": sha256(zlib.decompress(p.read_bytes())),
                            "readonly": not bool(p.stat().st_mode & stat.S_IWUSR),
                        }
                    except zlib.error: objects[p.parent.name + p.name] = "BROKEN_ZLIB"
            state["loose_objects"] = objects
            state["pack_files"] = {
                p.name: sha256(p.read_bytes())
                for p in (git_dir / "objects" / "pack").glob("*") if p.is_file()
            }
    else:
        state["initialized"] = False
    if mode != "init_bare":
        tracked = {}
        for path in root.rglob("*"):
            rel = path.relative_to(root)
            if ".git" in rel.parts or "objects" in rel.parts and mode == "init_bare":
                continue
            if path.is_symlink():
                tracked[str(rel)] = {"kind": "symlink", "target": os.readlink(path)}
            elif path.is_file():
                tracked[str(rel)] = {"kind": "file", "sha256": sha256(path.read_bytes()),
                                     "executable": bool(path.stat().st_mode & stat.S_IXUSR)}
            elif path.is_dir():
                tracked[str(rel)] = {"kind": "dir"}
        state["worktree"] = tracked
    return state


def output_for_comparison(out: bytes, repo: Path, normalize_path: bool) -> bytes:
    if not normalize_path: return out
    # Explicitly requested only by the show-toplevel contract; not a blanket
    # stderr normalizer that can mask a real behavioral regression.
    return out.replace(os.fsencode(str(repo.resolve())), b"<REPO>")


def diff_dict(left: dict, right: dict) -> list[str]:
    lines = []
    for key in sorted(set(left) | set(right)):
        if left.get(key) != right.get(key):
            lines.append(f"{key}: oracle={repr(left.get(key))[:180]} candidate={repr(right.get(key))[:180]}")
    return lines


def case_run(case: Case, git: str, candidate: str, root: Path, env: dict[str, str]) -> dict:
    fixture = root / "fixture"
    params = prepare_fixture(case.fixture, git, fixture, env)
    ref = root / "reference"
    ori = root / "candidate"
    shutil.copytree(fixture, ref)
    shutil.copytree(fixture, ori)
    argv = tuple(params.get(a, a) for a in case.argv)
    expected = execute(git, argv, ref, env, case.stdin)
    actual = execute(candidate, argv, ori, env, case.stdin)
    differences = []
    if expected["exit"] != actual["exit"]:
        differences.append(f"exit: oracle={expected['exit']} candidate={actual['exit']}")
    for stream in ("stdout", "stderr"):
        e = output_for_comparison(expected[stream], ref, case.normalize_path)
        a = output_for_comparison(actual[stream], ori, case.normalize_path)
        if e != a:
            differences.append(f"{stream}: oracle={e[:250]!r} candidate={a[:250]!r}")
    expected_state = logical_snapshot(ref, case.snapshot)
    actual_state = logical_snapshot(ori, case.snapshot)
    if expected_state != actual_state:
        differences.extend("state." + message for message in diff_dict(expected_state, actual_state))
    return {
        "case": case.name, "fixture": case.fixture, "argv": argv,
        "ok": not differences, "differences": differences,
        "expected_exit": expected["exit"], "actual_exit": actual["exit"],
        "stdout_sha256": [sha256(expected["stdout"]), sha256(actual["stdout"])],
        "stderr_sha256": [sha256(expected["stderr"]), sha256(actual["stderr"])],
    }


def binary_fingerprint(path: str) -> dict:
    p = Path(path).resolve()
    out = {"path": str(p), "sha256": sha256(p.read_bytes()) if p.is_file() else None}
    v = execute(str(p), ("--version",), p.parent, os.environ)
    out["version"] = v["stdout"].decode("utf-8", "replace").strip()
    return out


def run_suite(candidate: str, git: str, case_names: list[str] | None = None,
              report: Path | None = None, verbose: bool = True) -> dict:
    c_binary = str(Path(candidate).resolve())
    g_binary = str(Path(git).resolve())
    for path in (c_binary, g_binary):
        if not Path(path).is_file(): raise FileNotFoundError(path)
    chosen = [c for c in CASES if case_names is None or c.name in case_names]
    if case_names and len(chosen) != len(set(case_names)):
        raise ValueError("unknown or duplicate case name")
    results = []
    with tempfile.TemporaryDirectory(prefix="ori-compat-") as temp:
        home = Path(temp) / "controlled-home"
        home.mkdir()
        (home / "xdg").mkdir()
        env = fixed_environment(home)
        for case in chosen:
            with tempfile.TemporaryDirectory(prefix=case.name + "-", dir=temp) as scenario:
                try:
                    outcome = case_run(case, g_binary, c_binary, Path(scenario), env)
                except Exception as exc:
                    outcome = {"case": case.name, "ok": False, "differences": [str(exc)],
                               "traceback": traceback.format_exc()}
            results.append(outcome)
            if verbose:
                print(f"{'PASS' if outcome['ok'] else 'FAIL'} {case.name}")
                for message in outcome.get("differences", [])[:5]:
                    print("   ", message)
    total = len(results)
    passed = sum(1 for result in results if result["ok"])
    result = {
        "schema_version": 1, "project": "ori",
        "host": {"system": platform.system(), "machine": platform.machine(), "python": platform.python_version()},
        "oracle": binary_fingerprint(g_binary), "candidate": binary_fingerprint(c_binary),
        "summary": {"passed": passed, "failed": total - passed, "total": total},
        "results": results,
    }
    if report:
        report.parent.mkdir(parents=True, exist_ok=True)
        report.write_text(json.dumps(result, indent=2, ensure_ascii=False), encoding="utf-8")
    return result


def self_test(git: str) -> int:
    print("Self-test A: official Git vs the same official Git")
    good = run_suite(git, git)
    if good["summary"]["failed"]:
        print("Self-test failed: identical binaries disagree")
        return 1
    print("Self-test B: inject a known deviation and verify detection")
    with tempfile.TemporaryDirectory(prefix="ori-negative-control-") as directory:
        fake = Path(directory) / "fake-git"
        fake.write_text("#!/usr/bin/env python3\n"
                        "import os, subprocess, sys\n"
                        "p = subprocess.run([os.environ['ORI_TEST_ORACLE'], *sys.argv[1:]],"
                        " input=sys.stdin.buffer.read(), stdout=subprocess.PIPE, stderr=subprocess.PIPE)\n"
                        "sys.stdout.buffer.write(p.stdout + (b'INJECTED' if sys.argv[1:3] == ['hash-object','--stdin'] else b''))\n"
                        "sys.stderr.buffer.write(p.stderr)\n"
                        "sys.exit(p.returncode)\n", encoding="utf-8")
        fake.chmod(0o755)
        before = os.environ.get("ORI_TEST_ORACLE")
        os.environ["ORI_TEST_ORACLE"] = str(Path(git).resolve())
        try:
            bad = run_suite(str(fake), git, ["hash_stdin"])
        finally:
            if before is None: os.environ.pop("ORI_TEST_ORACLE", None)
            else: os.environ["ORI_TEST_ORACLE"] = before
        if bad["summary"]["failed"] != 1:
            print("Self-test failed: known mismatch was not detected")
            return 1
    print("Self-test passed: independent fixture comparison and mismatch detection work")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description="Differential E2E between Git and ori")
    parser.add_argument("--candidate", default="target/debug/ori")
    parser.add_argument("--git", default=shutil.which("git") or "git")
    parser.add_argument("--case", action="append", help="select an E2E case (repeatable)")
    parser.add_argument("--report", type=Path, default=Path("compat/reports/latest.json"))
    parser.add_argument("--list", action="store_true")
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args()
    if args.list:
        for case in CASES: print(case.name)
        return 0
    if args.self_test: return self_test(args.git)
    result = run_suite(args.candidate, args.git, args.case, args.report)
    print(f"{result['summary']['passed']}/{result['summary']['total']} cases passed. Report: {args.report}")
    return 0 if result["summary"]["failed"] == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
