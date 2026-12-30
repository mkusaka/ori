"""Reconcile complete mixed-sequence trials and compare recovery actions by exact site."""
import argparse
from collections import Counter
import hashlib
from io import BytesIO
from itertools import product
import json
from pathlib import Path
import re
from zipfile import BadZipFile, ZipFile
import zlib


KINDS = ('sha1-files', 'sha1-reftable', 'sha256-files', 'sha256-reftable')
CASES = ('detach', 'rebase', 'apply', 'am', 'cherry-pick', 'revert')
TRIALS = tuple(product(KINDS, CASES, ('GF', 'FG')))
REFUSALS = {'foreign-lock', 'unverified-progress', 'attached-branch', 'moved-branch',
            'missing-head-name', 'incomplete-mail-count', 'incomplete-abort-safety'}


def require(ok, message):
    if not ok:
        raise ValueError(message)


def unique(pairs):
    result = dict(pairs)
    require(len(result) == len(pairs), 'duplicate JSON key')
    return result


def verdict(values, reason, action):
    require(isinstance(values, list) and len(values) in (2, 5), 'wrong control shape')
    git, native = values[:2]
    require(all(type(n) is int and 0 <= n <= 255 for n in (git, native)), 'invalid recovery status')
    if len(values) == 2:
        require(git == native and reason is None, 'contradictory short control')
        return 'equal'
    delta, left, right = values[2:]
    require(all(isinstance(s, str) for s in (delta, left, right)), 'invalid recovery difference')
    if reason is None:
        return 'unclassified'
    if reason in REFUSALS:
        require(native, 'refusal reported as success')
        if reason in ('missing-head-name', 'incomplete-abort-safety'):
            require(git, 'expected Git refusal')
        if reason == 'unverified-progress':
            require(action == 'continue', 'unexpected progress check')
        if reason == 'incomplete-mail-count':
            require(action in ('abort', 'quit', 'skip'), 'unexpected mail count check')
    else:
        parts = reason.split('+')
        expected = [k for k in ('stat/TREE', 'AUTO_MERGE', 'same-tip-log') if k in parts]
        expected.extend(['unreachable-tree'] * parts.count('unreachable-tree'))
        require(git == native and delta and parts == expected, 'unknown or contradictory classification')
    return reason


def trace(lines, trial):
    _, case, producer = trial
    actions = ['continue', 'abort', 'quit', 'skip']
    if case in ('detach', 'rebase'):
        actions.append('edit-todo')
    results = {}
    sites = 0
    for phase in (('start',) if case == 'detach' else ('start', 'abort', 'continue')):
        key = [case, producer, phase]
        line = next(lines, None)
        require(line, f'missing {phase} baseline; check producer stderr')
        header = json.loads(line, object_pairs_hook=unique)
        require(header.keys() == {'case', 'writes'} and header['case'] == key, f'expected {phase} baseline')
        require(isinstance(header['writes'], list) and header['writes'], 'empty baseline')
        for n, event in enumerate(header['writes'], 1):
            require(isinstance(event, list) and len(event) == 2 and type(event[0]) is int and event[0] == n
                    and isinstance(event[1], str) and event[1], f'invalid {phase} write {n}')
            for fault in ('error', 'kill'):
                site = (*trial, phase, n, event[1], fault)
                line = next(lines, None)
                require(line, f'missing {phase} write {n} {fault}')
                row = json.loads(line, object_pairs_hook=unique)
                require(row['case'] == key and row['site'] == list(site[-3:]) and type(row['site'][0]) is int,
                        f'wrong {phase} write {n} {fault}')
                sites += 1
                if 'error' in row:
                    require(row.keys() == {'case', 'site', 'error'} and isinstance(row['error'], str) and row['error'],
                            'invalid exception')
                    results[site + ('exception',)] = 'exception'
                    continue
                require(row.keys() == {'case', 'site', 'producer', 'controls', 'classified'}, 'wrong trial shape')
                status = row['producer']
                # A killed child can be reported through its surviving parent.
                require(type(status) is int and (0 <= status <= 255 and status != 125 or fault == 'kill' and status == -9),
                        'invalid producer status')
                controls, classified = row['controls'], row['classified']
                require(controls.keys() == set(actions) and classified.keys() <= controls.keys(), 'wrong actions')
                require(all(isinstance(v, str) and v for v in classified.values()), 'empty reason')
                for action, values in controls.items():
                    results[site + (action,)] = verdict(values, classified.get(action), action)
    require(next(lines, None) is None, 'extra sequence rows')
    return sites, results


def legacy(path):
    # Before grouping, each job printed one trace with a GitHub timestamp prefix.
    with path.open('rb') as stream:
        for line in stream:
            if line[29:30] == b'{':
                yield line[29:]


