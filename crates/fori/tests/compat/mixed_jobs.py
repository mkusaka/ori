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


# Relative replay cost, rounded from mixed-io-1 baseline-to-baseline
# intervals. New cases use estimated site counts until timed on the runner.
IO_COST = {
    'clone-claimed': 420, 'module-add': 140, 'am-apply': 120, 'rebase-ff': 110,
    'pull': 100, 'gc-full': 90, 'clone-local': 80, 'bisect-start': 65,
    'fetch': 60, 'merge-pending': 55, 'module-fetch': 55, 'stash-save': 50,
    'linked-add': 50, 'send-pack': 45, 'push': 45, 'import-checkpoint': 40,
    'repack-bitmap': 35, 'revert': 30, 'linked-remove': 30, 'stash-pop': 30,
    'repack-all': 25, 'backfill': 25, 'quiltimport': 25, 'cherry-pick': 25,
    'module-rm': 25, 'commit-amend': 20, 'commit-staged': 20, 'reset-hard': 20,
    'checkout-topic': 20, 'init': 20, 'init-db': 20, 'bundle': 20,
    'remote-http': 20, 'remote-https': 20, 'http-fetch': 35,
    # Newly measured baseline intervals in mixed-io-4 and -5, relative to clone-local.
    'pull-auto': 170, 'checkout-merge': 110, 'multi-pick': 100, 'rebase-auto': 95,
    'merge-driver': 70, 'stash-untracked': 60, 'merge-autostash': 60, 'module-rm-embedded': 60,
    'pop-untracked': 55, 'pop-quiet': 50, 'fetch-shallow': 40, 'push-quiet': 40,
    'module-move': 40, 'reset-merge': 30, 'reset-keep': 30, 'repack-cruft': 30, 'module-rm-populated': 30,
}


def io_jobs(linux):
    from writers import IO_WRITERS
    # Keep a writer's baseline and retries together, not all four formats of
    # the most expensive writer. Assign the longest tasks to the lightest job.
    tasks = [(IO_COST.get(name, 10), kind, name) for name in IO_WRITERS for kind in KINDS]
    tasks.sort(key=lambda task: -task[0])
    # With one Linux slot the volume was still unassigned after five writer jobs.
    yield dict(os='ubuntu-24.04', shard='volume', writers='')
    # The first three macOS shards in mixed-io-2 spent 14–17 minutes in trials alone.
    for system, count in ((linux, 6), ('macos-26', 24)):
        loads = [0] * count
        jobs = [{} for _ in loads]
        for cost, kind, name in tasks:
            i = loads.index(min(loads))
            jobs[i].setdefault(kind, []).append(name)
            loads[i] += cost
        assert max(loads) - min(loads) <= 10
        assert sorted((kind, name) for job in jobs for kind, names in job.items() for name in names) == sorted(
            (kind, name) for kind in KINDS for name in IO_WRITERS)
        for i, job in enumerate(jobs):
            groups = '\n'.join(' '.join([kind, *names]) for kind, names in job.items())
            yield dict(os=system, shard=i, writers=groups)


# GF + FG including publication in mixed-sequence-3. Use complete pairs for subsets.
SEQUENCE_COST = {
    'sha1-reftable': {'detach': 50, 'cherry-pick': 88, 'revert': 86, 'rebase': 173, 'apply': 137, 'am': 82},
    'sha256-reftable': {'detach': 46, 'cherry-pick': 94, 'revert': 80, 'rebase': 168, 'apply': 144, 'am': 75},
    'sha256-files': {'detach': 30, 'cherry-pick': 48, 'revert': 45, 'rebase': 84, 'apply': 65, 'am': 58},
    'sha1-files': {'detach': 32, 'cherry-pick': 42, 'revert': 44, 'rebase': 67, 'apply': 77, 'am': 57},
}

