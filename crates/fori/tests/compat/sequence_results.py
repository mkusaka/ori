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
MAC_CASES = ('detach', 'rebase', 'cherry-pick', 'revert')
MAC_TRIALS = tuple(t for t in TRIALS if t[1] in MAC_CASES)
RESTORE = 'Run bash crates/fori/ci/transfer.sh restore-sequence clients.tar'
KEEPS_TOTAL = 'keeps the original total'
# After --edit-todo Fori counts at once; Git at the next --continue.
COUNTS_EDIT = 'counts the edited total at once'
REBASE = 'repo/.git/rebase-merge/'
DONE_LOCK = '.git/rebase-merge/done.lock'
# Match the saved native diagnostic, not just the producer's classification.
REFUSALS = {
    KEEPS_TOTAL: ('error: you have staged changes',),
    'foreign-lock': ('Before retrying',),
    'unverified-progress': ('cannot verify the pending pick', 'index matches the', 'unfinished pick',
                            'incomplete rebase todo'),
    'attached-branch': ('branch changed during rebase',),
    'moved-branch': ('am after moving HEAD',),
    'missing-head-name': ('invalid rebase head-name',),
    'incomplete-mail-count': ('Needed a single revision',),
    'incomplete-abort-safety': ('malformed object name',),
}


def require(ok, message):
    if not ok:
        raise ValueError(message)


def unique(pairs):
    result = dict(pairs)
    require(len(result) == len(pairs), 'duplicate JSON key')
    return result


def first_done(kind, key, site, writes):
    n = 19 if kind.endswith('-reftable') else 18
    return (kind in KINDS and key == ['rebase', 'FG', 'start']
            and tuple(site) == (n, DONE_LOCK, 'error')
            and not any(path == DONE_LOCK for _, path in writes[:n-1]))


def counted_total(before, left, right):
    """Only the total differs: Git kept the one from before the edit, Fori counted the edit."""
    end = REBASE+'end'
    if end not in right:
        return False
    commands = sum(bool(line.strip()) and not line.startswith(b'#')
                   for name in ('done', 'git-rebase-todo')
                   for line in right.get(REBASE+name, (0, b''))[1].splitlines())
    expected = {k: v for k, v in right.items() if k != end}
    if end in before:
        expected[end] = before[end]
    return right[end][1] == b'%d\n' % commands and left == expected


def check_total(row):
    # The live reader checks the entire snapshot and aborts the refused checkout.
    # A first-difference string alone is never evidence for the classification.
    controls = row['controls']
    delta = r"/'repo/.git/rebase-merge/end'[1] byte 0: b'2\n' != b'3\n'"
    progress = controls['continue']
    require(row['producer'] == 128 and isinstance(progress, list) and len(progress) == 5
            and progress[:3] == [1, 1, delta]
            and all(isinstance(s, str) and s.startswith('error: you have staged changes')
                    and 'not supported by fori' not in s for s in progress[3:])
            and controls['abort'] == [0, 0], 'invalid retained total controls')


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
    if reason == COUNTS_EDIT:
        require(action == 'edit-todo' and not git and not native and delta.startswith("/'"+REBASE+"end'"),
                'unexpected counted total')
    elif reason in REFUSALS:
        require(native, 'refusal reported as success')
        if not any(marker in right for marker in REFUSALS[reason]):
            raise ValueError(f'missing native diagnostic for {reason} ({len(right)} saved characters)')
        if reason in ('missing-head-name', 'incomplete-abort-safety'):
            require(git, 'expected Git refusal')
        if reason in ('unverified-progress', KEEPS_TOTAL):
            require(action == 'continue', 'unexpected progress check')
        if reason == 'incomplete-mail-count':
            require(action in ('abort', 'quit', 'skip'), 'unexpected mail count check')
    else:
        parts = reason.split('+')
        expected = [k for k in ('stat/TREE', 'AUTO_MERGE', 'same-tip-log') if k in parts]
        expected.extend(['unreachable-tree'] * parts.count('unreachable-tree'))
        require(git == native and delta and parts == expected, 'unknown or contradictory classification')
    return reason


