"""Check one selected import from a set of exact private helper mappings."""
import os
from pathlib import Path
import shutil
import subprocess as sp
import sys
import tempfile

from import_direct_head import ALIAS, BASE, MAIN, PRIVATE, SIDE, fixture
from import_private import private_peer

HEAD = b'HEAD'
DEST = {HEAD: PRIVATE+b'default', MAIN: PRIVATE+b'heads/main', ALIAS: PRIVATE+b'heads/main-alt',
        SIDE: PRIVATE+b'heads/topic', BASE: PRIVATE+b'labels/old'}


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
        specs = list(DEST.items())
        if mode == 'reverse':
            specs.reverse()
        if mode == 'fallback':
            out.write(b'connect\n')
        if mode == 'marks':
            out.write(b'export-marks marks\n')
        if mode == 'bidi':
            out.write(b'bidi-import\n')
        if mode == 'unmapped':
            specs.pop(1)
        if mode == 'two':
            specs = specs[:2]
        if mode == 'many':
            specs = [(b'refs/heads/unused%d'%i, PRIVATE+b'unused/%d'%i) for i in range(119)] + specs
        if mode in ('limit', 'overflow'):
            remaining = 65536 + (mode == 'overflow') - sum(len(src)+1+len(dst) for src, dst in specs)
            for i in range(100):
                src = b'refs/heads/unused%d'%i
                prefix = PRIVATE+b'other/%d/'%i+b'part/'*100
                size = remaining // (100-i)
                specs.append((src, prefix+b'x'*(size-len(src)-1-len(prefix))))
                remaining -= size
            assert sum(len(src)+1+len(dst) for src, dst in specs) == 65536 + (mode == 'overflow')
        extra = {'duplicate': (MAIN, DEST[MAIN]), 'source': (MAIN, PRIVATE+b'other'),
                 'destination': (b'refs/heads/other', DEST[MAIN]), 'child': (b'refs/heads/other', DEST[MAIN]+b'/child'),
                 'parent': (b'refs/heads/other', PRIVATE+b'heads'), 'outside': (b'refs/heads/other', b'refs/heads/local'),
                 'wild': (b'refs/heads/*', PRIVATE+b'other/*'), 'short': (b'other', PRIVATE+b'other'),
                 'foreign': (b'refs/notes/other', PRIVATE+b'other')}
        if mode in extra:
            specs.append(extra[mode])
        for source, dst in specs:
            if mode == 'mandatory':
                out.write(b'*')
            out.write(b'refspec '+source+b':'+dst+b'\n')
        out.write(b'import\noption\nobject-format\n\n')
        out.flush()
        while cmd := read():
            if cmd.startswith(b'option '):
                out.write(b'ok\n')
            elif cmd == b'connect git-upload-pack':
                out.write(b'fallback\n')
            elif cmd == b'list':
                old, new = (root/'ids').read_bytes().splitlines()
                rows = {HEAD: new, MAIN: new, ALIAS: new, SIDE: old, BASE: old}
                if mode == 'two':
                    rows = {HEAD: new, MAIN: new}
                if mode == 'symbolic':
                    rows[HEAD] = b'@'+MAIN
                if mode == 'unknown':
                    rows = dict.fromkeys(rows, b'?')
                if mode == 'mismatch':
                    rows[MAIN] = old
                lines = [oid+b' '+name for name, oid in rows.items()]
                out.write(b':object-format '+os.environ['FORMAT'].encode()+b'\n'+b'\n'.join(lines)+b'\n\n')
            elif cmd.startswith(b'import '):
                ref = cmd[7:]
                assert not read(), cmd
                key = {MAIN: 'main', HEAD: 'head', SIDE: 'side', BASE: 'label', ALIAS: 'alternate'}[ref]
                if mode in ('extra', 'substitute', 'wrong-head', 'public'):
                    key = {'extra': 'two-results', 'substitute': 'alternate', 'wrong-head': 'head',
                           'public': 'main-local'}[mode]
                stream = (root/key).read_bytes()
                out.write(stream[:-5] if mode == 'cut' else stream)
                out.flush()
                if mode == 'late':
                    sys.exit(9)
                read()
                return
            else:
                raise AssertionError(cmd)
            out.flush()


