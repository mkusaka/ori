"""Compare private helper mappings without giving the helper the clone destination."""
import os
from pathlib import Path
import shutil
import subprocess as sp
import sys
import tempfile


HEADS = b'refs/heads/'
PRIVATE = b'refs/private/bridge/heads/'
MAIN = HEADS+b'main'
SIDE = HEADS+b'topic/base'
SPEC = HEADS+b'*:'+PRIVATE+b'*'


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
        if mode == 'fallback':
            out.write(b'connect\n')
        spec = SPEC
        if mode in ('local', 'replace', 'tracking', 'sibling'):
            dst = {'local': HEADS, 'replace': b'refs/replace/', 'tracking': b'refs/remotes/origin/',
                   'sibling': b'refs/private-other/'}[mode]
            spec = HEADS+b'*:'+dst+b'*'
        if mode == 'wide':
            spec = HEADS+b'*:refs/private/'+b'x'*1024+b'/*'
        if mode == 'flat':
            spec = HEADS+b'*:refs/private/*'
        if mode == 'duplicate':
            out.write(b'refspec '+SPEC+b'\n')
        if mode == 'bidi':
            out.write(b'bidi-import\n')
        if mode == 'marks':
            out.write(b'import-marks guard\n')
        out.write(b'import\noption\nobject-format\nrefspec '+spec+b'\n\n')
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
                rows = (root/'rows').read_bytes().splitlines()
                if mode == 'reverse':
                    rows.reverse()
                if mode == 'one':
                    rows = rows[:1]
                if mode == 'mismatch':
                    rows[0] = rows[1].split()[0]+b' '+MAIN
                if mode == 'unknown':
                    rows = [b'? '+MAIN]
                if mode == 'wide':
                    rows.extend(rows[0].split()[0]+b' refs/heads/b%d' % i for i in range(64))
                rows.insert(0, b'@'+MAIN+b' HEAD')
                out.write(b':object-format '+os.environ['FORMAT'].encode()+b'\n'+b'\n'.join(rows)+b'\n\n')
            elif cmd.startswith(b'import '):
                names = set()
                while cmd:
                    assert cmd.startswith(b'import ')
                    names.add(cmd[7:])
                    cmd = read()
                key = {frozenset([MAIN]): 'main', frozenset([SIDE]): 'side',
                       frozenset([MAIN, SIDE]): 'full'}[frozenset(names)]
                if mode in ('unmapped', 'extra', 'swapped', 'missing', 'wrong-prefix'):
                    key = mode
                if mode == 'unknown':
                    key = 'side'  # A different private ref cannot supply the unknown main tip.
                stream = (root/key).read_bytes()
                if mode == 'flat':
                    stream = stream.replace(PRIVATE, b'refs/private/')
                out.write(stream[:-5] if mode == 'cut' else stream)
                out.flush()
                if mode == 'late':
                    sys.exit(7)
                read()
                return
            else:
                raise AssertionError(cmd)
            out.flush()


def private_peer(root, env, git, other):
    (root/'hooks').mkdir()
    hook = root/'hooks/reference-transaction'
    hook.write_text('''#!/bin/sh
set -e
[ "$1" = preparing ] || exit 0
while read -r old new name; do
    [ "$name" = refs/private/bridge/heads/main ] || continue
    "$PEER" -c core.hooksPath=/dev/null update-ref "$name" "$OTHER" </dev/null
    touch "$HOME/written"
done
''')
    hook.chmod(0o700)
    env.update(PEER=str(git), OTHER=other.decode())


