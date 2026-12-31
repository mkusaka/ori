"""Verify an assigned branch or main job and optionally its independent Git control."""
import argparse
from datetime import datetime
import json
from pathlib import Path
import re
from zipfile import BadZipFile
import zlib

import damage_results
from io_assignments import snapshot, zip_evidence
import overlap_results
import results


PLATFORMS = ('ubuntu-24.04-arm', 'ubuntu-24.04', 'macos-26')
REVIEW_ERRORS = (AssertionError, BadZipFile, EOFError, KeyError, OSError, RuntimeError, TypeError, ValueError, zlib.error)


def assignment(platform, kind):
    if platform == 'self':
        if not kind:
            raise ValueError('self-comparison requires a kind')
        return f'upstream-self-{kind}', f'ci / self-comparison ({kind})', [
            f"Run FORI=\"$FORI_GIT\" bash crates/fori/ci/compare.sh run '{kind}'"]
    if kind:
        return f'compat-{platform}-{kind}', f'ci / compat ({platform}, {kind}, false)', [
            'Run bash crates/fori/ci/compat_clients.sh restore',
            f"Run bash crates/fori/ci/compare.sh run '{kind}'"]
    return f'overlap-{platform}', f'ci / overlap ({platform})', [
        'Check release clients and overlap output paths', 'Verify overlap schedules and transport checkpoints']


def snapshots(directory, head, *, main=False):
    if not re.fullmatch('[0-9a-f]{40}', head) or not re.fullmatch('[1-9][0-9]*', directory.name):
        raise ValueError('need a numbered run directory and exact head')
    run = int(directory.name)
    for key in ('jobs', 'artifacts'):
        if (directory / (key + '.json')).stat().st_size > 8 << 20:
            raise ValueError(f'oversized {key} snapshot')
    jobs = snapshot(directory, 'jobs')
    # Artifact metadata does not identify which attempt produced the bytes.
    workflow = 'fori' if main else 'fori branch'
    if any(type(j['run_id']) is not int or type(j['run_attempt']) is not int
           or (j['run_id'], j['run_attempt'], j['head_sha']) != (run, 1, head)
           or j['workflow_name'] != workflow or (main and j['head_branch'] != 'main') for j in jobs):
        raise ValueError('wrong workflow, run, head or attempt')
    manifest = snapshot(directory, 'artifacts')
    for rows in (jobs, manifest):
        if any(type(row['id']) is not int or row['id'] <= 0 for row in rows):
            raise ValueError('invalid job or artifact ID')
    return jobs, manifest


def evidence(jobs, manifest, name, owner, required):
    matches = [j for j in jobs if j['name'] == owner]
    if len(matches) != 1:
        raise ValueError(f'expected one job: {owner}')
    job = matches[0]
    phases = []
    for step in job['steps']:
        label = step['name']
        if re.fullmatch('Run actions/upload-artifact@[0-9a-f]{40}', label):
            phases.append(('upload', step['conclusion']))
        elif label in required:
            phases.append((label, step['conclusion']))
    # A failed comparison can still publish diagnostics, never a passing verdict.
    expected = [(label, 'success') for label in required[:-1]]
    expected.extend([(required[-1], job['conclusion']), ('upload', 'success')])
    if (type(job['runner_id']) is not int or job['runner_id'] <= 0
            or job['status'] != 'completed' or job['conclusion'] not in ('success', 'failure')
            or phases != expected):
        raise ValueError(f'{owner}: need setup, completed check and successful publication in order')
    artifacts = [a for a in manifest if a['name'] == name]
    if len(artifacts) != 1:
        raise ValueError(f'expected one artifact: {name}')
    artifact = artifacts[0]
    source = artifact['workflow_run']
    if (type(source['id']) is not int or source['id'] != job['run_id'] or source['head_sha'] != job['head_sha']
            or (source['head_branch'] != 'main' if job['workflow_name'] == 'fori'
                else not source['head_branch'].startswith('fori-ci/check'))
            or any(j['head_branch'] != source['head_branch'] for j in jobs)):
        raise ValueError(f'{name}: wrong artifact run, branch or head')
    return job, artifact


HELPER_STEPS = ('Check helper options, reference bytes and branch selection',
                'Check helper HEAD selection and export options')


