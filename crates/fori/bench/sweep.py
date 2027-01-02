#!/usr/bin/env python3
"""Time everyday commands against the checkout's history in a disposable clone."""

import argparse
import json
import os
from pathlib import Path
import re
import resource
import shlex
import shutil
from statistics import median
import subprocess as sp
import tempfile
import time

import bench

# @pack@ is the fixture's pack index; @dest@ is empty before each invocation.
ROWS = '''
rev-list HEAD
rev-list --count HEAD
rev-list --objects HEAD
rev-list --objects --all --count
rev-list --boundary HEAD~50..HEAD
rev-list --topo-order HEAD
rev-list --first-parent HEAD
rev-list -100 HEAD -- crates/fori/commands
log --oneline
log --stat -100
log -p -100
log --graph --oneline -500
log --name-status -200
log --follow -20 -- crates/fori/DESIGN.md
log -S HashKind --oneline -100
log -G HashKind --oneline -50
log --all --oneline --decorate
log --format=%an%ae%ad -1000
shortlog -sn HEAD
whatchanged --i-still-use-this -50
show HEAD~20
show --stat HEAD~20
diff HEAD~50
diff --stat HEAD~200
diff HEAD~100 --name-only
diff -M HEAD~200 --summary
diff --word-diff HEAD~10
diff-tree -r HEAD~100 HEAD
diff --patience HEAD~50
diff --histogram HEAD~50
blame crates/fori/commands/src/switch.rs
blame -M crates/fori/commands/src/log.rs
annotate crates/fori/DESIGN.md
grep -n HashKind
grep -c fn HEAD
grep -E "fn [a-z]+_test"
grep -l unsafe HEAD~100
ls-files
ls-files -s
ls-files -o --exclude-standard
ls-files -m
ls-tree -r HEAD
ls-tree -r -l HEAD
cat-file --batch-all-objects --batch-check
cat-file --batch-all-objects --batch
cat-file -p HEAD:crates
status
status --short --branch
status --ignored
describe --always
describe --tags --always
name-rev HEAD~30
for-each-ref
for-each-ref --contains HEAD~20
branch -a --contains HEAD~20
branch --merged
branch -vv
tag -l
merge-base HEAD~100 HEAD~50
merge-tree --write-tree HEAD~5 HEAD
range-diff HEAD~20..HEAD~10 HEAD~19..HEAD~9
cherry HEAD~10 HEAD
show-branch HEAD HEAD~5
fsck
fsck --connectivity-only
fsck --no-dangling --full
count-objects -v
verify-pack -v @pack@
prune -n
gc --auto
archive HEAD
archive --format=tgz HEAD
format-patch --stdout -30
bundle create - HEAD
fast-export HEAD~100..HEAD
pack-objects --all --stdout -q
index-pack --stdin
commit-graph verify
multi-pack-index write
check-ignore -v target
check-attr -a Cargo.toml
config -l
var -l
ls-remote .
last-modified
reflog
stash list
worktree list
submodule status
rev-parse HEAD~100^{tree}
sparse-checkout list
hash-object Cargo.toml
diff-files
diff-index HEAD
update-index --refresh
write-tree
commit-graph write --reachable
repack -d
repack -adq
pack-refs --all
clean -n
read-tree HEAD
checkout-index -a -f
clone -q --bare . @dest@
clone -q . @dest@
fetch -q . HEAD
'''.strip().splitlines()


GRAPHS = ('without', 'with')
TRACE_ROWS = {
    'log --name-status -200', 'whatchanged --i-still-use-this -50', 'diff-tree -r HEAD~100 HEAD',
    'repack -d', 'prune -n', 'fsck --connectivity-only', 'rev-list --objects HEAD',
    'cat-file --batch-all-objects --batch-check', 'read-tree HEAD',
}


def row_name(graph, row):
    return f'{graph} commit-graph: {row}'


