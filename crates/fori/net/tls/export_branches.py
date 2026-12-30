"""Compare one helper export covering multiple new branches and per-ref decisions."""
import os
from pathlib import Path
import subprocess as sp
import sys
import tempfile


DEST = [b'refs/heads/new', b'refs/heads/topic/a', b'refs/heads/topic/b']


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
            return raw.rstrip(b'\n')

        assert read() == b'capabilities'
        out.write(b'export\noption\nobject-format\nno-private-update\nrefspec refs/heads/*:refs/internal/*\n')
        if mode == 'fallback':
            out.write(b'connect\n')
        out.write(b'\n')
        out.flush()
        while True:
            cmd = read()
            if not cmd:
                return
            if cmd.startswith(b'option '):
                out.write(b'ok\n')
            elif cmd == b'connect git-receive-pack':
                out.write(b'fallback\n')
            elif cmd == b'list':
                out.write(b':object-format '+os.environ['FORMAT'].encode()+b'\n')
                if mode == 'occupied':
                    out.write((root/'tip').read_bytes().strip()+b' '+DEST[0]+b'\n')
                out.write(b'\n')
            elif cmd == b'export':
                data = bytearray()
                while True:
                    line = inp.readline()
                    assert line
                    data.extend(line)
                    if line.startswith(b'data '):
                        data.extend(inp.read(int(line[5:])))
                    if line == b'done\n':
                        break
                (root/'stream').write_bytes(data)
                rows = [b'ok '+name for name in DEST]
                if mode == 'partial':
                    rows[0] = b'error '+DEST[0]+b' declined'
                if mode == 'middle':
                    rows[1] = b'error '+DEST[1]+b' declined'
                    rows = rows[1:]+rows[:1]
                if mode == 'ends':
                    for i in (0, 2):
                        rows[i] = b'error '+DEST[i]+b' declined'
                if mode in ('reverse', 'partial', 'ends'):
                    rows.reverse()
                if mode == 'contradict':
                    rows.append(b'error '+DEST[0]+b' declined')
                if mode == 'source':
                    rows[1] = b'ok refs/heads/alias'
                if mode == 'missing':
                    rows.pop()
                if mode == 'duplicate':
                    rows[2] = rows[0]
                if mode == 'extra':
                    rows.append(b'ok refs/heads/other')
                if mode == 'malformed':
                    rows[1] = b'ok '+DEST[1]+b' extra'
                if mode == 'cut':
                    out.write(rows[0]+b'\n'+rows[1])
                    return
                out.write(b'\n'.join(rows)+b'\n\n')
                out.flush()
                if mode == 'late':
                    assert inp.readline() == b'\n'
                    out.write(b'extra\n')
                    return
            else:
                raise AssertionError(cmd)
            out.flush()