def check(root, client, fmt):
    git, env, setup, invoke, old, new = fixture(root, fmt)
    env['DRIVER'] = str(Path(__file__).resolve())
    copy = root/'copy'
    (root/'head').write_bytes((root/'main').read_bytes().replace(DEST[MAIN], DEST[HEAD]))
    (root/'label').write_bytes((root/'side').read_bytes().replace(DEST[SIDE], DEST[BASE]))
    for key, source in [('alternate', 'alias'), ('two-results', 'extra')]:
        (root/key).write_bytes((root/source).read_bytes().replace(PRIVATE+b'heads/alias', DEST[ALIAS]))

    def pair(mode, ref, *flags):
        revision = any(arg.startswith('--revision=') for arg in flags)
        detached = revision or ref == BASE
        bare = '--bare' in flags
        tip = old if ref in (BASE, SIDE) else new
        states = []
        for tool in (git, client):
            result, names = invoke(tool, mode, flags)
            assert result.returncode == 0 and names == [ref], (mode, flags, names, result.stderr[:200])
            assert setup('-C', 'copy', 'rev-parse', 'HEAD').strip() == tip
            branch = setup('-C', 'copy', 'rev-parse', '--abbrev-ref', 'HEAD').strip()
            assert branch == (HEAD if detached else ref.split(b'/', 2)[2]), branch
            refs = setup('-C', 'copy', 'for-each-ref', '--format=%(refname) %(objectname) %(symref)')
            private = setup('-C', 'copy', 'for-each-ref', '--format=%(refname) %(objectname)', 'refs/private')
            assert private == DEST[ref]+b' '+tip+b'\n', private
            if revision:
                assert refs == DEST[ref]+b' '+tip+b' \n', refs
            if bare:
                assert not (copy/'data').exists() and b'refs/remotes/' not in refs
            else:
                assert (copy/'data').read_bytes() == (b'base\n' if tip == old else b'new\n')
                assert not setup('-C', 'copy', 'status', '--porcelain')
            config = setup('-C', 'copy', 'config', '--get-regexp', '^(remote\\.origin|branch)\\.')
            assert b'refs/private/' not in config and (b'remote.origin.fetch' in config) == (not bare and not revision)
            setup('-C', 'copy', 'fsck', '--strict')
            states.append((result.stdout, refs, sorted(config.splitlines())))
            shutil.rmtree(copy)
        assert states[0] == states[1], (mode, flags, states)
        print(fmt, mode, ref, flags, 'paired', flush=True)

    pair('plain', MAIN, '--revision=main')
    pair('two', HEAD, '--revision=HEAD')
    pair('symbolic', MAIN, '--revision=HEAD')
    pair('reverse', HEAD, '--revision=HEAD', '--bare')
    pair('mandatory', ALIAS, '--revision=refs/heads/alias')
    pair('many', BASE, '--revision=base')
    pair('limit', MAIN, '--revision=main')
    pair('fallback', MAIN, '--single-branch', '-b', 'main')
    pair('plain', SIDE, '--single-branch', '-b', 'topic', '--ref-format=reftable')
    pair('reverse', BASE, '--single-branch', '-b', 'base', '--no-tags')
    pair('plain', ALIAS, '--single-branch', '-b', 'alias', '--bare')
    for ref, name in [(HEAD, 'HEAD'), (MAIN, 'main'), (SIDE, 'topic'), (BASE, 'base')]:
        pair('unknown', ref, '--revision='+name)
    if client == git:
        return

    for mode in ('duplicate', 'source', 'destination', 'child', 'parent', 'outside', 'wild', 'short', 'foreign',
                 'marks', 'bidi', 'overflow'):
        calls = root/'calls'
        calls.write_bytes(b'')
        result = sp.run([client, '-c', 'protocol.directhead.allow=always', 'clone', '-q', '--revision=main',
                         'directhead::'+mode, 'copy'], cwd=root, env=env, timeout=15, capture_output=True)
        assert result.returncode == 128 and not copy.exists(), (mode, result.stderr[:180])
        assert calls.read_bytes().splitlines() == [b'capabilities'], (mode, calls.read_bytes())
    print(fmt, 'twelve invalid mapping sets rejected at capabilities', flush=True)
    for mode, flags in [('unmapped', ['--revision=main']), ('unmapped', []), ('unmapped', ['--single-branch']),
                        ('unmapped', ['--mirror']), ('plain', ['--revision='+new.decode()])]:
        result, names = invoke(client, mode, flags)
        assert result.returncode == 128 and not names and not copy.exists(), (mode, names, result.stderr[:180])
    for mode in ('extra', 'substitute', 'wrong-head', 'public', 'mismatch', 'cut', 'late'):
        result, names = invoke(client, mode, ['--revision=main'])
        assert result.returncode == 128 and names == [MAIN] and not copy.exists(), (mode, names, result.stderr[:180])
        if mode not in ('cut', 'late'):
            assert b'imported refs do not match' in result.stderr, (mode, result.stderr[:180])
    print(fmt, 'twelve rejected selections or streams without publication or replay', flush=True)
    pair('reverse', MAIN, '--revision=main')

    private_peer(root, env, git, old)
    for backend in ('files', 'reftable'):
        (root/'written').unlink(missing_ok=True)
        flags = ['--revision=main', '--ref-format='+backend]
        result, names = invoke(client, 'reverse', flags, peer=True)
        assert result.returncode == 128 and (root/'written').exists(), (backend, result.stderr[:180])
        assert names == [MAIN] and not (copy/'data').exists()
        refs = setup('-C', 'copy', 'for-each-ref', '--format=%(objectname) %(refname)')
        assert refs == old+b' '+DEST[MAIN]+b'\n', refs
        shutil.rmtree(copy)
        print(fmt, backend, 'selected private peer retained before checkout', flush=True)
        pair('reverse', MAIN, *flags)


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(sys.argv[2])
    else:
        for algorithm in ('sha1', 'sha256'):
            with tempfile.TemporaryDirectory() as tmp:
                check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), algorithm)