def helper_times(job):
    steps = [step for step in job['steps'] if step['name'] in HELPER_STEPS]
    stamp = '%Y-%m-%dT%H:%M:%SZ'
    previous = datetime.strptime(job['started_at'], stamp)
    end = datetime.strptime(job['completed_at'], stamp)
    durations = []
    for step in steps:
        start = datetime.strptime(step['started_at'], stamp)
        finish = datetime.strptime(step['completed_at'], stamp)
        if not previous <= start < finish <= end:
            raise ValueError(f"failed or invalid helper interval: {step['name']}")
        durations.append(int((finish - start).total_seconds()))
        previous = finish
    return durations


def split_assignment(platform, kind, jobs, manifest):
    name, owner, phases = assignment(platform, kind)
    if jobs and jobs[0]['workflow_name'] == 'fori':
        owner = owner.removeprefix('ci / ')
    parts = 0
    if kind and platform in ('self', 'ubuntu-24.04-arm', 'macos-26') and (
        any(j['name'].startswith(owner + ' part ') for j in jobs)
        or any(a['name'].startswith(name + '-part-') for a in manifest)):
        parts = 3 if platform == 'macos-26' else 2
        client = 'Git' if platform == 'self' else 'native'
        phases = [f'Download comparison part {i}' for i in range(1, parts + 1)]
        phases.append(f'Join {client} comparison parts')
    return name, owner, phases, parts


def comparison_part(directory, jobs, manifest, name, owner, kind, part):
    # Only the extra ARM sample on an x64-primary run builds clients in the job.
    x64 = owner.replace('ubuntu-24.04-arm', 'ubuntu-24.04')
    control = name.startswith('upstream-self-')
    sample = x64 != owner and kind == 'sha256-reftable' and any(j['name'] == x64 for j in jobs)
    phases = ['Run ./crates/fori/ci']
    if control:
        phases.extend(assignment('self', kind)[2])
    else:
        if not sample:
            phases.append('Run bash crates/fori/ci/compat_clients.sh restore')
        phases.extend(['Refuse compatibility-format writers before touching state or stdin',
                       f"Run bash crates/fori/ci/compare.sh run '{kind}'"])
    shard = f'{name}-part-{part}'
    job, artifact = evidence(jobs, manifest, shard, f'{owner} part {part}', phases)
    if sample and any(s['name'] == 'Run bash crates/fori/ci/compat_clients.sh restore' for s in job['steps']):
        raise ValueError(f'{shard}: unexpected restoration for ARM sample')
    with zip_evidence(shard, {shard: directory / (shard + '.zip')}, artifact) as (_, stream):
        batch = results.load_zip(stream)
    if (not isinstance(batch, list) or not batch or any(
            not isinstance(row, dict) or type(row.get('part')) is not int or row['part'] != part for row in batch)):
        raise ValueError(f'{shard}: invalid part inventory')
    return job, artifact, batch


def failed_rows(rows):
    for row in rows:
        if row['result'] in ('failed', 'different'):
            detail = str(row.get('detail', ''))[:512]
            print(f"{row['scenario']} step {row['steps']} {row['result']}: {detail!a}")


def diagnose_parts(directory, jobs, manifest, name, owner, kind, parts):
    # Never synthesize a join. A late sibling or failed download can hide an earlier regression.
    for part in range(1, parts + 1):
        shard = f'{name}-part-{part}'
        try:
            job, artifact, batch = comparison_part(directory, jobs, manifest, name, owner, kind, part)
            print(f"{shard} partial job={job['id']} artifact={artifact['id']} conclusion={job['conclusion']}")
            if results.review(batch, kind, self_test=name.startswith('upstream-self-'), part=part, parts=parts):
                failed_rows(batch)
            results.timings(batch)
        except REVIEW_ERRORS as exc:
            matches = [j for j in jobs if j['name'] == f'{owner} part {part}']
            job = matches[0] if len(matches) == 1 else {}
            state = job.get('conclusion') or job.get('status', 'absent or ambiguous')
            print(f"{shard} unavailable job={job.get('id', '-')} status={state}: {exc}")


