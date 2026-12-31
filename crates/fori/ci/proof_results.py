"""Review saved full main Proofs runs without running a prover or fetching artifacts."""
import argparse
from collections import Counter
import json
from pathlib import Path
import re
import subprocess
import sys
from tempfile import TemporaryDirectory
from zipfile import BadZipFile, ZipFile
import zlib

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT))
sys.path.insert(0, str(ROOT / 'crates/fori/tests/compat'))
from compat.verify import run as proof_run
from io_assignments import snapshot, zip_evidence

VERIFY = ROOT / 'compat/verify'
TOTAL = 'All items, each with a result'
LIST = 'Run sh compat/verify/ci.sh list >items'
HEADERS = 'Run python3 -B compat/verify/unsafe_headers.py'
CHECKS = {'Shares': LIST, 'Unsafe review and system headers (macos-26)': HEADERS,
          'Unsafe review and system headers (ubuntu-24.04-arm)': HEADERS, TOTAL: LIST}
TRIAL = 'Run sh compat/verify/ci.sh run "$SHARE"'


def plan():
    # Use the tested scheduler, including its costs and grouping of shared roots.
    matrix = subprocess.check_output([sys.executable, '-B', VERIFY / 'run.py', '--shares', '1200'])
    count, = json.loads(matrix)['of']
    items = proof_run.items_of(proof_run.table((VERIFY / 'proofs.py').read_text()))
    return proof_run.shares(items, count)


def read_share(directory, artifacts, job, number, expected):
    phases = []
    for step in job['steps']:
        if step['name'] == TRIAL:
            phases.append(('trial', step['conclusion']))
        elif re.fullmatch('Run actions/upload-artifact@[a-f0-9]{40}', step['name']):
            phases.append(('upload', step['conclusion']))
    if phases != [('trial', 'success'), ('upload', 'success'), ('upload', 'success')]:
        raise ValueError('need successful trial and both uploads')
    name = f'results-{number}'
    missing = [key for key in (f'logs-{number}', name) if key not in artifacts]
    if missing:
        raise ValueError(f"missing upload {', '.join(missing)} in saved manifest; refresh before diagnosing publication")
    path = directory / (name + '.zip')
    if not path.is_file():
        raise ValueError(f'not cached: {path.name}')
    with zip_evidence(name, {name: path}, artifacts[name]) as (_, stream), ZipFile(stream) as archive:
        member = name + '.tsv'
        if archive.namelist() != [member] or archive.getinfo(member).file_size > 8 << 20:
            raise ValueError(f'expected only {member} within size limit')
        data = archive.read(member)
    lines = data.decode().splitlines()
    if not lines or lines[0] != proof_run.RESULT_HEADER:
        raise ValueError('wrong results header')
    actual = Counter(line.split('\t', 1)[0] for line in lines[1:])
    if actual != Counter(expected.keys()):
        wrong = next(key for key in sorted(set(actual) | set(expected)) if actual[key] != int(key in expected))
        raise ValueError(f'wrong share membership: {wrong[:180]!a} ({actual[wrong]} rows)')
    return data


def audit(directory, head):
    jobs = snapshot(directory, 'jobs')
    artifacts = snapshot(directory, 'artifacts')
    if not re.fullmatch('[0-9a-f]{40}', head) or not re.fullmatch('[1-9][0-9]*', directory.name):
        raise ValueError('need a numbered directory and exact tested commit')
    run = int(directory.name)
    for row in jobs + artifacts:
        if type(row['id']) is not int or row['id'] <= 0:
            raise ValueError('invalid job or artifact ID')
    for job in jobs:
        if (type(job['run_attempt']) is not int or job['run_attempt'] != 1 or job['workflow_name'] != 'Proofs'
                or type(job['run_id']) is not int or job['run_id'] != run or job['head_sha'] != head
                or job['head_branch'] != 'main'):
            raise ValueError('wrong proof workflow, branch, run, attempt or head')
    for artifact in artifacts:
        source = artifact['workflow_run']
        if (type(source['id']) is not int or source['id'] != run or source['head_sha'] != head
                or source['head_branch'] != 'main'):
            raise ValueError('wrong proof artifact source')
    by_name = {job['name']: job for job in jobs}
    uploads = {item['name']: item for item in artifacts}
    if len(by_name) != len(jobs) or len(uploads) != len(artifacts):
        raise ValueError('duplicate job or artifact name')
    shares = plan()
    total = len(shares)
    owners = {f'{i} of {total}': i for i in range(1, total + 1)}
    if by_name.keys() - set(CHECKS) - owners.keys():
        raise ValueError('unexpected job or wrong proof matrix')
    if uploads.keys() - {f'{prefix}-{n}' for n in owners.values() for prefix in ('results', 'logs')}:
        raise ValueError('unexpected proof upload')
    incomplete = False
    states = Counter()
    with TemporaryDirectory() as tmp:
        output = Path(tmp) / 'results'
        output.mkdir()
        wanted = {}
        for label in (*CHECKS, *owners):
            job = by_name.get(label, {})
            state = job.get('conclusion') or job.get('status', 'absent')
            if label in CHECKS or state in ('failure', 'cancelled'):
                print(f"{label}: job={job.get('id', '-')} {state}")
            if job.get('status') != 'completed' or job.get('conclusion') != 'success':
                if state == 'failure':
                    for step in job['steps']:
                        if step['conclusion'] == 'failure':
                            print(f"{label}: failed step {step['name'][:160]!a}")
                incomplete = True
                if label in owners:
                    states[state] += 1
                continue
            if type(job['runner_id']) is not int or job['runner_id'] <= 0:
                raise ValueError(f'{label}: missing runner')
            if label in CHECKS:
                phases = []
                for step in job['steps']:
                    if step['name'] == CHECKS[label]:
                        phases.append(('check', step['conclusion']))
                    elif label == TOTAL and re.fullmatch('Run actions/download-artifact@[a-f0-9]{40}', step['name']):
                        phases.append(('download', step['conclusion']))
                expected = [('download', 'success')] if label == TOTAL else []
                if phases != [*expected, ('check', 'success')]:
                    raise ValueError(f'{label}: missing successful check')
                continue
            n = owners[label]
            expected = shares[n-1]
            try:
                data = read_share(directory, uploads, job, n, expected)
            except (BadZipFile, EOFError, OSError, ValueError, zlib.error) as exc:
                print(f"{label}: job={job['id']} {exc}")
                incomplete = True
                states['unverified'] += 1
                continue
            (output / f'results-{n}.tsv').write_bytes(data)
            wanted.update(dict.fromkeys(expected, label))
            states['assigned'] += 1
        print(f'run={run} head={head} shares={states["assigned"]}/{total} {dict(states)}', flush=True)
        if wanted:
            # Check the available rows with the real proof/control verdict rules, even on incomplete runs.
            items = Path(tmp) / 'items'
            items.write_text(''.join(name + '\n' for name in wanted))
            result = subprocess.run([sys.executable, '-B', VERIFY / 'count.py', '--total', items, output],
                                    stdout=subprocess.PIPE, text=True)
            for line in result.stdout.splitlines():
                item, _, _ = line.partition(': rejected result:')
                print(f'{wanted[item]}: {line}' if item in wanted else line)
            incomplete |= result.returncode != 0
    return int(incomplete)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory', type=Path)
    parser.add_argument('--head', required=True)
    args = parser.parse_args()
    try:
        sys.exit(audit(args.directory, args.head))
    except (ValueError, TypeError, KeyError, OSError, subprocess.CalledProcessError) as exc:
        parser.error(str(exc))
