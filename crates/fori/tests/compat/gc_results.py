"""Check GC publication boundaries separately from ordinary retry equality."""
import argparse
from collections import Counter
import json
import os
from pathlib import Path
import re
from zipfile import BadZipFile, ZipFile

import gc_faults
import io_assignments
import io_delta
import io_platform
from late_retry import GC_OUTPUTS


PREFIX = 'verified GC expiry prefix '
DISK = 'full disk gc-full fori '
TARGETS = 'site targets gc-full '
PHASES = dict(start=13, append=60, compact=52, idle=2, objects=60) | {'pack-refs': 2}


def storage_targets(events, kind):
    # The expiry checker fixes the prefix through the last manifest. Do not
    # let the archive itself choose the subsequent publication schedule.
    tmp = '.git/objects/pack/tmp'
    graph = '.git/objects/info/commit-graph'
    width = {'sha1-reftable': 40, 'sha256-reftable': 64}[kind]
    links = [path for op, n, path in events if op == 'link' and n == 6]
    if len(links) != 1 or not re.fullmatch(r'\.git/objects/pack/pack-[0-9a-f]{%d}\.pack' % width, links[0]):
        raise ValueError('wrong GC pack name or object format')
    stem = links[0].removesuffix('.pack')
    expected = [('write', n, tmp) for n in (24, 25, 26)]
    for n in (1, 2, 3):
        expected.extend([('fsync', n, tmp), ('close', n+19, tmp)])
    expected.extend([('write', 27, tmp), ('write', 28, tmp), ('close', 23, tmp)])
    expected.extend(('link', n, stem + suffix) for n, suffix in enumerate(('.pack', '.keep', '.rev', '.idx'), 6))
    for n, directory, name in ((29, '.git/info/', 'refs'), (30, '.git/objects/info/', 'packs')):
        expected.extend([('write', n, directory+'tmp'), ('close', n-5, directory+'tmp'),
                         ('rename', n-22, directory+name)])
    expected.extend([('write', 31, graph+'.lock'), ('fsync', 4, graph+'.lock'),
                     ('close', 26, graph+'.lock'), ('rename', 9, graph)])
    if events[-len(expected):] != expected:
        raise ValueError('wrong GC storage targets or publication order')


def compare(events, verdicts, evidence, totals, *, report_kind=None):
    phases = gc_faults.phases(events)
    counts = Counter()
    failures = paired = late_failures = classified = 0
    incomplete = []
    # The four server writes precede the graph. A pair of matching log lines
    # alone would also accept the graph at 23 when the tracer missed all four.
    git = {n: (ordinal, path) for n, _, ordinal, path in io_delta.gc_stops()}
    for n, ordinal in ((24, 17), (25, 21), (26, 19), (31, 27)):
        git[n] = ordinal, GC_OUTPUTS[n]
    for event, (phase, ranges) in phases.items():
        op, n, _ = event
        modes = [('ENOSPC', 28), ('EIO', 5)]
        if op == 'write':
            modes.insert(0, ('full disk', 28))
        for mode, error in modes:
            site = repr((*event, error))
            key = 'gc-full', mode, site
            passed = verdicts[key] == 'passed'
            stopped = verdicts[key].startswith('classified: ')
            rows = [f'{PREFIX}{phase} {ranges} {site}']
            if op == 'write':
                if n in git:
                    ordinal, name = git[n]
                    peer = repr(('write', ordinal, '.git/' + name, error))
                    pair = f"gc-full {site} Git {peer} full {mode == 'full disk'}"
                    rows.append('late counterpart ' + pair)
                    if passed:
                        paired += 1
                elif n in (27, 28) and not stopped and verdicts[key] != 'failure: no equivalent Git fault':
                    raise ValueError(f'expected a private GC write without a Git counterpart at {site}')
                if passed:
                    rows.append(f'PASS retry state gc-full {site}')
                    if n in git:
                        rows.append('verified late Git retry ' + pair)
                elif stopped:
                    classified += 1
                elif n >= 8:
                    late_failures += 1
            if mode == 'full disk':
                packs = int(n >= 29)
                rows.insert(0, f"{DISK}{site} before status 128 {{'packs': {packs}, 'indexes': {packs}}}")
                if passed or stopped:
                    rows.append(f"{DISK}{site} after status 0 {{'packs': 1, 'indexes': 1}}")
            complete = evidence.get(key) == rows
            if report_kind and op == 'close' and n in (20, 21):
                print(report_kind, 'pack close', n, mode, f'prefix={complete}', verdicts[key])
            if not complete:
                incomplete.append(f'{mode} {site}: {verdicts[key]}')
            counts[phase] += 1
            failures += not (passed or stopped)
    if totals != (paired, late_failures):
        raise ValueError(f'wrong GC late retry counts: expected {(paired, late_failures)}, got {totals}')
    if counts != PHASES:
        raise ValueError(f'wrong GC phase counts: {counts}')
    if incomplete:
        total = sum(counts.values())
        raise ValueError(f'missing or shifted GC publication: {len(incomplete)}/{total} incomplete; '
                         f'reported late counts {paired} verified, {late_failures} failed; first four: '
                         + '; '.join(incomplete[:4]))
    return sum(counts.values()), paired, failures, classified


