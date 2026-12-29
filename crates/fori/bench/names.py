"""Paired ref listings, then concurrent writers and compactors on one stack."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import os
from pathlib import Path
from statistics import median
import subprocess
import tempfile
import time


def run(repo, tool, *args, data=None, output=subprocess.PIPE, compact=False):
    p = subprocess.run([tool, *args], cwd=repo, input=data, stdout=output,
                       stderr=subprocess.PIPE, timeout=180)
    # Git returns REFTABLE_LOCK_ERROR (-5 modulo 256) directly. fori
    # currently emits a diagnostic and returns error() (-1).
    if compact and ((p.returncode == 251 and not p.stderr) or
                    (p.returncode == 255 and p.stderr.startswith((
                        b'error: unable to compact stack: data is locked',
                        b'error: unable to compact stack: data concurrently modified')))):
        return None
    if p.returncode:
        raise RuntimeError((tool, args, p.returncode, p.stderr[:1024]))
    return p.stdout


def seed(root, git, backend, count, fmt='sha1'):
    repo = root / f'{fmt}-{backend}-{count}'
    run(root, git, 'init', '-q', '--ref-format=' + backend, '--object-format=' + fmt,
        '-b', 'main', repo)
    ids = []
    for msg in ('one', 'two'):
        run(repo, git, 'commit', '--allow-empty', '-qm', msg)
        ids.append(run(repo, git, 'rev-parse', 'HEAD').strip())
    # Use a single batch without generating a separate log per branch.
    run(repo, git, '-c', 'core.logAllRefUpdates=false', 'update-ref', '--stdin',
        data=b''.join(b'create refs/heads/topic-%06d %s\n' % (i, ids[i % 2])
                      for i in range(count - 1)))
    run(repo, git, 'pack-refs', '--all')
    return repo, ids


def listings(root, tools, count, rounds):
    for backend in ('files', 'reftable'):
        repo, _ = seed(root, tools[0], backend, count)
        for cmd in ('for-each-ref', 'show-ref', 'branch'):
            a, b = [run(repo, t, cmd) for t in tools]
            if a != b or len(a.splitlines()) != count:
                raise RuntimeError((backend, cmd, len(a), len(b), a[:100], b[:100]))
            samples = [[], []]
            for i in range(rounds):
                for j in (i % 2, 1 - i % 2):
                    start = time.perf_counter()
                    run(repo, tools[j], cmd, output=subprocess.DEVNULL)
                    samples[j].append(time.perf_counter() - start)
            git, fori = map(median, samples)
            print(f'{backend} {count} {cmd}: Git {git:.5f}s fori {fori:.5f}s ratio {fori/git:.3f}', flush=True)


def contention(root, tools, count, seconds, fmt):
    git, fori = tools
    repo, ids = seed(root, git, 'reftable', count, fmt)
    # Every permitted octet, including non-UTF-8. Slash separates components.
    names = [b'refs/bytes/a' + bytes([n]) + b'b' for n in range(33, 256)
             if n not in b'~^:?*[\\\x7f']
    for i, tool in enumerate(tools):
        run(repo, tool, 'update-ref', '--stdin', '-z', data=b''.join(
            b'create ' + name + b'\0' + ids[i] + b'\0' for name in names[i::2]))
    # Materialize a long history in a files fixture, then import it in one table.
    run(repo, git, 'refs', 'migrate', '--ref-format=files')
    log = repo / '.git/logs/refs/heads/main'
    record = log.read_bytes().splitlines(keepends=True)[-1]
    reverse = ids[1] + b' ' + ids[0] + record[2 * len(ids[0]) + 1:]
    log.write_bytes((reverse + record) * count)
    run(repo, git, 'refs', 'migrate', '--ref-format=reftable')
    expected = run(repo, git, 'reflog', 'show', '--format=%H %gs', 'main')
    if len(expected.splitlines()) != 2 * count:
        raise RuntimeError('short imported log')
    original = run(repo, git, 'for-each-ref', 'refs/bytes/')
    if len(original.splitlines()) != len(names):
        raise RuntimeError('incomplete byte coverage')
    deadline = time.monotonic() + seconds

    def worker(i):
        tool = tools[i]
        ref = 'refs/heads/writer-' + str(i)
        n = busy = 0
        while n == 0 or time.monotonic() < deadline:
            run(repo, tool, '-c', 'reftable.lockTimeout=10000', 'update-ref', '-m',
                f'writer-{i}-{n}', ref, ids[n % 2])
            if run(repo, tool, '-c', 'reftable.lockTimeout=10000', 'pack-refs', '--all', compact=True) is None:
                busy += 1
            n += 1
        if busy == n:
            raise RuntimeError(('no successful compact', tool, n))
        return n, busy

    with ThreadPoolExecutor(2) as pool:
        rounds = list(pool.map(worker, range(2)))
    print(f'{fmt}: {seconds}s, {count} refs, {len(names)} name bytes, {2*count} log records, (attempts, busy) {rounds}', flush=True)
    if run(repo, git, 'show-ref') != run(repo, fori, 'show-ref'):
        raise RuntimeError('different final refs')
    for tool in tools:
        if run(repo, tool, 'reflog', 'show', '--format=%H %gs', 'main') != expected:
            raise RuntimeError('history changed')
        if run(repo, tool, 'for-each-ref', 'refs/bytes/') != original:
            raise RuntimeError('byte names changed')
        for i, (n, _) in enumerate(rounds):
            actual = run(repo, tool, 'reflog', 'show', '--format=%gs', f'writer-{i}')
            if actual.splitlines() != [f'writer-{i}-{j}'.encode() for j in reversed(range(n))]:
                raise RuntimeError(('writer history changed', i, n))
        run(repo, tool, 'refs', 'verify')
    run(repo, git, 'fsck', '--full')


def main():
    p = argparse.ArgumentParser()
    p.add_argument('--upstream', type=Path, required=True)
    p.add_argument('--fori', type=Path, required=True)
    p.add_argument('--tiny', action='store_true')
    args = p.parse_args()
    tools = [args.upstream.resolve(), args.fori.resolve()]
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        for key in list(os.environ):
            if key.startswith('GIT_'):
                del os.environ[key]
        os.environ.update(HOME=tmp, GIT_CONFIG_NOSYSTEM='1', GIT_CONFIG_GLOBAL=os.devnull,
                          LC_ALL='C', GIT_AUTHOR_NAME='A', GIT_COMMITTER_NAME='A',
                          GIT_AUTHOR_EMAIL='a@example.org', GIT_COMMITTER_EMAIL='a@example.org')
        listings(root, tools, 100 if args.tiny else 100_000, 2 if args.tiny else 9)
        for fmt in ('sha1', 'sha256'):
            contention(root, tools, 50 if args.tiny else 10_000, 1 if args.tiny else 180, fmt)


if __name__ == '__main__':
    main()
