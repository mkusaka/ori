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


def spill_check(root, git, fori, count):
    """Check old and recent marks and pack entries, outside the speed comparison."""
    repo = root / f"spill-{count}"
    subprocess.run([git, "init", "-q", "--bare", "-b", "main", repo], check=True)
    source = root / "blobs"
    output = root / "queries"
    wanted = {}
    with source.open("wb") as stream:
        stream.write(b"feature done\n")
        for n in range(1, count + 1):
            stream.write(f"blob\nmark :{n}\ndata 8\n{n:08x}\n".encode())
        expected = bytearray()
        for n in (1, count // 2, count - 1, count):
            data = f"{n:08x}".encode()
            oid = subprocess.check_output(
                [git, "hash-object", "--stdin"], input=data, cwd=repo
            ).strip()
            wanted[n] = oid
            stream.write(f"get-mark :{n}\ncat-blob :{n}\n".encode())
            expected.extend(oid + b"\n" + oid + b" blob 8\n" + data + b"\n")
        stream.write(b"done\n")
    sample = measure(
        repo, [fori, "fast-import", "--quiet", "--export-marks=marks"], source, output
    )
    if output.read_bytes() != expected:
        raise ValueError("incorrect historical mark or blob")
    seen = 0
    with (repo / "marks").open("rb") as marks:
        for seen, row in enumerate(marks, 1):
            if seen in wanted and row != f":{seen} ".encode() + wanted[seen] + b"\n":
                raise ValueError("incorrect exported mark")
    if seen != count:
        raise ValueError("wrong mark count")
    packs = repo / "objects" / "pack"
    (pack,) = packs.glob("*.pack")
    if any(packs.glob("*.keep")):
        raise ValueError("leaked keep")
    with pack.open("rb") as f:
        header = f.read(12)
    if header[:4] != b"PACK" or int.from_bytes(header[8:], "big") != count:
        raise ValueError("wrong pack object count")
    subprocess.run([git, "verify-pack", pack.with_suffix(".idx")], cwd=repo, check=True)
    return dict(operation="spill", program="fori", blobs=count, **sample)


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
    fori = args.fori.resolve(strict=True)
    programs = [("upstream", git), ("fori", fori)]
    results = {(op, label): [] for op in ("import", "export") for label, _ in programs}
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        # Only the stream supplies object identities, not the runner account.
        for role in ("AUTHOR", "COMMITTER"):
            for field in ("NAME", "EMAIL", "DATE"):
                os.environ.pop(f"GIT_{role}_{field}", None)
        os.environ.pop("EMAIL", None)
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
                sample["pack_bytes"] = sum(
                    pack.stat().st_size
                    for pack in (repo / "objects/pack").glob("*.pack")
                )
                # Git can unpack the small smoke fixture into loose objects.
                if not args.smoke and not sample["pack_bytes"]:
                    raise ValueError("no imported pack")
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
                sample["stream_bytes"] = export.stat().st_size
                results["export", label].append(sample)
                with export.open("rb") as f:
                    digest = hashlib.file_digest(f, "sha256").hexdigest()
                if expected.setdefault("export", digest) != digest:
                    raise ValueError("different export bytes")
        if args.smoke:
            # Exceed the default 100-object loose installation threshold.
            spill_check(root, git, fori, 101)
            print("12 commits + 12 blobs: fsck, HEAD, export, marks, queries, pack OK")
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
            ),
            flush=True,
        )

    # Cross one and eight production-sized batches. Keep speed results visible
    # even if the separate large-stream checks fail or the job times out.
    for blobs in ((1 << 18) + 1, (1 << 21) + 1):
        with tempfile.TemporaryDirectory() as tmp:
            os.environ["HOME"] = tmp
            result = spill_check(Path(tmp), git, fori, blobs)
            print(json.dumps(result), flush=True)


if __name__ == "__main__":
    main()
