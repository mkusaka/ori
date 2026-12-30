"""Check cached hosted ARM producer, restore and publication evidence, not trial verdicts."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import sys
from zipfile import BadZipFile, ZipFile

from log_spans import full_logs, original_jobs, read_log

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'bench'))
from client_receipt import check_candidates, client_digest, read_receipt


CLI = 'target/aarch64-unknown-linux-gnu/release/fori'
RELEASE = 'upkeep-release-ARM64'
UPKEEP_PAIRS = {
    f'storage and random (ubuntu-24.04-arm, {kind}, {start})':
        (f'storage ({kind})', f'random (ubuntu-24.04-arm, {start})')
    for kind, start in [('sha1-files', 150), ('sha256-files', 0), ('sha1-reftable', 100), ('sha256-reftable', 50)]
}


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
    if path.stat().st_size > 8 << 20:
        raise ValueError('oversized artifact listing')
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
    'cli': rb'([a-f0-9]{64})  ' + re.escape(CLI.encode()),
}
PATTERNS = [(name, re.compile(pattern)) for name, pattern in EVENTS.items()]


def evidence(stream, run, head):
    events = []

    def observe(text):
        nonlocal events
        # Unrelated join jobs can download many archives. Bound the evidence
        # here and reject overflow only for selected jobs.
        if events is None:
            return
        for kind, pattern in PATTERNS:
            if match := pattern.fullmatch(text):
                if len(events) >= 16 or len(text) > 1024:
                    events = None
                    return
                events.append((kind, *map(bytes.decode, match.groups())))
                break

    name, _, end, bound, errors = read_log(stream, run, head, observe=observe)
    return name, events, bool(end and bound and not errors)


def job_logs(root, run, head, jobs, panel, selected):
    # A newer log archive can contain jobs missing from an earlier API snapshot.
    saved = {}
    if (root / 'logs.zip').exists():
        with ZipFile(root / 'logs.zip') as archive:
            for member in full_logs(archive):
                with archive.open(member) as stream:
                    name, events, closed = evidence(stream, run, head)
                if name in saved:
                    raise ValueError(f'duplicate full log: {name}')
                saved[name] = events, closed
    logs = {}
    for name in jobs.keys() | saved.keys():
        key = name
        if panel == 'hour' and name.startswith('sample (ubuntu-24.04-arm, '):
            key = ','.join(name.split(',', 4)[:4]) + ','
        if key not in selected:
            if panel == 'upkeep' and name.startswith(('storage and random (', 'storage (', 'random (')):
                raise ValueError(f'unexpected functional job: {name}')
            continue
        if key in logs:
            raise ValueError(f'ambiguous job: {key}')
        job = jobs.get(name)
        number = job['id'] if job else None
        if job and (type(number) is not int or number <= 0):
            raise ValueError('invalid job ID')
        events, closed = saved.get(name, ([], False))
        path = root / f'{number}.log'
        if job and path.exists():
            if path.stat().st_size > 128 << 20:
                raise ValueError('oversized job log')
            with path.open('rb') as stream:
                actual, events, closed = evidence(stream, run, head)
            if actual != name:
                raise ValueError('wrong job log')
            if name in saved and saved[name] != (events, closed):
                raise ValueError(f'conflicting log evidence: {name}')
        if events is None:
            raise ValueError(f'excess handoff markers: {name}')
        assigned = job and job['status'] == 'completed' and job['conclusion'] == 'success' and job.get('runner_id')
        logs[key] = number, events, closed, bool(assigned)
    return logs


def sample_candidate(stream, target, run, head):
    with ZipFile(stream) as archive:
        names = archive.namelist()
        if 'client.json' not in names:
            return None  # Older runs and incomplete publications provide ZIP evidence only.
        for name, limit in [('client.json', 4096), ('samples.json', 8 << 20)]:
            if names.count(name) != 1 or not 0 < archive.getinfo(name).file_size <= limit:
                raise ValueError(f'{target}: missing, duplicate or invalid {name}')
        samples = archive.read('samples.json')
        path, candidate = read_receipt(archive.read('client.json'), target, str(run), head,
                                       hashlib.sha256(samples).hexdigest())
    if path != CLI or not re.fullmatch('[a-f0-9]{64}', candidate):
        raise ValueError(f'{target}: wrong ARM client identity')
    check_candidates(samples, candidate)
    return candidate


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
    pairs = UPKEEP_PAIRS if panel == 'upkeep' else {}
    logs = job_logs(root, run, head, jobs, panel, trials.keys() | {producer} | pairs.keys())
    owners = {}
    if logs.keys() & pairs.keys():
        for owner, keys in pairs.items():
            if logs.keys() & set(keys):
                raise ValueError('mixed paired and standalone upkeep jobs')
            for key in keys:
                owners[key] = owner
    missing = None, [], False, False
    number, events, closed, assigned = logs.get(producer, missing)
    outputs = [client, RELEASE] if panel == 'upkeep' else [client]
    candidate = events[0][1] if events and events[0][0] == 'cli' else None
    published = bool(candidate and closed and all(x in items for x in outputs)
                     and events[1:] == [event for x in outputs for event in upload(items, x)])
    proven = published and assigned
    digest = client_digest(CLI, candidate) if candidate else None
    print(f'{producer} job={number} outputs={[(x, items.get(x, (None,))[0]) for x in outputs]} '
          f'candidate={candidate} ordered={digest} logged={published} verified={proven}')
    verified = archives = chains = receipts = 0
    expected_client = candidate
    for key, (source, target) in trials.items():
        owner = owners.get(key, key)
        number, events, closed, assigned = logs.get(owner, missing)
        results = [trials[k][1] for k in pairs.get(owner, (key,))]
        if assigned and owner in pairs:
            phases = [(s['name'], s['conclusion']) for s in jobs[owner]['steps']
                      if s['name'].startswith(('Trial ', 'Publish '))]
            assigned = phases == [(f'{phase} {result}', 'success')
                                  for result in results for phase in ('Trial', 'Publish')]
        timing = panel != 'transfer' and source == client
        returned = None
        path = root / (target + '.zip')
        archive = False
        if target in items and path.exists():
            with path.open('rb') as stream:
                checksum = hashlib.sha256()
                for chunk in iter(lambda: stream.read(65536), b''):
                    checksum.update(chunk)
                if checksum.hexdigest() != items[target][1]:
                    raise ValueError(f'wrong ZIP digest: {target}')
                if timing:
                    returned = sample_candidate(stream, target, run, head)
                    if returned:
                        if expected_client and expected_client != returned:
                            raise ValueError(f'{target}: inconsistent returned client')
                        expected_client = returned
                        receipts += 1
            archives += 1
            archive = True
        expected = []
        if source in items:
            artifact, sha = items[source]
            expected.extend([('download', source, str(artifact), sha), ('received', sha)])
            if source == client:
                expected.extend([('expected', digest), ('cli', candidate)])
        chain = (archive and closed and (source is None or (published and source in items))
                 and all(result in items for result in results)
                 and events == expected + [event for result in results for event in upload(items, result)])
        chains += int(chain)
        linked = chain and assigned and (source is None or proven) and (not timing or returned is not None)
        verified += int(linked)
        print(f'{target} job={number} artifact={items.get(target, (None,))[0]} zip={archive} '
              f'logged={chain} returned={returned} linked={linked}')
    if panel != 'transfer':
        print(f'receipts={receipts}/{sum(source == client for source, _ in trials.values())}')
    print(f'logged={chains}/{len(trials)} archives={archives}/{len(trials)} handoffs={verified}/{len(trials)}')
    return 0 if proven and verified == len(trials) else 1


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('panel', choices=['hour', 'transfer', 'upkeep'])
    parser.add_argument('directory', type=Path)
    args = parser.parse_args()
    try:
        raise SystemExit(check(args.directory, args.panel))
    except (BadZipFile, ValueError, TypeError, OSError, KeyError, RuntimeError) as error:
        parser.error(str(error))
