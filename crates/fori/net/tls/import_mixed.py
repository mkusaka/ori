"""Compare private helper imports with disjoint wildcard and literal namespaces."""
import os
from pathlib import Path
import shutil
import subprocess as sp
import sys
import tempfile

from import_direct_head import fixture
from import_namespaces import BASE, BRANCHES, HEADS, LABELS, MAIN, PRIVATE, SIDE, TAGS, TIP
from import_private import private_peer

ALL = [MAIN, SIDE, BASE, TIP]
HEAD = b'HEAD'
EXACT = {HEAD: PRIVATE+b'default', MAIN: PRIVATE+b'heads/main', SIDE: PRIVATE+b'heads-alt/old',
         BASE: PRIVATE+b'labels/old', TIP: PRIVATE+b'heads-alt/tip'}
BAD = {
    'overlap': MAIN+b':'+PRIVATE+b'heads/other',
    'unused-overlap': HEADS+b'unlisted:'+PRIVATE+b'heads/unlisted',
    'duplicate': BASE+b':'+EXACT[BASE]+b'/other',
    'same': TAGS+b'other:'+PRIVATE+b'heads',
    'child': TAGS+b'other:'+PRIVATE+b'heads/unused',
    'parent': TAGS+b'other:refs/private/bridge',
    'tag-parent': TAGS+b'other:'+PRIVATE+b'labels',
    'tag-child': TAGS+b'other:'+EXACT[BASE]+b'/child',
    'tag-wild': TAGS+b'*:'+PRIVATE+b'labels/*',
    'foreign': b'refs/notes/other:'+PRIVATE+b'other',
    'public': TAGS+b'other:refs/tags/other',
    'partial': TAGS+b'v*:'+PRIVATE+b'heads/v*',
}


def specs(kind):
    names = [BASE, TIP] if kind == 'branches' else [MAIN, SIDE]
    return [BRANCHES if kind == 'branches' else LABELS, *(name+b':'+EXACT[name] for name in names)]


