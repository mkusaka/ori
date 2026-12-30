"""Compare GC retries from the same interrupted reftable stack, not just the same seed."""
import argparse
from contextlib import nullcontext
import errno
import json
import re
from pathlib import Path
from tempfile import TemporaryDirectory

import io_errors
import writers
from overlap import FORI, GIT, Repo, argv, build_trace, check, require_dynamic
from upkeep_faults import locks, original_tables, private_stamp, receipts, table_inventory, verify


WRITER = 'gc-full'
ROOT = 'repo/.git/reftable/'


def stack(repo):
    return table_inventory(repo, clean=True)[0]


def log_rows(snapshot):
    rows = {}
    for _, layer in snapshot[1]:
        for key, value in layer.items():
            if isinstance(key, tuple) and key[0] == 'log':
                log = rows.setdefault(key[1], {})
                if value is None:
                    log.pop(key[2], None)
                else:
                    log[key[2]] = value
    return {name: log for name, log in rows.items() if log}


def check_logs(original, snapshot, *, complete):
    # Each named expiry is one transaction. Empty logs still exist; their
    # zero-endpoint placeholders are not deletion records or visible entries.
    current = log_rows(snapshot)
    check(original and original.keys() == current.keys(), 'lost or invented a reflog')
    expired = []
    for name, before in original.items():
        after = current[name]
        if not complete and before == after:
            continue
        last = max(before)
        zero = '0' * len(before[last][0])
        for key, value in after.items():
            # Compaction can terminate the empty message; compare its exact bytes to Git on retry.
            check(key > last and value[:-1] == (zero, zero, b'', b'', 0, 0) and value[-1] in (b'', b'\n'),
                  ('partial or invalid log expiry', name, key, value))
        check(complete or len(after) == 1, ('multiple markers in one expiry', name))
        expired.append((name, len(after)))
    return expired


def check_passes(seed, snapshot, expired, *, retry=False):
    # The fixture starts with one compacted stack. Each named cut writes one
    # update; a retry starts at HEAD again without erasing earlier placeholders.
    (_, base), = seed[1]
    original = log_rows(seed)
    names = sorted(original)
    prefix = [name for name, _ in expired]
    check(prefix == names[:len(prefix)], ('not an expiry prefix', prefix))
    steps = prefix + (names if retry else [])
    first, last = base['range']
    end = first - 1
    seen = set()
    for _, layer in snapshot[1]:
        start, stop = layer['range']
        check(start == end + 1 and max(start, last) <= stop <= last + len(steps),
              ('unexpected expiry range', start, stop, end, steps))
        check((layer['version'], layer['width']) == (base['version'], base['width']), 'changed table format')
        expected = {k: v for k, v in base.items() if isinstance(k, tuple)} if start == first else {}
        for index in range(max(last + 1, start), stop + 1):
            name = steps[index - last - 1]
            if name not in seen:
                # Compaction into the base elides tombstones. In a later layer
                # every old row must still have its exact deletion key.
                for seq in original[name]:
                    key = ('log', name, seq)
                    if start == first:
                        del expected[key]
                    else:
                        expected[key] = None
                seen.add(name)
            marker = ('log', name, index)
            check(layer.get(marker) is not None, ('missing expiry marker', marker))
            # check_logs validates the full marker value, including empty identity.
            expected[marker] = layer[marker]
        actual = {k: v for k, v in layer.items() if isinstance(k, tuple)}
        check(actual == expected, ('unexpected expiry records', start, stop, expected, actual))
        end = stop
    check(end == last + len(steps), ('missing expiry transactions', end, steps))


def ranges(snapshot):
    return tuple(layer['range'] for _, layer in snapshot[1])


