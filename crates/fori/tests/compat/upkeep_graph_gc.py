"""Check both orders of automatic commit-graph and GC, including independent eligibility."""
import argparse
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import time

from overlap import FORI, GIT, Repo, check
from upkeep_faults import private_stamp, receipts, verify


TASKS = '--auto --task=commit-graph --task=gc'
GC_FIRST = '--task=gc --task=commit-graph'
GRAPH = ('maintenance', 'commit-graph')
FOREGROUND = ('maintenance foreground', 'gc')
BACKGROUND = ('maintenance', 'gc')


def run(base, kind, tool, case, limit, pressure, *, detach=False, reverse=False):
    repo = Repo(base, tool, {}, kind.endswith('reftable'), algorithm=kind.split('-')[0])
    repo.env['GIT_CONFIG_COUNT'] = '0'
    for key, value in [('maintenance.auto', 'false'), ('gc.auto', '1'), ('gc.autoPackLimit', '1'),
                       ('maintenance.commit-graph.auto', str(limit)), ('gc.writeCommitGraph', 'false'),
                       ('gc.reflogExpire', 'never'), ('gc.reflogExpireUnreachable', 'never')]:
        repo.git(['config', key, value])
    repo.git('repack -ad')
    repo.git('commit --allow-empty -qm third')
    if pressure:
        repo.git('repack -d')
    if case == 'current':
        repo.git('commit-graph write --reachable --split')
    packs = sorted(repo.packs.glob('pack-*.idx'))
    check(len(packs) == 1 + pressure, ('pack pressure', packs))
    held = repo.dot / 'objects/maintenance.lock'
    pid = repo.dot / 'gc.pid'
    peer = None
    if case in ('held', 'busy'):
        peer = held if case == 'held' else pid
        peer.write_bytes(b'1 other-host')
        original = private_stamp(peer)
    tasks = '--auto --task=gc' if case == 'single-veto' else TASKS
    if reverse:
        tasks = '--auto ' + GC_FIRST
    second_veto = case in ('second-veto', 'single-veto')
    log = repo.dot / 'gc.log'
    if second_veto:
        log.write_bytes(b'diagnostic from previous run\n')
        saved = private_stamp(log)
    hook = repo.dot / 'hooks/pre-auto-gc'
    hook.parent.mkdir(exist_ok=True)
    hook.write_text('#!/bin/sh\n'
                    'if test -f .git/objects/maintenance.lock; then echo locked; else echo unlocked; fi >>calls\n'
                    'test ! -f .git/objects/info/commit-graphs/commit-graph-chain || echo graph >>calls\n'
                    'test ! -f .git/gc.pid || echo pid >>calls\n'
                    + ('test -f .git/gc.pid || echo "1 other-host" >.git/gc.pid\n' if case == 'late' else '')
                    + ('test ! -f veto || exit 1\n: >veto\n' if second_veto else '')
                    + ('exit 1\n' if case == 'veto' else 'exit 0\n'))
    hook.chmod(0o755)
    calls = repo.root / 'calls'
    names = repo.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    expected = receipts(repo, GIT, names)
    graphs = repo.dot / 'objects/info/commit-graphs'
    chain = graphs / 'commit-graph-chain'
    old = private_stamp(chain, optional=True)
    graph_due = case != 'current' and limit != 0 and limit <= 3
    due = graph_due or pressure
    query = repo.run('maintenance is-needed ' + tasks, exe=tool)
    check(query.returncode == int(not due) and not query.stdout and not query.stderr and not calls.exists(),
          (case, 'query', query))
    trace = base / 'events'
    repo.env['GIT_TRACE2_EVENT'] = str(trace)
    flag = '--detach' if detach else '--no-detach'
    result = repo.run(f'maintenance run --quiet {flag} {tasks}', exe=tool)
    del repo.env['GIT_TRACE2_EVENT']
    check(not result.returncode and not result.stdout and not result.stderr, (case, tool.name, result))
    if detach:
        deadline = time.monotonic() + 30
        while held.exists() or pid.exists():
            check(time.monotonic() < deadline, ('worker did not finish', case))
            time.sleep(.02)
    ran = due and case not in ('held', 'veto')
    collect = ran and pressure and case not in ('busy', 'late') and not second_veto
    if second_veto:
        check(private_stamp(log) == saved, 'discarded prior diagnostic on veto')
    write = ran and graph_due
    hooks = calls.read_bytes() if calls.exists() else b''
    expected_hooks = b''
    if due and case != 'held':
        expected_hooks = b'locked\n'
        if old:
            expected_hooks += b'graph\n'
        if case == 'busy':
            expected_hooks += b'pid\n'
    if ran and pressure:
        expected_hooks += b'locked\n'
        if (write and not reverse) or old:
            expected_hooks += b'graph\n'
        if case in ('busy', 'late'):
            expected_hooks += b'pid\n'
    check(hooks == expected_hooks, (case, tool.name, 'hook calls', hooks, expected_hooks))
    if peer:
        check(private_stamp(peer) == original, ('changed peer', case))
    if case == 'late':
        check(pid.read_bytes() == b'1 other-host\n', 'overwrote hook collector')
    if case not in ('busy', 'late'):
        check(not pid.exists(), ('left PID', case))
    check(list(repo.dot.rglob('*.lock')) == ([held] if case == 'held' else []), ('unexpected lock', case))
    if write:
        tip = bytes.fromhex(repo.oid())
        layers = chain.read_text().splitlines()
        check(any(tip in (graphs / f'graph-{oid}.graph').read_bytes() for oid in layers), ('missing graph tip', case))
    else:
        check(private_stamp(chain, optional=True) == old, ('unexpected graph update', case))
    if chain.exists():
        repo.git('commit-graph verify')
    check(not (graphs.parent / 'commit-graph').exists(), 'GC wrote a disabled monolithic graph')
    after = sorted(repo.packs.glob('pack-*.idx'))
    check(len(after) == 1 if collect else after == packs, (case, tool.name, 'wrong pack selection', after))
    regions = [(e['category'], e['label']) for e in map(json.loads, trace.read_text().splitlines())
               if e['event'] == 'region_enter' and e.get('category') in ('maintenance', 'maintenance foreground')]
    # A busy collector may be detected before entering the GC task itself.
    if case in ('busy', 'late'):
        check(regions.count(GRAPH) == 1, ('missing independent graph', regions))
    elif not detach:
        scheduled = collect or second_veto
        order = [FOREGROUND, BACKGROUND] if scheduled else []
        if write:
            order.insert(len(order) if reverse else min(1, len(order)), GRAPH)
        check(regions == order, (case, tool.name, 'phase order', regions, order))
    verify(repo, names, expected)
    repo.git('fsck --full --strict')
    print('PASS gc-graph' if reverse else 'PASS graph-gc', kind, tool.name, case, regions, flush=True)


def compare(base, kind):
    for case, limit, pressure in [
        ('idle', 4, False),
        ('disabled', 0, False),
        ('graph', 3, False),
        ('gc', 4, True),
        ('gc-only', 0, True),
        ('both', 3, True),
        ('forced', -1, True),
        ('current', 1, True),
        ('held', 1, True),
        ('busy', 1, True),
        ('late', 1, True),
        ('veto', 1, True),
        ('second-veto', 1, True),
        ('single-veto', 0, True),
        ('detach', 1, True),
    ]:
        for role, tool in [('reference', GIT), ('candidate', FORI)]:
            run(base / (case + role), kind, tool, case, limit, pressure, detach=case == 'detach')
            if case != 'single-veto':
                run(base / ('reverse-' + case + role), kind, tool, case, limit, pressure,
                    detach=case == 'detach', reverse=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable'])
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        compare(Path(tmp).resolve(), args.kind)