def check_parts(directory, jobs, manifest, name, owner, kind, rows, parts=2, *, successful):
    for items, prefix in ((jobs, owner + ' part '), (manifest, name + '-part-')):
        expected = {prefix + str(i) for i in range(1, parts + 1)}
        if any(item['name'].startswith(prefix) and item['name'] not in expected
               for item in items):
            raise ValueError(f'{name}: unexpected comparison part')
    offset = 0
    for part in range(1, parts + 1):
        shard = f'{name}-part-{part}'
        job, _, batch = comparison_part(directory, jobs, manifest, name, owner, kind, part)
        if successful and job['conclusion'] != 'success':
            raise ValueError(f'{shard}: failed part despite successful join')
        # Python equality conflates false, 0 and 0.0, even inside exit and timing receipts.
        if offset + len(batch) > len(rows) or any(
                json.dumps(rows[i], sort_keys=True) != json.dumps(row, sort_keys=True)
                for i, row in enumerate(batch, offset)):
            raise ValueError(f'{shard}: joined report differs from part')
        offset += len(batch)
    if offset != len(rows):
        raise ValueError(f'{name}: extra joined rows')


def hg_dates(rows, require_match, *, self_test=False):
    row = next((r for r in rows if r['scenario'] == 'patches.am-hg-dates'), {})
    errors = row.get('hg_date_errors')
    if (not isinstance(errors, list) or not row['result'].startswith('equal') or row['steps'] != 6
            or len(errors) != 5 or any(row['fsck'][side]['exit'] for side in ('upstream', 'candidate'))):
        raise ValueError('need five Hg errors, the final show and both clean fscks')
    for step, error in enumerate(errors, 1):
        if type(error['step']) is not int or error['step'] != step:
            raise ValueError('wrong Hg diagnostic order')
        for side in ('upstream', 'candidate'):
            line = error[side]
            if not isinstance(line, str) or not line or len(line) > 256 or line.splitlines() != [line]:
                raise ValueError(f'invalid Hg diagnostic at step {step}')
        print(f"Hg {step}: Git {error['upstream']!r}, candidate {error['candidate']!r}, "
              f"exits={error.get('exits')}, candidate unchanged={error.get('candidate_unchanged')}")
    if require_match:
        if any(e[side] != 'error: invalid Date line' for e in errors for side in ('upstream', 'candidate')):
            raise ValueError('expected invalid Date line on both sides at all five steps')
        if any(e.get('exits') != [128, 128] or not all(type(n) is int for n in e['exits'])
               for e in errors):
            raise ValueError('need paired Hg refusals at all five steps')
        if not self_test and any(e.get('candidate_unchanged') is not True for e in errors):
            raise ValueError('need unchanged candidate state at all five Hg steps')


# Git 2.98.0 stderr lengths on exit 129, including option errors. None marks other exits.
USAGE_PLAN = {
    'patches.stream-render-errors': ([1755]*9 + [84, 38, 37], ()),
    'patches.stream-binary': ([None, 1755] + [None]*5, ()),
    'patches.pair-arguments': ([7389, 7381, 7390, 59, 38, 45, 40, 40, 38, None, None, 43], (10,)),
    'patches.plumbing-usage': ([1639, 1604, 1604, 59, 38, None, 1295, 1295, 1295, 59, 38, 1295,
                                1290, 1290, 1290, 59, 38, None, 1755, 1755, 1755, 59, 38, 1755, 7416, None], ()),
    'patches.plumbing-revisions': ([1295]*6 + [None]*3 + [1295] + [None]*5 + [1290]*5 + [None]*5,
                                   (11, 12, 21, 22)),
}


def diff_usage(rows):
    by_name = {row['scenario']: row for row in rows}
    for name, (sizes, fatal) in USAGE_PLAN.items():
        row = by_name.get(name, {})
        if (row.get('steps') != len(sizes)
                or any(row['fsck'][side]['exit'] for side in ('upstream', 'candidate'))):
            raise ValueError(f'{name}: need {len(sizes)} exact steps and clean fscks')
        entries = row.get('diff_usage')
        if not isinstance(entries, list) or len(entries) != len(sizes):
            raise ValueError(f'{name}: need {len(sizes)} diff receipts')
        refused = []
        for number, (entry, size) in enumerate(zip(entries, sizes), 1):
            label = f'{name} step {number}'
            if type(entry['step']) is not int or entry['step'] != number:
                raise ValueError(f'{label}: missing or reordered receipt')
            status = 129 if size else 128 if number in fatal else 0
            for side in ('upstream', 'candidate'):
                output = entry[side]
                if type(output['exit']) is not int or output['exit'] != status:
                    raise ValueError(f'{label}: expected {side} exit {status}')
                if size and (type(output['stdout_bytes']) is not int or output['stdout_bytes'] != 0
                             or type(output['stderr_bytes']) is not int or output['stderr_bytes'] != size
                             or not re.fullmatch('[0-9a-f]{64}', output['stderr_sha256'])):
                    raise ValueError(f'{label}: expected empty {side} stdout and {size} stderr bytes; '
                                     f"got {output['stdout_bytes']} and {output['stderr_bytes']} bytes")
            if size:
                if entry['upstream']['stderr_sha256'] != entry['candidate']['stderr_sha256']:
                    raise ValueError(f'{label}: stderr bytes differ')
                refused.append(number)
        if row['result'] != 'equal':
            raise ValueError(f'{name}: need {len(sizes)} exact steps, got {row["result"]}')
        print(f'{name}: {len(sizes)} exact steps; paired exit 129 at {refused}')


