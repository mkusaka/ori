"""Compare required batch push options, their quoting and their pre-dispatch failure boundary."""
import os
from pathlib import Path
import subprocess as sp
import sys
import tempfile


DEST = b'refs/heads/new'
SECOND = b'refs/heads/other'
OPTION = b'option push-option '
CONNECT = b'connect git-receive-pack'


def serve(mode):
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
        if mode != 'optionless':
            out.write(b'option\nobject-format\n')
        if mode in ('fallback', 'switch'):
            out.write(b'connect\n')
        if mode == 'export':
            out.write(b'export\nrefspec refs/heads/*:refs/internal/*\nno-private-update\n')
        else:
            out.write(b'push\n')
        out.write(b'\n')
        out.flush()
        listed = False
        options = 0
        while True:
            cmd = read()
            if not cmd:
                return
            if cmd == CONNECT:
                out.write(b'\n' if listed and mode == 'switch' else b'fallback\n')
            elif cmd.startswith(OPTION):
                assert listed
                options += 1
                if mode == 'decline' or mode == 'second' and options == 2:
                    out.write(b'unsupported\n')
                elif mode == 'error':
                    out.write(b'error private-reply\n')
                elif mode == 'bad':
                    out.write(b'ok extra\n')
                elif mode == 'cut':
                    out.write(b'ok')
                    return
                else:
                    out.write(b'ok\n')
            elif cmd.startswith(b'option '):
                out.write(b'ok\n')
            elif cmd == (b'list' if mode == 'export' else b'list for-push'):
                listed = True
                if mode != 'optionless':
                    out.write(b':object-format '+os.environ['FORMAT'].encode()+b'\n')
                if mode == 'current':
                    out.write((root/'tip').read_bytes().strip()+b' '+DEST+b'\n')
                out.write(b'\n')
            elif cmd.startswith(b'push '):
                names = []
                while cmd:
                    assert cmd.startswith(b'push ')
                    names.append(cmd.split(b':', 1)[1])
                    cmd = read()
                for name in reversed(names):
                    if mode == 'reject' and name == DEST:
                        out.write(b'error '+name+b' declined\n')
                    else:
                        out.write(b'ok '+name+b'\n')
                out.write(b'\n')
            else:
                raise AssertionError(cmd)
            out.flush()


