"""Verify one completed fori-ci/check job from its cached snapshots and artifact."""
import argparse
import os
from pathlib import Path
import re
from zipfile import BadZipFile

from io_assignments import snapshot, zip_evidence
import overlap_results
import results


PLATFORMS = ('ubuntu-24.04-arm', 'ubuntu-24.04', 'macos-26')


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


def evidence(directory, head, name, owner, required):
    if not re.fullmatch('[0-9a-f]{40}', head) or not re.fullmatch('[1-9][0-9]*', directory.name):
        raise ValueError('need a numbered run directory and exact head')
    run = int(directory.name)
    for key in ('jobs', 'artifacts'):
        if (directory / (key + '.json')).stat().st_size > 8 << 20:
            raise ValueError(f'oversized {key} snapshot')
    jobs = snapshot(directory, 'jobs')
    # Artifact metadata does not identify which attempt produced the bytes.
    if any((j['run_id'], j['run_attempt'], j['head_sha']) != (run, 1, head)
           or j['workflow_name'] != 'fori branch' for j in jobs):
        raise ValueError('wrong workflow, run, head or attempt')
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
    if (not job['runner_id'] or job['status'] != 'completed' or job['conclusion'] != 'success'
            or phases != [(label, 'success') for label in (*required, 'upload')]):
        raise ValueError(f'{owner}: need successful checks and publication in order')
    artifacts = [a for a in snapshot(directory, 'artifacts') if a['name'] == name]
    if len(artifacts) != 1:
        raise ValueError(f'expected one artifact: {name}')
    artifact = artifacts[0]
    source = artifact['workflow_run']
    if (source['id'] != run or source['head_sha'] != head or not source['head_branch'].startswith('fori-ci/check')
            or any(j['head_branch'] != source['head_branch'] for j in jobs)):
        raise ValueError(f'{name}: wrong artifact run, branch or head')
    return job['id'], artifact


def hg_dates(rows, require_match):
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
               or e.get('candidate_unchanged') is not True for e in errors):
            raise ValueError('need paired Hg refusals and unchanged candidate state at all five steps')


def audit(directory, head, platform, kind=None, require_hg=False):
    if require_hg and (not kind or platform in ('self', 'macos-26')):
        raise ValueError('the GNU Hg diagnostic check needs a Linux native comparison')
    name, owner, phases = assignment(platform, kind)
    job, artifact = evidence(directory, head, name, owner, phases)
    with zip_evidence(name, {name: directory / (name + '.zip')}, artifact) as (_, stream):
        if os.fstat(stream.fileno()).st_size != artifact['size_in_bytes']:
            raise ValueError(f'{name}: wrong ZIP size')
        if kind:
            rows = results.load_zip(stream)
            if results.review(rows, kind, self_test=platform == 'self'):
                raise ValueError(f'{name}: failed or different scenarios')
            results.timings(rows)
            hg_dates(rows, require_hg)
        else:
            overlap_results.audit(stream, 'macOS' if platform == 'macos-26' else 'Linux')
    print(f"run={directory.name} head={head} job={job} artifact={artifact['id']} {name}")


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory', type=Path)
    parser.add_argument('--head', required=True)
    parser.add_argument('platform', choices=('self', *PLATFORMS))
    parser.add_argument('kind', nargs='?', choices=results.KINDS, help='omit for an overlap job')
    parser.add_argument('--require-gnu-hg', action='store_true', help='require exact invalid Date line diagnostics')
    args = parser.parse_args()
    try:
        audit(args.directory, args.head, args.platform, args.kind, args.require_gnu_hg)
    except (AssertionError, BadZipFile, KeyError, OSError, TypeError, ValueError) as exc:
        parser.error(str(exc))
