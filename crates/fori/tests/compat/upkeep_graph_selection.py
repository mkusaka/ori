"""Compare automatic graph scheduling separately from graph publication."""
import argparse
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import time

from overlap import FORI, GIT, Repo, check
from upkeep_faults import locks, private_stamp
from upkeep_operation_graph import graph_ids
from upkeep_worktrees import inventory


GRAPH = 'commit-graph'
PACK = 'pack-refs'
RUN = ['maintenance', 'run', '--no-detach']


def pending(r):
    oid = r.git('commit-tree HEAD^{tree}', b'pending\n').decode()
    r.git(f'update-ref refs/heads/bad {oid}')
    path = r.dot / 'objects' / oid[:2] / oid[2:]
    saved = path.read_bytes()
    path.unlink()
    return oid, path, saved


def regions(r, detached):
    trace = r.base / 'events'
    deadline = time.monotonic() + 20
    while True:
        data = trace.read_bytes()
        if data.endswith(b'\n') and (not detached or not (r.dot / 'objects/maintenance.lock').exists()):
            rows = list(map(json.loads, data.splitlines()))
            if not detached or sum(e['event'] == 'atexit' for e in rows) >= 2:
                return [e['label'] for e in rows if e['event'] == 'region_enter'
                        and e.get('category') in ('maintenance', 'maintenance foreground') and e['label'] != 'detach']
        check(time.monotonic() < deadline, 'incomplete maintenance trace')
        time.sleep(.01)


