"""Bind a hosted benchmark result to the native client checked after measurement."""
import hashlib
import json
import os
from pathlib import Path
import re


def sha256(path):
    with path.open('rb') as stream:
        digest = hashlib.sha256()
        for chunk in iter(lambda: stream.read(1 << 20), b''):
            digest.update(chunk)
        return digest.hexdigest()


def require_client(path, candidate, producer):
    # Reproduce the single-client manifest in ci/compat_clients.sh, including LF.
    if not re.fullmatch(r'target/[A-Za-z0-9_.-]+/release/fori', path) or not re.fullmatch('[0-9a-f]{64}', candidate):
        raise ValueError('invalid client identity')
    manifest = f'{candidate}  {path}\n'.encode()
    if hashlib.sha256(manifest).hexdigest() != producer:
        raise ValueError('client does not match native producer')


def record(root, client, crate, name, run, commit, producer):
    executable = client.resolve(strict=True)
    path = executable.relative_to(crate.resolve()).as_posix()
    candidate = sha256(executable)
    require_client(path, candidate, producer)
    samples = (root / 'samples.json').read_bytes()
    rows = json.loads(samples)
    if not isinstance(rows, list) or not rows:
        raise ValueError('expected nonempty sample rows')
    # Some panels do not record an in-process executable hash.
    for row in rows:
        if row.get('host', {}).get('candidate_sha256', candidate) != candidate:
            raise ValueError('sample candidate differs from restored executable')
    receipt = dict(artifact=name, run=run, commit=commit, client=path, candidate_sha256=candidate,
                   samples_sha256=hashlib.sha256(samples).hexdigest())
    with (root / 'client.json').open('x') as output:
        print(json.dumps(receipt, sort_keys=True), file=output)


def verify(samples, run, commit, producer):
    # Never open a path supplied by an artifact.
    with samples.with_name('client.json').open('rb') as stream:
        data = stream.read(4097)
    if len(data) > 4096:
        raise ValueError('oversized client receipt')
    receipt = json.loads(data)
    if (receipt['artifact'], receipt['run'], receipt['commit']) != (samples.parent.name, run, commit):
        raise ValueError('wrong replica, run or commit')
    require_client(receipt['client'], receipt['candidate_sha256'], producer)
    if receipt['samples_sha256'] != sha256(samples):
        raise ValueError('sample bytes differ from receipt')
    return receipt['candidate_sha256']


if __name__ == '__main__':
    record(Path.cwd(), Path(os.environ['FORI']), Path('crates/fori'), os.environ['SAMPLE_NAME'],
           os.environ['GITHUB_RUN_ID'], os.environ['GITHUB_SHA'], os.environ['PRODUCER'])
