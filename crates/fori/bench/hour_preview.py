"""Publish only a complete warm ARM subset, never a cross-platform verdict."""
import json
import os
from pathlib import Path
import shutil
import sys
from tempfile import TemporaryFile

import bench
import join
from check_samples import inventory, join_panels
from client_receipt import verify
import shards


LINUX = 'ubuntu-24.04-arm'


def model(path, expected, candidate):
    with path.open('rb') as stream:
        data = stream.read((16 << 20) + 1)
    if len(data) > 16 << 20:
        raise ValueError('oversized sample')
    rows = json.loads(data)
    if not isinstance(rows, list) or len(rows) != len(expected) or {r['name'] for r in rows} != expected.keys():
        raise ValueError('missing, repeated or unexpected operation')
    cpus = set()
    for row in rows:
        name = row['name']
        if (row['state'] != 'ok' or row['cold'] is not False or row['reference'] != 'plain'
                or (row['group'], row['starts']) != expected[name] or len(row['pairs']) != 20):
            raise ValueError(f'incomplete warm measurement: {name}')
        for pair in row['pairs']:
            for side in 'ab':
                duration = pair[side]['wall_ns']
                if type(duration) not in (float, int) or not 0 < duration < float('inf'):
                    raise ValueError(f'invalid duration: {name}')
                if row['group'] == 'Network':
                    service = pair[side].get('server_ns')
                    if type(service) not in (float, int) or not 0 < service < float('inf'):
                        raise ValueError(f'missing SSH service observation: {name}')
        host = row['host']
        if host.get('candidate_sha256', candidate) != candidate:
            raise ValueError('candidate differs from client receipt')
        cpu = host['cpu']
        if not isinstance(cpu, str) or not cpu.strip() or not cpu.isprintable() or '`' in cpu:
            raise ValueError('invalid CPU model')
        cpus.add(cpu)
    if len(cpus) != 1:
        raise ValueError('inconsistent CPU model within one job')
    key = join.machine(rows)
    ref = os.getenv('GITHUB_REF_NAME', '')
    for source in ('hosted', 'pool'):
        if ref.startswith(f'fori-ci/bench-hour-pilot-{source}-') and key[2] != source:
            raise ValueError('missing or mismatched ARM pilot control')
    return join.machine_name(key)


def preview(root, replicas, selections, run, commit, producer):
    linux = [r for r in shards.runners('fori-ci/bench-hour-') if r['os'] == LINUX]
    if replicas != linux or selections != shards.hour():
        raise ValueError('expected the standard warm Linux hour plan')
    panels, errors = inventory(root, replicas, selections, {LINUX: 'success'})
    if errors:
        raise ValueError('\n'.join(errors))
    ops = {label: (group, starts) for group, label, _, _, starts in bench.OPS}
    schedules = {
        f"raw-{LINUX}-{replica['job']}-{shard['id']}": {
            f"{shard['size']}/{op}/plain": ops[op] for op in shard['ops'].split()}
        for replica in replicas for shard in selections}
    machines = {}
    for path in panels[LINUX]:
        name = path.parent.name
        try:
            candidate = verify(path, run, commit, producer)
            machines[name] = model(path, schedules[name], candidate)
        except (KeyError, OSError, TypeError, ValueError) as error:
            raise ValueError(f'{name}: {error}') from error

    # Keep the same sorted files and statistical method as the final join.
    with TemporaryFile(mode='w+') as tables:
        join_panels(tables, panels, errors)
        if errors:
            raise ValueError('\n'.join(errors))
        print('# Warm Linux ARM subset only')
        print('\nDiagnostic only. No macOS results or whole-workload verdict. See the final summary.')
        print(f'\nRun: {run} · Commit: {commit} · Client SHA-256: `{candidate}`\n')
        for name, cpu in machines.items():
            print(f'- `{name}`: `{cpu}`')
        if len(set(machines.values())) > 1:
            print('\nMixed CPU models. All replicas retained in separate machine tables.')
        tables.seek(0)
        shutil.copyfileobj(tables, sys.stdout)


if __name__ == '__main__':
    env = os.environ
    try:
        preview(Path.cwd(), json.loads(env['REPLICAS']), json.loads(env['SHARDS']),
                env['GITHUB_RUN_ID'], env['GITHUB_SHA'], env['PRODUCER'])
    except (KeyError, OSError, TypeError, ValueError) as error:
        raise SystemExit(str(error))
