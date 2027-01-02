"""Seeded Git differential: compare actual output, index, commits and worktree bytes."""
import argparse
from collections import Counter
import os
from pathlib import Path
import random
import shutil
import subprocess as sp
from tempfile import TemporaryDirectory
import unicodedata


COMMANDS = ('status --porcelain -uall', 'diff --name-status', 'ls-files -md', 'ls-files -o --exclude-standard',
            'grep --untracked -l changed', 'add', 'restore', 'checkout -q HEAD', 'reset -q HEAD',
            'commit -qm partial', 'stash push -q', 'rm -qf -r', 'clean -qfd')
TRACKED = ['Dir/a', 'Dir/a.b', 'Dir/sub/b', 'Dir/sub/c', 'Dir/caf\u00e9', 'sibling/a', 'Dir-x/a', 'root']


def write(repo, name, data):
    path = repo/name
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)


def state(repo, git, cmd, client):
    p = sp.run([client, *cmd], cwd=repo, capture_output=True)
    files = {}
    for base, dirs, names in os.walk(repo):
        if Path(base) == repo:
            dirs.remove('.git')
        for name in dirs + names:
            path = Path(base)/name
            files[str(path.relative_to(repo))] = (os.readlink(path) if path.is_symlink() else
                                                 None if path.is_dir() else path.read_bytes())
    index = sp.check_output([git, 'ls-files', '-sz'], cwd=repo)
    refs = sp.check_output([git, 'for-each-ref', '--format=%(refname) %(objectname)'], cwd=repo)
    return p.returncode, p.stdout, p.stderr, index, refs, files


def operands(rng, i):
    names = rng.sample(TRACKED, rng.randint(2, 5))
    return [names, ['Dir', names[0]], [names[1], names[0], names[1]],
            [rng.choice(['dir/a', 'DIR/Sub/b', 'Dir/A', 'Dir/SUB']), names[0]],
            [unicodedata.normalize('NFD', TRACKED[4]), names[1]], ['missing', names[0]],
            [':(literal)'+names[1], ':(top)'+names[0]], ['Dir', ':(exclude)Dir/sub', 'sibling/a'],
            [':(glob)Dir/**/b', ':(glob)Dir/a*'], [':(icase)dir/A', names[1]],
            ['Dir/sub/', names[0]], ['Dir/sub/b', 'Dir/a', 'sibling'], ['*/a', names[0]],
            ['Dir/new', 'untracked', names[1]], [':(attr:mark)Dir', names[0]]][i % 15]


def run(root, git, fori, rounds):
    seed = root/'seed'
    seed.mkdir()

    def setup(*args):
        sp.run([git, *args], cwd=seed, check=True, capture_output=True)

    setup('init', '-qb', 'main')
    setup('config', 'core.precomposeunicode', 'true')
    setup('config', 'gc.auto', '0')
    for name in TRACKED:
        write(seed, name, b'initial\n')
    write(seed, '.gitattributes', b'Dir/a* mark\n')
    setup('add', '.')
    setup('commit', '-qm', 'base')
    rng = random.Random(31572)
    failures = Counter()
    total = 0
    for fold in ('false', 'true'):
        setup('config', 'core.ignorecase', fold)
        for i in range(rounds):
            for j, command in enumerate(COMMANDS):
                args = operands(rng, i+j)
                edits = rng.sample(TRACKED, rng.randint(2, 5))
                # Exercise partial publication, not the empty-commit status fallback.
                if command.startswith('commit'):
                    edits.append('Dir/a')
                    args.append('Dir/a')
                # Attribute grep reads tracked candidates; attribute stash requires a clean index.
                attribute = args[0].startswith(':(attr:')
                words = command.split()
                if attribute and words[0] == 'grep':
                    words.remove('--untracked')
                cmd = [*words, '--', *args]
                victim = rng.choice(['Dir/sub/b', 'Dir/a.b', 'sibling/a'])
                answers = []
                for exe in (git, fori):
                    repo = root/'trial'
                    shutil.copytree(seed, repo)
                    if not (attribute and words[0] == 'stash'):
                        write(repo, 'root', b'staged\n')
                        sp.run([git, 'add', 'root'], cwd=repo, check=True)
                    for path in edits + ['Dir/new', 'untracked/x', 'sibling/new']:
                        write(repo, path, b'changed '+path.encode()+b'\n')
                    (repo/victim).unlink()
                    # Populated directory replacements are unsupported by several writers.
                    if i % 3 == 1 and words[0] in ('status', 'diff', 'ls-files', 'grep', 'add', 'reset', 'rm'):
                        write(repo, victim+'/child', b'changed child\n')
                    elif i % 3 == 2:
                        (repo/victim).symlink_to('../root')
                    answers.append(state(repo, git, cmd, exe))
                    shutil.rmtree(repo)
                total += 1
                a, b = answers
                if a != b:
                    fields = tuple(k for k, (x, y) in enumerate(zip(a, b)) if x != y)
                    key = command, fields
                    if not failures[key]:
                        print('mismatch', fold, i, cmd, fields, a[:3], b[:3], flush=True)
                    failures[key] += 1
        print(fold, total, 'cumulative comparisons', failures, flush=True)
    assert not failures, failures


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--git', type=Path, required=True)
    parser.add_argument('--fori', type=Path, required=True)
    parser.add_argument('--rounds', type=int, default=80)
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
