"""Exercise export-only helpers with a real receiving repository and an explicit fallback."""
import os
from pathlib import Path
import subprocess as sp
import sys
import tempfile


def serve(mode):
    home = Path(os.environ['HOME'])
    inp, out = sys.stdin.buffer, sys.stdout.buffer
    fmt = os.environ['FORMAT'].encode()
    dest = b'refs/heads/new'
    with (home/'calls').open('ab') as calls:
        def read():
            raw = inp.readline()
            if not raw:
                sys.exit(0)
            calls.write(raw)
            calls.flush()
            return raw.rstrip(b'\n')

        assert read() == b'capabilities'
        caps = [b'export']
        if mode != 'trailing':
            caps.extend([b'option', b'object-format'])
        if mode not in ('plain', 'trailing'):
            caps.append(b'connect')
        if mode != 'private':
            caps.append(b'no-private-update')
        if mode != 'unmapped':
            caps.append(b'refspec refs/heads/*:refs/internal/*')
        if mode == 'marks':
            caps.append(b'export-marks guard')
        if mode == 'batch':
            caps.append(b'push')
        out.write(b'\n'.join(caps)+b'\n\n')
        out.flush()
        listed = False
        while True:
            cmd = read()
            if not cmd:
                return
            if cmd.startswith(b'option '):
                decline = mode == 'decline' and cmd == b'option object-format true'
                if cmd.startswith(b'option push-option '):
                    assert listed
                    if mode == 'cut-value':
                        out.write(b'ok')
                        return
                    if mode == 'bad-value':
                        out.write(b'error private-reply\n')
                        out.flush()
                        continue
                    decline = mode == 'declined-value' or mode == 'declined-second' and cmd.endswith(b' second')
                out.write(b'unsupported\n' if decline else b'ok\n')
            elif cmd == b'connect git-receive-pack':
                out.write(b'\n' if listed and mode == 'switch' else b'fallback\n')
            elif cmd == (b'list for-push' if mode in ('batch', 'trailing') else b'list'):
                assert not listed
                listed = True
                line = b'' if mode == 'trailing' else b':object-format '+fmt+b'\n'
                out.write(line)
                if mode == 'duplicate':
                    out.write(line)
                if mode == 'occupied':
                    out.write(b'1'*(40 if fmt == b'sha1' else 64)+b' '+dest+b'\n')
                out.write(b'\n')
                if mode == 'dirty':
                    out.write(b'junk\n')
            elif cmd.startswith(b'push ') and mode == 'batch':
                assert read() == b''
                out.write(b'error '+dest+b' declined\n\n')
            elif cmd == b'export':
                stream = bytearray()
                while True:
                    line = inp.readline()
                    assert line
                    stream.extend(line)
                    if line.startswith(b'data '):
                        stream.extend(inp.read(int(line[5:])))
                    if line == b'done\n':
                        break
                (home/'stream').write_bytes(stream)
                if mode == 'reject':
                    out.write(b'error '+dest+b' declined\n\n')
                elif mode == 'wrong':
                    out.write(b'ok refs/heads/another\n\n')
                elif mode == 'cut':
                    out.write(b'ok '+dest+b'\n')
                    return
                else:
                    out.write(b'ok '+dest+b'\n\n')
                if mode in ('trailing', 'extra'):
                    out.write(b'extra\n')
                out.flush()
                assert inp.readline() == b'\n'
                if mode == 'eof':
                    assert not inp.read(1)
                if mode == 'delayed':
                    out.write(b'extra\n')
                    out.flush()
                if mode == 'late':
                    sys.exit(9)
                return
            else:
                raise AssertionError(cmd)
            out.flush()


