"""Compare first output, total elapsed time and peak RSS of a packed linear history."""
import argparse
import json
import os
from pathlib import Path
import statistics
import subprocess
import sys
import tempfile
import time


def measure(program, args, repo, env):
    start = time.monotonic_ns()
    with subprocess.Popen([program, 'log', '--graph', '--oneline', *args], cwd=repo,
                          env=env, stdout=subprocess.PIPE) as proc:
        first = proc.stdout.readline()
        line = time.monotonic_ns()
        data = first + proc.stdout.read()
        _, status, usage = os.wait4(proc.pid, 0)
        end = time.monotonic_ns()
        proc.returncode = os.waitstatus_to_exitcode(status)
        if proc.returncode or not first:
            raise RuntimeError(f'{program} failed or returned no commits: {proc.returncode}')
    # Linux wait4 can include the Python parent's pre-exec RSS. A small
    # launcher gives a separate memory sample without skewing either clock.
    if sys.platform == 'linux':
        sample = subprocess.run(['/usr/bin/time', '-f', '%M', program, 'log', '--graph', '--oneline', *args],
                                cwd=repo, env=env, capture_output=True, check=True)
        if sample.stdout != data:
            raise RuntimeError('RSS sample produced different history')
        rss = int(sample.stderr.strip())
    else:
        rss = usage.ru_maxrss / (1024 if sys.platform == 'darwin' else 1)
    return data, dict(first_ms=(line-start)/1e6, total_ms=(end-start)/1e6, rss_kib=rss)


def compare(cfg, repo):
    env = dict(os.environ, HOME=str(repo), GIT_CONFIG_NOSYSTEM='1', GIT_CONFIG_GLOBAL=os.devnull,
               GIT_CONFIG_COUNT='0', LC_ALL='C')
    def git(*args, data=None):
        subprocess.run([cfg.a, *args], cwd=repo, env=env, input=data, check=True)
    git('init', '-q', '-b', 'main', '--object-format=sha1')
    stream = b''.join(b'commit refs/heads/main\ncommitter A <a@b> %d +0000\ndata 7\nsubject\n'
                      % (1700000000+i) for i in range(20000))
    git('fast-import', '--quiet', data=stream)
    results = {}
    for graph in (False, True):
        if graph:
            git('commit-graph', 'write', '--reachable')
        for flags in (['-20'], []):
            key = f'graph={graph} limit={20 if flags else 20000}'
            reference, _ = measure(cfg.a, flags, repo, env)
            if reference.count(b'\n') != (20 if flags else 20000):
                raise RuntimeError(f'{key}: incorrect upstream line count')
            rows = []
            # Discard a warm pair; alternate order to share the page cache equally.
            for i in range(cfg.rounds+1):
                pair = {}
                order = [('git', cfg.a), ('fori', cfg.b)]
                for label, program in (order if i % 2 else reversed(order)):
                    data, metrics = measure(program, flags, repo, env)
                    if data != reference:
                        raise RuntimeError(f'{key}: {label} output differs from upstream')
                    pair[label] = metrics
                if i:
                    rows.append(pair)
            results[key] = rows
            print(f'### {key}: {len(rows)} exact pairs')
            for field in ('first_ms', 'total_ms', 'rss_kib'):
                a, b = [statistics.median(row[label][field] for row in rows) for label in ('git', 'fori')]
                print(f'- {field}: Git {a:.3f}, fori {b:.3f}, ratio {a/b:.3f}')
    return results


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--a', required=True, type=Path)
    parser.add_argument('--b', required=True, type=Path)
    parser.add_argument('--rounds', type=int, default=20)
    parser.add_argument('--out', required=True, type=Path)
    cfg = parser.parse_args()
    cfg.a, cfg.b = cfg.a.resolve(), cfg.b.resolve()
    if cfg.rounds < 1:
        parser.error('positive rounds required')
    with tempfile.TemporaryDirectory() as repo:
        result = compare(cfg, Path(repo))
    cfg.out.write_text(json.dumps(result) + '\n')


if __name__ == '__main__':
    main()
