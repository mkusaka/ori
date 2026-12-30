"""Exercise negotiated snapshot imports with real commits and opaque branch names."""
import os
from pathlib import Path
import shutil
import subprocess as sp
import sys
import tempfile


def serve(mode):
    root = Path(os.environ['HOME'])
    git = os.environ['SERVER']
    fmt = os.environ['FORMAT'].encode()
    branch = (root/'branch').read_bytes()
    tip = (root/'tip').read_bytes()
    inp, out = sys.stdin.buffer, sys.stdout.buffer
    with (root/'calls').open('ab') as log:
        def read():
            line = inp.readline()
            if not line:
                sys.exit(0)
            log.write(line)
            log.flush()
            return line.rstrip(b'\n')

        assert read() == b'capabilities'
        if mode == 'fallback':
            out.write(b'connect\n')
        if mode != 'unsolicited':
            out.write(b'object-format\n')
        out.write(b'import\noption\n\n')
        out.flush()
        while True:
            cmd = read()
            if not cmd:
                return
            if cmd.startswith(b'option '):
                decline = mode == 'declined' and cmd == b'option object-format true'
                out.write(b'unsupported\n' if decline else b'ok\n')
            elif cmd == b'connect git-upload-pack':
                out.write(b'fallback\n')
            elif cmd == b'list':
                if mode == 'changed':
                    with (Path(os.environ['GIT_DIR'])/'config').open('ab') as config:
                        config.write(b'\n# concurrent change\n')
                meta = b':object-format '+fmt+b'\n'
                if mode == 'duplicate':
                    meta *= 2
                value = b'?' if mode == 'unknown' else tip
                if mode == 'wrong':
                    value = b'1'*len(tip)
                if mode == 'short':
                    value = value[:40]
                rows = [value+b' '+branch+b'\n', b'@'+branch+b' HEAD\n']
                if mode == 'reverse':
                    rows.reverse()
                out.write(meta+b''.join(rows)+b'\n')
            elif cmd == b'import '+branch:
                end = read()
                if end == cmd:
                    end = read()
                assert not end
                actual = sp.check_output([git, 'rev-parse', '--show-object-format'], timeout=10).strip()
                log.write(b'format '+actual+b'\n')
                log.flush()
                if mode in ('empty', 'unrelated'):
                    # A previous local tip cannot substitute for the requested snapshot stream.
                    dest = branch if mode == 'empty' else b'refs/heads/other'
                    sp.run([git, 'fetch', '-q', '--no-write-fetch-head', str(root/'source'),
                            b'refs/heads/main:'+dest], check=True, timeout=10)
                    assert sp.check_output([git, 'rev-parse', dest], timeout=10).strip() == tip
                    log.write(b'seeded '+dest+b'\n')
                    log.flush()
                stream = (root/'stream').read_bytes()
                if mode == 'empty':
                    stream = b'feature done\ndone\n'
                if mode == 'cut':
                    stream = stream.removesuffix(b'done\n')
                out.write(stream)
                out.flush()
                if mode == 'late':
                    sys.exit(9)
                read()
                return
            else:
                raise AssertionError(cmd)
            out.flush()


