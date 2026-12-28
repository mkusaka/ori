"""Check raw exit status and both streams retained by the search scenarios."""

import argparse
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


RANDOM = {"grep": 300, "blame": 200}
KINDS = {"sha1-files", "sha1-reftable", "sha256-files", "sha256-reftable"}


def verify(base, row, expected):
    case = base / row["kind"] / row["scenario"]
    count = len(list(case.glob("*.upstream.stdout")))
    if not count or (expected is not None and count != expected):
        raise ValueError(f"{case}: got {count} steps, expected {expected}")
    total = 0
    for step in range(1, count + 1):
        for field in ("exit", "stdout", "stderr"):
            a = (case / f"{step}.upstream.{field}").read_bytes()
            b = (case / f"{step}.candidate.{field}").read_bytes()
            if a != b:
                raise ValueError(f"{case}: step {step} {field} differs")
            if field == "stdout":
                total += len(a)
    print(f"{row['kind']} {row['scenario']}: {count} equal, {total} stdout bytes")
    row.update(exact_steps=count, stdout_bytes=total)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("panel", choices=[*RANDOM, "all"])
    args = parser.parse_args()
    command = [
        sys.executable,
        Path(__file__).resolve().parents[1] / "tests/compat/run.py",
        "--upstream",
        os.environ["FORI_GIT"],
        "--fori",
        os.environ["FORI"],
        "--jobs",
        "2",
        "--keep",
        "--json",
        "run.json",
    ]
    kinds = KINDS
    env = os.environ.copy()
    env.pop("FORI_SEARCH_STRESS", None)
    if args.panel in RANDOM:
        env["FORI_SEARCH_STRESS"] = "1"
        kinds = {"sha1-files"}
        command += [
            "--kinds",
            "sha1-files",
            "--filter",
            rf"^search\.{args.panel}-random$",
        ]
    else:
        env["FORI_SEARCH_PCRE"] = "1"
        command += ["--filter", r"^search\."]
    with tempfile.TemporaryDirectory() as tmp:
        env["TMPDIR"] = tmp
        subprocess.run(command, env=env, check=True)
        report = Path("run.json")
        rows = json.loads(report.read_text())
        if {row["kind"] for row in rows} != kinds:
            raise ValueError("missing repository kind")
        (base,) = Path(tmp).glob("compat-*")
        for row in rows:
            if row["result"] != "equal":
                raise ValueError(row)
            verify(base, row, RANDOM.get(args.panel))
        report.write_text(json.dumps(rows, indent=2) + "\n")


if __name__ == "__main__":
    main()
