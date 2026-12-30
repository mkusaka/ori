"""Compare GC's internal ref packing with a separately scheduled pack-refs task."""
import argparse
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import time

from overlap import FORI, GIT, check
from upkeep_faults import locks, private_stamp, receipts, verify
from upkeep_gc_then_graph import fixture
from upkeep_graph_gc import BACKGROUND, FOREGROUND


PACK = ('maintenance foreground', 'pack-refs')


def run(base, kind, tool, case, first):
    r = fixture(base, kind, tool, {})
    auto = case != 'manual'
    gc = case not in ('refs-only', 'idle')
    if not gc:
        r.git('config gc.auto 0')
    internal = case == 'internal'
    r.git('config gc.packRefs ' + str(internal).lower())
    refs = case not in ('gc-only', 'idle')
    if refs:
        r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION'] = '0'
        r.git('update-ref --stdin', b''.join(f'create refs/heads/t{i} HEAD\n'.encode() for i in range(20)))
        for i in range(4):
            r.git(f'branch extra{i}')
        del r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION']
    names = r.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    before = receipts(r, GIT, names)
    tables = r.dot / 'reftable/tables.list'
    packed = r.dot / 'packed-refs'
    old = tables.read_bytes().splitlines() if tables.exists() else None
    held = r.dot / 'objects/maintenance.lock'
    pid = r.dot / 'gc.pid'
    if case == 'held':
        held.write_bytes(b'peer')
    if case == 'busy':
        pid.write_bytes(b'1 other-host')
        owner = private_stamp(pid)
    peer = locks(r)
    hooks = r.dot / 'hooks/pre-auto-gc'
    hooks.parent.mkdir(exist_ok=True)
    hooks.write_text('#!/bin/sh\n'
                     'if test -f .git/objects/maintenance.lock; then echo locked; else echo unlocked; fi >>calls\n'
                     + ('exit 1\n' if case == 'veto' else 'exit 0\n'))
    hooks.chmod(0o755)
    calls = r.root / 'calls'
    tasks = '--task=pack-refs --task=gc' if first else '--task=gc --task=pack-refs'
    if auto:
        tasks += ' --auto'
        for query, due in [(tasks, gc or refs), ('--auto --task=pack-refs', refs)]:
            p = r.run('maintenance is-needed ' + query, exe=tool)
            check(p.returncode == int(not due) and not p.stdout and not p.stderr and not calls.exists(),
                  (kind, case, tool.name, query, p))
    trace = base / 'events'
    r.env['GIT_TRACE2_EVENT'] = str(trace)
    flag = '--detach' if case == 'detach' else '--no-detach'
    result = r.run(f'maintenance run --quiet {flag} {tasks}', exe=tool)
    del r.env['GIT_TRACE2_EVENT']
    check(not result.returncode and not result.stdout and not result.stderr, (kind, case, tool.name, result))
    if case == 'detach':
        deadline = time.monotonic() + 30
        while held.exists() or pid.exists():
            check(time.monotonic() < deadline, 'detached collector did not finish')
            time.sleep(.02)
    ran = case not in ('held', 'veto', 'idle')
    count = 0 if not auto or case in ('held', 'idle') else 1 + int(ran and gc)
    check((calls.read_bytes() if calls.exists() else b'') == b'locked\n' * count, (case, 'hooks', count))
    check(locks(r) == peer, 'changed lock or leaked draft')
    if case == 'busy':
        check(private_stamp(pid) == owner, 'changed peer PID')
    else:
        check(not pid.exists(), 'left PID')
    collect = ran and gc and case != 'busy'
    check(len(list(r.packs.glob('*.idx'))) == (1 if collect else 2), 'wrong pack count')
    if old is None:
        check(packed.exists() == (ran and refs), (case, 'wrong packed refs'))
        if refs:
            check((r.dot / 'refs/heads/t0').exists() != ran, 'wrong loose ref pruning')
    else:
        layers = tables.read_bytes().splitlines()
        check(len(layers) < len(old) if ran and refs else layers == old, (case, 'wrong stack', layers, old))
    order = [FOREGROUND] if ran and gc else []
    if ran and refs and (first or not internal):
        order.insert(0 if first else 1, PACK)
    if ran and gc:
        order.append(BACKGROUND)
    regions = [(e['category'], e['label']) for e in map(json.loads, trace.read_text().splitlines())
               if e['event'] == 'region_enter' and e.get('category') in ('maintenance', 'maintenance foreground')
               and e['label'] != 'detach']
    check(regions == order, (kind, case, tool.name, regions, order))
    verify(r, names, before)
    r.git('fsck --strict --full')
    return before


def blocked(base, kind, tool, *, combined=False):
    r = fixture(base, kind, tool, {})
    r.git('config gc.packRefs false')
    r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION'] = '0'
    r.git('branch witness')
    del r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION']
    names = r.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    before = receipts(r, GIT, names)
    indexes = {p: private_stamp(p) for p in r.packs.glob('*.idx')}
    lock = r.dot / ('packed-refs.lock' if kind.endswith('files') else 'reftable/tables.list.lock')
    lock.write_bytes(b'peer')
    held = locks(r)
    cmd = 'maintenance run --quiet --no-detach --task=pack-refs'
    if combined:
        cmd += ' --task=gc'
    p = r.run(cmd, exe=tool)
    check(p.returncode == 1 and not p.stdout and p.stderr, ('ref lock status', tool.name, p))
    check(locks(r) == held and not (r.dot / 'gc.pid').exists(), 'lost peer or leaked draft')
    check(indexes == {p: private_stamp(p) for p in r.packs.glob('*.idx')}, 'unexpected repack')
    verify(r, names, before)
    lock.unlink()
    p = r.run(cmd, exe=tool)
    check(not p.returncode and not locks(r), ('retry', p))
    check(len(list(r.packs.glob('*.idx'))) == (1 if combined else 2), 'wrong retry selection')
    verify(r, names, before)
    r.git('fsck --strict --full')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable'])
    parser.add_argument('--native', action='store_true', help='check native stop before GC on failed ref packing')
    args = parser.parse_args()
    kind = args.kind
    with TemporaryDirectory() as tmp:
        base = Path(tmp).resolve()
        blocked(base / 'blocked-control', kind, GIT)
        blocked(base / 'blocked-candidate', kind, FORI)
        print('PASS ref lock', kind, flush=True)
        if args.native:
            blocked(base / 'blocked-group', kind, FORI, combined=True)
            print('PASS native ref failure stops GC', kind, flush=True)
        for case in ('manual', 'both', 'internal', 'refs-only', 'gc-only', 'idle', 'held', 'veto', 'busy', 'detach'):
            for first in (True, False):
                key = case + ('-refs-first' if first else '-gc-first')
                left = run(base / (key + '-control'), kind, GIT, case, first)
                right = run(base / (key + '-candidate'), kind, FORI, case, first)
                check(left == right, (key, 'receipts differ'))
                print('PASS gc-refs', kind, key, flush=True)
