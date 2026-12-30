"""Check GC publication boundaries separately from ordinary retry equality."""
import argparse
from collections import Counter
import json
from pathlib import Path
from zipfile import BadZipFile

import gc_faults
import io_delta
from late_retry import GC_OUTPUTS


PREFIX = 'verified GC expiry prefix '
DISK = 'full disk gc-full fori '
TARGETS = 'site targets gc-full '
PHASES = dict(start=13, append=60, compact=52, idle=2, objects=60) | {'pack-refs': 2}


def compare(events, verdicts, evidence, totals):
    phases = gc_faults.phases(events)
    counts = Counter()
    failures = paired = late_failures = 0
    incomplete = []
    # The four server writes precede the graph. A pair of matching log lines
    # alone would also accept the graph at 23 when the tracer missed all four.
    git = {n: (ordinal, path) for n, _, ordinal, path in io_delta.gc_stops()}
    for n, ordinal in ((24, 17), (25, 21), (26, 19), (31, 27)):
        git[n] = ordinal, GC_OUTPUTS[n]
    writes = {n: path for op, n, path in phases if op == 'write'}
    if ([writes.get(n) for n in range(24, 29)] != ['.git/objects/pack/tmp'] * 5
            or writes.get(31) != '.git/objects/info/commit-graph.lock'):
        raise ValueError('wrong GC pack or graph write targets')
    for event, (phase, ranges) in phases.items():
        op, n, _ = event
        modes = [('ENOSPC', 28), ('EIO', 5)]
        if op == 'write':
            modes.insert(0, ('full disk', 28))
        for mode, error in modes:
            site = repr((*event, error))
            key = 'gc-full', mode, site
            passed = verdicts[key] == 'passed'
            rows = [f'{PREFIX}{phase} {ranges} {site}']
            if op == 'write':
                if n in git:
                    ordinal, name = git[n]
                    peer = repr(('write', ordinal, '.git/' + name, error))
                    pair = f"gc-full {site} Git {peer} full {mode == 'full disk'}"
                    rows.append('late counterpart ' + pair)
                    if passed:
                        paired += 1
                elif n in (27, 28) and verdicts[key] != 'failure: no equivalent Git fault':
                    raise ValueError(f'expected a private GC write without a Git counterpart at {site}')
                if passed:
                    rows.append(f'PASS retry state gc-full {site}')
                    if n in git:
                        rows.append('verified late Git retry ' + pair)
                elif n >= 8:
                    late_failures += 1
            if mode == 'full disk':
                packs = int(n >= 29)
                rows.insert(0, f"{DISK}{site} before status 128 {{'packs': {packs}, 'indexes': {packs}}}")
                if passed:
                    rows.append(f"{DISK}{site} after status 0 {{'packs': 1, 'indexes': 1}}")
            if evidence.get(key) != rows:
                incomplete.append(f'{mode} {site}: {verdicts[key]}')
            counts[phase] += 1
            failures += not passed
    if totals != (paired, late_failures):
        raise ValueError(f'wrong GC late retry counts: expected {(paired, late_failures)}, got {totals}')
    if counts != PHASES:
        raise ValueError(f'wrong GC phase counts: {counts}')
    if incomplete:
        total = sum(counts.values())
        raise ValueError(f'missing or shifted GC publication: {len(incomplete)}/{total} incomplete; '
                         f'reported late counts {paired} verified, {late_failures} failed; first four: '
                         + '; '.join(incomplete[:4]))
    return sum(counts.values()), paired, failures


def review(lines, kind):
    targets, markers, evidence, totals = [], [], {}, {}

    def collect():
        pending = []
        for line in lines:
            if line.startswith(TARGETS):
                targets.append(line[len(TARGETS):])
            if line.startswith((PREFIX, DISK, 'late counterpart gc-full ', 'PASS retry state gc-full ',
                                'verified late Git retry gc-full ')):
                pending.append(line)
                if len(pending) > 6:
                    raise ValueError('too many GC publication receipts')
            if line.startswith(('verified site ', 'FAIL ')):
                match = io_delta.SITE.match(line.removeprefix('verified site ').removeprefix('FAIL '))
                if pending and (not match or match[1] != 'gc-full'):
                    raise ValueError('displaced GC publication evidence')
                if pending:
                    evidence[match.groups()[:3]] = pending
                    pending = []
            yield line
        if pending:
            raise ValueError('trailing GC publication evidence')

    writers, sites, _ = io_delta.read_log(collect(), kind, require_targets=True, gc=markers, late_counts=totals)
    if 'gc-full' not in writers:
        raise ValueError('missing GC baseline')
    raw, = targets
    events = [tuple(e) for e in json.loads(raw)]
    result = compare(events, sites, evidence, totals.get('gc-full'))
    io_delta.gc_recovery(sites, markers)
    return result


def audit(directory, platform):
    remaining = {key for key, writers in io_delta.writer_plan(platform).items()
                 if key[1].endswith('-reftable') and 'gc-full' in writers}
    if len(remaining) != 2:
        raise ValueError('need both reftable GC assignments')
    valid = True
    for name, system, kind, lines in io_delta.logs(directory):
        if system != platform or (name, kind) not in remaining:
            continue
        remaining.remove((name, kind))
        try:
            prefixes, pairs, failures = review(lines, kind)
            print(name, kind, 'prefixes', prefixes, 'paired retries', pairs, 'ordinary failures', failures)
            valid &= failures == 0
        except (ValueError, RuntimeError) as exc:
            print(name, kind, 'incomplete:', exc)
            valid = False
    for name, kind in sorted(remaining):
        print(name, kind, 'missing GC log')
    return valid and not remaining


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory', type=Path)
    parser.add_argument('platform', choices=io_delta.SYSTEMS)
    args = parser.parse_args()
    try:
        raise SystemExit(not audit(args.directory, args.platform))
    except (OSError, ValueError, BadZipFile) as exc:
        parser.error(str(exc))