# Run the four detach guards in the first wave. Spread the other repeated
# failures (apply and rebase) across the first two slots, keeping two pairs
# with missing continue phases in mixed-sequence-4 on each machine.
SEQUENCE_GROUPS = (
    (('sha1-files', 'detach'), ('sha1-reftable', 'rebase'),
     ('sha1-files', 'revert'), ('sha1-files', 'am')),
    (('sha256-files', 'detach'), ('sha256-reftable', 'rebase'),
     ('sha256-files', 'cherry-pick'), ('sha1-reftable', 'revert')),
    (('sha1-files', 'rebase'), ('sha256-reftable', 'apply'),
     ('sha256-files', 'revert'), ('sha256-files', 'am')),
    (('sha256-reftable', 'detach'), ('sha1-reftable', 'apply'),
     ('sha1-files', 'cherry-pick'), ('sha256-reftable', 'cherry-pick')),
    (('sha256-files', 'apply'), ('sha256-files', 'rebase'),
     ('sha256-reftable', 'revert'), ('sha1-reftable', 'cherry-pick')),
    (('sha1-reftable', 'detach'), ('sha1-files', 'apply'),
     ('sha1-reftable', 'am'), ('sha256-reftable', 'am')),
)


def sequence_jobs(kinds):
    from sequence_interrupt import CASES

    # Four pairs per job. New cases get a slot even without measurements.
    tasks = [(SEQUENCE_COST[kind].get(case, 75), kind, case) for kind in kinds for case in CASES]
    recorded = sorted(pair for group in SEQUENCE_GROUPS for pair in group)
    if sorted((kind, case) for _, kind, case in tasks) == recorded:
        return [dict(shard=i, pairs=[dict(kind=k, case=c) for k, c in group])
                for i, group in enumerate(SEQUENCE_GROUPS)]
    loads = [0] * ((len(tasks) + 3) // 4)
    jobs = [dict(shard=i, pairs=[]) for i in range(len(loads))]
    for cost, kind, case in sorted(tasks, key=lambda task: -task[0]):
        available = (i for i, job in enumerate(jobs) if len(job['pairs']) < 4)
        index = min(available, key=loads.__getitem__)
        jobs[index]['pairs'].append(dict(kind=kind, case=case))
        loads[index] += cost
    return jobs


def effect_jobs():
    from writers import WRITERS

    # Four migration formats took roughly as long as all other writers combined.
    # Keep their original shard number and each baseline with all of its kills.
    others = [name for name in WRITERS if name != 'refs-migrate']
    return [dict(shard=0, writers=' '.join(others)), dict(shard=1, writers='refs-migrate')]


def plan(event, part, kinds, systems, seeds, ref='', *, x64=False):
    linux = 'ubuntu-24.04' if x64 else 'ubuntu-24.04-arm'
    parts = ('races', 'kills', 'series')
    if event == 'push' and ref.startswith('fori-ci/mixed-sequence-mac-'):
        from sequence_results import MAC_CASES
        return {'sequence': {'include': [dict(shard=i, pairs=[dict(kind=kind, case=c) for c in MAC_CASES])
                                         for i, kind in enumerate(KINDS)]}}
    if (event == 'push' and ref.startswith('fori-ci/mixed-sequence-')) or (event != 'push' and part == 'sequence'):
        selected = KINDS if event == 'push' else select(kinds, KINDS)
        return {'sequence': {'include': sequence_jobs(selected)}}
    if event == 'push' and ref.startswith('fori-ci/mixed-io-'):
        return {'io': {'include': list(io_jobs(linux))}}
    if (event == 'push' and ref.startswith('fori-ci/mixed-effects-')) or (event != 'push' and part == 'effects'):
        return {'effects': {'include': effect_jobs()}}
    if event == 'push':
        kinds, seeds = '', 170
        if ref.startswith('fori-ci/mixed-series-'):
            parts, systems = ('series',), linux
        else:
            parts, systems = ('races', 'kills'), f'{linux} macos-26'
    elif part not in (*parts, 'all') or seeds < 1:
        raise ValueError('expected a mixed part and a positive series count')
    elif part != 'all':
        parts = (part,)
    kinds = select(kinds, KINDS)
    systems = select(systems, SYSTEMS)
    pairs = [dict(kind=k, os=s) for k in kinds for s in systems]
    if event == 'push' and x64:
        pairs.append(dict(kind='sha256-reftable', os='ubuntu-24.04-arm'))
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


def writer_shards(matrices):
    # Keep race and interruption results independent, but share each platform's build.
    systems = {'ubuntu-24.04': 'x64', 'ubuntu-24.04-arm': 'arm', 'macos-26': 'macos'}
    result = {}
    for name, matrix in matrices.items():
        if name not in ('races', 'kills'):
            result[name] = matrix
            continue
        for row in matrix['include']:
            group = f"{name}_{systems[row['os']]}"
            result.setdefault(group, {'include': []})['include'].append(row)
    return result


# Mean writer step seconds by original macOS shard in mixed-io-7 and -8.
# The last four have only one usable run; exclude interrupted intervals.
MAC_IO_SECONDS = (198, 207, 194, 179, 252, 248, 209, 200, 220, 234, 194, 192,
                  308, 292, 192, 202, 282, 322, 218, 261, 271, 309, 180, 184)


def mac_io_pairs(rows):
    # Pair whole trial processes, not writer lists: every partition keeps its
    # controls, durability selection, failure status and artifact identity.
    if len(rows) % 2 or sorted(row['shard'] for row in rows) != list(range(len(MAC_IO_SECONDS))):
        raise ValueError('expected every macOS I/O shard exactly once')
    ordered = sorted(rows, key=lambda row: (MAC_IO_SECONDS[row['shard']], row['shard']))
    middle = len(ordered) // 2
    pairs = [dict(first, peer=second) for first, second in zip(reversed(ordered[middle:]), ordered[:middle])]
    return sorted(pairs, key=lambda row: -(MAC_IO_SECONDS[row['shard']] + MAC_IO_SECONDS[row['peer']['shard']]))


# Mixed-io-9 upload gaps project 16 and 15 minutes. Keep both initial
# reftable failure reproductions (0 and 1) independent of the x64 volume.
ARM_AFTER_VOLUME = {2, 4, 5}


def native_shards(matrices):
    if 'series' in matrices:
        groups = {'ubuntu-24.04-arm': 'series_arm', 'ubuntu-24.04': 'series_x64'}
        rows = matrices['series']['include']
    elif 'io' in matrices:
        rows = matrices['io']['include']
        # The loopback volume always needs x64, even when all writer trials use ARM.
        arm = any(row['os'] == 'ubuntu-24.04-arm' for row in rows)
        groups = {'macos-26': 'io_macos', 'ubuntu-24.04-arm': 'io_linux',
                  'ubuntu-24.04': 'io_volume' if arm else 'io_linux'}
    else:
        return matrices
    result = {}
    for row in rows:
        group = groups[row['os']]
        if group == 'io_linux' and row['os'] == 'ubuntu-24.04-arm' and row['shard'] in ARM_AFTER_VOLUME:
            group = 'io_after_volume'
        result.setdefault(group, {'include': []})['include'].append(row)
    if 'io_macos' in result:
        mac = result['io_macos']
        mac['include'] = mac_io_pairs(mac['include'])
    return result


def series_order(seed, count):
    # Long reductions in mixed-series-4. Prioritize them, but let idle workers
    # take the next seed even when a different reduction is slow this time.
    slow = (54, 70, 169, 11, 71, 115, 105, 43, 93)
    return sorted(range(seed, seed + count), key=lambda n: slow.index(n) if n in slow else len(slow))


def series(command, seed, count):
    def trial(n):
        args = [*command, '--seed', str(n), '--count', '1', '--steps', '100']
        path = Path(f'series-{n}.log')
        sys.stdout.write(f'starting seed {n}\n')
        sys.stdout.flush()
        began = time.monotonic()
        with path.open('wb') as log:
            code = subprocess.run(args, stdout=log, stderr=subprocess.STDOUT).returncode
        elapsed = time.monotonic() - began
        sys.stdout.write(f'{path}: exit {code}, {elapsed:.2f}s\n')
        sys.stdout.flush()
        return n, code

    began = time.monotonic()
    with ThreadPoolExecutor(max_workers=LANES) as pool:
        codes = dict(pool.map(trial, series_order(seed, count)))
    print(f'series wall {time.monotonic() - began:.2f}s', flush=True)
    # Keep the combined log in seed order, independently of completion order.
    for n in range(seed, seed + count):
        print(Path(f'series-{n}.log').read_text(errors='replace'), end='', flush=True)
    print('seed exits', codes)
    return int(any(codes.values()))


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
                    os.environ.get('GITHUB_REF_NAME', ''), x64=bool(os.environ.get('FORI_LINUX_X64')))
    if os.environ['GITHUB_EVENT_NAME'] == 'push':
        matrices = native_shards(matrices)
    matrices = writer_shards(matrices)
    with open(os.environ['GITHUB_OUTPUT'], 'a') as output:
        for name, matrix in matrices.items():
            print(name, len(matrix['include']), 'jobs')
            print(name+'='+json.dumps(matrix, separators=(',', ':')), file=output)
    return 0


if __name__ == '__main__':
    sys.exit(main())
