"""Compare explicitly selected helper snapshots with a nonsymbolic remote HEAD."""
import os
from pathlib import Path
import shutil
import subprocess as sp
import sys
import tempfile

from import_namespaces import BASE, BRANCHES, HEADS, LABELS, MAIN, PRIVATE, SIDE, TAGS


ALIAS = HEADS+b'alias'


def serve(mode):
    unresolved, _, mode = mode.rpartition('-with-')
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
        if mode == 'fallback':
            out.write(b'connect\n')
        if mode != 'local':
            out.write(b'refspec '+BRANCHES+b'\nrefspec '+LABELS+b'\n')
        out.write(b'import\noption\nobject-format\n\n')
        out.flush()
        while True:
            cmd = read()
            if not cmd:
                return
            if cmd.startswith(b'option '):
                out.write(b'ok\n')
            elif cmd == b'connect git-upload-pack':
                out.write(b'fallback\n')
            elif cmd == b'list':
                old, new = (root/'ids').read_bytes().splitlines()
                head = {'old': old, 'unknown': b'?', 'null': b'0'*len(old), 'symbolic': b'@'+MAIN,
                        'dangling': b'@refs/heads/gone', 'unlisted': b'1'*len(old)}.get(mode, new)
                if unresolved:
                    head = {'unknown': b'?', 'dangling': b'@refs/heads/gone',
                            'shadow': b'@refs/heads/base'}[unresolved]
                rows = [head+b' HEAD', new+b' '+MAIN, new+b' '+ALIAS, old+b' '+SIDE]
                if mode != 'local':
                    rows.append(old+b' '+BASE)
                if mode == 'unknown-branch':
                    rows[1] = b'? '+MAIN
                if mode == 'bad-name':
                    rows[0] = b'@refs/heads/bad..name HEAD'
                if mode == 'wrong-namespace':
                    rows[0] = b'@refs/private/main HEAD'
                if mode == 'bad-id':
                    rows[0] = b'?extra HEAD'
                if mode == 'null-branch':
                    rows[1] = b'0'*len(new)+b' '+MAIN
                if mode == 'uppercase':
                    rows[0] = new.upper()+b' HEAD'
                if mode == 'reverse':
                    rows.reverse()
                if mode == 'duplicate':
                    rows.append(old+b' HEAD')
                if mode == 'mismatch':
                    rows[1] = old+b' '+MAIN
                out.write(b':object-format '+os.environ['FORMAT'].encode()+b'\n'+b'\n'.join(rows)+b'\n\n')
            elif cmd.startswith(b'import '):
                ref = cmd[7:]
                assert read() == b''
                key = {MAIN: 'main', SIDE: 'side', ALIAS: 'alias', BASE: 'base'}[ref]
                if mode == 'local':
                    key += '-local'
                if mode in ('extra', 'substitute'):
                    key = 'extra' if mode == 'extra' else 'alias'
                stream = (root/key).read_bytes()
                out.write(stream[:-5] if mode == 'cut' else stream)
                out.flush()
                if mode == 'late':
                    sys.exit(7)
                read()
                return
            else:
                raise AssertionError(cmd)
            out.flush()


def fixture(root, fmt):
    git = Path(os.environ['FORI_GIT']).resolve()
    env = dict(HOME=str(root), PATH=str(root)+':'+os.environ['PATH'], FORMAT=fmt, LC_ALL='C',
               GIT_CONFIG_NOSYSTEM='1', GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid',
               GIT_COMMITTER_NAME='Test', GIT_COMMITTER_EMAIL='test@example.invalid', DRIVER=str(Path(__file__).resolve()))
    helper = root/'git-remote-directhead'
    helper.write_text('#!/bin/sh\nexec python3 -B "$DRIVER" --serve "$2"\n')
    helper.chmod(0o700)
    calls = root/'calls'

    def setup(*args):
        return sp.check_output([git, *args], cwd=root, env=env, timeout=10, stderr=sp.PIPE)

    setup('init', '-qb', 'main', '--object-format='+fmt, 'source')
    for data in (b'base\n', b'new\n'):
        (root/'source/data').write_bytes(data)
        setup('-C', 'source', 'add', 'data')
        setup('-C', 'source', 'commit', '-qm', 'snapshot')
    old, new = setup('-C', 'source', 'rev-parse', 'HEAD~1', 'HEAD').splitlines()
    (root/'ids').write_bytes(old+b'\n'+new+b'\n')
    export = ['-C', 'source', 'fast-export', '--use-done-feature']
    for key, ref, tip in [('main', MAIN, new), ('side', SIDE, old), ('alias', ALIAS, new), ('base', BASE, old)]:
        setup('-C', 'source', 'update-ref', ref, tip)
        (root/key).write_bytes(setup(*export, b'--refspec='+BRANCHES, b'--refspec='+LABELS, ref))
        if ref.startswith(HEADS):
            (root/(key+'-local')).write_bytes(setup(*export, ref))
    (root/'extra').write_bytes(setup(*export, b'--refspec='+BRANCHES, MAIN, ALIAS))

    def invoke(tool, mode, flags, *, peer=False):
        calls.write_bytes(b'')
        hooks = ['-c', 'core.hooksPath='+str(root/'hooks')] if peer else []
        result = sp.run([tool, '-c', 'protocol.directhead.allow=always', *hooks, 'clone', '-q', *flags,
                         'directhead::'+mode, 'copy'], cwd=root, env=env, capture_output=True, timeout=15)
        lines = calls.read_bytes().splitlines()
        assert lines.count(b'capabilities') == lines.count(b'list') == 1, (mode, result.stderr[:180], lines)
        return result, [line[7:] for line in lines if line.startswith(b'import ')]

    return git, env, setup, invoke, old, new


