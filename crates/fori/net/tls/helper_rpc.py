"""Compare v2 stateless helper sessions against an installed upload-pack service."""
import os
from pathlib import Path
import shutil
import subprocess as sp
import sys
import tempfile


def serve(mode):
    root = Path(os.environ['HOME'])
    git = os.environ['SERVER']
    source = root/'source'
    env = dict(HOME=str(root), PATH=os.environ['PATH'], GIT_CONFIG_NOSYSTEM='1', GIT_PROTOCOL='version=2')

    def upload(data, *args):
        return sp.check_output([git, 'upload-pack', '--stateless-rpc', *args, source], input=data, env=env, timeout=10)

    inp, out = sys.stdin.buffer, sys.stdout.buffer
    with (root/'requests').open('ab') as log:
        def control():
            row = inp.readline()
            log.write(row)
            log.flush()
            return row

        assert control() == b'capabilities\n'
        if mode == 'reverse':
            out.write(b'connect\n')
        out.write(b'*stateless-connect\n' if mode == 'required' else b'stateless-connect\n')
        if mode == 'both':
            out.write(b'connect\n')
        if mode == 'batch':
            out.write(b'fetch\npush\n')
        out.write(b'\n')
        out.flush()
        cmd = control()
        if mode == 'batch':
            while cmd:
                if cmd.startswith(b'stateless-connect '):
                    out.write(b'fallback\n')
                elif cmd == b'list\n':
                    out.write((root/'tip').read_bytes().strip() + b' refs/heads/main\n\n')
                elif cmd == b'list for-push\n':
                    out.write((root/'tip').read_bytes().strip() + b' refs/heads/main\n\n')
                elif cmd == b'\n':
                    return
                else:
                    raise AssertionError(cmd)
                out.flush()
                cmd = control()
            return
        if mode in ('both', 'reverse'):
            assert cmd == b'connect git-upload-pack\n'
            out.write(b'\n')
            out.flush()
            os.execve(git, [git, 'upload-pack', source], env)
        assert cmd == b'stateless-connect git-upload-pack\n', cmd
        if mode == 'legacy':
            out.write(b'\n0000')
            return
        out.write(b'\n' + upload(b'', '--advertise-refs'))
        out.flush()
        while prefix := inp.read(4):
            request = bytearray()
            while True:
                assert len(prefix) == 4
                request.extend(prefix)
                size = int(prefix, 16)
                if size == 0:
                    break
                if size != 1:
                    assert 4 <= size <= 65520
                    request.extend(inp.read(size - 4))
                prefix = inp.read(4)
            command = request[4:int(request[:4], 16)].rstrip(b'\n')
            if mode == 'rounds' and command == b'command=fetch':
                command += b' haves=%d' % request.count(b'have ')
                if b'done\n' in request:
                    command += b' done'
            log.write(command + b'\n')
            log.flush()
            reply = upload(request)
            assert reply.endswith(b'0000')
            out.write(reply)
            if mode == 'cut-list' or mode == 'cut-pack' and command == b'command=fetch':
                return
            if mode == 'wrong-list' or mode == 'wrong-pack' and command == b'command=fetch':
                out.write(b'0001')
                return
            out.write(b'0002')
            out.flush()
        if mode == 'late':
            sys.exit(7)


