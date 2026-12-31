"""Audit receiver rejection and tracking retries in native mixed-io archives."""
import argparse
from collections import Counter
import json
from pathlib import Path
import re
from zipfile import BadZipFile

import io_delta
import push_faults
import retry_tables


MAINTENANCE = '../source/.git/objects/maintenance.lock'
DISK = 'full disk push fori '
PIN = 'verified push receiver unchanged through tracking retry '
STATE = 'PASS retry state push '
COUNTERPART = 'push receiver counterpart '
REJECTED = 'verified push receiver retry '
OPTIONAL = ('successful fault fori push ', 'successful fault Git push ', 'optional in both push ')
RECEIPTS = (PIN, STATE, COUNTERPART, REJECTED, 'late counterpart push ', 'verified late Git retry push ',
            io_delta.MAINTENANCE + 'push ', io_delta.PUBLISHED + 'push ')


def schedule(events, kind):
    rejected = push_faults.receiver_close(events)
    maintenance = ('close', 1, MAINTENANCE)
    compact = retry_tables.final_compaction('push', events) if kind == 'sha1-reftable' else set()
    phases = push_faults.phases(events, kind.endswith('-reftable'), compact)
    # Older phase readers allowed background maintenance. Only credit the
    # foreground fixture with the close between publication and local tracking.
    publication = next(i for i, event in enumerate(events) if event[::2] == push_faults.RECEIVED)
    first_local = events.index(next(iter(phases)))
    if ([e for e in events if e[2] == MAINTENANCE] != [maintenance]
            or maintenance not in events[publication+1:first_local]):
        raise ValueError('missing or misplaced receiver maintenance close')
    phases[rejected] = 'rejection'
    phases[maintenance] = 'maintenance'
    trials = {}
    for event, phase in phases.items():
        for mode, error in [('ENOSPC', 28), ('EIO', 5)] + ([('full disk', 28)] if event[0] == 'write' else []):
            trials['push', mode, repr((*event, error))] = phase, event, error
    return trials


def git_site(text, event, error, peers):
    # The sender and Git can have different global ordinals. The peer of one
    # native event must not change between ENOSPC, EIO and full-disk trials.
    op, _, path = event
    if path == '.git/reftable/tmp':
        path = '.git/reftable/0x000000000001-0x000000000006-#.temp'
    if op == 'link':
        op = 'rename'
    match = re.fullmatch(r"\('([a-z]+)', ([1-9][0-9]*), '([^']+)', (5|28)\)", text)
    if (not match or (match[1], match[3], match[4]) != (op, path, str(error))
            or peers.setdefault(event, match[2]) != match[2]):
        raise ValueError(f'missing or shifted Git counterpart for {event}')


def review(lines, kind, *, platform=None):
    receipts = {}
    targets = []

    def collect():
        pending = []
        for line in lines:
            if line.startswith('site targets push '):
                targets.append(line.removeprefix('site targets push '))
            if (line.startswith(RECEIPTS) or (line.startswith(DISK) and "'.git/" in line)
                    or (line.startswith(OPTIONAL) and (MAINTENANCE in line or "'.git/" in line))):
                if len(pending) == 8:
                    raise ValueError('too many push receipts before the ordinary verdict')
                pending.append(line)
            if pending and line.startswith(('verified site ', 'FAIL ', 'site targets ', 'site trials ')):
                match = io_delta.SITE.fullmatch(line.removeprefix('verified site '))
                if not match or match[1] != 'push':
                    raise ValueError(f'push receipts without a matching pass: {line[:160]}')
                receipts[match.groups()[:3]] = pending
                pending = []
            yield line
        if pending:
            raise ValueError('trailing push receipts')

    pairs = {}
    writers, sites, _ = io_delta.read_log(collect(), kind, platform=platform, require_targets=True, pairs=pairs)
    if 'push' not in writers:
        return None
    data, = targets
    events = [tuple(e) for e in json.loads(data)]
    trials = schedule(events, kind)
    if trials.keys() - sites.keys():
        raise ValueError('missing push trials')
    peers = {}
    head = None
    for key, outcome in sites.items():
        writer, mode, site = key
        if writer != 'push':
            continue
        if outcome != 'passed':
            raise ValueError(f'{mode} {site}: {outcome}')
        actual = receipts.get(key, [])
        state = STATE + site
        if key not in trials:
            # The object transfer can have retry images of its own, but no tracking pins.
            if actual and actual != [state]:
                raise ValueError(f'unexpected push evidence for {site}')
            continue
        phase, event, error = trials[key]
        if phase == 'rejection':
            prefix = COUNTERPART + site + ' Git '
            if not actual or not actual[0].startswith(prefix):
                raise ValueError(f'missing Git receiver close for {site}')
            git_site(actual[0][len(prefix):], event, error, peers)
            expected = [actual[0], state, REJECTED + site]
        elif phase == 'maintenance':
            expected = ['successful fault fori push ' + site, state, 'successful fault Git push ' + site,
                        f'optional in both push {site} {site}']
        else:
            pin = f'{PIN}{phase} {site}'
            expected = [pin, state]
            if phase == 'compact':
                if key not in pairs:
                    raise ValueError(f'missing Git compaction retry for {site}')
                git_site(pairs[key], event, error, peers)
                pair = f"push {site} Git {pairs[key]} full {mode == 'full disk'}"
                expected = [io_delta.MAINTENANCE + 'push [(1, 6)]', io_delta.PUBLISHED + 'push ' + site,
                            pin, 'late counterpart ' + pair, state, 'verified late Git retry ' + pair]
                if event[0] == 'close':
                    expected.insert(3, 'successful fault Git push ' + pairs[key])
                    expected.insert(0, 'successful fault fori push ' + site)
            if mode == 'full disk':
                if head is None:
                    stamp = actual and re.search(r"\{'HEAD': '[0-9a-f]{10}'\}$", actual[0])
                    if not stamp:
                        raise ValueError('missing full-disk push HEAD')
                    head = stamp[0]
                status = 0 if phase == 'compact' else 128
                expected.insert(0, f'{DISK}{site} before status {status} {head}')
                expected.append(f'{DISK}{site} after status 0 {head}')
        if actual != expected:
            raise ValueError(f'incomplete or misplaced {phase} evidence for {mode} {site}')
    return Counter(phase for phase, _, _ in trials.values())


def audit(directory, platform):
    remaining = {key for key, writers in io_delta.writer_plan(platform).items() if 'push' in writers}
    if len(remaining) != 4:
        raise ValueError('need four push assignments')
    valid = True
    for name, system, kind, lines in io_delta.logs(directory):
        if system != platform:
            continue
        try:
            counts = review(lines, kind, platform=platform)
            if counts is None:
                continue
            if (name, kind) not in remaining:
                raise ValueError('unassigned push writer')
            remaining.remove((name, kind))
            print(name, kind, dict(counts))
        except (ValueError, RuntimeError) as exc:
            print(name, kind, 'incomplete:', exc)
            valid = False
    for name, kind in sorted(remaining):
        print(name, kind, 'missing verified push writer')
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
