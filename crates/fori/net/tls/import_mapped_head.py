"""Check the private result for direct HEAD independently of the selected branch."""
from pathlib import Path
import shutil
import sys
import tempfile

from import_direct_head import ALIAS, MAIN, PRIVATE, SIDE
from import_exact_guess import DEST, HEAD, ROWS, comparisons, mappings, serve
from import_private import private_peer

DEFAULT = PRIVATE+b'default'
SOURCE = b'refs/heads/export-head'


def check(root, client, fmt):
    git, env, setup, invoke, old, new, pair = comparisons(root, client, fmt, __file__, mapped=True)
    copy = root/'copy'
    setup('-C', 'source', 'update-ref', SOURCE, new)
    for kind in ('exact', 'branches', 'tags'):
        options = [b'--refspec='+spec for spec in mappings(kind)]

        def stream(*names):
            return setup('-C', 'source', 'fast-export', '--use-done-feature', b'--refspec='+SOURCE+b':'+DEFAULT,
                         *options, *names)

        full = stream(SOURCE, *ROWS)
        (root/(kind+'-full')).write_bytes(full)
        (root/(kind+'-heads')).write_bytes(stream(SOURCE, *ROWS[:-1]))
        (root/(kind+'-main')).write_bytes(stream(SOURCE, MAIN))
        (root/(kind+'-alias')).write_bytes(stream(SOURCE, ALIAS))
        if kind == 'exact':
            (root/'exact-foreign').write_bytes(full.replace(DEFAULT, PRIVATE+b'other'))
            (root/'exact-missing').write_bytes(stream(*ROWS))
            (root/'exact-only').write_bytes(stream(SOURCE))
            (root/'exact-extra').write_bytes(stream(SOURCE, MAIN, ALIAS))
            # A detached private HEAD still cannot authorize a substituted branch.
            for ref in (MAIN, ALIAS):
                setup('-C', 'source', 'update-ref', ref, old, new)
            (root/'exact-wrong-branch').write_bytes(stream(SOURCE, MAIN))
            detached = stream(SOURCE, *ROWS)
            (root/'exact-no-match').write_bytes(detached.replace(DEST[MAIN], PRIVATE+b'other'))
            for ref in (MAIN, ALIAS):
                setup('-C', 'source', 'update-ref', ref, new, old)
        setup('-C', 'source', 'update-ref', SOURCE, old, new)
        (root/(kind+'-side')).write_bytes(stream(SOURCE, SIDE))
        (root/(kind+'-wrong')).write_bytes(stream(SOURCE, *ROWS))
        setup('-C', 'source', 'update-ref', SOURCE, new, old)

        pair(kind, 'plain', 'main', MAIN)
        pair(kind, 'reverse', 'alias', ALIAS, '--single-branch')
        pair(kind, 'plain', 'main', MAIN, '--no-tags')
        pair(kind, 'old', 'main', SIDE, '--single-branch', '--bare')
        pair(kind, 'mixed', 'main', ALIAS, '--single-branch')
        pair(kind, 'unknown', 'other', ALIAS, '--ref-format=reftable')
    pair('exact', 'mixed', 'main', MAIN)
    pair('exact', 'unknown', 'main', MAIN, '-b', 'topic')
    pair('exact', 'fallback', 'alias', ALIAS, '--mirror')
    pair('exact', 'last', 'main', MAIN)
    if client == git:
        return

    setup('config', '--global', 'init.defaultBranch', 'main')
    for case, flags in [('unknown-head', []), ('unknown-head', ['--single-branch'])]:
        result, names = invoke(client, 'exact-'+case, flags)
        assert result.returncode == 128 and not names and not copy.exists(), (case, names, result.stderr[:180])
    for case in ('wrong', 'deferred-wrong', 'wrong-branch', 'no-match', 'missing', 'foreign', 'only', 'extra',
                 'substitute', 'cut', 'late'):
        single = case in ('only', 'extra', 'substitute', 'wrong-branch')
        result, names = invoke(client, 'exact-'+case, ['--single-branch'] if single else [])
        assert result.returncode == 128 and not copy.exists(), (case, result.stderr[:180])
        assert names == [HEAD]+([MAIN] if single else ROWS), names
        if case not in ('cut', 'late'):
            assert b'imported refs do not match' in result.stderr, (case, result.stderr[:180])
    print(fmt, 'thirteen invalid selections or streams refused without publication or replay', flush=True)
    private_peer(root, env, git, old)
    hook = root/'hooks/reference-transaction'
    hook.write_bytes(hook.read_bytes().replace(DEST[MAIN], DEFAULT))
    for backend in ('files', 'reftable'):
        for case, flags in [('plain', ['--single-branch']), ('unknown', [])]:
            (root/'written').unlink(missing_ok=True)
            args = [*flags, '--ref-format='+backend]
            result, names = invoke(client, 'exact-'+case, args, peer=True)
            assert result.returncode == 128 and (root/'written').exists(), result.stderr[:180]
            assert names == [HEAD]+([MAIN] if flags else ROWS) and not (copy/'data').exists()
            assert setup('-C', 'copy', 'for-each-ref', '--format=%(objectname) %(refname)') == old+b' '+DEFAULT+b'\n'
            shutil.rmtree(copy)
            print(fmt, backend, case, 'private HEAD peer retained', flush=True)
            pair('exact', case, 'main', MAIN, *args)


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(sys.argv[2], mapped=True)
    else:
        for algorithm in ('sha1', 'sha256'):
            with tempfile.TemporaryDirectory() as tmp:
                check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), algorithm)
