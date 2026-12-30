"""Compare the required force-if-includes option on batch and export helpers."""
import os
from pathlib import Path
import subprocess as sp
import sys
import tempfile


DEST = b'refs/heads/new'
CONNECT = b'connect git-receive-pack'
INCLUDES = b'option force-if-includes true'
ATOMIC = b'option atomic true'
VALUE = b'option push-option checked'


def serve(kind, mode):
    root = Path(os.environ['HOME'])
    inp, out = sys.stdin.buffer, sys.stdout.buffer
    with (root/'calls').open('ab') as log:
        def read():
            raw = inp.readline()
            if not raw:
                sys.exit(0)
            log.write(raw)
            log.flush()
            return raw[:-1]

        assert read() == b'capabilities'
        if kind == 'export':
            out.write(b'export\nrefspec refs/heads/*:refs/internal/*\nno-private-update\n')
        else:
            out.write(b'push\n')
        if mode != 'optionless':
            out.write(b'option\nobject-format\n')
        if mode != 'plain':
            out.write(b'connect\n')
        out.write(b'\n')
        out.flush()
        listed = False
        while True:
            cmd = read()
            if not cmd:
                return
            if cmd == CONNECT:
                out.write(b'\n' if listed and mode == 'switch' else b'fallback\n')
            elif cmd == (b'list' if kind == 'export' else b'list for-push'):
                listed = True
                if mode != 'optionless':
                    out.write(b':object-format '+os.environ['FORMAT'].encode()+b'\n')
                if mode in ('current', 'unseen'):
                    path = root/('tip' if mode == 'current' else 'old')
                    out.write(path.read_bytes().strip()+b' '+DEST+b'\n')
                out.write(b'\n')
            elif cmd == INCLUDES:
                assert listed
                if mode == 'cut':
                    out.write(b'ok')
                    return
                out.write({'decline': b'unsupported\n', 'error': b'error private-reply\n',
                           'invalid': b'ok extra\n'}.get(mode, b'ok\n'))
            elif cmd.startswith(b'option '):
                out.write(b'ok\n')
            elif cmd.startswith(b'push ') or cmd == b'export':
                if kind == 'export':
                    assert cmd == b'export'
                    with (root/'stream').open('wb') as stream:
                        while True:
                            line = inp.readline()
                            assert line
                            stream.write(line)
                            if line.startswith(b'data '):
                                stream.write(inp.read(int(line[5:])))
                            if line == b'done\n':
                                break
                else:
                    assert cmd.endswith(b':'+DEST) and read() == b''
                if mode == 'wrong':
                    out.write(b'ok refs/heads/other\n\n')
                elif mode == 'reject':
                    out.write(b'error '+DEST+b' declined\n\n')
                else:
                    out.write(b'ok '+DEST+b'\n\n')
            else:
                raise AssertionError(cmd)
            out.flush()


