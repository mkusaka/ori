#!/usr/bin/env python3
"""Compare the review against live source, including repeated identical calls."""
import collections
import json
from pathlib import Path
import sys

from proofs import PROOFS
from unsafe_inventory import ROOT, entries

TABLE = Path(__file__).with_suffix('.tsv')
PROPERTIES = 'U08 U09 U10 U11 U12 U14 U15 U16'.split()
HEADER = 'property file function call precondition evidence established_by way replacement harness'.split()


def blocks():
    for path in sorted((ROOT / 'crates').rglob('*.rs')):
        parts = path.relative_to(ROOT / 'crates').parts
        if parts[0] == 'fori' or {'tests', 'examples', 'target', 'proofs'} & set(parts) or path.name.endswith('proofs.rs'):
            continue
        for entry in entries(path, with_source=True):
            if entry and entry[5] in PROPERTIES:
                file, function, kind, calls, evidence, prop, source = entry
                yield (prop, file, function, json.dumps(source, ensure_ascii=False)), calls, evidence


def main():
    header, *lines = TABLE.read_text().splitlines()
    if header.split('\t') != HEADER:
        sys.exit('bad review header')
    actual = collections.Counter(key for key, _, _ in blocks())
    harnesses = {(prop, name): uses for prop, tool, name, uses, _ in PROOFS if tool == 'kani'}
    reviewed = collections.Counter()
    counts = collections.Counter()
    ways = collections.Counter()
    linked = set()
    for number, line in enumerate(lines, 2):
        row = line.split('\t')
        if len(row) != len(HEADER) or not all(s.strip() for s in row) or row[7] not in ('1', '2', '3', '4', 'keep'):
            sys.exit(f'{TABLE}:{number}: incomplete review')
        if row[-1] != '-' and row[2] not in harnesses.get((row[0], row[-1]), set()):
            sys.exit(f'{TABLE}:{number}: unregistered harness or function')
        if row[-1] != '-':
            linked.add((row[0], row[-1]))
        ways[row[7]] += 1
        reviewed[tuple(row[:4])] += 1
        counts[row[0], 'review' if row[-1] == '-' else 'harness'] += 1
    for label, diff in [('missing', actual - reviewed), ('stale', reviewed - actual)]:
        for key, n in diff.items():
            print(label, n, *key, file=sys.stderr)
    if actual != reviewed:
        sys.exit(1)
    for prop, name in sorted(harnesses):
        if prop in PROPERTIES and name.startswith('wrapper::proofs::') and (prop, name) not in linked:
            sys.exit(f'{TABLE}: no block assigned to {name}')
    for prop in PROPERTIES:
        print(prop, counts[prop, 'review'], 'review,', counts[prop, 'harness'], 'harness')
    print(sum(counts.values()), 'blocks covered;', len(linked), 'distinct harnesses')
    print('PLAN:', ', '.join(f'{way}={ways[way]}' for way in ('1', '2', '3', '4', 'keep')))


if __name__ == '__main__':
    main()