def trace(lines, trial, *, statuses=None):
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
                if KEEPS_TOTAL in classified.values():
                    require(first_done(trial[0], key, row['site'], header['writes']), 'wrong retained total site')
                    check_total(row)
                for action, values in controls.items():
                    identity = site + (action,)
                    try:
                        results[identity] = verdict(values, classified.get(action), action)
                    except ValueError as exc:
                        raise ValueError(f'{phase} write {n} {fault} {action}: {exc}') from exc
                    if statuses is not None:
                        statuses[identity] = (status, *values[:2])
    require(next(lines, None) is None, 'extra sequence rows')
    return sites, results


def legacy(path):
    # Before grouping, each job printed one trace with a GitHub timestamp prefix.
    with path.open('rb') as stream:
        for line in stream:
            if line[29:30] == b'{':
                yield line[29:]


def replay_options(parser):
    group = parser.add_mutually_exclusive_group()
    group.add_argument('--require-replay', action='store_const', const='progress',
                       help='require replay evidence before each detach guard')
    group.add_argument('--require-ambiguous', dest='require_replay', action='store_const', const='ambiguous',
                       help='also require ambiguous cherry-pick and revert refusals')


def archive(path, item, *, trial=None, require_guards=False, require_replay=None):
    limit = 12 << 20
    with path.open('rb') as stream:
        data = stream.read(limit + 1)
    require(len(data) <= limit and 'sha256:' + hashlib.sha256(data).hexdigest() == item['digest'],
            'wrong trace digest or size')
    with ZipFile(BytesIO(data)) as z:
        members = sorted(z.namelist())
        if members == ['sequence.jsonl', 'sequence.stderr']:
            # Digest verification binds the ZIP, but does not check member CRCs.
            require(z.getinfo('sequence.stderr').file_size <= 12 << 20, 'oversized producer stderr')
            with z.open('sequence.stderr') as stderr:
                markers = [line.rstrip(b'\r\n') for line in stderr
                           if line.startswith((b'PASS native sequence guards', b'PASS replay evidence',
                                               b'PASS ambiguous replay refusals'))]
            if markers or require_guards or require_replay:
                expected = []
                require(trial in TRIALS, 'missing trial identity for guard receipt')
                if trial[1:] == ('detach', 'FG'):
                    ambiguous = require_replay == 'ambiguous' or any(
                        line.startswith(b'PASS ambiguous replay refusals') for line in markers)
                    if require_replay or ambiguous or any(line.startswith(b'PASS replay evidence') for line in markers):
                        expected.append(f'PASS replay evidence {trial[0]} reset draft manual modify-delete GF FG'.encode())
                    if ambiguous:
                        expected.append(f'PASS ambiguous replay refusals {trial[0]} cherry-pick revert GF FG'.encode())
                    expected.append(f'PASS native sequence guards {trial[0]} detach FG'.encode())
                # Independent subchecks must both precede the final guard.
                require(markers[-1:] == expected[-1:] and Counter(markers) == Counter(expected),
                        'missing, duplicate or misplaced native guard receipt')
        else:
            require(not require_guards and not require_replay and members == ['sequence.jsonl'],
                    'missing stderr or wrong trace inventory')
        require(z.getinfo('sequence.jsonl').file_size <= 64 << 20, 'oversized trace')
        with z.open('sequence.jsonl') as stream:
            yield from stream


def grouped_jobs(jobs, *, mac_replay=False):
    active = [j for j in jobs if j['conclusion'] != 'skipped']
    by_name = {j['name']: j for j in active}
    shards = [f'sequence shard {i}' for i in range(4 if mac_replay else 6)]
    require(len(by_name) == len(active) and set(by_name) == {'plan', 'sequence-tools', *shards},
            'need plan, tools and distinct sequence jobs for the selected matrix')
    if mac_replay:
        for name in ('sequence-tools', *shards):
            require(by_name[name].get('labels') == ['macos-26'] and by_name[name].get('runner_id'),
                    f'{name}: expected an assigned macos-26 runner')
    for name in ('plan', 'sequence-tools'):
        job = by_name[name]
        require(job['status'] == 'completed' and job['conclusion'] == 'success'
                and all(s['conclusion'] in ('success', 'skipped') for s in job['steps']),
                f'{name}: prerequisite failed')
    return by_name, shards


