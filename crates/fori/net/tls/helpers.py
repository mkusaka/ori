"""Exercise explicit remote helpers with unwrapped clients and tiny repositories."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile


def run(*args, exe=None, fail=False):
    result = subprocess.run([exe or git, *args], cwd=root, env=env, capture_output=True, timeout=15)
    assert result.returncode == (128 if fail else 0), (args, result.returncode, result.stderr[:250])
    return result.stderr if fail else result.stdout


def client(*args, fail=False):
    return run('-c', 'protocol.sample.allow=always', *args, exe=cli, fail=fail)


if __name__ == '__main__':
    cli = Path(sys.argv[1]).resolve()
    git = os.environ['FORI_GIT']
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        env = dict(PATH=tmp + ':' + str(Path(git).parent) + ':' + os.environ['PATH'], HOME=tmp,
                   LC_ALL='C', GIT_CONFIG_NOSYSTEM='1', GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid',
                   GIT_COMMITTER_NAME='Test', GIT_COMMITTER_EMAIL='test@example.invalid', SRC=str(root / 'source'))
        run('init', '-q', '-b', 'main', 'source')
        (root / 'source/a').write_text('one\n')
        run('-C', 'source', 'add', 'a')
        run('-C', 'source', 'commit', '-qm', 'one')
        program = root / 'git-remote-sample'
        program.write_text('''#!/bin/sh
set -eu
read -r cmd && test "$cmd" = capabilities || exit 1
echo "$1 $2" >>"$HOME/seen"
case "$2" in
  wire)
    printf 'connect\\n\\n'
    read -r cmd
    printf '\\n'
    case "$cmd" in
      'connect git-upload-pack') exec git-upload-pack "$SRC";;
      'connect git-receive-pack') exec git-receive-pack "$SRC";;
    esac;;
  bad) printf '*unknown\\nconnect\\n\\n';;
  marks) printf 'import\\n*export-marks %s/guard\\n\\n' "$HOME";;
  mapped) printf 'import\\nrefspec refs/heads/*:refs/heads/*\\n\\n';;
  export|reject)
    printf 'export\\nrefspec refs/heads/*:refs/internal/*\\nno-private-update\\n\\n'
    read -r cmd && test "$cmd" = 'list for-push' || exit 1
    printf '\\n'
    read -r cmd || exit 1
    test -n "$cmd" || exit 0
    test "$cmd" = export || exit 1
    while IFS= read -r line; do
      printf '%s\\n' "$line" >>"$HOME/exported"
      test "$line" != done || break
    done
    if test "$2" = reject; then printf 'error refs/heads/new rejected\\n\\n'; else printf 'ok refs/heads/new\\n\\n'; fi
    read -r end && test -z "$end" || exit 1;;
  *)
    printf 'import\\n\\n'
    read -r cmd && test "$cmd" = list || exit 1
    printf '? refs/heads/main\\n@refs/heads/main HEAD\\n\\n'
    read -r cmd || exit 1
    test -n "$cmd" || exit 0
    test "$cmd" = 'import refs/heads/main' || exit 1
    echo "$2" >>"$HOME/imports"
    read -r end && test -z "$end" || exit 1
    case "$2" in
      cut) printf 'feature done\\n';;
      feature) printf 'feature export-marks=%s/guard\\nfeature done\\ndone\\n' "$HOME";;
      *) cat "$HOME/stream";;
    esac;;
esac
''')
        program.chmod(0o700)
        guard = root / 'guard'
        guard.write_bytes(b'unchanged')
        refusals = {
            'ungranted': 'sample::wire',
            'mandatory': 'sample::bad',
            'marks-path': 'sample::marks',
            'marks-feature': 'sample::feature',
            'mapped-heads': 'sample::mapped',
            'truncated': 'sample::cut',
            'export-only': 'sample::export',
        }
        for reason, url in refusals.items():
            if reason == 'ungranted':
                run('clone', url, 'failed', exe=cli, fail=True)
                assert not (root / 'seen').exists()
            else:
                client('clone', url, 'failed', fail=True)
            assert not (root / 'failed').exists()
            assert guard.read_bytes() == b'unchanged'
            print('refused', reason, flush=True)
        (root / 'imports').write_bytes(b'')
        cases = {
            'connect': 'sample::wire',
            'import': 'sample::snapshot',
        }
        for label, url in cases.items():
            (root / 'stream').write_bytes(run('-C', 'source', 'fast-export', '--use-done-feature', 'main', exe=cli))
            tip = run('-C', 'source', 'rev-parse', 'HEAD').strip()
            if label == 'import':
                # A list-only operation must not import to replace the advertised unknown IDs.
                before = (root / 'imports').read_bytes()
                expected = run('-c', 'protocol.sample.allow=always', 'ls-remote', url)
                assert expected == b'0'*40 + b'\trefs/heads/main\n' + b'0'*40 + b'\tHEAD\n'
                assert client('ls-remote', url) == expected
                assert (root / 'imports').read_bytes() == before
            else:
                assert tip in client('ls-remote', url)
            client('clone', url, label)
            assert run('-C', label, 'rev-parse', 'HEAD').strip() == tip
            assert (root / label / 'a').read_bytes() == (root / 'source/a').read_bytes()
            (root / 'source/a').write_text(label + '\n')
            run('-C', 'source', 'commit', '-qam', label)
            (root / 'stream').write_bytes(run('-C', 'source', 'fast-export', '--use-done-feature', 'main', exe=cli))
            client('-C', label, 'fetch', 'origin')
            assert run('-C', label, 'rev-parse', 'origin/main') == run('-C', 'source', 'rev-parse', 'HEAD')
            run('-C', label, 'fsck', '--strict')
            print(label, 'ls-remote, clone, fetch and fsck passed', flush=True)
        assert (root / 'imports').read_text().splitlines().count('snapshot') == 2
        seen = (root / 'seen').read_text().splitlines()
        for address in ('wire', 'snapshot'):
            assert f'sample::{address} {address}' in seen and seen.count(f'origin {address}') == 2
        pushes = {
            'connect': ['push', 'origin', 'HEAD:refs/heads/new'],
            'export': ['push', 'sample::export', 'HEAD:refs/heads/new'],
            'preview': ['push', '--dry-run', 'sample::export', 'HEAD:refs/heads/new'],
            'reject': ['push', 'sample::reject', 'HEAD:refs/heads/new'],
        }
        client('-C', 'connect', *pushes['connect'])
        assert run('-C', 'connect', 'rev-parse', 'HEAD') == run('-C', 'source', 'rev-parse', 'new')
        print('connect push verified; ungranted, mandatory, truncated and export-only clones refused')
        client('-C', 'connect', *pushes['export'])
        run('init', '-q', '--bare', 'sink')
        exported = (root / 'exported').read_bytes()
        assert exported.startswith(b'feature done\n') and exported.endswith(b'done\n')
        subprocess.run([cli, '-C', 'sink', 'fast-import', '--quiet', '--done'], cwd=root, env=env,
                       input=exported, check=True, timeout=10)
        assert run('-C', 'sink', 'rev-parse', 'new') == run('-C', 'connect', 'rev-parse', 'HEAD')
        run('-C', 'sink', 'fsck', '--strict')
        (root / 'exported').unlink()
        client('-C', 'connect', *pushes['preview'])
        assert not (root / 'exported').exists()
        rejected = subprocess.run([cli, '-c', 'protocol.sample.allow=always', '-C', 'connect',
                                   *pushes['reject']], cwd=root, env=env,
                                  capture_output=True, timeout=15)
        assert rejected.returncode == 1 and b'rejected' in rejected.stderr
        print('export push stream re-imported with matching tip; dry run sent no export; rejection returned 1')

        ssh = root / 'ssh'
        ssh.write_text('''#!/bin/sh
case "$2" in
    "git-upload-archive 'project'") exec git-upload-archive "$SRC";;
esac
printf '000eversion 2\\n000'
''')
        ssh.chmod(0o700)
        env.update(GIT_SSH=str(ssh), GIT_SSH_VARIANT='ssh')
        run('-C', 'source', 'tag', 'v1')
        run('clone', '-q', 'source', 'parent')
        run('-C', 'parent', '-c', 'protocol.file.allow=always', 'submodule', 'add', '-q', str(root / 'source'), 'child')
        run('-C', 'parent', 'commit', '-qm', 'child')
        checks = {
            'ssh-archive': ['archive', '--remote=alias:project', 'HEAD'],
            'cut-greeting': ['clone', 'alias:cut', 'broken'],
            'tag': ['clone', '--branch', 'v1', 'source', 'tag'],
            'recursive': ['-c', 'protocol.file.allow=always', 'clone', '--recurse-submodules', 'parent', 'recursive'],
            'bad-version': ['-C', 'source', 'bundle', 'create', '../bad.bundle', '--version=3', 'main'],
            'missing-archive': ['archive', '--remote=alias:project', 'absent'],
        }
        for key, args in checks.items():
            result = subprocess.run([cli, *args], env=env, cwd=root, capture_output=True, timeout=15)
            if key == 'ssh-archive':
                assert result.returncode == 0 and result.stdout == run('archive', '--remote=source', 'HEAD')
            elif key == 'cut-greeting':
                assert result.returncode == 128 and b'expected flush after capabilities' in result.stderr
                assert not (root / 'broken').exists()
            elif key == 'missing-archive':
                assert result.returncode == 1 and not result.stdout and b'remote: fatal: no such ref: absent' in result.stderr
            elif key == 'bad-version':
                assert result.returncode == 1 and not (root / 'bad.bundle').exists()
            else:
                assert not result.returncode and b'.fori-stage-' not in result.stderr
                assert (b'detached HEAD' if key == 'tag' else b"registered for path 'child'") in result.stderr
        print('SSH archive and truncated greeting, detached advice, recursive progress and misplaced bundle version passed')
