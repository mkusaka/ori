"""Reconcile a concurrent writer CI directory or ZIP with its terminal checks."""
import argparse
from collections import Counter
from contextlib import ExitStack
import json
from pathlib import Path
import re
import zipfile

from mixed_cuts import dropped, published
from run import KINDS


WRITERS = {
    'add': ('stage', None), 'commit': ('ref', 'refs/heads/record'),
    'branch': ('ref', 'refs/heads/b{}'), 'push': ('ref', 'refs/heads/in{}'),
    'fetch': ('fetch', 'refs/heads/out{}'), 'stash push': ('stash', 'refs/stash'),
    'stash pop': ('pop', 'refs/stash'), 'stash drop': ('drop', 'refs/stash'),
    'reflog delete': ('delete', 'refs/heads/cuts'), 'update-ref': ('append', 'refs/heads/cuts'),
}
DEPTH = ['--depth=1', '--deepen=1', '--unshallow']


def require(ok, reason):
    if not ok:
        raise ValueError(reason)


def operation(command):
    # Both trace_collector and delay injection put the executable after the last -e pair.
    if command[0] == 'strace':
        last = max(i for i, arg in enumerate(command) if arg == '-e')
        command = command[last+2:]
    tool, op, *args = command
    if op in ('stash', 'reflog'):
        op += ' ' + args[0]
    return Path(tool).name, op


def acknowledgment(row, op, oid):
    expected = row.get('expected')
    require((expected is not None) == (op in WRITERS), f'{op}: missing or unexpected contract')
    if expected is not None:
        action, name, value = expected
        role, target = WRITERS[op]
        destination = row['command'][-1] if op == 'add' else target.format(row['epoch'])
        require((action, name) == (role, destination), f'{op}: wrong contract')
        if action == 'delete':
            require(value == '@{1}', 'wrong cut selector')
        else:
            require(oid.fullmatch(value), f'{op}: invalid object ID')
    actual = row['receipt']
    if row['code'] or expected is None:
        require(actual is None, f'{op}: unexpected receipt')
        return 0
    if op in ('stash drop', 'stash pop'):
        # A concurrent push can change which entry the cut acknowledged.
        value = dropped(row['out'])
        require(oid.fullmatch(value), 'wrong dropped object format')
        expected = [action, name, value]
    require(actual == expected, f'{op}: wrong receipt')
    return 1


def check_stopped(lines):
    rows = [json.loads(line) for line in lines]
    stages = ['parent-linked', 'pruned-before-retirement', 'retired', 'verified']
    require([r['stage'] for r in rows] == stages, 'incomplete stopped stash')
    for key in ('parent', 'tip'):
        require(re.fullmatch('[0-9a-f]{64}', rows[0][key]) and all(r[key] == rows[0][key] for r in rows),
                f'stopped stash changed {key}')
    require(rows[1]['size'] > 0 and rows[1]['pack'].endswith('.pack'), 'missing retired pack')


def check_epoch(epoch, ops, packed, stashes, saved, cut):
    expected = Counter('status commit branch push fetch pack-refs update-ref'.split())
    expected.update([f'entry-{epoch}-0', f'entry-{epoch}-1'])
    expected.update(['stash push', 'reflog delete', 'reflog expire'])
    collectors = 'gc repack'
    if packed and epoch % 4 == 3:
        collectors = 'prune-packed maintenance repack'
    if packed and epoch % 4 == 0:
        collectors = 'gc repack prune-packed maintenance repack gc'
    expected.update(collectors.split())
    if stashes and epoch % 3 != 1:
        expected['stash drop' if epoch % 3 == 2 else 'stash pop'] += 1
    require(ops == expected, f'epoch {epoch}: missing or extra operations')
    # Completion order is not publication order. A cut can consume either tip.
    if cut and cut != saved:
        require(stashes and stashes[-1] == cut, 'cut did not consume the prior tip')
        stashes.pop()
    if saved and cut != saved:
        stashes.append(saved)


def review(lines, log, kind, seed):
    packed = seed == 2002
    marker = f'verified {kind} seed {seed} pack-race {packed}'
    require(log.splitlines()[-1:] == [marker] and log.count(marker) == 1, 'missing or wrong completion')
    require(log.splitlines().count('PASS depth, deepen, unshallow with concurrent commits and strict fsck') == 1,
            'missing or duplicated depth prelude')
    reconcile(lines, log, kind, seed)


