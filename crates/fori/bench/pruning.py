"""Warm path selection benchmark. Supply --git, --before and --fori release binaries."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import random
import resource
import statistics
import subprocess as sp
import sys
import tempfile
import time
import zlib

import count


def fixture(git, repo, files, commits=0):
    repo.mkdir()

    def setup(*args, data=b''):
        return sp.check_output([git, '-C', repo, *args], input=data)

    setup('init', '-qb', 'main', '--object-format=sha1')
    for key, value in [('core.ignorecase', 'true'), ('core.precomposeunicode', 'true'),
                       ('gc.auto', '0'), ('pack.threads', '2'), ('index.threads', '2')]:
        setup('config', key, value)
    buf = bytearray()
    for i in range(commits + 1):
        buf.extend(f'commit refs/heads/main\ncommitter A <a@example.org> {1600000000+i} +0000\ndata 4\ntest\n'.encode())
        if not i:
            for j in range(files):
                buf.extend(f'M 100644 inline d{j//100:04}/f{j%100:02}\ndata 128\n'.encode()+f'{j:07}\n'.encode()*16+b'\n')
        else:
            path = 'z' if i % 500 else 'd0000/f00'
            buf.extend(f'M 100644 inline {path}\ndata {len(str(i))}\n{i}\n'.encode())
        buf.extend(b'\n')
    setup('fast-import', '--quiet', data=buf)
    setup('reset', '-q', '--hard')
    assert setup('ls-files', '-z').count(b'\0') == files + bool(commits)
    if commits:
        setup('commit-graph', 'write', '--reachable', '--changed-paths')
        return
    setup('remote', 'add', 'origin', '.')
    setup('update-ref', 'refs/remotes/origin/main', 'HEAD')
    # Populate every fanout, and keep a real duplicate of a pack member.
    buckets = set()
    n = 0
    while len(buckets) < 256:
        body = f'loose {n}'.encode() if n else (repo/'d0000/f00').read_bytes()
        obj = f'blob {len(body)}\0'.encode()+body
        name = hashlib.sha1(obj).hexdigest()
        n += 1
        if n > 1:
            if name[:2] in buckets:
                continue
            buckets.add(name[:2])
        folder = repo/'.git/objects'/name[:2]
        folder.mkdir(exist_ok=True)
        (folder/name[2:]).write_bytes(zlib.compress(obj))
    (repo/'d0000/f00').write_bytes(b'edited\n')
    (repo/'d0000/f02').unlink()
    (repo/'d0000/f0x').write_bytes(b'new\n')
    (repo/'d0001/f99').write_bytes(b'nonmatch\n')
    (repo/'d0399/f00').unlink()


def cpu():
    r = resource.getrusage(resource.RUSAGE_CHILDREN)
    return (r.ru_utime+r.ru_stime)*1000


def measure(clients, repo, label, args):
    def run(exe):
        return sp.check_output([exe, '-C', repo, *args], stderr=sp.PIPE)

    expected = run(clients[-1])
    results = [[] for _ in clients]
    for exe in clients:
        assert run(exe) == expected, (label, exe)
    for i in range(7):
        for k in ([0, 1, 2] if i % 2 == 0 else [2, 1, 0]):
            start_cpu, start = cpu(), time.perf_counter()
            out = run(clients[k])
            results[k].append(((time.perf_counter()-start)*1000, cpu()-start_cpu))
            assert out == expected, (label, k)
    for arm, samples in zip(('before', 'after', 'git'), results):
        medians = [round(statistics.median(v), 2) for v in zip(*samples)]
        print(label, arm, *medians, 'wall/cpu ms', ' '.join('%.1f/%.1f' % v for v in samples), flush=True)


def gates(root, clients, repo, status, batch, files):
    if sys.platform == 'darwin':
        def metadata(exe, args):
            calls = count.darwin([exe, '-C', repo, *args], Path(os.devnull), lambda: None, root,
                                 calls_only=True)['syscalls']
            return sum(calls[k] for k in ('stat', 'fstat', 'lstat', 'fstatat', 'access'))

        for cmd in (status, ['diff', '--stat', '--'], ['ls-files', '-m', '--']):
            counts = [(metadata(exe, cmd+['absent']), metadata(exe, cmd+['d0000/f00'])) for exe in clients]
            print(files, cmd, 'metadata miss/hit before after git', counts, flush=True)
            miss, hit = counts[1]
            if clients[1] != clients[2]:
                assert 0 < hit <= miss+50 and hit < 250, counts
    if clients[1] == clients[2]:
        return
    for n in (1, 1000, 3200):
        log = root/'events'
        log.unlink(missing_ok=True)
        sp.check_output([clients[1], '-C', repo, *status, *batch[:n]], env=dict(os.environ, GIT_TRACE2_EVENT=str(log)))
        events = map(json.loads, log.read_bytes().splitlines())
        comparisons = sum(int(e['value']) for e in events if e.get('key') == 'selection_comparisons')
        limit = 2*files + 8*n*(2*n).bit_length()
        print(files, n, 'selection comparisons', comparisons, 'limit', limit, flush=True)
        assert 0 < comparisons <= limit


def refresh(root, clients, repo, status):
    def check(label, args):
        measure(clients, repo, label, args)
        if sys.platform != 'darwin' or clients[1] == clients[2]:
            return
        result = count.darwin([clients[1], '-C', repo, *args], Path(os.devnull), lambda: None, root, calls_only=True)
        calls = result['syscalls']
        metadata = sum(calls[k] for k in ('stat', 'fstat', 'lstat', 'fstatat', 'access'))
        opens = calls['open'] + calls['openat']
        print(label, 'metadata, opens, bytes read', metadata, opens, result['bytes_read'], flush=True)
        if label == 'rm-dry':
            assert 0 < metadata < 250
        elif label == 'root-glob':
            assert 0 < opens < 100
        else:
            assert 0 < result['bytes_read'] < 16 << 20

    (repo/'new.txt').write_bytes(b'untracked\n')
    check('root-glob', status+[':(glob)*.txt'])
    index = repo/'.git/index'
    stamp = index.stat().st_mtime_ns
    os.utime(index, (1, 1))
    check('rm-dry', ['rm', '-nf', '--', 'd0000/f01'])
    os.utime(index, ns=(stamp, stamp))
    # Git refreshes the other rows, but different sizes already prove these dirty.
    for i in range(5000):
        (repo/f'd{i//100:04}/f{i%100:02}').write_bytes(b'x'*(16 << 20) if i < 4 else b'edit\n')
    check('reset-dirty', ['reset', '-q', '--', 'd0799/f01'])
    check('stash-dirty', ['stash', 'push', '-q', '--', 'd0799/f01'])


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for name in ('--before', '--fori', '--git'):
        p.add_argument(name, type=Path, required=True)
    a = p.parse_args()
    clients = [exe.resolve(strict=True) for exe in (a.before, a.fori, a.git)]
    git = clients[-1]
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        for k in tuple(os.environ):
            if k.startswith(('GIT_', 'DYLD_')):
                del os.environ[k]
        count.bench.A = git
        count.bench.environment(root)
        os.environ['GIT_ALLOW_PROTOCOL'] = 'file'
        if sys.platform == 'darwin':
            sp.run(['cc', '-O2', '-dynamiclib', count.bench.HERE/'darwin.c', '-o', root/'count.dylib'], check=True)
        status = '--no-optional-locks status --porcelain --'.split()
        batch = [f'd{i:04}/f{j:02}' for i in range(40) for j in range(80)]
        random.Random(79).shuffle(batch)
        for files in (40000, 80000):
            repo = root/str(files)
            fixture(git, repo, files)
            gates(root, clients, repo, status, batch, files)
            print('load', os.getloadavg(), flush=True)
            rows = [('file', status+['d0000/f00']), ('dir', status+['d0000']), ('1000', status+batch[:1000]),
                    ('diff', ['diff', '--stat', '--', 'd0000/f00'])]
            if files == 80000:
                rows += [('3200', status+batch), ('add', ['add', '-n', '--', 'd0000/f0?']),
                         ('glob', status+['*/f00']), ('fetch', ['fetch', '--no-auto-maintenance', 'origin', 'main']),
                         ('fsck', ['fsck', '--no-dangling'])]
            for label, args in rows:
                measure(clients, repo, str(files)+'/'+label, args)
            if files == 80000:
                refresh(root, clients, repo, status)
        history = root/'history'
        fixture(git, history, 20000, 5000)
        measure(clients, history, 'log', ['log', '--format=%H', '--', *[f'd0000/f{i:02}' for i in range(100)]])
        print('load', os.getloadavg())


if __name__ == '__main__':
    main()
