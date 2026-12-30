"""Check automatic maintenance selection against live loose tips and scheduling hooks."""
import argparse
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import time

from overlap import FORI, GIT, Repo, check
from upkeep_faults import locks, private_stamp
from upkeep_gc_then_graph import fixture as pressure
from upkeep_worktrees import inventory


PACK = 'pack-refs'
EXPIRE = 'reflog-expire'


def fixture(base, algo, valid, action=':', active=False):
    if active:
        r = pressure(base, algo + '-files', GIT, {})
        r.git('config gc.packRefs false')
    else:
        r = Repo(base, GIT, {}, False, algorithm=algo)
    r.git('config maintenance.reflog-expire.auto -1')
    r.git('config gc.reflogExpire never')
    r.git('config gc.reflogExpireUnreachable never')
    oid = r.oid().encode() + b'\n'
    for i in range(valid - 1):
        (r.dot / f'refs/heads/tip-{i}').write_bytes(oid)
    hook = r.dot / 'hooks/pre-auto-gc'
    hook.parent.mkdir(exist_ok=True)
    hook.write_text('#!/bin/sh\nset -e\ntest -f .git/objects/maintenance.lock\n'
                    'if test -f calls; then echo locked >>calls; exit 0; fi\necho locked >>calls\n' + action + '\n')
    hook.chmod(0o755)
    return r


def run(r, tool, order, *, query=False, detach=False):
    trace = r.base / 'events'
    r.env['GIT_TRACE2_EVENT'] = str(trace)
    args = ['maintenance', 'is-needed'] if query else ['maintenance', 'run', '--detach' if detach else '--no-detach']
    p = r.run([*args, '--auto', *('--task=' + task for task in order)], exe=tool)
    del r.env['GIT_TRACE2_EVENT']
    if detach:
        deadline = time.monotonic() + 20
        # The worker can release its lock before flushing its buffered Trace2 events.
        while True:
            data = trace.read_bytes()
            if not (r.dot / 'objects/maintenance.lock').exists() and data.endswith(b'\n'):
                if sum(e['event'] == 'atexit' for e in map(json.loads, data.splitlines())) >= 2:
                    break
            check(time.monotonic() < deadline, 'detached maintenance trace did not finish')
            time.sleep(.01)
    else:
        data = trace.read_bytes()
    regions = [e['label'] for e in map(json.loads, data.splitlines())
               if e['event'] == 'region_enter' and e.get('category') == 'maintenance foreground']
    calls = r.root / 'calls'
    check(not p.stdout, ('unexpected output', tool.name, order))
    return p.returncode, p.stderr.splitlines(), regions, calls.read_bytes() if calls.exists() else b''


