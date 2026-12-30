"""Check downloaded benchmark inventory separately from the statistical summary."""
import json
import os
from pathlib import Path


def check(root, replicas, shards, results):
    expected = {
        f"raw-{replica['os']}-{replica['job']}-{shard['id']}"
        for replica in replicas for shard in shards
    }
    if not expected or len(expected) != len(replicas) * len(shards):
        raise ValueError('empty or duplicate planned sample ID')
    systems = {replica['os'] for replica in replicas}
    if systems - results.keys():
        raise ValueError('unknown sample platform')
    found = {path.name for path in root.glob('raw-*') if path.is_dir()}
    errors = []
    for system, result in results.items():
        required = 'success' if system in systems else 'skipped'
        if result != required:
            errors.append(f'{system}: expected {required}, got {result}')
    for name in sorted(expected - found):
        errors.append(f'missing: {name}')
    for name in sorted(found - expected):
        errors.append(f'unplanned: {name}')
    for name in sorted(expected & found):
        path = root / name / 'samples.json'
        if not path.is_file() or not path.stat().st_size:
            errors.append(f'missing or empty: {path}')
    if errors:
        raise ValueError('\n'.join(errors))
    print(f'{len(expected)} planned benchmark samples present')


if __name__ == '__main__':
    try:
        check(Path.cwd(), json.loads(os.environ['REPLICAS']), json.loads(os.environ['SHARDS']),
              {'ubuntu-24.04-arm': os.environ['LINUX'], 'macos-26': os.environ['MACOS']})
    except ValueError as error:
        raise SystemExit(str(error))
