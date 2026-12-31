"""Paired upkeep measurements on complete repositories with Go/Linux trees."""
import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / 'bench'))
import bench
from upkeep_operation_graph import graph_ids


def snapshot(root, size):
    bench.fixture(size, root, Path.home() / '.cache/fori-packs')
    git = bench.git
    # The shared network fixture is shallow. Build a full root carrying its
    # exact tree, rather than timing Git's shallow graph no-op.
    tree = git('rev-parse', 'HEAD^{tree}').strip().decode()
    commit = git('commit-tree', tree, '-m', size).strip().decode()
    git('update-ref', 'HEAD', commit)
    git('reflog', 'expire', '--expire=all', '--all')
    git('repack', '-adn', '--no-write-bitmap-index')
    Path('.git/shallow').unlink(missing_ok=True)
    git('config', 'repack.updateServerInfo', 'false')
    git('config', 'pack.threads', '2')
    for i in range(10):
        Path('bench-input').write_text(str(i))
        git('add', 'bench-input')
        git('commit', '-qm', f'change {i}')
    git('fsck', '--full')
    saved = root / 'saved'
    shutil.copytree('.git', saved)

    def reset():
        shutil.rmtree('.git')
        shutil.copytree(saved, '.git')
    return reset


def expected_ids():
    return set(bench.git('rev-list', '--objects', '--no-object-names', '--all').splitlines())


def verify(ids):
    # The fixture has a single full pack after gc/repack. Check the installed
    # index and an independent strict read without any source objects.
    (pack,) = Path('.git/objects/pack').glob('*.pack')
    fmt = bench.git('rev-parse', '--show-object-format').strip().decode()
    listing = bench.git('verify-pack', '-v', pack.with_suffix('.idx'))
    rows = [line.split() for line in listing.splitlines() if re.match(rb'[0-9a-f]{40}(?:[0-9a-f]{24})? ', line)]
    depth = max(int(row[5]) if len(row) == 7 else 0 for row in rows)
    if depth > 50 or len(rows) != len(ids) or {row[0] for row in rows} != ids:
        raise ValueError('wrong object set or depth')
    # Stream the kernel pack instead of reading it into the Python heap.
    with TemporaryDirectory() as bare, pack.open('rb') as source:
        bench.git('init', '--bare', '-q', '--object-format=' + fmt, bare)
        subprocess.run([bench.A, '-C', bare, 'index-pack', '--strict', '--stdin'],
                       stdin=source, stdout=subprocess.DEVNULL, check=True)
        bench.git('-C', bare, 'update-ref', 'refs/heads/main', bench.git('rev-parse', 'HEAD').strip())
        bench.git('-C', bare, 'fsck', '--full', '--strict', '--no-dangling')
    return dict(objects=len(rows), depth=depth, pack_bytes=pack.stat().st_size)


def verify_graph(expected, changed_paths):
    # Git's verifier also succeeds when neither a graph nor a chain exists.
    # This complete fixture requests one non-split graph, not an append.
    graph = Path('.git/objects/info/commit-graph')
    if not graph.is_file():
        raise ValueError('missing commit-graph')
    bench.git('commit-graph', 'verify')
    if graph_ids(graph, len(expected[0]) // 2) != expected:
        raise ValueError('commit-graph does not cover the reachable commits')
    if changed_paths:
        with graph.open('rb') as stream:
            count = stream.read(8)[6]
            chunks = {stream.read(12)[:4] for _ in range(count)}
        if not {b'BIDX', b'BDAT'} <= chunks:
            raise ValueError('commit-graph lacks requested changed-path filters')


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--upstream', type=Path, required=True)
    parser.add_argument('--fori', type=Path, required=True)
    parser.add_argument('--size', choices=('small', 'go', 'linux'), required=True)
    parser.add_argument('--pairs', type=int, default=20)
    parser.add_argument('--rss-limit', type=int, required=True)
    args = parser.parse_args()
    out = Path('samples.json').resolve()
    bench.A = args.upstream.resolve()
    tools = (bench.A, args.fori.resolve())
    results = []
    with TemporaryDirectory() as temp:
        root = Path(temp).resolve()
        args.exe = bench.launcher(root)
        bench.environment(root)
        reset = snapshot(root, args.size)
        commits = sorted(bench.git('-c', 'core.commitGraph=false', 'rev-list', '--all').splitlines())
        empty = root / 'input'
        empty.touch()
        for cmd in [('gc', '--no-detach', '-q'), ('repack', '-adqn'),
                    ('commit-graph', 'write', '--reachable', '--changed-paths')]:
            row = dict(name=f'{args.size}/{cmd[0]}', host=bench.machine(), group='Upkeep',
                       starts=1, reference=bench.reference('plain'), cold=False, state='ok', rss_limit=args.rss_limit)
            commands = [[tool, *cmd] for tool in tools]
            bench.run(row, commands, empty, (reset, reset), args)
            # An interrupted verification must not leave an apparently valid row.
            results.append(dict(row, state='unverified') if row['state'] == 'ok' else row)
            out.write_text(json.dumps(results))
            if row['state'] != 'ok':
                print(row, flush=True)
                continue
            sizes = []
            ids = None
            for command in commands:
                reset()
                if cmd[0] in ('gc', 'repack') and ids is None:
                    ids = expected_ids()
                subprocess.run(command, check=True)
                bench.git('fsck', '--full')
                if cmd[0] != 'repack':
                    verify_graph(commits, cmd[0] == 'commit-graph')
                if ids is not None:
                    sizes.append(verify(ids)['pack_bytes'])
                else:
                    sizes.append(sum(p.stat().st_size for p in Path('.git/objects/pack').glob('*.pack')))
            row['pack_bytes'] = sizes
            peaks = [max(pair[side]['rss_bytes'] for pair in row['pairs']) for side in ('a', 'b')]
            row['peak_bytes'] = peaks
            row['size_ok'] = sizes[1] * 100 <= sizes[0] * 101
            row['memory_ok'] = peaks[1] <= min(2 * peaks[0], args.rss_limit)
            results[-1] = row
            print(row['name'], 'ratio', row['ratio'], 'pack bytes', sizes, 'peak bytes', peaks, flush=True)
            out.write_text(json.dumps(results))
        os.chdir(out.parent)
    if not all(r['state'] == 'ok' and r['size_ok'] and r['memory_ok'] for r in results):
        raise SystemExit('invalid run, pack too large, or peak memory over budget')


if __name__ == '__main__':
    main()
