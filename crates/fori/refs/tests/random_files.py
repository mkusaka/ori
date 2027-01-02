#!/usr/bin/env python3
"""Compare Git-only and alternating Git/fori files-reference histories."""
import argparse
import collections
import os
from pathlib import Path
import random
import shutil
import subprocess
import tempfile


ENV = dict(os.environ, LC_ALL='C', TZ='UTC', GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM='1',
           GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.org',
           GIT_COMMITTER_NAME='Test', GIT_COMMITTER_EMAIL='test@example.org')


def run(exe, repo, args, data=None, step=0):
    stamp = f'{1700000000 + step} +0000'
    return subprocess.run([exe, *args], cwd=repo, input=data, capture_output=True, timeout=90,
                          env=dict(ENV, GIT_AUTHOR_DATE=stamp, GIT_COMMITTER_DATE=stamp))


def state(git, repo):
    config = run(git, repo, ['config', '--local', '--get-regexp', r'^branch\.']).stdout
    refs = run(git, repo, ['for-each-ref', '--format=%(refname) %(objectname) %(symref)'])
    logs = tuple((p.relative_to(repo / '.git/logs'), p.read_bytes())
                 for p in sorted((repo / '.git/logs').rglob('*')) if p.is_file())
    return (refs.returncode, refs.stdout, (repo / '.git/HEAD').read_bytes(), logs, config)


def steps(git, fori, repo, peer, seed):
    rng = random.Random(seed)
    def setup(args, data=None, step=0):
        result = run(git, repo, args, data, step)
        if result.returncode:
            raise RuntimeError((args, result.returncode, result.stderr))
        return result.stdout

    setup(['init', '-q', '-b', 'main', '--ref-format=files', '--object-format=' + rng.choice(['sha1', 'sha256'])])
    setup(['config', 'maintenance.auto', 'false'])
    # Keep the same random draw order as the reftable comparison.
    for modes, chance in [([256, 1024, 4096], .4), ([1, 3, 50], .2)]:
        if rng.random() < chance:
            rng.choice(modes)
    rng.random()
    if rng.random() < .3:
        setup(['config', 'core.logAllRefUpdates', 'always'])
    for i in range(4):
        (repo / 'f').write_text(str(i))
        setup(['add', 'f']); setup(['commit', '-qm', f'c{i}'], step=i)
    ids = setup(['rev-list', 'HEAD']).decode().split()
    count = rng.choice([0, 30, 400, 2000])
    name_at = lambda i: f'refs/heads/p{i % 7}/b{i:05d}'
    setup(['update-ref', '--stdin'], ''.join(f'create {name_at(i)} {rng.choice(ids)}\n' for i in range(count)).encode())
    if seed % 2 == 0:
        setup(['pack-refs', '--all'])
    shutil.copytree(repo, peer, symlinks=True)
    rng.random()

    def name():
        if rng.random() < .35 and count:
            return name_at(rng.randrange(count))
        return rng.choice(['refs/heads/x', 'refs/heads/x/y', f'refs/heads/new{rng.randrange(6)}',
                           f'refs/tags/t{rng.randrange(6)}', 'refs/heads/p1', 'refs/notes/n', 'refs/heads/main'])

    for step in range(rng.randint(8, 30)):
        p = rng.random()
        oid = lambda: rng.choice(ids)
        data = None
        if p < .3:
            args = ['update-ref', '-m', f'm{step}', name(), oid()]
        elif p < .45:
            args = ['update-ref', '--stdin'] + (['--create-reflog'] if rng.random() < .3 else [])
            rows = {}
            for _ in range(rng.choice([1, 3, 40])):
                rows[name()] = rng.choice(['update {} ' + oid(), 'delete {}', 'create {} ' + oid(), 'verify {} ' + oid()])
            data = ''.join(pattern.format(key) + '\n' for key, pattern in rows.items()).encode()
        elif p < .53:
            args = ['update-ref', '-d', name()]
        elif p < .6:
            args = ['branch', rng.choice(['-m', '-M', '-c', '-C']), name().removeprefix('refs/heads/'),
                    name().removeprefix('refs/heads/')]
        elif p < .66:
            args = ['branch', '-D', name().removeprefix('refs/heads/')]
        elif p < .72:
            args = ['symbolic-ref', rng.choice(['refs/heads/sym', 'refs/heads/x']), name()]
        elif p < .8:
            args = ['commit', '-q', '--allow-empty', '-m', f's{step}']
        elif p < .88:
            args = ['pack-refs', '--all' if p < .84 else '--auto']
        elif p < .91:
            args = ['reflog', 'expire', '--expire=all', name()]
        elif p < .94:
            args = ['reflog', 'delete', 'HEAD@{%d}' % rng.randrange(3)]
        elif p < .97:
            args = ['tag', '-f', f'z{rng.randrange(3)}', oid()]
        else:
            args = ['stash', 'store', '-m', 'w', oid()]
        client = fori if rng.random() < .6 else git
        yield step, client, args, data


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('reference', 'candidate', 'scratch'):
        parser.add_argument(name, type=lambda s: Path(s).resolve())
    parser.add_argument('count', type=int)
    parser.add_argument('first_seed', type=int)
    parser.add_argument('--details', action='store_true')
    a = parser.parse_args()
    tally = collections.Counter()
    for seed in range(a.first_seed, a.first_seed + a.count):
        with tempfile.TemporaryDirectory(dir=a.scratch) as directory:
            root = Path(directory)
            repo, peer = root / 'reference', root / 'mixed'
            repo.mkdir()
            for step, client, args, data in steps(a.reference, a.candidate, repo, peer, seed):
                p = run(a.reference, repo, args, data, 100 + step)
                q = run(client, peer, args, data, 100 + step)
                before, after = state(a.reference, repo), state(a.reference, peer)
                if (p.returncode, p.stdout) != (q.returncode, q.stdout) or before != after:
                    fields = [name for name, x, y in zip(('ref exit', 'refs', 'HEAD', 'logs', 'config'), before, after) if x != y]
                    if p.stdout != q.stdout:
                        fields.append('stdout')
                    print('DIFF', seed, step, client == a.candidate, args, p.returncode, q.returncode, fields,
                          p.stderr[-180:], q.stderr[-180:], flush=True)
                    if a.details:
                        print('input:', data)
                        if 'logs' in fields:
                            logs, candidate = dict(before[3]), dict(after[3])
                            for key in sorted(logs.keys() | candidate.keys()):
                                if logs.get(key) != candidate.get(key):
                                    print(key, logs.get(key), candidate.get(key))
                    tally['differences'] += 1
                    break
                tally['steps'] += 1
            x, y = (run(a.reference, d, ['fsck', '--no-dangling']) for d in (repo, peer))
            if (x.returncode, x.stderr) != (y.returncode, y.stderr):
                tally['integrity differences'] += 1
                print('FSCK', seed, x.stderr, y.stderr, flush=True)
    print(dict(tally))
    return bool(tally['differences'] or tally['integrity differences'])


if __name__ == '__main__':
    raise SystemExit(main())
