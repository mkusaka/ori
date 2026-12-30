"""Exercise separately requested expiry on either side of foreground GC."""
import argparse
import json
from pathlib import Path
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, check
from upkeep_expiry import stack
from upkeep_faults import locks, receipts, verify
from upkeep_gc_then_graph import fixture
from upkeep_graph_gc import BACKGROUND, FOREGROUND


EXPIRE = ('maintenance foreground', 'reflog-expire')
RUN = 'maintenance run --quiet --no-detach '
FIRST = '--task=reflog-expire --task=gc'
LAST = '--task=gc --task=reflog-expire'


def prepare(base, kind, tool, case):
    r = fixture(base, kind, tool, {})
    r.git('branch old HEAD^')
    r.git('config gc.refs/heads/old.reflogExpire all')
    if case not in ('per-ref', 'forced', 'idle'):
        r.git('config gc.reflogExpire all')
    if case in ('only', 'idle'):
        r.git('config gc.auto 0')
    limit = {'forced': -1, 'disabled': 0}.get(case, 1)
    r.git(f'config maintenance.reflog-expire.auto {limit}')
    hook = r.dot / 'hooks/pre-auto-gc'
    hook.parent.mkdir(exist_ok=True)
    hook.write_text('#!/bin/sh\n'
                    'if test -f .git/objects/maintenance.lock; then echo locked; else echo unlocked; fi >>calls\n'
                    + ('mkdir .git/rebase-merge\n' if case == 'late' else '')
                    + ('exit 1\n' if case == 'veto' else 'exit 0\n'))
    hook.chmod(0o755)
    return r


def logs(r):
    return {ref: r.git(f'reflog show --format=%H:%gs {ref}') for ref in ('main', 'HEAD', 'old')}


def run(base, kind, tool, case, tasks):
    r = prepare(base, kind, tool, case)
    names = r.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    before = receipts(r, GIT, names)
    initial = logs(r)
    check(all(initial.values()), 'empty initial reflog')
    if case == 'held':
        (r.dot / 'objects/maintenance.lock').write_bytes(b'peer')
    peer = locks(r)
    calls = r.root / 'calls'
    auto = case not in ('manual', 'per-ref')
    if auto:
        tasks += ' --auto'
        p = r.run('maintenance is-needed ' + tasks, exe=tool)
        check(p.returncode == int(case == 'idle') and not p.stdout and not p.stderr, (case, p))
        check(not calls.exists() and logs(r) == initial and locks(r) == peer, 'query had effects')
    trace = base / 'events'
    r.env['GIT_TRACE2_EVENT'] = str(trace)
    p = r.run(RUN + tasks, exe=tool)
    del r.env['GIT_TRACE2_EVENT']
    check(not p.returncode and not p.stdout and not p.stderr, (case, tool.name, p))
    ran = case not in ('idle', 'held', 'veto')
    gc = ran and case != 'only'
    expected = initial.copy()
    if ran:
        expected['old'] = b''
        if case not in ('per-ref', 'forced'):
            expected['main'] = expected['HEAD'] = b''
    check(logs(r) == expected, (case, tool.name, 'wrong log cut', logs(r), expected))
    count = 0 if not auto or case in ('idle', 'held') else 1 + int(gc)
    check((calls.read_bytes() if calls.exists() else b'') == b'locked\n' * count, (case, 'hooks', count))
    check(locks(r) == peer and not (r.dot / 'gc.pid').exists(), 'lock or PID changed')
    check(len(list(r.packs.glob('*.idx'))) == (1 if gc else 2), 'wrong pack selection')
    order = [FOREGROUND, BACKGROUND] if gc else []
    first = tasks.startswith(FIRST)
    if ran and case != 'disabled' and (first or not auto or not gc or case == 'forced'):
        order.insert(0 if first else 1, EXPIRE)
    regions = [(e['category'], e['label']) for e in map(json.loads, trace.read_text().splitlines())
               if e['event'] == 'region_enter' and e.get('category') in ('maintenance', 'maintenance foreground')]
    check(regions == order, (case, tool.name, 'order', regions, order))
    after = receipts(r, GIT, names)
    check(before[:2] == after[:2] and before[3] == after[3], 'changed tips or object bytes')
    verify(r, names, after)
    r.git('fsck --strict --full')
    return after, stack(r) if kind.endswith('reftable') else None


