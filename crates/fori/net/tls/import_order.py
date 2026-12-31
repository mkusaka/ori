"""Compare first-applicable helper mappings against independently generated private results."""
import os
from pathlib import Path
import shutil
import sys
import tempfile

from import_direct_head import ALIAS, fixture
from import_namespaces import BASE, BRANCHES, HEADS, LABELS, MAIN, PRIVATE, SIDE, TAGS, TIP
from import_private import private_peer

ROWS = [MAIN, ALIAS, SIDE, BASE, TIP]
FIRST = {MAIN: PRIVATE+b'preferred/main', TIP: PRIVATE+b'preferred/tag'}
LITERALS = [name+b':'+dst for name, dst in FIRST.items()]
WILDS = [BRANCHES, LABELS]
SECOND = [MAIN+b':'+PRIVATE+b'ignored/main', TIP+b':'+PRIVATE+b'ignored/tag']
OTHER = [HEADS+b'*:'+PRIVATE+b'other-heads/*', TAGS+b'*:'+PRIVATE+b'other-tags/*']
SPECS = {'literal': LITERALS+WILDS, 'wild': WILDS+LITERALS,
         'repeat': LITERALS+SECOND+WILDS, 'twice': WILDS+OTHER,
         'exact': LITERALS+SECOND+[n+b':'+PRIVATE+n[5:] for n in ROWS if n not in FIRST],
         'split': [LITERALS[0], LABELS, BRANCHES, LITERALS[1]],
         'unused': [HEADS+b'absent:'+PRIVATE+b'absent', *WILDS]}


def destination(kind, name):
    if kind in ('literal', 'repeat', 'exact') or (kind == 'split' and name == MAIN):
        return FIRST.get(name, PRIVATE+name[5:])
    return PRIVATE+name[5:]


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
        for spec in SPECS[kind]:
            out.write((b'*' if case == 'required' else b'')+b'refspec '+spec+b'\n')
        out.write(b'import\noption\nobject-format\n\n')
        out.flush()
        while cmd := read():
            if cmd.startswith(b'option '):
                out.write(b'ok\n')
            elif cmd == b'connect git-upload-pack':
                out.write(b'fallback\n')
            elif cmd == b'list':
                old, new = (root/'ids').read_bytes().splitlines()
                rows = {MAIN: new, ALIAS: new, SIDE: old, BASE: old, TIP: new}
                if case == 'unknown':
                    rows = dict.fromkeys(ROWS, b'?')
                if case in ('limit', 'overflow'):
                    rows = {MAIN: new, ALIAS: new, SIDE: old, **dict.fromkeys(extra(case == 'overflow'), new),
                            BASE: old, TIP: new}
                out.write(b':object-format '+os.environ['FORMAT'].encode()+b'\n@'+MAIN+b' HEAD\n')
                for name, oid in rows.items():
                    out.write(oid+b' '+name+b'\n')
                out.write(b'\n')
            elif cmd.startswith(b'import '):
                names = set()
                while cmd:
                    assert cmd.startswith(b'import ')
                    names.add(cmd[7:])
                    cmd = read()
                if case in ('shadow', 'both', 'wrong', 'missing', 'alias', 'limit'):
                    key = case
                elif len(names) == 1:
                    key = names.pop().split(b'/')[-1].decode()
                else:
                    key = 'heads' if names == set(ROWS[:3]) else 'full'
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


def extra(overflow=False):
    return [HEADS+b'other/%03d'%i for i in range(128-len(ROWS)+overflow)]


