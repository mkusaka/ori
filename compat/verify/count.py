#!/usr/bin/env python3
"""Puts the results of run.py together.

    count.py --total LIST FILE...      each item of LIST (as run.py --list prints it) has one result, the expected one
    count.py --compare A B             two runs of the same items have the same results and messages
    count.py --costs OUT FILE...       writes the time, memory and files of each item for run.py (--share and --changed)

FILE, A and B are results of run.py, or directories with such files in them.
"""

import sys
from pathlib import Path


def rows(path):
    path = Path(path)
    for file in sorted(path.rglob("*.tsv")) if path.is_dir() else [path]:
        for line in file.read_text().splitlines()[1:]:
            name, *rest = line.split("\t")
            yield name, rest


def main():
    match sys.argv[1:]:
        case ["--total", want, *files]:
            want = Path(want).read_text().splitlines()
            try:
                found = [row for file in files for row in rows(file)]
            except FileNotFoundError as error:
                sys.exit(f"Missing proof results: {error.filename}. Check share uploads; the total is incomplete.")
            names = [name for name, _ in found]
            bad = [f"{name}: {rest[0]} {rest[1]}" for name, rest in found if not rest[0].startswith("ok ")]
            bad += [f"{name}: {names.count(name)} results" for name in want if names.count(name) != 1]
            bad += [f"{name}: not asked for" for name in names if name not in want]
            controls = sum("-control" in name for name in want)
            print(f"{len(want)} items: {len(want) - controls} proofs, {controls} controls; {len(bad)} without the expected result")
        case ["--compare", a, b]:
            a, b = dict(rows(a)), dict(rows(b))
            bad = [f"{name}: only in one of them" for name in sorted(a.keys() ^ b.keys())]
            both = sorted(a.keys() & b.keys())
            bad += [f"{name}: {a[name][:2]} and {b[name][:2]}" for name in both if a[name][:2] != b[name][:2]]
            print(f"{len(both)} items in both, {len(bad)} differences")
        case ["--costs", out, *files]:
            found = {name: rest[2:] for file in files for name, rest in rows(file) if rest[0].startswith("ok ")}
            Path(out).write_text("item\tseconds\tGB\tfiles\n" + "".join("\t".join([name, *found[name]]) + "\n" for name in sorted(found)))
            return
        case _:
            sys.exit(__doc__)
    print("\n".join(bad))
    sys.exit(bool(bad))


main()
