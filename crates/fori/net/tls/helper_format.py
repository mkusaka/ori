"""Check negotiated object formats at the helper boundary with real objects."""
import os
from pathlib import Path
import shutil
import subprocess as sp
import sys
import tempfile


GIT = Path(os.environ['FORI_GIT']).resolve()


def serve(mode):
    home = Path(os.environ['HOME'])
    directory = Path(os.environ['GIT_DIR'])
    config = directory / 'config'
    with (home / 'seen').open('a') as log:
        def read():
            row = input()
            print(row, file=log, flush=True)
            return row
        assert read() == 'capabilities'
        print('option\nfetch\npush')
        if mode != 'unsolicited':
            print('object-format')
        print(flush=True)
        negotiated = False
        while command := read():
            if command.startswith('option '):
                if command == 'option object-format true':
                    negotiated = True
                    if mode == 'decline':
                        print('unsupported', flush=True)
                        continue
                print('ok', flush=True)
            elif command in ('list', 'list for-push'):
                assert negotiated or mode == 'unsolicited'
                if mode == 'race':
                    config.write_bytes(config.read_bytes() + b'\n[peer]\n\tkey = keep\n')
                if mode == 'readonly':
                    config.chmod(0o444)
                if mode == 'link':
                    config.unlink()
                    config.symlink_to(home / 'sentinel')
                print(':object-format sha256')
                if command == 'list' and mode != 'empty':
                    print('@refs/heads/main HEAD')
                    for ref in ['main', 'topic']:
                        print((home / 'source/.git/refs/heads' / ref).read_text().strip(), 'refs/heads/' + ref)
                print(flush=True)
            elif command.startswith(('fetch ', 'push ')):
                rows = [command]
                while row := read():
                    rows.append(row)
                assert sp.check_output([GIT, 'rev-parse', '--show-object-format']).strip() == b'sha256'
                if command.startswith('fetch '):
                    assert all(len(row.split()[1]) == 64 for row in rows)
                    if mode != 'missing':
                        shutil.copytree(home / 'source/.git/objects', directory / 'objects', dirs_exist_ok=True)
                else:
                    for row in reversed(rows):
                        oid, ref = row[5:].split(':')
                        assert sp.check_output([GIT, 'rev-parse', '--verify', oid.lstrip('+') + '^{commit}']).strip() == (
                            home / 'source/.git' / ref).read_bytes().strip()
                        print('ok', ref)
                print(flush=True)
            else:
                raise AssertionError(command)


def check(root, client):
    program = root / 'git-remote-sample'
    program.write_text('#!/bin/sh\nexec python3 "$DRIVER" --serve "$2"\n')
    program.chmod(0o700)
    env = dict(HOME=str(root), PATH=str(root) + ':' + os.environ['PATH'], LC_ALL='C', GIT_CONFIG_NOSYSTEM='1',
               GIT_AUTHOR_NAME='Test', GIT_COMMITTER_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid',
               GIT_COMMITTER_EMAIL='test@example.invalid', DRIVER=str(Path(__file__).resolve()), FORI_GIT=str(GIT))
    seen = root / 'seen'

    def run(*args, tool=GIT, error=0):
        result = sp.run([tool, '-c', 'protocol.sample.allow=always', *args], env=env, cwd=root,
                        capture_output=True, timeout=15)
        assert result.returncode == error, (args, result.returncode, result.stderr[:600])
        return result.stdout.strip()

    run('init', '--object-format=sha256', '-qb', 'main', 'source')
    run('-C', 'source', 'commit', '-qm', 'base', '--allow-empty')
    run('-C', 'source', 'branch', 'topic')
    (root / 'source/file').write_text('payload\n')
    run('-C', 'source', 'add', 'file')
    run('-C', 'source', 'commit', '-qm', 'tip')
    tips = run('-C', 'source', 'rev-parse', 'main', 'topic')
    for name, tool in [('reference', GIT), ('candidate', client)]:
        seen.write_text('')
        run('clone', 'sample::good', name, tool=tool)
        assert (root / name / 'file').read_text() == 'payload\n'
        assert run('-C', name, 'rev-parse', 'HEAD', 'origin/topic') == tips
        assert run('-C', name, 'rev-parse', '--show-object-format') == b'sha256'
        run('-C', name, 'fsck', '--strict')
        requests = {row.split()[1] for row in seen.read_bytes().splitlines() if row.startswith(b'fetch ')}
        assert requests == set(tips.splitlines())
        print(name, 'clone verified')
        empty = name + '-empty'
        seen.write_text('')
        run('clone', 'sample::empty', empty, tool=tool)
        assert run('-C', empty, 'rev-parse', '--show-object-format') == b'sha256'
        assert not run('-C', empty, 'for-each-ref') and 'fetch ' not in seen.read_text()
        print(name, 'empty clone verified')
        target = name + '-fetch'
        run('init', '-q', '--object-format=sha256', target)
        run('-C', target, 'fetch', 'sample::good', 'refs/heads/*:refs/heads/*', tool=tool)
        assert run('-C', target, 'rev-parse', 'main', 'topic') == tips
        run('-C', target, 'fsck', '--strict')
        print(name, 'fetch verified')
        seen.write_text('')
        run('-C', 'source', 'remote', 'add', name, 'sample::good')
        run('-C', 'source', 'push', name, 'main', 'topic', tool=tool)
        assert seen.read_text().count('push ') == 2
        assert run('-C', 'source', 'rev-parse', name + '/main', name + '/topic') == tips
        print(name, 'push verified')
    if client == GIT:
        return
    sentinel = root / 'sentinel'
    sentinel.write_bytes(b'[core]\n\tbare = true\n')
    modes = ['unsolicited', 'decline', 'race', 'link', 'missing']
    if os.geteuid() != 0:
        modes.append('readonly')
    for mode in modes:
        seen.write_text('')
        run('clone', 'sample::' + mode, 'bad', tool=client, error=128)
        assert not (root / 'bad').exists() and sentinel.read_bytes() == b'[core]\n\tbare = true\n'
        assert ('fetch ' in seen.read_text()) == (mode == 'missing'), mode
        print(mode, 'refused')
    run('init', '-q', '--object-format=sha1', 'narrow')
    run('-C', 'narrow', 'commit', '-qm', 'initial', '--allow-empty')
    for op in ['fetch', 'push']:
        seen.write_text('')
        before = run('-C', 'narrow', 'show-ref')
        run('-C', 'narrow', op, 'sample::good', 'HEAD:refs/heads/new', tool=client, error=128)
        assert run('-C', 'narrow', 'show-ref') == before and op + ' ' not in seen.read_text()
        print(op, 'format mismatch refused')


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(sys.argv[2])
    else:
        with tempfile.TemporaryDirectory() as tmp:
            check(Path(tmp), Path(sys.argv[1]).resolve())
