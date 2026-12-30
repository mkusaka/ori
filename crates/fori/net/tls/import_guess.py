"""Compare branch selection from a direct helper HEAD before and after private import."""
import os
from pathlib import Path
import shutil
import sys
import tempfile

from import_direct_head import ALIAS, BASE, BRANCHES, HEADS, LABELS, MAIN, PRIVATE, SIDE, fixture
from import_private import private_peer

MASTER = HEADS+b'master'


def serve(mode):
    root = Path(os.environ['HOME'])
    inp, out = sys.stdin.buffer, sys.stdout.buffer
    with (root/'calls').open('ab') as log:
        def read():
            line = inp.readline()
            log.write(line)
            log.flush()
            return line.rstrip(b'\n')

        assert read() == b'capabilities'
        if mode == 'fallback':
            out.write(b'connect\n')
        out.write(b'import\noption\nobject-format\nrefspec '+BRANCHES+b'\nrefspec '+LABELS+b'\n\n')
        out.flush()
        while cmd := read():
            if cmd.startswith(b'option '):
                out.write(b'ok\n')
            elif cmd == b'connect git-upload-pack':
                out.write(b'fallback\n')
            elif cmd == b'list':
                old, new = (root/'ids').read_bytes().splitlines()
                head = {'old': old, 'upper': new.upper(), 'absent': b'1'*len(new), 'tag-only': old}.get(mode, new)
                refs = [(new, ALIAS), (new, MAIN), (old, SIDE), (old, BASE)]
                if mode == 'master':
                    refs.append((new, MASTER))
                if mode == 'reverse':
                    refs.reverse()
                if mode == 'tag-only':
                    refs.remove((old, SIDE))
                if mode == 'unknown':
                    refs[0] = (b'?', ALIAS)
                    refs[1] = (b'?', MAIN)
                if mode == 'mixed':
                    refs[1] = (b'?', MAIN)
                if mode == 'mismatch':
                    refs[2] = (new, SIDE)
                rows = [head+b' HEAD', *(oid+b' '+name for oid, name in refs)]
                out.write(b':object-format '+os.environ['FORMAT'].encode()+b'\n'+b'\n'.join(rows)+b'\n\n')
            elif cmd.startswith(b'import '):
                names = []
                while cmd:
                    assert cmd.startswith(b'import ')
                    if cmd != b'import HEAD':
                        names.append(cmd[7:])
                    cmd = read()
                key = b','.join(sorted(names)).replace(b'/', b'_').decode()
                if mode == 'extra':
                    key = 'extra'
                if mode == 'substitute':
                    key = 'alias'
                if mode == 'missing':
                    key = 'main'
                if mode == 'public':
                    key = 'main-local'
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
    git, env, setup, invoke, old, new = fixture(root, fmt)
    env['DRIVER'] = str(Path(__file__).resolve())
    copy = root/'copy'
    setup('-C', 'source', 'update-ref', MASTER, new)
    for refs in ([MAIN], [ALIAS], [SIDE], [MASTER], [MAIN, SIDE, ALIAS], [MAIN, SIDE, ALIAS, BASE],
                 [MAIN, SIDE, ALIAS, MASTER, BASE]):
        key = b','.join(sorted(refs)).replace(b'/', b'_').decode()
        (root/key).write_bytes(setup('-C', 'source', 'fast-export', '--use-done-feature', b'--refspec='+BRANCHES,
                                    b'--refspec='+LABELS, *refs))

    def pair(mode, default, branch, *flags):
        setup('config', '--global', 'init.defaultBranch', default)
        bare = '--bare' in flags or '--mirror' in flags
        single = '--single-branch' in flags
        selected = SIDE if 'topic' in flags else branch
        tips = {MAIN: new, SIDE: old, ALIAS: new}
        if mode == 'master':
            tips[MASTER] = new
        if '--no-tags' not in flags:
            tips[BASE] = old
        expected = {selected} if single else set(tips)
        states = []
        for tool in (git, client):
            result, names = invoke(tool, mode, flags)
            assert result.returncode == 0, (tool.name, mode, flags, names, result.stderr[:200])
            assert names[0] == b'HEAD' and set(names[1:]) == expected and len(names) == len(expected)+1, names
            assert setup('-C', 'copy', 'symbolic-ref', 'HEAD').strip() == selected, (mode, flags, selected)
            assert setup('-C', 'copy', 'rev-parse', 'HEAD').strip() == tips[selected]
            refs = setup('-C', 'copy', 'for-each-ref', '--format=%(refname) %(objectname) %(symref)')
            private = setup('-C', 'copy', 'for-each-ref', '--format=%(refname) %(objectname)', 'refs/private')
            assert private.splitlines() == sorted(PRIVATE+name[5:]+b' '+tips[name] for name in expected), private
            if bare:
                assert b'refs/remotes/' not in refs and not (copy/'data').exists()
            else:
                assert (copy/'data').read_bytes() == (b'base\n' if selected == SIDE else b'new\n')
                assert setup('-C', 'copy', 'symbolic-ref', 'refs/remotes/origin/HEAD').strip() == (
                    b'refs/remotes/origin/'+branch[len(HEADS):]), refs
                assert not setup('-C', 'copy', 'status', '--porcelain')
            config = setup('-C', 'copy', 'config', '--get-regexp', '^(remote\\.origin|branch)\\.')
            assert b'refs/private/' not in config
            setup('-C', 'copy', 'fsck', '--strict')
            states.append((refs, sorted(config.splitlines()), result.stdout))
            shutil.rmtree(copy)
        assert states[0] == states[1], (mode, flags, states)
        print(fmt, mode, default, branch, flags, 'paired', flush=True)

    for flags in ([], ['--single-branch']):
        pair('plain', 'main', MAIN, *flags)
        pair('master', 'other', MASTER, *flags)
        pair('master', 'main', MAIN, *flags)
        pair('plain', 'other', ALIAS, *flags)
        pair('reverse', 'other', MAIN, *flags)
        pair('reverse', 'alias', ALIAS, *flags, '--no-tags')
        pair('old', 'main', SIDE, *flags, '--no-tags')
        pair('upper', 'main', MAIN, *flags, '--bare')
        pair('fallback', 'alias', ALIAS, *flags, '--ref-format=reftable')
    pair('mixed', 'main', ALIAS, '--single-branch')
    pair('plain', 'main', MAIN, '--mirror')
    pair('plain', 'main', MAIN, '-b', 'topic')
    if client == git:
        return

    # An unknown preferred sibling could change the full-clone choice after import.
    for mode in ('unknown', 'mixed', 'absent', 'tag-only'):
        result, names = invoke(client, mode, [])
        assert result.returncode == 128 and not names and not copy.exists(), (mode, names, result.stderr[:180])
    for mode in ('absent', 'unknown', 'tag-only', 'extra', 'substitute', 'public', 'missing', 'mismatch', 'cut', 'late'):
        flags = [] if mode in ('missing', 'mismatch') else ['--single-branch']
        result, names = invoke(client, mode, flags)
        assert result.returncode == 128 and not copy.exists(), (mode, result.stderr[:180], names)
        if mode in ('absent', 'unknown', 'tag-only'):
            assert not names, names
        else:
            assert names.count(b'HEAD') == names.count(MAIN) == 1, names
            if mode not in ('cut', 'late'):
                assert b'imported refs do not match' in result.stderr, result.stderr[:180]
    print(fmt, 'fourteen failed imports without publication or replay', flush=True)
    pair('plain', 'main', MAIN, '--single-branch')

    private_peer(root, env, git, old)
    for backend in ('files', 'reftable'):
        (root/'written').unlink(missing_ok=True)
        result, names = invoke(client, 'plain', ['--ref-format='+backend], peer=True)
        assert result.returncode == 128 and (root/'written').exists(), (backend, result.stderr[:180], names)
        assert names.count(b'HEAD') == names.count(MAIN) == 1
        refs = setup('-C', 'copy', 'for-each-ref', '--format=%(objectname) %(refname)')
        assert refs == old+b' '+PRIVATE+b'heads/main\n' and not (copy/'data').exists(), refs
        shutil.rmtree(copy)
        print(fmt, backend, 'private peer retained before checkout', flush=True)
        pair('plain', 'main', MAIN, '--ref-format='+backend)


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(sys.argv[2])
    else:
        for algorithm in ('sha1', 'sha256'):
            with tempfile.TemporaryDirectory() as tmp:
                check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), algorithm)