def check(root, client, fmt):
    git = Path(os.environ['FORI_GIT']).resolve()
    env = dict(PATH=str(root)+':'+os.environ['PATH'], HOME=str(root), LC_ALL='C', GIT_CONFIG_NOSYSTEM='1',
               GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid', GIT_COMMITTER_NAME='Test',
               GIT_COMMITTER_EMAIL='test@example.invalid', DRIVER=str(Path(__file__).resolve()), FORMAT=fmt)
    helper = root/'git-remote-includes'
    helper.write_text('#!/bin/sh\nexec python3 -B "$DRIVER" --serve "$2"\n')
    helper.chmod(0o700)
    log, stream, hook = root/'calls', root/'stream', root/'hook'

    def setup(*args, data=None):
        return sp.check_output([git, *args], cwd=root, env=env, stderr=sp.PIPE, input=data, timeout=10)

    init = ['init', '-q', '--object-format='+fmt]
    setup(*init, '-b', 'main', 'source')
    setup('-C', 'source', 'commit', '--allow-empty', '-qm', 'old')
    old = setup('-C', 'source', 'rev-parse', 'HEAD').strip()
    (root/'old').write_bytes(old)
    setup('-C', 'source', 'commit', '--allow-empty', '-qm', 'tip')
    tip = setup('-C', 'source', 'rev-parse', 'HEAD').strip()
    (root/'tip').write_bytes(tip)
    script = root/'source/.git/hooks/pre-push'
    script.write_text('#!/bin/sh\ncat >"$HOME/hook"\ntest ! -f "$HOME/veto"\n')
    script.chmod(0o700)
    count = 0
    yes, no = '--force-if-includes', '--no-force-if-includes'
    lease = '--force-with-lease=refs/heads/new:'
    value = '--push-option=checked'
    cas = b'option cas '+DEST+b':'+b'0'*len(tip)

    def invoke(tool, kind, mode, flags, configured=False):
        nonlocal count
        count += 1
        remote = 'peer'+str(count)
        prefix = 'refs/remotes/'+remote+'/'
        if mode == 'unseen':
            setup('-C', 'source', 'update-ref', prefix+'new', old)
        log.write_bytes(b'')
        hook.unlink(missing_ok=True)
        stream.unlink(missing_ok=True)
        result = sp.run([tool, '-C', 'source', '-c', 'protocol.includes.allow=always',
                         '-c', f'remote.{remote}.url=includes::{kind}-{mode}',
                         '-c', f'remote.{remote}.fetch=+refs/heads/*:{prefix}*',
                         '-c', 'push.useForceIfIncludes='+str(configured).lower(),
                         'push', '--porcelain', *flags, remote, b'main:'+DEST],
                        cwd=root, env=env, capture_output=True, timeout=15)
        calls = log.read_bytes().splitlines()
        assert calls.count(b'capabilities') == 1, (mode, calls, result.stderr[:180])
        sent = [c for c in calls if c == b'export' or c.startswith(b'push ')]
        assert len(sent) <= 1 and stream.exists() == (b'export' in calls), calls
        assert setup('-C', 'source', 'rev-parse', 'HEAD').strip() == tip
        assert not setup('-C', 'source', 'for-each-ref', 'refs/internal')
        tracked = setup('-C', 'source', 'for-each-ref', '--format=%(objectname) %(refname)', prefix)
        return result, calls, sent, tracked.replace(prefix.encode(), b'refs/heads/')

    def pair(kind, mode, flags, configured=False):
        expected = []
        if lease in flags:
            expected.append(cas)
        if '--atomic' in flags:
            expected.append(ATOMIC)
        if next((flag == yes for flag in reversed(flags) if flag in (yes, no)), configured):
            expected.append(INCLUDES)
        if value in flags:
            expected.append(VALUE)
        outputs = []
        for tool in (git, client):
            result, calls, sent, tracked = invoke(tool, kind, mode, flags, configured)
            assert result.returncode == int(mode == 'reject'), (tool.name, kind, mode, result.stderr[:180], calls)
            listing = b'list' if kind == 'export' else b'list for-push'
            assert calls.count(listing) == len(sent) == 1 and hook.exists(), calls
            assert calls.count(CONNECT) == (0 if mode == 'plain' else 2), calls
            assert calls[calls.index(listing)+1:calls.index(sent[0])] == ([] if mode == 'plain' else [CONNECT])+expected, calls
            assert [c for c in calls if c.startswith(b'option force-if-includes ')] == [c for c in expected if c == INCLUDES], calls
            assert tracked == (b'' if mode == 'reject' else tip+b' '+DEST+b'\n'), tracked
            if kind == 'export':
                receiver = 'peer'+str(count)
                setup(*init, '--bare', receiver)
                setup('-C', receiver, 'fast-import', '--quiet', '--done', data=stream.read_bytes())
                assert setup('-C', receiver, 'for-each-ref', '--format=%(objectname) %(refname)') == tip+b' '+DEST+b'\n'
                setup('-C', receiver, 'fsck', '--strict')
            outputs.append(result.stdout)
        if mode != 'reject':
            assert outputs[0] == outputs[1], outputs
        print(fmt, kind, mode, flags, 'paired', flush=True)

    for kind in ('batch', 'export'):
        pair(kind, 'plain', [yes])
        pair(kind, 'fallback', [value], True)
        pair(kind, 'fallback', [no], True)
        pair(kind, 'reject', [no, yes, value])
        if kind == 'batch':
            pair(kind, 'fallback', [lease, '--atomic', yes, value])
        for tool in (git, client):
            result, calls, sent, tracked = invoke(tool, kind, 'decline', [yes, value])
            assert result.returncode == 128 and not sent and not tracked, (kind, tool.name, calls, result.stderr)
            assert calls.count(INCLUDES) == 1 and VALUE not in calls, calls
            if tool != git:
                assert not hook.exists()
        print(fmt, kind, 'required inclusion rejected before dispatch paired', flush=True)
        if client == git:
            continue
        for mode in ('decline', 'cut', 'error', 'invalid', 'switch', 'optionless'):
            result, calls, sent, tracked = invoke(client, kind, mode, [yes])
            assert result.returncode and not sent and not tracked and not hook.exists(), (kind, mode, calls, result.stderr)
            assert calls.count(INCLUDES) == int(mode not in ('switch', 'optionless')), calls
            assert b'private-reply' not in result.stderr, result.stderr[:180]
        veto = root/'veto'
        veto.touch()
        result, calls, sent, tracked = invoke(client, kind, 'fallback', [yes])
        assert result.returncode and hook.exists() and not sent and not tracked and calls.count(INCLUDES) == 1, calls
        veto.unlink()
        result, calls, sent, tracked = invoke(client, kind, 'wrong', [yes])
        assert result.returncode and not tracked and len(sent) == calls.count(INCLUDES) == 1, calls
        print(fmt, kind, 'seven pre-hook failures, veto and bad report without replay', flush=True)
        pair(kind, 'plain', [yes, value])
    # A matching tracking ref alone is not evidence from the destination branch's reflog.
    for mode in ('current', 'unseen'):
        outputs = []
        for tool in (git, client):
            flags = [yes] if mode == 'current' else [yes, '--force-with-lease']
            result, calls, sent, tracked = invoke(tool, 'batch', mode, flags)
            assert result.returncode == int(mode == 'unseen') and not sent and INCLUDES not in calls, calls
            assert not any(c.startswith(b'option cas ') for c in calls), calls
            if mode == 'unseen':
                assert b'remote ref updated since checkout' in result.stdout, result.stdout
                assert tracked == old+b' '+DEST+b'\n', tracked
            outputs.append((result.stdout, tracked))
        assert outputs[0] == outputs[1], outputs
        print(fmt, mode, 'no inclusion or lease option without updates paired', flush=True)


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(*sys.argv[2].split('-', 1))
    else:
        for algorithm in ('sha1', 'sha256'):
            with tempfile.TemporaryDirectory() as tmp:
                check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), algorithm)
