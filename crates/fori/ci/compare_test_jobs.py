"""Compare saved main and full test jobs at one revision and runner label."""
import argparse
from collections import Counter
from pathlib import Path
import re

from runner_status import saved_jobs, seconds


COMMANDS = {'cargo test --locked --workspace --no-fail-fast': 'workspace',
            'cargo test --locked -p fori-net --features http': 'http'}
FINISHED = re.compile(r'Finished `test` profile \[([^]]+)\] target\(s\) in (?:(\d+)m )?([\d.]+)s')
RESULT = re.compile(r'test result: ok\. (\d+) passed; 0 failed; (\d+) ignored; 0 measured; 0 filtered out; .*')


def inventory(lines):
    # Cargo's stderr can get ahead of test stdout. Compare target and test
    # multisets separately rather than assigning a case to the wrong binary.
    rows = Counter()
    builds = {}
    suite = None
    for line in lines:
        _, sep, text = line.partition('Z ')
        if not sep:
            continue
        text = text.strip()
        if text.startswith('##[group]Run ') or text == 'Post job cleanup.':
            if suite:
                if (suite not in builds or not summaries or not passed or not targets
                        or (passed, ignored) != (reported, skipped) or starts != summaries):
                    raise ValueError(f'{suite}: missing or inconsistent test results')
            suite = COMMANDS.get(text.removeprefix('##[group]Run '))
            if suite:
                if suite in builds:
                    raise ValueError(f'{suite}: repeated command')
                passed = ignored = reported = skipped = targets = 0
                starts, summaries = Counter(), Counter()
            continue
        if not suite:
            continue
        if match := FINISHED.fullmatch(text):
            profile, minutes, duration = match.groups()
            if suite in builds:
                raise ValueError(f'{suite}: repeated build')
            builds[suite] = profile, 60 * int(minutes or 0) + float(duration)
        elif text.startswith(('Running ', 'Doc-tests ')):
            target, _, binary = text.partition(' (target/')
            package = binary.partition('/debug/build/')[2].partition('/')[0]
            rows[suite, 'target', (package + ' ' + target).strip()] += 1
            targets += 1
        elif match := re.fullmatch(r'running (\d+) tests?', text):
            starts[int(match[1])] += 1
        elif match := RESULT.fullmatch(text):
            ok, unused = map(int, match.groups())
            reported += ok
            skipped += unused
            summaries[ok + unused] += 1
            rows[suite, 'harness', f'{ok} passed {unused} ignored'] += 1
        elif match := re.fullmatch(r'test (.+) \.\.\. (ok|ignored)(?:, .*)?', text):
            rows[suite, match[2], match[1]] += 1
            passed += match[2] == 'ok'
            ignored += match[2] == 'ignored'
        elif text.startswith(('test result:', '##[error]')):
            raise ValueError(f'{suite}: failed or filtered run')
    if suite or builds.keys() != set(COMMANDS.values()):
        raise ValueError('need both complete command logs including cleanup')
    return rows, builds


def read_job(path):
    jobs = saved_jobs(path.with_name('jobs.json'), set())
    job = next((j for j in jobs if str(j['id']) == path.stem), None)
    if (not job or not job.get('runner_id') or job['status'] != 'completed'
            or job['conclusion'] != 'success' or not job['head_sha']):
        raise ValueError(f'{path}: need the successful assigned job in adjacent jobs.json')
    with path.open(encoding='utf-8-sig', errors='replace') as lines:
        rows, builds = inventory(lines)
    wait = seconds(job['created_at'], job['started_at'])
    runtime = seconds(job['started_at'], job['completed_at'])
    if wait < 0 or runtime < 0:
        raise ValueError(f'{path}: invalid job interval')
    print(job['id'], job['head_sha'], f'wait={wait:g}s run={runtime:g}s', builds)
    for suite in COMMANDS.values():
        print(suite, dict(Counter(outcome for group, outcome, _ in rows.elements() if group == suite)))
    return job, rows


def compare(reference, candidate):
    a, before = read_job(reference)
    b, after = read_job(candidate)
    if a['id'] == b['id'] or a['head_sha'] != b['head_sha'] or not a['labels'] or sorted(a['labels']) != sorted(b['labels']):
        raise ValueError('need distinct jobs at the same head and runner labels')
    for change, diff in [('lost', before - after), ('added', after - before)]:
        for key, count in sorted(diff.items()):
            print(change, count, *key)
    return int(before != after)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('reference', type=Path)
    parser.add_argument('candidate', type=Path)
    args = parser.parse_args()
    try:
        raise SystemExit(compare(args.reference, args.candidate))
    except (OSError, KeyError, ValueError, TypeError) as error:
        parser.error(str(error))
