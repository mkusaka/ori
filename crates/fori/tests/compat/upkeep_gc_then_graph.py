"""Check post-GC graph replanning and the maintenance lock spanning both tasks."""
import argparse
import json
from pathlib import Path
from tempfile import TemporaryDirectory

from overlap import GIT, FORI, Repo, build_trace, check, require_dynamic
from upkeep_faults import locks, private_stamp, receipts, verify
from upkeep_graph_gc import BACKGROUND, FOREGROUND, GC_FIRST, GRAPH
from upkeep_operation_graph import graph_ids


RUN = 'maintenance run --quiet --no-detach ' + GC_FIRST


def fixture(base, kind, tool, trace, *, whole=False):
    repo = Repo(base, tool, trace, kind.endswith('reftable'), algorithm=kind.split('-')[0])
    repo.env['GIT_CONFIG_COUNT'] = '0'
    for key, value in [('maintenance.auto', 'false'), ('gc.auto', '1'), ('gc.autoPackLimit', '1'),
                       ('gc.writeCommitGraph', str(whole).lower()), ('maintenance.commit-graph.auto', '1'),
                       ('gc.reflogExpire', 'never'), ('gc.reflogExpireUnreachable', 'never'),
                       ('gc.pruneExpire', 'never')]:
        repo.git(['config', key, value])
    repo.git('repack -ad')
    repo.git('commit --allow-empty -qm third')
    repo.git('repack -d')
    check(len(list(repo.packs.glob('*.idx'))) == 2, 'missing pack pressure')
    return repo


def verify_graph(repo, whole=False):
    info = repo.dot / 'objects/info'
    single = info / 'commit-graph'
    chain = info / 'commit-graphs/commit-graph-chain'
    check(single.exists() == whole and chain.exists() != whole, 'wrong graph layout')
    paths = [single] if whole else [chain.parent / f'graph-{oid}.graph' for oid in chain.read_text().splitlines()]
    ids = sorted(oid for path in paths for oid in graph_ids(path, len(repo.a) // 2))
    check(ids == sorted(repo.git('-c core.commitGraph=false rev-list --all').splitlines()), 'wrong graph closure')
    check(not locks(repo) and not (repo.dot / 'gc.pid').exists(), 'left a lock or PID')
    repo.git('commit-graph verify')
    repo.git('fsck --strict --full')
    return ids


def run(base, kind, tool, trace, case):
    whole = case == 'covered'
    r = fixture(base, kind, tool, trace, whole=whole)
    chain = r.dot / 'objects/info/commit-graphs/commit-graph-chain'
    pid = r.dot / 'gc.pid'
    lock = r.dot / 'objects/maintenance.lock'
    names = r.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    before = receipts(r, GIT, names)
    if case == 'late-tip':
        # The graph is initially current. A second writer publishes after preflight.
        r.git('commit-graph write --reachable --split')
        tip = r.git('commit-tree HEAD^{tree} -p HEAD -m peer').decode()
        names += tip.encode() + b'\n'
        expected = []

        def capture():
            expected.append(receipts(r, GIT, names))

        r.overlap(RUN + ' --auto', 'create gc.pid.lock', 'update-ref refs/heads/peer ' + tip,
                  pause_candidate=True, held=['objects/maintenance.lock'], receipt=capture)
        check(not r.errors and expected and r.oid('peer') == tip, ('peer publication', r.errors))
        before = expected[0]
    elif case == 'contended':
        # Stop at graph publication, after the GC subprocess/guard has finished.
        def capture():
            check(lock.exists() and not pid.exists(), 'incorrect ownership at graph publication')
            check(len(list(r.packs.glob('*.idx'))) == 1, 'graph ran before repacking')
            check(not chain.exists(), 'early split publication')

        r.overlap(RUN, 'create commit-graph-chain.lock', 'maintenance run --no-detach --task=commit-graph',
                  pause_candidate=True, held=['objects/maintenance.lock'], receipt=capture)
        check(not r.errors, ('concurrent maintenance', r.errors))
    elif case == 'blocked':
        chain.parent.mkdir()
        peer = chain.with_suffix('.lock')
        peer.write_bytes(b'other graph writer')
        held = private_stamp(peer)
        p = r.run(RUN, exe=tool)
        check(p.returncode == 1 and str(peer).encode() in p.stderr, ('wrong graph failure', tool.name, p))
        check(locks(r) == {peer: held} and not pid.exists() and not chain.exists(), 'lost peer or partial chain')
        check(len(list(r.packs.glob('*.idx'))) == 1, 'GC did not finish first')
        verify(r, names, before)
        peer.unlink()
        p = r.run(RUN, exe=tool)
        check(not p.returncode, ('retry', p))
    else:
        events = base / 'events'
        r.env['GIT_TRACE2_EVENT'] = str(events)
        p = r.run(RUN + (' --auto' if whole else ''), exe=tool)
        del r.env['GIT_TRACE2_EVENT']
        check(not p.returncode and not p.stdout and not p.stderr, (case, tool.name, p))
        order = [(e['category'], e['label']) for e in map(json.loads, events.read_text().splitlines())
                 if e['event'] == 'region_enter' and e.get('category') in ('maintenance', 'maintenance foreground')]
        check(order == [FOREGROUND, BACKGROUND] + ([] if whole else [GRAPH]), ('task order', order))
    verify(r, names, before)
    return verify_graph(r, whole)


def preflight(base, kind, trace):
    r = fixture(base, kind, FORI, trace)
    hook = r.dot / 'hooks/pre-auto-gc'
    hook.parent.mkdir(exist_ok=True)
    hook.write_text('#!/bin/sh\necho called >called\n')
    hook.chmod(0o755)

    def snapshot():
        return {p: (p.stat().st_ino, p.read_bytes()) for p in r.dot.rglob('*') if p.is_file()}

    before = snapshot()
    for cmd in ['-c commitGraph.maxNewFilters=broken ' + RUN + ' --auto', RUN + ' --task=pack-refs']:
        p = r.run(cmd, exe=FORI)
        check(p.returncode == 128 and not (r.root / 'called').exists() and snapshot() == before, ('preflight', p))
    print('PASS gc-first preflight', kind, flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable'])
    parser.add_argument('--native', action='store_true', help='check native refusal boundaries too')
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        base = Path(tmp).resolve()
        trace = build_trace(base)
        for tool in (GIT, FORI):
            require_dynamic(tool, trace, base)
        for case in ('manual', 'covered', 'blocked', 'contended', 'late-tip'):
            left = run(base / (case + '-reference'), args.kind, GIT, trace, case)
            right = run(base / (case + '-candidate'), args.kind, FORI, trace, case)
            check(left == right, (case, left, right))
            print('PASS gc-first', args.kind, case, len(left), flush=True)
        if args.native:
            preflight(base / 'preflight', args.kind, trace)
