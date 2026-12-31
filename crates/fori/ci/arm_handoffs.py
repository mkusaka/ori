"""Check cached hosted ARM producer, restore and publication evidence, not trial verdicts."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import sys
from tempfile import TemporaryDirectory
from zipfile import BadZipFile, ZipFile

from log_spans import full_logs, original_jobs, read_log
from runner_status import manifest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'bench'))
from client_receipt import check_candidates, client_digest, read_receipt


CLI = 'target/aarch64-unknown-linux-gnu/release/fori'
MAC_CLI = 'target/aarch64-apple-darwin/release/fori'
RELEASE = 'upkeep-release-ARM64'
# (shard suffix, fixture size) precede the potentially truncated operation list.
HOUR = (('hour-go', 'go'), ('hour-linux', 'linux'))
GROUPS = (('hour-worktrees', 'small'), ('hour-upkeep', 'small'))
LOCAL = tuple((f'local-{size}', size) for size in ('small', 'go', 'linux'))
TOOLS = ('design-tools', 'design-tools-macos')
PANELS = {'hour': HOUR, 'hour-macos': HOUR, 'groups-hour': GROUPS, 'groups-hour-macos': GROUPS,
          **dict.fromkeys(TOOLS, LOCAL)}
TOOLS_BRANCH = 'fori-ci/bench-design-local-sha1-files-'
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
    if panel in PANELS:
        mac = panel.endswith('-macos')
        system = 'macos-26' if mac else 'ubuntu-24.04-arm'
        client = 'bench-client-macOS-ARM64' if mac else 'bench-client-Linux-ARM64'
        sample = 'sample-macos' if mac else 'sample'
        return ('macos-tools' if mac else 'linux-tools'), client, {
            f'{sample} ({system}, {i}, 20, {shard}, {size},':
                (client, f'raw-{system}-{i}-{shard}')
            for shard, size in PANELS[panel] for i in range(1, 6)}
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


# Compare ordered action messages, not arbitrary occurrences of a hash in the log.
EVENTS = {
    'upload': rb'Uploading artifact: (\S+)\.zip',
    'sent': rb'SHA256 digest of uploaded artifact is ([a-f0-9]{64})',
    'final': rb'Artifact (\S+) successfully finalized\. Artifact ID (\d+)',
    'url': rb'Artifact download URL: https://\S+/actions/runs/\d+/artifacts/(\d+)',
    'download': rb'- (\S+) \(ID: (\d+), Size: \d+, Expected Digest: sha256:([a-f0-9]{64})\)',
    'received': rb'SHA256 digest of downloaded artifact is ([a-f0-9]{64})',
    'expected': rb'  FORI_CLIENT_DIGEST: ([a-f0-9]{64})',
    'cli': rb'([a-f0-9]{64})  (target/[^/]+/release/fori)',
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


def benchmark_steps(job):
    # Upload and binding can run even after the measurement failed.
    pack = 'Run bash crates/fori/ci/compat_clients.sh pack-bench'
    restore = 'Run bash crates/fori/ci/compat_clients.sh restore-bench'
    measure = ('Run if [[ -n $PILOT ]]; then export FORI_ARM_SAMPLE="$PILOT"; fi',
               'Run if [[ $GITHUB_REF_NAME == fori-ci/bench-age-* ]]; then')
    bind = 'Bind returned samples to the restored client'
    download, upload = 'Run actions/download-artifact', 'Run actions/upload-artifact'
    expected = ([pack, upload] if job['name'] in ('linux-tools', 'macos-tools') else
                [download, restore, 'measure', bind, upload])
    phases = []
    for step in job['steps']:
        name = step['name'].split('@', 1)[0] if step['name'].startswith('Run actions/') else step['name']
        if name in measure:
            phases.append(('measure', step['conclusion']))
        elif name in (pack, restore, bind, download, upload):
            phases.append((name, step['conclusion']))
    return phases == [(name, 'success') for name in expected]


def job_logs(root, run, head, jobs, panel, selected, *, require_hosted=False):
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
        if panel in PANELS and name.startswith('sample-macos (' if panel.endswith('-macos') else 'sample ('):
            fields = name.split(',', 5)
            if panel in TOOLS and len(fields) == 6 and not fields[3].strip().startswith('local-'):
                continue  # Other DESIGN shards do not contain the tool commands.
            key = ','.join(fields[:5]) + ','
            if len(fields) != 6 or key not in selected:
                raise ValueError(f'unexpected sample job: {name}')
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
            with path.open('rb') as stream:
                size = stream.seek(0, 2)
                if size > 128 << 20:
                    raise ValueError('oversized job log')
                if not size:
                    print(f'job={number} empty individual log; full log available={name in saved}')
                else:
                    stream.seek(0)
                    actual, events, closed = evidence(stream, run, head)
                    if actual != name:
                        raise ValueError('wrong job log')
                    if name in saved and saved[name] != (events, closed):
                        raise ValueError(f'conflicting log evidence: {name}')
        if events is None:
            raise ValueError(f'excess handoff markers: {name}')
        assigned = (job and job['status'] == 'completed' and job['conclusion'] == 'success'
                    and type(job.get('runner_id')) is int and job['runner_id'] > 0)
        if assigned and panel in PANELS and not benchmark_steps(job):
            kind = 'tool' if panel in TOOLS else 'hour'
            print(f'{key} job={number} incomplete {kind} handoff steps')
            assigned = False
        if require_hosted and assigned:
            label = 'macos-26' if panel.endswith('-macos') else 'ubuntu-24.04-arm'
            hosted = (job.get('labels') == [label] and job.get('runner_group_name') == 'GitHub Actions'
                      and type(job.get('runner_group_id')) is int and job['runner_group_id'] == 0)
            print(f'{key} job={number} required label={label} hosted={hosted}')
            assigned = hosted
        logs[key] = number, events, closed, bool(assigned)
    return logs


def tool_samples(target, samples):
    import bench
    import join

    # Only these six warm operations count; Linux also records a separate cold HEAD control.
    size = target.rsplit('-', 1)[1]
    group = 'Asked by tools'
    labels = join.design_operations()[group]
    expected = {f'{size}/{op}/plain': starts for _, op, _, _, starts in bench.OPS if op in labels}
    if target.startswith('raw-ubuntu-'):
        expected[f'{size}/head/plain/cold'] = 1
    rows = json.loads(samples)
    cpu = join.machine(rows)[0]
    if not cpu:
        raise ValueError('missing CPU model')
    for row in rows:
        name = row['name']
        if not isinstance(name, str):
            raise ValueError('invalid tool operation name')
        if name.partition('/')[2].partition('/')[0] not in labels:
            continue
        if (name not in expected or row['group'] != group or row['reference'] != 'plain'
                or row['cold'] is not name.endswith('/cold') or row['state'] != 'ok'
                or type(row['starts']) is not int or row['starts'] != expected.pop(name)
                or not isinstance(row['pairs'], list) or len(row['pairs']) != 20):
            raise ValueError(f'wrong or repeated tool measurement: {name}')
        for pair in row['pairs']:
            for side in 'ab':
                duration = pair[side]['wall_ns']
                if type(duration) not in (float, int) or not 0 < duration < float('inf'):
                    raise ValueError(f'invalid tool duration: {name}')
    if expected:
        raise ValueError(f'missing tool measurements: {sorted(expected)}')
    print(f'{target}: {len(labels)} warm tool operations, CPU={cpu}')


def check_samples(target, samples, candidate):
    if '-local-' in target:
        tool_samples(target, samples)
        return
    # The benchmark readers take paths. Only write the bounded, receipt-bound bytes.
    with TemporaryDirectory() as directory:
        path = Path(directory) / target / 'samples.json'
        path.parent.mkdir()
        path.write_bytes(samples)
        if target.startswith('sample-'):
            from upkeep_samples import check_rows
            check_rows(path, target.split('-')[1])
        elif target.endswith(('-hour-worktrees', '-hour-upkeep')):
            from check_samples import check_hour_groups
            check_hour_groups(path, candidate)
        else:
            from hour_preview import bench, model, shards
            shard, = [s for s in shards.hour() if target.endswith('-' + s['id'])]
            ops = {label: (group, starts) for group, label, _, _, starts in bench.OPS}
            expected = {f"{shard['size']}/{op}/plain": ops[op] for op in shard['ops'].split()}
            model(path, expected, candidate)


def sample_candidate(stream, target, run, head, cli, *, require_samples=False):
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
    if path != cli or not re.fullmatch('[a-f0-9]{64}', candidate):
        raise ValueError(f'{target}: wrong ARM client identity')
    check_candidates(samples, candidate)
    if require_samples:
        try:
            check_samples(target, samples, candidate)
        except (KeyError, TypeError, ValueError) as error:
            raise ValueError(f'{target}: invalid measurement: {error}') from error
    return candidate


def upload(items, name):
    number, digest = items[name]
    return [('upload', name), ('sent', digest), ('final', name, str(number)), ('url', str(number))]


def check(root, panel, *, require_hosted=False, require_samples=False):
    if require_samples and panel == 'transfer':
        raise ValueError('transfer profiles are not timing samples')
    if require_hosted and panel == 'upkeep':
        raise ValueError('hosted placement requires an hour or transfer panel, or DESIGN tools')
    run, head, jobs = original_jobs(root)
    items = manifest(root / 'artifacts.json', run, head)
    producer, client, trials = plan(panel)
    cli = MAC_CLI if panel.endswith('-macos') else CLI
    if panel in PANELS:
        prefixes = ('raw-macos-26-' if panel.endswith('-macos') else 'raw-ubuntu-24.04-arm-',)
        if panel in TOOLS:
            branches = {job['head_branch'] for job in jobs.values()}
            if (len(branches) != 1 or not re.fullmatch(TOOLS_BRANCH + r'.+', branches.pop())
                    or any(job['workflow_name'] != 'fori bench' for job in jobs.values())):
                raise ValueError('expected the SHA-1 files local DESIGN workflow')
            require_samples = require_hosted = True
    else:
        prefixes = ('transfer-profile-',) if panel == 'transfer' else ('sample-', 'random-', 'storage-')
    extra = {x for x in items if x.startswith(prefixes) and (panel not in TOOLS or '-local-' in x)} - {
        target for _, target in trials.values()}
    if extra:
        raise ValueError(f'unplanned results: {sorted(extra)}')
    print(f'run={run} head={head} panel={panel}')
    pairs = UPKEEP_PAIRS if panel == 'upkeep' else {}
    logs = job_logs(root, run, head, jobs, panel, trials.keys() | {producer} | pairs.keys(),
                    require_hosted=require_hosted)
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
    candidate = events[0][1] if events and events[0][0] == 'cli' and events[0][2] == cli else None
    published = bool(candidate and closed and all(x in items for x in outputs)
                     and events[1:] == [event for x in outputs for event in upload(items, x)])
    proven = published and assigned
    digest = client_digest(cli, candidate) if candidate else None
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
                    returned = sample_candidate(stream, target, run, head, cli,
                                                require_samples=require_samples)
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
                expected.extend([('expected', digest), ('cli', candidate, cli)])
        chain = (archive and closed and (source is None or (published and source in items))
                 and all(result in items for result in results)
                 and events == expected + [event for result in results for event in upload(items, result)])
        chains += int(chain)
        linked = chain and assigned and (source is None or proven) and (not timing or returned is not None)
        verified += int(linked)
        print(f'{target} job={number} artifact={items.get(target, (None,))[0]} zip={archive} '
              f'logged={chain} returned={returned} linked={linked}')
    if panel != 'transfer':
        count = sum(source == client for source, _ in trials.values())
        print(f'receipts={receipts}/{count}')
        if require_samples:
            print(f'checked measurement inventories={receipts}/{count}')
    print(f'logged={chains}/{len(trials)} archives={archives}/{len(trials)} handoffs={verified}/{len(trials)}')
    return 0 if proven and verified == len(trials) else 1


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('panel', choices=[*PANELS, 'transfer', 'upkeep'])
    parser.add_argument('directory', type=Path)
    parser.add_argument('--require-hosted', action='store_true',
                        help='require hosted placement for the producer and consumers (automatic for DESIGN tools)')
    parser.add_argument('--require-samples', action='store_true',
                        help='check each timing ZIP against the tested benchmark schedule and row checks')
    args = parser.parse_args()
    try:
        raise SystemExit(check(args.directory, args.panel, require_hosted=args.require_hosted,
                               require_samples=args.require_samples))
    except (BadZipFile, ValueError, TypeError, OSError, KeyError, RuntimeError) as error:
        parser.error(str(error))