def shard_trials(job):
    """Only the eight paired trials after a verified client restore are evidence."""
    steps = job['steps']
    restores = [i for i, step in enumerate(steps) if step['name'] == RESTORE]
    require(len(restores) == 1 and steps[restores[0]]['conclusion'] == 'success',
            f"{job['id']}: need one successful client restore")
    first = restores[0] + 1
    trials = steps[first:first + 8]
    other = steps[:first] + steps[first + 8:]
    require(len(trials) == 8 and not any(s['name'].startswith('sha') for s in other),
            f"{job['id']}: expected eight trials after restore")
    for gf, fg in zip(trials[::2], trials[1::2]):
        kind, case, producer = gf['name'].split(' ')
        require(producer == 'GF' and (kind, case, producer) in TRIALS and fg['name'] == f'{kind} {case} FG',
                f"{job['id']}: unexpected pair {gf['name']}, {fg['name']}")
    require(all(s['conclusion'] in ('success', 'failure') for s in trials), 'incomplete trial')
    failed = any(s['conclusion'] == 'failure' for s in trials)
    require(job['status'] == 'completed' and job['conclusion'] == ('failure' if failed else 'success')
            and all(s['conclusion'] in ('success', 'skipped') for s in other),
            f"{job['id']}: unexplained job or setup failure")
    return steps[first - 1], trials


def inventory(directory, *, require_guards=False, require_replay=None, mac_replay=False):
    if mac_replay:
        require_replay = 'ambiguous'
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
        require(not require_guards and not require_replay, 'legacy job logs have no separate producer stderr')
        require(not any(j['name'].startswith('sequence shard ') for j in jobs), 'mixed trial formats')
        return sha, trials
    snapshot = json.loads((directory/'artifacts.json').read_bytes(), object_pairs_hook=unique)
    require(len(snapshot['artifacts']) == snapshot['total_count'] == len({a['id'] for a in snapshot['artifacts']}),
            'incomplete or duplicate artifacts')
    by_name, shards = grouped_jobs(jobs, mac_replay=mac_replay)
    steps = {}
    for index, name in enumerate(shards):
        _, paired = shard_trials(by_name[name])
        if mac_replay:
            from mixed_jobs import KINDS as planned_kinds
            expected = [f'{planned_kinds[index]} {case} {producer}'
                        for case in MAC_CASES for producer in ('GF', 'FG')]
            require([step['name'] for step in paired] == expected, f'{name}: wrong Mac replay assignment')
        for step in paired:
            trial = tuple(step['name'].split())
            require(trial not in steps, 'duplicate sequence step')
            steps[trial] = step['conclusion']
    if mac_replay:
        require(steps.keys() == set(MAC_TRIALS), 'wrong Mac replay schedule')
    names = {'sequence-' + '-'.join(t): t for t in steps}
    for item in snapshot['artifacts']:
        name = item['name']
        if not name.startswith('sequence-') or name == 'sequence-tools':
            continue
        run = item['workflow_run']
        require(run['head_sha'] == sha and str(run['id']) == directory.name, 'wrong artifact revision or run')
        require(name in names and names[name] not in trials, 'unexpected or repeated sequence archive')
        trial = names[name]
        lines = archive(directory/(name + '.zip'), item, trial=trial, require_guards=require_guards,
                        require_replay=require_replay)
        trials[trial] = lines, steps.get(trial)
    return sha, trials


def review(directory, *, statuses=None, require_guards=False, require_replay=None, mac_replay=False):
    sha, trials = inventory(directory, require_guards=require_guards, require_replay=require_replay,
                            mac_replay=mac_replay)
    expected = MAC_TRIALS if mac_replay else TRIALS
    verified = sites = 0
    outcomes = {}
    for trial in expected:
        if trial not in trials:
            print(*trial, 'missing')
            continue
        lines, conclusion = trials[trial]
        try:
            trial_statuses = {} if statuses is not None else None
            count, rows = trace(lines, trial, statuses=trial_statuses)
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
        if statuses is not None:
            statuses.update(trial_statuses)
    counts = Counter(outcomes.values())
    print(directory.name, sha, f'{verified}/{len(expected)} traces, {sites} sites', dict(counts))
    return outcomes, verified == len(expected)


