"""Compare direct HEAD inference with exact and mixed private branch mappings."""
import os
from pathlib import Path
import shutil
import sys
import tempfile

from import_direct_head import ALIAS, BASE, MAIN, PRIVATE, SIDE, fixture
from import_namespaces import BRANCHES, LABELS
from import_private import private_peer

HEAD = b'HEAD'
ROWS = [ALIAS, MAIN, SIDE, BASE]
DEST = {MAIN: PRIVATE+b'heads/main', ALIAS: PRIVATE+b'z/first', SIDE: PRIVATE+b'a/old', BASE: PRIVATE+b'labels/base'}


def mappings(kind):
    names = {'branches': [BASE], 'tags': [MAIN, ALIAS, SIDE], 'one': [MAIN]}.get(kind, ROWS)
    exact = [name+b':'+DEST[name] for name in names]
    if kind == 'branches':
        exact.append(BRANCHES)
    if kind == 'tags':
        exact.insert(0, LABELS)
    return exact


def serve(mode, *, mapped=False):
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
        specs = mappings(kind)
        if case == 'reverse':
            specs.reverse()
        if case == 'missing-map':
            specs.remove(MAIN+b':'+DEST[MAIN])
        if mapped or case == 'head-map':
            specs.append(HEAD+b':'+PRIVATE+b'default')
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
                rows = {ALIAS: new, MAIN: new, SIDE: old, BASE: old}
                if kind == 'one':
                    rows = {MAIN: new}
                if case in ('mixed', 'shift'):
                    rows[MAIN] = b'?'
                if case in ('unknown', 'unmatched', 'missing', 'foreign', 'deferred-wrong', 'no-match'):
                    rows = dict.fromkeys(ROWS, b'?')
                if case == 'mismatch':
                    rows[SIDE] = new
                head = {'old': old, 'unknown-head': b'?', 'unmatched': b'1'*len(new), 'absent': b'1'*len(new)}.get(case, new)
                lines = [oid+b' '+name for name, oid in rows.items()]
                if case == 'reverse':
                    lines.reverse()
                lines.insert(len(lines) if case == 'last' else 0, head+b' HEAD')
                out.write(b':object-format '+os.environ['FORMAT'].encode()+b'\n')
                out.write(b'\n'.join(lines)+b'\n\n')
            elif cmd == b'import HEAD':
                names = []
                while line := read():
                    assert line.startswith(b'import ')
                    names.append(line[7:])
                key = {frozenset([MAIN]): 'main', frozenset([ALIAS]): 'alias', frozenset([SIDE]): 'side',
                       frozenset(ROWS): 'full', frozenset(ROWS[:-1]): 'heads'}[frozenset(names)]
                if case in ('shift', 'missing', 'foreign', 'extra', 'wrong', 'only', 'no-match', 'wrong-branch'):
                    key = case
                if case == 'substitute':
                    key = 'alias'
                if case == 'deferred-wrong':
                    key = 'wrong'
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


def prepare(root, setup, old, new):
    for kind in ('exact', 'branches', 'tags', 'one'):
        options = [b'--refspec='+spec for spec in mappings(kind)]

        def stream(*names):
            return setup('-C', 'source', 'fast-export', '--use-done-feature', *options, *names)

        (root/(kind+'-main')).write_bytes(stream(MAIN))
        if kind == 'one':
            continue
        (root/(kind+'-alias')).write_bytes(stream(ALIAS))
        (root/(kind+'-side')).write_bytes(stream(SIDE))
        (root/(kind+'-full')).write_bytes(stream(*ROWS))
        (root/(kind+'-heads')).write_bytes(stream(*ROWS[:-1]))
        if kind == 'exact':
            (root/'exact-missing').write_bytes(stream(ALIAS, SIDE, BASE))
            (root/'exact-foreign').write_bytes(stream(*ROWS).replace(DEST[MAIN], PRIVATE+b'other'))
            (root/'exact-extra').write_bytes(stream(MAIN, BASE))
            setup('-C', 'source', 'update-ref', MAIN, old, new)
            (root/'exact-shift').write_bytes(stream(*ROWS))
            setup('-C', 'source', 'update-ref', MAIN, new, old)


