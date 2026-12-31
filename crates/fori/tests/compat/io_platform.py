"""Attribute numbered writer logs and retirement markers to one native I/O matrix."""
import argparse
from collections import Counter
from pathlib import Path
import re
from zipfile import BadZipFile, ZipFile

from durability_results import TOTAL as DURABILITY_ROWS
from io_assignments import inputs, zip_evidence
from io_delta import member
from mixed_jobs import KINDS, SYSTEMS, io_jobs, mac_io_pairs
from replay_io import receipts
from retirement_results import review as review_retirements


# Explicit retirement lines (files, reftable). Merge cleanup has its own markers.
RETIREMENTS = {
    'commit-staged': (87, 78), 'import-checkpoint': (17, 18), 'merge-pending': (53, 53),
    'cherry-pick': (19, 19), 'module-rm-embedded': (4, 4), 'module-rm-populated': (4, 4),
    'refs-migrate': (32, 32), 'merge-driver': (8, 8), 'push-quiet': (8, 8),
}


def schedule(platform):
    linux = 'ubuntu-24.04-arm' if platform == 'macos-26' else platform
    rows = [row for row in io_jobs(linux) if row['os'] == platform and row['shard'] != 'volume']
    owners = {}
    if platform == 'macos-26':
        for pair in mac_io_pairs(rows):
            first, second = pair['shard'], pair['peer']['shard']
            owners[first] = owners[second] = f'writer errors {platform} {first} and {second}'
    else:
        owners = {row['shard']: f"writer errors {platform} {row['shard']}" for row in rows}
    selected = set()
    plan = {}
    for row in rows:
        selections = []
        for group in row['writers'].splitlines():
            kind, *writers = group.split()
            for writer in writers:
                if writer in RETIREMENTS:
                    key = kind, writer
                    if key in selected:
                        raise ValueError(f'duplicate selection: {key}')
                    selected.add(key)
                    selections.append(key)
        shard = row['shard']
        plan[f'writer-errors-{platform}-{shard}'] = row, owners[shard], selections
    if selected != {(kind, writer) for kind in KINDS for writer in RETIREMENTS}:
        raise ValueError('incomplete retirement plan')
    return plan


def writer_evidence(stream, row):
    """Reconcile ordinary sites and retirement labels on the verified open file."""
    valid = True
    verified = 0
    with ZipFile(stream) as archive:
        for group in row['writers'].splitlines():
            kind, *writers = group.split()
            try:
                results = review_retirements(member(archive, kind + '.log'), kind, platform=row['os'],
                                             require_targets=True, require_migration=True)
            except ValueError as error:
                print(f'  {kind} invalid writer evidence: {str(error)[:256]}')
                valid = False
                continue
            for writer in writers:
                if writer not in RETIREMENTS:
                    continue
                result = results.get(writer, 'missing retirement baseline')
                if isinstance(result, int):
                    verified += 1
                else:
                    print(f'  {kind} {writer}: {result}')
                    valid = False
    return valid, verified


def audit(directory, platform, expected_head, *, require_writer_evidence=False):
    run, attempt, head, owners, artifacts, files = inputs(directory)
    if head != expected_head or not re.fullmatch('[0-9a-f]{40}', head):
        raise ValueError('wrong or abbreviated checkout')
    plan = schedule(platform)
    observed = owners.keys() | artifacts.keys() | files.keys()
    for name in observed:
        if name == 'writer-errors-ubuntu-24.04-volume':
            continue
        match = re.fullmatch(r'writer-errors-(ubuntu-24\.04(?:-arm)?|macos-26)-\d+', name)
        if not match or (match[1] == platform and name not in plan):
            raise ValueError(f'unexpected archive: {name}')
        if platform != 'macos-26' and match[1] not in ('macos-26', platform):
            raise ValueError('wrong numbered Linux platform')
    print(f'run={run} attempt={attempt} head={head} platform={platform}')
    totals = Counter()
    archived = successful = covered = assigned_rows = 0
    reconciled = exact = 0
    for name, (row, owner, selections) in plan.items():
        job, phases = owners.get(name, ({}, None))
        if job and job['name'] != owner:
            raise ValueError(f'{name}: expected {owner}')
        artifact = artifacts.get(name, {})
        phases = phases or {}
        trial, publish = phases.get('Trial', '-'), phases.get('Publish', '-')
        state = job.get('conclusion') or job.get('status', 'missing')
        markers = Counter()
        with zip_evidence(name, files, artifact) as (evidence, stream):
            print(f"{name} job={job.get('id', '-')} artifact={artifact.get('id', '-')} "
                  f'{evidence} state={state} trial={trial} publish={publish}')
            if stream is None:
                continue
            errors = []
            counts = receipts(files[name], row, retirements=markers, stream=stream, durability_errors=errors)
            for error in errors:
                print(f'  invalid durability partition: {error}')
            unexpected = {(kind, writer) for kind, writer, _ in markers} - set(selections)
            if unexpected:
                raise ValueError(f'{name}: unassigned retirement markers {sorted(unexpected)}')
            totals.update(counts)
            archived += 1
            valid = True
            if require_writer_evidence:
                valid, verified = writer_evidence(stream, row)
                if counts['baseline_failures']:
                    print(f"  failed writer baselines={counts['baseline_failures']}")
                    valid = False
                exact += verified
                reconciled += valid
            if (not errors and type(job.get('runner_id')) is int and job['runner_id'] > 0
                    and job['status'] == 'completed' and publish == 'success'):
                # A failed writer can publish a complete, independently verified durability log.
                if state == trial == 'success' or (state == 'failure' and trial in ('success', 'failure')):
                    assigned_rows += counts['durability']
                if valid and state == trial == 'success':
                    successful += 1
        for kind, writer in selections:
            verified = markers[kind, writer, 'verified']
            failed = markers[kind, writer, 'FAIL']
            expected = RETIREMENTS[writer][kind.endswith('-reftable')]
            cleanup = markers[kind, writer, 'cleanup']
            required_cleanup = 4 if writer == 'merge-driver' else 0
            if verified == expected and not failed and cleanup == required_cleanup:
                covered += 1
            extra = f' cleanup={cleanup}/4' if required_cleanup else ''
            print(f'  {kind} {writer} verified-lines={verified}/{expected} failure-lines={failed}{extra}')
    required = len(KINDS) * len(RETIREMENTS)
    print(f'archives={archived}/{len(plan)} successful-handoffs={successful}/{len(plan)} '
          f"writers={totals['writers']} trials={totals['passed']}/{totals['planned']} "
          f"failures={totals['failures']} retirement-markers={covered}/{required} classified={totals['classified']}")
    print(f"durability={totals['durability']}/{DURABILITY_ROWS} assigned={assigned_rows}/{DURABILITY_ROWS}")
    if require_writer_evidence:
        print(f'writer-evidence={reconciled}/{len(plan)} ordered-retirements={exact}/{required}')
    return int((require_writer_evidence and exact != required) or assigned_rows != DURABILITY_ROWS
               or successful != len(plan) or covered != required or bool(totals['failures'])
               or totals['passed'] != totals['planned'])


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory', type=Path)
    parser.add_argument('platform', choices=SYSTEMS)
    parser.add_argument('head', help='full expected commit for this writer plan')
    parser.add_argument('--require-writer-evidence', action='store_true',
                        help='verify ordered site targets, retirement labels and migration reservations')
    args = parser.parse_args()
    try:
        raise SystemExit(audit(args.directory, args.platform, args.head,
                               require_writer_evidence=args.require_writer_evidence))
    except (BadZipFile, KeyError, OSError, TypeError, ValueError) as error:
        parser.error(str(error))
