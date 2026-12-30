"""Compare helper push options and check the final command/EOF boundary."""
import os
from pathlib import Path
import subprocess as sp
import sys
import tempfile


def serve(mode):
    root = Path(os.environ['HOME'])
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
        caps = [b'fetch', b'push']
        if mode != 'optionless':
            caps.append(b'option')
        if mode in ('fallback', 'unsupported', 'invalid', 'wire', 'partial'):
            caps.append(b'connect')
        if mode == 'preview':
            caps = [b'option', b'export', b'refspec refs/heads/*:refs/local/*', b'no-private-update']
        out.write(b'\n'.join(caps)+b'\n\n')
        out.flush()
        while True:
            cmd = read()
            if not cmd:
                # Let the client finish its response read before producing any trailing data.
                assert inp.read(1) == b''
                if mode in ('late', 'preview'):
                    # A client that discarded stdout must not get a failure from child exit instead.
                    try:
                        assert os.write(out.fileno(), b'extra\n') == 6
                    except BrokenPipeError:
                        log.write(b'closed early\n')
                    else:
                        log.write(b'trailing sent\n')
                if mode == 'exit':
                    sys.exit(7)
                return
            if cmd.startswith(b'option '):
                response = b'ok\n'
                if cmd.startswith(b'option thin '):
                    if mode == 'unsupported':
                        response = b'unsupported\n'
                    if mode == 'invalid':
                        response = b'unexpected\n'
                    if mode == 'partial':
                        out.write(b'ok')
                        return
                out.write(response)
            elif cmd == b'connect git-receive-pack':
                if mode == 'wire':
                    out.write(b'\n')
                    out.flush()
                    for name in ('GIT_DIR', 'GIT_ALTERNATE_OBJECT_DIRECTORIES', 'GIT_OBJECT_DIRECTORY'):
                        os.environ.pop(name, None)
                    os.execl(os.environ['ORACLE'], 'git', 'receive-pack', str(root/'peer'))
                out.write(b'fallback\n')
            elif cmd == b'list for-push' or (mode == 'preview' and cmd == b'list'):
                out.write(b'\n')
            elif cmd == b'list':
                out.write((root/'tip').read_bytes().strip()+b' refs/heads/main\n@refs/heads/main HEAD\n\n')
            elif cmd.startswith(b'push '):
                assert cmd.endswith(b':refs/heads/new') and read() == b''
                out.write(b'ok refs/heads/new\n\n')
            elif cmd.startswith(b'fetch '):
                assert cmd.endswith(b' refs/heads/main') and read() == b''
                sp.run([os.environ['ORACLE'], 'index-pack', '--stdin'], input=(root/'pack').read_bytes(),
                       stdout=sp.DEVNULL, check=True, timeout=10)
                out.write(b'\n')
            else:
                raise AssertionError(cmd)
            out.flush()