def comparisons(root, client, fmt, driver, *, mapped=False):
    git, env, setup, invoke, old, new = fixture(root, fmt)
    env['DRIVER'] = str(Path(driver).resolve())
    copy = root/'copy'

    def pair(kind, case, default, branch, *flags):
        setup('config', '--global', 'init.defaultBranch', default)
        single = '--single-branch' in flags
        bare = '--bare' in flags or '--mirror' in flags
        wanted = [branch] if single or kind == 'one' else ROWS[:-1] if '--no-tags' in flags else ROWS
        ids = {ALIAS: new, MAIN: new, SIDE: old, BASE: old}
        if case == 'shift':
            ids[MAIN] = old
        selected = SIDE if 'topic' in flags else branch
        destinations = DEST.copy()
        if kind == 'branches':
            destinations.update({name: PRIVATE+name[5:] for name in ROWS[:-1]})
        if kind == 'tags':
            destinations[BASE] = PRIVATE+b'tags/base'
        expected = [destinations[n]+b' '+ids[n] for n in wanted]
        if mapped:
            expected.append(PRIVATE+b'default '+ids[branch])
        states = []
        for tool in (git, client):
            result, names = invoke(tool, kind+'-'+case, flags)
            assert result.returncode == 0, (tool.name, kind, case, names, result.stderr[:180])
            assert names == [HEAD]+(list(reversed(wanted)) if case == 'reverse' else wanted), names
            assert setup('-C', 'copy', 'symbolic-ref', HEAD).strip() == selected
            assert setup('-C', 'copy', 'rev-parse', HEAD).strip() == ids[selected]
            private = setup('-C', 'copy', 'for-each-ref', '--format=%(refname) %(objectname)', 'refs/private')
            assert private.splitlines() == sorted(expected), private
            refs = setup('-C', 'copy', 'for-each-ref', '--format=%(refname) %(objectname) %(symref)')
            if bare:
                assert b'refs/remotes/' not in refs and not (copy/'data').exists()
            else:
                assert setup('-C', 'copy', 'symbolic-ref', 'refs/remotes/origin/HEAD').strip() == (
                    b'refs/remotes/origin/'+branch.split(b'/', 2)[2])
                assert (copy/'data').read_bytes() == (b'base\n' if ids[selected] == old else b'new\n')
                assert not setup('-C', 'copy', 'status', '--porcelain')
            config = setup('-C', 'copy', 'config', '--get-regexp', '^(remote\\.origin|branch)\\.')
            assert b'refs/private/' not in config
            setup('-C', 'copy', 'fsck', '--strict')
            states.append((refs, sorted(config.splitlines()), result.stdout))
            shutil.rmtree(copy)
        assert states[0] == states[1], (kind, case, flags, states)
        print(fmt, kind, case, default, branch, flags, 'paired', flush=True)

    return git, env, setup, invoke, old, new, pair


def check(root, client, fmt):
    git, env, setup, invoke, old, new, pair = comparisons(root, client, fmt, __file__)
    prepare(root, setup, old, new)
    copy = root/'copy'
    for kind in ('exact', 'branches', 'tags'):
        pair(kind, 'plain', 'main', MAIN)
        pair(kind, 'plain', 'other', ALIAS, '--single-branch')
        pair(kind, 'reverse', 'other', MAIN, '--no-tags')
        pair(kind, 'old', 'main', SIDE, '--single-branch', '--bare')
        pair(kind, 'mixed', 'main', ALIAS, '--single-branch')
        pair(kind, 'unknown', 'other', ALIAS, '--ref-format=reftable')
    pair('one', 'plain', 'other', MAIN)
    pair('one', 'plain', 'main', MAIN, '--single-branch')
    pair('exact', 'mixed', 'main', MAIN)
    pair('exact', 'shift', 'main', ALIAS)
    pair('exact', 'unknown', 'main', MAIN, '-b', 'topic')
    pair('exact', 'fallback', 'alias', ALIAS, '--mirror')
    if client == git:
        return

    setup('config', '--global', 'init.defaultBranch', 'main')
    for case, flags in [('absent', []), ('unknown-head', []), ('missing-map', []),
                        ('missing-map', ['--single-branch']), ('unknown', ['--single-branch']), ('plain', ['--revision=HEAD'])]:
        result, names = invoke(client, 'exact-'+case, flags)
        assert result.returncode == 128 and not names and not copy.exists(), (case, names, result.stderr[:180])
    for case in ('head-map', 'unmatched', 'missing', 'foreign', 'mismatch', 'extra', 'substitute', 'cut', 'late'):
        single = case in ('extra', 'substitute')
        result, names = invoke(client, 'exact-'+case, ['--single-branch'] if single else [])
        assert result.returncode == 128 and not copy.exists(), (case, result.stderr[:180])
        assert names == [HEAD]+([MAIN] if single else ROWS), names
        if case not in ('cut', 'late'):
            assert b'imported refs do not match' in result.stderr, (case, result.stderr[:180])
    print(fmt, 'fifteen invalid selections or streams refused without publication or replay', flush=True)
    private_peer(root, env, git, old)
    for backend in ('files', 'reftable'):
        for case, flags in [('plain', ['--single-branch']), ('unknown', [])]:
            (root/'written').unlink(missing_ok=True)
            args = [*flags, '--ref-format='+backend]
            result, names = invoke(client, 'exact-'+case, args, peer=True)
            assert result.returncode == 128 and (root/'written').exists(), result.stderr[:180]
            assert names == [HEAD]+([MAIN] if flags else ROWS) and not (copy/'data').exists()
            assert setup('-C', 'copy', 'for-each-ref', '--format=%(objectname) %(refname)') == old+b' '+DEST[MAIN]+b'\n'
            shutil.rmtree(copy)
            print(fmt, backend, case, 'private peer retained', flush=True)
            pair('exact', case, 'main', MAIN, *args)


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(sys.argv[2])
    else:
        for algorithm in ('sha1', 'sha256'):
            with tempfile.TemporaryDirectory() as tmp:
                check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), algorithm)
