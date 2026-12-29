"""Compare GC retries from the same interrupted reftable stack, not just the same seed."""
import argparse
import errno
from pathlib import Path
from tempfile import TemporaryDirectory

import io_errors
import writers
from overlap import FORI, GIT, Repo, argv, build_trace, check, require_dynamic
from tables import table
from upkeep_faults import locks, private_stamp, receipts, verify


WRITER = 'gc-full'
ROOT = 'repo/.git/reftable/'


def stack(repo):
    # Check raw names before snapshot normalization can conflate equal-range salts.
    directory = repo.dot / 'reftable'
    listing = directory / 'tables.list'
    names = private_stamp(listing)[-1].decode().splitlines()
    actual = {p.name for p in directory.iterdir() if p != listing}
    check(names and len(names) == len(actual) and set(names) == actual,
          ('missing, repeated or unlisted table', names, sorted(actual)))
    records = []
    for name in names:
        path = directory / name
        data = private_stamp(path)[-1]
        entry = table(data)
        start, end = entry['range']
        check(name.startswith(f'0x{start:012x}-0x{end:012x}-') and name.endswith('.ref'),
              ('wrong update range', name, entry['range']))
        records.append((path.stat().st_mode, entry))
    return listing.stat().st_mode, records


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
    for tool in (GIT, FORI):
        result = repo.run('reflog list', exe=tool)
        check(not result.returncode and result.stdout.splitlines() == sorted(original),
              ('changed reflog inventory', tool.name, result.stdout, result.stderr))
        head, refs, logs, objects = receipts(repo, tool, names)
        check((head, refs, objects) == (initial[0], initial[1], initial[3]), ('lost receipt', tool.name))
        if complete:
            check(not logs, ('expired log still visible', tool.name, logs))
    repo.git('fsck --full --strict')
    if complete:
        check((repo.dot / 'objects/info/commit-graph').is_file(), 'missing graph after GC')
        repo.git('commit-graph verify')
    return physical, expired


def replay(base, kind, selected):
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
    original = log_rows(stack(seed))
    check(set(original) == {b'HEAD', b'refs/heads/keep-tip', b'refs/heads/main'}, 'incomplete seed logs')
    clean = Repo(base / 'clean', FORI, {}, True, seed=seed)
    held = private_stamp(peer(clean))
    proc, events = io_errors.run(trace, clean.base, clean.root, argv(FORI, command), clean.env, data, None, WRITER)
    check(not proc.returncode, ('failed baseline', proc.stderr))
    clean_stack, _ = inspect(clean, held, initial, names, original, complete=True)
    baseline = writers.retry_state(clean, algo)
    writes = {n: (op, n, path) for op, n, path in events if op == 'write'}
    paths = {event[2] for event in writes.values()}
    check({'.git/reftable/tables.list.lock', '.git/objects/info/commit-graph.lock'} <= paths,
          ('missing publication boundary', paths))
    check(not selected or set(selected) <= writes.keys(), ('unknown write', selected, writes))
    passed = 0
    for number in selected or writes:
        for error, full in [(errno.ENOSPC, True), (errno.ENOSPC, False), (errno.EIO, False)]:
            site = (*writes[number], error)
            print('inject', kind, site, 'persistent' if full else 'once', flush=True)
            with TemporaryDirectory(dir=base) as tmp:
                repo = Repo(Path(tmp) / 'candidate', FORI, {}, True, seed=seed)
                held = private_stamp(peer(repo))
                proc, _ = io_errors.run(trace, repo.base, repo.root, argv(FORI, command), repo.env,
                                        data, site, WRITER, full=full)
                check(proc.returncode == 128, ('expected failed GC write', site, proc.returncode, proc.stderr))
                prior, expired = inspect(repo, held, initial, names, original, complete=False)
                # Copy after the verified hit, before either client can repair the stack.
                oracle = Repo(Path(tmp) / 'control', GIT, {}, True, seed=repo)
                control_lock = private_stamp(peer(oracle))
                interrupted = writers.retry_state(repo, algo)
                for path in ('repo/.git/index', 'repo/one', 'repo/two'):
                    check(interrupted[path] == baseline[path], ('changed during GC', path))
                check(stack(oracle) == prior and writers.retry_state(oracle, algo) == interrupted,
                      'interrupted state changed during copy')
                oracle.git(command, data)
                reference, _ = inspect(oracle, control_lock, initial, names, original, complete=True)
                retry = repo.run(command, data, exe=FORI)
                check(not retry.returncode, ('failed retry', retry.returncode, retry.stderr))
                actual, markers = inspect(repo, held, initial, names, original, complete=True)
                compare(baseline, writers.retry_state(repo, algo), reference, actual)
                print('PASS saved GC retry', kind, number, 'initial', proc.returncode, 'expired', expired,
                      'markers', markers, 'same clean stack', actual == clean_stack, flush=True)
                passed += 1
    print('PASS', kind, passed, 'paired GC expiry retries')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-reftable', 'sha256-reftable'])
    parser.add_argument('--write', action='append', type=int)
    args = parser.parse_args()
    with TemporaryDirectory() as temp:
        replay(Path(temp).resolve(), args.kind, args.write)
