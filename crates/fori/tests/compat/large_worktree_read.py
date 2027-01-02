"""Compare stat-dirty large files without requiring a large resident buffer."""
import os
from pathlib import Path
import subprocess as sp
from tempfile import TemporaryDirectory


def main():
    upstream, candidate = os.environ['FORI_GIT'], os.environ['FORI']
    with TemporaryDirectory(prefix='large-worktree-read-') as tmp:
        repo = Path(tmp)
        git = [upstream, '-C', repo]
        sp.run([*git, 'init', '-q', '-b', 'main'], check=True)
        file = repo / 'large'
        size = 17 * 1024 * 1024
        with file.open('wb') as data:
            data.truncate(size)
        sp.run([*git, 'add', 'large'], check=True)
        sp.run([*git, '-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
                'commit', '-qm', 'root'], check=True)
        sp.run([*git, 'read-tree', '--empty'], check=True)
        sp.run([*git, 'read-tree', 'HEAD'], check=True)
        for changed in (False, True):
            if changed:
                with file.open('r+b') as data:
                    data.seek(size - 1)
                    data.write(b'x')
            for args in [('status', '--porcelain'), ('diff', '--name-only')]:
                expected = sp.check_output([*git, '--no-optional-locks', *args])
                actual = sp.check_output([candidate, '-C', repo, '--no-optional-locks', *args])
                assert actual == expected and bool(actual) == changed, (args, expected, actual)
        extra = repo / 'untracked'
        with extra.open('wb') as data:
            data.truncate(size + 1)
        sp.run([candidate, '-C', repo, 'add', 'large', 'untracked'], check=True)
        for name in ('large', 'untracked'):
            oid = sp.check_output([*git, 'hash-object', name]).strip()
            staged = sp.check_output([*git, 'ls-files', '--stage', '--', name]).split()
            assert staged[1] == oid, (name, staged, oid)
        print('large-file status, name-only diff, and add match')


if __name__ == '__main__':
    main()
