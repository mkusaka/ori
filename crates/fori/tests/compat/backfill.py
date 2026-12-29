"""Compare exactly which promised blobs become present, without lazy fetch."""
import argparse
import os
from pathlib import Path
import subprocess
import tempfile
from run import KINDS


def check(kind, git, fori):
    algo, refs = kind.split('-')
    with tempfile.TemporaryDirectory(prefix='backfill-') as tmp:
        home = Path(tmp).resolve()
        source = home / 'source'
        source.mkdir()
        env = dict(HOME=str(home), LC_ALL='C', GIT_CONFIG_GLOBAL='/dev/null',
                   GIT_CONFIG_NOSYSTEM='1', GIT_NO_LAZY_FETCH='1',
                   GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='tester@example.org',
                   GIT_COMMITTER_NAME='Test', GIT_COMMITTER_EMAIL='tester@example.org',
                   GIT_DEFAULT_REF_FORMAT=refs, GIT_DEFAULT_HASH=algo,
                   PATH=str(git.parent) + os.pathsep + os.environ['PATH'])

        def run(cwd, *args, binary=git, data=None):
            command_env = env.copy()
            if args[0] == 'backfill':
                command_env.pop('GIT_NO_LAZY_FETCH')
            p = subprocess.run([binary, *args], env=command_env, cwd=cwd, input=data, capture_output=True, timeout=45)
            if p.returncode:
                raise RuntimeError((kind, args, p.returncode, p.stderr))
            return p.stdout

        run(source, 'init', '-q', '-b', 'main', '--object-format=' + algo, '--ref-format=' + refs)
        run(source, 'config', 'uploadpack.allowFilter', 'true')
        run(source, 'config', 'uploadpack.allowAnySHA1InWant', 'true')
        for name in ('one', 'two'):
            (source / name).mkdir()
        for n in range(4):
            for name in ('one', 'two'):
                (source / name / 'file').write_text(f'{name}-{n}\n')
            run(source, 'add', '.')
            run(source, 'commit', '-qm', f'step {n}')

        def exercise(binary, dest):
            run(home, 'clone', '--no-checkout', '--filter=blob:none', '--ref-format=' + refs,
                source.as_uri(), dest)

            def missing():
                lines = run(dest, 'rev-list', '--objects', '--missing=print', 'HEAD').splitlines()
                return sorted(line for line in lines if line.startswith(b'?'))

            result = [missing()]
            for args in [('--no-include-edges', 'HEAD~2..HEAD', '--', 'one'),
                         ('--stdin', '--', 'two'), ('HEAD~2..HEAD', '--', 'two'), ('--all',), ()]:
                data = b'HEAD\n^HEAD~1\n' if '--stdin' in args else None
                run(dest, 'backfill', *args, binary=binary, data=data)
                result.append(missing())
                assert not list((dest / '.git/objects/pack').glob('*.keep'))
            return result

        expected = exercise(git, home / 'git')
        assert len(expected[0]) == 8 and not expected[-1]
        actual = exercise(fori, home / 'fori')
        assert actual == expected, (kind, actual, expected)
        print(kind, 'missing:', list(map(len, actual)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--upstream', required=True, type=Path)
    parser.add_argument('--fori', required=True, type=Path)
    parser.add_argument('--kind', choices=KINDS, action='append')
    args = parser.parse_args()
    for k in args.kind or KINDS:
        check(k, args.upstream.resolve(), args.fori.resolve())