# The parent veto exits 1; a child veto or failed child capability exits 128.
CHILD_PUSH = {
    0: 'sign-fallback sign-reset sign-dry sign-covered sign-only-dry sign-only-fallback',
    1: 'sign-parent-veto cap-sign-veto cap-option-veto cap-both-veto',
    128: ('sign-required sign-optional sign-unsigned sign-both sign-override sign-option sign-porcelain '
          'sign-no-verify sign-child-veto sign-only sign-only-both '
          'cap-sign cap-sign-only cap-sign-dry cap-sign-child-veto cap-sign-no-verify cap-sign-porcelain '
          'cap-sign-quiet cap-sign-verbose cap-option cap-option-config cap-option-only cap-option-dry '
          'cap-option-child-veto cap-option-no-verify cap-option-porcelain cap-option-quiet cap-option-verbose '
          'cap-both cap-both-only cap-both-child-veto'),
}


def matching_commands(by_name, name, count):
    row = by_name.get(name, {})
    if (type(row.get('steps')) is not int or row['steps'] != count
            or row.get('result') not in ('equal', 'equal, other wording')
            or any(row['fsck'][side]['exit'] for side in ('upstream', 'candidate'))):
        commands = 'one matching command' if count == 1 else f'{count} matching commands'
        raise ValueError(f'{name}: expected {commands} and clean fscks')
    return row


def paired_exit(by_name, name, field, status):
    exits = matching_commands(by_name, name, 1).get(field)
    if exits != [status, status] or not all(type(n) is int for n in exits):
        raise ValueError(f'{name}: expected paired exit {status}, got {exits}')


INCLUDES_PLAN = (
    ((1, 1, 1, 0), 'missing'),
    ((1, 0), 'delete policy window'),
    ((0,), 'refresh-exact refresh-force refresh-plus refresh-disabled refresh-no-lease refresh-dry refresh-current '
           'refresh-restored refresh-ancestor refresh-delete refresh-old-entry refresh-unrelated tag '
           'diag-current diag-force diag-plus diag-exact diag-disabled diag-unselected diag-excluded diag-other-lease '
           'diag-local-two diag-local-tag diag-local-direct diag-local-ancestor diag-local-peeled diag-local-delete '
           'diag-local-mixed'),
    ((1,), 'refresh-veto partial atomic blob diag-tree diag-tag-blob diag-tag-tree diag-no-log diag-stale '
           'diag-missing diag-multi diag-group diag-urls diag-dry diag-quiet diag-veto diag-local-cutoff diag-local-expired'),
)


# Select the discovery suite from the tested registry, never from the supplied receipts.
if any(name.startswith('push.includes-discovery-') for name in results.cases):
    INCLUDES_PLAN += (
        ((0,), 'discovery-force discovery-plus discovery-exact discovery-disabled discovery-other discovery-current '
               'discovery-restored discovery-packed discovery-all discovery-full discovery-heads discovery-remap '
               'discovery-delete discovery-dry'),
        ((1,), 'discovery-missing discovery-stale'),
    )


def includes_exits(rows):
    by_name = {row['scenario']: row for row in rows if row['scenario'].startswith('push.includes-')}
    successes = refusals = 0
    for statuses, cases in INCLUDES_PLAN:
        expected = [[status, status] for status in statuses]
        for case in cases.split():
            name = 'push.includes-' + case
            exits = matching_commands(by_name, name, len(statuses)).get('includes_exits')
            if exits != expected or not all(type(n) is int for pair in exits for n in pair):
                raise ValueError(f'{name}: expected paired exits {expected}')
            successes += statuses.count(0)
            refusals += statuses.count(1)
            del by_name[name]
    if by_name:
        raise ValueError('unexpected force-if-includes case')
    print(f'Force-if-includes: {successes} paired exits 0, {refusals} paired exits 1')