def check(root, client, fmt):
    git, env, setup, invoke, old, new = fixture(root, fmt)
    env['DRIVER'] = str(Path(__file__).resolve())
    copy = root/'copy'
    setup('-C', 'source', 'update-ref', TIP, new)
    ids = {MAIN: new, ALIAS: new, SIDE: old, BASE: old, TIP: new}
    for kind in SPECS:
        def stream(names):
            options = [b'--refspec='+n+b':'+destination(kind, n) for n in names]
            return setup('-C', 'source', 'fast-export', '--use-done-feature', *options, *names)

        full = stream(ROWS)
        (root/(kind+'-full')).write_bytes(full)
        (root/(kind+'-heads')).write_bytes(stream(ROWS[:3]))
        for name in ROWS:
            (root/(kind+'-'+name.split(b'/')[-1].decode())).write_bytes(stream([name]))

        def pair(case, wanted, *flags):
            states = []
            for tool in (git, client):
                result, names = invoke(tool, kind+'-'+case, flags)
                assert result.returncode == 0, (tool.name, kind, case, flags, names[:6], result.stderr[:180])
                implicit = not any(s == '-b' or s.startswith('--revision=') for s in flags)
                assert names == ([MAIN]+wanted if tool == git and implicit else wanted), names[:6]
                private = setup('-C', 'copy', 'for-each-ref', '--format=%(refname) %(objectname)', 'refs/private')
                assert private.splitlines() == sorted(destination(kind, n)+b' '+ids[n] for n in wanted), private[:240]
                refs = setup('-C', 'copy', 'for-each-ref', '--format=%(refname) %(objectname) %(symref)')
                head = setup('-C', 'copy', 'rev-parse', 'HEAD', '--abbrev-ref', 'HEAD')
                assert head.splitlines()[0] == ids[wanted[0]]
                if '--bare' not in flags and '--mirror' not in flags:
                    assert (copy/'data').read_bytes() == (b'new\n' if ids[wanted[0]] == new else b'base\n')
                    assert not setup('-C', 'copy', 'status', '--porcelain')
                config = setup('-C', 'copy', 'config', '--get-regexp', '^(remote\\.origin|branch)\\.')
                assert b'refs/private/' not in config
                setup('-C', 'copy', 'fsck', '--strict')
                states.append((refs, head, sorted(config.splitlines()), result.stdout))
                shutil.rmtree(copy)
            assert states[0] == states[1], (kind, case, flags)
            print(fmt, kind, case, flags, 'paired', flush=True)

        pair('plain', ROWS)
        pair('required', [MAIN], '--single-branch')
        pair('unknown', [TIP], '--revision=release/current')
        if kind not in ('literal', 'wild'):
            continue
        pair('fallback', ROWS, '--mirror')
        pair('unknown', ROWS[:3], '--no-tags', '--ref-format=reftable')
        pair('plain', [ALIAS], '--single-branch', '-b', 'alias', '--bare')
        pair('plain', [TIP], '--single-branch', '-b', 'release/current', '--no-tags')
        if kind == 'literal':
            ids.update(dict.fromkeys(extra(), new))
            resets = [b'reset '+destination(kind, n)+b'\nfrom '+destination(kind, MAIN)+b'\n\n' for n in extra()]
            (root/'literal-limit').write_bytes(full[:-5]+b''.join(resets)+b'done\n')
            pair('limit', ROWS[:3]+extra()+ROWS[3:], '--ref-format=reftable')
            if client != git:
                result, names = invoke(client, 'literal-overflow', [])
                assert result.returncode == 128 and not names and not copy.exists(), result.stderr[:180]
                assert b'large overlapping helper mapping' in result.stderr, result.stderr[:180]
                print(fmt, '129 overlapping results refused before import', flush=True)
        if client == git:
            continue
        actual = destination(kind, MAIN)
        other = destination('literal' if kind == 'wild' else 'wild', MAIN)
        (root/(kind+'-shadow')).write_bytes(full.replace(actual, other))
        (root/(kind+'-both')).write_bytes(full[:-5]+b'reset '+other+b'\nfrom '+actual+b'\n\ndone\n')
        (root/(kind+'-wrong')).write_bytes(full.replace(destination(kind, TIP), PRIVATE+b'wrong/tag'))
        (root/(kind+'-missing')).write_bytes(stream(ROWS[1:]))
        for case in ('shadow', 'both', 'wrong', 'missing', 'alias', 'cut', 'late'):
            flags = ['--single-branch'] if case == 'alias' else []
            result, names = invoke(client, kind+'-'+case, flags)
            assert result.returncode == 128 and not copy.exists(), (case, result.stderr[:180])
            assert names == ([MAIN] if flags else ROWS), names
            if case not in ('cut', 'late'):
                assert b'imported refs do not match' in result.stderr, (case, result.stderr[:180])
        print(fmt, kind, 'seven failed batches without publication or replay', flush=True)
        if kind == 'literal':
            private_peer(root, env, git, old)
        hook = root/'hooks/reference-transaction'
        hook.write_bytes(hook.read_bytes().replace(other, actual))
        for backend in ('files', 'reftable'):
            (root/'written').unlink(missing_ok=True)
            flags = ['--ref-format='+backend]
            result, names = invoke(client, kind+'-plain', flags, peer=True)
            assert result.returncode == 128 and (root/'written').exists(), result.stderr[:180]
            assert names == ROWS and not (copy/'data').exists()
            assert setup('-C', 'copy', 'for-each-ref', '--format=%(objectname) %(refname)') == old+b' '+actual+b'\n'
            shutil.rmtree(copy)
            print(fmt, kind, backend, 'private peer retained', flush=True)
            pair('plain', ROWS, *flags)


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(sys.argv[2])
    else:
        for algorithm in ('sha1', 'sha256'):
            with tempfile.TemporaryDirectory() as tmp:
                check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), algorithm)
