"""Check batch helper fallback, lease and required option order before a push."""
import os
from pathlib import Path
import subprocess as sp
import sys
import tempfile


A = b'refs/heads/a'
B = b'refs/heads/b'
C = b'refs/heads/c'
CONNECT = b'connect git-receive-pack'
ATOMIC = b'option atomic true'
VALUE = b'option push-option checked'


def serve(mode):
    root = Path(os.environ['HOME'])
    inp, out = sys.stdin.buffer, sys.stdout.buffer
    old, new = (root/'tips').read_bytes().splitlines()
    with (root/'calls').open('ab') as log:
        def read():
            raw = inp.readline()
            if not raw:
                sys.exit(0)
            log.write(raw)
            log.flush()
            return raw[:-1]

        assert read() == b'capabilities'
        out.write(b'push\noption\nobject-format\n')
        if mode != 'direct':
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
            elif cmd == b'list for-push':
                assert not listed
                listed = True
                out.write(b':object-format '+os.environ['FORMAT'].encode()+b'\n')
                for name in (B, A):
                    tip = new if mode == 'current' or mode == 'skip' and name == A else old
                    out.write(tip+b' '+name+b'\n')
                out.write(b'\n')
            elif cmd.startswith(b'option '):
                decline = (mode == 'cas' and cmd.startswith(b'option cas '+A+b':') or
                           mode == 'atomic' and cmd == ATOMIC or mode == 'value' and cmd == VALUE)
                if mode == 'cut' and cmd == ATOMIC:
                    out.write(b'ok')
                    return
                if mode == 'strict' and cmd == ATOMIC and not listed:
                    decline = True
                out.write(b'unsupported\n' if decline else b'ok\n')
            elif cmd.startswith(b'push '):
                names = []
                while cmd:
                    assert cmd.startswith(b'push ')
                    names.append(cmd.split(b':', 1)[1])
                    cmd = read()
                for name in reversed(names):
                    out.write((b'error '+name+b' denied' if mode == 'mixed' and name == B else b'ok '+name)+b'\n')
                out.write(b'\n')
            else:
                raise AssertionError(cmd)
            out.flush()


