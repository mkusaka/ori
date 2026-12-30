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
    (home / 'called').touch()
    if mode == 'aborted':
        print('import\nrefspec *:*', flush=True)
        return
    if mode in ('mapped', 'import', 'invalid-spec'):
        print('import')
        if mode == 'mapped':
            print('refspec *:*')
        elif mode == 'invalid-spec':
            print('refspec not:::valid')
    else:
        print('fetch\npush\noption')
    if mode in ('format', 'unknown-format', 'sha256', 'wide-unknown'):
        print('object-format')
    print(flush=True)
    with (home / 'seen').open('a') as log:
        while command := input():
            print(command, file=log, flush=True)
            if command.startswith('option '):
                print('ok', flush=True)
            elif command in ('list', 'list for-push'):
                if mode == 'malformed':
                    print(os.environ['TEST_ROWS'], flush=True)
                    continue
                if mode in ('mapped', 'import'):
                    print('? refs/heads/main\n@refs/heads/main HEAD\n', flush=True)
                    continue
                if mode in ('sha256', 'wide-unknown'):
                    print(':object-format sha256')
                    print('@refs/heads/main HEAD')
                    print('?' if mode == 'wide-unknown' else '1'*64, 'refs/heads/main')
                    print('2'*64, 'refs/tags/v2')
                    print('1'*64, 'refs/tags/v2^{}')
                    print(flush=True)
                    continue
                if mode in ('alias', 'forward', 'dangling'):
                    tip = (home / 'ids').read_text().splitlines()[0]
                    if mode == 'forward':
                        print('@refs/heads/alias HEAD')
                    if mode != 'dangling':
                        print(tip, 'refs/heads/main')
                    print('@refs/heads/main refs/heads/alias')
                    if mode != 'forward':
                        print('@refs/heads/alias HEAD')
                    print(flush=True)
                    continue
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
        'aborted': ['ls-remote', 'sample::aborted'],
        'invalid-spec': ['ls-remote', 'sample::invalid-spec'],
        'import': ['ls-remote', '--symref', 'sample::import'],
        'mapped': ['ls-remote', '--symref', 'sample::mapped'],
        'mapped-branches': ['ls-remote', '--branches', 'sample::mapped'],
        'alias': ['ls-remote', '--symref', 'sample::alias'],
        'forward': ['ls-remote', '--symref', 'sample::forward'],
        'dangling': ['ls-remote', '--symref', 'sample::dangling'],
        'sha256': ['ls-remote', '--show-object-format', '--symref', 'sample::sha256'],
        'wide-unknown': ['ls-remote', '--show-object-format', 'sample::wide-unknown'],
        'wide-tags': ['ls-remote', '--tags', 'sample::sha256'],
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
            if label in ('aborted', 'invalid-spec'):
                assert r.returncode == 128 and not r.stdout and not log, (label, r.returncode, log)
                if label == 'aborted':
                    assert r.stderr == b"fatal: remote helper 'sample' aborted session\n", r.stderr
                continue
            if args[0] == 'ls-remote':
                assert log.count('list') == 1 and all(row == 'list' or row.startswith('option ') for row in log), log
            if label in ('unknown-format', 'unchanged'):
                assert r.returncode == 128 and not (root / 'bad').exists(), (label, r.returncode)
                assert 'list' in log and not any(row.startswith('fetch ') for row in log)
                continue
            assert r.returncode == 0, (label, r.returncode, r.stderr[:180])
            if label in ('format', 'sha256', 'wide-unknown', 'wide-tags'):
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
        if label in ('import', 'mapped'):
            assert outputs[0] == b'0'*40 + b'\trefs/heads/main\nref: refs/heads/main\tHEAD\n' + b'0'*40 + b'\tHEAD\n'
        if label in ('sha256', 'wide-unknown'):
            assert outputs[0].startswith(b'object-format: sha256\n')
            assert (b'1' if label == 'sha256' else b'0')*64 + b'\trefs/heads/main\n' in outputs[0]
        if label == 'tags':
            assert b'refs/tags/v1^{}' in outputs[0]
        print(label, 'paired', flush=True)

    if Path(git).resolve() == client:
        return
    for extra, args in [({}, ['-C', 'src']), ({'GIT_PROTOCOL_FROM_USER': '0'}, ['-c', 'protocol.sample.allow=always'])]:
        run('-C', 'src', 'config', 'protocol.sample.allow', 'always')
        (root / 'called').unlink(missing_ok=True)
        r = subprocess.run([client, *args, 'ls-remote', 'sample::mapped'], env=dict(env, **extra), cwd=root,
                           capture_output=True, timeout=10)
        assert r.returncode == 128 and not r.stdout and not (root / 'called').exists()
    tip = ids.splitlines()[0].decode()
    wide = ':object-format sha256\n'
    for rows in [wide + tip + ' refs/heads/main', wide + wide + '? refs/heads/main',
                 '? refs/heads/main\n:object-format sha256', '@refs/../bad HEAD', '? refs/../bad',
                 '? refs/heads/main\n? refs/heads/main', '? refs/tags/v1\n'+tip+' refs/tags/v1^{}',
                 '0'*64+' refs/heads/main', wide+'0'*64+' refs/heads/main']:
        seen.write_text('')
        r = subprocess.run([client, '-c', 'protocol.sample.allow=always', 'ls-remote', 'sample::malformed'],
                           env=dict(env, TEST_ROWS=rows+'\n'), cwd=root, capture_output=True, timeout=10)
        assert r.returncode == 128 and not r.stdout and 'list' in seen.read_text().splitlines(), rows
    for mode in ('sha256', 'wide-unknown', 'mapped', 'alias', 'dangling'):
        seen.write_text('')
        r = subprocess.run([client, '-c', 'protocol.sample.allow=always', 'clone', 'sample::'+mode, 'bad'],
                           cwd=root, env=env, capture_output=True, timeout=10)
        assert r.returncode == 128 and not r.stdout and not (root / 'bad').exists(), mode
        commands = seen.read_text().splitlines()
        assert not any(cmd.startswith('import ') for cmd in commands)
        # Git requests both concrete tips before detecting missing objects, never the peel or an unknown ID.
        requests = [cmd.split()[1] for cmd in commands if cmd.startswith('fetch ')]
        assert sorted(requests) == (['1'*64, '2'*64] if mode == 'sha256' else []), mode
    print('helper permission, malformed advertisement and transfer isolation controls passed')


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(sys.argv[2])
    else:
        with tempfile.TemporaryDirectory() as tmp:
            check(Path(tmp), Path(sys.argv[1]).resolve())
