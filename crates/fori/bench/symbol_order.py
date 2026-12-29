"""Train a linker order on tiny commands, independently of the measured fixture."""

import argparse
from collections import Counter
import os
from pathlib import Path
import subprocess as sp
import tempfile

import bench
from startup import COMMANDS

TRAIN = ("version", "head", "branch", "log-1")


def addresses(lines):
    result = {}
    for line in lines:
        fields = line.split()
        if len(fields) == 3 and fields[1] in ("t", "T"):
            result[fields[2]] = int(fields[0], 16)
    return result


def ordering(symbols, profiles):
    # Keep existing neighbours together within a frequency band. Count a
    # function at most once per command even when it spans many source files.
    hits = Counter()
    for lines in profiles:
        hits.update(
            {s[3:].strip() for s in lines if s.startswith("fn=")} & symbols.keys()
        )
    return sorted(hits, key=lambda s: (-hits[s], symbols[s], s))


def train(binary, root):
    bench.TINY = True
    bench.environment(root)
    bench.fixture("small", root)
    for label in TRAIN:
        args = COMMANDS[label].split()
        expected = sp.run([bench.A, *args], check=True, capture_output=True)
        profile = root / (label + ".cg")
        command = [
            "valgrind",
            "--quiet",
            "--tool=cachegrind",
            "--demangle=no",
            f"--log-file={root / (label + '.log')}",
            f"--cachegrind-out-file={profile}",
            binary,
            *args,
        ]
        actual = sp.run(command, check=True, capture_output=True)
        if (expected.stdout, expected.stderr) != (actual.stdout, actual.stderr):
            raise RuntimeError(f"{label}: training output differs")
        yield profile.read_text(errors="replace").splitlines()


def check_order(symbols, names, verify):
    if len(names) != len(set(names)):
        raise RuntimeError("duplicate symbols in order file")
    positions = [symbols[name] for name in names if name in symbols]
    pages = {addr // 4096 for addr in positions}
    matched = len(positions)
    print(f"Hot symbol starts: {matched}/{len(names)} on {len(pages)} 4 KiB pages")
    if matched < 100 or matched < 0.9 * len(names):
        raise RuntimeError("not enough matching symbols for a layout comparison")
    if verify:
        inversions = sum(a > b for a, b in zip(positions, positions[1:]))
        if inversions > matched // 10:
            raise RuntimeError("variant did not follow symbol order")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--order", type=Path, required=True)
    parser.add_argument("--verify", action="store_true")
    args = parser.parse_args()
    binary = args.binary.resolve()
    order = args.order.resolve()
    symbols = addresses(sp.check_output(["nm", "-n", binary], text=True).splitlines())
    if args.verify:
        names = order.read_text().splitlines()
    else:
        bench.A = Path(os.environ["FORI_GIT"]).resolve()
        here = Path.cwd()
        with tempfile.TemporaryDirectory() as temp:
            try:
                names = ordering(symbols, train(binary, Path(temp)))
            finally:
                os.chdir(here)
        order.write_text("".join(name + "\n" for name in names))
    check_order(symbols, names, args.verify)


if __name__ == "__main__":
    main()
