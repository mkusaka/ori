"""Compare the complete foreground maintenance pass and its single background GC."""
import argparse
import hashlib
from itertools import permutations
import json
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import time

from overlap import FORI, GIT, check
from upkeep_cleanup import completed
from upkeep_expiry import record, stack
from upkeep_faults import locks, private_stamp, receipts, table_inventory, verify
from upkeep_gc_expire import EXPIRE, RUN, logs, prepare
from upkeep_gc_refs import PACK
from upkeep_graph_gc import BACKGROUND, FOREGROUND


GC = 'gc'
REFS = 'pack-refs'
EXPIRE_LOGS = 'reflog-expire'
TASKS = (REFS, EXPIRE_LOGS, GC)


def options(order):
    return ' '.join('--task=' + task for task in order)


def fixture(base, kind, tool, case):
    r = prepare(base, kind, tool, case)
    r.git('config gc.packRefs ' + ('true' if case == 'internal' else 'false'))
    if case in ('idle-gc', 'idle'):
        r.git('config gc.auto 0')
    if case != 'idle':
        r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION'] = '0'
        r.git('update-ref --stdin', b''.join(f'create refs/heads/r{i} HEAD\n'.encode() for i in range(20)))
        for i in range(4):
            r.git(f'branch extra{i}')
        del r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION']
        check(not r.run('maintenance is-needed --auto --task=pack-refs').returncode, 'expected ref pressure')
    return r


def run(base, kind, tool, case, order, observed):
    r = fixture(base, kind, tool, case)
    observed['repo'] = r
    pid = r.dot / 'gc.pid'
    if case == 'held':
        (r.dot / 'objects/maintenance.lock').write_bytes(b'other maintenance')
    if case == 'busy':
        pid.write_bytes(b'1 other-host')
    saved = locks(r), private_stamp(pid, optional=True)
    names = r.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    observed['names'] = names
    before = receipts(r, GIT, names)
    old = logs(r)
    calls = r.root / 'calls'
    args = options(order)
    if case != 'manual':
        args += ' --auto'
        q = r.run('maintenance is-needed ' + args, exe=tool)
        check(q.returncode == int(case == 'idle') and not q.stderr and not q.stdout, (case, q))
        check(not calls.exists() and old == logs(r), 'query ran hook or expired logs')
    trace = base / 'events'
    r.env['GIT_TRACE2_EVENT'] = str(trace)
    cmd = RUN.replace('--no-detach', '--detach') if case == 'detach' else RUN
    p = r.run(cmd + args, exe=tool)
    del r.env['GIT_TRACE2_EVENT']
    check(not p.returncode and not p.stdout and not p.stderr, (case, order, tool.name, p))
    if case == 'detach':
        completed(r, time.monotonic() + 20)
    check((locks(r), private_stamp(pid, optional=True)) == saved, 'changed peer or leaked worker')
    ran = case not in ('held', 'veto', 'idle')
    gc = ran and case != 'idle-gc'
    hooks = 0 if case in ('manual', 'held', 'idle') else 1 + int(gc)
    check((calls.read_bytes() if calls.exists() else b'') == b'locked\n' * hooks, (case, 'hook calls'))
    observed['trace'] = trace.read_bytes()
    regions = [(e['category'], e['label']) for e in map(json.loads, observed['trace'].decode().splitlines())
               if e['event'] == 'region_enter' and e.get('category') in ('maintenance', 'maintenance foreground')]
    foreground = [label for category, label in regions if category == 'maintenance foreground']
    check(foreground == [task for task in order if task in foreground], ('order', case, order, regions))
    if case == 'manual':
        check(foreground == list(order), ('missing foreground task', regions))
    if gc:
        check(FOREGROUND in regions and regions[-1] == BACKGROUND, ('missing GC phase', regions))
    elif ran:
        check(EXPIRE in regions and FOREGROUND not in regions and BACKGROUND not in regions, ('idle GC', regions))
    else:
        check(not regions, ('ran when skipped', regions))
    if case == 'disabled':
        check(EXPIRE not in regions, 'disabled expiry scheduled')
    if case == 'internal' and order[0] == GC:
        check(EXPIRE not in regions, 'did not resample after GC')
    check(len(list(r.packs.glob('*.idx'))) == (1 if gc and case != 'busy' else 2), 'wrong collection')
    if kind.endswith('files') and ran:
        check((r.dot / 'packed-refs').exists() and not (r.dot / 'refs/heads/r0').exists(), 'missed ref packing')
        check(PACK in regions or case == 'internal', 'missing ref task')
    expected = {name: b'' for name in old} if ran else old
    check(logs(r) == expected, 'unexpected log cuts')
    after = receipts(r, GIT, names)
    observed['receipts'] = after
    check(before[:2] == after[:2] and before[3] == after[3], 'changed refs or objects')
    check(after[2] == (b'' if ran else before[2]), 'wrong complete log inventory')
    verify(r, names, after)
    r.git('fsck --strict --full')
    observed['stack'] = stack(r) if kind.endswith('reftable') else None
    return regions, after, observed['stack']