def publication_plan(seed, events, clean, *, publication=False):
    # A table becomes visible at tables.list replacement, not when installed.
    # Bind every fault to the last *preceding* publication in the clean trace.
    layers = ranges(seed)
    pending = None
    draft = None
    before = {}
    history = []
    boundaries = []
    for event in events:
        op, _, path = event
        if op == 'write':
            check(event not in before, ('duplicate write site', event))
            before[event] = layers
        if not path.startswith('.git/reftable/'):
            continue
        leaf = path.removeprefix('.git/reftable/')
        if op == 'close' and leaf == 'tmp' and publication:
            check(draft is None and pending is None, 'overlapping expiry drafts')
            draft = event
            boundaries.append(event)
            before[event] = layers
        elif op in ('link', 'rename') and leaf.endswith('.ref'):
            match = re.fullmatch(r'0x([0-9a-f]+)-0x([0-9a-f]+)-#\.ref', leaf)
            check(match and pending is None, ('unexpected expiry install', event))
            pending = tuple(int(value, 16) for value in match.groups())
            if publication:
                check(op == 'link' and draft is not None, ('missing native draft close', event))
                boundaries.append(event)
                before[event] = layers
        elif op == 'rename' and leaf == 'tables.list':
            check(pending is not None, 'list publication without an installed table')
            if publication:
                boundaries.append(event)
                before[event] = layers
            start, stop = pending
            if start == stop:
                check(start == layers[-1][1] + 1, ('skipped expiry update', pending))
                layers += (pending,)
            else:
                # This fixture compacts a suffix of two or more active tables.
                keep = tuple(layer for layer in layers if layer[0] < start)
                check(len(keep) + 2 <= len(layers) and layers[len(keep)][0] == start and layers[-1][1] == stop,
                      ('invalid expiry compaction', layers, pending))
                layers = keep + (pending,)
            history.append(layers)
            pending = draft = None
    check(pending is None and draft is None and layers == ranges(clean), 'incomplete expiry publication trace')
    check(len(history) > len(log_rows(seed)), 'missing expiry compaction')
    return before, history, boundaries


def check_publication(expected, snapshot, site, original, seed):
    actual = ranges(snapshot)
    check(actual == expected, ('wrong stack at expiry fault', site, expected, actual))
    # The single seed table is immutable until a compaction absorbs it.
    if actual[0] == ranges(seed)[0]:
        for path, stamp in original.items():
            if path.name != 'tables.list' or actual == ranges(seed):
                check(private_stamp(path, optional=True) == stamp, ('changed seed generation', site, path.name))


def visible_before_retry(initial, expired):
    removed = {name for name, _ in expired}
    # read_complete_reflog resolves an empty symbolic HEAD to main but keeps
    # the HEAD label. This fixture starts with identical HEAD and main rows.
    if b'refs/heads/main' not in removed:
        removed.discard(b'HEAD')
    return b''.join(row for row in initial.splitlines(keepends=True) if row.partition(b'@{')[0] not in removed)


def record(stream, kind, phase, snapshot, visible, *, site=None, full=False, expected_ranges=None):
    if stream is None:
        return
    # Tuple keys cannot be JSON object keys. Keep layer boundaries, modes,
    # tombstones and raw byte strings, without recording temporary path salts.
    mode, layers = snapshot
    row = dict(kind=kind, phase=phase, site=site, persistent=full, visible=visible,
               listing_mode=mode, layers=[(bits, list(layer.items())) for bits, layer in layers])
    if expected_ranges is not None:
        row['expected_ranges'] = expected_ranges
    print(json.dumps(row, default=lambda value: {'hex': value.hex()}, separators=(',', ':')), file=stream, flush=True)


def non_tables(image):
    return {key: value for key, value in image.items() if not key.startswith(ROOT)}


def compare(clean, retry, reference, actual):
    # Compare complete ordered layers, including shadowed rows and tombstones.
    check(actual == reference, ('retry stack differs from Git', reference, actual))
    left, right = non_tables(clean), non_tables(retry)
    changed = sorted(k for k in left.keys() | right.keys() if left.get(k) != right.get(k))
    check(not changed, ('retry differs outside reftable', changed))


def peer(repo):
    return repo.dot / 'info/exclude.lock'