def serve(mode):
    root = Path(os.environ['HOME'])
    kind, case = mode.split('-', 1)
    inp, out = sys.stdin.buffer, sys.stdout.buffer
    with (root/'calls').open('ab') as log:
        def read():
            line = inp.readline()
            log.write(line)
            log.flush()
            return line.rstrip(b'\n')

        assert read() == b'capabilities'
        mappings = specs(kind)
        if case in BAD:
            mappings.append(BAD[case])
        if case == 'missing':
            mappings.pop()
        if case == 'fallback':
            out.write(b'connect\n')
        if case in ('direct', 'symbolic', 'unknown-head'):
            mappings.append(HEAD+b':'+EXACT[HEAD])
        if case == 'unused':
            prefix = TAGS if kind == 'branches' else HEADS
            mappings.append(prefix+b'absent:'+PRIVATE+b'other')
        if case in ('reverse', 'overlap', 'child', 'tag-wild'):
            mappings.reverse()
        for spec in mappings:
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
                rows = {MAIN: new, SIDE: old, BASE: old, TIP: new}
                if case == 'unknown':
                    rows = dict.fromkeys(ALL, b'?')
                if case == 'mismatch':
                    rows[BASE] = new
                head = new if case in ('direct', 'no-head-map') else b'@'+MAIN
                if case == 'unknown-head':
                    head = b'?'
                out.write(b':object-format '+os.environ['FORMAT'].encode()+b'\n'+head+b' HEAD\n')
                for name, oid in rows.items():
                    out.write(oid+b' '+name+b'\n')
                out.write(b'\n')
            elif cmd.startswith(b'import '):
                names = set()
                while cmd:
                    assert cmd.startswith(b'import ')
                    names.add(cmd[7:])
                    cmd = read()
                if len(names) == 1:
                    key = names.pop().split(b'/')[-1].decode()
                else:
                    key = {frozenset(ALL): 'full', frozenset(ALL[:2]): 'heads'}[frozenset(names)]
                if case in ('wrong', 'short', 'extra'):
                    key = case
                out.write((root/(kind+'-'+key)).read_bytes())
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
    setup('-C', 'source', 'update-ref', TIP, new)
    copy = root/'copy'
    ids = {HEAD: new, MAIN: new, SIDE: old, BASE: old, TIP: new}
    if client != git:
        for case in BAD:
            (root/'calls').write_bytes(b'')
            result = sp.run([client, '-c', 'protocol.directhead.allow=always', 'clone', '-q',
                             'directhead::branches-'+case, 'copy'], cwd=root, env=env, capture_output=True, timeout=15)
            assert result.returncode == 128 and not copy.exists(), (case, result.stderr[:150])
            assert (root/'calls').read_bytes().splitlines() == [b'capabilities'], case
        print(fmt, 'twelve overlapping or invalid sets refused before listing', flush=True)
        private_peer(root, env, git, old)

    for kind in ('branches', 'tags'):
        prefix = HEADS if kind == 'branches' else TAGS
        dst = {name: PRIVATE+name[5:] if name.startswith(prefix) else EXACT[name] for name in ids}

        def stream(names):
            options = [b'--refspec='+spec for spec in specs(kind)]
            return setup('-C', 'source', 'fast-export', '--use-done-feature', *options, *names)

        full = stream(ALL)
        (root/(kind+'-full')).write_bytes(full)
        (root/(kind+'-HEAD')).write_bytes(stream([MAIN]).replace(dst[MAIN], dst[HEAD]))
        for key, names in [('heads', ALL[:2]), ('short', ALL[:-1]), ('extra', [MAIN, BASE])]:
            (root/(kind+'-'+key)).write_bytes(stream(names))
        for name in ALL:
            (root/(kind+'-'+name.split(b'/')[-1].decode())).write_bytes(stream([name]))
        other = BASE if kind == 'branches' else SIDE
        (root/(kind+'-wrong')).write_bytes(full.replace(dst[other], PRIVATE+other[5:]))

        def pair(case, wanted, *flags):
            states = []
            for tool in (git, client):
                result, names = invoke(tool, kind+'-'+case, flags)
                assert result.returncode == 0, (kind, case, flags, names, result.stderr[:160])
                implicit = not any(s == '-b' or s.startswith('--revision=') for s in flags)
                assert names == ([MAIN]+wanted if tool == git and implicit else wanted), names
                private = setup('-C', 'copy', 'for-each-ref', '--format=%(refname) %(objectname)', 'refs/private')
                assert private.splitlines() == sorted(dst[n]+b' '+ids[n] for n in wanted), private
                refs = setup('-C', 'copy', 'for-each-ref', '--format=%(refname) %(objectname) %(symref)')
                config = setup('-C', 'copy', 'config', '--get-regexp', '^(remote\\.origin|branch)\\.')
                assert b'refs/private/' not in config
                head = setup('-C', 'copy', 'rev-parse', 'HEAD', '--abbrev-ref', 'HEAD')
                assert head.splitlines()[0] == ids[wanted[0]]
                if '--bare' not in flags and '--mirror' not in flags:
                    assert (copy/'data').read_bytes() == (b'new\n' if ids[wanted[0]] == new else b'base\n')
                    assert not setup('-C', 'copy', 'status', '--porcelain')
                setup('-C', 'copy', 'fsck', '--strict')
                states.append((result.stdout, head, refs, sorted(config.splitlines())))
                shutil.rmtree(copy)
            assert states[0] == states[1], (case, flags, states)
            print(fmt, kind, case, flags, 'paired', flush=True)

        pair('plain', ALL)
        pair('reverse', ALL, '--mirror')
        pair('unused', ALL, '--bare')
        pair('unknown', ALL, '--ref-format=reftable')
        pair('required', ALL[:2], '--no-tags')
        pair('fallback', [MAIN], '--single-branch')
        pair('reverse', [SIDE], '--single-branch', '-b', 'topic')
        pair('plain', [BASE], '--single-branch', '-b', 'base', '--no-tags')
        pair('reverse', [TIP], '--single-branch', '-b', 'release/current', '--bare')
        pair('plain', [SIDE], '--revision=topic')
        pair('unknown', [BASE], '--revision=base')
        pair('direct', [HEAD], '--revision=HEAD')
        pair('symbolic', [MAIN], '--revision=HEAD')
        if client == git:
            continue
        for case, flags in [('no-head-map', ['--revision=HEAD']), ('unknown-head', []),
                            ('unknown-head', ['--single-branch'])]:
            result, names = invoke(client, kind+'-'+case, flags)
            assert result.returncode == 128 and not names and not copy.exists(), (case, names, result.stderr[:150])
        for case in ('missing', 'wrong', 'short', 'mismatch', 'extra', 'late'):
            flags = ['--single-branch'] if case == 'extra' else []
            result, names = invoke(client, kind+'-'+case, flags)
            assert result.returncode == 128 and not copy.exists(), (case, names, result.stderr[:150])
            assert names == ([] if case == 'missing' else [MAIN] if flags else ALL), names
            if case not in ('missing', 'late'):
                assert b'imported refs do not match' in result.stderr, (case, result.stderr[:150])
        print(fmt, kind, 'nine failures without publication or replay', flush=True)
        for backend in ('files', 'reftable'):
            (root/'written').unlink(missing_ok=True)
            args = ['--ref-format='+backend]
            result, names = invoke(client, kind+'-plain', args, peer=True)
            assert result.returncode == 128 and names == ALL and (root/'written').exists()
            assert not (copy/'data').exists()
            assert setup('-C', 'copy', 'for-each-ref', '--format=%(objectname) %(refname)') == old+b' '+dst[MAIN]+b'\n'
            shutil.rmtree(copy)
            print(fmt, kind, backend, 'private peer retained', flush=True)
            pair('plain', ALL, *args)


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(sys.argv[2])
    else:
        for algorithm in ('sha1', 'sha256'):
            with tempfile.TemporaryDirectory() as tmp:
                check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), algorithm)
