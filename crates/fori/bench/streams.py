"""Actions-only 100k commit fast-import/export comparison (Linux)."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import statistics
import subprocess
import tempfile
import time


def fixture(path, count):
    with path.open("wb") as out:
        out.write(b"feature done\n")
        for n in range(count):
            data = f"line {n:08d}\n".encode()
            out.write(
                f"commit refs/heads/main\nmark :{n + 1}\ncommitter A <a@example.com> {1234567800 + n} +0000\ndata {len(data)}\n".encode()
            )
            out.write(data)
            out.write(f"M 100644 inline file\ndata {len(data)}\n".encode())
            out.write(data)
            out.write(b"\n")
        out.write(b"done\n")


def measure(repo, args, src, dst):
    with open(src, "rb") as inp, open(dst, "wb") as out:
        start = time.monotonic_ns()
        with subprocess.Popen(args, cwd=repo, stdin=inp, stdout=out) as child:
            _, status, resources = os.wait4(child.pid, 0)
            duration = time.monotonic_ns() - start
            child.returncode = os.waitstatus_to_exitcode(status)
            if child.returncode:
                raise subprocess.CalledProcessError(child.returncode, args)
    return {"wall_ms": duration / 1e6, "peak_rss_kib": resources.ru_maxrss}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--upstream", required=True, type=Path)
    parser.add_argument("--fori", required=True, type=Path)
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument(
        "--smoke",
        action="store_true",
        help="validate 12 commits without reporting performance",
    )
    args = parser.parse_args()
    count = 12 if args.smoke else 100_000
    if args.runs < 1:
        parser.error("need at least one run")
    git = args.upstream.resolve(strict=True)
    programs = [("upstream", git), ("fori", args.fori.resolve(strict=True))]
    results = {(op, label): [] for op in ("import", "export") for label, _ in programs}
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        os.environ.update(
            HOME=tmp, GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull, LC_ALL="C"
        )
        source = root / "stream"
        fixture(source, count)
        expected = {}
        for run in range(1 if args.smoke else args.runs):
            for label, exe in programs[:: 1 if run % 2 == 0 else -1]:
                repo = root / f"{label}-{run}"
                subprocess.run(
                    [git, "init", "-q", "--bare", "-b", "main", repo], check=True
                )
                for key, value in [("gc.auto", "0"), ("maintenance.auto", "false")]:
                    subprocess.run([git, "config", key, value], check=True, cwd=repo)
                sample = measure(
                    repo, [exe, "fast-import", "--quiet"], source, os.devnull
                )
                results["import", label].append(sample)
                head = subprocess.check_output([git, "rev-parse", "main"], cwd=repo)
                if expected.setdefault("head", head) != head:
                    raise ValueError("different imported commit")
                if run == 0:
                    subprocess.run(
                        [git, "fsck", "--strict", "--no-progress"], cwd=repo, check=True
                    )
                    if (
                        int(
                            subprocess.check_output(
                                [git, "rev-list", "--count", "main"], cwd=repo
                            )
                        )
                        != count
                    ):
                        raise ValueError("wrong commit count")
            # Both exporters read the same pack, not the output of their respective importers.
            for label, exe in programs[:: 1 if run % 2 == 0 else -1]:
                export = root / "out"
                sample = measure(
                    root / "upstream-0",
                    [exe, "fast-export", "--all"],
                    os.devnull,
                    export,
                )
                results["export", label].append(sample)
                with export.open("rb") as f:
                    digest = hashlib.file_digest(f, "sha256").hexdigest()
                if expected.setdefault("export", digest) != digest:
                    raise ValueError("different export bytes")
    if args.smoke:
        print("12 commits: fsck, HEAD and export bytes matched")
        return
    for op in ("import", "export"):
        medians = {}
        for label, _ in programs:
            samples = results[op, label]
            medians[label] = {
                key: statistics.median(row[key] for row in samples)
                for key in samples[0]
            }
            print(
                json.dumps(
                    dict(
                        operation=op,
                        program=label,
                        samples=samples,
                        median=medians[label],
                    )
                )
            )
        print(
            json.dumps(
                dict(
                    operation=op,
                    speedup=medians["upstream"]["wall_ms"] / medians["fori"]["wall_ms"],
                )
            )
        )


if __name__ == "__main__":
    main()
