"""Compare raw helper ref names, quoted leases and the branch actually exported."""
import os
from pathlib import Path
import subprocess as sp
import sys
import tempfile


def serve(mode):
    home = Path(os.environ['HOME'])
    name = (home/'name').read_bytes()
    fmt = os.environ['FORMAT'].encode()
    inp, out = sys.stdin.buffer, sys.stdout.buffer
    with (home/'calls').open('ab') as log:
        def read():
            raw = inp.readline()
            if not raw:
                sys.exit(0)
            log.write(raw)
            log.flush()
            return raw.rstrip(b'\n')

        assert read() == b'capabilities'
        if mode.startswith('export'):
            out.write(b'export\nrefspec refs/heads/*:refs/internal/*\nno-private-update\n')
        else:
            out.write(b'push\n')
        out.write(b'option\nobject-format\n\n')
        out.flush()
        while True:
            cmd = read()
            if not cmd:
                return
            if cmd.startswith(b'option '):
                refuse = cmd.startswith(b'option cas ') and mode == 'decline'
                out.write(b'unsupported\n' if refuse else b'ok\n')
            elif cmd in (b'list', b'list for-push'):
                out.write(b':object-format '+fmt+b'\n')
                if mode in ('advance', 'stale'):
                    out.write((home/'parent').read_bytes().strip()+b' '+name+b'\n')
                out.write(b'\n')
            elif cmd.startswith(b'push '):
                assert cmd.endswith(b':'+name) and not read(), cmd
                out.write(b'ok '+name+b'\n\n')
            elif cmd == b'export':
                stream = bytearray()
                while True:
                    row = inp.readline()
                    assert row
                    stream.extend(row)
                    if row.startswith(b'data '):
                        stream.extend(inp.read(int(row[5:])))
                    if row == b'done\n':
                        break
                (home/'stream').write_bytes(stream)
                if mode == 'export-reject':
                    out.write(b'error '+name+b' declined\n\n')
                elif mode == 'export-wrong':
                    out.write(b'ok '+name.decode(errors='replace').encode()+b'\n\n')
                elif mode == 'export-prefix':
                    out.write(b'error '+name+b'other declined\n\n')
                else:
                    out.write(b'ok '+name+b'\n\n')
            else:
                raise AssertionError(cmd)
            out.flush()


