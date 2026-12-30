"""Check cached hosted ARM producer, restore and publication evidence, not trial verdicts."""
import argparse
import hashlib
import json
from pathlib import Path
import re

from log_spans import original_jobs, read_log


CLI = b'  target/aarch64-unknown-linux-gnu/release/fori'
RELEASE = 'upkeep-release-ARM64'


def plan(panel):
    if panel == 'transfer':
        client = 'profile-client-Linux-ARM64'
        return 'profile-tools', client, {
            f'transfer ({size})': (client, f'transfer-profile-{size}')
            for size in ('small', 'go-200', 'go')}
    if panel == 'hour':
        client = 'bench-client-Linux-ARM64'
        return 'linux-tools', client, {
            f'sample (ubuntu-24.04-arm, {i}, 20, hour-{fixture},':
                (client, f'raw-ubuntu-24.04-arm-{i}-hour-{fixture}')
            for fixture in ('go', 'linux') for i in range(1, 6)}
    if panel != 'upkeep':
        raise ValueError('unknown panel')
    client = 'upkeep-client-Linux-ARM64'
    trials = {f'bench ({size}, {i})': (client, f'sample-{size}-{i}')
              for size in ('go', 'linux') for i in range(1, 6)}
    for start in range(0, 200, 50):
        trials[f'random (ubuntu-24.04-arm, {start})'] = RELEASE, f'random-ubuntu-24.04-arm-{start}'
    for kind in ('sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable'):
        trials[f'storage ({kind})'] = RELEASE, f'storage-{kind}'
    trials['random-macos (macos-26, 0)'] = None, 'random-macos-26-0'
    return 'bench-tools', client, trials


def manifest(path, run, head):
    data = json.loads(path.read_bytes())
    if data['total_count'] != len(data['artifacts']):
        raise ValueError('incomplete artifact listing')
    items, ids = {}, set()
    for item in data['artifacts']:
        source = item['workflow_run']
        if (source['id'], source['head_sha']) != (run, head):
            raise ValueError('wrong artifact run or head')
        name, number = item['name'], item['id']
        if not isinstance(name, str) or name in items or number in ids or type(number) is not int or number <= 0:
            raise ValueError('ambiguous artifact')
        if not re.fullmatch('sha256:[0-9a-f]{64}', item['digest']):
            raise ValueError('invalid artifact digest')
        ids.add(number)
        items[name] = number, item['digest'][7:]
    return items


# Compare ordered action messages, not arbitrary occurrences of a hash in the log.
EVENTS = {
    'upload': rb'Uploading artifact: (\S+)\.zip',
    'sent': rb'SHA256 digest of uploaded artifact is ([a-f0-9]{64})',
    'final': rb'Artifact (\S+) successfully finalized\. Artifact ID (\d+)',
    'url': rb'Artifact download URL: https://\S+/actions/runs/\d+/artifacts/(\d+)',
    'download': rb'- (\S+) \(ID: (\d+), Size: \d+, Expected Digest: sha256:([a-f0-9]{64})\)',
    'received': rb'SHA256 digest of downloaded artifact is ([a-f0-9]{64})',
    'expected': rb'  FORI_CLIENT_DIGEST: ([a-f0-9]{64})',
    'cli': rb'([a-f0-9]{64})' + re.escape(CLI),
}
PATTERNS = [(name, re.compile(pattern)) for name, pattern in EVENTS.items()]


def evidence(path, run, head, name):
    events = []

    def observe(text):
        for kind, pattern in PATTERNS:
            if match := pattern.fullmatch(text):
                if len(events) >= 16 or len(text) > 1024:
                    raise ValueError('excess handoff markers')
                events.append((kind, *map(bytes.decode, match.groups())))
                break

    if path.stat().st_size > 128 << 20:
        raise ValueError('oversized job log')
    with path.open('rb') as stream:
        actual, _, end, bound, errors = read_log(stream, run, head, observe=observe)
    if actual != name:
        raise ValueError('wrong job log')
    return events, bool(end and bound and not errors)


def upload(items, name):
    number, digest = items[name]
    return [('upload', name), ('sent', digest), ('final', name, str(number)), ('url', str(number))]


def check(root, panel):
    run, head, jobs = original_jobs(root)
    items = manifest(root / 'artifacts.json', run, head)
    producer, client, trials = plan(panel)
    prefixes = {'hour': ('raw-ubuntu-24.04-arm-',), 'transfer': ('transfer-profile-',),
                'upkeep': ('sample-', 'random-', 'storage-')}
    extra = {x for x in items if x.startswith(prefixes[panel])} - {target for _, target in trials.values()}
    if extra:
        raise ValueError(f'unplanned results: {sorted(extra)}')
    print(f'run={run} head={head} panel={panel}')
    logs = {}
    for name, job in jobs.items():
        # The API truncates long matrix suffixes; still match the full log name below.
        key = name
        if panel == 'hour' and name.startswith('sample (ubuntu-24.04-arm, '):
            key = ','.join(name.split(',', 4)[:4]) + ','
        if key not in trials and key != producer:
            continue
        if key in logs:
            raise ValueError(f'ambiguous job: {key}')
        number = job['id']
        if type(number) is not int or number <= 0:
            raise ValueError('invalid job ID')
        path = root / f'{number}.log'
        events, closed = evidence(path, run, head, name) if path.exists() else ([], False)
        ok = closed and job['status'] == 'completed' and job['conclusion'] == 'success' and job.get('runner_id')
        logs[key] = number, events, bool(ok)

    number, events, closed = logs.get(producer, (None, [], False))
    outputs = [client, RELEASE] if panel == 'upkeep' else [client]
    candidate = events[0][1] if events and events[0][0] == 'cli' else None
    proven = bool(candidate and closed and all(x in items for x in outputs)
                  and events[1:] == [event for x in outputs for event in upload(items, x)])
    digest = hashlib.sha256(candidate.encode() + CLI + b'\n').hexdigest() if candidate else None
    print(f'{producer} job={number} outputs={[(x, items.get(x, (None,))[0]) for x in outputs]} '
          f'candidate={candidate} ordered={digest} verified={proven}')
    verified = archives = 0
    for key, (source, target) in trials.items():
        number, events, closed = logs.get(key, (None, [], False))
        path = root / (target + '.zip')
        archive = False
        if target in items and path.exists():
            with path.open('rb') as stream:
                checksum = hashlib.sha256()
                for chunk in iter(lambda: stream.read(65536), b''):
                    checksum.update(chunk)
            if checksum.hexdigest() != items[target][1]:
                raise ValueError(f'wrong ZIP digest: {target}')
            archives += 1
            archive = True
        expected = []
        if source in items:
            artifact, sha = items[source]
            expected.extend([('download', source, str(artifact), sha), ('received', sha)])
            if source == client:
                expected.extend([('expected', digest), ('cli', candidate)])
        linked = (archive and closed and (source is None or (proven and source in items))
                  and events == expected + upload(items, target))
        verified += int(linked)
        print(f'{target} job={number} artifact={items.get(target, (None,))[0]} zip={archive} linked={linked}')
    print(f'archives={archives}/{len(trials)} handoffs={verified}/{len(trials)}')
    return 0 if proven and verified == len(trials) else 1


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('panel', choices=['hour', 'transfer', 'upkeep'])
    parser.add_argument('directory', type=Path)
    args = parser.parse_args()
    try:
        raise SystemExit(check(args.directory, args.panel))
    except (ValueError, TypeError, OSError, KeyError) as error:
        parser.error(str(error))
