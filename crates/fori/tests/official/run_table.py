#!/usr/bin/env python3
"""Refresh one run above a frozen script/format table with failing TAP numbers."""
import argparse
from io import BytesIO
import json
from pathlib import Path
import re
import subprocess
import tempfile
import zipfile

from run import compare


BASELINE = '<!-- frozen comparison baseline -->'


def api(path, *flags):
    return subprocess.check_output(['gh', 'api', *flags, 'repos/{owner}/{repo}/actions/'+path])


def listing(run, key):
    pages = json.loads(api(f'runs/{run}/{key}?per_page=100', '--paginate', '--slurp'))
    return [item for page in pages for item in page[key]]


def previous(text):
    old = {}
    for line in text.splitlines():
        if not re.match(r'^\|t\d{4}-', line):
            continue
        script, kind, _, failed, _, _, numbers = line.split('|')[1:-1]
        cases = set(numbers.split(',')) if numbers else set()
        if len(cases) != int(failed) or (script, kind) in old:
            raise ValueError(f'invalid baseline: {script} {kind}')
        old[script, kind] = cases
    if not old:
        raise ValueError('no baseline rows')
    return old


def evaluate(run, jobs, artifacts, old, download=api):
    rows, new = {}, []
    parts = set()
    sha, = {job['head_sha'] for job in jobs}
    for job in jobs:
        match = re.fullmatch(r'compare \(([^,]+), (\d+), \d+\)', job['name'])
        if not match or job['conclusion'] not in ('success', 'failure'):
            continue
        kind, part = match.groups()
        name = f'official-{kind}-{part}'
        artifact, = (a for a in artifacts if a['name'] == name)
        source = artifact['workflow_run']
        if source['id'] != run or source['head_sha'] != sha or name in parts:
            raise ValueError(f'unexpected source: {name}')
        parts.add(name)
        with zipfile.ZipFile(BytesIO(download(f"artifacts/{artifact['id']}/zip"))) as archive:
            scripts = [n[:-5] for n in archive.namelist() if n.endswith('.sh.json')]
            if not scripts:
                raise ValueError(f'empty part: {name}')
            for script in scripts:
                row = json.loads(archive.read(script+'.json'))
                key = script, kind
                trace = zipfile.Path(archive, script+'.calls')
                if row['script'] != script or row['kind'] != kind or key in rows or not trace.exists():
                    raise ValueError(f'invalid row: {name} {script}')
                stats = compare(script, row['baseline'], row['candidate'], trace, {})
                fields = ('passed', 'failed', 'passed_by_fori_alone')
                if any(stats[k] != row[k] for k in fields):
                    raise ValueError(f'count mismatch: {name} {script}')
                cases = sorted((f['case'] for f in stats['findings']), key=int)
                rows[key] = [*(stats[k] for k in fields), f"{run} / {job['id']} / {part}", ','.join(cases)]
                for f in stats['findings']:
                    if f['case'] not in old.get(key, set()):
                        new.append((len(row['baseline']['cases']), script, kind, int(f['case']), f['title'], job['id']))
    if not parts:
        raise ValueError('no completed comparisons; table unchanged')
    passed, failed, alone = (sum(row[i] for row in rows.values()) for i in range(3))
    lines = [f'# Official run {run} at {sha}', '', f'{len(parts)} finished parts, {len(rows)} script-format rows.',
             f'{passed} passed, {failed} failed, {alone} passed by fori alone.', '',
             '## Possible regressions (shortest scripts first)', '']
    for _, script, kind, number, title, job in sorted(new):
        label = 'new coverage' if (script, kind) not in old else 'possible regression'
        lines.append(f'- {label}: {script} / {kind} / {number}: {title} (job {job})')
    if not new:
        lines.append('No new failures in finished parts.')
    print('\n'.join(lines))
    lines.extend(['', '|Script|Format|Passed|Failed|By fori alone|Run / job / shard|Failed cases|',
                  '|---|---|---:|---:|---:|---|---|'])
    for key, values in sorted(rows.items()):
        lines.append('|'+'|'.join(map(str, [*key, *values]))+'|')
    return '\n'.join(lines)+'\n\n'


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('run', type=int)
    parser.add_argument('table', type=Path)
    args = parser.parse_args()
    baseline = args.table.read_text().split(BASELINE, 1)[-1]
    result = evaluate(args.run, listing(args.run, 'jobs'), listing(args.run, 'artifacts'), previous(baseline))
    with tempfile.NamedTemporaryFile('w', dir=args.table.parent, delete=False) as tmp:
        tmp.write(result+BASELINE+baseline)
    Path(tmp.name).replace(args.table)