def missing(base, algo, tool, valid, mode, order, late=False, scaled=False):
    r = fixture(base, algo, valid, 'exit 1' if mode == 'veto' else ':')
    limit = 16
    if scaled:
        r.git('update-ref --stdin', b''.join(f'create refs/tags/t{i} HEAD\n'.encode() for i in range(48)))
        r.git('pack-refs --all')
        size = (r.dot / 'packed-refs').stat().st_size
        limit = ((size // 100).bit_length() - 1) * 5
        check(limit > 16, 'fixture did not raise the threshold')
        valid += limit - 16
        oid = r.oid().encode() + b'\n'
        for i in range(valid):
            (r.dot / f'refs/heads/live-{i}').write_bytes(oid)
    # Publish the referenced objects only after checking the scheduling decision.
    pending = {}
    for i in range(limit + 1 - valid):
        name = f'refs/heads/{"z" if late else "bad"}-{i}'
        data = r.git('cat-file commit HEAD') + f'\npending {i}\n'.encode()
        oid = r.git('hash-object -t commit --stdin', data)
        path = r.dot / name
        path.write_bytes(oid + b'\n')
        pending[name] = data, oid, private_stamp(path)
    if mode == 'held':
        (r.dot / 'objects/maintenance.lock').write_bytes(b'peer')
    before = inventory(r.dot)
    held = locks(r)
    query = mode == 'query'
    due = valid >= limit
    called = due and mode not in ('held', 'query')
    packed = called and mode != 'veto'
    status, errors, regions, calls = run(r, tool, order, query=query, detach=mode == 'detach')
    check(status == int(query and not due), ('selection', valid, mode, status))
    check(calls == (b'locked\n' if called else b''), ('hook', valid, mode, calls))
    check(regions == ([PACK] if packed else []), ('tasks', valid, mode, regions))
    messages = [f'error: {name} does not point to a valid object!'.encode() for name in pending]
    # Scheduling and the child's auto check stop at the threshold; packing visits all tips.
    scans = 0 if mode == 'held' or late else 1 + int(packed)
    check(errors == messages * (scans + int(packed)), ('diagnostics', tool.name, mode, order, errors))
    check(locks(r) == held, 'lost peer or leaked draft')
    if not packed:
        check(inventory(r.dot) == before, 'changed repository while skipping')
    else:
        loose = 'live-0' if scaled else 'main'
        check(not (r.dot / 'refs/heads' / loose).exists(), 'loose tip was not packed')
        rows = (r.dot / 'packed-refs').read_bytes().splitlines()
        prefix = b' refs/heads/live-' if scaled else b' refs/heads/'
        check(sum(prefix in row for row in rows) == valid, 'wrong packed count')
    for name, (data, oid, stamp) in pending.items():
        check(private_stamp(r.dot / name) == stamp, 'changed missing tip')
        check(r.git('hash-object -t commit -w --stdin', data) == oid, 'pending object changed')
        for reader in (GIT, FORI):
            p = r.run(['cat-file', 'commit', name], exe=reader)
            check(not p.returncode and p.stdout == data, 'lost pending object')
    r.git('fsck --strict --full')
    return status, errors, regions, calls


def threshold(base, algo, tool, order, add, active=False, counted=False):
    last = '.git/refs/heads/last'
    action = f'cp .git/refs/heads/main {last}' if add else f'rm {last}'
    r = fixture(base, algo, 15, action, active)
    if counted:
        r.git('config maintenance.reflog-expire.auto 1')
        r.git('config gc.reflogExpire all')
        r.git('config gc.reflogExpireUnreachable all')
    if not add:
        (r.root / last).write_bytes((r.dot / 'refs/heads/main').read_bytes())
    head = r.oid()
    result = run(r, tool, order)
    # Earlier tasks are not replayed after the hook. A scheduled child rechecks
    # the threshold even if the hook removed the sixteenth tip.
    first = order[0] == PACK if active else order.index(PACK) < order.index(EXPIRE)
    scheduled = first != add
    expected = [task for task in order if task == EXPIRE or (task == PACK and scheduled) or (active and task == 'gc')]
    check(result == (0, [], expected, b'locked\n' * (1 + active)), ('task order', tool.name, order, add, result))
    packed = scheduled and add
    check((r.dot / 'packed-refs').exists() == packed, 'stale packing decision')
    check((r.dot / 'refs/heads/main').exists() != packed, 'unexpected loose main')
    check(not locks(r) and r.oid() == head, 'changed HEAD or leaked draft')
    refs = r.git('for-each-ref --format=%(objectname):%(refname)')
    check(len(refs.splitlines()) == 15 + int(add), 'wrong surviving tips')
    r.git('fsck --strict --full')
    return result, refs


def compare(base, algo):
    count = 0

    def pair(test, *args):
        nonlocal count
        left = test(base / f'control-{count}', algo, GIT, *args)
        right = test(base / f'candidate-{count}', algo, FORI, *args)
        check(left == right, (args, 'different results'))
        count += 1

    for valid in (15, 16, 17):
        for mode in ('query', 'held', 'veto', 'run'):
            pair(missing, valid, mode, [PACK])
        for order in ([PACK, 'gc'], ['gc', PACK]):
            pair(missing, valid, 'run', order)
            pair(missing, valid, 'detach', order)
    for mode in ('query', 'run'):
        pair(missing, 16, mode, [PACK], True)
        for valid in (15, 16):
            pair(missing, valid, mode, [PACK], False, True)
    print('PASS missing pack tips', algo, count, flush=True)
    for order in ([PACK, EXPIRE], [EXPIRE, PACK], [EXPIRE, PACK, 'gc'], ['gc', EXPIRE, PACK],
                  [EXPIRE, 'gc', PACK], [PACK, 'gc', EXPIRE]):
        for add in (True, False):
            pair(threshold, order, add)
            if 'gc' in order:
                pair(threshold, order, add, True)
            else:
                pair(threshold, order, add, False, True)
    print('PASS live pack scheduling', algo, count, 'total pairs', flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=('sha1-files', 'sha256-files'))
    with TemporaryDirectory() as tmp:
        compare(Path(tmp).resolve(), parser.parse_args().kind.split('-')[0])