def check(root, client, fmt):
    git = Path(os.environ['FORI_GIT']).resolve()
    env = dict(PATH=str(root)+':'+os.environ['PATH'], HOME=str(root), LC_ALL='C', GIT_CONFIG_NOSYSTEM='1',
               GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid', GIT_COMMITTER_NAME='Test',
               GIT_COMMITTER_EMAIL='test@example.invalid', DRIVER=str(Path(__file__).resolve()), FORMAT=fmt)
    helper = root/'git-remote-rawref'
    helper.write_text('#!/bin/sh\nexec python3 "$DRIVER" --serve "$2"\n')
    helper.chmod(0o700)
    stream, log = root/'stream', root/'calls'

    def run(*args, data=None):
        return sp.check_output([git, *args], cwd=root, env=env, input=data, stderr=sp.PIPE, timeout=10)

    init = ['init', '-q', '--object-format='+fmt, '--ref-format=reftable']
    run(*init, '-b', 'main', 'source')
    run('-C', 'source', 'commit', '--allow-empty', '-qm', 'base')
    parent = run('-C', 'source', 'rev-parse', 'HEAD').strip()
    (root/'parent').write_bytes(parent)
    (root/'source/data').write_bytes(b'done\n\x00\xff')
    run('-C', 'source', 'add', 'data')
    run('-C', 'source', 'commit', '-qm', 'tip')
    tip = run('-C', 'source', 'rev-parse', 'HEAD').strip()
    before = run('-C', 'source', 'for-each-ref')
    opaque = b'refs/heads/topic/\xff'
    quoted = b'refs/heads/a"b'
    utf8 = 'refs/heads/caf\xe9'.encode()
    zero = b'0'*len(tip)

    def invoke(tool, mode, name, high=None):
        log.write_bytes(b'')
        stream.unlink(missing_ok=True)
        (root/'name').write_bytes(name)
        args = [tool, '-C', 'source', '-c', 'protocol.rawref.allow=always']
        if high is not None:
            args.extend(['-c', 'core.quotePath='+str(high).lower()])
        args.extend(['push', '--porcelain'])
        if not mode.startswith('export'):
            expected = parent if mode == 'advance' else b''
            args.append(b'--force-with-lease='+name+b':'+expected)
        result = sp.run([*args, 'rawref::'+mode, b'main:'+name], cwd=root, env=env,
                        capture_output=True, timeout=15)
        calls = log.read_bytes().splitlines()
        assert calls.count(b'capabilities') == 1 and run('-C', 'source', 'for-each-ref') == before, (mode, calls)
        return result, calls

    def lease(mode, name, value, high=None):
        for tool in (git, client):
            result, calls = invoke(tool, mode, name, high)
            assert result.returncode == 0, (mode, name, tool.name, result.stderr[:180], calls)
            options = [c for c in calls if c.startswith(b'option cas ')]
            assert options == [b'option cas '+value], (mode, name, tool.name, options, value)
            pushes = [c for c in calls if c.startswith(b'push ')]
            assert len(pushes) == 1 and pushes[0].endswith(b':'+name), pushes
            assert calls.index(b'list for-push') < calls.index(options[0]) < calls.index(pushes[0])
        print(fmt, mode, name, high, 'lease paired', flush=True)

    lease('create', quoted, b'"refs/heads/a\\"b:'+zero+b'"')
    lease('create', utf8, b'"refs/heads/caf\\303\\251:'+zero+b'"', True)
    lease('create', utf8, utf8+b':'+zero, False)
    lease('create', opaque, b'"refs/heads/topic/\\377:'+zero+b'"')
    lease('create', opaque, opaque+b':'+zero, False)
    lease('advance', opaque, b'"refs/heads/topic/\\377:'+parent+b'"')
    lease('advance', quoted, b'"refs/heads/a\\"b:'+parent+b'"', False)

    def export(mode, name, index):
        outputs = []
        for n, tool in enumerate((git, client)):
            result, calls = invoke(tool, mode, name)
            assert result.returncode == int(mode == 'export-reject'), (mode, name, tool.name, result.stderr[:180], calls)
            assert calls.count(b'export') == 1 and not any(c.startswith(b'option cas ') for c in calls), calls
            outputs.append(result.stdout)
            repo = f'receiver-{index}-{n}'
            run(*init, '--bare', repo)
            run('-C', repo, 'fast-import', '--quiet', '--done', data=stream.read_bytes())
            refs = run('-C', repo, 'for-each-ref', '--format=%(objectname) %(refname)')
            assert refs == tip+b' '+name+b'\n', refs
            run('-C', repo, 'fsck', '--strict')
        if mode == 'export':
            assert outputs[0] == outputs[1], outputs
        print(fmt, mode, name, 'paired', flush=True)

    for i, name in enumerate((opaque, quoted, utf8)):
        export('export', name, i)
    export('export-reject', opaque, 3)
    if client == git:
        return
    # The final newline counts toward the helper's bounded status record.
    prefix = b'refs/heads/'
    largest = prefix+b'a'*(8192-len(b'ok \n')-len(prefix))
    result, calls = invoke(client, 'create', largest)
    assert result.returncode == 0 and sum(c.startswith(b'push ') for c in calls) == 1, result.stderr[:150]
    for mode in ('create', 'export'):
        result, calls = invoke(client, mode, largest+b'b')
        assert result.returncode and b'remote helper push name too long' in result.stderr, result.stderr[:150]
        assert not any(c.startswith((b'push ', b'option cas ', b'export')) for c in calls)
    print(fmt, 'status boundary passed; oversized names refused before dispatch', flush=True)
    for mode in ('decline', 'stale'):
        result, calls = invoke(client, mode, opaque)
        assert result.returncode and not any(c.startswith(b'push ') for c in calls), (mode, calls)
        assert sum(c.startswith(b'option cas ') for c in calls) == int(mode == 'decline'), calls
    for mode in ('export-wrong', 'export-prefix'):
        result, calls = invoke(client, mode, opaque)
        assert result.returncode == 128 and calls.count(b'export') == 1, (mode, result.returncode, calls)
        assert b'invalid helper export status' in result.stderr, result.stderr
    print(fmt, 'lease refusals and mismatched status without replay passed', flush=True)
    export('export', opaque, 4)


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(sys.argv[2])
    else:
        for algorithm in ('sha1', 'sha256'):
            with tempfile.TemporaryDirectory() as tmp:
                check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), algorithm)