def inspect(repo, held, initial, names, original, *, complete):
    check(locks(repo) == {peer(repo): held} and not (repo.dot / 'gc.pid').exists(), 'unexpected lock or changed peer')
    physical = stack(repo)
    expired = check_logs(original, physical, complete=complete)
    visible = {'expected': b'' if complete else visible_before_retry(initial[2], expired)}
    for role, tool in [('git', GIT), ('candidate', FORI)]:
        result = repo.run('reflog list', exe=tool)
        check(not result.returncode and result.stdout.splitlines() == sorted(original),
              ('changed reflog inventory', tool.name, result.stdout, result.stderr))
        head, refs, logs, objects = receipts(repo, tool, names)
        check((head, refs, objects) == (initial[0], initial[1], initial[3]), ('lost receipt', tool.name))
        if complete:
            check(not logs, ('expired log still visible', tool.name, logs))
        visible[role] = logs
    repo.git('fsck --full --strict')
    if complete:
        check((repo.dot / 'objects/info/commit-graph').is_file(), 'missing graph after GC')
        repo.git('commit-graph verify')
    return physical, expired, visible


def replay(base, kind, selected, evidence=None, *, publication=False):
    algo = kind.split('-')[0]
    trace = build_trace(base, io_errors=True)
    require_dynamic(FORI, trace, base)
    seed = Repo(base / 'seed', GIT, {}, True, algorithm=algo)
    command, data = writers.prepare(seed, WRITER)
    seed.git('branch keep-tip')
    # Make the writer fixture's expiry independent of the clock running CI.
    seed.git('config gc.reflogExpire all')
    seed.git('config gc.reflogExpireUnreachable all')
    peer(seed).write_bytes(b'other writer')
    names = seed.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    initial = receipts(seed, GIT, names)
    check(names.strip() and initial[2] and b' missing\n' not in initial[3], 'empty seed receipts')
    verify(seed, names, initial)
    seed_stack = stack(seed)
    record(evidence, kind, 'seed', seed_stack, dict.fromkeys(('expected', 'git', 'candidate'), initial[2]))
    original = log_rows(seed_stack)
    check(set(original) == {b'HEAD', b'refs/heads/keep-tip', b'refs/heads/main'}, 'incomplete seed logs')
    check(original[b'HEAD'] == original[b'refs/heads/main'] and initial[0] == b'refs/heads/main\n',
          'unexpected symbolic HEAD history')
    clean = Repo(base / 'clean', FORI, {}, True, seed=seed)
    held = private_stamp(peer(clean))
    proc, events = io_errors.run(trace, clean.base, clean.root, argv(FORI, command), clean.env, data, None, WRITER)
    check(not proc.returncode, ('failed baseline', proc.stderr))
    clean_stack, cuts, visible = inspect(clean, held, initial, names, original, complete=True)
    record(evidence, kind, 'clean', clean_stack, visible)
    check_passes(seed_stack, clean_stack, cuts)
    baseline = writers.retry_state(clean, algo)
    before, history, boundaries = publication_plan(seed_stack, events, clean_stack, publication=publication)
    control = Repo(base / 'git-clean', GIT, {}, True, seed=seed)
    control_lock = private_stamp(peer(control))
    proc, git_events = io_errors.run(trace, control.base, control.root, argv(GIT, command), control.env,
                                     data, None, WRITER)
    check(not proc.returncode, ('failed Git baseline', proc.returncode))
    reference, _, visible = inspect(control, control_lock, initial, names, original, complete=True)
    record(evidence, kind, 'git-clean', reference, visible)
    check(reference == clean_stack, 'clean expiry stack differs from Git')
    _, git_history, _ = publication_plan(seed_stack, git_events, reference)
    check(history == git_history, ('different expiry publications', history, git_history))
    print('PASS clean expiry publications', kind, history, flush=True)
    writes = {n: (op, n, path) for op, n, path in events if op == 'write'}
    paths = {event[2] for event in writes.values()}
    check({'.git/reftable/tables.list.lock', '.git/objects/info/commit-graph.lock'} <= paths,
          ('missing publication boundary', paths))
    check(not selected or set(selected) <= writes.keys(), ('unknown write', selected, writes))
    passed = 0
    reader_failures = []
    write_faults = [(errno.ENOSPC, True), (errno.ENOSPC, False), (errno.EIO, False)]
    for event in [writes[number] for number in selected or writes] + boundaries:
        faults = write_faults if event[0] == 'write' else [(errno.EIO, False)]
        for error, full in faults:
            site = (*event, error)
            print('inject', kind, site, 'persistent' if full else 'once', flush=True)
            with TemporaryDirectory(dir=base) as tmp:
                repo = Repo(Path(tmp) / 'candidate', FORI, {}, True, seed=seed)
                held = private_stamp(peer(repo))
                original_files = original_tables(repo)
                proc, _ = io_errors.run(trace, repo.base, repo.root, argv(FORI, command), repo.env,
                                        data, site, WRITER, full=full)
                check(proc.returncode == 128, ('expected failed GC operation', site, proc.returncode, proc.stderr))
                prior, expired, visible = inspect(repo, held, initial, names, original, complete=False)
                record(evidence, kind, 'interrupted', prior, visible, site=site, full=full,
                       expected_ranges=before[event])
                check_publication(before[event], prior, site, original_files, seed_stack)
                check_passes(seed_stack, prior, expired)
                # Preserve both retry comparisons even if a reader disagrees on
                # the interrupted view. The run must still fail in that case.
                mismatch = [role for role in ('git', 'candidate') if visible[role] != visible['expected']]
                if mismatch:
                    reader_failures.append((site, full, mismatch))
                    print('FAIL interrupted visible logs', kind, site, full, mismatch, flush=True)
                # Copy after the verified hit, before either client can repair the stack.
                oracle = Repo(Path(tmp) / 'control', GIT, {}, True, seed=repo)
                control_lock = private_stamp(peer(oracle))
                interrupted = writers.retry_state(repo, algo)
                for path in ('repo/.git/index', 'repo/one', 'repo/two'):
                    check(interrupted[path] == baseline[path], ('changed during GC', path))
                check(stack(oracle) == prior and writers.retry_state(oracle, algo) == interrupted,
                      'interrupted state changed during copy')
                oracle.git(command, data)
                reference, _, visible = inspect(oracle, control_lock, initial, names, original, complete=True)
                record(evidence, kind, 'git-retry', reference, visible, site=site, full=full)
                check_passes(seed_stack, reference, expired, retry=True)
                retry = repo.run(command, data, exe=FORI)
                check(not retry.returncode, ('failed retry', retry.returncode, retry.stderr))
                actual, markers, visible = inspect(repo, held, initial, names, original, complete=True)
                record(evidence, kind, 'candidate-retry', actual, visible, site=site, full=full)
                check_passes(seed_stack, actual, expired, retry=True)
                compare(baseline, writers.retry_state(repo, algo), reference, actual)
                if mismatch:
                    print('Matched saved retry only', kind, site, 'same clean stack', actual == clean_stack, flush=True)
                    continue
                label = event[1] if event[0] == 'write' else f'{event[0]}-{event[1]}'
                print('PASS saved GC retry', kind, label, 'initial', proc.returncode, 'expired', expired,
                      'markers', markers, 'same clean stack', actual == clean_stack, flush=True)
                passed += 1
    check(not reader_failures, ('wrong interrupted log views', reader_failures))
    print('PASS', kind, passed, 'paired GC expiry retries')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-reftable', 'sha256-reftable'])
    parser.add_argument('--write', action='append', type=int)
    parser.add_argument('--publication', action='store_true', help='also fault native table closes, links and list renames')
    parser.add_argument('--evidence', type=Path, help='create a JSONL file of decoded stacks and visible log bytes')
    args = parser.parse_args()
    with TemporaryDirectory() as temp, (args.evidence.open('x') if args.evidence else nullcontext()) as output:
        replay(Path(temp).resolve(), args.kind, args.write, output, publication=args.publication)
