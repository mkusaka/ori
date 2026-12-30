"""Compare bare and mirror snapshot clones, including private helper namespaces."""
import os
from pathlib import Path
import shutil
import subprocess as sp
import sys
import tempfile

from import_namespaces import BASE, BRANCHES, LABELS, MAIN, PRIVATE, SIDE, TIP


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
        out.write(b'refspec '+BRANCHES+b'\n')
        if mode != 'heads':
            out.write(b'refspec '+LABELS+b'\n')
        out.write(b'import\nobject-format\noption\n\n')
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
                if mode == 'heads':
                    rows = rows[:2]
                if mode == 'unknown':
                    rows[1] = b'? '+SIDE
                if mode == 'mismatch':
                    rows[1] = rows[0].split()[0]+b' '+SIDE
                rows.append(b'@'+MAIN+b' HEAD')
                out.write(b':object-format '+os.environ['FORMAT'].encode()+b'\n'+b'\n'.join(rows)+b'\n\n')
            elif cmd.startswith(b'import '):
                names = set()
                while cmd:
                    assert cmd.startswith(b'import ')
                    names.add(cmd[7:])
                    cmd = read()
                key = {frozenset([MAIN]): 'main', frozenset([SIDE]): 'side', frozenset([BASE]): 'base',
                       frozenset([MAIN, SIDE]): 'heads',
                       frozenset([MAIN, SIDE, BASE, TIP]): 'full'}[frozenset(names)]
                if mode == 'unknown':
                    key = 'without-side'
                if mode == 'missing':
                    key = 'heads'
                if mode == 'extra':
                    key = 'full'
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


