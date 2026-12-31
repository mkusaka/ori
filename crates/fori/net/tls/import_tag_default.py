"""Check detached helper defaults supplied by a verified tag, not by a private HEAD."""
import os
from pathlib import Path
import shutil
import sys
import tempfile

from import_direct_head import ALIAS, BASE, MAIN, PRIVATE, fixture
from import_namespaces import BRANCHES, LABELS, TIP
from import_private import private_peer

HEAD = b'HEAD'
ROWS = [ALIAS, MAIN, BASE, TIP]
EXACT = {ALIAS: PRIVATE+b'heads/alias', MAIN: PRIVATE+b'heads/main',
         BASE: PRIVATE+b'labels/start', TIP: PRIVATE+b'labels/end'}


def specs(kind):
    if kind == 'wild':
        return [BRANCHES, LABELS]
    if kind == 'mixed':
        return [BRANCHES, *(name+b':'+EXACT[name] for name in (BASE, TIP))]
    return [name+b':'+EXACT[name] for name in ROWS]


def serve(mode):
    kind, case = mode.split('-', 1)
    root = Path(os.environ['HOME'])
    inp, out = sys.stdin.buffer, sys.stdout.buffer
    with (root/'calls').open('ab') as log:
        def read():
            line = inp.readline()
            log.write(line)
            log.flush()
            return line.rstrip(b'\n')

        assert read() == b'capabilities'
        if case == 'fallback':
            out.write(b'connect\n')
        for spec in specs(kind):
            out.write(b'refspec '+spec+b'\n')
        out.write(b'import\noption\nobject-format\n\n')
        out.flush()
        while cmd := read():
            if cmd.startswith(b'option '):
                out.write(b'ok\n')
            elif cmd == b'connect git-upload-pack':
                out.write(b'fallback\n')
            elif cmd == b'list':
                old, new = (root/'ids').read_bytes().splitlines()
                rows = {ALIAS: new, MAIN: new, BASE: old, TIP: old}
                if case in ('unknown', 'branch', 'absent'):
                    rows = dict.fromkeys(ROWS, b'?')
                if case == 'tags':
                    rows[BASE] = rows[TIP] = b'?'
                if case == 'branches':
                    rows[MAIN] = b'?'
                if case == 'mismatch':
                    rows[TIP] = new
                head = b'1'*len(old) if case == 'absent' else old
                if case == 'upper':
                    head = head.upper()
                lines = [oid+b' '+name for name, oid in rows.items()]
                lines.insert(len(lines) if case == 'last' else 0, head+b' HEAD')
                out.write(b':object-format '+os.environ['FORMAT'].encode()+b'\n'+b'\n'.join(lines)+b'\n\n')
            elif cmd == b'import HEAD':
                while line := read():
                    assert line.startswith(b'import ')
                key = case if case in ('branch', 'missing', 'foreign', 'extra', 'wrong') else 'full'
                stream = (root/(kind+'-'+key)).read_bytes()
                out.write(stream[:-5] if case == 'cut' else stream)
                out.flush()
                if case == 'late':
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
    setup('-C', 'source', 'update-ref', TIP, old)
    setup('config', '--global', 'init.defaultBranch', 'main')
    for kind in ('wild', 'exact', 'mixed'):
        destinations = EXACT if kind != 'wild' else {name: PRIVATE+name[5:] for name in ROWS}

        def stream(*names):
            options = [b'--refspec='+name+b':'+destinations[name] for name in names]
            return setup('-C', 'source', 'fast-export', '--use-done-feature', *options, *names)

        full = stream(*ROWS)
        (root/(kind+'-full')).write_bytes(full)
        setup('-C', 'source', 'update-ref', MAIN, old, new)
        (root/(kind+'-branch')).write_bytes(stream(*ROWS))
        setup('-C', 'source', 'update-ref', MAIN, new, old)

        def pair(case, *flags):
            states = []
            attached = case == 'branch' or '-b' in flags
            ids = {ALIAS: new, MAIN: old if case == 'branch' else new, BASE: old, TIP: old}
            for tool in (git, client):
                result, names = invoke(tool, kind+'-'+case, flags)
                assert result.returncode == 0, (tool.name, kind, case, flags, names, result.stderr[:180])
                assert names == [HEAD]+ROWS, names
                head = setup('-C', 'copy', 'rev-parse', 'HEAD', '--abbrev-ref', 'HEAD').splitlines()
                assert head == ([ids[MAIN], b'main'] if attached else [old, HEAD]), head
                private = setup('-C', 'copy', 'for-each-ref', '--format=%(refname) %(objectname)', 'refs/private')
                assert private.splitlines() == sorted(destinations[n]+b' '+ids[n] for n in ROWS), private
                refs = setup('-C', 'copy', 'for-each-ref', '--format=%(refname) %(objectname) %(symref)')
                assert (b'refs/remotes/origin/HEAD' in refs) == (case == 'branch'), refs
                if '--bare' not in flags and '--mirror' not in flags:
                    assert (copy/'data').read_bytes() == (b'new\n' if head[0] == new else b'base\n')
                    assert not setup('-C', 'copy', 'status', '--porcelain')
                config = setup('-C', 'copy', 'config', '--get-regexp', '^(remote\\.origin|branch)\\.')
                assert b'refs/private/' not in config
                if not attached:
                    assert b'branch.' not in config
                setup('-C', 'copy', 'fsck', '--strict')
                states.append((refs, head, sorted(config.splitlines()), result.stdout))
                shutil.rmtree(copy)
            assert states[0] == states[1], (kind, case, flags)
            print(fmt, kind, case, flags, 'paired', flush=True)

        pair('plain')
        pair('branches', '--ref-format=reftable')
        pair('tags')
        pair('unknown')
        pair('branch')
        pair('last', '--bare')
        pair('upper', '-b', 'main')
        pair('fallback', '--mirror')
        if client == git or kind != 'exact':
            continue
        (root/'exact-foreign').write_bytes(full.replace(EXACT[BASE], PRIVATE+b'other'))
        (root/'exact-missing').write_bytes(stream(*ROWS[:-1]))
        (root/'exact-extra').write_bytes(full[:-5]+b'reset '+PRIVATE+b'default\nfrom '+EXACT[BASE]+b'\n\ndone\n')
        setup('-C', 'source', 'update-ref', BASE, new, old)
        (root/'exact-wrong').write_bytes(stream(*ROWS))
        setup('-C', 'source', 'update-ref', BASE, old, new)
        for case in ('plain', 'tags'):
            for flag in ('--single-branch', '--no-tags'):
                result, names = invoke(client, kind+'-'+case, [flag])
                assert result.returncode == 128 and not names and not copy.exists(), (case, flag, names)
        for case in ('missing', 'foreign', 'extra', 'wrong', 'mismatch', 'absent', 'cut', 'late'):
            result, names = invoke(client, kind+'-'+case, [])
            assert result.returncode == 128 and not copy.exists(), (case, result.stderr[:180])
            assert names == [HEAD]+ROWS, names
            if case not in ('cut', 'late'):
                assert b'imported refs do not match' in result.stderr, result.stderr[:180]
        print(fmt, 'twelve failed selections or imports without publication or replay', flush=True)
        private_peer(root, env, git, new)
        hook = root/'hooks/reference-transaction'
        hook.write_bytes(hook.read_bytes().replace(EXACT[MAIN], EXACT[BASE]))
        for backend in ('files', 'reftable'):
            for case in ('plain', 'unknown'):
                (root/'written').unlink(missing_ok=True)
                args = ['--ref-format='+backend]
                result, names = invoke(client, kind+'-'+case, args, peer=True)
                assert result.returncode == 128 and (root/'written').exists(), result.stderr[:180]
                assert names == [HEAD]+ROWS and not (copy/'data').exists()
                assert setup('-C', 'copy', 'for-each-ref', '--format=%(objectname) %(refname)') == new+b' '+EXACT[BASE]+b'\n'
                shutil.rmtree(copy)
                print(fmt, backend, case, 'private tag peer retained', flush=True)
                pair(case, *args)


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(sys.argv[2])
    else:
        for algorithm in ('sha1', 'sha256'):
            with tempfile.TemporaryDirectory() as tmp:
                check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), algorithm)
