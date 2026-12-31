"""Check downloaded benchmark inventory separately from the statistical summary."""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
from tempfile import TemporaryFile

from client_receipt import verify


def inventory(root, replicas, shards, results):
    expected = {
        f"raw-{replica['os']}-{replica['job']}-{shard['id']}": replica['os']
        for replica in replicas for shard in shards
    }
    if not expected or len(expected) != len(replicas) * len(shards):
        raise ValueError('empty or duplicate planned sample ID')
    systems = {replica['os'] for replica in replicas}
    if systems - results.keys():
        raise ValueError('unknown sample platform')
    return collect(root, 'raw-*', expected, results)


def collect(root, pattern, expected, results):
    systems = set(expected.values())
    found = {path.name for path in root.glob(pattern) if path.is_dir()}
    errors = []
    for system, result in results.items():
        required = 'success' if system in systems else 'skipped'
        if result != required:
            errors.append(f'{system}: expected {required}, got {result}')
    panels = {system: [] for system in results if system in systems}
    for name in sorted(expected.keys() - found):
        errors.append(f'missing: {name}')
    for name in sorted(found - expected.keys()):
        errors.append(f'unplanned: {name}')
    for name in sorted(expected.keys() & found):
        path = root / name / 'samples.json'
        if not path.is_file() or not path.stat().st_size:
            errors.append(f'missing or empty: {path}')
        else:
            panels[expected[name]].append(path)
    return panels, errors


def check(root, replicas, shards, results):
    panels, errors = inventory(root, replicas, shards, results)
    if errors:
        raise ValueError('\n'.join(errors))
    print(f'{sum(map(len, panels.values()))} planned benchmark samples present')


def join_panels(output, panels, errors):
    for system, files in panels.items():
        print(f'\n## {system}\n', file=output)
        if not files:
            print('No planned samples returned.', file=output)
            continue
        # Never splice a failed join's partial table into the published report.
        output.flush()
        start = output.tell()
        proc = subprocess.run([sys.executable, Path(__file__).with_name('join.py'), *files], stdout=output)
        if proc.returncode:
            errors.append(f'{system}: join exited {proc.returncode}')
            output.seek(start)
            output.truncate()
            print('Join failed. See the job log and raw samples.', file=output)


def check_hour_groups(samples, candidate):
    # These two summaries also use this module's inventory and receipt checks.
    import bench
    from hour_preview import model
    from upkeep_samples import check_rows

    if samples.parent.name.endswith('-hour-upkeep'):
        check_rows(samples, 'small')
        expected = {f'small/{cmd}': ('Upkeep', 1) for cmd in ('gc', 'repack', 'commit-graph')}
    elif samples.parent.name.endswith('-hour-worktrees'):
        expected = {f'small/{label}/plain': (group, starts)
                    for group, label, _, _, starts in bench.OPS if group == 'Worktrees'}
    else:
        raise ValueError('unexpected hour supplement shard')
    model(samples, expected, candidate)


def summarize(root, replicas, shards, results, commit, ref, download, run, producers):
    if ref.startswith('fori-ci/bench-groups-hour-'):
        from shards import hour_groups, runners
        if shards != hour_groups() or replicas != runners(ref):
            raise ValueError('expected both hour supplement shards and five replicas per OS')
    panels, errors = inventory(root, replicas, shards, results)
    return report(panels, errors, commit, ref, download, run, producers)


def report(panels, errors, commit, ref, download, run, producers, *, check_rows=None):
    with TemporaryFile(mode='w+') as tables:
        if download == 'success':
            for system, files in panels.items():
                verified = []
                for samples in files:
                    try:
                        candidate = verify(samples, run, commit, producers[system])
                    except (KeyError, OSError, TypeError, ValueError) as error:
                        errors.append(f'{samples.parent.name}: invalid client receipt: {error}')
                        continue
                    try:
                        if check_rows:
                            check_rows(samples, system)
                        if ref.startswith('fori-ci/bench-groups-hour-'):
                            check_hour_groups(samples, candidate)
                    except (KeyError, OSError, TypeError, ValueError) as error:
                        errors.append(f'{samples.parent.name}: invalid sample: {error}')
                        continue
                    verified.append(samples)
                panels[system] = verified
            join_panels(tables, panels, errors)
        else:
            errors.append(f'artifact download: {download}')
            print('Artifact download incomplete. No statistics calculated.', file=tables)
        header(commit, ref, errors)
        tables.seek(0)
        shutil.copyfileobj(tables, sys.stdout)
    return int(bool(errors))


def header(commit, ref, errors):
    print(f'Commit: {commit}')
    if errors:
        print('\n**Incomplete benchmark run. Diagnostic only; do not use for acceptance.**')
        for error in errors:
            print(error, file=sys.stderr)
    if ref.startswith('fori-ci/bench-groups-hour-'):
        print('Warm Worktrees and Upkeep supplement: small SHA-1/files only, not a DESIGN verdict.')
    elif ref.startswith('fori-ci/bench-hour-perf13-'):
        print('Diagnostic only: two jobs per OS, not five independent replicas.')
    elif ref.startswith('fori-ci/ops-compact-status-'):
        print('Preliminary 95% intervals: 3 Linux jobs, 2 macOS jobs per panel; not five independent replicas.')
    print()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--summary', action='store_true')
    try:
        inputs = (Path.cwd(), json.loads(os.environ['REPLICAS']), json.loads(os.environ['SHARDS']),
                  {'ubuntu-24.04-arm': os.environ['LINUX'], 'macos-26': os.environ['MACOS']})
        if parser.parse_args().summary:
            sys.exit(summarize(*inputs, os.environ['GITHUB_SHA'], os.environ['GITHUB_REF_NAME'],
                               os.environ['DOWNLOAD'], os.environ['GITHUB_RUN_ID'],
                               {'ubuntu-24.04-arm': os.environ['LINUX_PRODUCER'],
                                'macos-26': os.environ['MACOS_PRODUCER']}))
        check(*inputs)
    except ValueError as error:
        raise SystemExit(str(error))