def blocked(base, kind, tool, *, combined=False):
    r = prepare(base, kind, tool, 'per-ref')
    r.git('config gc.packRefs false')
    names = r.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    expected = receipts(r, GIT, names)
    initial = logs(r)
    lock = r.dot / ('refs/heads/old.lock' if kind.endswith('files') else 'reftable/tables.list.lock')
    lock.write_bytes(b'peer')
    held = locks(r)
    cmd = RUN + (FIRST if combined else '--task=reflog-expire')
    p = r.run(cmd, exe=tool)
    check(p.returncode == 1 and not p.stdout and b"task 'reflog-expire' failed" in p.stderr,
          ('unnamed failed task', tool.name, p))
    check(locks(r) == held and not (r.dot / 'gc.pid').exists(), 'peer lock or PID changed')
    check(len(list(r.packs.glob('*.idx'))) == 2 and logs(r) == initial, 'collection after failed expiry')
    verify(r, names, expected)
    lock.unlink()
    p = r.run(cmd, exe=tool)
    check(not p.returncode and not locks(r) and logs(r) == {**initial, 'old': b''}, ('expiry retry', p))
    check(len(list(r.packs.glob('*.idx'))) == (1 if combined else 2), 'wrong retry selection')
    r.git('fsck --strict --full')


def native(base, kind, case):
    r = prepare(base, kind, FORI, case)
    if case == 'late':
        # Make premature foreground pack-refs observable even under --auto.
        r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION'] = '0'
        r.git('update-ref --stdin', b''.join(f'create refs/heads/t{i} HEAD\n'.encode() for i in range(20)))
        for i in range(4):
            r.git(f'branch extra{i}')
        del r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION']
        check(not r.run('maintenance is-needed --auto --task=pack-refs', exe=GIT).returncode, 'no ref pressure')
    if case == 'stopped':
        (r.dot / 'rebase-merge').mkdir()
    if case == 'shallow':
        (r.dot / 'shallow').write_text(r.oid('HEAD^') + '\n')
    if case == 'invalid':
        r.git('config gc.refs/heads/old.reflogExpire not-a-date')

    def image():
        return {p: (p.stat().st_ino, p.read_bytes()) for p in r.dot.rglob('*') if p.is_file()}

    before = image()
    for tasks in (FIRST, LAST):
        p = r.run(RUN + tasks + ' --auto', exe=FORI)
        check(p.returncode == 128 and p.stderr and before == image(), (case, 'preflight or late guard', p))
        if case == 'late':
            check((r.root / 'calls').read_bytes() == b'locked\n', 'missed hook')
            (r.root / 'calls').unlink()
            (r.dot / 'rebase-merge').rmdir()
        else:
            check(not (r.root / 'calls').exists(), 'ran hook before refusal')
    print('PASS expiry protection', kind, case, flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable'])
    parser.add_argument('--native', action='store_true', help='also verify protected native layouts')
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        base = Path(tmp).resolve()
        blocked(base / 'blocked-control', args.kind, GIT)
        blocked(base / 'blocked-candidate', args.kind, FORI)
        print('PASS expiry lock', args.kind, flush=True)
        for case in ('manual', 'auto', 'per-ref', 'forced', 'disabled', 'only', 'idle', 'held', 'veto'):
            for tasks in (FIRST, LAST):
                key = case + ('-expire-first' if tasks == FIRST else '-gc-first')
                left = run(base / (key + '-control'), args.kind, GIT, case, tasks)
                right = run(base / (key + '-candidate'), args.kind, FORI, case, tasks)
                check(left == right, (key, 'receipt or decoded stack mismatch', left[1], right[1]))
                print('PASS gc-expire', args.kind, key, flush=True)
        if args.native:
            blocked(base / 'blocked-group', args.kind, FORI, combined=True)
            print('PASS expiry protection', args.kind, 'blocked', flush=True)
            for case in ('stopped', 'shallow', 'invalid', 'late'):
                native(base / case, args.kind, case)