def check(root, client):
    git = Path(os.environ['FORI_GIT']).resolve()
    env = dict(PATH=str(root)+':'+os.environ['PATH'], HOME=str(root), LC_ALL='C', GIT_CONFIG_NOSYSTEM='1',
               GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid', GIT_COMMITTER_NAME='Test',
               GIT_COMMITTER_EMAIL='test@example.invalid', DRIVER=str(Path(__file__).resolve()), ORACLE=str(git))
    helper = root/'git-remote-checkopts'
    helper.write_text('#!/bin/sh\nexec python3 "$DRIVER" --serve "$2"\n')
    helper.chmod(0o700)
    log = root/'calls'

    def setup(*args):
        return sp.check_output([git, *args], cwd=root, env=env, timeout=10, stderr=sp.PIPE)

    setup('init', '-qb', 'main', 'source')
    setup('-C', 'source', 'commit', '-qm', 'tip', '--allow-empty')
    tip = setup('-C', 'source', 'rev-parse', 'HEAD')
    (root/'tip').write_bytes(tip)
    (root/'pack').write_bytes(setup('-C', 'source', 'pack-objects', '--stdout', '--all'))
    setup('init', '--bare', '-q', 'peer')

    def invoke(tool, mode, *args):
        log.write_bytes(b'')
        result = sp.run([tool, '-c', 'protocol.checkopts.allow=always', *args], cwd=root,
                        env=env, timeout=15, capture_output=True)
        calls = log.read_text().splitlines()
        assert calls.count('capabilities') == 1, (mode, calls, result.stderr[:200])
        return result, calls

    def push(tool, mode, flags):
        return invoke(tool, mode, '-C', 'source', 'push', *flags, 'checkopts::'+mode, 'main:refs/heads/new')

    if client != git:
        for mode in ('late', 'exit'):
            result, calls = push(client, mode, [])
            assert result.returncode and sum(c.startswith('push ') for c in calls) == 1, (mode, result.returncode, calls)
            assert mode == 'exit' or calls[-1] == 'trailing sent', calls
        print('late batch push output and exit failed without replay', flush=True)
    for mode, flags, thin in (('direct', [], True), ('fallback', ['--no-thin'], False),
                              ('fallback', ['--no-thin', '--thin'], True), ('unsupported', ['-4'], True),
                              ('optionless', [], None), ('wire', ['-6', '--no-thin'], False),
                              ('wire', ['--no-thin', '--thin', '-4'], True)):
        for tool in (git, client):
            result, calls = push(tool, mode, flags)
            assert result.returncode == 0, (tool.name, mode, result.stderr[:200], calls)
            options = [] if thin is None else ['option progress false', 'option verbosity 1']
            for flag in flags:
                if flag in ('-4', '-6'):
                    options.append('option family ipv'+flag[1:])
            if thin is not None:
                options.append('option thin '+str(thin).lower())
            assert [c for c in calls if c.startswith('option ')] == options, (tool.name, mode, flags, calls)
            assert calls[1:1+len(options)] == options, calls
            if mode == 'wire':
                assert calls[1+len(options):] == ['connect git-receive-pack'], calls
                assert setup('-C', 'peer', 'rev-parse', 'refs/heads/new') == tip
                setup('-C', 'peer', 'fsck', '--strict')
                setup('-C', 'peer', 'update-ref', '-d', 'refs/heads/new', tip.strip())
            else:
                assert calls.count('list for-push') == 1 and sum(c.startswith('push ') for c in calls) == 1, calls
                assert calls.count('connect git-receive-pack') == (2 if mode in ('fallback', 'unsupported') else 0)
        print(mode, flags, 'paired', flush=True)
    if client == git:
        return
    for mode in ('invalid', 'partial'):
        result, calls = push(client, mode, [])
        assert result.returncode and calls[-1] == 'option thin true', calls
    for mode in ('preview', 'late'):
        result, calls = push(client, mode, ['--dry-run'])
        assert result.returncode and calls[-1] == 'trailing sent' and not any(c.startswith(('export', 'push ')) for c in calls), calls
    print('invalid thin replies and trailing dry-run data refused', flush=True)
    setup('init', '-qb', 'local', 'reader')
    for mode in ('late', 'direct'):
        remote = 'checkopts::'+mode
        result, calls = invoke(client, mode, 'ls-remote', remote)
        assert bool(result.returncode) == (mode == 'late') and 'list' in calls, (mode, result.returncode, calls)
        assert mode != 'late' or calls[-1] == 'trailing sent', calls
        assert not any(c.startswith('option thin ') for c in calls)
        result, calls = invoke(client, mode, '-C', 'reader', 'fetch', remote, 'main:refs/heads/copy')
        assert sum(c.startswith('fetch ') for c in calls) == 1, calls
        assert not any(c.startswith('option thin ') for c in calls)
        if mode == 'late':
            assert result.returncode and calls[-1] == 'trailing sent' and not setup('-C', 'reader', 'for-each-ref'), calls
            missing = sp.run([git, '-C', 'reader', 'cat-file', '-e', tip.strip()], cwd=root, env=env, timeout=10)
            assert missing.returncode, 'late helper output published objects'
        else:
            assert result.returncode == 0 and setup('-C', 'reader', 'rev-parse', 'copy') == tip, result.stderr[:200]
            setup('-C', 'reader', 'fsck', '--strict')
    print('late list and fetch refused before object publication; clean retry passed')


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(sys.argv[2])
    else:
        with tempfile.TemporaryDirectory() as tmp:
            check(Path(tmp).resolve(), Path(sys.argv[1]).resolve())