def check(root, client, fmt):
    git = Path(os.environ['FORI_GIT']).resolve()
    env = dict(PATH=str(root)+':'+os.environ['PATH'], HOME=str(root), LC_ALL='C', GIT_CONFIG_NOSYSTEM='1',
               GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid', GIT_COMMITTER_NAME='Test',
               GIT_COMMITTER_EMAIL='test@example.invalid', DRIVER=str(Path(__file__).resolve()), FORMAT=fmt)
    helper = root/'git-remote-ordered'
    helper.write_text('#!/bin/sh\nexec python3 -B "$DRIVER" --serve "$2"\n')
    helper.chmod(0o700)
    log, hook = root/'calls', root/'hook'

    def setup(*args):
        return sp.check_output([git, *args], cwd=root, env=env, stderr=sp.PIPE, timeout=10)

    setup('init', '-q', '--object-format='+fmt, '-b', 'main', 'source')
    for name in ('old', 'new'):
        setup('-C', 'source', 'commit', '--allow-empty', '-qm', name)
    old, new = setup('-C', 'source', 'rev-parse', 'HEAD~1', 'HEAD').splitlines()
    (root/'tips').write_bytes(old+b'\n'+new+b'\n')
    script = root/'source/.git/hooks/pre-push'
    script.write_text('#!/bin/sh\ncat >"$HOME/hook"\ntest ! -f "$HOME/veto"\n')
    script.chmod(0o700)
    count = 0

    def invoke(tool, mode, leases=True, atomic=True, value=True, dry=False):
        nonlocal count
        count += 1
        remote = 'peer'+str(count)
        prefix = 'refs/remotes/'+remote+'/'
        log.write_bytes(b'')
        hook.unlink(missing_ok=True)
        args = [tool, '-C', 'source', '-c', 'protocol.ordered.allow=always',
                '-c', f'remote.{remote}.url=ordered::{mode}', '-c', f'remote.{remote}.fetch=+refs/heads/*:{prefix}*',
                'push', '--porcelain']
        if atomic:
            args.append('--atomic')
        if value:
            args.extend(['-o', 'checked'])
        if dry:
            args.append('--dry-run')
        requested = [A, B] if mode == 'current' else [A, C, B]
        if mode == 'oversized':
            requested.append(b'refs/heads/'+b'x'*8200)
        if leases:
            for name in requested:
                expected = new if mode == 'current' or mode == 'skip' and name == A else old
                args.append(b'--force-with-lease='+name+b':'+(expected if name in (A, B) else b''))
        args.append(remote)
        args.extend(b'main:'+name for name in requested)
        result = sp.run(args, cwd=root, env=env, capture_output=True, timeout=15)
        calls = log.read_bytes().splitlines()
        assert calls.count(b'capabilities') == 1 and calls.count(b'list for-push') <= 1, calls
        assert setup('-C', 'source', 'rev-parse', 'HEAD').strip() == new
        tracked = setup('-C', 'source', 'for-each-ref', '--format=%(objectname) %(refname)', prefix)
        pushes = [cmd.split(b':', 1)[1] for cmd in calls if cmd.startswith(b'push ')]
        if pushes:
            first = next(i for i, cmd in enumerate(calls) if cmd.startswith(b'push '))
            assert all(cmd.startswith(b'push ') for cmd in calls[first:first+len(pushes)]), calls
            assert not any(calls[first+len(pushes):]), calls
            if tool != git and leases:
                assert all(cmd.startswith(b'push +') for cmd in calls[first:first+len(pushes)]), calls
        transcript = [cmd for cmd in calls if cmd in (CONNECT, ATOMIC, VALUE, b'list for-push') or cmd.startswith(b'option cas ')]
        return result, transcript, pushes, tracked.replace(prefix.encode(), b'refs/heads/')

    def cas(name):
        return b'option cas '+name+b':'+(b'0'*len(old) if name == C else old)

    def pair(mode, leases=True, atomic=True, value=True):
        ordered = [B, C] if mode == 'skip' else [B, A, C]
        phases = [b'list for-push'] if mode == 'direct' else [CONNECT, b'list for-push', CONNECT]
        if leases:
            phases.extend(map(cas, ordered))
        if atomic:
            phases.append(ATOMIC)
        if value:
            phases.append(VALUE)
        outputs = []
        for tool in (git, client):
            result, transcript, pushes, tracked = invoke(tool, mode, leases, atomic, value)
            assert result.returncode == 0, (mode, tool.name, result.stderr[:200], transcript)
            assert transcript == phases and pushes == ordered, (mode, tool.name, transcript, pushes, phases)
            assert len(hook.read_bytes().splitlines()) == len(ordered)
            assert tracked == b''.join(new+b' '+name+b'\n' for name in (A, B, C)), tracked
            outputs.append(result.stdout)
        assert outputs[0] == outputs[1], outputs
        print(fmt, mode, leases, atomic, value, 'paired', flush=True)

    pair('strict')
    pair('direct')
    pair('fallback', value=False)
    pair('fallback', atomic=False)
    pair('fallback', leases=False)
    pair('fallback', atomic=False, value=False)
    pair('fallback', leases=False, value=False)
    pair('skip')
    if client == git:
        return
    phases = [CONNECT, b'list for-push', CONNECT, cas(B), cas(A), cas(C), ATOMIC, VALUE]
    for mode, stop in [('switch', 3), ('cas', 5), ('atomic', 7), ('cut', 7), ('value', 8)]:
        result, transcript, pushes, tracked = invoke(client, mode)
        assert result.returncode and not hook.exists() and not pushes and not tracked, (mode, transcript, result.stderr)
        assert transcript == phases[:stop], (mode, transcript)
    # Validate every destination before sending even the first lease.
    result, transcript, pushes, tracked = invoke(client, 'oversized')
    assert result.returncode and b'remote helper push name too long' in result.stderr, result.stderr[:180]
    assert not pushes and not tracked and not hook.exists() and transcript == phases[:2], transcript
    result, transcript, pushes, tracked = invoke(client, 'mixed')
    assert result.returncode and not tracked and pushes == [B, A, C] and transcript == phases, (transcript, pushes)
    result, transcript, pushes, tracked = invoke(client, 'current')
    assert result.returncode == 0 and not pushes and transcript == phases[:2], (transcript, result.stderr)
    result, transcript, pushes, tracked = invoke(client, 'fallback', value=False, dry=True)
    assert result.returncode == 0 and not pushes and not tracked, (transcript, result.stderr)
    veto = root/'veto'
    veto.touch()
    result, transcript, pushes, tracked = invoke(client, 'fallback')
    assert result.returncode and hook.exists() and not pushes and not tracked and transcript == phases, transcript
    veto.unlink()
    print(fmt, 'six pre-hook failures, mixed atomic reports, no-op, preview and veto guarded', flush=True)
    pair('strict')


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(sys.argv[2])
    else:
        for algorithm in ('sha1', 'sha256'):
            with tempfile.TemporaryDirectory() as tmp:
                check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), algorithm)
