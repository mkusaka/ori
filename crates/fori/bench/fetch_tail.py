"""Scripted SSH fetch: pace upload-pack stdout and time the client tail."""

import argparse
import json
import os
from pathlib import Path
import random
import subprocess as sp
import sys
import tempfile
import time


def relay():
    # Leave the client's stdin connected directly to upload-pack: v2 needs
    # several request/response rounds before the pack starts flowing.
    rate = int(os.environ["FORI_RATE"])
    total = 0
    last = time.monotonic_ns()
    with sp.Popen(
        [os.environ["FORI_SERVER"], "upload-pack", os.environ["FORI_SOURCE"]],
        stdout=sp.PIPE,
    ) as server:
        while data := os.read(server.stdout.fileno(), 16384):
            due = last + len(data) * 1_000_000_000 // rate
            delay = due - time.monotonic_ns()
            if delay > 0:
                time.sleep(delay / 1e9)
            pending = memoryview(data)
            while pending:
                sent = os.write(1, pending)
                pending = pending[sent:]
            last = time.monotonic_ns()
            total += len(data)
    if server.returncode:
        raise SystemExit(server.returncode)
    Path(os.environ["FORI_TAIL"]).write_text(f"{total} {last}")


def measure(args, root):
    import bench

    bench.A = args.a.resolve()
    candidate = args.b.resolve()
    bench.environment(root)
    repo = bench.fixture(args.size, root)
    target = "fetch-ssh-much"
    for _, _, _, _, command, save in bench.workloads(repo, root, [target]):
        # Add unique incompressible blobs after seeding the client. This is a
        # tail-latency fixture, not the ordinary bench panel's small text pack.
        rng = random.Random(8353)
        payload = repo / "payload"
        payload.mkdir()
        for i in range(args.mib * 16):
            (payload / str(i)).write_bytes(rng.randbytes(65536))
        bench.git("-C", repo, "add", "payload")
        bench.git("-C", repo, "commit", "-qm", "payload")
        bench.git("-C", repo, "repack", "-ad")
        tip = bench.git("-C", repo, "rev-parse", "HEAD")
        relay_script = Path(os.environ["GIT_SSH"])
        relay_script.write_text(
            '#!/bin/sh\nexec "$FORI_PYTHON" "$FORI_RELAY" --relay\n'
        )
        stamp = root / "last"
        os.environ.update(
            FORI_PYTHON=sys.executable,
            FORI_RELAY=str(Path(__file__).resolve()),
            FORI_RATE=str(args.rate),
            FORI_TAIL=str(stamp),
        )
        restore = save("client")
        for label, binary in [("git", bench.A), ("fori", candidate)]:
            restore()
            stamp.unlink(missing_ok=True)
            start = time.monotonic_ns()
            result = sp.run(
                command(binary), stdin=sp.DEVNULL, stdout=sp.DEVNULL, stderr=sp.PIPE
            )
            end = time.monotonic_ns()
            if result.returncode:
                raise RuntimeError((label, result.returncode, result.stderr[-1024:]))
            size, last = map(int, stamp.read_text().split())
            if (
                not start <= last <= end
                or bench.git("rev-parse", "refs/remotes/origin/main") != tip
            ):
                raise RuntimeError("bad timestamp or fetched tip")
            print(
                json.dumps(
                    dict(
                        client=label,
                        bytes=size,
                        bytes_per_second_limit=args.rate,
                        wall_ms=(end - start) / 1e6,
                        tail_ms=(end - last) / 1e6,
                    )
                ),
                flush=True,
            )


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--a", required=True, type=Path)
    p.add_argument("--b", required=True, type=Path)
    p.add_argument("--rate", type=int, default=10 * 1024 * 1024)
    p.add_argument("--mib", type=int, default=32)
    p.add_argument("--size", choices=["small", "middle"], default="middle")
    args = p.parse_args()
    if args.rate < 1 or not 1 <= args.mib <= 1024:
        p.error("positive rate and 1..1024 MiB required")
    original = Path.cwd()
    with tempfile.TemporaryDirectory() as tmp:
        try:
            measure(args, Path(tmp).resolve())
        finally:
            os.chdir(original)


if __name__ == "__main__":
    if sys.argv[1:] == ["--relay"]:
        relay()
    else:
        main()
