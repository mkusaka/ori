#!/usr/bin/env python3
"""Refresh one run above a frozen script/format table with failing TAP numbers."""
import argparse
from collections import Counter
import hashlib
from io import BytesIO
import json
from pathlib import Path
import re
import subprocess
import tempfile
import zipfile

from plan import KINDS
from run import recount, tap_issues


BASELINE = '<!-- frozen comparison baseline -->'


def api(path, *flags):
    return subprocess.check_output(['gh', 'api', *flags, 'repos/{owner}/{repo}/actions/'+path])


def listing(run, key, cache=None):
    if cache:
        page = json.loads((cache / (key+'.json')).read_bytes())
        if len(page[key]) != page['total_count']:
            raise ValueError(f'incomplete cached {key}')
        return page[key]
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


def evaluate(run, jobs, artifacts, old, download=api, *, cache=None):
    rows, new, issues = {}, [], []
    fallback = paired_again = not_compared = 0
    parts = set()
    outcomes = Counter()
    missing = 0
    sha, = {job['head_sha'] for job in jobs}
    for job in jobs:
        match = re.fullmatch(r'compare \(([^,]+), (\d+), \d+\)', job['name'])
        if not match or job['conclusion'] not in ('success', 'failure'):
            continue
        kind, part = match.groups()
        if kind not in KINDS or job.get('run_id', run) != run:
            raise ValueError(f"unexpected job: {job['id']}")
        name = f'official-{kind}-{part}'
        artifact, = (a for a in artifacts if a['name'] == name)
        source = artifact['workflow_run']
        if source['id'] != run or source['head_sha'] != sha or name in parts:
            raise ValueError(f'unexpected source: {name}')
        parts.add(name)
        data = (cache / (name+'.zip')).read_bytes() if cache else download(f"artifacts/{artifact['id']}/zip")
        # Part names repeat across runs. Check the actual bytes before crediting a cached result.
        if artifact.get('digest') and artifact['digest'] != 'sha256:'+hashlib.sha256(data).hexdigest():
            raise ValueError(f'archive digest mismatch: {name}')
        with zipfile.ZipFile(BytesIO(data)) as archive:
            members = archive.namelist()
            if len(set(members)) != len(members):
                raise ValueError(f'duplicate archive member: {name}')
            scripts = [n[:-5] for n in members if n.endswith('.sh.json')]
            if not scripts:
                raise ValueError(f'empty part: {name}')
            for script in scripts:
                row = json.loads(archive.read(script+'.json'))
                key = script, kind
                trace = zipfile.Path(archive, script+'.calls')
                if (row['script'] != script or row['kind'] != kind or key in rows or not trace.exists() or
                        'passed_by_fori_alone' not in row):
                    raise ValueError(f'invalid row: {name} {script}')
                stats = recount(row, trace)
                fields = ('passed', 'failed', 'passed_by_fori_alone')
                fallback += stats['passed_with_fallback']
                outcomes.update(f['status'] for f in stats['findings'])
                missing += len(row['baseline']['cases'].keys() - row['candidate']['cases'].keys())
                for side, why in tap_issues(row):
                    issues.append(f"{script} / {kind} / {side}: {why} (job {job['id']})")
                for number, alerts in stats['alerts'].items():
                    flags = ', '.join(sorted({reason for _, reason, _ in alerts}))
                    issues.append(f"{script} / {kind} / {number or 'startup'}: {flags} (job {job['id']})")
                cases = sorted((f['case'] for f in stats['findings']), key=int)
                for number in old.get(key, set()).difference(cases):
                    if all(row[side]['cases'].get(number, {}).get('status') == 'pass'
                           for side in ('baseline', 'candidate')):
                        paired_again += 1
                    else:
                        not_compared += 1
                        issues.append(f"{script} / {kind} / {number}: previous failure not compared (job {job['id']})")
                rows[key] = [*(stats[k] for k in fields), f"{run} / {job['id']} / {part}", ','.join(cases)]
                for f in stats['findings']:
                    if f['case'] not in old.get(key, set()):
                        new.append((len(row['baseline']['cases']), script, kind, int(f['case']), f['title'], job['id'],
                                    f['status']))
    if not parts:
        raise ValueError('no completed comparisons; table unchanged')
    passed, failed, alone = (sum(row[i] for row in rows.values()) for i in range(3))
    lines = [f'# Official run {run} at {sha}', '', f'{len(parts)} finished parts, {len(rows)} script-format rows.',
             f'{passed} passed, {failed} failed, {alone} passed by fori alone.',
             f'{fallback} passed with explicit unsupported fallback.',
             f'Non-passes by candidate status: {dict(sorted(outcomes.items()))}.',
             f'{missing} missing candidate cases across all baseline statuses; '
             f'{outcomes["missing"]} included in the failed total.',
             f'Previous failures in these rows: {paired_again} now pass on both clients, '
             f'{not_compared} no longer compared.', '']
    if issues:
        lines.extend(['## Incomplete scripts and wrapper alerts', ''])
        lines.extend('- '+issue for issue in sorted(issues))
        lines.append('')
    lines.extend(['## Possible regressions (shortest scripts first)', ''])
    for _, script, kind, number, title, job, status in sorted(new):
        label = 'new script/format' if (script, kind) not in old else 'possible regression'
        lines.append(f'- {label} ({status}): {script} / {kind} / {number}: {title} (job {job})')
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
    parser.add_argument('--cache', type=Path, help='read only local run metadata and archives, without gh')
    args = parser.parse_args()
    baseline = args.table.read_text().split(BASELINE, 1)[-1]
    jobs = listing(args.run, 'jobs', args.cache)
    artifacts = listing(args.run, 'artifacts', args.cache)
    result = evaluate(args.run, jobs, artifacts, previous(baseline), cache=args.cache)
    with tempfile.NamedTemporaryFile('w', dir=args.table.parent, delete=False) as tmp:
        tmp.write(result+BASELINE+baseline)
    Path(tmp.name).replace(args.table)
