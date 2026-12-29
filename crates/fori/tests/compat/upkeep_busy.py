"""Distinguish maintenance exclusion from a busy background collector."""
import argparse
import json
from pathlib import Path
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, build_trace, check, require_dynamic
from upkeep_faults import locks, private_stamp, receipts, verify
from upkeep_gc_then_graph import GC_FIRST, fixture
from upkeep_graph_gc import BACKGROUND, FOREGROUND, GRAPH


RUN = 'maintenance run --quiet --no-detach '
GC = '--task=gc'
GRAPH_FIRST = '--task=commit-graph --task=gc'


def seed(base, kind, tool, trace):
    r = fixture(base, kind, tool, trace)
    r.git('config gc.reflogExpire all')
    names = r.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    before = receipts(r, GIT, names)
    check(before[2] and r.git('reflog show HEAD'), 'missing expiry control')
    return r, names, before


def packs(r):
    return {p: private_stamp(p) for p in r.packs.iterdir() if p.is_file()}


def busy(base, kind, tool, case, tasks, auto):
    r, names, before = seed(base, kind, tool, {})
    pid = r.dot / 'gc.pid'
    pid.write_bytes(b'1 peer-host')
    log = r.dot / 'gc.log'
    log.write_bytes(b'peer diagnostic\n')
    original = private_stamp(pid), private_stamp(log), packs(r)
    outer = r.dot / 'objects/maintenance.lock'
    if case == 'held':
        outer.write_bytes(b'peer')
    if case == 'disabled':
        r.git('config gc.reflogExpire never')
        r.git('config gc.packRefs false')
    peer = locks(r)
    trace = base / 'events'
    r.env['GIT_TRACE2_EVENT'] = str(trace)
    direct = case.startswith('direct')
    cmd = 'gc --quiet --no-detach' if direct else RUN + tasks
    result = r.run(cmd + (' --auto' if auto else ''), exe=tool)
    del r.env['GIT_TRACE2_EVENT']
    status = 0 if auto or peer else 128 if direct else 1
    check(result.returncode == status and not result.stdout, (tool.name, case, result))
    if status:
        check(b'peer-host' in result.stderr and b'pid 1' in result.stderr, ('missing owner', result.stderr))
    else:
        check(not result.stderr, ('unexpected diagnostic', result.stderr))
    check((private_stamp(pid), private_stamp(log), packs(r)) == original, 'changed collector files')
    check(locks(r) == peer, 'changed peer lock or leaked draft')
    ran = not direct and not peer
    expired = ran and case != 'disabled'
    expected = (*before[:2], b'', before[3]) if expired else before
    verify(r, names, expected)
    check(bool(r.git('reflog show HEAD')) != expired, 'wrong foreground expiry')
    if kind.endswith('files') and not auto:
        check((r.dot / 'packed-refs').exists() == expired, 'wrong foreground pack-refs')
    regions = [(e['category'], e['label']) for e in map(json.loads, trace.read_text().splitlines())
               if e['event'] == 'region_enter' and e.get('category') in ('maintenance', 'maintenance foreground')]
    order = [FOREGROUND, BACKGROUND] if ran else []
    graph = ran and tasks != GC
    if graph:
        order.insert(1 if tasks == GRAPH_FIRST else 2, GRAPH)
    check(regions == order, (case, tool.name, regions, order))
    chain = r.dot / 'objects/info/commit-graphs/commit-graph-chain'
    check(chain.exists() == graph, 'independent graph task')
    if graph:
        r.git('commit-graph verify')
    r.git('fsck --strict --full')
    return expected


def live(base, kind, tool, trace, *, reverse=False):
    r, names, before = seed(base, kind, tool, trace)
    original = packs(r)
    expected = (*before[:2], b'', before[3])

    def at_gate():
        check(packs(r) == original and not locks(r), 'competing collection or leaked lock')
        verify(r, names, expected)

    # Stop a real direct collector before its foreground work. Only the other
    # maintenance command can have expired the logs when the receipt is taken.
    r.overlap('-c gc.reflogExpire=never gc --no-detach --quiet', 'after-rename gc.pid',
              RUN + GC + ' --auto', pause_candidate=reverse, held=['gc.pid'], receipt=at_gate)
    check(not r.errors and not (r.dot / 'gc.pid').exists() and not locks(r), ('live collector', r.errors))
    verify(r, names, expected)
    r.git('fsck --strict --full')


def invalid_pid(base, kind):
    r, names, before = seed(base, kind, FORI, {})
    pid = r.dot / 'gc.pid'
    pid.write_bytes(b'1 peer-host' + b' ' * 4096)
    original = private_stamp(pid), packs(r)
    for args in (GC, GC_FIRST + ' --auto'):
        result = r.run(RUN + args, exe=FORI)
        check(result.returncode == 128 and b'oversized gc.pid' in result.stderr, ('invalid PID', result))
        check((private_stamp(pid), packs(r)) == original and not locks(r), 'changed collector state')
        check(not (r.dot / 'packed-refs').exists(), 'packed refs before PID validation')
        verify(r, names, before)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable'])
    parser.add_argument('--native', action='store_true', help='also test native PID validation')
    args = parser.parse_args()
    kind = args.kind
    with TemporaryDirectory() as tmp:
        base = Path(tmp).resolve()
        for case, tasks, auto in [('direct', GC, False), ('direct-auto', GC, True), ('manual', GC, False),
                                  ('auto', GC, True), ('first', GC_FIRST, False), ('last', GRAPH_FIRST, False),
                                  ('auto-first', GC_FIRST, True), ('auto-last', GRAPH_FIRST, True),
                                  ('held', GC_FIRST, False), ('disabled', GC, False)]:
            left = busy(base / (case + '-control'), kind, GIT, case, tasks, auto)
            right = busy(base / (case + '-candidate'), kind, FORI, case, tasks, auto)
            check(left == right, (case, 'receipts differ'))
            print('PASS busy', kind, case, flush=True)
        trace = build_trace(base)
        require_dynamic(GIT, trace, base)
        live(base / 'live-control', kind, GIT, trace)
        live(base / 'live-candidate', kind, FORI, trace)
        require_dynamic(FORI, trace, base)
        live(base / 'live-reverse', kind, FORI, trace, reverse=True)
        print('PASS busy', kind, 'live both orders', flush=True)
        if args.native:
            invalid_pid(base / 'invalid', kind)
            print('PASS busy', kind, 'invalid PID', flush=True)
