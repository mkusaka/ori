"""Compare helper advertisements and annotated tag selection without a fallback client."""
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile


def serve(mode):
    home = Path(os.environ['HOME'])
    assert input() == 'capabilities'
    print('fetch\npush\noption')
    if mode in ('format', 'unknown-format'):
        print('object-format')
    print(flush=True)
    with (home / 'seen').open('a') as log:
        while command := input():
            print(command, file=log, flush=True)
            if command.startswith('option '):
                print('ok', flush=True)
            elif command in ('list', 'list for-push'):
                if mode == 'format':
                    print(':object-format sha1')
                if mode == 'unknown-format':
                    print(':object-format unknown')
                if mode == 'keyword':
                    print(':future enabled')
                suffix = ' future other' if mode == 'attribute' else ''
                if command == 'list':
                    print('@refs/heads/main HEAD' + suffix)
                tip, tag = (home / 'ids').read_text().splitlines()
                if mode == 'unchanged':
                    suffix = ' future unchanged other'
                print(tip, 'refs/heads/main' + suffix)
                if mode == 'tags':
                    print(tag, 'refs/tags/v1')
                    print(tip, 'refs/tags/v1^{}')
                print(flush=True)
            elif command.startswith('fetch '):
                while row := input():
                    print(row, file=log, flush=True)
                shutil.copytree(home / 'src/.git/objects', Path(os.environ['GIT_DIR']) / 'objects', dirs_exist_ok=True)
                print(flush=True)
            else:
                raise AssertionError('unexpected helper command')


def check(root, client):
    git = os.environ['FORI_GIT']
    env = dict(HOME=str(root), PATH=str(root) + ':' + os.environ['PATH'], LC_ALL='C', GIT_CONFIG_NOSYSTEM='1',
               GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid', GIT_COMMITTER_NAME='Test',
               GIT_COMMITTER_EMAIL='test@example.invalid', DRIVER=str(Path(__file__).resolve()))
    helper = root / 'git-remote-sample'
    helper.write_text('#!/bin/sh\nexec python3 "$DRIVER" --serve "$2"\n')
    helper.chmod(0o700)

    def run(*args):
        return subprocess.check_output([git, *args], env=env, cwd=root, stderr=subprocess.PIPE, timeout=10)

    run('init', '-qb', 'main', 'src')
    run('-C', 'src', 'commit', '--allow-empty', '-qm', 'initial')
    run('-C', 'src', 'tag', '-a', 'v1', '-m', 'release')
    ids = run('-C', 'src', 'rev-parse', 'main', 'refs/tags/v1')
    (root / 'ids').write_bytes(ids)
    cases = {
        'attributes': ['ls-remote', '--symref', 'sample::attribute'],
        'keyword': ['ls-remote', 'sample::keyword'],
        'format': ['ls-remote', 'sample::format'],
        'tags': ['ls-remote', '--tags', 'sample::tags'],
        'refs-only': ['ls-remote', '--refs', 'sample::tags'],
        'clone': ['clone', '-q', 'sample::tags', 'copy'],
        'follow-tags': ['-C', 'copy', 'fetch', '-q', 'sample::tags', 'main:refs/heads/main'],
        'push-list': ['-C', 'src', 'push', '-q', 'sample::attribute', 'main'],
        'unknown-format': ['clone', 'sample::unknown-format', 'bad'],
        'unchanged': ['clone', 'sample::unchanged', 'bad'],
    }
    for label, args in cases.items():
        outputs = []
        for exe in (git, client):
            seen = root / 'seen'
            if label == 'follow-tags':
                run('init', '-qb', 'start', 'copy')
            seen.write_text('')
            r = subprocess.run([exe, '-c', 'protocol.sample.allow=always', *args], env=env, cwd=root,
                               capture_output=True, timeout=10)
            log = seen.read_text().splitlines()
            outputs.append(r.stdout)
            if label in ('unknown-format', 'unchanged'):
                assert r.returncode == 128 and not (root / 'bad').exists(), (label, r.returncode)
                assert 'list' in log and not any(row.startswith('fetch ') for row in log)
                continue
            assert r.returncode == 0, (label, r.returncode, r.stderr[:180])
            if label == 'format':
                assert log.index('option object-format true') < log.index('list')
            if label == 'push-list':
                assert 'list for-push' in log and not any(row.startswith('push ') for row in log)
            if label in ('clone', 'follow-tags'):
                tip = 'HEAD' if label == 'clone' else 'refs/heads/main'
                assert run('-C', 'copy', 'rev-parse', tip, 'refs/tags/v1') == ids
                assert not any('^{}' in row for row in log)
                run('-C', 'copy', 'fsck', '--strict')
                shutil.rmtree(root / 'copy')
        assert outputs[0] == outputs[1], label
        if label == 'tags':
            assert b'refs/tags/v1^{}' in outputs[0]
        print(label, 'paired', flush=True)


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(sys.argv[2])
    else:
        with tempfile.TemporaryDirectory() as tmp:
            check(Path(tmp), Path(sys.argv[1]).resolve())
