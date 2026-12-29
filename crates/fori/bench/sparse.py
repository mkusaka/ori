"""Paired sparse-index client timings; run on a quiet hosted runner."""
import argparse
import json
import os
from pathlib import Path
import statistics
import subprocess
import tempfile
import time


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--a', type=Path, required=True)
    parser.add_argument('--b', type=Path, required=True)
    parser.add_argument('--out', type=Path, required=True)
    parser.add_argument('--rounds', type=int, default=15)
    args = parser.parse_args()
    git, fori = args.a.resolve(), args.b.resolve()
    args.out.mkdir(parents=True, exist_ok=True)
    if args.rounds < 0:
        parser.error('rounds must not be negative')
    clock = time.perf_counter_ns if args.rounds else lambda: 0
    with tempfile.TemporaryDirectory() as home:
        env = {k: v for k, v in os.environ.items() if not k.startswith('GIT_')}
        env.update(HOME=home, LC_ALL='C', GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM='1',
                   GIT_AUTHOR_NAME='Test', GIT_COMMITTER_NAME='Test', GIT_AUTHOR_EMAIL='test@example.org',
                   GIT_COMMITTER_EMAIL='test@example.org', GIT_AUTHOR_DATE='1700000000 +0000',
                   GIT_COMMITTER_DATE='1700000000 +0000')

        def run(repo, exe, *argv, data=b'', trace=None):
            child = dict(env, GIT_TRACE2_EVENT=str(trace), GIT_TRACE2_EVENT_NESTING='20') if trace else env
            start = clock()
            proc = subprocess.run([exe, *argv], cwd=repo, env=child, input=data, capture_output=True)
            elapsed = clock() - start
            if proc.returncode:
                raise RuntimeError((exe.name, argv, proc.returncode, proc.stderr))
            return elapsed, proc.stdout, proc.stderr

        def setup(repo, *argv, **kwargs):
            return run(repo, git, *argv, **kwargs)[1]

        # Share subtrees by object ID, not by copying worktrees. Populate only
        # the selected directory; copying a populated index loses stat matches.
        repos = [Path(home) / name for name in ('upstream', 'candidate')]
        for repo in repos:
            repo.mkdir()
            setup(repo, 'init', '-qb', 'main')
            setup(repo, 'config', 'gc.auto', '0')
            blob = setup(repo, 'hash-object', '-w', '--stdin', data=b'initial\n').strip()
            tree = setup(repo, 'mktree', data=b''.join(
                b'100644 blob %s\tf%04d\n' % (blob, i) for i in range(1000))).strip()
            root = setup(repo, 'mktree', data=b''.join(
                b'040000 tree %s\td%03d\n' % (tree, i) for i in range(100))).strip()
            commit = setup(repo, 'commit-tree', root, '-m', 'base').strip()
            setup(repo, 'update-ref', 'HEAD', commit)
            setup(repo, 'sparse-checkout', 'set', '--cone', '--sparse-index', 'd000')
            setup(repo, 'reset', '--hard', '-q')
            setup(repo, 'status', '--porcelain')

        samples = {name: [[], []] for name in ('status', 'add', 'commit')}
        for number in range(args.rounds + 1):
            for repo in repos:
                (repo / 'd000/f0000').write_text(f'revision {number}\n')
            for op, argv in [('status', ['--porcelain']), ('add', ['d000/f0000']),
                             ('commit', ['-qm', f'change {number}'])]:
                results = []
                for i in ((0, 1) if number % 2 == 0 else (1, 0)):
                    # Trace only the untimed candidate warm-up. A re-collapsed
                    # index on disk alone cannot prove an add stayed sparse.
                    trace = Path(home) / f'{op}.trace' if not number and i == 1 else None
                    duration, stdout, stderr = run(repos[i], (git, fori)[i], op, *argv, trace=trace)
                    if trace:
                        events = [json.loads(line) for line in trace.read_text().splitlines()]
                        if not events or any(e.get('label') in ('ensure_full_index', 'convert_to_sparse') for e in events):
                            raise RuntimeError(f'{op}: missing trace or sparse index conversion')
                    with (repos[i] / '.git/index').open('rb') as index:
                        header = index.read(12)
                    if header[:4] != b'DIRC' or int.from_bytes(header[8:], 'big') != 1099:
                        raise RuntimeError(f'{op}: lost sparse index')
                    if number:
                        samples[op][i].append(duration)
                    results.append((stdout, stderr))
                if results[0] != results[1]:
                    raise RuntimeError((op, results))
            tips = []
            for repo in repos:
                physical = setup(repo, 'ls-files', '--sparse', '-t').splitlines()
                if len(physical) != 1099 or sum(p.startswith(b'S ') for p in physical) != 99:
                    raise RuntimeError('lost sparse index')
                tips.append(setup(repo, 'rev-parse', 'HEAD'))
            if tips[0] != tips[1]:
                raise RuntimeError('commit mismatch')
        for repo in repos:
            setup(repo, 'fsck', '--strict')
        if not args.rounds:
            print('100000 tracked, 1099 physical, 99 sparse directories; matching commits and strict fsck')
            return
        report = []
        for op, pair in samples.items():
            a, b = (statistics.median(values) / 1e6 for values in pair)
            report.append(dict(command=op, git_ms=a, fori_ms=b, ratio=a/b, raw_ns=pair))
            print(f'{op}: git {a:.3f} ms, fori {b:.3f} ms, git/fori {a/b:.3f}')
        (args.out / 'sparse.json').write_text(json.dumps(report, indent=2) + '\n')


if __name__ == '__main__':
    main()
