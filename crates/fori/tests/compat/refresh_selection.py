"""Compare bounded globs, racy dry runs and whole-index refreshes with Git."""
import argparse
import os
from pathlib import Path
import random
import shutil
import subprocess as sp
from tempfile import TemporaryDirectory

from path_selection import state, write


def run(root, git, fori, rounds):
    seed = root/'seed'
    seed.mkdir()

    def setup(repo, *args):
        return sp.check_output([git, *args], cwd=repo)

    setup(seed, 'init', '-qb', 'main')
    setup(seed, 'config', 'gc.auto', '0')
    setup(seed, 'config', 'core.precomposeunicode', 'true')
    setup(seed, 'config', 'core.safecrlf', 'false')
    dirs = [f'{"A" if i % 2 else "a"}{i:02}' for i in range(36)]
    names = [d+'/leaf.txt' for d in dirs] + ['*.txt/literal', 'Dir/nested/edit', 'Dir/café.txt', 'top.txt']
    for name in names + ['selected', 'touched', 'empty', 'converted']:
        write(seed, name, b'' if name == 'empty' else b'original\n')
        os.utime(seed/name, (100, 100))
    write(seed, '.gitattributes', b'converted text eol=lf\n')
    setup(seed, 'add', '.')
    setup(seed, 'commit', '-qm', 'base')
    rng = random.Random(43167)
    total = 0
    for i in range(rounds):
        setup(seed, 'config', 'core.ignorecase', str(bool(i & 1)).lower())
        setup(seed, 'update-index', '--index-version='+rng.choice(['2', '4']))
        edits = rng.sample(names, rng.randint(2, 9))
        new = [rng.choice(dirs)+'/new.txt', 'Dir/nested/new.txt', '*.txt/new', 'new.txt']
        glob = rng.choice([':(glob)*.txt', ':(glob)*', ':(glob)*/*.txt', ':(glob,icase)a??/*.TXT',
                           ':(glob)[aA]??/l*', ':(glob)Dir/*', ':(glob)?ir/*', ':(glob)**/*.txt', '*/new.txt'])
        paths = [glob] + rng.choice([[], [glob], [':(exclude)A*'], [':(glob)Dir/nested/*']])
        target = rng.choice(['selected', *edits])
        commands = [
            ['--no-optional-locks', 'status', '--porcelain', '-uall', '--', *paths],
            ['ls-files', '-o', '--exclude-standard', '--', *paths],
            ['grep', '--untracked', '-l', 'changed', '--', *paths],
            ['add', '-n', '--', *paths],
            ['rm', '-n', '--', target],
            ['rm', '-nf', *rng.choice([[], ['--cached']]), '--', target],
            ['add', '--', *paths],
            ['reset', *rng.choice([[], ['-q']]), 'HEAD', '--', 'selected'],
            ['stash', 'push', '-q', '--', 'selected'],
        ]
        expected = []
        for client in (git, fori):
            repo = root/'trial'
            shutil.copytree(seed, repo)
            write(repo, 'selected', b'staged\n')
            setup(repo, 'add', 'selected')
            for j, name in enumerate(edits + new + ['selected', 'empty']):
                write(repo, name, b'changed!\n' if j % 3 == 0 else b'changed '+name.encode()+b'\n')
                os.utime(repo/name, (200, 200))
            write(repo, 'converted', b'original\r\n')
            os.utime(repo/'touched', (300, 300))
            # Pin index time before or after the seed mtimes, independent of the wall clock.
            stamp = 50 if i % 4 < 2 else 500
            os.utime(repo/'.git/index', (stamp, stamp))
            for k, cmd in enumerate(commands):
                result = state(repo, git, cmd, client)
                if k in (4, 5):
                    assert (repo/'.git/index').stat().st_mtime == stamp
                if k >= 7:
                    stats = setup(repo, 'ls-files', '--debug', '--', 'touched', 'converted')
                    result += (b'mtime: 300:0' in stats, b'size: 10\t' in stats)
                if len(expected) < len(commands):
                    expected.append(result)
                else:
                    fields = [j for j, (a, b) in enumerate(zip(expected[k], result)) if a != b]
                    assert not fields, (i, cmd, fields, expected[k][:3], result[:3], expected[k][6:], result[6:])
                    total += 1
            shutil.rmtree(repo)
        if i % 32 == 31:
            print(total, 'comparisons passed', flush=True)
    print(total, 'Git comparisons passed')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--git', type=Path, required=True)
    parser.add_argument('--fori', type=Path, required=True)
    parser.add_argument('--rounds', type=int, default=224)
    opts = parser.parse_args()
    with TemporaryDirectory() as tmp:
        for key in tuple(os.environ):
            if key.startswith('GIT_'):
                del os.environ[key]
        os.environ.update(HOME=tmp, GIT_CONFIG_NOSYSTEM='1', LC_ALL='C', GIT_ALLOW_PROTOCOL='file',
                          GIT_AUTHOR_NAME='Test', GIT_COMMITTER_NAME='Test', GIT_AUTHOR_EMAIL='test@example.org',
                          GIT_COMMITTER_EMAIL='test@example.org', GIT_AUTHOR_DATE='2024-01-01T00:00:00Z',
                          GIT_COMMITTER_DATE='2024-01-01T00:00:00Z')
        run(Path(tmp), opts.git.resolve(), opts.fori.resolve(), opts.rounds)