def check(root, client, fmt):
    git = Path(os.environ['FORI_GIT']).resolve()
    env = dict(HOME=str(root), PATH=str(root)+':'+os.environ['PATH'], GIT_CONFIG_NOSYSTEM='1', LC_ALL='C',
               GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid', GIT_COMMITTER_NAME='Test',
               GIT_COMMITTER_EMAIL='test@example.invalid', DRIVER=str(Path(__file__).resolve()),
               SERVER=str(git), FORMAT=fmt)
    helper = root/'git-remote-snapshot'
    helper.write_text('#!/bin/sh\nexec python3 "$DRIVER" --serve "$2"\n')
    helper.chmod(0o700)
    log = root/'calls'

    def setup(*args):
        return sp.check_output([git, *args], cwd=root, env=env, timeout=10, stderr=sp.PIPE)

    setup('init', '-qb', 'main', '--object-format='+fmt, 'source')
    (root/'source/data').write_bytes(b'snapshot data\n')
    setup('-C', 'source', 'add', 'data')
    setup('-C', 'source', 'commit', '-qm', 'first')
    tip = setup('-C', 'source', 'rev-parse', 'HEAD').strip()
    stream = setup('-C', 'source', 'fast-export', '--use-done-feature', 'main')
    (root/'tip').write_bytes(tip)

    def invoke(tool, mode, branch=b'refs/heads/main', operation='clone'):
        (root/'branch').write_bytes(branch)
        (root/'stream').write_bytes(stream.replace(b'refs/heads/main', branch))
        log.write_bytes(b'')
        remote = 'snapshot::'+mode
        # Some filesystems cannot represent arbitrary bytes in loose reference names.
        storage = ['--ref-format=reftable'] if not branch.isascii() else []
        args = {'clone': ['clone', '-q', *storage, remote, 'copy'], 'list': ['ls-remote', '--symref', remote],
                'fetch': ['-C', 'empty', 'fetch', '-q', remote, branch+b':refs/heads/copy']}[operation]
        result = sp.run([tool, '-c', 'protocol.snapshot.allow=always', *args], cwd=root, env=env,
                        capture_output=True, timeout=15)
        return result, log.read_bytes().splitlines()

    def pair(mode, branch=b'refs/heads/main', operation='clone'):
        outputs = []
        for tool in (git, client):
            if operation == 'fetch':
                setup('init', '-qb', 'start', '--object-format='+fmt, 'empty')
            result, calls = invoke(tool, mode, branch, operation)
            assert result.returncode == 0, (fmt, mode, tool.name, result.stderr[:190], calls)
            assert calls.count(b'capabilities') == calls.count(b'list') == 1
            assert calls.count(b'option object-format true') == 1, calls
            assert calls.index(b'option object-format true') < calls.index(b'list')
            outputs.append(result.stdout)
            if operation == 'list':
                assert not any(c.startswith(b'import ') for c in calls)
                continue
            assert calls.count(b'import '+branch) in ((1, 2) if tool == git else (1,)), calls
            assert b'format '+fmt.encode() in calls, calls
            repo = 'copy' if operation == 'clone' else 'empty'
            assert setup('-C', repo, 'rev-parse', '--show-object-format').strip() == fmt.encode()
            if operation == 'clone':
                assert setup('-C', repo, 'symbolic-ref', 'HEAD').strip() == branch
                assert (root/repo/'data').read_bytes() == b'snapshot data\n'
            ref = 'HEAD' if operation == 'clone' else 'refs/heads/copy'
            assert setup('-C', repo, 'rev-parse', ref).strip() == tip
            setup('-C', repo, 'fsck', '--strict')
            shutil.rmtree(root/repo)
        assert outputs[0] == outputs[1]
        print(fmt, mode, operation, branch, 'paired', flush=True)

    for mode in ('known', 'unknown', 'reverse', 'fallback'):
        pair(mode)
    pair('known', b'refs/heads/topic/\xff')
    pair('unknown', b'refs/heads/topic/\xff', 'list')
    pair('known', operation='fetch')
    if client == git:
        return
    result, calls = invoke(client, 'empty')
    assert b'seeded refs/heads/main' in calls, (result.stderr[:190], calls)
    assert result.returncode != 0 and not (root/'copy').exists(), ('stale scratch tip accepted', calls)
    result, calls = invoke(client, 'unrelated')
    assert result.returncode == 0 and b'seeded refs/heads/other' in calls, (result.stderr[:180], calls)
    assert setup('-C', 'copy', 'rev-parse', 'HEAD').strip() == tip
    assert not setup('-C', 'copy', 'for-each-ref', 'refs/remotes/origin/other')
    shutil.rmtree(root/'copy')
    print(fmt, 'empty stream refused; unrelated helper scratch ref isolated', flush=True)
    other = 'sha1' if fmt == 'sha256' else 'sha256'
    setup('init', '-qb', 'start', '--object-format='+other, 'empty')
    setup('-C', 'empty', 'commit', '-q', '--allow-empty', '-m', 'existing')
    before = setup('-C', 'empty', 'show-ref', '--head')
    result, calls = invoke(client, 'known', operation='fetch')
    assert result.returncode != 0 and setup('-C', 'empty', 'show-ref', '--head') == before, calls
    setup('-C', 'empty', 'fsck', '--strict')
    print(fmt, 'destination mismatch preserved local refs', flush=True)
    failures = ['wrong', 'duplicate', 'cut', 'late']
    if fmt == 'sha256':
        failures.extend(['unsolicited', 'declined', 'short', 'changed'])
    for mode in failures:
        result, calls = invoke(client, mode)
        assert result.returncode == 128 and not (root/'copy').exists(), (fmt, mode, result.stderr[:160], calls)
        assert calls.count(b'import refs/heads/main') == int(mode in ('wrong', 'cut', 'late')), (mode, calls)
    print(fmt, len(failures), 'refusals before publication', flush=True)
    pair('known')


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(sys.argv[2])
    else:
        for algorithm in ('sha1', 'sha256'):
            with tempfile.TemporaryDirectory() as tmp:
                check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), algorithm)