def detach_evidence(kind, side, observed):
    r = observed.get('repo')
    if r is None:
        return
    # Never run maintenance again. Prefer the exact inputs to the failed comparison.
    r.env.pop('GIT_TRACE2_EVENT', None)
    trace = observed.get('trace')
    path = r.base / 'events'
    if trace is None:
        trace = path.read_bytes() if path.exists() else b''
    events = []
    for line in trace.splitlines():
        try:
            e = json.loads(line)
        except (ValueError, UnicodeError):
            events.append(['invalid', len(line), hashlib.sha256(line).hexdigest()])
            continue
        if e.get('category') in ('maintenance', 'maintenance foreground'):
            events.append([e['event'], e['category'], e.get('label')])
    calls = r.root / 'calls'
    print('DETACH trace', side, json.dumps(dict(events=events, bytes=len(trace), complete=trace.endswith(b'\n'),
          hooks=calls.read_bytes().splitlines().count(b'locked') if calls.exists() else 0,
          maintenance=(r.dot / 'objects/maintenance.lock').exists(), pid=(r.dot / 'gc.pid').exists(),
          indexes=len(list(r.packs.glob('*.idx'))))), flush=True)
    if kind.endswith('reftable'):
        try:
            snapshot = observed.get('stack')
            if snapshot is None:
                snapshot, residue = table_inventory(r)
                print('DETACH unlisted', side, len(residue), flush=True)
            record(sys.stdout, kind, 'detach-' + side, snapshot, None)
        except Exception as error:
            print('DETACH stack unavailable', side, type(error).__name__, flush=True)
    if 'names' in observed:
        for reader, tool in [('git', GIT), ('candidate', FORI)]:
            try:
                state = observed.get('receipts') if reader == 'git' else None
                if state is None:
                    state = receipts(r, tool, observed['names'])
                for key, value in zip(('HEAD', 'refs', 'logs', 'objects'), state):
                    print('DETACH receipt', side, reader, key, value.hex(), flush=True)
            except Exception as error:
                print('DETACH receipts unavailable', side, reader, type(error).__name__, flush=True)


def paired(root, i, kind, case, order):
    control, candidate = {}, {}
    try:
        a = run(root / f'git-{i}', kind, GIT, case, order, control)
        b = run(root / f'fori-{i}', kind, FORI, case, order, candidate)
        check(a == b, (case, order, a[0], b[0], 'receipts', a[1] == b[1], 'stack', a[2] == b[2]))
    except Exception:
        if case == 'detach':
            for side, observed in [('control', control), ('candidate', candidate)]:
                try:
                    detach_evidence(kind, side, observed)
                except Exception as error:
                    print('DETACH evidence unavailable', side, type(error).__name__, flush=True)
        raise


def protected(base, kind, case):
    r = fixture(base, kind, FORI, case)
    order = TASKS
    if case == 'invalid':
        r.git('config gc.refs/heads/old.reflogExpire invalid-date')
    if case == 'stopped':
        (r.dot / 'rebase-merge').mkdir()
    if case == 'locked':
        (r.dot / ('packed-refs.lock' if kind.endswith('files') else 'reftable/tables.list.lock')).write_bytes(b'peer')
    if case == 'unsupported':
        order += ('commit-graph',)

    def image():
        return {p: private_stamp(p) for p in r.dot.rglob('*') if p.is_file()}

    before = image()
    cmd = RUN + options(order) + (' --auto' if case != 'locked' else '')
    p = r.run(cmd, exe=FORI)
    check(p.returncode == (1 if case == 'locked' else 128) and p.stderr, (case, p))
    check(image() == before, (case, 'partial mutation'))
    check((r.root / 'calls').exists() == (case == 'late'), (case, 'wrong hook boundary'))
    if case == 'late':
        check((r.dot / 'rebase-merge').is_dir(), 'lost hook operation')
    print('PASS group protection', kind, case, flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable'])
    parser.add_argument('--native', action='store_true')
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        cases = [(case, order) for case in ('manual', 'auto') for order in permutations(TASKS)]
        cases.extend([('internal', (GC, REFS, EXPIRE_LOGS)), ('idle-gc', TASKS), ('idle', TASKS),
                      ('held', TASKS), ('busy', TASKS), ('veto', TASKS), ('disabled', TASKS),
                      ('detach', (REFS, GC, EXPIRE_LOGS))])
        for i, (case, order) in enumerate(cases):
            paired(root, i, args.kind, case, order)
            print('PASS gc group', args.kind, case, order, flush=True)
        if args.native:
            for case in ('invalid', 'stopped', 'locked', 'late', 'unsupported'):
                protected(root / case, args.kind, case)