def trial(r, tool, mode, limit, tasks=(GRAPH,), action='run', valid=None):
    regular = mode == 'regular'
    auto = limit is not None
    if auto:
        r.git(f'config maintenance.commit-graph.auto {limit}')
    if mode == 'disabled':
        r.git('config core.commitGraph false')
    if mode == 'shallow':
        (r.dot / 'shallow').write_text(r.oid() + '\n')
    if valid:
        head = r.oid() + '\n'
        for i in range(valid - 1):
            (r.dot / f'refs/heads/tip-{i}').write_text(head)
    expected = sorted(r.git('rev-list HEAD').splitlines())
    due = not auto or limit < 0 or 0 < limit <= len(expected)
    pack = valid == 16
    # A manual writer with a missing tip is intentionally stricter; tested separately.
    absent = auto or not regular
    if absent:
        oid, obj, saved = pending(r)
    hook = r.dot / 'hooks/pre-auto-gc'
    hook.parent.mkdir(exist_ok=True)
    hook.write_text('#!/bin/sh\ntest -f .git/objects/maintenance.lock || exit 2\necho locked >>calls\n'
                    + ('exit 1\n' if action == 'veto' else 'exit 0\n'))
    hook.chmod(0o755)
    calls = r.root / 'calls'
    flags = ['--task=' + t for t in tasks]
    error = b'error: refs/heads/bad does not point to a valid object!\n' if valid else b''
    before = inventory(r.dot)
    p = r.run(['maintenance', 'is-needed', *(['--auto'] if auto else []), *flags], exe=tool)
    check(p.returncode == int(not (due or pack)) and not p.stdout and p.stderr == error,
          ('query', mode, limit, tool.name, tasks, p.returncode, p.stderr))
    check(not calls.exists() and inventory(r.dot) == before, 'query ran hook or changed files')
    held = action == 'held'
    if held:
        (r.dot / 'objects/maintenance.lock').write_bytes(b'peer')
    if action == 'writer-lock':
        lock = r.dot / 'objects/info/commit-graphs/commit-graph-chain.lock'
        lock.parent.mkdir(parents=True, exist_ok=True)
        lock.write_bytes(b'peer')
    peer = locks(r)
    before = inventory(r.dot)
    detached = action == 'detach'
    r.env['GIT_TRACE2_EVENT'] = str(r.base / 'events')
    cmd = ['maintenance', 'run', '--detach' if detached else '--no-detach']
    result = r.run([*cmd, *(['--auto'] if auto else []), *flags], exe=tool)
    del r.env['GIT_TRACE2_EVENT']
    blocked = action == 'writer-lock' and regular
    check(result.returncode == int(blocked) and not result.stdout, ('run', mode, tasks, result.returncode))
    if blocked:
        check(str(lock).encode() in result.stderr, 'missing graph lock error')
    else:
        check(result.stderr == error * (3 if pack else 1), ('diagnostics', mode, tasks, tool.name, result.stderr))
    ran = not held and action != 'veto'
    events = regions(r, detached)
    wanted = ([PACK] if pack else []) + ([GRAPH] if due else []) if ran else []
    check(events == wanted, ('regions', mode, limit, tool.name, events, wanted))
    called = auto and (due or pack) and not held
    check((calls.read_bytes() if calls.exists() else b'') == (b'locked\n' if called else b''), 'wrong hook count')
    check(locks(r) == peer, 'lost peer or leaked lock')
    info = r.dot / 'objects/info'
    chain = info / 'commit-graphs/commit-graph-chain'
    published = regular and due and ran and not blocked
    check(not (info / 'commit-graph').exists() and chain.exists() == published, 'wrong graph layout')
    check((r.dot / 'packed-refs').exists() == pack, 'wrong pack selection')
    if not published and not pack:
        check(inventory(r.dot) == before, 'no-op changed repository')
    if published:
        layer, = chain.read_text().splitlines()
        ids = graph_ids(chain.parent / f'graph-{layer}.graph', len(r.a) // 2)
        check(sorted(ids) == expected, 'wrong graph closure')
    if absent:
        if (r.dot / 'refs/heads/bad') in before:
            check(private_stamp(r.dot / 'refs/heads/bad') == before[r.dot / 'refs/heads/bad'], 'changed pending tip')
        check(not obj.exists(), 'pending object appeared')
        obj.write_bytes(saved)
        check(r.oid('bad') == oid, 'lost pending tip')
    if published:
        r.git('commit-graph verify')
    r.git('fsck --strict --full')
    return p.returncode, result.returncode, events, published, expected


def strict(r):
    oid, obj, saved = pending(r)
    before = inventory(r.dot)
    for cmd in ([*RUN, '--task=commit-graph'], ['commit-graph', 'write', '--reachable']):
        p = r.run(cmd, exe=FORI)
        check(p.returncode == 128 and p.stderr and inventory(r.dot) == before, ('manual writer', cmd))
    for damage in ('corrupt', 'tag', 'ancestor'):
        if damage == 'corrupt':
            obj.write_bytes(b'not a loose object')
        else:
            obj.write_bytes(saved)
            if damage == 'tag':
                r.git('tag -a witness -m witness bad')
            else:
                r.git('tag -d witness')
                child = r.git(f'commit-tree HEAD^{{tree}} -p {oid}', b'child\n').decode()
                r.git(f'update-ref refs/heads/other {child}')
            obj.unlink()
        before = inventory(r.dot)
        for limit in ('-1', '1'):
            p = r.run(['-c', 'maintenance.commit-graph.auto=' + limit, *RUN, '--auto', '--task=commit-graph'], exe=FORI)
            check(p.returncode == 128 and p.stderr and inventory(r.dot) == before, (damage, limit, p.returncode))
    obj.write_bytes(saved)
    p = r.run([*RUN, '--task=commit-graph'], exe=FORI)
    check(not p.returncode and not locks(r), 'manual retry failed')
    r.git('commit-graph verify')
    r.git('fsck --strict --full')


def disputed(r, mode):
    # A no-op task still has to notice a lost reservation after the hook.
    if mode == 'shallow':
        (r.dot / 'shallow').write_text(r.oid() + '\n')
    else:
        r.git('config core.commitGraph false')
    held = r.dot / 'objects/maintenance.lock'
    hook = r.dot / 'hooks/pre-auto-gc'
    hook.parent.mkdir(exist_ok=True)
    hook.write_text('#!/bin/sh\nset -e\nmv .git/objects/maintenance.lock saved\n'
                    'echo peer >.git/objects/maintenance.lock\n')
    hook.chmod(0o755)
    before = inventory(r.dot)
    p = r.run(['-c', 'maintenance.commit-graph.auto=-1', *RUN, '--auto', '--task=commit-graph'], exe=FORI)
    check(p.returncode == 128 and b'maintenance lock changed' in p.stderr, ('lost reservation', mode, p.returncode))
    check((r.root / 'saved').read_bytes() == b'' and held.read_bytes() == b'peer\n', 'changed peer reservation')
    check(inventory(r.dot) == {**before, held: private_stamp(held)}, 'unexpected write on lost reservation')


def compare(base, kind, native):
    table = kind.endswith('reftable')
    seed = Repo(base / 'seed', GIT, {}, table, algorithm=kind.split('-')[0])
    count = 0

    def pair(*args):
        nonlocal count
        results = [trial(Repo(base / f'{count}-{i}', t, {}, table, seed=seed), t, *args)
                   for i, t in enumerate((GIT, FORI))]
        check(results[0] == results[1], (args, 'comparison'))
        count += 1

    for mode in ('regular', 'disabled', 'shallow'):
        for limit in (None, -1, 0, 1, 2, 100):
            pair(mode, limit)
        for action in ('veto', 'held', 'detach', 'writer-lock'):
            pair(mode, -1, (GRAPH,), action)
        for tasks in ((GRAPH, 'gc'), ('gc', GRAPH), (GRAPH, 'prefetch')):
            pair(mode, -1, tasks)
    if not table:
        for valid in (15, 16):
            for limit in (-1, 1, 100):
                pair('regular', limit, (PACK, GRAPH), 'run', valid)
    print('PASS graph scheduling', kind, count, 'pairs', flush=True)
    if native:
        strict(Repo(base / 'strict', FORI, {}, table, seed=seed))
        print('PASS strict graph controls', kind, 8, 'refusals and repaired retry', flush=True)
        for mode in ('shallow', 'disabled'):
            disputed(Repo(base / mode, FORI, {}, table, seed=seed), mode)
        print('PASS no-op graph reservations', kind, 2, flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=('sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable'))
    parser.add_argument('--native', action='store_true')
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        compare(Path(tmp).resolve(), args.kind, args.native)