def check(root, client, algo):
    git = os.environ['FORI_GIT']
    env = dict(HOME=str(root), PATH=str(root) + ':' + os.environ['PATH'], LC_ALL='C', GIT_CONFIG_NOSYSTEM='1',
               GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid', GIT_COMMITTER_NAME='Test',
               GIT_COMMITTER_EMAIL='test@example.invalid', DRIVER=str(Path(__file__).resolve()), SERVER=git,
               GIT_DEFAULT_HASH=algo)
    helper = root/'git-remote-sample'
    helper.write_text('#!/bin/sh\nexec python3 "$DRIVER" --serve "$2"\n')
    helper.chmod(0o700)
    log = root/'requests'

    def setup(*args):
        return sp.check_output([git, *args], cwd=root, env=env, stderr=sp.PIPE, timeout=10)

    def invoke(exe, *args):
        log.write_bytes(b'')
        result = sp.run([exe, '-c', 'protocol.sample.allow=always', *args], cwd=root, env=env,
                        capture_output=True, timeout=15)
        return result, log.read_text().splitlines()

    setup('init', '-qb', 'main', 'source')
    setup('-C', 'source', 'commit', '--allow-empty', '-qm', 'first')
    setup('-C', 'source', 'branch', 'topic')
    setup('-C', 'source', 'commit', '--allow-empty', '-qm', 'second')
    tip = setup('-C', 'source', 'rev-parse', 'HEAD')
    (root/'tip').write_bytes(tip)
    cases = {
        'list': ['ls-remote', '--symref', 'sample::rpc'],
        'required': ['ls-remote', '--show-object-format', 'sample::required'],
        'clone': ['clone', '-q', 'sample::rpc', 'copy'],
        'depth': ['clone', '-q', '--depth=1', 'sample::rpc', 'copy'],
        'fetch': ['-C', 'empty', 'fetch', '-q', 'sample::rpc', 'main:refs/heads/copy'],
        'rounds': ['-C', 'empty', 'fetch', '-q', 'sample::rounds', 'main:refs/heads/copy'],
        'probe': ['-C', 'source', 'fetch', '--negotiate-only', '--negotiation-tip=topic', 'sample::rpc'],
        'current': ['-C', 'source', 'fetch', '-q', 'sample::rpc', 'main'],
        'push': ['-C', 'source', 'push', 'sample::batch', 'main'],
        'both': ['ls-remote', 'sample::both'],
        'reverse': ['ls-remote', 'sample::reverse'],
        'fallback': ['ls-remote', 'sample::batch'],
        'v0': ['-c', 'protocol.version=0', 'ls-remote', 'sample::batch'],
        'v1': ['-c', 'protocol.version=1', 'ls-remote', 'sample::batch'],
    }
    if algo == 'sha256':
        cases = {k: cases[k] for k in ('list', 'required', 'clone', 'depth', 'fetch', 'probe')}
    for label, args in cases.items():
        results = []
        for exe in (git, client):
            if label in ('fetch', 'rounds'):
                setup('init', '-qb', 'start', 'empty')
                if label == 'rounds':
                    # Exhaust the first sixteen offers without a common commit.
                    for i in range(18):
                        setup('-C', 'empty', 'commit', '--allow-empty', '-qm', 'other ' + str(i))
            result, lines = invoke(exe, *args)
            assert result.returncode == 0, (label, lines, result.stderr[:200])
            assert lines[0] == 'capabilities' and lines.count('capabilities') == 1, lines
            if label in ('list', 'clone', 'depth', 'fetch', 'probe', 'current'):
                assert lines[1] == 'stateless-connect git-upload-pack', lines
                if label == 'probe':
                    assert lines[2:] == ['command=fetch'], lines
                    assert result.stdout == setup('-C', 'source', 'rev-parse', 'topic')
                elif label in ('list', 'current'):
                    assert lines[2:] == ['command=ls-refs'], lines
                else:
                    assert lines[2:] == ['command=ls-refs', 'command=fetch'], lines
            if label == 'rounds':
                assert lines[1:3] == ['stateless-connect git-upload-pack', 'command=ls-refs'], lines
                assert lines[3:] == ['command=fetch haves=16', 'command=fetch haves=2', 'command=fetch haves=0 done'], lines
            if label == 'push':
                assert lines[1] == 'list for-push' and not any('connect' in line for line in lines), lines
            results.append((result.stdout, lines))
            if label in ('clone', 'depth'):
                assert setup('-C', 'copy', 'rev-parse', 'HEAD') == tip
                if label == 'depth':
                    assert (root/'copy/.git/shallow').read_bytes() == tip
                setup('-C', 'copy', 'fsck', '--strict')
                shutil.rmtree(root/'copy')
            if label in ('fetch', 'rounds'):
                assert setup('-C', 'empty', 'rev-parse', 'copy') == tip
                setup('-C', 'empty', 'fsck', '--strict')
                shutil.rmtree(root/'empty')
        assert results[0] == results[1], (label, results)
        print(algo, label, 'paired', results[0][1], flush=True)

    if client == Path(git).resolve():
        return
    for mode in ('legacy', 'cut-list', 'wrong-list', 'cut-pack', 'wrong-pack', 'late'):
        result, lines = invoke(client, 'clone', 'sample::' + mode, 'bad')
        assert result.returncode == 128 and not (root/'bad').exists(), (mode, lines, result.stderr[:160])
        assert ('command=fetch' in lines) == (mode in ('cut-pack', 'wrong-pack', 'late')), lines
    setup('init', '-qb', 'start', 'empty')
    for mode in ('cut-list', 'wrong-list', 'cut-pack', 'wrong-pack', 'late'):
        result, lines = invoke(client, '-C', 'empty', 'fetch', 'sample::' + mode, 'main:refs/heads/copy')
        refs = setup('-C', 'empty', 'for-each-ref')
        # receive::install maps a failed child wait to an upload I/O error, not a framing fatal.
        expected = 1 if mode == 'late' else 128
        assert result.returncode == expected and not refs, (mode, lines, result.returncode, refs, result.stderr[:200])
        if mode == 'late':
            assert b'cannot finish upload' in result.stderr and b'exit status: 7' in result.stderr
        assert not setup('-C', 'empty', 'cat-file', '--batch-all-objects', '--batch-check')
        assert not list((root/'empty/.git').rglob('*.lock'))
    result, lines = invoke(client, '-C', 'empty', 'fetch', 'sample::rpc', 'main:refs/heads/copy')
    assert result.returncode == 0 and setup('-C', 'empty', 'rev-parse', 'copy') == tip
    setup('-C', 'empty', 'fsck', '--strict')
    for mode in ('cut-pack', 'wrong-pack'):
        result, lines = invoke(client, '-C', 'source', 'fetch', '--negotiate-only', '--negotiation-tip=topic',
                               'sample::' + mode)
        assert result.returncode == 128 and not result.stdout, (mode, lines, result.stdout)
        assert lines[-1] == 'command=fetch', lines
    print(algo, 'six clone, five fetch and two ACK failures, clean retry passed')


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(sys.argv[2])
    else:
        for algo in ('sha1', 'sha256'):
            with tempfile.TemporaryDirectory() as tmp:
                check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), algo)