def check(root, client, fmt):
    git, _, setup, invoke, old, new = fixture(root, fmt)
    copy = root/'copy'

    def pair(mode, ref, revision=False, *extra):
        flags = [b'--revision='+ref] if revision else ['--single-branch', '-b', ref.split(b'/', 2)[2]]
        tip = old if ref in (BASE, SIDE) else new
        states = []
        for tool in (git, client):
            result, names = invoke(tool, mode, [*flags, *extra])
            assert result.returncode == 0, (tool.name, mode, flags, result.stderr[:240], names)
            assert names == [ref], names
            assert setup('-C', 'copy', 'rev-parse', 'HEAD').strip() == tip
            attached = setup('-C', 'copy', 'rev-parse', '--abbrev-ref', 'HEAD').strip()
            assert attached == (b'HEAD' if revision or ref.startswith(TAGS) else ref[len(HEADS):]), attached
            refs = setup('-C', 'copy', 'for-each-ref', '--format=%(objectname) %(refname) %(symref)')
            private = setup('-C', 'copy', 'for-each-ref', '--format=%(refname)', 'refs/private')
            assert private == (b'' if mode == 'local' else PRIVATE+ref[len(b'refs/'):]+b'\n'), private
            config = setup('-C', 'copy', 'config', '--get-regexp', '^remote\\.origin\\.')
            assert (b'remote.origin.fetch' in config) != revision, config
            tracking = setup('-C', 'copy', 'for-each-ref', '--format=%(symref)', 'refs/remotes/origin/HEAD')
            matching = mode not in ('unlisted', 'symbolic') and tip == (old if mode == 'old' else new)
            if not revision and ref.startswith(HEADS) and matching:
                assert tracking == b'refs/remotes/origin/'+ref[len(HEADS):]+b'\n', (mode, tracking)
            else:
                assert not tracking, (mode, tracking)
            assert (copy/'data').read_bytes() == (b'base\n' if tip == old else b'new\n')
            setup('-C', 'copy', 'fsck', '--strict')
            states.append((result.stdout, refs, sorted(config.splitlines())))
            shutil.rmtree(copy)
        assert states[0] == states[1], (mode, flags, states)
        print(fmt, mode, flags, extra, 'paired', flush=True)

    pair('plain', MAIN)
    pair('reverse', ALIAS, False, '--ref-format=reftable')
    pair('plain', SIDE)
    pair('old', SIDE)
    pair('unlisted', MAIN)
    pair('unknown-branch', MAIN)
    pair('uppercase', MAIN)
    pair('symbolic', ALIAS)
    pair('fallback', BASE, False, '--no-tags')
    pair('old', BASE)
    pair('plain', BASE, True)
    pair('plain', MAIN, True)
    pair('local', ALIAS)
    pair('local', SIDE, True)
    if client == git:
        return
    for mode, flags in [('unlisted', []), ('unlisted', ['--single-branch']), ('plain', ['--revision=HEAD']),
                        ('plain', ['--revision=missing']), ('plain', ['--revision='+new.decode()])]:
        result, names = invoke(client, mode, flags)
        assert result.returncode == 128 and not names and not copy.exists(), (flags, result.stderr[:180], names)
    for mode in ('null', 'unknown', 'duplicate', 'dangling', 'mismatch', 'extra', 'substitute', 'cut', 'late'):
        flags = ['--single-branch'] if mode in ('unknown', 'dangling') else ['--single-branch', '-b', 'main']
        result, names = invoke(client, mode, flags)
        assert result.returncode == 128 and not copy.exists(), (mode, result.stderr[:180], names)
        assert names == ([MAIN] if mode in ('mismatch', 'extra', 'substitute', 'cut', 'late') else []), names
        if mode in ('mismatch', 'extra', 'substitute'):
            assert b'imported refs do not match' in result.stderr, result.stderr[:180]
    print(fmt, 'fourteen invalid or implicit selections refused without publication or replay', flush=True)
    pair('plain', MAIN, False, '--ref-format=reftable')


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(sys.argv[2])
    else:
        for fmt in ('sha1', 'sha256'):
            with tempfile.TemporaryDirectory() as tmp:
                check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), fmt)
