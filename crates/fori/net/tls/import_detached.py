"""Compare detached direct helper HEADs with an independent private destination."""
import os
from pathlib import Path
import shutil
import subprocess as sp
import sys
import tempfile

from import_direct_head import ALIAS, BASE, MAIN, PRIVATE, SIDE, fixture
from import_exact_guess import DEST, HEAD, ROWS, mappings
from import_mapped_head import DEFAULT, SOURCE
from import_private import private_peer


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
        specs = [] if kind == 'only' else mappings(kind)
        if case != 'unmapped':
            specs.append(HEAD+b':'+DEFAULT)
        for spec in specs:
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
                rows = {} if kind == 'only' else dict.fromkeys(ROWS, old)
                if case in ('unknown', 'deferred-wrong'):
                    rows = dict.fromkeys(ROWS, b'?')
                if case == 'tag':
                    rows[BASE] = new
                tip = b'?' if case == 'unknown-head' else new
                lines = [oid+b' '+name for name, oid in rows.items()]
                lines.insert(len(lines) if case == 'last' else 0, tip+b' HEAD')
                out.write(b':object-format '+os.environ['FORMAT'].encode()+b'\n'+b'\n'.join(lines)+b'\n\n')
            elif cmd == b'import HEAD':
                names = []
                while line := read():
                    assert line.startswith(b'import ')
                    names.append(line[7:])
                key = 'full' if BASE in names else 'heads' if names else 'single'
                if case in ('missing', 'wrong', 'foreign', 'extra', 'substitute', 'branch'):
                    key = case
                if case == 'deferred-wrong':
                    key = 'wrong'
                if case == 'tag' and BASE in names:
                    key = 'tag'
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
    setup('-C', 'source', 'update-ref', SOURCE, new)
    for name in (MAIN, ALIAS):
        setup('-C', 'source', 'update-ref', name, old, new)
    for kind in ('exact', 'branches', 'tags', 'only'):
        options = [b'--refspec='+spec for spec in mappings(kind)] if kind != 'only' else []

        def stream(*names):
            return setup('-C', 'source', 'fast-export', '--use-done-feature', b'--refspec='+SOURCE+b':'+DEFAULT,
                         *options, *names)

        single = stream(SOURCE)
        (root/(kind+'-single')).write_bytes(single)
        if kind == 'only':
            continue
        full = stream(SOURCE, *ROWS)
        (root/(kind+'-full')).write_bytes(full)
        (root/(kind+'-heads')).write_bytes(stream(SOURCE, *ROWS[:-1]))
        if kind == 'exact':
            (root/'exact-missing').write_bytes(stream(*ROWS))
            (root/'exact-foreign').write_bytes(full.replace(DEFAULT, PRIVATE+b'other'))
            (root/'exact-extra').write_bytes(stream(SOURCE, MAIN))
            (root/'exact-substitute').write_bytes(single.replace(DEFAULT, DEST[MAIN]))
            setup('-C', 'source', 'update-ref', SOURCE, old, new)
            (root/'exact-wrong').write_bytes(stream(SOURCE, *ROWS))
            setup('-C', 'source', 'update-ref', SOURCE, new, old)
            setup('-C', 'source', 'update-ref', MAIN, new, old)
            (root/'exact-branch').write_bytes(stream(SOURCE, *ROWS))
            setup('-C', 'source', 'update-ref', MAIN, old, new)
            setup('-C', 'source', 'update-ref', BASE, new, old)
            (root/'exact-tag').write_bytes(stream(SOURCE, *ROWS))
            setup('-C', 'source', 'update-ref', BASE, old, new)

    def pair(kind, case, *flags):
        single = '--single-branch' in flags
        bare = '--bare' in flags or '--mirror' in flags
        wanted = [] if single or kind == 'only' else ROWS[:-1] if '--no-tags' in flags else ROWS
        destinations = DEST.copy()
        if kind == 'branches':
            destinations.update({name: PRIVATE+name[5:] for name in ROWS[:-1]})
        if kind == 'tags':
            destinations[BASE] = PRIVATE+b'tags/base'
        expected = [DEFAULT+b' '+new]
        for name in wanted:
            expected.append(destinations[name]+b' '+(new if name == BASE and case == 'tag' else old))
        states = []
        for tool in (git, client):
            result, names = invoke(tool, kind+'-'+case, flags)
            assert result.returncode == 0, (tool.name, kind, case, flags, names, result.stderr[:180])
            assert names == [HEAD]+wanted, names
            head = setup('-C', 'copy', 'rev-parse', 'HEAD', '--abbrev-ref', 'HEAD').splitlines()
            assert head == ([old, b'topic'] if '-b' in flags else [new, HEAD]), head
            private = setup('-C', 'copy', 'for-each-ref', '--format=%(refname) %(objectname)', 'refs/private')
            assert private.splitlines() == sorted(expected), private
            refs = setup('-C', 'copy', 'for-each-ref', '--format=%(refname) %(objectname) %(symref)')
            assert b'refs/remotes/origin/HEAD' not in refs
            if single:
                assert b'refs/heads/' not in refs and b'refs/remotes/' not in refs, refs
            if not bare:
                assert (copy/'data').read_bytes() == (b'base\n' if '-b' in flags else b'new\n')
                assert not setup('-C', 'copy', 'status', '--porcelain')
            config = setup('-C', 'copy', 'config', '--get-regexp', '^(remote\\.origin|branch)\\.')
            assert b'refs/private/' not in config
            if single:
                assert b'remote.origin.fetch ' not in config and b'branch.' not in config, config
            setup('-C', 'copy', 'fsck', '--strict')
            states.append((refs, head, sorted(config.splitlines()), result.stdout))
            shutil.rmtree(copy)
        assert states[0] == states[1], (kind, case, flags, states)
        print(fmt, kind, case, flags, 'paired', flush=True)

    for kind in ('exact', 'branches', 'tags'):
        pair(kind, 'plain')
        pair(kind, 'plain', '--single-branch')
        pair(kind, 'unknown', '--ref-format=reftable')
        pair(kind, 'unknown', '--single-branch', '--bare')
        pair(kind, 'last', '--no-tags')
        pair(kind, 'fallback', '--mirror')
    pair('only', 'plain')
    pair('only', 'plain', '--single-branch')
    pair('exact', 'tag')
    pair('exact', 'tag', '--single-branch')
    pair('exact', 'tag', '--single-branch', '--no-tags')
    pair('exact', 'plain', '-b', 'topic')
    if client == git:
        return

    for case in ('unmapped', 'unknown-head'):
        for flags in ([], ['--single-branch']):
            result, names = invoke(client, 'exact-'+case, flags)
            assert result.returncode == 128 and not names and not copy.exists(), (case, names, result.stderr[:180])
    for case in ('wrong', 'deferred-wrong', 'missing', 'foreign', 'branch', 'extra', 'substitute', 'cut', 'late'):
        single = case in ('extra', 'substitute')
        result, names = invoke(client, 'exact-'+case, ['--single-branch'] if single else [])
        assert result.returncode == 128 and not copy.exists(), (case, result.stderr[:180])
        assert names == [HEAD]+([] if single else ROWS), names
        if case not in ('cut', 'late'):
            assert b'imported refs do not match' in result.stderr, (case, result.stderr[:180])
    print(fmt, 'thirteen invalid selections or streams refused without publication or replay', flush=True)
    # A detached single clone has no built-in fetch mapping. A configured one is still extra.
    args = ['-c', 'remote.origin.fetch=HEAD:refs/private/other']
    result, names = invoke(client, 'exact-plain', args)
    assert result.returncode == 128 and not copy.exists() and names == [HEAD]+ROWS
    assert b'private helper clone with additional mappings' in result.stderr, result.stderr[:180]
    (root/'calls').write_bytes(b'')
    result = sp.run([client, '-c', 'protocol.directhead.allow=always', 'clone', '-q', '--single-branch', *args,
                     'directhead::exact-plain', 'copy'], cwd=root, env=env, capture_output=True, timeout=15)
    assert result.returncode == 128 and not copy.exists(), result.stderr[:180]
    assert (root/'calls').read_bytes() == b'capabilities\n'
    print(fmt, 'two extra fetch mappings rejected before publication', flush=True)
    private_peer(root, env, git, old)
    hook = root/'hooks/reference-transaction'
    hook.write_bytes(hook.read_bytes().replace(DEST[MAIN], DEFAULT))
    for backend in ('files', 'reftable'):
        for case, flags in [('plain', ['--single-branch']), ('unknown', [])]:
            (root/'written').unlink(missing_ok=True)
            args = [*flags, '--ref-format='+backend]
            result, names = invoke(client, 'exact-'+case, args, peer=True)
            assert result.returncode == 128 and (root/'written').exists(), result.stderr[:180]
            assert names == [HEAD]+([] if flags else ROWS) and not (copy/'data').exists()
            assert setup('-C', 'copy', 'for-each-ref', '--format=%(objectname) %(refname)') == old+b' '+DEFAULT+b'\n'
            shutil.rmtree(copy)
            print(fmt, backend, case, 'private HEAD peer retained', flush=True)
            pair('exact', case, *args)


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(sys.argv[2])
    else:
        for algorithm in ('sha1', 'sha256'):
            with tempfile.TemporaryDirectory() as tmp:
                check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), algorithm)