DESTINATION_PLAN = (
    ('push.atomic-last-', 128, 'new first-veto same first-same both-same reject mixed plain dry quiet verbose '
                               'no-verify three upstream option lease'),
    ('push.atomic-last-', 1, 'veto same-veto reject-veto plain-veto dry-veto three-veto'),
    ('push.atomic-last-', 0, 'reset'),
    ('push.atomic-urls-', 128, 'first middle first-reject middle-reject first-dry middle-dry'),
    ('push.tracking-hook-', 0, 'dry only no-fetch unmapped other-map disabled reset reference command warning jobs friendly'),
    ('push.tracking-hook-', 1, 'stale'),
    ('send-pack.tracking-hook-', 0, 'dry untracked unmapped reset reference'),
    ('send-pack.tracking-hook-', 1, 'stale'),
)


def destination_exits(rows):
    prefixes = tuple(prefix for prefix, _, _ in DESTINATION_PLAN)
    by_name = {row['scenario']: row for row in rows if row['scenario'].startswith(prefixes)}
    for prefix, code, cases in DESTINATION_PLAN:
        for case in cases.split():
            name = prefix + case
            paired_exit(by_name, name, 'destination_exits', code)
            del by_name[name]
    if by_name:
        raise ValueError('unexpected push destination case')
    print('Push destinations: 29 atomic URL and 19 tracking hook checks; 18 paired exits 0, 8 exits 1, 22 exits 128')


def atomic_push(rows):
    by_name = {row['scenario']: row for row in rows}
    for policy in ('required', 'optional'):
        for suffix in ('', '-current', '-option', '-dry'):
            paired_exit(by_name, f'push.atomic-skip-{policy}{suffix}', 'atomic_push_exits', 128)
    cases = ('dry skip quiet verbose porcelain signed optional option veto skip-veto signed-veto optional-veto '
             'live live-skip live-signed live-optional')
    for case in cases.split():
        paired_exit(by_name, 'push.atomic-demand-' + case, 'atomic_push_exits', 128)
    print('Atomic push: 8 signing cases with --no-verify, 12 on-demand previews and 4 covered children; '
          '24 paired exits 128')


def lease_exits(rows):
    by_name = {row['scenario']: row for row in rows}
    for suite, status, cases in (
            ('series', 0, 'unrelated restored packed explicit force plus dry custom urls-dry urls-delivered'),
            ('series', 1, 'stale stale-mixed stale-delete revoke custom-stale custom-revoke urls urls-atomic'),
            ('source', 0, 'force plus exact restored packed excluded pattern prune matching delete revision head tag dry')):
        for case in cases.split():
            paired_exit(by_name, f'push.lease-{suite}-{case}', 'lease_exits', status)
    print('Later leases: 18 destination and 14 source cases, 24 paired exits 0, 8 paired exits 1')


def group_push(rows):
    by_name = {row['scenario']: row for row in rows}
    # A mixed lease rejection can still create the unrelated ref. The scenario checks both tips.
    for policy, status, cases in (
            ('includes', 0, 'integrated integrated-delete off exact one single'),
            ('includes', 1, 'rewind advance delete dry mixed command positive reset nested'),
            ('sign', 0, 'optional positive only off one single'),
            ('sign', 1, 'required command negative reset veto dry custom-dry nested')):
        for case in cases.split():
            paired_exit(by_name, f'push.group-{policy}-{case}', 'group_push_exits', status)
    print('Remote groups: 15 lease and 14 signing cases, 12 paired exits 0, 17 paired exits 1')


def flush_exits(rows):
    by_name = {row['scenario']: row for row in rows}
    for suffix in 'same quiet verbose setup status ssh ssh-status dry dry-status unmatched veto'.split():
        paired_exit(by_name, 'push.flush-' + suffix, 'flush_exits', 1)
    paired_exit(by_name, 'push.flush-only', 'flush_exits', 0)
    paired_exit(by_name, 'send-pack.flush-exit', 'flush_exits', 17)
    print('Flush-only receiver: 11 push exits 1, unused parent exit 0, send-pack exit 17')


