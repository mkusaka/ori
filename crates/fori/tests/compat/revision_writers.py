"""Compatibility-format repositories must refuse writers before consuming stdin."""
import argparse
import os
from pathlib import Path
import re
import subprocess
import tempfile


def snapshot(root):
    def entry(path):
        stat = path.lstat()
        data = os.readlink(path) if path.is_symlink() else path.read_bytes() if path.is_file() else None
        return stat.st_mode, stat.st_ino, stat.st_mtime_ns, data
    return {path.relative_to(root): entry(path) for path in [root, *root.rglob('*')]}


def check(git, fori, algo, refs, bare):
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        repo = root / 'repo'
        env = {'HOME': directory, 'PATH': os.environ['PATH'], 'LC_ALL': 'C', 'GIT_CONFIG_NOSYSTEM': '1'}
        init = ['init', '-q'] + (['--bare'] if bare else [])
        subprocess.run([git, *init, '--object-format=' + algo, '--ref-format=' + refs, repo], env=env, check=True)
        for key, value in [('core.repositoryformatversion', '1'), ('extensions.compatObjectFormat',
                                                                   'sha256' if algo == 'sha1' else 'sha1')]:
            subprocess.run([git, 'config', key, value], cwd=repo, env=env, check=True)
        if not bare:
            (repo / 'file').write_bytes(b'initial\n')
            subprocess.run([git, 'add', 'file'], cwd=repo, env=env, check=True)
            subprocess.run([git, '-c', 'user.name=Test', '-c', 'user.email=test@example.org',
                            'commit', '-qm', 'initial'], cwd=repo, env=env, check=True)
            (repo / 'file').write_bytes(b'worktree\n')
            assert (repo / '.git/objects/loose-object-idx').is_file()
        template = root / 'template'
        template.mkdir()
        (template / 'marker').write_bytes(b'must not be installed\n')
        source = root / 'source'
        subprocess.run([git, 'init', '-q', '--bare', source], env=env, check=True)
        bad_template = root / 'bad-template'
        bad_template.mkdir()
        admin = '.' if bare else '.git'
        (bad_template / 'config').write_bytes((repo / admin / 'config').read_bytes())
        commands = []
        for name in ('init', 'init-db'):
            commands.extend([[name, *init[1:]], [name, *init[1:], '--template=../template', '../repo'],
                             [name, '--separate-git-dir=' + admin, '../new'],
                             [name, '--template=../bad-template', '../new'],
                             [name, '--bare'] if not bare else [name]])
            if not bare:
                commands.append([name, '--separate-git-dir=../moved', '.'])
        commands.extend([['clone', '../source', '../repo'],
                         ['clone', '--separate-git-dir=' + admin, '../source', '../new'],
                         ['clone', '--template=../bad-template', '../source', '../new']])
        if not bare:
            linked = root / 'linked'
            linked.mkdir()
            (linked / '.git').write_bytes(b'gitdir: ../repo/.git\n')
            commands.extend([['init', '--bare', '../linked'], ['init-db', '--bare', '../linked'],
                             ['init', '--separate-git-dir=.', '../new'],
                             ['init-db', '--separate-git-dir=.', '../new'],
                             ['clone', '--separate-git-dir=.', '../source', '../new']])
            registry = (Path(__file__).resolve().parents[2] / 'commands/src/lib.rs').read_text()
            drivers = re.findall(r'^    \(b"([\w-]+)", (.*)\),$', registry, re.M)
            assert len(drivers) > 100
            commands.extend([name] for name, driver in drivers if not driver.endswith(', Nothing')
                            and name not in ('rev-parse', 'cat-file'))
            commands.extend([['hash-object', '-w', '--stdin'], ['update-ref', '--stdin'],
                             ['update-index', '--add', '--stdin'], ['index-pack', '--stdin'],
                             ['config', 'test.write', 'true'], ['add', 'file'], ['commit', '-F', '-'],
                             ['fast-import'], ['apply', '-'], ['repack', '-ad'],
                             ['log', '--output=../out'], ['cat-file', '--filters', 'HEAD:file'],
                             ['-c', 'alias.write=update-ref --stdin', 'write'],
                             ['replace', '-d', 'HEAD'], ['reset', '--hard', 'HEAD']])
        before = snapshot(root)
        failures = []
        with tempfile.TemporaryFile() as stream:
            stream.write(b'file\n')
            for args in commands:
                stream.seek(0)
                p = subprocess.run([fori, *args], cwd=repo, stdin=stream, capture_output=True, env=env, timeout=10)
                after = snapshot(root)
                reason = b'not an empty directory' if args == ['clone', '../source', '../repo'] else b'extension'
                if p.returncode != 128 or reason not in p.stderr or stream.tell() or after != before:
                    failures.append((args, p.returncode, p.stderr[:120], stream.tell(), before != after))
                    if after != before:
                        break
        print(algo, refs, 'bare' if bare else 'worktree', len(commands), 'probes; failures:', failures)
        return not failures


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--upstream', type=Path, required=True)
    parser.add_argument('--fori', type=Path, required=True)
    kinds = [f'{algo}-{refs}' for algo in ('sha1', 'sha256') for refs in ('files', 'reftable')]
    parser.add_argument('--kind', choices=kinds)
    args = parser.parse_args()
    results = [check(args.upstream.resolve(), args.fori.resolve(), *kind.split('-'), bare)
               for kind in ([args.kind] if args.kind else kinds) for bare in (False, True)]
    raise SystemExit(not all(results))
