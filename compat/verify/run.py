#!/usr/bin/env python3
"""Runs the proofs of docs/verification.md with their negative controls.

    ORI_WORK=... run.py [--timeout SECONDS] [--no-controls] [ID...]

A proof runs on the sources as they are. A control then runs the same proof on a
copy of the sources with one change that breaks the property, and has to fail
with the message given here: a copy that does not compile, or a run that ends for
another reason, does not count. Running out of time is a failure in both cases.

The tools are those below $ORI_WORK/tools; docs/verification.md tells how to
install them. The logs go to $ORI_WORK/runs/verify.
"""

import argparse
import os
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
WORK = Path(os.environ.get("ORI_WORK", ROOT / ".work")).resolve()
TOOLS = WORK / "tools"
LOGS = WORK / "runs/verify"
JOBS = "3"
VERUS_TOOLCHAIN = "1.100.1-aarch64-apple-darwin"

SRC = "crates/gitcore/src/"

# ID, tool, harness or file, [(source file, text, its replacement, message)]
PROOFS = [
    ("E01", "kani", "e01_varint_round_trip", [
        # The offset of one per byte is forgotten.
        (SRC + "varint.rs", "        value -= 1;\n", "", "value"),
        (SRC + "varint.rs", "*bufp = &buf[i + 1..];", "*bufp = &buf[i..];", "consumed length"),
    ]),
    ("E02", "kani", "e02_varint_decode_is_total", [
        # No check for overflow.
        (SRC + "varint.rs", "val == 0 || val >> 57 != 0", "false", "longest integer"),
        (SRC + "varint.rs", "return 0; // overflow", "return 1; // overflow", "failure"),
    ]),
    ("E03", "kani", "e03_pack_object_header_round_trip", [
        (SRC + "pack_write.rs", "        size >>= 7;\n        n += 1;", "        size >>= 8;\n        n += 1;", "type, size and length"),
        (SRC + "packfile.rs", "    let mut shift = 4;\n    while c & 0x80", "    let mut shift = 5;\n    while c & 0x80", "type, size and length"),
    ]),
    ("E04", "kani", "e04_pack_object_header_is_total", [
        (SRC + "packfile.rs", "if buf.len() <= used || usize::BITS - 7 < shift {\n            error!(\"bad object header\")",
         "if usize::BITS - 7 < shift {\n            error!(\"bad object header\")", "index out of bounds: .*"),
        (SRC + "packfile.rs", "if buf.len() <= used || usize::BITS - 7 < shift {\n            error!(\"bad object header\")",
         "if buf.len() <= used {\n            error!(\"bad object header\")", "attempt to shift left with overflow"),
    ]),
    ("O01", "verus", "compat/verify/index_order.rs", [
        (SRC + "read_cache/order.rs", "stage1.cmp(&stage2)", "stage2.cmp(&stage1)", "postcondition not satisfied"),
        (SRC + "read_cache/order.rs", "match name1.cmp(name2)", "match name2.cmp(name1)", "postcondition not satisfied"),
    ]),
]


def environment():
    env = dict(os.environ)
    for name in ("RUSTC_WRAPPER", "RUSTFLAGS", "RUSTUP_TOOLCHAIN"):
        env.pop(name, None)
    env |= {
        "RUSTUP_HOME": str(TOOLS / "rustup"),
        "CARGO_HOME": str(TOOLS / "cargo"),
        "KANI_HOME": str(TOOLS / "kani-home"),
        "CARGO_BUILD_JOBS": JOBS,
        "PATH": f"{TOOLS / 'cargo/bin'}:{env['PATH']}",
    }
    return env


def command(tool, harness, tree, target):
    if tool == "kani":
        return ["cargo", "kani", "--manifest-path", str(tree / "crates/gitcore/Cargo.toml"), "--target-dir", str(target),
                "--lib", "-Z", "stubbing", "--exact", "--harness", f"proofs::{harness}"], {}
    return [str(TOOLS / "verus/verus-arm64-macos/verus"), "--crate-type=lib", "--edition", "2024", "--num-threads", JOBS,
            str(tree / harness)], {"RUSTUP_TOOLCHAIN": VERUS_TOOLCHAIN}


