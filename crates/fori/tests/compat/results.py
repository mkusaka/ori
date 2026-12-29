"""Check a compatibility result against the scenario registry of the tested revision."""
import argparse
from collections import Counter
import json
from pathlib import Path
import re
import zipfile

from run import cases, files_only_gap, KINDS


def load(path):
    if path.suffix != '.zip':
        return json.loads(path.read_bytes())
    with zipfile.ZipFile(path) as archive:
        if archive.namelist().count('run.json') != 1:
            raise ValueError('expected exactly one run.json')
        return json.loads(archive.read('run.json'))


def review(rows, kind, pattern='', *, self_test=False):
    pending = {name for name in cases if re.search(pattern, name)}
    if not pending or not isinstance(rows, list):
        raise ValueError('expected a nonempty scenario selection and a result list')
    counts = Counter()
    steps = 0
    for row in rows:
        name = row['scenario']
        if row['kind'] != kind or name not in pending:
            raise ValueError(f'{name}: wrong kind, duplicate or unplanned scenario')
        pending.remove(name)
        result = row['result']
        if result not in ('equal', 'equal, other wording', 'not supported', 'not exercised', 'different', 'failed'):
            raise ValueError(f'{name}: unknown result')
        n = row['steps']
        if type(n) is not int or n < 0 or (result == 'not exercised' and n):
            raise ValueError(f'{name}: invalid step count')
        steps += n
        counts[result] += 1
        if result in ('failed', 'different'):
            continue  # A failed fixture may not have reached both checks.
        if result == 'not exercised':
            if not files_only_gap(kind, name):
                raise ValueError(f'{name}: unexpected empty scenario')
        elif not n:
            raise ValueError(f'{name}: no paired command')
        checks = row['fsck']
        for side in ('upstream', 'candidate'):
            check = checks.get(side, {})
            if (type(check.get('exit')) is not int or check['exit'] < 0
                    or not all(isinstance(check.get(k), str) for k in ('stdout', 'stderr'))):
                raise ValueError(f'{name}: missing or invalid {side} fsck')
        if result == 'not supported':
            if self_test:
                raise ValueError(f'{name}: unexpected refusal in Git self-comparison')
        elif checks['upstream'] != checks['candidate']:
            raise ValueError(f'{name}: fsck findings differ')
    if pending:
        raise ValueError(f'{len(pending)} missing scenarios; first: {min(pending)}')
    print(f'### {kind}: {len(rows)} scenarios, {steps} paired commands')
    print(dict(counts))
    return int(bool(counts['different'] or counts['failed']))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('path', type=Path)
    parser.add_argument('kind', choices=KINDS)
    parser.add_argument('--filter', default='')
    parser.add_argument('--self-test', action='store_true')
    args = parser.parse_args()
    raise SystemExit(review(load(args.path), args.kind, args.filter, self_test=args.self_test))
