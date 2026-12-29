#!/usr/bin/env python3
"""Combine downloaded shares. Never infer a cause from a TAP title alone."""
import argparse
from collections import Counter
import json
from pathlib import Path
import sys

import plan
from run import compare, table

PRIORITY = ('wrong state', 'crash', 'review', 'wrong result', 'missing feature not refused',
            'time limit', 'wording')


def read_reviews(path):
    reviews = {}
    if path:
        for i, line in enumerate(path.read_text().splitlines(), 1):
            if not line or line.startswith('#'):
                continue
            kind, script, numbers, category, why = line.split('\t')
            if category not in PRIORITY or category == 'review' or not why.strip():
                raise ValueError(f'{path}:{i}: invalid review')
            for item in numbers.split(','):
                first, _, last = item.partition('-')
                for n in range(int(first), int(last or first) + 1):
                    key = kind, script, str(n)
                    if key in reviews:
                        raise ValueError(f'{path}:{i}: duplicate {key}')
                    reviews[key] = category, why
    return reviews


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('artifacts', type=Path)
    parser.add_argument('--reviews', type=Path)
    parser.add_argument('--whole', type=Path, metavar='BUILD', help='require exactly the selected script matrix')
    parser.add_argument('--scope', choices=plan.SCOPES, help='default: infer from results, full for legacy runs')
    parser.add_argument('--json', type=Path)
    args = parser.parse_args()
    reviews = read_reviews(args.reviews)
    seen = set()
    scopes = set()
    issues = []
    findings = []
    commands = []
    for path in sorted(args.artifacts.rglob('t????-*.sh.json')):
        row = json.loads(path.read_text())
        kind, script = row['kind'], row['script']
        key = kind, script
        scopes.add(row.get('scope', 'full'))
        if key in seen:
            raise ValueError(f'duplicate result: {key}')
        seen.add(key)
        if 'passed_by_fori_alone' not in row or 'reasons' not in row:
            # Older shares contain the same trace but predate the coverage fields.
            trace = path.with_suffix('.calls')
            if not trace.is_file():
                parser.error(f'cannot reconstruct client coverage without {trace}')
            stats = compare(script, row['baseline'], row['candidate'], trace, {})
            if stats['commands'] != row['commands']:
                parser.error(f'trace does not match call counts: {trace}')
            row.update({k: stats[k] for k in ('passed_by_fori_alone', 'reasons')})
        commands.append({k: row[k] for k in ('commands', 'passed', 'failed', 'passed_by_fori_alone', 'reasons')})
        for side in ('baseline', 'candidate'):
            run = row[side]
            if run['timeout'] or run['plan'] != len(run['cases']):
                issues.append([kind, script, side, 'timeout' if run['timeout'] else 'incomplete'])
        for f in row['findings']:
            n = f['case']
            review = reviews.pop((kind, script, n), None)
            if review:
                f['category'], f['reason'] = review
            findings.append(dict(kind=kind, script=script, **f, alerts=row['alerts'].pop(n, [])))
        for n, alerts in row['alerts'].items():
            issues.append([kind, script, n, alerts])
    if not seen:
        parser.error('no results')
    if args.whole:
        if not args.scope and (len(scopes) != 1 or not scopes.issubset(plan.SCOPES)):
            parser.error('mixed or unknown run scopes')
        scope = args.scope or scopes.pop()
        expected = {(k, s) for k in plan.KINDS for s in plan.scripts(args.whole, k, scope)}
        if not expected:
            parser.error('no reference scripts')
        for key in sorted(expected - seen):
            issues.append([*key, 'missing result'])
        for key in sorted(seen - expected):
            issues.append([*key, 'outside scope'])
    for key in reviews:
        issues.append([*key, 'unmatched review'])
    findings.sort(key=lambda f: (PRIORITY.index(f['category']), f['script'], int(f['case']), f['kind']))
    counts = Counter(f['category'] for f in findings)
    summary, totals = table(commands)
    if args.json:
        args.json.write_text(json.dumps(dict(scripts=len(seen), counts=counts, issues=issues,
                                             findings=findings, commands=totals, **summary))+'\n')
    print('Scripts by kind:', dict(Counter(kind for kind, script in seen)))
    print('Findings:', dict(counts), 'other alerts or gaps:', len(issues))
    for issue in issues[:10]:
        print(str(issue)[:300])
    return int(bool(issues or counts['review']))


if __name__ == '__main__':
    sys.exit(main())