def archive(path, item):
    limit = 12 << 20
    with path.open('rb') as stream:
        data = stream.read(limit + 1)
    require(len(data) <= limit and 'sha256:' + hashlib.sha256(data).hexdigest() == item['digest'],
            'wrong trace digest or size')
    with ZipFile(BytesIO(data)) as z:
        require(sorted(z.namelist()) in (['sequence.jsonl'], ['sequence.jsonl', 'sequence.stderr']),
                'expected one trace and optional producer stderr')
        require(z.getinfo('sequence.jsonl').file_size <= 64 << 20, 'oversized trace')
        with z.open('sequence.jsonl') as stream:
            yield from stream


def inventory(directory):
    snapshot = json.loads((directory/'jobs.json').read_bytes(), object_pairs_hook=unique)
    jobs = snapshot['jobs']
    require(jobs and len(jobs) == snapshot['total_count'] == len({j['id'] for j in jobs}),
            'incomplete or duplicate jobs')
    require(directory.name.isdecimal(), 'expected numeric run directory')
    sha = jobs[0]['head_sha']
    require(re.fullmatch('[0-9a-f]{40}', sha), 'invalid head')
    trials = {}
    for job in jobs:
        require(job['head_sha'] == sha and str(job['run_id']) == directory.name and job['run_attempt'] == 1,
                'wrong run, revision or attempt')
        match = re.fullmatch(r'sequence \(([^,]+), ([^,]+), (GF|FG)\)', job['name'])
        if match:
            trial = match.groups()
            require(trial in TRIALS and trial not in trials, 'duplicate or unknown sequence job')
            trials[trial] = legacy(directory/f"{int(job['id'])}.log"), job['conclusion']
    if trials:
        require(not any(j['name'].startswith('sequence shard ') for j in jobs), 'mixed trial formats')
        return sha, trials
    snapshot = json.loads((directory/'artifacts.json').read_bytes(), object_pairs_hook=unique)
    require(len(snapshot['artifacts']) == snapshot['total_count'], 'incomplete manifest')
    steps = {}
    for job in jobs:
        if not job['name'].startswith('sequence shard '):
            continue
        for step in job['steps']:
            trial = tuple(step['name'].split())
            if trial in TRIALS:
                require(trial not in steps, 'duplicate sequence step')
                steps[trial] = step['conclusion']
    names = {'sequence-' + '-'.join(t): t for t in TRIALS}
    for item in snapshot['artifacts']:
        name = item['name']
        if not name.startswith('sequence-') or name == 'sequence-tools':
            continue
        run = item['workflow_run']
        require(run['head_sha'] == sha and str(run['id']) == directory.name, 'wrong artifact revision or run')
        require(name in names and names[name] not in trials, 'unexpected or repeated sequence archive')
        trial = names[name]
        trials[trial] = archive(directory/(name + '.zip'), item), steps.get(trial)
    return sha, trials


def review(directory):
    sha, trials = inventory(directory)
    verified = sites = 0
    outcomes = {}
    for trial in TRIALS:
        if trial not in trials:
            print(*trial, 'missing')
            continue
        lines, conclusion = trials[trial]
        try:
            count, rows = trace(lines, trial)
            counts = Counter(rows.values())
            failed = counts['unclassified'] + counts['exception']
            print(*trial, count, 'sites, unclassified', counts['unclassified'], 'exceptions', counts['exception'])
            require(conclusion == ('failure' if failed else 'success'), 'missing or contradictory step verdict')
        except (OSError, BadZipFile, EOFError, ValueError, KeyError, TypeError, AttributeError, RuntimeError, zlib.error) as error:
            print(*trial, 'incomplete:', error)
            continue
        finally:
            lines.close()
        verified += 1
        sites += count
        outcomes.update(rows)
    counts = Counter(outcomes.values())
    print(directory.name, sha, f'{verified}/{len(TRIALS)} traces, {sites} sites', dict(counts))
    return outcomes, verified == len(TRIALS)


def changes(before, after):
    counts = Counter()
    for key in before.keys() | after.keys():
        old, new = before.get(key), after.get(key)
        if old == 'unclassified':
            counts['no later action' if new is None else 'later ' + new] += 1
        elif new == 'unclassified':
            counts['no earlier action' if old is None else 'previously ' + old] += 1
    return counts


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory', type=Path)
    parser.add_argument('--before', type=Path)
    args = parser.parse_args()
    try:
        current, complete = review(args.directory)
        if args.before:
            previous, full = review(args.before)
            print('unclassified changes', dict(changes(previous, current)))
            complete &= full
        raise SystemExit(not complete or any(v in ('unclassified', 'exception') for v in current.values()))
    except (ValueError, OSError, KeyError, TypeError, AttributeError) as exc:
        parser.error(str(exc))
