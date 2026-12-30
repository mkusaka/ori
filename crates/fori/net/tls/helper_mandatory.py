"""Exercise mandatory helper capabilities with the ordinary import and export paths."""
import os
from pathlib import Path
import shutil
import subprocess as sp
import sys
import tempfile


MAIN = b'refs/heads/main'
DEST = b'refs/heads/new'
SPEC = b'refs/heads/*:refs/private/bridge/*'


def serve(mode):
    root = Path(os.environ['HOME'])
    inp, out = sys.stdin.buffer, sys.stdout.buffer
    fmt = os.environ['FORMAT'].encode()
    with (root/'calls').open('ab') as log:
        def read():
            line = inp.readline()
            if not line:
                sys.exit(0)
            log.write(line)
            log.flush()
            return line.rstrip(b'\n')

        assert read() == b'capabilities'
        sending = mode.startswith('send')
        caps = [b'export' if sending else b'import', b'option', b'object-format', b'refspec '+SPEC]
        if sending and mode != 'send-private':
            caps.append(b'no-private-update')
        if mode.endswith('fallback'):
            caps.insert(0, b'connect')
        if mode == 'send-batch':
            caps.append(b'push')
        if mode in ('format', 'mapping', 'send-export', 'send-update'):
            index = {'format': 2, 'mapping': 3, 'send-export': 0, 'send-update': 4}[mode]
            caps[index] = b'*'+caps[index]
        else:
            caps = [b'*'+cap for cap in caps]
        if mode == 'reverse':
            caps.reverse()
        if mode == 'optional':
            caps.append(b'future-extension')
        if mode == 'foreign':
            caps[3] = b'*refspec refs/heads/*:refs/replace/*'
        if mode == 'duplicate':
            caps.append(b'refspec '+SPEC)
        extra = {'unknown': b'*future-extension', 'empty': b'*', 'double': b'**import',
                 'marks': b'*import-marks guard', 'send-marks': b'*export-marks guard',
                 'bidi': b'*bidi-import', 'invalid': b'*refspec refs/heads/*:refs/private/bad..name/*',
                 'suffix': b'*object-format-other', 'send-suffix': b'*no-private-update-other'}
        if mode in extra:
            caps.append(extra[mode])
        out.write(b'\n'.join(caps)+b'\n\n')
        out.flush()
        while True:
            cmd = read()
            if not cmd:
                return
            if cmd.startswith(b'option '):
                decline = mode == 'decline' and cmd == b'option object-format true'
                out.write(b'unsupported\n' if decline else b'ok\n')
            elif cmd.startswith(b'connect git-'):
                out.write(b'fallback\n')
            elif cmd in (b'list', b'list for-push'):
                out.write(b':object-format '+fmt+b'\n')
                if not sending:
                    out.write(b'@'+MAIN+b' HEAD\n'+(root/'tip').read_bytes().strip()+b' '+MAIN+b'\n')
                out.write(b'\n')
            elif cmd == b'import '+MAIN:
                while (line := read()):
                    assert line == cmd
                data = (root/'snapshot').read_bytes()
                out.write(data[:-5] if mode == 'cut' else data)
                out.flush()
                if mode == 'late':
                    sys.exit(7)
                read()
                return
            elif cmd.startswith(b'push ') and mode == 'send-batch':
                assert not read()
                out.write(b'error '+DEST+b' declined\n\n')
            elif cmd == b'export':
                with (root/'stream').open('wb') as stream:
                    while True:
                        line = inp.readline()
                        assert line
                        stream.write(line)
                        if line.startswith(b'data '):
                            stream.write(inp.read(int(line[5:])))
                        if line == b'done\n':
                            break
                out.write(b'ok '+DEST+b'\n\n')
                out.flush()
                assert not read()
                if mode == 'send-late':
                    sys.exit(7)
                return
            else:
                raise AssertionError(cmd)
            out.flush()


