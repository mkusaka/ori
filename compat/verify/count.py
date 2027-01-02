#!/usr/bin/env python3
"""Puts the results of run.py together.

    count.py --total LIST FILE...      each item of LIST (as run.py --list prints it) has one result, the expected one
    count.py --compare A B             two runs of the same items have the same results and messages
    count.py --costs OUT FILE...       writes the time, memory and files of each item for run.py (--share and --changed)

FILE, A and B are results of run.py, or directories with such files in them.
"""

import sys
from collections import Counter
from pathlib import Path

import proofs
import run


def rows(path, *, current=False):
    path = Path(path)
    for file in sorted(path.rglob("*.tsv")) if path.is_dir() else [path]:
        lines = file.read_text().splitlines()
        if current and (not lines or lines[0] != run.RESULT_HEADER):
            sys.exit(f'Invalid proof results header: {file}')
        for line in lines[1:]:
            name, *rest = line.split("\t")
            yield name, rest


def accepted(item, rest):
    # Recheck downloaded verdicts against this plan. An older runner could
    # mark a mixed Verus failure 'ok' despite a solver limit in the log.
    if item is None or len(rest) != 5:
        return False
    status, text = rest[:2]
    if not status.startswith('ok '):
        return False
    _, tool, _, _, control = item
    if tool in ('kani', 'kani-file'):
        # Kani messages can contain the delimiter. Leave diagnostic matching
        # to the runner, which has the individual CBMC checks.
        if control:
            return status == 'ok failed'
        return status == 'ok proved' and not text
    messages = text.split('; ') if text else []
    return (tool != 'verus' or not control or run.refuted(messages)) and run.expected(status[3:], messages, control, tool)


def main():
    match sys.argv[1:]:
        case ["--total", want, *files]:
            want = Path(want).read_text().splitlines()
            try:
                found = [row for file in files for row in rows(file, current=True)]
            except FileNotFoundError as error:
                sys.exit(f"Missing proof results: {error.filename}. Check share uploads; the total is incomplete.")
            names = Counter(name for name, _ in found)
            plan = run.items_of(proofs.PROOFS)
            bad = []
            for name, rest in found:
                if not accepted(plan.get(name), rest):
                    detail = ' '.join(rest[:2]) if len(rest) == 5 else 'incomplete row'
                    bad.append(f'{name}: rejected result: {detail}')
            bad += [f'{name}: {count} requests' for name, count in Counter(want).items() if count != 1]
            bad += [f'{name}: {names[name]} results' for name in want if names[name] != 1]
            bad += [f'{name}: not asked for' for name in sorted(names.keys() - set(want))]
            controls = sum("-control" in name for name in want)
            tests = sum(plan[name][1] == 'miri' and not plan[name][4] for name in want if name in plan)
            tested = f", {tests} test run{'s' if tests != 1 else ''}" if tests else ""
            print(f"{len(want)} items: {len(want) - controls - tests} proofs{tested}, {controls} controls; "
                  f"{len(bad)} without the expected result")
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
