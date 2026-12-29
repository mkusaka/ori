"""Trace a tiny publication of each core.fsync component, independent of object names."""
import argparse
from pathlib import Path
import sys
import tempfile

import io_errors
import overlap

COMPONENTS = ('loose-object', 'pack', 'pack-metadata', 'commit-graph', 'index', 'reference')
METHODS = (None, 'fsync', 'writeout-only', 'batch')
HARD = 'fullfsync' if sys.platform == 'darwin' else 'fsync'
SOFT = 'fsync' if sys.platform == 'darwin' else 'writeout'


def policies():
    # Six independent bits. Groups and repeated/negative options reduce to these masks.
    for mask in range(64):
        # Positive 'pack' is a prefix of 'pack-metadata'. Keep pack from the defaults instead.
        names = [name for bit, name in enumerate(COMPONENTS) if bit != 1 and mask & (1 << bit)]
        remove = ['-pack-metadata', '-commit-graph'] if mask & 2 else ['-all']
        yield ','.join([*remove, *names]), mask
    yield None, 14
    yield 'none', 0
    yield 'objects', 15
    yield 'derived-metadata', 14
    yield 'committed', 47
    yield 'added', 63
    yield 'all', 63


def check(events, command, mask, method, native):
    # Track distinct drafts, even when the normalized names used by fault replay coincide.
    writes = {}
    sync = {}
    links = []
    lists = []
    for i, (op, path) in enumerate(events):
        if op == 'write':
            writes[path] = i
        elif op in ('link', 'rename') and 'tmp_objdir' not in path:
            links.append((i, path))
            if path == '.git/reftable/tables.list':
                draft = path + '.lock'
                lists.append((draft, writes.pop(draft)))
        elif op in ('fsync', 'fullfsync', 'writeout'):
            sync.setdefault(path, []).append((i, op))
    if not links:
        raise RuntimeError(('no publication', command, events))
    writeout = HARD if native and sys.platform == 'linux' else SOFT
    regular = writeout if method == 'writeout-only' or (not method and sys.platform == 'darwin') else HARD
    seen = []
    packs = [p for p in writes if p.startswith('.git/objects/pack/')]
    for path, last in [*writes.items(), *lists]:
        private = 'tmp_objdir' in path and command in ('add', 'commit')
        if path in packs:
            bit = 1 if path == packs[0] else 2
        elif path.endswith('/commit-graph.lock'):
            bit = 3
        elif path == '.git/index.lock':
            bit = 4
        elif path.startswith(('.git/refs/', '.git/reftable/', '.git/packed-refs')):
            bit = 5
        elif path.startswith('.git/logs/'):
            if path in sync:
                raise RuntimeError(('recheck standalone reflog policy', path, events))
            seen.append('reflog')
            continue
        elif command in ('hash-object', 'add', 'commit') and path.startswith('.git/objects/'):
            bit = 0
        else:
            continue
        seen.append(COMPONENTS[bit])
        if not mask & (1 << bit):
            if path in sync:
                raise RuntimeError(('disabled component synced', path, events))
            continue
        end = next((i for i, _ in links if i > last), None)
        required = writeout if private and method == 'batch' else regular
        barrier = next((i for i, op in sync.get(path, []) if i > last and op == required), None)
        if end is None or barrier is None or barrier >= end:
            raise RuntimeError(('missing barrier before publication', path, required, events))
        if private and method == 'batch' and not any(
                barrier < i < end and op == HARD for p in sync if p != path for i, op in sync[p]):
            raise RuntimeError(('missing batch barrier', events))
    if command == 'pack-objects' and len(packs) != 3:
        raise RuntimeError(('expected pack, index and reverse index', events))
    tables = [p for p in writes if p.startswith('.git/reftable/')]
    if tables or lists:
        installed = [p for _, p in links if p.startswith('.git/reftable/') and p.endswith('.ref')]
        if not len(tables) == len(installed) == len(lists):
            raise RuntimeError(('missing table or list publication', events))
    return set(seen)


def trace_case(seed, trace, exe, policy, mask, method, table):
    with tempfile.TemporaryDirectory() as td:
        base = Path(td).resolve()
        r = overlap.Repo(base, exe, {}, table, seed=seed)
        r.env['GIT_TEST_FSYNC'] = '1'
        (r.root/'three').write_bytes(b'three\n')
        args = [exe]
        if policy:
            args += ['-c', 'core.fsync=' + policy]
        if method:
            args += ['-c', 'core.fsyncMethod=' + method]
        commands = ['update-ref refs/heads/new HEAD'] if table else [
            'hash-object -w --stdin', 'add three', 'commit -qm third', 'update-ref refs/heads/new HEAD', 'pack-refs --all',
            'pack-objects --revs .git/objects/pack/pack', 'commit-graph write --reachable']
        seen = set()
        for cmd in commands:
            data = b'HEAD\n' if cmd.startswith('pack-objects') else b''
            result, _ = io_errors.run(trace, base, r.root, [*args, *cmd.split()], r.env, data, None, 'durability')
            if result.returncode:
                raise RuntimeError((cmd, result.returncode, result.stderr[:300]))
            events = list(io_errors.records(base/'io.log', r.root))
            if table and not any(op == 'rename' and path == '.git/reftable/tables.list' for op, path in events):
                raise RuntimeError(('missing stack publication', events))
            seen.update(check(events, cmd.split()[0], mask, method, exe == overlap.FORI))
        expected = {'reference'} if table else {*COMPONENTS, 'reflog'}
        if seen != expected:
            raise RuntimeError(('missing components', expected - seen))


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--shard', type=int, choices=range(6))
    opts = parser.parse_args()
    late = [('write', '.git/index.lock'), ('rename', '.git/index'), (HARD, '.git/index.lock')]
    try:
        check(late, 'add', 16, 'fsync', True)
    except RuntimeError as error:
        if 'missing barrier' not in str(error):
            raise
    else:
        raise RuntimeError('accepted a flush after publication')
    with tempfile.TemporaryDirectory() as td:
        base = Path(td).resolve()
        trace = overlap.build_trace(base, durability=True)
        seeds = [overlap.Repo(base/str(t), overlap.GIT, {}, t, algorithm='sha1') for t in (False, True)]
        for number, (policy, mask) in enumerate(policies()):
            if opts.shard is not None and number % 6 != opts.shard:
                continue
            for method in METHODS:
                for exe in (overlap.GIT, overlap.FORI):
                    for table in (False, True):
                        trace_case(seeds[table], trace, exe, policy, mask, method, table)
                print('PASS durability', policy or 'default', method or 'default', flush=True)


if __name__ == '__main__':
    main()