def review(lines, kind, *, platform=None, report_closes=False):
    targets, markers, evidence, totals = [], [], {}, {}

    def collect():
        pending = []
        verdicts = ('verified site ', 'FAIL ', *io_delta.GC_CLASSES)
        for line in lines:
            if line.startswith(TARGETS):
                targets.append(line[len(TARGETS):])
            if line.startswith((PREFIX, DISK, 'late counterpart gc-full ', 'PASS retry state gc-full ',
                                'verified late Git retry gc-full ')):
                pending.append(line)
                if len(pending) > 6:
                    raise ValueError('too many GC publication receipts')
            if line.startswith(verdicts):
                body = next(line[len(prefix):] for prefix in verdicts if line.startswith(prefix))
                match = io_delta.SITE.match(body)
                if pending and (not match or match[1] != 'gc-full'):
                    raise ValueError('displaced GC publication evidence')
                if pending:
                    evidence[match.groups()[:3]] = pending
                    pending = []
            yield line
        if pending:
            raise ValueError('trailing GC publication evidence')

    writers, sites, _ = io_delta.read_log(collect(), kind, platform=platform, require_targets=True,
                                         gc=markers, late_counts=totals)
    if 'gc-full' not in writers:
        raise ValueError('missing GC baseline')
    raw, = targets
    events = [tuple(e) for e in json.loads(raw)]
    storage_targets(events, kind)
    result = compare(events, sites, evidence, totals.get('gc-full'), report_kind=kind if report_closes else None)
    io_delta.gc_recovery(sites, markers)
    return result


def saved_log(inputs, name, kind, owner):
    run, attempt, head, owners, artifacts, files = inputs
    job, phases = owners.get(name, ({}, None))
    artifact = artifacts.get(name)
    if not job or not artifact:
        raise ValueError('missing job or manifest entry')
    branch = job['head_branch']
    if (job['workflow_name'] != 'fori mixed' or not branch.startswith('fori-ci/mixed-io-')
            or artifact['workflow_run']['head_branch'] != branch):
        raise ValueError('wrong GC workflow or branch')
    if job['name'] != owner:
        raise ValueError(f'wrong GC assignment: expected {owner}')
    restore = 'Restore interposable clients and install runtime dependencies'
    trial, publish = 'Trial '+name, 'Publish '+name
    status = phases.get('Trial') if phases else None
    steps = [(s['name'], s['conclusion']) for s in job['steps'] if s['name'] in (restore, trial, publish)]
    if (job['status'] != 'completed' or job['conclusion'] not in ('success', 'failure') or not job['runner_id']
            or status not in ('success', 'failure') or status == 'failure' and job['conclusion'] != 'failure'
            or steps != [(restore, 'success'), (trial, status), (publish, 'success')]):
        raise ValueError('need completed GC trial after restore and successful publication')
    with io_assignments.zip_evidence(name, files, artifact) as (state, stream):
        if stream is None or os.fstat(stream.fileno()).st_size != artifact['size_in_bytes']:
            raise ValueError(f'{state}: missing or wrong size GC archive')
        print(f"run={run} attempt={attempt} head={head} job={job['id']} artifact={artifact['id']} "
              f"trial={status} job result={job['conclusion']}")
        with ZipFile(stream) as archive:
            member = kind + '.log'
            if archive.namelist().count(member) != 1:
                raise ValueError(f'need one {member}')
            yield from io_delta.member(archive, member)


def audit(directory, platform, head=None):
    assigned = sorted(key for key, writers in io_delta.writer_plan(platform).items()
                      if key[1].endswith('-reftable') and 'gc-full' in writers)
    if sorted(kind for _, kind in assigned) != ['sha1-reftable', 'sha256-reftable']:
        raise ValueError('need both reftable GC assignments')
    if head is not None:
        if (directory/'jobs.json').stat().st_size > 8 << 20:
            raise ValueError('oversized job snapshot')
        inputs = io_assignments.inputs(directory)
        if str(inputs[0]) != directory.name or inputs[2] != head:
            raise ValueError('wrong GC run or head')
        schedule = io_platform.schedule(platform)
        logs = ((name, platform, kind, saved_log(inputs, name[:-4], kind, schedule[name[:-4]][1]))
                for name, kind in assigned)
    else:
        logs = io_delta.logs(directory)
    remaining = set(assigned)
    valid = True
    for name, system, kind, lines in logs:
        if system != platform or (name, kind) not in remaining:
            continue
        remaining.remove((name, kind))
        try:
            prefixes, pairs, failures, classified = review(lines, kind, platform=platform, report_closes=True)
            print(name, kind, 'prefixes', prefixes, 'paired retries', pairs, 'ordinary failures', failures,
                  'classified non-passes', classified)
            valid &= failures == classified == 0
        except (OSError, KeyError, TypeError, ValueError, RuntimeError, BadZipFile) as exc:
            print(name, kind, 'incomplete:', exc)
            valid = False
    for name, kind in sorted(remaining):
        print(name, kind, 'missing GC log')
    return valid and not remaining


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory', type=Path)
    parser.add_argument('platform', choices=io_delta.SYSTEMS)
    parser.add_argument('--head', help='require matching original jobs and artifact digests at this full revision')
    args = parser.parse_args()
    try:
        raise SystemExit(not audit(args.directory, args.platform, args.head))
    except (OSError, KeyError, TypeError, ValueError, BadZipFile) as exc:
        parser.error(str(exc))