def check(root, client, fmt):
    git = Path(os.environ['FORI_GIT']).resolve()
    env = dict(HOME=str(root), PATH=str(root)+':'+os.environ['PATH'], FORMAT=fmt, LC_ALL='C',
               GIT_CONFIG_NOSYSTEM='1', GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid',
               GIT_COMMITTER_NAME='Test', GIT_COMMITTER_EMAIL='test@example.invalid', DRIVER=str(Path(__file__).resolve()))
    helper = root/'git-remote-required'
    helper.write_text('#!/bin/sh\nexec python3 -B "$DRIVER" --serve "$2"\n')
    helper.chmod(0o700)
    calls, stream = root/'calls', root/'stream'

    def setup(*args, data=None):
        return sp.check_output([git, *args], cwd=root, env=env, timeout=10, stderr=sp.PIPE, input=data)

    setup('init', '-qb', 'main', '--object-format='+fmt, 'source')
    (root/'source/data').write_bytes(b'done\n\x00payload\n')
    setup('-C', 'source', 'add', 'data')
    setup('-C', 'source', 'commit', '-qm', 'snapshot')
    tip = setup('-C', 'source', 'rev-parse', 'HEAD')
    (root/'tip').write_bytes(tip)
    (root/'snapshot').write_bytes(setup('-C', 'source', 'fast-export', '--use-done-feature', b'--refspec='+SPEC, MAIN))
    original = setup('-C', 'source', 'for-each-ref')

    def invoke(tool, mode):
        calls.write_bytes(b'')
        stream.unlink(missing_ok=True)
        url = 'required::'+mode
        args = (['-C', 'source', 'push', url, b'HEAD:'+DEST] if mode.startswith('send') else
                ['clone', '-q', '--single-branch', '-b', 'main', url, 'copy'])
        result = sp.run([tool, '-c', 'protocol.required.allow=always', *args], cwd=root, env=env,
                        capture_output=True, timeout=15)
        lines = calls.read_bytes().splitlines()
        assert lines.count(b'capabilities') == 1, (mode, lines, result.stderr[:200])
        assert setup('-C', 'source', 'for-each-ref') == original
        assert not (root/'guard').exists() and not (root/'source/guard').exists()
        return result, lines

    def pair(mode):
        states = []
        for tool in (git, client):
            result, lines = invoke(tool, mode)
            assert result.returncode == 0, (tool.name, mode, result.stderr[:240], lines)
            assert lines.count(b'option object-format true') == lines.count(b'list') == 1, lines
            assert lines.index(b'option object-format true') < lines.index(b'list')
            if mode.startswith('send'):
                assert lines.count(b'export') == 1 and not any(c.startswith(b'push ') for c in lines), lines
                setup('init', '-q', '--bare', '--object-format='+fmt, 'copy')
                setup('-C', 'copy', 'fast-import', '--quiet', '--done', data=stream.read_bytes())
                assert setup('-C', 'copy', 'rev-parse', DEST) == tip
            else:
                assert [c for c in lines if c.startswith(b'import ')] == [b'import '+MAIN], lines
                assert setup('-C', 'copy', 'rev-parse', 'HEAD', 'refs/private/bridge/main') == tip*2
                assert (root/'copy/data').read_bytes() == (root/'source/data').read_bytes()
            refs = setup('-C', 'copy', 'for-each-ref', '--format=%(objectname) %(refname) %(symref)')
            setup('-C', 'copy', 'fsck', '--strict')
            states.append((result.stdout, refs, [c for c in lines if c and not c.startswith(b'option ')]))
            shutil.rmtree(root/'copy')
        assert states[0] == states[1], (mode, states)
        print(fmt, mode, 'paired', flush=True)

    for mode in ('mapping', 'format', 'reverse', 'optional', 'fallback', 'send-export', 'send-update', 'send-fallback'):
        pair(mode)
    if client == git:
        return
    for mode in ('unknown', 'empty', 'double', 'marks', 'send-marks', 'bidi', 'invalid', 'suffix', 'send-suffix'):
        result, lines = invoke(client, mode)
        assert result.returncode == 128 and lines == [b'capabilities'], (mode, lines, result.stderr[:200])
        reason = b'invalid remote helper refspec' if mode == 'invalid' else b'mandatory remote helper capability'
        assert reason in result.stderr, result.stderr[:200]
        assert not stream.exists() and not (root/'copy').exists()
    for mode in ('foreign', 'duplicate', 'send-private', 'send-batch', 'cut', 'late', 'send-late'):
        result, lines = invoke(client, mode)
        expected = 1 if mode in ('send-batch', 'send-late') else 128
        assert result.returncode == expected and not (root/'copy').exists(), (mode, lines, result.stderr[:200])
        if mode in ('foreign', 'duplicate', 'send-private'):
            # Clone can negotiate followtags before it rules out the mapping.
            assert [line for line in lines if line != b'option followtags true'] == [b'capabilities'], lines
        assert lines.count(b'export') == int(mode == 'send-late') == int(stream.exists()), lines
        assert lines.count(b'import '+MAIN) == int(mode in ('cut', 'late')), lines
        assert sum(c.startswith(b'push ') for c in lines) == int(mode == 'send-batch'), lines
    if fmt == 'sha256':
        result, lines = invoke(client, 'decline')
        assert result.returncode == 128 and b'import '+MAIN not in lines and not (root/'copy').exists(), lines
        assert b'unnegotiated SHA-256 helper transfer' in result.stderr, result.stderr[:200]
    print(fmt, 'mandatory refusal, precedence and completion controls passed', flush=True)
    pair('fallback')
    pair('send-fallback')


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(sys.argv[2])
    else:
        for fmt in ('sha1', 'sha256'):
            with tempfile.TemporaryDirectory() as tmp:
                check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), fmt)
