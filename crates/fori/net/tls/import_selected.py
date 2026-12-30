"""Compare explicit single-branch helper imports, including shared remote tips."""
import os
from pathlib import Path
import shutil
import subprocess as sp
import sys
import tempfile


def serve(mode):
    root = Path(os.environ['HOME'])
    inp, out = sys.stdin.buffer, sys.stdout.buffer
    with (root/'calls').open('ab') as calls:
        def read():
            raw = inp.readline()
            if not raw:
                sys.exit(0)
            calls.write(raw)
            calls.flush()
            return raw.rstrip(b'\n')

        assert read() == b'capabilities'
        if mode in ('fallback', 'switch'):
            out.write(b'connect\n')
        out.write(b'import\noption\nobject-format\n\n')
        out.flush()
        listed = False
        while True:
            cmd = read()
            if not cmd:
                return
            if cmd.startswith(b'option '):
                out.write(b'ok\n')
            elif cmd == b'connect git-upload-pack':
                out.write(b'\n' if listed and mode == 'switch' else b'fallback\n')
            elif cmd == b'list':
                listed = True
                rows = (root/'rows').read_bytes().splitlines()
                head = b'@refs/heads/main HEAD'
                if mode == 'dangling':
                    head = b'@refs/heads/absent HEAD'
                if mode == 'tag-head':
                    head = b'@refs/tags/absent HEAD'
                if mode == 'duplicate':
                    rows.append(rows[0])
                if mode == 'reverse':
                    rows.reverse()
                if mode == 'mismatch':
                    rows = [b'1'*len(row.split()[0])+b' refs/heads/topic/base'
                            if row.endswith(b' refs/heads/topic/base') else row for row in rows]
                if mode == 'unknown':
                    rows = [b'? '+row.split(b' ', 1)[1] for row in rows]
                if mode == 'opaque':
                    rows = [row.replace(b'topic/base', b'topic/\xff') for row in rows]
                if mode == 'wide':
                    rows.extend(rows[0].split()[0]+b' refs/heads/'+bytes([n])*1100 for n in range(65, 70))
                rows.insert(len(rows) if mode == 'reverse' else 0, head)
                out.write(b':object-format '+os.environ['FORMAT'].encode()+b'\n'+b'\n'.join(rows)+b'\n\n')
            elif cmd.startswith(b'import '):
                name = cmd.split(b' ', 1)[1]
                assert not read()
                key = {b'refs/heads/main': 'main', b'refs/heads/also': 'also',
                       b'refs/heads/topic/base': 'base', b'refs/heads/topic/\xff': 'opaque'}[name]
                if mode == 'extra':
                    key = 'full'
                if mode == 'wrong':
                    key = 'main'
                data = (root/key).read_bytes()
                out.write(data[:-5] if mode == 'cut' else data)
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
    env = dict(PATH=str(root)+':'+os.environ['PATH'], HOME=str(root), LC_ALL='C', GIT_CONFIG_NOSYSTEM='1',
               GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid', GIT_COMMITTER_NAME='Test',
               GIT_COMMITTER_EMAIL='test@example.invalid', DRIVER=str(Path(__file__).resolve()), FORMAT=fmt)
    helper = root/'git-remote-pickbranch'
    helper.write_text('#!/bin/sh\nexec python3 "$DRIVER" --serve "$2"\n')
    helper.chmod(0o700)
    log = root/'calls'

    def setup(*args):
        return sp.check_output([git, *args], cwd=root, env=env, timeout=10, stderr=sp.PIPE)

    setup('init', '-qb', 'main', '--object-format='+fmt, 'source')
    for data in (b'base\n', b'new\n'):
        (root/'source/data').write_bytes(data)
        setup('-C', 'source', 'add', 'data')
        setup('-C', 'source', 'commit', '-qm', 'snapshot')
    setup('-C', 'source', 'branch', 'topic/base', 'HEAD~1')
    setup('-C', 'source', 'branch', 'also')
    tip = setup('-C', 'source', 'rev-parse', 'HEAD').strip()
    (root/'rows').write_bytes(setup('-C', 'source', 'for-each-ref', '--format=%(objectname) %(refname)'))
    for key, branch in [('base', 'topic/base'), ('main', 'main'), ('also', 'also'), ('full', '--all')]:
        (root/key).write_bytes(setup('-C', 'source', 'fast-export', '--use-done-feature', branch))
    (root/'opaque').write_bytes((root/'base').read_bytes().replace(b'topic/base', b'topic/\xff'))

    def invoke(tool, mode, short, flags):
        log.write_bytes(b'')
        result = sp.run([tool, '-c', 'protocol.pickbranch.allow=always', 'clone', '-q', '--single-branch',
                         '-b', short, *flags, 'pickbranch::'+mode, 'copy'], cwd=root, env=env,
                        timeout=15, capture_output=True)
        calls = log.read_bytes().splitlines()
        assert calls.count(b'capabilities') == calls.count(b'list') == 1, (mode, calls, result.stderr[:150])
        return result, calls

    def pair(mode, short, *flags):
        states = []
        for tool in (git, client):
            result, calls = invoke(tool, mode, short, flags)
            assert result.returncode == 0, (mode, tool.name, result.stderr[:180], calls)
            branch = b'refs/heads/'+short
            assert [c for c in calls if c.startswith(b'import ')] == [b'import '+branch], calls
            assert setup('-C', 'copy', 'symbolic-ref', 'HEAD').strip() == branch
            refs = setup('-C', 'copy', 'for-each-ref', '--format=%(objectname) %(refname) %(symref)')
            config = setup('-C', 'copy', 'config', '--get-all', 'remote.origin.fetch')
            assert config == b'+'+branch+b':refs/remotes/origin/'+short+b'\n', config
            if short.startswith(b'topic/'):
                missing = sp.run([git, '-C', 'copy', 'cat-file', '-e', tip], cwd=root, env=env, timeout=10)
                assert missing.returncode, 'unrequested descendant imported'
            if '--no-checkout' not in flags:
                assert (root/'copy/data').read_bytes() == (b'base\n' if short.startswith(b'topic/') else b'new\n')
            setup('-C', 'copy', 'fsck', '--strict')
            states.append((result.stdout, refs, config, calls))
            shutil.rmtree(root/'copy')
        assert states[0] == states[1], (mode, short, states)
        print(fmt, mode, short, flags, 'paired', flush=True)

    pair('plain', b'topic/base')
    pair('reverse', b'main')
    pair('plain', b'also')
    pair('fallback', b'topic/base', '--no-tags')
    pair('wide', b'topic/base', '--no-checkout')
    pair('unknown', b'topic/base')
    pair('unknown', b'main')
    pair('opaque', b'topic/\xff', '--ref-format=reftable')
    if client == git:
        return
    for mode in ('missing', 'duplicate', 'tag-head', 'switch', 'mismatch', 'extra', 'wrong', 'cut', 'late'):
        short = b'absent' if mode == 'missing' else b'topic/base'
        result, calls = invoke(client, mode, short, [])
        assert result.returncode == 128 and not (root/'copy').exists(), (mode, result.returncode, calls)
        sent = mode in ('mismatch', 'extra', 'wrong', 'cut', 'late')
        assert [c for c in calls if c.startswith(b'import ')] == ([b'import refs/heads/topic/base'] if sent else []), calls
        if mode in ('mismatch', 'extra', 'wrong'):
            assert b'imported refs do not match' in result.stderr, result.stderr[:180]
    for flags in (['--bare'], ['-c', 'remote.origin.fetch=+refs/heads/main:refs/remotes/origin/main']):
        result, calls = invoke(client, 'plain', b'topic/base', flags)
        assert result.returncode and not (root/'copy').exists(), (flags, result.stderr[:120])
        assert not any(c.startswith(b'import ') for c in calls), calls
    print(fmt, 'eleven failed selections without publication or replay', flush=True)
    pair('plain', b'topic/base')


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(sys.argv[2])
    else:
        for algorithm in ('sha1', 'sha256'):
            with tempfile.TemporaryDirectory() as tmp:
                check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), algorithm)