def child_push(rows):
    by_name = {row['scenario']: row for row in rows}
    for status, cases in CHILD_PUSH.items():
        for suffix in cases.split():
            paired_exit(by_name, 'push.child-' + suffix, 'child_push_exits', status)
    print('Recursive child pushes: 18 signing and 23 capability cases, 6 successes, 4 parent vetoes, 31 exit 128')


# A shell can reject a reader at lookup (1) or find it and fail to invoke it (126).
READER_PLAN = {
    'tools.web-paths': (0, 0, 0, 0),
    'tools.web-status': (1, 17, 127),
    'tools.web-unavailable': (1, (1, 126)),
    'tools.web-reader-lookup': (1, (1, 126), (1, 126), 1, (126, 127), 17),
    'tools.web-reader-search': ((1, 126), 17),
    'tools.web-reader-later': (17,),
}


def reader_exits(rows):
    by_name = {row['scenario']: row for row in rows}
    for name, plan in READER_PLAN.items():
        # reader_lookup runs web--browse and help --web for each configured path.
        width = 2 if name.startswith('tools.web-reader-') else 1
        count = width * len(plan)
        pairs = matching_commands(by_name, name, count).get('reader_exits')
        if not isinstance(pairs, list) or len(pairs) != count:
            raise ValueError(f'{name}: expected {count} reader receipts')
        for index, pair in enumerate(pairs):
            status = plan[index // width]
            allowed = status if isinstance(status, tuple) else (status,)
            if (not isinstance(pair, list) or len(pair) != 2 or any(type(n) is not int for n in pair)
                    or pair[0] != pair[1] or pair[0] not in allowed
                    or (index % width and pair != pairs[index-1])):
                raise ValueError(f'{name} step {index+1}: wrong paired reader exit')
    denied = by_name['tools.web-unavailable']['reader_exits'][1][0]
    if by_name['tools.web-reader-lookup']['reader_exits'][2][0] != denied:
        raise ValueError('tools.web-reader-lookup: inconsistent denied reader exit')
    print(f'Web readers: 6 scenarios, 27 paired commands, denied path exit {denied}')


def compare_self(native, control, kind, *, require_usage, require_readers=False):
    # Refusals observed in both Linux checks 31 and 32, not equivalences.
    unsupported = {'nested.partial-mapping': (1, 1), 'official-ci.fetch-helper': (1, 1)}
    if kind.endswith('-reftable'):
        unsupported['update-ref.linked'] = (5, 11)
    oracle = {r['scenario']: r for r in control}
    refusals = []
    for row in native:
        name = row['scenario']
        reference = oracle[name]
        expected = reference['steps']
        if name == 'names.config-edits':
            # fori.yml enables 500 seeds only in the native SHA-1 files job.
            if expected != 8:
                raise ValueError('expected one eight-step config seed in Git control')
            if kind == 'sha1-files':
                expected *= 500
        if row['result'] == 'not supported':
            if (row['steps'], expected) != unsupported.get(name):
                raise ValueError(f'{name}: new or displaced unsupported operation at step {row["steps"]}')
            refusals.append(f'{name} at {row["steps"]}/{expected}')
        elif row['steps'] != expected:
            raise ValueError(f'{name}: expected {expected} native steps, got {row["steps"]}')
        # Damaged repositories can have nonzero fsck exits even in Git against itself.
        for side in ('upstream', 'candidate'):
            if row['fsck'][side]['exit'] != reference['fsck']['upstream']['exit']:
                raise ValueError(f'{name}: {side} fsck exit differs from Git control')
        if require_readers and name in READER_PLAN and row['reader_exits'] != reference['reader_exits']:
            raise ValueError(f'{name}: reader exits differ from Git control')
        if require_usage and name in USAGE_PLAN:
            for step, (a, b) in enumerate(zip(row['diff_usage'], reference['diff_usage']), 1):
                if a['upstream'] != b['upstream']:
                    raise ValueError(f'{name} step {step}: raw usage differs from Git control')
    print(f'{kind}: {len(native)} scenarios checked against Git control; unsupported: {sorted(refusals)}')


def audit(directory, head, platform, kind=None, require_hg=False, require_usage=False, *, require_folded=False,
          against_self=False, require_child_push=False, require_flush_exits=False, require_group_push=False,
          require_lease_exits=False, require_includes=False, require_publication=None, require_atomic=False,
          require_destinations=False, main=False, require_helper_times=False, require_readers=False,
          require_replacement=False):
    if require_replacement and kind:
        raise ValueError('table replacement coverage requires an overlap job')
    if require_readers and not kind:
        raise ValueError('web reader exits require a comparison job')
    if require_helper_times and (kind or not platform.startswith('ubuntu-')):
        raise ValueError('helper durations require a Linux overlap job')
    if main and (against_self or platform == 'self'):
        raise ValueError('main has no Git self-comparison')
    if against_self and (not kind or platform in ('self', 'macos-26')):
        raise ValueError('Git control comparison needs a Linux native comparison')
    if require_folded and kind:
        raise ValueError('folded coverage requires an overlap job')
    if require_publication and kind:
        raise ValueError('publication draft coverage requires an overlap job')
    if require_destinations and not kind:
        raise ValueError('push destination exits require a comparison job')
    if require_atomic and not kind:
        raise ValueError('atomic push exits require a comparison job')
    if require_includes and not kind:
        raise ValueError('force-if-includes exits require a comparison job')
    if require_lease_exits and not kind:
        raise ValueError('lease exits require a comparison job')
    if require_group_push and not kind:
        raise ValueError('group push exits require a comparison job')
    if require_flush_exits and not kind:
        raise ValueError('flush exits require a comparison job')
    if require_child_push and not kind:
        raise ValueError('recursive push receipts require a comparison job')
    if require_usage and not kind:
        raise ValueError('diff usage requires a comparison job')
    if require_hg and (not kind or platform in ('self', 'macos-26')):
        raise ValueError('the GNU Hg diagnostic check needs a Linux native comparison')
    jobs, manifest = snapshots(directory, head, main=main)
    errors = []
    panels = results.KINDS if kind == 'all' else (kind,)
    targets = (platform, 'self') if against_self else (platform,)
    for panel in panels:
        reports = {}
        for target in targets:
            try:
                reports[target] = review_job(directory, jobs, manifest, target, panel, require_hg=require_hg,
                                             require_usage=require_usage, require_folded=require_folded,
                                             require_child_push=require_child_push, require_flush_exits=require_flush_exits,
                                             require_group_push=require_group_push, require_lease_exits=require_lease_exits,
                                             require_includes=require_includes, require_publication=require_publication,
                                             require_atomic=require_atomic, require_destinations=require_destinations,
                                             require_helper_times=require_helper_times, require_readers=require_readers,
                                             require_replacement=require_replacement)
            except REVIEW_ERRORS as exc:
                if panel:
                    name, owner, _, parts = split_assignment(target, panel, jobs, manifest)
                    if parts:
                        diagnose_parts(directory, jobs, manifest, name, owner, panel, parts)
                if kind != 'all':
                    raise
                errors.append(f'{target} {panel}: {exc}')
        if against_self and len(reports) == 2:
            try:
                compare_self(reports[platform], reports['self'], panel, require_usage=require_usage,
                             require_readers=require_readers)
            except ValueError as exc:
                if kind != 'all':
                    raise
                errors.append(f'{panel} against Git: {exc}')
    if errors:
        raise ValueError('incomplete or failed panel review:\n' + '\n'.join(errors))


def review_job(directory, jobs, manifest, platform, kind, *, require_hg, require_usage, require_folded=False,
               require_child_push=False, require_flush_exits=False, require_group_push=False, require_lease_exits=False,
               require_includes=False, require_publication=None, require_atomic=False, require_destinations=False,
               require_helper_times=False, require_readers=False, require_replacement=False):
    name, owner, phases, parts = split_assignment(platform, kind, jobs, manifest)
    if require_helper_times:
        phases[1:1] = HELPER_STEPS
    job, artifact = evidence(jobs, manifest, name, owner, phases)
    rows = None
    with zip_evidence(name, {name: directory / (name + '.zip')}, artifact) as (_, stream):
        print(f"run={directory.name} head={job['head_sha']} job={job['id']} artifact={artifact['id']} "
              f"{name} job conclusion={job['conclusion']}")
        if kind:
            rows = results.load_zip(stream)
            if parts:
                check_parts(directory, jobs, manifest, name, owner, kind, rows, parts, successful=job['conclusion'] == 'success')
            elif any('part' in row for row in rows):
                raise ValueError(f'{name}: partitioned rows without assigned parts')
            if results.review(rows, kind, self_test=platform == 'self', parts=parts):
                failed_rows(rows)
                raise ValueError(f'{name}: failed or different scenarios')
            results.timings(rows)
            hg_dates(rows, require_hg, self_test=platform == 'self')
            if require_usage:
                diff_usage(rows)
            if require_child_push:
                child_push(rows)
            if require_flush_exits:
                flush_exits(rows)
            if require_group_push:
                group_push(rows)
            if require_lease_exits:
                lease_exits(rows)
            if require_includes:
                includes_exits(rows)
            if require_atomic:
                atomic_push(rows)
            if require_destinations:
                destination_exits(rows)
            if require_readers:
                reader_exits(rows)
        else:
            # A failed writer control does not invalidate the independent damaged-repository reads.
            errors = []
            try:
                overlap_results.audit(stream, 'macOS' if platform == 'macos-26' else 'Linux',
                                      require_folded=require_folded, require_publication=require_publication,
                                      require_replacement=require_replacement)
            except REVIEW_ERRORS as exc:
                errors.append(str(exc))
            try:
                damage_results.audit(stream)
            except REVIEW_ERRORS as exc:
                errors.append(f'damage: {exc}')
            if errors:
                raise AssertionError('; '.join(errors))
    if job['conclusion'] != 'success':
        raise ValueError(f'{owner}: failed job despite clean archive')
    if require_helper_times:
        first, second = helper_times(job)
        print(f'Linux helper steps: options through revision {first}/600s, HEAD through export {second}/600s')
    return rows


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory', type=Path)
    parser.add_argument('--head', required=True)
    parser.add_argument('--main', action='store_true', help='require the direct fori workflow on main instead of a branch check')
    parser.add_argument('platform', choices=('self', *PLATFORMS))
    parser.add_argument('kind', nargs='?', choices=(*results.KINDS, 'all'),
                        help='one format, all four formats, or omit for an overlap job')
    parser.add_argument('--require-gnu-hg', action='store_true', help='require exact invalid Date line diagnostics')
    parser.add_argument('--require-diff-usage', action='store_true', help='verify exact diff usage and option errors')
    parser.add_argument('--require-folded', action='store_true', help='require folded branch and checkout coverage')
    parser.add_argument('--require-helper-times', action='store_true', help='report both Linux overlap helper durations')
    parser.add_argument('--require-child-push', action='store_true',
                        help='verify paired exit statuses for recursive signing and capability checks')
    parser.add_argument('--require-publication-drafts', choices=('recovery', 'locks'),
                        help='require recovery and packed drafts, or those plus direct lock commits')
    parser.add_argument('--require-table-replacement', action='store_true',
                        help='require early replacement refusal and both second-link rollback controls')
    parser.add_argument('--require-reader-exits', action='store_true',
                        help='verify configured web reader lookup and exit propagation')
    parser.add_argument('--require-push-destinations', action='store_true',
                        help='check paired atomic URL and tracking hook exits')
    parser.add_argument('--require-atomic-push', action='store_true',
                        help='check paired exits for atomic recursive sends and signing without verification')
    parser.add_argument('--require-includes-exits', action='store_true',
                        help='verify every paired force-if-includes exit including retries')
    parser.add_argument('--require-lease-exits', action='store_true',
                        help='verify paired exits for lease changes across destinations and custom receivers')
    parser.add_argument('--require-group-push', action='store_true',
                        help='verify paired exits for remote group lease and signing policy')
    parser.add_argument('--require-flush-exits', action='store_true',
                        help='verify paired push and send-pack exits after a commandless flush')
    parser.add_argument('--against-self', action='store_true',
                        help='compare Linux coverage with the Git control from the same run')
    args = parser.parse_args()
    try:
        audit(args.directory, args.head, args.platform, args.kind, args.require_gnu_hg, args.require_diff_usage,
              require_folded=args.require_folded, against_self=args.against_self, main=args.main,
              require_helper_times=args.require_helper_times, require_readers=args.require_reader_exits,
              require_replacement=args.require_table_replacement,
              require_child_push=args.require_child_push, require_flush_exits=args.require_flush_exits,
              require_group_push=args.require_group_push, require_lease_exits=args.require_lease_exits,
              require_includes=args.require_includes_exits, require_publication=args.require_publication_drafts,
              require_atomic=args.require_atomic_push, require_destinations=args.require_push_destinations)
    except REVIEW_ERRORS as exc:
        parser.error(str(exc))