def check(root, client, fmt):
    git = Path(os.environ['FORI_GIT']).resolve()
    env = dict(HOME=str(root), PATH=str(root)+':'+os.environ['PATH'], GIT_CONFIG_NOSYSTEM='1', LC_ALL='C',
               GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid', GIT_COMMITTER_NAME='Test',
               GIT_COMMITTER_EMAIL='test@example.invalid', DRIVER=str(Path(__file__).resolve()), FORMAT=fmt)
    helper = root/'git-remote-bareimport'
    helper.write_text('#!/bin/sh\nexec python3 -B "$DRIVER" --serve "$2"\n')
    helper.chmod(0o700)
    log = root/'calls'

    def setup(*args):
        return sp.check_output([git, *args], cwd=root, env=env, timeout=10, stderr=sp.PIPE)

    setup('init', '-qb', 'main', '--object-format='+fmt, 'source')
    for content in (b'base\n', b'new\n'):
        (root/'source/data').write_bytes(content)
        setup('-C', 'source', 'add', 'data')
        setup('-C', 'source', 'commit', '-qm', 'snapshot')
    setup('-C', 'source', 'branch', 'topic', 'HEAD~1')
    setup('-C', 'source', 'tag', 'base', 'HEAD~1')
    setup('-C', 'source', 'tag', 'release/current')
    rows = setup('-C', 'source', 'show-ref')
    (root/'rows').write_bytes(rows)
    tips = {name: oid for oid, name in map(bytes.split, rows.splitlines())}
    assert list(tips) == [MAIN, SIDE, BASE, TIP]
    export = ['-C', 'source', 'fast-export', '--use-done-feature']
    for key, refs in [('main', [MAIN]), ('side', [SIDE]), ('base', [BASE]), ('heads', [MAIN, SIDE]),
                      ('full', list(tips)), ('without-side', [MAIN, BASE, TIP])]:
        (root/key).write_bytes(setup(*export, b'--refspec='+BRANCHES, b'--refspec='+LABELS, *refs))

    def invoke(tool, mode, flags):
        log.write_bytes(b'')
        hooks = ['-c', 'core.hooksPath='+str(root/'hooks')] if mode == 'peer' else []
        result = sp.run([tool, '-c', 'protocol.bareimport.allow=always', *hooks, 'clone', '-q', *flags,
                         'bareimport::'+mode, 'copy'], cwd=root, env=env, capture_output=True, timeout=20)
        calls = log.read_bytes().splitlines()
        assert calls.count(b'capabilities') == 1, (mode, calls, result.stderr[:180])
        return result, [c[7:] for c in calls if c.startswith(b'import ')]

    def pair(mode, *flags):
        states = []
        branch = BASE if 'base' in flags else SIDE if 'topic' in flags else MAIN
        expected = list(tips)
        if '--single-branch' in flags:
            expected = [branch]
        elif mode == 'heads' or '--no-tags' in flags:
            expected = [MAIN, SIDE]
        for tool in (git, client):
            result, names = invoke(tool, mode, flags)
            assert result.returncode == 0, (mode, flags, tool.name, result.stderr[:240], names)
            assert set(names) == set(expected), (flags, names)
            if tool != git:
                assert len(names) == len(expected), names
            assert not (root/'copy/.git').exists() and not (root/'copy/data').exists()
            assert setup('-C', 'copy', 'rev-parse', '--is-bare-repository') == b'true\n'
            if branch == BASE:
                assert (root/'copy/HEAD').read_bytes() == tips[BASE]+b'\n'
            else:
                assert setup('-C', 'copy', 'symbolic-ref', 'HEAD') == branch+b'\n'
            assert setup('-C', 'copy', 'rev-parse', 'HEAD') == tips[branch]+b'\n'
            refs = setup('-C', 'copy', 'for-each-ref', '--format=%(objectname) %(refname) %(symref)')
            private = setup('-C', 'copy', 'for-each-ref', '--format=%(objectname) %(refname)', 'refs/private')
            mapped = [tips[n]+b' '+PRIVATE+n[len(b'refs/'):] for n in expected]
            assert private.splitlines() == mapped, private
            assert b'refs/remotes/' not in refs
            config = sorted(setup('-C', 'copy', 'config', '--get-regexp', '^remote\\.origin\\.').splitlines())
            assert not any(b'refs/private/' in item for item in config)
            assert (b'remote.origin.fetch +refs/*:refs/*' in config) == ('--mirror' in flags), config
            assert (b'remote.origin.mirror true' in config) == ('--mirror' in flags), config
            setup('-C', 'copy', 'fsck', '--strict')
            states.append((result.stdout, refs, config, setup('-C', 'copy', 'reflog', 'list')))
            shutil.rmtree(root/'copy')
        assert states[0] == states[1], (mode, flags, states)
        print(fmt, mode, flags, 'paired', flush=True)

    pair('heads', '--bare')
    pair('heads', '--mirror')
    pair('heads', '--bare', '--single-branch', '-b', 'topic')
    pair('plain', '--mirror')
    pair('plain', '--bare')
    pair('plain', '--bare', '--no-tags')
    pair('plain', '--bare', '-b', 'topic')
    pair('fallback', '--bare', '--single-branch')
    pair('plain', '--bare', '--single-branch', '-b', 'topic', '--ref-format=reftable')
    pair('fallback', '--mirror', '--ref-format=reftable')
    pair('plain', '--bare', '--single-branch', '-b', 'base', '--no-tags')
    pair('plain', '--mirror', '--single-branch', '-b', 'topic')
    if client == git:
        return
    for flag in ('--bare', '--mirror'):
        for mode in ('unknown', 'mismatch', 'missing', 'extra', 'cut', 'late'):
            flags = [flag, '--single-branch'] if mode == 'extra' else [flag]
            result, names = invoke(client, mode, flags)
            assert result.returncode == 128 and not (root/'copy').exists(), (mode, flag, result.stderr[:180])
            assert names == ([MAIN] if mode == 'extra' else list(tips)), (mode, names)
            if mode in ('unknown', 'mismatch', 'missing', 'extra'):
                assert b'imported refs do not match' in result.stderr, (mode, result.stderr[:180])
        print(fmt, flag, 'six invalid snapshots refused without publication or replay', flush=True)
        pair('plain', flag)

    (root/'hooks').mkdir()
    hook = root/'hooks/reference-transaction'
    hook.write_text('''#!/bin/sh
set -e
[ "$1" = preparing ] || exit 0
while read -r old new name; do
    [ "$name" = "$TARGET" ] || continue
    "$PEER" -c core.hooksPath=/dev/null update-ref "$name" "$OTHER" </dev/null
    touch "$HOME/written"
done
''')
    hook.chmod(0o700)
    for flag, backend, target in [('--bare', 'files', SIDE), ('--mirror', 'reftable', PRIVATE+b'tags/base')]:
        env.update(PEER=str(git), OTHER=tips[MAIN].decode(), TARGET=target.decode())
        (root/'written').unlink(missing_ok=True)
        result, names = invoke(client, 'peer', [flag, '--ref-format='+backend])
        assert (root/'written').exists() and result.returncode == 128, (flag, result.returncode, result.stderr[:180])
        assert names == list(tips)
        refs = setup('-C', 'copy', 'for-each-ref', '--format=%(objectname) %(refname)')
        assert refs == tips[MAIN]+b' '+target+b'\n', refs
        shutil.rmtree(root/'copy')
        print(fmt, flag, backend, 'peer retained without partial publication', flush=True)
        pair('plain', flag, '--ref-format='+backend)


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(sys.argv[2])
    else:
        for algorithm in ('sha1', 'sha256'):
            with tempfile.TemporaryDirectory() as tmp:
                check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), algorithm)
