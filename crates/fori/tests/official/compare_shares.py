"""Check official evidence across two shard layouts without downloading or extracting it."""
import argparse
from collections import Counter, namedtuple
from pathlib import Path
import re
import zipfile

import plan
from replay import rows
from run import TAP, compare, parse

Evidence = namedtuple('Evidence', 'baseline candidate alerts has_calls')


def verify(row, archive):
    script = row['script']
    for side in ('baseline', 'candidate'):
        result = row[side]
        text = archive.read(f'{script}.{side}.tap').decode(errors='replace')
        cases = parse(text)
        if len(cases) != sum(bool(TAP.match(line)) for line in text.splitlines()):
            raise ValueError(f'duplicate TAP number: {script} {side}')
        match = re.search(r'^1\.\.(\d+)', text, re.M)
        if cases != result['cases'] or result['plan'] != (int(match[1]) if match else None):
            raise ValueError(f'TAP mismatch: {script} {side}')
    trace = zipfile.Path(archive, script + '.calls')
    if not trace.exists():
        raise ValueError(f'missing trace: {script}')
    stats = compare(script, row['baseline'], row['candidate'], trace, {})
    for field in ('commands', 'alerts', 'passed', 'failed', 'passed_by_fori_alone'):
        if stats[field] != row[field]:
            raise ValueError(f'{field} mismatch: {script}')


def inventory(scope, directory, expected):
    evidence = {}
    totals = Counter()
    for key, row, archive in rows(scope, directory):
        if key not in expected:
            raise ValueError(f'unplanned result: {key}')
        verify(row, archive)
        # Keep alerts by case and disposition, not potentially variable argument text.
        alerts = Counter((number, cmd, reason) for number, records in row['alerts'].items()
                         for cmd, reason, _ in records)
        totals['alerts'] += sum(alerts.values())
        for field in ('passed', 'failed', 'passed_by_fori_alone'):
            totals[field] += row[field]
        for side in ('baseline', 'candidate'):
            totals[side] += len(row[side]['cases'])
        evidence[key] = Evidence(row['baseline'], row['candidate'], alerts, bool(row['commands']))
    missing = expected - evidence.keys()
    if missing:
        raise ValueError(f'{len(missing)} missing results; first: {min(missing)}')
    print(directory.name, len(evidence), 'script-format pairs', dict(totals))
    return evidence


def compare_shares(build, scope, previous, current):
    expected = {(kind, script) for kind in plan.KINDS for script in plan.scripts(build, kind, scope)}
    if not expected:
        raise ValueError('empty script selection')
    old = inventory(scope, previous, expected)
    new = inventory(scope, current, expected)
    changes = Counter()
    review = False
    for key in sorted(expected):
        prior, latest = old[key], new[key]
        reference = latest.baseline['cases'].keys()
        candidate = latest.candidate['cases'].keys()
        absent = reference - candidate
        if absent:
            print(*key, 'missing candidate cases:', *sorted(absent, key=int))
            review = True
        if candidate - reference:
            print(*key, 'candidate-only cases:', *sorted(candidate - reference, key=int))
            review = True
        for side in ('baseline', 'candidate'):
            before, after = getattr(prior, side), getattr(latest, side)
            left, right = before['cases'], after['cases']
            if (after['timeout'] or after['plan'] != len(right)
                    or right.keys() != {str(n) for n in range(1, len(right) + 1)}):
                print(*key, side, 'incomplete or timed out', len(right), '/', after['plan'])
                review = True
            for n in sorted(left.keys() | right.keys(), key=int):
                a = left.get(n, {}).get('status', 'missing')
                b = right.get(n, {}).get('status', 'missing')
                if a != b:
                    print(*key, n, side, a, '->', b)
                    changes[f'{side} {a} -> {b}'] += 1
                    if side == 'baseline' or b != 'pass':
                        review = True
                if n in left and n in right and left[n]['title'] != right[n]['title']:
                    changes[f'{side} title changes'] += 1
        if prior.has_calls and not latest.has_calls:
            print(*key, 'lost all calls')
            review = True
        for alert, count in (latest.alerts - prior.alerts).items():
            print(*key, 'new alert', *alert, count)
            review = True
    print('Changes:', dict(changes))
    return int(review)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('build', type=Path)
    parser.add_argument('scope', choices=plan.SCOPES)
    parser.add_argument('previous', type=Path)
    parser.add_argument('current', type=Path)
    args = parser.parse_args()
    try:
        raise SystemExit(compare_shares(args.build, args.scope, args.previous, args.current))
    except (KeyError, ValueError, OSError, zipfile.BadZipFile) as error:
        parser.error(str(error))