def check(root, client, fmt):
    git = Path(os.environ['FORI_GIT']).resolve()
    env = dict(PATH=str(root)+':'+os.environ['PATH'], HOME=str(root), LC_ALL='C', GIT_CONFIG_NOSYSTEM='1',
               GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid', GIT_COMMITTER_NAME='Test',
               GIT_COMMITTER_EMAIL='test@example.invalid', DRIVER=str(Path(__file__).resolve()), FORMAT=fmt)
    helper = root/'git-remote-outbound'
    helper.write_text('#!/bin/sh\nexec python3 "$DRIVER" --serve "$2"\n')
    helper.chmod(0o700)
    stream, log = root/'stream', root/'calls'

    def run(*args, data=None):
        return sp.check_output([git, *args], cwd=root, env=env, timeout=10, stderr=sp.PIPE, input=data)

    run('init', '-qb', 'main', '--object-format='+fmt, 'source')
    for text in (b'base\n', b'done\n\x00content\n'):
        (root/'source/data').write_bytes(text)
        run('-C', 'source', 'add', 'data')
        run('-C', 'source', 'commit', '-qm', 'change')
    tip = run('-C', 'source', 'rev-parse', 'HEAD')
    original = run('-C', 'source', 'for-each-ref')
    counter = 0

    def invoke(tool, mode, *flags, advertised=fmt, extra=()):
        log.write_bytes(b'')
        stream.unlink(missing_ok=True)
        result = sp.run([tool, '-C', 'source', '-c', 'protocol.outbound.allow=always', 'push', *flags,
                         'outbound::'+mode, 'HEAD:refs/heads/new', *extra], env=dict(env, FORMAT=advertised),
                        cwd=root, capture_output=True, timeout=15)
        calls = log.read_bytes().splitlines()
        assert calls.count(b'capabilities') == 1 and calls.count(b'export') <= 1, calls
        assert run('-C', 'source', 'for-each-ref') == original, mode
        assert not (root/'source/guard').exists()
        return result, calls

    def pair(mode, *flags):
        nonlocal counter
        outputs = []
        for tool in (git, client):
            result, calls = invoke(tool, mode, *flags)
            outputs.append(result.stdout)
            expected = 1 if mode == 'reject' else 0
            assert result.returncode == expected, (tool.name, mode, result.stderr[:240], calls)
            phases = [c for c in calls if c and not c.startswith(b'option ')]
            connect = [] if mode == 'plain' else [b'connect git-receive-pack']
            assert phases == [b'capabilities', *connect, b'list', *connect, b'export'], phases
            assert calls.index(b'option object-format true') < calls.index(b'list'), calls
            thin = b'option thin false' if '--no-thin' in flags else b'option thin true'
            assert calls[1:4] == [b'option progress false', b'option verbosity 1', thin], calls
            assert sum(c.startswith(b'option thin ') for c in calls) == 1, calls
            counter += 1
            repo = 'receiver'+str(counter)
            run('init', '--bare', '-q', '--object-format='+fmt, repo)
            run('-C', repo, 'fast-import', '--quiet', '--done', data=stream.read_bytes())
            assert run('-C', repo, 'rev-parse', 'refs/heads/new') == tip
            assert run('-C', repo, 'for-each-ref', '--format=%(refname)') == b'refs/heads/new\n'
            run('-C', repo, 'fsck', '--strict')
        assert outputs[0] == outputs[1], (mode, flags, outputs)
        print(fmt, mode, flags, 'paired', flush=True)

    pair('fallback')
    pair('plain')
    pair('eof')
    pair('reject')
    pair('fallback', '--porcelain')
    pair('plain', '--no-thin')
    if client == git:
        return
    for mode in ('private', 'unmapped', 'marks', 'occupied', 'duplicate', 'dirty', 'switch'):
        result, calls = invoke(client, mode)
        assert result.returncode and b'export' not in calls and not stream.exists(), (mode, calls)
        if mode in ('private', 'unmapped', 'marks'):
            assert b'list' not in calls, calls
        elif mode == 'switch':
            assert calls.count(b'connect git-receive-pack') == 2, calls
        else:
            assert b'list' in calls, calls
    result, calls = invoke(client, 'fallback', advertised='sha256' if fmt == 'sha1' else 'sha1')
    assert result.returncode and b'export' not in calls and not stream.exists(), calls
    if fmt == 'sha256':
        result, calls = invoke(client, 'decline')
        assert result.returncode and b'export' not in calls, calls
    for flags, extra in ((('--atomic',), ()), ((), ('main:refs/heads/new/child',))):
        result, calls = invoke(client, 'fallback', *flags, extra=extra)
        assert result.returncode and b'list' in calls and b'export' not in calls and not stream.exists(), (flags, calls)
    # The helper acknowledges only the first name, even though both commands share one tip.
    result, calls = invoke(client, 'fallback', extra=('main:refs/heads/second',))
    assert result.returncode and calls.count(b'export') == 1 and stream.exists(), calls
    assert b'invalid helper export status' in result.stderr, result.stderr[:180]
    run('init', '--bare', '-q', '--object-format='+fmt, 'shared')
    run('-C', 'shared', 'fast-import', '--quiet', '--done', data=stream.read_bytes())
    assert run('-C', 'shared', 'for-each-ref', '--format=%(refname)') == b'refs/heads/new\nrefs/heads/second\n'
    for name in ('new', 'second'):
        assert run('-C', 'shared', 'rev-parse', 'refs/heads/'+name) == tip
    result, calls = invoke(client, 'fallback', '--dry-run')
    assert result.returncode == 0 and b'export' not in calls and not stream.exists(), (result.stderr, calls)
    result, calls = invoke(client, 'batch')
    assert result.returncode == 1 and b'export' not in calls and any(c.startswith(b'push ') for c in calls), calls
    print(fmt, 'guarded fallback, dry run and push precedence passed', flush=True)
    for mode in ('wrong', 'cut', 'late', 'trailing' if fmt == 'sha1' else 'extra', 'delayed'):
        result, calls = invoke(client, mode)
        assert result.returncode and calls.count(b'export') == 1 and stream.exists(), (mode, result.returncode, calls)
    print(fmt, 'five failed exports without replay', flush=True)
    pair('fallback')


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(sys.argv[2])
    else:
        for algorithm in ('sha1', 'sha256'):
            with tempfile.TemporaryDirectory() as tmp:
                check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), algorithm)