def changes(before, after):
    counts = Counter()
    for key in before.keys() | after.keys():
        old, new = before.get(key), after.get(key)
        if old == 'unclassified':
            counts['no later action' if new is None else 'later ' + new] += 1
        elif new == 'unclassified':
            counts['no earlier action' if old is None else 'previously ' + old] += 1
    return counts


def transitions(before, after, old_status, new_status):
    """Keep exact statuses: a matched refusal is not a successful recovery."""
    for key in sorted(before.keys() | after.keys()):
        left, right = before.get(key), after.get(key)
        old, new = old_status.get(key), new_status.get(key)
        if left == right and left not in ('unclassified', 'exception') and old == new:
            continue
        yield key, left, old, right, new


def report_changes(before, after, old_status, new_status, *, details=False):
    counts = Counter()
    regressions = Counter()
    for key, left, old, right, new in transitions(before, after, old_status, new_status):
        _, case, _, phase, _, _, _, action = key
        # Group only after joining by all eight fields. Keep the producer exit
        # in the detailed rows even when both recovery clients agree.
        prior = (left, *old[1:]) if old else (left,)
        later = (right, *new[1:]) if new else (right,)
        counts[case, phase, action, prior, later] += 1
        # A newly classified refusal can hide a loss of working recovery in a green run.
        if left == 'equal' and old[1:] == (0, 0) and new and new[1] == 0 and new[2] != 0:
            regressions[case, action, right] += 1
        if details:
            print('action', json.dumps(dict(key=key, before=left, after=right, old=old, new=new)))
    for (case, phase, action, prior, later), count in counts.items():
        print('recovery', case, phase, action, prior, '->', later, count)
    for (case, action, reason), count in regressions.items():
        print('previously successful, now only Git succeeds:', case, action, reason, count)
    delta = changes(before, after)
    print('unclassified changes', dict(delta))
    lost = before.keys() - after.keys()
    gained = after.keys() - before.keys()
    print('coverage shared', len(before) - len(lost), 'lost', len(lost), 'new', len(gained))
    # A new ordinal cannot stand in for a lost control. A prior exception
    # supplies no recovery controls to compare, even if it later disappears.
    return not lost and 'exception' not in before.values()


def recovery_statuses(statuses):
    """Report asymmetric recoveries even when a classification did not change."""
    counts = {}
    for key, (_, git, native) in statuses.items():
        case, producer, action = key[1], key[2], key[-1]
        if case not in ('rebase', 'cherry-pick', 'revert') or action not in ('continue', 'skip', 'abort'):
            continue
        group = counts.setdefault((case, action, producer), Counter())
        group[git == 0, native == 0] += 1
    for key, group in sorted(counts.items()):
        print('recovery exits', *key, 'both zero', group[True, True],
              'Git only', group[True, False], 'native only', group[False, True],
              'both nonzero', group[False, False])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory', type=Path)
    parser.add_argument('--before', type=Path)
    parser.add_argument('--mac-replay', action='store_true',
                        help='require the hosted Mac replay subset and all guards; compare to a full baseline')
    parser.add_argument('--details', action='store_true', help='print changed, missing and new actions, unresolved differences and exceptions')
    parser.add_argument('--require-guards', action='store_true', help='require four native detach receipts and stderr')
    replay_options(parser)
    args = parser.parse_args()
    if args.details and not args.before:
        parser.error('--details requires --before')
    try:
        new_status = {} if args.before or args.mac_replay else None
        current, complete = review(args.directory, statuses=new_status, require_guards=args.require_guards,
                                   require_replay=args.require_replay, mac_replay=args.mac_replay)
        if args.mac_replay:
            recovery_statuses(new_status)
        if args.before:
            old_status = {}
            previous, full = review(args.before, statuses=old_status,
                                    require_replay='ambiguous' if args.mac_replay else None)
            if args.mac_replay:
                print('Mac replay subset: excluding apply and am from the full baseline')
                previous = {key: value for key, value in previous.items() if key[1] in MAC_CASES}
            matched = report_changes(previous, current, old_status, new_status, details=args.details)
            complete &= full and matched
        return int(not complete or any(v in ('unclassified', 'exception') for v in current.values()))
    except (ValueError, OSError, KeyError, TypeError, AttributeError) as exc:
        parser.error(str(exc))


if __name__ == '__main__':
    raise SystemExit(main())
