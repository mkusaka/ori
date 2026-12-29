"""Separate process startup (approximated by --version) from recording work."""

import argparse
import json
import os
from pathlib import Path
from statistics import median
import subprocess
import tempfile

import bench
import count
import file_trace


def executable(path, body):
    path.write_text('#!/bin/sh\nset -eu\n' + body + '\n')
    path.chmod(0o755)


def fixture(root, label):
    repo = bench.fixture('small', root)
    if label == '100k':
        # 1,200 already tracked. Spread the rest across sibling directories.
        for i in range(100):
            bench.files(Path(f'lib-{i}'), 988, f'{i}:')
        bench.git('add', '.')
        bench.git('commit', '-qm', 'large')
        bench.git('repack', '-ad')
        if bench.git('ls-files', '-z').count(b'\0') != 100000:
            raise ValueError('expected 100000 paths')
        label = 'commit-a'
    if label == 'hooks':
        (repo/'.git/hooks').mkdir(exist_ok=True)
        for hook in ('pre-commit', 'prepare-commit-msg', 'commit-msg', 'post-commit'):
            executable(repo/'.git/hooks'/hook, f'echo "{hook} $*" >> ../events')
    if label == 'editor':
        (root/'template').write_text('draft\n')
        executable(root/'edit', 'grep -q draft "$1"\necho recorded > "$1"\necho edited >> ../events')
        bench.git('config', 'core.editor', '../edit')
        bench.git('config', 'commit.template', '../template')
    name = 'commit' if label in ('hooks', 'editor') else label
    cmd, change = next((cmd, change) for _, op, cmd, change, _ in bench.OPS if op == name)
    bench.prepare(change, root, bench.tracked_paths())
    return ['commit'] if label == 'editor' else cmd.split()


def calls(binary, argv, root):
    report = root/'counts'
    subprocess.run(['strace', '-f', '-c', '-o', report, binary, *argv],
                   stdout=subprocess.DEVNULL, check=True)
    counts = {}
    for line in report.read_text().splitlines():
        fields = line.split()
        if len(fields) >= 5 and fields[3].isdigit() and fields[-1] != 'total':
            counts[fields[-1]] = int(fields[3])
    if not counts:
        raise ValueError('missing syscall counts')
    return counts


def profile(args, folder, exe, label):
    root = folder/label
    root.mkdir()
    cmd = fixture(root, label)
    reset = bench.snapshot(root, 'saved')
    events = root/'events'
    samples = [[], []]
    for pair in range(args.pairs + 1):
        receipts = []
        for i in (pair % 2, 1 - pair % 2):
            reset()
            events.unlink(missing_ok=True)
            binary = (args.a, args.b)[i]
            if not pair:
                output = subprocess.check_output([binary, *cmd])
            else:
                def measure(argv):
                    return bench.measure(exe, [binary, *argv], Path(os.devnull), 1, False, faults=True)

                start = measure(['--version'])
                work = measure(cmd)
                samples[i].append((start, work))
            if not pair:
                seen = events.read_bytes() if events.exists() else b''
                if len(seen.splitlines()) != {'hooks': 4, 'editor': 1}.get(label, 0):
                    raise ValueError((label, seen))
                receipts.append((bench.git('rev-parse', 'HEAD'), bench.git('ls-files', '-s'), seen,
                                 output if cmd[0] == 'status' else None))
        if not pair and receipts[0] != receipts[1]:
            raise ValueError(f'{label}: different HEAD, index, output or child calls')
    traces = {}
    if not args.smoke:
        for tool, binary, rows in zip(('git', 'fori'), (args.a, args.b), samples):
            start = median(s['wall_ns'] for s, _ in rows)
            total = median(w['wall_ns'] for _, w in rows)
            net = median(w['wall_ns'] - s['wall_ns'] for s, w in rows)
            cpu = median(w['cpu_s'] - s['cpu_s'] for s, w in rows)
            reset()
            events.unlink(missing_ok=True)
            floor = calls(binary, ['--version'], root)
            full = calls(binary, cmd, root)
            traces[tool] = dict(version=floor, command=full)
            extra = sum(full.values()) - sum(floor.values())
            print(f'|{label}|{tool}|{total/1e6:.3f}|{start/1e6:.3f}|{net/1e6:.3f}|{cpu*1000:.3f}|{extra}|')
    else:
        print(label, 'equal')
    return dict(samples=samples, syscalls=traces)


def trees(args, root):
    results = {}
    trace = root/'calls'
    for size in ('go', 'linux'):
        repo = bench.fixture(size, root, root/'cache')
        for _, label, _, _, command, save in bench.workloads(repo, root, ['status-clean', 'commit']):
            count.stabilize_indexes(label)
            reset = save('saved')
            key = f'{size}/{label}'
            results[key] = {}
            receipts = []
            for side, binary in [('git', args.a), ('fori', args.b)]:
                reset()
                prefix = [] if args.smoke else ['strace', '-f', '-yy', '-ttt', '-s', '0', '-o', trace]
                output = subprocess.check_output([*prefix, *command(binary)])
                receipts.append((bench.git('rev-parse', 'HEAD'), bench.git('ls-files', '-s'),
                                 output if label == 'status-clean' else None))
                if not args.smoke:
                    with trace.open(errors='replace') as lines:
                        row = count.trace(lines)
                    with trace.open(errors='replace') as lines:
                        files = file_trace.files(lines, repo)
                    if not row['syscalls'] or '.git/index' not in files:
                        raise ValueError(f'{key}: incomplete trace')
                    row['files'] = {p: files[p] for p in ('.git/index', '.git/config', '.git/HEAD')}
                    results[key][side] = row
            if receipts[0] != receipts[1]:
                raise ValueError(f'{key}: different HEAD, index or status')
            print(key, 'equal', results[key])
    return results


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--a', type=Path, required=True)
    parser.add_argument('--b', type=Path, required=True)
    parser.add_argument('--pairs', type=int, default=25)
    parser.add_argument('--smoke', action='store_true')
    parser.add_argument('--trees', action='store_true')
    parser.add_argument('--out', type=Path, default=Path('daily.json'))
    args = parser.parse_args()
    if args.trees and args.smoke and not bench.TINY:
        parser.error('set FORI_BENCH=tiny for a tree smoke check')
    if not args.smoke and (args.pairs < 1 or bench.TINY):
        parser.error('use a full fixture and at least one pair, or --smoke')
    bench.A = args.a = args.a.resolve()
    args.b = args.b.resolve()
    args.out = args.out.resolve()
    labels = ['status-clean', 'status-one', 'add-single', 'commit', 'hooks', 'editor', 'commit-a']
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        bench.environment(root)
        os.environ.pop('GIT_EDITOR', None)
        if args.trees:
            results = trees(args, root)
            os.chdir(root.parent)
            if not args.smoke:
                args.out.write_text(json.dumps(results) + '\n')
            return
        if args.smoke:
            exe, args.pairs = None, 0
        else:
            labels.append('100k')
            exe = bench.launcher(root)
            print('|case|tool|wall ms|version ms|paired residual ms|residual CPU ms|extra syscalls|')
            print('|---|---|---:|---:|---:|---:|---:|')
        results = {label: profile(args, root, exe, label) for label in labels}
        if not args.smoke:
            args.out.write_text(json.dumps(results) + '\n')
        os.chdir(root.parent)


if __name__ == '__main__':
    main()
