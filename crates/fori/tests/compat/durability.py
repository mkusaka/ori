"""Trace a tiny publication of each core.fsync component, independent of object names."""
import argparse
from pathlib import Path
import re
import sys
import tempfile

import io_errors
import overlap
import sync_interrupts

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


PACKED = '.git/packed-refs.new'
LIST = '.git/reftable/tables.list'
MESSAGE = '.git/COMMIT_EDITMSG'


def publications(command, events, links, writes, lists, native):
    # The fixture has one append followed by one compaction. Native prepares
    # the list before installing the table; Git writes it after installation.
    targets = [path for _, path in links]
    tables = [p for p in writes if p.startswith('.git/reftable/')]
    if tables or lists:
        if command != 'update-ref' or len(tables) != 2 or len(lists) != 2 or len(links) != 4:
            raise RuntimeError(('missing table or list publication', events))
        previous = -1
        for n, start in enumerate((4, 1)):
            install, name = links[2*n]
            commit, _ = links[2*n+1]
            prefix = f'.git/reftable/0x{start:012x}-0x000000000004-'
            if (not re.fullmatch(re.escape(prefix)+r'[0-9a-f]{8}\.ref', name)
                    or events[commit] != ('rename', LIST) or not previous < writes[tables[n]] < install
                    or not previous < lists[n][1] < commit):
                raise RuntimeError(('wrong table publication order or range', events))
            previous = commit
        return

    if command == 'pack-objects':
        packs = [p for p in writes if p.startswith('.git/objects/pack/')]
        stem = targets[0].removesuffix('.pack')
        if (len(packs) != 3 or not re.fullmatch(r'\.git/objects/pack/pack-[0-9a-f]{40}', stem)
                or targets != [stem+suffix for suffix in ('.pack', '.rev', '.idx')]
                or any(writes[path] >= links[0][0] for path in packs)):
            raise RuntimeError(('expected pack, reverse index and index', events))
        return

    # Native linkat uses a pinned fanout directory, so only the leaf is logged.
    obj = r'(?:\.git/objects/[0-9a-f]{2}/)?[0-9a-f]{38}'
    expected = {
        'hash-object': ['object'], 'add': ['object', '.git/index'],
        'commit': ['object', '.git/index', 'object', '.git/refs/heads/main'],
        'update-ref': ['.git/refs/heads/new'], 'pack-refs': ['.git/packed-refs'],
        'commit-graph': ['.git/objects/info/commit-graph'],
    }[command]
    if command == 'commit':
        if native:
            expected.insert(2, MESSAGE)
        elif any(path == MESSAGE+'.lock' for _, path in events):
            raise RuntimeError(('unexpected Git commit message lock', events))
    loose = [p for p in writes if p.startswith('.git/objects/') and not p.endswith('/commit-graph.lock')]
    actual = ['object' if re.fullmatch(obj, p) else p for p in targets]
    if actual != expected or len(loose) != expected.count('object'):
        raise RuntimeError(('unexpected publication schedule', command, events))
    if command == 'commit' and native:
        # This lock is not a core.fsync component. Its checked close still precedes publication.
        draft = MESSAGE+'.lock'
        sequence = [('write', draft), ('close', draft), ('rename', MESSAGE)]
        if (events[links[1][0]+1:links[2][0]+1] != sequence
                or [row for row in events if row[1] in (draft, MESSAGE)] != sequence):
            raise RuntimeError(('wrong commit message publication', events))
    previous = -1
    objects = iter(loose)
    for (end, path), role in zip(links, expected):
        if role == 'object':
            draft = next(objects)
        else:
            if events[end][0] != 'rename':
                raise RuntimeError(('expected atomic replacement', path, events))
            draft = PACKED if command == 'pack-refs' else path+'.lock'
        if not previous < writes.get(draft, -1) < end:
            raise RuntimeError(('missing draft before publication', draft, events))
        previous = end
    if command == 'pack-refs':
        output = 'write' if native else 'flush'
        if (output, PACKED) not in events:
            raise RuntimeError(('missing packed reference ' + output, events))
        if native and events.count(('write', PACKED)) != 1:
            raise RuntimeError(('tiny packed ref draft should be written as one buffer', events))
    if command in ('commit', 'update-ref'):
        logs = ['.git/logs/'+targets[-1].removeprefix('.git/')]
        if command == 'commit':
            logs.append('.git/logs/HEAD')
        if any(not writes[targets[-1]+'.lock'] < writes.get(log, -1) < links[-1][0] for log in logs):
            raise RuntimeError(('missing reflog before publication', events))


def check(events, command, mask, method, native):
    # Track distinct drafts, even when the normalized names used by fault replay coincide.
    writes = {}
    sync = {}
    links = []
    lists = []
    for i, (op, path) in enumerate(events):
        if op == 'write' or (op == 'flush' and path == PACKED):
            writes[path] = i
        elif op in ('link', 'rename') and 'tmp_objdir' not in path:
            links.append((i, path))
            if path == LIST:
                draft = path + '.lock'
                if draft not in writes:
                    raise RuntimeError(('missing manifest draft', events))
                lists.append((draft, writes.pop(draft)))
        elif op in ('fsync', 'fullfsync', 'writeout'):
            sync.setdefault(path, []).append((i, op))
    if not links:
        raise RuntimeError(('no publication', command, events))
    writeout = HARD if native and sys.platform == 'linux' else SOFT
    regular = writeout if method == 'writeout-only' or (not method and sys.platform == 'darwin') else HARD
    seen = []
    first_pack = next((p for p in writes if p.startswith('.git/objects/pack/')), None)
    for path, last in [*writes.items(), *lists]:
        private = 'tmp_objdir' in path and command in ('add', 'commit')
        if path.startswith('.git/objects/pack/'):
            bit = 1 if path == first_pack else 2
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
        if private and method == 'batch':
            name = r'tmp_fori_\d+_\d+' if native else r'bulk_fsync_\w{6}'
            if not any(barrier < i < end and op == HARD and p not in writes
                       and re.fullmatch(r'\.git/objects/'+name, p) for p in sync for i, op in sync[p]):
                raise RuntimeError(('missing batch barrier', events))
    publications(command, events, links, writes, lists, native)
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
            if table != (('rename', LIST) in events):
                raise RuntimeError(('unexpected stack publication for backend', table, events))
            seen.update(check(events, cmd.split()[0], mask, method, exe != overlap.GIT))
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
        if opts.shard in (None, 0):
            sync_interrupts.check_interrupts(seeds[0], trace)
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
