#!/usr/bin/env python3
"""Join hosted sweep artifacts and reject missing results, not slow timings."""

import json
import math
from pathlib import Path
import sys

from many_worktrees import ROUNDS
from sweep import GRAPHS, ROWS, row_name

ARCHES = ('X64', 'ARM64')
SHARDS = 5
CALLS = 1000


def joined(root):
    timings, comparisons, errors = [], [], []

    def read(file):
        try:
            return json.loads(file.read_text())
        except (OSError, ValueError):
            errors.append(f'Missing or invalid result: {file}')
            return {}

    for arch in ARCHES:
        for shard in range(SHARDS):
            folder = root / f'sweep-{arch}-{shard}'
            counts = read(folder / 'real.json')
            keys = ('different', 'refused', 'timeout')
            if ((counts.get('seed'), counts.get('start'), counts.get('calls')) != (shard + 1, 0, CALLS)
                    or any(type(counts.get(k)) is not int or counts[k] < 0 for k in keys)
                    or sum(counts[k] for k in keys) > CALLS):
                errors.append(f'Invalid compatibility counts: {folder}')
            else:
                comparisons.append((arch, shard + 1, CALLS, *(counts[k] for k in keys)))
            groups = [('commands.json', [row_name(graph, row) for graph in GRAPHS for row in ROWS[shard::SHARDS]])]
            if shard < 2:
                trees = (20, 50)[shard]
                groups.append(('worktrees.json', [f'{trees} worktrees, cache={cache}: {label}'
                                                  for cache in ('false', 'true') for label in ROUNDS]))
            for name, expected in groups:
                rows = read(folder / name)
                if set(rows) != set(expected):
                    errors.append(f'Unexpected row set: {folder / name}')
                for label in expected:
                    if label not in rows:
                        continue
                    row = rows[label]
                    a, b = row['git'], row['fori']
                    arms = (b,) if a is None and name == 'worktrees.json' else (a, b)
                    if any(not isinstance(arm, list) or len(arm) != 3 or arm[0] <= 0 or
                           any(not math.isfinite(v) or v < 0 for v in arm) for arm in arms):
                        errors.append(f'Invalid timings: {folder / name}: {label}')
                        continue
                    ratio = a[0] / b[0] if a is not None else math.inf
                    timings.append((ratio, arch, label, a, b, row.get('exits')))
    return sorted(timings), comparisons, errors


def main(root):
    timings, comparisons, errors = joined(root)
    print('## Linux sweep\n\nMedians in ms; ratio = Git wall / fori wall. **Below 0.95** is informational.\n')
    print('| Arch | Operation | Git wall / user / system | fori wall / user / system | Ratio | Exit codes (Git / fori) |')
    print('| --- | --- | ---: | ---: | ---: | --- |')
    for ratio, arch, label, a, b, exits in timings:
        git, fori = (' / '.join(f'{v:.3f}' for v in arm) if arm is not None else 'missing' for arm in (a, b))
        speed = f'{ratio:.3f}×' if a is not None else '—'
        if ratio < 0.95:
            speed = f'**{speed}**'
        codes = ' / '.join(','.join(map(str, arm)) for arm in exits) if exits else '0 / 0'
        if a is None:
            codes = '— / 0'
        print(f'| {arch} | `{label}` | {git} | {fori} | {speed} | {codes} |')
    print('\n### Compatibility\n')
    print('| Arch | Seed | Calls | Different | Refused | Timed out |')
    print('| --- | --- | ---: | ---: | ---: | ---: |')
    for arch in ARCHES:
        for _, seed, *counts in (r for r in comparisons if r[0] == arch):
            print(f'| {arch} | {seed} | ' + ' | '.join(map(str, counts)) + ' |')
        total = (sum(r[i] for r in comparisons if r[0] == arch) for i in range(2, 6))
        print(f'| {arch} | **Total** | ' + ' | '.join(map(str, total)) + ' |')
    if errors:
        print('\n### Incomplete results\n')
        print('\n'.join(f'- {error}' for error in errors))
    return bool(errors)


if __name__ == '__main__':
    sys.exit(main(Path(sys.argv[1])))