def run(tool, harness, tree, target, log, timeout):
    """Returns 'proved', 'failed' (the property was refuted) or 'no result: ...'."""
    argv, extra = command(tool, harness, tree, target)
    with open(log, "wb") as out:
        proc = subprocess.Popen(argv, cwd=LOGS, env=environment() | extra, stdin=subprocess.DEVNULL, stdout=out,
                                stderr=subprocess.STDOUT, start_new_session=True)
        try:
            proc.wait(timeout)
        except subprocess.TimeoutExpired:
            os.killpg(proc.pid, 9)
            proc.wait()
            return "no result: timeout"
    text = log.read_text(errors="replace")
    if tool == "kani":
        covered = re.search(r"\*\* (\d+) of (\d+) cover properties satisfied", text)
        if proc.returncode == 0 and "Complete - 1 successfully verified harnesses, 0 failures, 1 total." in text:
            return "proved" if not covered or covered[1] == covered[2] else "no result: a cover property is not satisfied"
        if "VERIFICATION:- FAILED" in text and re.search(r"^Failed Checks: ", text, re.M):
            return "failed"
    else:
        m = re.search(r"verification results:: (\d+) verified, (\d+) errors", text)
        if m and proc.returncode == 0 and int(m[1]) and not int(m[2]):
            return "proved"
        if m and int(m[2]):
            return "failed"
    return f"no result: exit code {proc.returncode}"


def messages(tool, log):
    pattern = r"^Failed Checks: (.*)" if tool == "kani" else r"^error: (?!aborting)(.*)"
    return [m.strip('"') for m in re.findall(pattern, log.read_text(errors="replace"), re.M)]


def broken_copy(tree, path, old, new):
    """Makes `tree` a copy of the sources with one change. Files that are the same
    keep their time, so that only the changed crate is compiled again."""
    listed = subprocess.run(["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard"], cwd=ROOT, check=True,
                            stdout=subprocess.PIPE).stdout.decode().split("\0")
    for name in filter(None, listed):
        source, copy = ROOT / name, tree / name
        if not source.is_file():
            continue
        data = source.read_bytes()
        if name == path:
            text = data.decode()
            if text.count(old) != 1:
                sys.exit(f"{path}: the text to break occurs {text.count(old)} times: {old!r}")
            data = text.replace(old, new).encode()
        if not copy.is_file() or copy.read_bytes() != data:
            copy.parent.mkdir(parents=True, exist_ok=True)
            copy.write_bytes(data)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--timeout", type=int, default=3600)
    parser.add_argument("--no-controls", action="store_true")
    parser.add_argument("ids", nargs="*")
    args = parser.parse_args()
    if unknown := set(args.ids) - {p[0] for p in PROOFS}:
        sys.exit(f"no proof for {', '.join(sorted(unknown))}")

    LOGS.mkdir(parents=True, exist_ok=True)
    copy = WORK / "verify/broken"
    shutil.rmtree(copy, ignore_errors=True)
    good = True
    for ident, tool, harness, controls in PROOFS:
        if args.ids and ident not in args.ids:
            continue
        runs = [(ident, None)] + ([] if args.no_controls else [(f"{ident}-control{i}", c) for i, c in enumerate(controls, 1)])
        for name, control in runs:
            log, start = LOGS / f"{name}.log", time.monotonic()
            if control is None:
                result = run(tool, harness, ROOT, WORK / "verify/target", log, args.timeout)
                ok = result == "proved"
            else:
                path, old, new, message = control
                broken_copy(copy, path, old, new)
                result = run(tool, harness, copy, WORK / "verify/target-broken", log, args.timeout)
                found = messages(tool, log)
                ok = result == "failed" and any(re.fullmatch(message, m) for m in found)
                if result == "failed":
                    result += f": {'; '.join(dict.fromkeys(found))}"
            good &= ok
            print(f"{'ok ' if ok else 'BAD'} {name:14} {tool:5} {time.monotonic() - start:6.0f}s  {result}", flush=True)
    sys.exit(not good)


main()