def check(root, client, fmt):
    git = Path(os.environ['FORI_GIT']).resolve()
    env = dict(HOME=str(root), PATH=str(root)+':'+os.environ['PATH'], GIT_CONFIG_NOSYSTEM='1', LC_ALL='C',
               GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid', GIT_COMMITTER_NAME='Test',
               GIT_COMMITTER_EMAIL='test@example.invalid', DRIVER=str(Path(__file__).resolve()), FORMAT=fmt)
    helper = root/'git-remote-privateimport'
    helper.write_text('#!/bin/sh\nexec python3 "$DRIVER" --serve "$2"\n')
    helper.chmod(0o700)
    log = root/'calls'

    def setup(*args):
        return sp.check_output([git, *args], cwd=root, env=env, timeout=10, stderr=sp.PIPE)

    setup('init', '-qb', 'main', '--object-format='+fmt, 'source')
    for content in (b'base\n', b'new\n'):
        (root/'source/data').write_bytes(content)
        setup('-C', 'source', 'add', 'data')
        setup('-C', 'source', 'commit', '-qm', 'snapshot')
    setup('-C', 'source', 'branch', 'topic/base', 'HEAD~1')
    rows = setup('-C', 'source', 'show-ref')
    (root/'rows').write_bytes(rows)
    tips = {name: oid for oid, name in map(bytes.split, rows.splitlines())}
    for key, refs in [('main', [MAIN]), ('side', [SIDE]), ('full', [MAIN, SIDE])]:
        stream = setup('-C', 'source', 'fast-export', '--use-done-feature', b'--refspec='+SPEC, *refs)
        (root/key).write_bytes(stream)
    full = (root/'full').read_bytes()
    (root/'missing').write_bytes((root/'main').read_bytes())
    (root/'unmapped').write_bytes(full.replace(PRIVATE, HEADS))
    (root/'wrong-prefix').write_bytes(full.replace(PRIVATE, b'refs/private/other/'))
    (root/'swapped').write_bytes(full.replace(PRIVATE+b'main', PRIVATE+b'tmp')
                                .replace(PRIVATE+b'topic/base', PRIVATE+b'main')
                                .replace(PRIVATE+b'tmp', PRIVATE+b'topic/base'))
    setup('-C', 'source', 'branch', 'extra')
    (root/'extra').write_bytes(setup('-C', 'source', 'fast-export', '--use-done-feature', b'--refspec='+SPEC, '--all'))

    def invoke(tool, mode, flags=(), fetch=False):
        log.write_bytes(b'')
        remote = 'privateimport::'+mode
        args = (['-C', 'reader', 'fetch', remote, 'main:refs/heads/copy'] if fetch else
                ['clone', '-q', *flags, remote, 'copy'])
        hooks = ['-c', 'core.hooksPath='+str(root/'hooks')] if mode == 'peer' else []
        result = sp.run([tool, '-c', 'protocol.privateimport.allow=always', *hooks, *args], cwd=root,
                        env=env, capture_output=True, timeout=15)
        calls = log.read_bytes().splitlines()
        assert calls.count(b'capabilities') == 1, (mode, calls, result.stderr[:160])
        return result, [c[7:] for c in calls if c.startswith(b'import ')]

    def pair(mode, *flags):
        states = []
        branch = SIDE if '-b' in flags else MAIN
        expected = [branch] if '--single-branch' in flags or mode == 'one' else [MAIN, SIDE]
        for tool in (git, client):
            result, names = invoke(tool, mode, flags)
            assert result.returncode == 0, (mode, flags, tool.name, result.stderr[:180], names)
            assert set(names) == set(expected), names
            if tool != git:
                assert len(names) == len(expected), names
            assert setup('-C', 'copy', 'symbolic-ref', 'HEAD').strip() == branch
            refs = setup('-C', 'copy', 'for-each-ref', '--format=%(objectname) %(refname) %(symref)')
            private = setup('-C', 'copy', 'for-each-ref', '--format=%(objectname) %(refname)', 'refs/private')
            prefix = b'refs/private/' if mode == 'flat' else PRIVATE
            assert private.splitlines() == [tips[n]+b' '+prefix+n[len(HEADS):] for n in expected], private
            assert setup('-C', 'copy', 'for-each-ref', '--format=%(refname)', 'refs/heads').splitlines() == [branch]
            mapping = setup('-C', 'copy', 'config', '--get-all', 'remote.origin.fetch')
            assert b'refs/private/' not in mapping
            assert (root/'copy/data').read_bytes() == (b'base\n' if branch == SIDE else b'new\n')
            setup('-C', 'copy', 'fsck', '--strict')
            states.append((result.stdout, refs, mapping))
            shutil.rmtree(root/'copy')
        assert states[0] == states[1], (mode, flags, states)
        print(fmt, mode, flags, 'paired', flush=True)

    pair('plain')
    pair('one')
    pair('flat')
    pair('reverse', '--ref-format=reftable')
    pair('fallback', '--no-tags')
    pair('plain', '-b', 'topic/base')
    pair('plain', '--single-branch')
    pair('fallback', '--single-branch', '-b', 'topic/base')
    if client == git:
        return
    for mode in ('local', 'replace', 'tracking', 'sibling', 'duplicate', 'bidi', 'marks', 'unknown', 'wide',
                 'unmapped', 'extra', 'swapped', 'missing', 'wrong-prefix', 'mismatch', 'cut', 'late'):
        result, names = invoke(client, mode)
        assert result.returncode == 128 and not (root/'copy').exists(), (mode, result.returncode, result.stderr[:160])
        sent = mode in ('unmapped', 'extra', 'swapped', 'missing', 'wrong-prefix', 'mismatch', 'cut', 'late')
        assert names == ([MAIN, SIDE] if sent else [MAIN] if mode == 'unknown' else []), (mode, names)
        if mode == 'unknown':
            assert b'imported refs do not match' in result.stderr, result.stderr[:160]
        if mode == 'wide':
            assert b'large private helper mapping' in result.stderr, result.stderr[:160]
    # Valid mapped bare and mirror imports are paired in import_bare.py; incomplete streams still fail.
    for flag in ('--bare', '--mirror'):
        result, names = invoke(client, 'missing', [flag])
        assert result.returncode == 128 and names == [MAIN, SIDE] and not (root/'copy').exists(), (flag, names)
        assert b'imported refs do not match' in result.stderr, result.stderr[:160]
    # Named revisions are paired in import_revision.py; a missing name must not fall back to HEAD.
    result, names = invoke(client, 'plain', ['--revision=missing'])
    assert result.returncode == 128 and not names and not (root/'copy').exists(), names
    assert b'requested helper revision not found' in result.stderr, result.stderr[:160]
    result, names = invoke(client, 'plain', ['-c', 'remote.origin.fetch=+refs/heads/*:refs/private/custom/*'])
    assert result.returncode == 128 and not (root/'copy').exists() and b'additional mappings' in result.stderr
    setup('init', '-qb', 'start', '--object-format='+fmt, 'reader')
    result, names = invoke(client, 'one', fetch=True)
    assert result.returncode == 128 and not names and not setup('-C', 'reader', 'for-each-ref')
    print(fmt, '21 failed clones and mapped fetch refused without publication or replay', flush=True)

    private_peer(root, env, git, tips[SIDE])
    for backend in ('files', 'reftable'):
        (root/'written').unlink(missing_ok=True)
        result, names = invoke(client, 'peer', ['--ref-format='+backend])
        assert (root/'written').exists() and result.returncode == 128, (backend, result.returncode, result.stderr[:180])
        assert names == [MAIN, SIDE]
        refs = setup('-C', 'copy', 'for-each-ref', '--format=%(objectname) %(refname)')
        assert refs == tips[SIDE]+b' '+PRIVATE+b'main\n', refs
        shutil.rmtree(root/'copy')
        print(fmt, backend, 'private peer retained, no tracking publication', flush=True)
        pair('plain', '--ref-format='+backend)


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(sys.argv[2])
    else:
        for algorithm in ('sha1', 'sha256'):
            with tempfile.TemporaryDirectory() as tmp:
                check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), algorithm)
