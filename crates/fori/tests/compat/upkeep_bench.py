"""Paired upkeep measurements on complete repositories with Go/Linux trees."""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / 'bench'))
import bench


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


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--upstream', type=Path, required=True)
    parser.add_argument('--fori', type=Path, required=True)
    parser.add_argument('--size', choices=('go', 'linux'), required=True)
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
        empty = root / 'input'
        empty.touch()
        for cmd in [('gc', '--no-detach', '-q'), ('repack', '-adqn'),
                    ('commit-graph', 'write', '--reachable', '--changed-paths')]:
            row = dict(name=f'{args.size}/{cmd[0]}', host=bench.machine(), group='Upkeep',
                       starts=1, reference='files', cold=False, state='ok', rss_limit=args.rss_limit)
            commands = [[tool, *cmd] for tool in tools]
            bench.run(row, commands, empty, (reset, reset), args)
            results.append(row)
            out.write_text(json.dumps(results))
            if row['state'] != 'ok':
                print(row, flush=True)
                continue
            sizes = []
            for command in commands:
                reset()
                subprocess.run(command, check=True)
                bench.git('fsck', '--full')
                if cmd[0] != 'repack':
                    bench.git('commit-graph', 'verify')
                sizes.append(sum(p.stat().st_size for p in Path('.git/objects/pack').glob('*.pack')))
            row['pack_bytes'] = sizes
            peaks = [max(pair[side]['rss_bytes'] for pair in row['pairs']) for side in ('a', 'b')]
            row['peak_bytes'] = peaks
            row['size_ok'] = sizes[1] * 100 <= sizes[0] * 101
            row['memory_ok'] = peaks[1] <= min(2 * peaks[0], args.rss_limit)
            print(row['name'], 'ratio', row['ratio'], 'pack bytes', sizes, 'peak bytes', peaks, flush=True)
            out.write_text(json.dumps(results))
        os.chdir(out.parent)
    if not all(r['state'] == 'ok' and r['size_ok'] and r['memory_ok'] for r in results):
        raise SystemExit('invalid run, pack too large, or peak memory over budget')


if __name__ == '__main__':
    main()
