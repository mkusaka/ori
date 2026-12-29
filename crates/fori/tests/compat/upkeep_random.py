"""Storage equivalence on reproducible randomized repositories (full run in CI)."""
import argparse
import os
from pathlib import Path
from random import Random
import shutil
from tempfile import TemporaryDirectory

from run import Repo
from upkeep_storage import candidate, objects


KINDS = ('sha1-files', 'sha256-reftable', 'sha1-reftable', 'sha256-files')
COMMANDS = (
    ('gc', '--no-detach'),
    ('gc', '--aggressive', '--no-cruft', '--prune=now', '--no-detach'),
    ('repack', '-Ad'),
    ('repack', '--cruft', '-d'),
    ('prune', '--expire=2.weeks.ago'),
    ('prune', '--expire=now'),
)


def fixture(repo, number):
    rand = Random(number)
    git = repo.setup
    git('config', 'gc.autoDetach', 'false')
    for i in range(rand.randrange(3, 9)):
        repo.write('a', rand.randbytes(rand.randrange(12, 4096)))
        repo.write(f'dir/file{rand.randrange(4)}', rand.randbytes(64))
        git('add', '.')
        git('commit', '-qm', f'{number}.{i}')
        if i == 0:
            git('branch', 'base')
            git('tag', '-am', 'annotated', 'v1')
        if i in (0, 2) or rand.randrange(4) == 0:
            git('repack', '-dn')
    repo.write('a', rand.randbytes(20))
    git('stash', 'push', '-q', '-m', 'saved')
    git('worktree', 'add', '-q', '--detach', '../other', 'base')
    repo.write('../other/staged', rand.randbytes(37))
    git('-C', '../other', 'add', 'staged')
    protected = set()
    if number % 3 == 0:
        # Leave a merge in progress, with three unmerged index stages.
        git('switch', '-qc', 'topic', 'base')
        repo.write('a', b'topic\n')
        git('commit', '-qam', 'topic')
        git('switch', '-q', 'main')
        code, _, err = repo.call(repo.git, ['merge', '--no-commit', 'topic'])
        assert code == 1 and git('ls-files', '-u'), err
        # Snapshot the operation root before either tool can prune it (seed 159).
        protected.update(git('rev-list', '--objects', '--no-object-names', 'AUTO_MERGE').splitlines())
    if number % 3 == 1:
        # An alternate with an additional borrowed root, not just a duplicate.
        alternate = Repo(repo.base / 'alternate', repo.git, KINDS[number % len(KINDS)])
        alternate.write('x', rand.randbytes(500))
        alternate.setup('add', '.')
        alternate.setup('commit', '-qm', 'borrowed')
        alternate.setup('repack', '-adn')
        repo.write('.git/objects/info/alternates', os.fsencode(alternate.root / '.git/objects') + b'\n')
        git('branch', 'borrowed', alternate.setup('rev-parse', 'HEAD').strip().decode())
    if number % 5 == 0:
        pack = sorted((repo.root / '.git/objects/pack').glob('*.pack'))[0]
        pack.with_suffix('.keep').write_bytes(b'external owner\n')
    for i in range(rand.randrange(2, 7)):
        blob = git('hash-object', '-w', '--stdin', data=rand.randbytes(100)).strip()
        tree = git('mktree', data=b'100644 blob ' + blob + b'\tname\n').strip()
        commit = git('commit-tree', tree.decode(), '-m', f'orphan {i}').strip()
        for oid in (blob, tree, commit):
            path = repo.root / '.git/objects' / oid[:2].decode() / oid[2:].decode()
            age = 1000000000 if oid != commit or i % 2 else 1900000000
            os.utime(path, (age, age))
    git('fsck', '--full')
    return protected


def trial(base, git, fori, number, commands):
    kind = KINDS[number % len(KINDS)]
    repo = Repo(base, git, kind)
    protected = fixture(repo, number)
    # Keep absolute worktree and alternate paths identical between invocations.
    initial = objects(repo)
    saved = base / 'saved'
    shutil.copytree(repo.root, saved, symlinks=True)
    mismatches = 0
    for command in commands:
        answers = []
        for tool in (git, fori):
            shutil.rmtree(repo.root)
            shutil.copytree(saved, repo.root, symlinks=True)
            candidate(repo, tool, *command)
            if command[0] != 'prune':
                root = repo.root / '.git/objects'
                advertised = (root / 'info/packs').read_bytes().splitlines()
                packs = sorted(b'P ' + os.fsencode(p.name) for p in (root / 'pack').glob('*.pack'))
                assert sorted(filter(None, advertised)) == packs, (number, command, advertised, packs)
            repo.setup('fsck', '--full')
            graph = repo.root / '.git/objects/info/commit-graph'
            if graph.exists():
                repo.setup('commit-graph', 'verify')
            answers.append(objects(repo))
        expected, actual = answers
        if command[0] in ('gc', 'prune'):
            # Require the full AUTO_MERGE closure, not just a subset of allowed extras.
            expected |= protected
        lost, extra = expected - actual, actual - expected
        if lost:
            raise AssertionError((number, kind, command, 'lost', sorted(lost), 'extra', sorted(extra)))
        if extra:
            # Keep the share red, but finish the other independent trials so
            # over-retention cannot obscure a later loss in the same share.
            mismatches += 1
            print(number, kind, *command, 'lost', [], 'extra', sorted(extra), flush=True)
        else:
            print(number, kind, *command, len(initial), '->', len(actual), flush=True)
    return mismatches


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--upstream', type=Path, required=True)
    parser.add_argument('--fori', type=Path, required=True)
    parser.add_argument('--start', type=int, default=0)
    parser.add_argument('--count', type=int, default=1)
    parser.add_argument('--command', type=int, choices=range(len(COMMANDS)), action='append')
    args = parser.parse_args()
    selected = [COMMANDS[i] for i in args.command] if args.command else COMMANDS
    mismatches = 0
    for number in range(args.start, args.start + args.count):
        with TemporaryDirectory() as tmp:
            mismatches += trial(Path(tmp), args.upstream.resolve(), args.fori.resolve(), number, selected)
    if mismatches:
        raise SystemExit(f'{mismatches} retained-object sets differed')


if __name__ == '__main__':
    main()