def check(root, client, fmt):
    git = Path(os.environ['FORI_GIT']).resolve()
    env = dict(PATH=str(root)+':'+os.environ['PATH'], HOME=str(root), LC_ALL='C', GIT_CONFIG_NOSYSTEM='1',
               GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid', GIT_COMMITTER_NAME='Test',
               GIT_COMMITTER_EMAIL='test@example.invalid', DRIVER=str(Path(__file__).resolve()), FORMAT=fmt)
    helper = root/'git-remote-exportmany'
    helper.write_text('#!/bin/sh\nexec python3 "$DRIVER" --serve "$2"\n')
    helper.chmod(0o700)
    log, stream = root/'calls', root/'stream'

    def setup(*args, data=None):
        return sp.check_output([git, *args], cwd=root, env=env, input=data, stderr=sp.PIPE, timeout=10)

    init = ['init', '-q', '--object-format='+fmt]
    setup(*init, '-b', 'main', 'source')
    for branch in ('base', 'middle', 'last'):
        (root/'source/data').write_bytes(branch.encode()+b'\ndone\n\x00')
        setup('-C', 'source', 'add', 'data')
        setup('-C', 'source', 'commit', '-qm', branch)
        setup('-C', 'source', 'branch', branch)
    setup('-C', 'source', 'checkout', '-qb', 'side', 'base')
    setup('-C', 'source', 'commit', '-qm', 'side', '--allow-empty')
    setup('-C', 'source', 'checkout', '-q', 'main')
    (root/'tip').write_bytes(setup('-C', 'source', 'rev-parse', 'main'))
    heads = setup('-C', 'source', 'for-each-ref', 'refs/heads')
    count = 0

    def invoke(tool, mode, names, flags=(), dest=DEST):
        nonlocal count
        count += 1
        remote = 'test'+str(count)
        log.write_bytes(b'')
        stream.unlink(missing_ok=True)
        specs = [name.encode()+b':'+dst for name, dst in zip(names, dest, strict=True)]
        prefix = 'refs/remotes/'+remote+'/'
        result = sp.run([tool, '-C', 'source', '-c', 'protocol.exportmany.allow=always',
                         '-c', f'remote.{remote}.url=exportmany::{mode}',
                         '-c', f'remote.{remote}.fetch=+refs/heads/*:{prefix}*',
                         'push', '--porcelain', *flags, remote, *specs], cwd=root, env=env,
                        capture_output=True, timeout=15)
        calls = log.read_bytes().splitlines()
        assert calls.count(b'capabilities') == calls.count(b'list') == 1, (mode, calls, result.stderr[:200])
        assert calls.count(b'export') <= 1, calls
        assert setup('-C', 'source', 'for-each-ref', 'refs/heads') == heads
        assert not setup('-C', 'source', 'for-each-ref', 'refs/internal')
        tracked = setup('-C', 'source', 'for-each-ref', '--format=%(objectname) %(refname)', prefix)
        return result, calls, tracked.replace(prefix.encode(), b'refs/heads/')

    def pair(mode, names):
        expected = [setup('-C', 'source', 'rev-parse', src).strip()+b' '+dst+b'\n'
                    for src, dst in zip(names, DEST, strict=True)]
        outputs = []
        for tool in (git, client):
            result, calls, tracked = invoke(tool, mode, names)
            outputs.append(result.stdout)
            assert result.returncode == int(mode == 'partial'), (mode, tool.name, result.stderr[:200], calls)
            assert calls.count(b'export') == 1 and calls.count(b'connect git-receive-pack') == 2*int(mode == 'fallback')
            assert tracked == b''.join(expected[1:] if mode == 'partial' else expected), (mode, tool.name, tracked)
            receiver = 'peer'+str(count)
            setup(*init, '--bare', receiver)
            setup('-C', receiver, 'fast-import', '--quiet', '--done', data=stream.read_bytes())
            actual = setup('-C', receiver, 'for-each-ref', '--format=%(objectname) %(refname)')
            assert actual == b''.join(expected), (mode, tool.name, actual, expected)
            setup('-C', receiver, 'fsck', '--strict')
        if mode == 'partial':
            for output in outputs:
                assert b'!\trefs/heads/main:refs/heads/new\t' in output, output
                assert output.count(b'*\t') == 2, output
        else:
            assert outputs[0] == outputs[1], outputs
        print(fmt, mode, names, 'paired', flush=True)

    names = ['main', 'base', 'side']
    pair('plain', names)
    pair('reverse', ['base', 'middle', 'main'])
    pair('partial', names)
    pair('fallback', ['side', 'main', 'middle'])
    if client == git:
        return
    for mode in ('missing', 'duplicate', 'extra', 'malformed', 'cut', 'late'):
        result, calls, tracked = invoke(client, mode, names)
        assert result.returncode and not tracked and calls.count(b'export') == 1 and stream.exists(), (mode, calls, tracked)
    print(fmt, 'six failed reports without tracking or replay', flush=True)
    for mode, sources, flags, dest in (
            ('occupied', names, [], DEST), ('plain', names, ['--atomic'], DEST),
            ('plain', ['main', 'last', 'side'], [], [DEST[0], b'refs/notes/second', DEST[2]]),
            ('plain', names, [], [*DEST[:2], b'refs/tags/tag']),
            ('plain', names, [], [*DEST[:2], DEST[1]+b'/child'])):
        result, calls, tracked = invoke(client, mode, sources, flags, dest)
        assert result.returncode and b'export' not in calls and not stream.exists() and not tracked, (mode, dest, calls)
    many = [b'refs/heads/b'+str(i).encode() for i in range(257)]
    result, calls, tracked = invoke(client, 'plain', ['main']*len(many), dest=many)
    assert result.returncode and b'at most 256 branches' in result.stderr and not tracked, result.stderr[:180]
    assert b'export' not in calls and not stream.exists()
    result, calls, tracked = invoke(client, 'plain', names, ['--dry-run'])
    assert result.returncode == 0 and not tracked and b'export' not in calls
    print(fmt, 'six denied batches and preview sent no export', flush=True)
    pair('plain', names)


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(sys.argv[2])
    else:
        for algorithm in ('sha1', 'sha256'):
            with tempfile.TemporaryDirectory() as tmp:
                check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), algorithm)