def check(root, client, fmt):
    git = Path(os.environ['FORI_GIT']).resolve()
    env = dict(PATH=str(root)+':'+os.environ['PATH'], HOME=str(root), LC_ALL='C', GIT_CONFIG_NOSYSTEM='1',
               GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid', GIT_COMMITTER_NAME='Test',
               GIT_COMMITTER_EMAIL='test@example.invalid', DRIVER=str(Path(__file__).resolve()), FORMAT=fmt)
    helper = root/'git-remote-required'
    helper.write_text('#!/bin/sh\nexec python3 -B "$DRIVER" --serve "$2"\n')
    helper.chmod(0o700)
    log, hook = root/'calls', root/'hook'

    def setup(*args):
        return sp.check_output([git, *args], cwd=root, env=env, stderr=sp.PIPE, timeout=10)

    setup('init', '-q', '--object-format='+fmt, '-b', 'main', 'source')
    setup('-C', 'source', 'commit', '--allow-empty', '-qm', 'tip')
    tip = setup('-C', 'source', 'rev-parse', 'HEAD').strip()
    (root/'tip').write_bytes(tip)
    script = root/'source/.git/hooks/pre-push'
    script.write_text('#!/bin/sh\ncat >>"$HOME/hook"\n')
    script.chmod(0o700)
    count = 0

    def invoke(tool, mode, values, flags=(), config=(), two=False):
        nonlocal count
        count += 1
        remote = 'peer'+str(count)
        prefix = 'refs/remotes/'+remote+'/'
        log.write_bytes(b'')
        hook.unlink(missing_ok=True)
        args = [tool, '-C', 'source', '-c', 'protocol.required.allow=always',
                '-c', f'remote.{remote}.url=required::{mode}', '-c', f'remote.{remote}.fetch=+refs/heads/*:{prefix}*']
        for value in config:
            args.extend(['-c', value])
        args.extend(['push', '--porcelain', *flags])
        for value in values:
            args.extend(['-o', value])
        args.extend([remote, b'main:'+DEST])
        if two:
            args.append(b'main:'+SECOND)
        result = sp.run(args, cwd=root, env=env, capture_output=True, timeout=15)
        calls = log.read_bytes().split(b'\n')
        assert calls.count(b'capabilities') <= 1 and calls.count(b'list for-push') <= 1, calls
        assert setup('-C', 'source', 'rev-parse', 'HEAD').strip() == tip
        assert not setup('-C', 'source', 'for-each-ref', 'refs/internal')
        refs = setup('-C', 'source', 'for-each-ref', '--format=%(objectname) %(refname)', prefix)
        options = [c[len(OPTION):] for c in calls if c.startswith(OPTION)]
        pushes = [c.split(b':', 1)[1] for c in calls if c.startswith(b'push ')]
        return result, calls, options, pushes, refs.replace(prefix.encode(), b'refs/heads/')

    def pair(mode, values, expected, flags=(), config=(), two=False):
        outputs = []
        for tool in (git, client):
            result, calls, options, pushes, refs = invoke(tool, mode, values, flags, config, two)
            assert result.returncode == int(mode == 'reject'), (tool.name, mode, result.stderr[:200], calls)
            assert options == expected, (mode, options, expected, calls)
            assert pushes == ([DEST, SECOND] if two else [DEST]), pushes
            assert hook.exists() and len(hook.read_bytes().splitlines()) == len(pushes)
            first = calls.index(OPTION+expected[0])
            assert calls.index(b'list for-push') < first
            assert calls[first+len(expected)].startswith(b'push '), calls
            if mode == 'fallback':
                assert calls.count(CONNECT) == 2 and calls[first-1] == CONNECT, calls
            if '--atomic' in flags:
                assert calls.count(b'option atomic true') == 1 and calls.index(b'option atomic true') < first, calls
            if flags and flags[0].startswith('--force-with-lease'):
                assert calls[first-1] == b'option cas '+DEST+b':'+b'0'*len(tip), calls
            tracking = [name for name in pushes if mode != 'reject' or name != DEST]
            assert refs == b''.join(tip+b' '+name+b'\n' for name in tracking), (mode, refs)
            outputs.append(result.stdout)
        if mode != 'reject':
            assert outputs[0] == outputs[1], outputs
        print(fmt, mode, len(expected), 'paired', flush=True)

    values = [b'one', b'two words', b'one', b'']
    pair('plain', values, values)
    pair('fallback', [b' key=value '], [b' key=value '], two=True)
    pair('plain', [b'a"b\\c', b'a\tb\r', b'\x01\x7f'], [b'"a\\"b\\\\c"', b'"a\\tb\\r"', b'"\\001\\177"'])
    pair('plain', [b'\xffx'], [b'"\\377x"'])
    pair('plain', [b'\xffx'], [b'\xffx'], config=['core.quotePath=false'])
    pair('plain', [], [b'alpha', b'beta'], config=['push.pushOption=alpha', 'push.pushOption=beta'])
    pair('plain', [b'override'], [b'override'], config=['push.pushOption=default'])
    pair('plain', [b'after'], [b'after'], flags=['--force-with-lease=refs/heads/new:'])
    pair('reject', [b'once'], [b'once'], two=True)
    pair('plain', [b'group'], [b'group'], flags=['--atomic'], two=True)
    if client == git:
        return
    for mode in ('decline', 'second', 'error', 'bad', 'cut', 'switch', 'export', 'optionless'):
        result, calls, options, pushes, refs = invoke(client, mode, [b'private-value', b'two', b'three'])
        assert result.returncode == 128 and not refs and not pushes and b'export' not in calls, (mode, calls, result.stderr)
        # Export is a wire session: its capability failure follows the normal pre-push hook.
        assert hook.exists() == (mode == 'export'), (mode, calls, result.stderr[:180])
        assert b'private-value' not in result.stderr and b'private-reply' not in result.stderr, (mode, result.stderr[:180])
        count_sent = 0 if mode in ('switch', 'export', 'optionless') else 2 if mode == 'second' else 1
        assert options == [b'private-value', b'two', b'three'][:count_sent], (mode, calls)
    for flag in ('--dry-run', '--signed', '--recurse-submodules=check'):
        result, calls, options, pushes, refs = invoke(client, 'plain', [b'private-value'], flags=[flag])
        assert result.returncode and not options and not pushes and not refs and not hook.exists(), (flag, calls)
    result, calls, options, pushes, refs = invoke(client, 'plain', [b'x\npush injected'])
    assert result.returncode and not any(calls) and not refs and not hook.exists(), calls
    result, calls, options, pushes, refs = invoke(client, 'current', [b'unneeded'])
    assert result.returncode == 0 and not options and not pushes, (calls, result.stderr)
    print(fmt, 'eleven pre-hook refusals, export refused before dispatch and no options on a no-op', flush=True)
    script.write_text('#!/bin/sh\ncat >>"$HOME/hook"\nexit 1\n')
    result, calls, options, pushes, refs = invoke(client, 'fallback', [b'check'], two=True)
    assert result.returncode and hook.exists() and not pushes and not refs, (calls, result.stderr[:180])
    assert options == [b'check'] and calls.count(CONNECT) == 2, calls
    print(fmt, 'hook veto after negotiation prevented both updates', flush=True)
    script.write_text('#!/bin/sh\ncat >>"$HOME/hook"\n')
    pair('fallback', values, values)


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(sys.argv[2])
    else:
        for algorithm in ('sha1', 'sha256'):
            with tempfile.TemporaryDirectory() as tmp:
                check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), algorithm)
