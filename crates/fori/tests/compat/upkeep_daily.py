"""Compare daily maintenance with individual tasks disabled, including an empty pack store."""
import argparse
import json
from pathlib import Path
import shutil
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, Repo, check
from upkeep_faults import receipts, verify
from upkeep_prefetch import DAILY, FAILURE, PREFIX
from upkeep_worktrees import inventory


LOOSE = 'loose-objects'
INDEX = 'incremental-repack'
GRAPH = 'commit-graph'
LOCAL = (LOOSE, INDEX, GRAPH)
EMPTY = (b'error: no pack files to index.\nerror: failed to write multi-pack-index\n'
         b"error: task 'incremental-repack' failed\n")


def compare(base, kind, native):
    algo, backend = kind.split('-')
    r = Repo(base, FORI, {}, backend == 'reftable', algorithm=algo)
    r.env.update(GIT_CONFIG_COUNT='0')
    r.git('config maintenance.strategy incremental')
    r.git('config maintenance.autoDetach false')
    r.git('clone -q --no-local . ../source')
    r.git('-C ../source commit --allow-empty -qm incoming')
    tip = r.git('-C ../source rev-parse HEAD')
    head = r.git('rev-parse HEAD')
    names = head + b'\n' + tip + b'\n'
    fetch_head = r.dot / 'FETCH_HEAD'
    fetch_head.write_bytes(b'previous fetch\n')
    saved = base / 'saved'
    shutil.copytree(r.root, saved)

    def setup(remote, packed):
        shutil.rmtree(r.root)
        shutil.copytree(saved, r.root)
        if packed:
            r.git('repack -adq')
        if remote:
            r.git(['remote', 'add', 'origin', remote])
            r.git(['update-ref', PREFIX + 'origin/gone', 'HEAD'])

    def observe(tool, tasks, remote, packed, selection):
        setup(remote, packed)
        order = (('prefetch',) if remote else ()) + tasks
        if selection != 'explicit':
            key, value = ('schedule', 'weekly') if selection == 'weekly' else ('enabled', 'false')
            for name in LOCAL:
                if name not in tasks:
                    r.git(['config', f'maintenance.{name}.{key}', value])
            options = DAILY
        else:
            options = ' '.join('--task=' + name for name in order)
        missing = remote == '../offline'
        incoming = remote == '../source'
        empty = INDEX in tasks and LOOSE not in tasks and not packed
        trace = base / 'trace'
        trace.unlink(missing_ok=True)
        r.env['GIT_TRACE2_EVENT'] = str(trace)
        p = r.run('maintenance run --no-detach ' + options, exe=tool)
        del r.env['GIT_TRACE2_EVENT']
        actual = tuple(e['label'] for e in map(json.loads, trace.read_text().splitlines())
                       if e.get('event') == 'region_enter' and e.get('category') == 'maintenance')
        check(actual == order, ('task order', options, order, actual, p.stderr))
        check(p.returncode == int(missing or empty) and not p.stdout, (options, p.returncode, p.stdout, p.stderr))
        tail = EMPTY if empty else b''
        check(p.stderr.endswith(FAILURE + tail) if missing else p.stderr == tail, (order, p.stderr))
        check(not list(r.dot.rglob('*.lock')) and fetch_head.read_bytes() == b'previous fetch\n', 'lock or receipt')
        refs = {line.split()[1].decode(): line.split()[0] for line in r.git('show-ref').splitlines()}
        want = {'refs/heads/main': head}
        if incoming:
            want[PREFIX + 'origin/main'] = tip
        if missing:
            want[PREFIX + 'origin/gone'] = head
        check(refs == want, (order, refs, want))
        rows = receipts(r, GIT, names)
        verify(r, names, rows)
        check((tip + b' commit ' in rows[-1]) == incoming, 'object transfer')

        graphs = r.dot / 'objects/info/commit-graphs'
        chain = graphs / 'commit-graph-chain'
        check(chain.exists() == (GRAPH in tasks), ('split graph', order))
        if chain.exists():
            r.git('commit-graph verify')
            layers = [(graphs / f'graph-{oid}.graph').read_bytes() for oid in chain.read_text().splitlines()]
            for oid, expected in ((head, True), (tip, incoming)):
                check(any(bytes.fromhex(oid.decode()) in layer for layer in layers) == expected,
                      ('graph coverage', order, oid))
        index = r.packs / 'multi-pack-index'
        check(index.exists() == (INDEX in tasks and not empty), ('multi-pack-index', order))
        if index.exists():
            r.git('multi-pack-index verify')
            data = index.read_bytes()
            check(bytes.fromhex(head.decode()) in data, 'local pack missing')
            check((bytes.fromhex(tip.decode()) in data) == (incoming and LOOSE in tasks), 'incoming index entry')
        objects = {line.split()[1] for idx in r.packs.glob('*.idx')
                   for line in r.git('show-index', idx.read_bytes()).splitlines()}
        check((head in objects) == (packed or LOOSE in tasks), 'local packing')
        check((tip in objects) == (incoming and LOOSE in tasks), 'incoming packing')
        r.git('fsck --full --strict --no-dangling')
        return p.stderr, rows, objects

    def pair(tasks, remote='../source', packed=False, selection='disabled'):
        left, right = [observe(tool, tasks, remote, packed, selection) for tool in (GIT, FORI)]
        check(left == right, (tasks, remote, packed, selection, left[0], right[0]))

    for tasks in ((LOOSE,), (INDEX,), (LOOSE, INDEX), (LOOSE, GRAPH), (INDEX, GRAPH)):
        pair(tasks)
        pair(tasks, selection='explicit')
        pair(tasks, packed=True)
        pair(tasks, remote='../offline')
        pair(tasks, selection='weekly')
        print('PASS daily subset', '+'.join(tasks), '5 pairs', flush=True)
    pair((INDEX, GRAPH), remote=None, selection='explicit')
    pair((INDEX, GRAPH), remote=None, packed=True, selection='explicit')
    print('PASS local incremental task before graph 2 pairs', flush=True)

    if native:
        for tasks in ((GRAPH, LOOSE), (INDEX, LOOSE), (GRAPH, INDEX), (LOOSE, GRAPH, INDEX)):
            setup('../source', False)
            before = inventory(r.dot)
            options = ' '.join('--task=' + name for name in ('prefetch', *tasks))
            p = r.run('maintenance run --no-detach ' + options, exe=FORI)
            check(p.returncode == 128 and b'grouped or detached prefetch' in p.stderr and inventory(r.dot) == before,
                  ('reordered tasks', tasks, p.returncode, p.stderr))
        for task, path in ((INDEX, r.packs / 'multi-pack-index.lock'),
                           (GRAPH, r.dot / 'objects/info/commit-graphs/commit-graph-chain.lock')):
            setup('../source', False)
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(b'peer')
            before = inventory(r.dot)
            p = r.run('maintenance run --no-detach --task=prefetch --task=loose-objects --task=' + task, exe=FORI)
            check(p.returncode == 128 and b'lock' in p.stderr and inventory(r.dot) == before,
                  ('locked task before prefetch', task, p.returncode, p.stderr))
        print('PASS daily rejected orders and locked tasks 6', flush=True)

        for disabled, path in ((INDEX, r.packs / 'multi-pack-index.lock'),
                               (GRAPH, r.dot / 'objects/info/commit-graphs/commit-graph-chain.lock')):
            setup('../source', False)
            r.git(['config', 'maintenance.' + disabled + '.enabled', 'false'])
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(b'peer')
            before = inventory(path.parent)[path]
            p = r.run('maintenance run --no-detach ' + DAILY, exe=FORI)
            check(not p.returncode and not p.stderr and inventory(path.parent)[path] == before,
                  ('disabled task lock', disabled, p.returncode, p.stderr))
            check(r.git(['rev-parse', PREFIX + 'origin/main']) == tip, 'prefetch skipped with disabled task')
            check(list(r.dot.rglob('*.lock')) == [path], 'unexpected reservation')
            verify(r, names, receipts(r, GIT, names))
            r.git('fsck --full --strict --no-dangling')
        print('PASS daily disabled task locks 2', flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True)
    parser.add_argument('--native', action='store_true')
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        compare(Path(tmp).resolve(), args.kind, args.native)