def measure(args, selected, root):
    repo = bench.clone_checkout(args.git, args.source, root, no_local=True)
    os.chdir(repo)
    if args.baseline:
        bench.git('config', 'core.ignorecase', 'false')
        bench.git('config', 'gc.autoDetach', 'false')
    if any(Path('.git/objects/info').glob('commit-graph*')):
        raise ValueError('unexpected commit-graph in fresh clone')
    for graph in GRAPHS if args.graph == 'both' else (args.graph,):
        if graph == 'with':
            bench.git('commit-graph', 'write', '--reachable')
        bench.git('update-index', '--refresh')
        yield from measure_rows(args, selected, root, repo, graph)


def instruction_total(stderr):
    # Include exec'd children (e.g. pack-objects), not just the top-level process.
    counts = re.findall(rb'(?m)^==\d+== I\s+refs:\s+([\d,]+)\s*$', stderr)
    if not counts:
        raise RuntimeError(f'Cachegrind did not report instruction counts: {stderr[-1500:]!r}')
    return sum(int(count.replace(b',', b'')) for count in counts)


def measure_rows(args, selected, root, repo, graph):
    pack, = sorted(Path('.git/objects/pack').glob('*.idx'))
    restore = bench.snapshot(root, 'base')
    clients = {'git': args.git, 'fori': args.fori}
    if args.baseline:
        clients = {'git': args.git, 'before': args.baseline, 'fori': args.fori}
    dest = root / 'dest'

    def words_for(row):
        return shlex.split(row.replace('@pack@', shlex.quote(str(pack))).replace('@dest@', shlex.quote(str(dest))))

    def prepare(row):
        restore()
        if dest.exists():
            shutil.rmtree(dest)
        if row == 'gc --auto':
            bench.git('config', '--unset', 'gc.auto')
        if row == 'index-pack --stdin':
            bench.git('init', '-q', dest)
            return dest, pack.with_suffix('.pack').resolve()
        return repo, Path(os.devnull)

    for row in selected:
        words = words_for(row)
        samples = {arm: [] for arm in clients}
        statuses = {arm: set() for arm in clients}
        for i in range(args.rounds + 1):
            arms = list(clients)
            start_arm = i % len(arms)
            for arm in arms[start_arm:] + arms[:start_arm]:
                cwd, data = prepare(row)
                with data.open('rb') as stream:
                    before = resource.getrusage(resource.RUSAGE_CHILDREN)
                    start = time.perf_counter_ns()
                    proc = sp.run([clients[arm], *words], cwd=cwd, stdin=stream, stdout=sp.DEVNULL,
                                  stderr=sp.PIPE, timeout=120)
                    sample = bench.child_milliseconds(start, before)
                if proc.returncode < 0:
                    raise sp.CalledProcessError(proc.returncode, proc.args, stderr=proc.stderr)
                if i:
                    samples[arm].append(sample)
                    statuses[arm].add(proc.returncode)
        label = row_name(graph, row)
        medians = {arm: tuple(map(median, zip(*times))) for arm, times in samples.items()}
        result = dict(medians, exits=list(map(sorted, statuses.values())))
        if args.baseline:
            counts = {}
            for arm, binary in clients.items():
                cwd, data = prepare(row)
                command = ['valgrind', '--tool=cachegrind', '--trace-children=yes',
                           '--cachegrind-out-file=/dev/null', binary, *words]
                with data.open('rb') as stream:
                    probe = sp.run(command, cwd=cwd, stdin=stream, stdout=sp.DEVNULL, stderr=sp.PIPE, timeout=900)
                if statuses[arm] != {probe.returncode}:
                    raise RuntimeError(f'{label} ({arm}): exit {probe.returncode} under Cachegrind, '
                                       f'expected {sorted(statuses[arm])}: {probe.stderr[-1500:]!r}')
                counts[arm] = instruction_total(probe.stderr)
            result.update(instructions=counts, samples=samples)
            print('  '.join(f'{arm}: {t[1]:.3f}/{t[2]:.3f} ms, {counts[arm]:,} Ir'
                            for arm, t in medians.items()) + f'  {label}', flush=True)
        else:
            a, b = medians.values()
            print(f'{a[0]/b[0]:6.2f}x  ' + '  '.join(f'{v:9.3f}' for v in (*a, *b)) +
                  f'  {sorted(statuses["git"])}/{sorted(statuses["fori"])}  {label}', flush=True)
        yield label, result
    if args.trace_dir:
        # Trace separate invocations on the same fixture, never a timed arm.
        for row in selected:
            if not args.baseline and row not in TRACE_ROWS:
                continue
            for client, binary in clients.items():
                cwd, data = prepare(row)
                name = f'{graph}-{ROWS.index(row):03}-{client}'
                trace = args.trace_dir / f'{name}.jsonl'
                env = dict(os.environ, GIT_TRACE2_EVENT=str(trace), FORI_TRACE_PACK_RANGES='1')
                command = [binary, *words_for(row)]
                if args.baseline:
                    if client == 'git':
                        env['GIT_TRACE_PACK_ACCESS'] = str(trace.with_suffix('.pack-access'))
                    if bench.LINUX and shutil.which('strace'):
                        command = ['strace', '-f', '-tt', '-T', '-yy', '-s', '0', '-o', trace.with_suffix('.strace'),
                                   *command]
                with (args.trace_dir / f'{name}.txt').open('w') as meta, data.open('rb') as stream:
                    print(row, file=meta, flush=True)
                    try:
                        result = sp.run(command, cwd=cwd, env=env, stdin=stream,
                                        stdout=sp.DEVNULL, stderr=meta, timeout=120)
                        print(f'exit={result.returncode}', file=meta)
                    except sp.TimeoutExpired:
                        print('timeout', file=meta)
    # Start the next graph mode from the fixture, not the final timed arm.
    restore()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('git', 'fori', 'source'):
        parser.add_argument(name, type=lambda path: Path(path).resolve(strict=True))
    parser.add_argument('--baseline', type=lambda path: Path(path).resolve(strict=True),
                        help='third client; compare CPU and Cachegrind instruction counts (requires Valgrind)')
    parser.add_argument('--rows', type=Path, help='file of exact sweep command lines, one per line')
    parser.add_argument('--rounds', type=int, default=5)
    parser.add_argument('--graph', choices=(*GRAPHS, 'both'), default='both', help='fixture commit-graph mode')
    parser.add_argument('--filter', default='', help='regular expression on command lines')
    parser.add_argument('--shard', type=int, default=0, help='zero-based shard index')
    parser.add_argument('--shards', type=int, default=1)
    parser.add_argument('--json', type=lambda path: Path(path).resolve())
    parser.add_argument('--trace-dir', type=lambda path: Path(path).resolve(), help='trace a separate run of slow rows')
    args = parser.parse_args()
    if args.trace_dir:
        args.trace_dir.mkdir(parents=True, exist_ok=True)
    if args.rounds < 1 or not 0 <= args.shard < args.shards:
        parser.error('expected positive rounds and 0 <= shard < shards')
    requested = ROWS if args.rows is None else args.rows.read_text().splitlines()
    requested = [row for row in requested if row]
    if unknown := set(requested).difference(ROWS):
        parser.error(f'unknown sweep rows: {sorted(unknown)}')
    selected = [row for row in requested[args.shard::args.shards] if re.search(args.filter, row)]
    if not selected:
        parser.error('no rows selected')
    if args.baseline:
        if not shutil.which('valgrind'):
            parser.error('--baseline requires Valgrind with Cachegrind')
        print('Median user/system CPU; separate Cachegrind Ir including child processes', flush=True)
    else:
        print('Git/fori wall ratio; Git wall/user/system and fori wall/user/system in ms; exit codes', flush=True)
    original = Path.cwd()
    with tempfile.TemporaryDirectory(prefix='fori-sweep-') as scratch:
        try:
            rows = dict(measure(args, selected, Path(scratch).resolve()))
        finally:
            os.chdir(original)
    if args.json:
        args.json.write_text(json.dumps(rows) + '\n')


if __name__ == '__main__':
    main()