def reconcile(lines, log, kind, seed):
    """Check the counters, not the success of cleanup or the enclosing job."""
    packed = seed == 2002
    summaries = re.findall(r'^epochs (\d+) seconds ([\d.]+) delays reached (\d+) results (.+)$', log, re.M)
    require(len(summaries) == 1, 'expected one epoch summary')
    epochs, seconds, delays, outcomes = summaries[0]
    oid = re.compile('[0-9a-f]{40}' if kind.startswith('sha1-') else '[0-9a-f]{64}')
    counts = Counter()
    partial = []
    depth = []
    epoch = hits = receipts = overlaps = 0
    adds = {}
    ops = Counter()
    stashes = []
    first = last = saved = cut = None
    previous = committed = None
    traced = False
    for line in lines:
        row = json.loads(line)
        if 'shallow' in row:
            require(not epoch and oid.fullmatch(row['tip']), 'invalid depth prelude')
            if depth:
                require(row['tip'] == depth_tip, 'depth source changed')
            else:
                depth_tip = row['tip']
            for key in ('fetch', 'commit'):
                require(row[key]['command'] == key and row[key]['code'] == 0, f'failed depth {key}')
            depth.append(row['shallow'])
            continue
        require(type(row['epoch']) is int and row['epoch'] in (epoch, epoch+1) and row['epoch'] > 0,
                'missing or reordered epoch')
        if row['epoch'] != epoch:
            if epoch:
                check_epoch(epoch, ops, packed, stashes, saved, cut)
                previous = committed or previous
                committed = None
            epoch = row['epoch']
            ops.clear()
            adds.clear()
            saved = cut = None
        traced |= row['command'][0] == 'strace'
        tool, op = operation(row['command'])
        require(tool in ('git', 'fori'), 'unknown client')
        ops[row['command'][-1] if op == 'add' else op] += 1
        code = row['code']
        require(type(code) is int and code >= 0, f'{op}: invalid status or signal')
        require(row['end'] >= row['start'], 'reversed time interval')
        if op == 'add':
            require(tool not in adds, 'expected an add from each client')
            adds[tool] = row['start'], row['end']
            if len(adds) == 2:
                starts, ends = zip(*adds.values())
                overlaps += int(max(starts) < min(ends))
        first = row['start'] if first is None else min(first, row['start'])
        last = row['end'] if last is None else max(last, row['end'])
        counts[tool, op, code] += 1
        hits += int(row.get('delay_reached', False))
        receipts += acknowledgment(row, op, oid)
        if op == 'commit' and not code:
            committed = row['receipt'][2]
        if op == 'fetch':
            # The export ref freezes the previous tip before this epoch's commit starts.
            frozen = row['expected'][2]
            require(previous is None or previous == frozen, 'fetch does not match previous commit')
            previous = frozen
        if op == 'stash push':
            if not code or published(row['out'], row.get('err', ''), epoch, row['expected'][2]):
                saved = row['expected'][2]
                if code:
                    partial.append(f'epoch {epoch} stash acknowledged before failure {saved}')
        if op in ('stash pop', 'stash drop'):
            require(stashes and row['expected'][2] == stashes[-1], 'wrong prior stash tip')
            if not code:
                cut = row['receipt'][2]
    check_epoch(epoch, ops, packed, stashes, saved, cut)
    require(depth == (DEPTH if 'PASS depth, deepen, unshallow' in log else []), 'incomplete depth prelude')
    require(epoch == int(epochs) and epoch >= 4, 'short or incomplete schedule')
    require((last-first)/1e9 == float(seconds) >= 600, 'short or inconsistent elapsed time')
    require(hits == int(delays) and bool(hits) == traced, 'delay count differs')
    require(str(sorted(counts.items())) == outcomes, 'command outcomes differ')
    require(overlaps, 'no overlapping add calls')
    require({k[:2] for k in counts} == {k[:2] for k in counts if k[2] == 0}, 'unexercised client operation')
    require(partial == [s for s in log.splitlines() if 'stash acknowledged before failure' in s],
            'failed stash acknowledgments differ')
    print(f'{kind} seed {seed}: {epoch} epochs, {receipts} receipts, '
          f'{len(partial)} failed stash acknowledgments, {overlaps} overlapping add pairs')


def check_kills(log, kind, samples=250):
    lines = iter(log.splitlines())
    header = next(lines, '')
    require(header.startswith('fault target: ') and header.endswith(f' mixed {kind} seed: 3001'),
            'wrong interruption target')
    counts = Counter()
    missed = 0
    line = next(lines, '')
    interposed = line == 'interposed file calls'
    if interposed:
        line = next(lines, '')
    for number in range(samples):
        prefix = f'kill {number} '
        require(line.startswith(prefix), f'missing trial {number}')
        command = line[len(prefix):]
        require(command, 'missing kill target')
        for _ in range(10):
            injection = next(lines, '')
            require(re.fullmatch(r"inject \('[a-zA-Z0-9_-]+', [1-9][0-9]*\)", injection), 'missing injection')
            site = injection[len('inject '):]
            line = next(lines, '')
            if line.startswith(f'not injected {site} exit '):
                missed += 1
                continue
            if interposed:
                require(line == f'parked {site}', 'missing interposed stop')
                line = next(lines, '')
            require(line.startswith(f'killed {site} stale locks: '), f'wrong checkpoint at trial {number}')
            counts[command, site] += 1
            break
        else:
            raise ValueError(f'trial {number} never reached a checkpoint')
        line = next(lines, '')
    expected = {f'kill count {count} {command} {site}' for (command, site), count in counts.items()}
    while line.startswith('kill count '):
        require(line in expected, 'unexpected or duplicate kill count')
        expected.remove(line)
        line = next(lines, '')
    require(not expected and line == f'not injected: {missed}', 'incomplete injection counts')
    require(list(lines) == [f'recovered {samples} kills'], 'missing recovery verdict')
    print(f'{kind} seed 3001: {samples} recovered kills, {missed} missed attempts')


def audit(path, kind, seed):
    with ExitStack() as stack:
        archive = None if path.is_dir() else stack.enter_context(zipfile.ZipFile(path))

        def member(name):
            if archive is None:
                return stack.enter_context((path/name).open('rb'))
            require(archive.namelist().count(name) == 1, f'missing or duplicate {name}')
            return stack.enter_context(archive.open(name))

        log = member('run.log').read().decode()
        if seed == 3001:
            return check_kills(log, kind)
        if kind == 'sha256-reftable' and seed == 2002:
            check_stopped(member('stopped.jsonl'))
        review(member('receipts.jsonl'), log, kind, seed)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('path', type=Path)
    parser.add_argument('kind', choices=KINDS)
    parser.add_argument('seed', type=int, choices=(2001, 2002, 3001))
    args = parser.parse_args()
    audit(args.path, args.kind, args.seed)
