"""Exercise both directions of a snapshot import while the request is still in flight."""
import os
from pathlib import Path
import shutil
import signal
import subprocess as sp
import sys
import tempfile


MAIN = b'refs/heads/main'


def branches(size):
    # Include both the batch terminator and the final blank command.
    budget = size - len(b'import '+MAIN+b'\n\n\n')
    count = (budget+767)//768
    names = [MAIN]
    for i in range(count):
        prefix = b'refs/heads/topic/%02d-' % i
        length = budget//count + (i < budget % count) - len(b'import \n')
        names.append(prefix.ljust(length, b'x'))
    assert sum(len(name)+8 for name in names)+2 == size
    return names


def serve(mode):
    root = Path(os.environ['HOME'])
    inp, out = sys.stdin.buffer, sys.stdout.buffer
    with (root/'calls').open('ab') as log:
        def read():
            line = inp.readline()
            log.write(line)
            log.flush()
            return line

        assert read() == b'capabilities\n'
        if mode == 'fallback':
            out.write(b'connect\n')
        out.write(b'import\noption\nobject-format\n\n')
        out.flush()
        while True:
            cmd = read()
            if not cmd or cmd == b'\n':
                return
            if cmd.startswith(b'option '):
                out.write(b'ok\n')
            elif cmd == b'connect git-upload-pack\n':
                out.write(b'fallback\n')
            elif cmd == b'list\n':
                out.write((root/'list').read_bytes())
            elif cmd.startswith(b'import '):
                stream = (root/'stream').read_bytes()
                if mode == 'invalid':
                    # Never consume the rest of the request. Importer failure must retire the writer.
                    out.write(b'invalid command\n'+b'# bad input\n'*16384)
                    out.flush()
                    return
                if mode in ('early', 'eof', 'cut', 'late'):
                    feature, stream = stream.split(b'\n', 1)
                    assert feature == b'feature done'
                    out.write(feature+b'\n'+b'# early import output\n'*8192)
                    out.flush()
                while cmd != b'\n':
                    assert cmd.startswith(b'import refs/heads/')
                    cmd = read()
                if mode == 'eof':
                    assert read() == b'\n' and read() == b''
                    (root/'closed').touch()
                out.write(stream[:-5] if mode == 'cut' else stream)
                out.flush()
                if mode != 'eof':
                    assert read() == b'\n'
                if mode == 'late':
                    sys.exit(7)
                return
            else:
                raise AssertionError(cmd)
            out.flush()


def check(root, client, fmt):
    git = Path(os.environ['FORI_GIT']).resolve()
    env = dict(HOME=str(root), PATH=str(root)+':'+os.environ['PATH'], GIT_CONFIG_NOSYSTEM='1', LC_ALL='C',
               GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid', GIT_COMMITTER_NAME='Test',
               GIT_COMMITTER_EMAIL='test@example.invalid', DRIVER=str(Path(__file__).resolve()))
    helper = root/'git-remote-dupleximport'
    helper.write_text('#!/bin/sh\nexec python3 "$DRIVER" --serve "$2"\n')
    helper.chmod(0o700)
    log = root/'calls'

    def setup(*args):
        return sp.check_output([git, *args], cwd=root, env=env, timeout=10, stderr=sp.PIPE)

    setup('init', '-qb', 'main', '--object-format='+fmt, 'source')
    (root/'source/data').write_bytes(b'payload\n')
    setup('-C', 'source', 'add', 'data')
    setup('-C', 'source', 'commit', '-qm', 'snapshot')
    tip = setup('-C', 'source', 'rev-parse', 'HEAD').strip()
    stream = setup('-C', 'source', 'fast-export', '--use-done-feature', 'main')
    assert stream.endswith(b'done\n')
    mark = stream.split(b'commit refs/heads/main\nmark ')[1].splitlines()[0]

    def invoke(tool, mode, size):
        names = branches(size)
        rows = b''.join(tip+b' '+name+b'\n' for name in names)
        (root/'list').write_bytes(b':object-format '+fmt.encode()+b'\n@'+MAIN+b' HEAD\n'+rows+b'\n')
        resets = b''.join(b'reset '+name+b'\nfrom '+mark+b'\n\n' for name in names[1:])
        (root/'stream').write_bytes(stream[:-5]+resets+b'done\n')
        log.write_bytes(b'')
        (root/'closed').unlink(missing_ok=True)
        args = [tool, '-c', 'protocol.dupleximport.allow=always', 'clone', '-q', '--ref-format=reftable',
                'dupleximport::'+mode, 'copy']
        with sp.Popen(args, cwd=root, env=env, start_new_session=True, stdout=sp.PIPE, stderr=sp.PIPE) as child:
            try:
                stdout, stderr = child.communicate(timeout=18)
            except sp.TimeoutExpired:
                os.killpg(child.pid, signal.SIGKILL)
                raise
            result = sp.CompletedProcess(args, child.returncode, stdout, stderr)
        calls = log.read_bytes().splitlines()
        assert calls.count(b'capabilities') == calls.count(b'list') == 1, (mode, result.stderr[:160])
        imports = [line[7:] for line in calls if line.startswith(b'import ')]
        return result, names, imports

    def success(tool, mode, size):
        result, names, imports = invoke(tool, mode, size)
        assert result.returncode == 0, (mode, size, tool.name, result.stderr[:200], len(imports))
        assert set(imports) == set(names), (mode, len(imports))
        if tool != git:
            assert imports == names and log.read_bytes().endswith(b'\n\n\n')
        if mode == 'eof':
            assert (root/'closed').exists()
        assert setup('-C', 'copy', 'symbolic-ref', 'HEAD').strip() == MAIN
        assert (root/'copy/data').read_bytes() == b'payload\n'
        refs = setup('-C', 'copy', 'for-each-ref', '--format=%(objectname) %(refname) %(symref)')
        assert len(refs.splitlines()) == 2*len(names)+1
        assert all(row.startswith(tip+b' ') for row in refs.splitlines())
        setup('-C', 'copy', 'fsck', '--strict')
        shutil.rmtree(root/'copy')
        return result.stdout, refs

    for mode, size in [('plain', 4096), ('fallback', 4097), ('early', 65536)]:
        baseline = success(git, mode, size)
        assert success(client, mode, size) == baseline
        print(fmt, mode, size, 'paired', flush=True)
    if client == git:
        return
    for mode, size in [('limit', 65537), ('cut', 65536), ('late', 65536), ('invalid', 4096), ('invalid', 65536)]:
        result, names, imports = invoke(client, mode, size)
        assert result.returncode == 128 and not (root/'copy').exists(), (mode, size, result.returncode, result.stderr[:160])
        if mode == 'limit':
            assert not imports and b'large remote import batch' in result.stderr
        elif mode == 'invalid':
            assert imports == [MAIN] and b'fatal:' in result.stderr, result.stderr[:160]
        else:
            assert imports == names
    print(fmt, 'five refused batches without publication or replay', flush=True)
    for size in (4096, 65536):
        assert success(client, 'eof', size) == success(git, 'plain', size)
        print(fmt, size, 'native input EOF and retry passed', flush=True)


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(sys.argv[2])
    else:
        for algorithm in ('sha1', 'sha256'):
            with tempfile.TemporaryDirectory() as tmp:
                check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), algorithm)
