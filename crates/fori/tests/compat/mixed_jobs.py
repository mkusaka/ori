"""Build the mixed Actions matrices and run independent, disjoint seed ranges."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import subprocess
import sys
import time


KINDS = ('sha1-reftable', 'sha256-reftable', 'sha256-files', 'sha1-files')
SYSTEMS = ('ubuntu-24.04-arm', 'macos-26', 'ubuntu-24.04')
LANES = 4
BATCH = 60


def select(value, allowed):
    names = set(value.split())
    unknown = names.difference(allowed)
    if unknown:
        raise ValueError(f'unknown choices: {sorted(unknown)}; expected {allowed}')
    return [name for name in allowed if not names or name in names]


def plan(event, part, kinds, systems, seeds, ref=''):
    parts = ('races', 'kills', 'series')
    if event == 'push' and ref.startswith('fori-ci/mixed-io-'):
        from writers import IO_WRITERS
        # Keep baselines on their replay host. Each shard runs all four kinds.
        return {'io': {'include': [dict(os=os_name, shard=i, writers=' '.join(IO_WRITERS[i::6]))
                                  for os_name in SYSTEMS[:2] for i in range(6)]}}
    if (event == 'push' and ref.startswith('fori-ci/mixed-effects-')) or (event != 'push' and part == 'effects'):
        from writers import WRITERS
        # Keep every baseline and all its site replays on the same runner.
        return {'effects': {'include': [dict(shard=i, writers=' '.join(WRITERS[i::8])) for i in range(8)]}}
    if event == 'push':
        kinds, seeds = '', 170
        if ref.startswith('fori-ci/mixed-series-'):
            parts, systems = ('series',), SYSTEMS[0]
        else:
            parts, systems = ('races', 'kills'), ' '.join(SYSTEMS[:2])
    elif part not in (*parts, 'all') or seeds < 1:
        raise ValueError('expected a mixed part and a positive series count')
    elif part != 'all':
        parts = (part,)
    kinds = select(kinds, KINDS)
    systems = select(systems, SYSTEMS)
    pairs = [dict(kind=k, os=s) for k in kinds for s in systems]
    matrices = {}
    for name in parts:
        rows = pairs
        if name == 'series':
            if len(pairs) * ((seeds+BATCH-1)//BATCH) > 256:
                raise ValueError('series exceeds the Actions matrix limit; select fewer kinds or systems')
            rows = [dict(pair, seed=start, count=min(BATCH, seeds-start))
                    for pair in pairs for start in range(0, seeds, BATCH)]
        matrices[name] = {'include': rows}
    return matrices


def series(command, seed, count):
    # Each lane owns its logs. The replay filenames already include kind and
    # seed, so no two lanes publish the same witness or history.
    def lane(i):
        start = seed + i*count//LANES
        stop = seed + (i+1)*count//LANES
        if start == stop:
            return 0
        args = [*command, '--seed', str(start), '--count', str(stop-start), '--steps', '100']
        # Emit the entire range in one write; lanes start concurrently.
        sys.stdout.write(f'series {start} through {stop-1}\n')
        sys.stdout.flush()
        began = time.monotonic()
        path = Path(f'series-{start}.log')
        with path.open('wb') as log:
            code = subprocess.run(args, stdout=log, stderr=subprocess.STDOUT).returncode
        elapsed = time.monotonic() - began
        sys.stdout.write(f'{path}: seeds {start} through {stop-1}, exit {code}, {elapsed:.1f}s\n')
        sys.stdout.flush()
        return code

    with ThreadPoolExecutor(max_workers=LANES) as pool:
        codes = list(pool.map(lane, range(LANES)))
    # Do not short-circuit the other lanes or discard their diagnostics.
    for i in range(LANES):
        start = seed + i*count//LANES
        if start < seed + (i+1)*count//LANES:
            print(Path(f'series-{start}.log').read_text(errors='replace'), end='', flush=True)
    print('lane exits', codes)
    return int(any(codes))


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--seed', type=int)
    parser.add_argument('--count', type=int)
    parser.add_argument('--kind', choices=KINDS)
    args = parser.parse_args()
    if args.seed is not None:
        if not args.kind or not args.count or not 1 <= args.count <= BATCH:
            parser.error('expected --kind and --count between 1 and 60')
        command = [sys.executable, '-u', str(Path(__file__).with_name('sequences.py')),
                   '--upstream', os.environ['FORI_GIT'], '--fori', os.environ['FORI'], '--kind', args.kind]
        return series(command, args.seed, args.count)
    matrices = plan(os.environ['GITHUB_EVENT_NAME'], os.environ.get('PART', 'all'),
                    os.environ.get('KINDS', ''), os.environ.get('SYSTEMS', ''), int(os.environ.get('SEEDS') or 170),
                    os.environ.get('GITHUB_REF_NAME', ''))
    with open(os.environ['GITHUB_OUTPUT'], 'a') as output:
        for name, matrix in matrices.items():
            print(name, len(matrix['include']), 'jobs')
            print(name+'='+json.dumps(matrix, separators=(',', ':')), file=output)
    return 0


if __name__ == '__main__':
    sys.exit(main())
