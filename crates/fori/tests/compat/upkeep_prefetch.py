"""Check maintenance's fetch-all selection, failed contact and local work after it."""
import argparse
import json
from pathlib import Path
import shutil
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, Repo, check
from upkeep_faults import receipts, verify
from upkeep_worktrees import inventory


ALONE = '--task=prefetch'
GRAPH = ALONE + ' --task=commit-graph'
HOURLY = '--schedule=hourly'
DAILY = '--schedule=daily'
PREFIX = 'refs/prefetch/remotes/'
FAILURE = b"error: failed to prefetch remotes\nerror: task 'prefetch' failed\n"


def compare(base, kind, native):
    algo, backend = kind.split('-')
    r = Repo(base, FORI, {}, backend == 'reftable', algorithm=algo)
    r.env.update(GIT_CONFIG_COUNT='0')
    r.git('config maintenance.strategy incremental')
    r.git('config maintenance.autoDetach false')
    r.git('clone -q --no-local . ../source')
    r.git('-C ../source commit --allow-empty -qm incoming')
    r.git('-C ../source tag incoming')
    tip = r.git('-C ../source rev-parse HEAD')
    head = r.git('rev-parse HEAD')
    names = head + b'\n' + tip + b'\n'
    for name in ('origin', 'backup'):
        r.git(['update-ref', PREFIX + name + '/gone', 'HEAD'])
    r.git('commit-graph write --split --reachable')
    fetch_head = r.dot / 'FETCH_HEAD'
    fetch_head.write_bytes(b'previous fetch\n')
    saved = base / 'saved'
    shutil.copytree(r.root, saved)

    def setup(active, settings, missing=False, reverse=False):
        shutil.rmtree(r.root)
        shutil.copytree(saved, r.root)
        remotes = ('origin',) if settings is None else ('origin', 'backup')
        for name in reversed(remotes) if reverse else remotes:
            url = '../source' if name == active and not missing else '../offline'
            r.git(['remote', 'add', name, url])
        for key, value in settings or ():
            r.git(['config', '--add', 'remote.' + key, value])

    def run(tool, command, active, missing):
        trace = base / 'trace'
        trace.unlink(missing_ok=True)
        r.env['GIT_TRACE2_EVENT'] = str(trace)
        p = r.run('maintenance run --no-detach ' + command, exe=tool)
        del r.env['GIT_TRACE2_EVENT']
        order = [e['label'] for e in map(json.loads, trace.read_text().splitlines())
                 if e.get('event') == 'region_enter' and e.get('category') == 'maintenance']
        expected = ['prefetch']
        if command == DAILY:
            expected.extend(['loose-objects', 'incremental-repack'])
        if command != ALONE:
            expected.append('commit-graph')
        check(order == expected, (tool.name, command, order, p.stderr))
        check(p.returncode == int(missing) and not p.stdout, (command, p.returncode, p.stdout, p.stderr))
        check(p.stderr.endswith(FAILURE) if missing else not p.stderr, (command, p.stderr))
        check(fetch_head.read_bytes() == b'previous fetch\n' and not list(r.dot.rglob('*.lock')), 'receipt or lock')
        refs = {line.split()[1].decode(): line.split()[0] for line in r.git('show-ref').splitlines()}
        want = {'refs/heads/main': head}
        for name in ('origin', 'backup'):
            if active == name and not missing:
                want[PREFIX + name + '/main'] = tip
            else:
                want[PREFIX + name + '/gone'] = head
        check(refs == want, (refs, want))
        rows = receipts(r, GIT, names)
        verify(r, names, rows)
        check((tip + b' commit ' in rows[-1]) == bool(active and not missing), 'incoming object')
        r.git('commit-graph verify')
        graphs = r.dot / 'objects/info/commit-graphs'
        chain = (graphs / 'commit-graph-chain').read_text().splitlines()
        included = any(bytes.fromhex(tip.decode()) in (graphs / f'graph-{oid}.graph').read_bytes() for oid in chain)
        check(included == bool(active and not missing and command != ALONE), 'prefetch graph coverage')
        if command == DAILY:
            r.git('multi-pack-index verify')
            index = (r.packs / 'multi-pack-index').read_bytes()
            check(bytes.fromhex(head.decode()) in index, 'local repack missing')
            check((bytes.fromhex(tip.decode()) in index) == bool(active and not missing), 'incoming repack')
        r.git('fsck --full --strict --no-dangling')
        return p.stderr, rows

    def pair(command, active, settings, missing=False, reverse=False):
        observed = []
        for tool in (GIT, FORI):
            setup(active, settings, missing, reverse)
            observed.append(run(tool, command, active, missing))
            if missing:
                r.git(['remote', 'set-url', active, '../source'])
                observed.append(run(tool, command, active, False))
        half = len(observed) // 2
        check(observed[:half] == observed[half:], (command, active, settings, [p[0] for p in observed]))

    skip = [('backup.skipFetchAll', 'true')]
    for command in (ALONE, GRAPH, HOURLY, DAILY):
        pair(command, 'origin', skip)
        pair(command, 'backup', [('origin.skipDefaultUpdate', 'true')], reverse=True)
        pair(command, None, skip + [('origin.skipDefaultUpdate', 'true')])
        pair(command, 'origin', [('backup.skipDefaultUpdate', 'false'), *skip,
                                 ('origin.skipFetchAll', 'true'), ('origin.skipDefaultUpdate', 'false')], reverse=True)
        print('PASS prefetch selection', command, '4 pairs', flush=True)
        pair(command, 'origin', skip, missing=True)
        pair(command, 'origin', None, missing=True)
        print('PASS prefetch failed contact and retry', command, '2 pairs', flush=True)

    for tool in (GIT, FORI):
        setup('origin', [('backup.skipFetchAll', 'invalid')])
        before = inventory(r.dot)
        p = r.run('maintenance run --no-detach ' + GRAPH, exe=tool)
        check(p.returncode == 128 and b'bad boolean config value' in p.stderr and inventory(r.dot) == before,
              ('invalid remote selection', p.returncode, p.stderr))
        setup('origin', skip, missing=True)
        outer = r.dot / 'objects/maintenance.lock'
        outer.write_bytes(b'peer')
        before = inventory(r.dot)
        for quiet in ('', '--no-quiet '):
            p = r.run('maintenance run --no-detach ' + quiet + DAILY, exe=tool)
            warning = p.stderr.endswith(b"maintenance' exists, skipping maintenance\n") if quiet else not p.stderr
            check(not p.returncode and not p.stdout and warning and FAILURE not in p.stderr
                  and inventory(r.dot) == before, ('maintenance lock before contact', p.returncode, p.stderr))
    print('PASS prefetch invalid selection and busy maintenance before transfer', flush=True)
    if native:
        for settings, args in (([], '--no-detach ' + ALONE), ([], '--no-detach ' + DAILY),
                               (skip, '--detach ' + GRAPH), (skip, '--no-detach --task=pack-refs ' + ALONE)):
            setup('origin', settings)
            before = inventory(r.dot)
            p = r.run('maintenance run ' + args, exe=FORI)
            check(p.returncode == 128 and b'grouped or detached prefetch' in p.stderr and inventory(r.dot) == before,
                  (args, p.returncode, p.stderr))
        setup('origin', skip)
        lock = r.dot / 'objects/info/commit-graphs/commit-graph-chain.lock'
        lock.write_bytes(b'peer')
        before = inventory(r.dot)
        p = r.run('maintenance run --no-detach ' + DAILY, exe=FORI)
        check(p.returncode == 128 and b'commit-graph locked' in p.stderr and inventory(r.dot) == before,
              ('graph lock before fetch', p.returncode, p.stderr))
        print('PASS prefetch guarded requests 5', flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True)
    parser.add_argument('--native', action='store_true')
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        compare(Path(tmp).resolve(), args.kind, args.native)
