"""Compare clone selections with one exact helper-private refspec."""
import os
from pathlib import Path
import shutil
import subprocess as sp
import sys
import tempfile

from import_direct_head import ALIAS, BASE, MAIN, PRIVATE, SIDE, fixture
from import_private import private_peer

DEST = PRIVATE+b'heads/main'
SOURCES = {'head': b'HEAD', 'main': MAIN, 'topic': SIDE, 'base': BASE}


def serve(mode):
    key, _, case = mode.partition('-')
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
        spec = SOURCES[key]+b':'+DEST
        spec = {'outside': b'HEAD:refs/private-other/main', 'local': b'HEAD:refs/heads/main',
                'short': b'main:'+DEST, 'remote': b'refs/remotes/origin/main:'+DEST,
                'bad': b'HEAD:refs/private/bad..name', 'forced': b'+HEAD:'+DEST,
                'empty': b':'+DEST, 'wild': b'HEAD:'+DEST+b'/*'}.get(case, spec)
        if case == 'multiple':
            out.write(b'refspec '+MAIN+b':'+DEST+b'\n')
        if case == 'bidi':
            out.write(b'bidi-import\n')
        if case == 'marks':
            out.write(b'import-marks marks\n')
        if case == 'mandatory':
            out.write(b'*')
        out.write(b'refspec '+spec+b'\nimport\noption\nobject-format\n\n')
        out.flush()
        while cmd := read():
            if cmd.startswith(b'option '):
                out.write(b'ok\n')
            elif cmd == b'connect git-upload-pack':
                out.write(b'fallback\n')
            elif cmd == b'list':
                old, new = (root/'ids').read_bytes().splitlines()
                rows = {b'HEAD': new, MAIN: new, ALIAS: new, SIDE: old, BASE: old}
                if case == 'symbolic':
                    rows[b'HEAD'] = b'@'+MAIN
                if case == 'unknown':
                    rows[SOURCES[key]] = b'?'
                if case == 'missing':
                    del rows[SOURCES[key]]
                if case == 'mismatch':
                    rows[SOURCES[key]] = old if key in ('head', 'main') else new
                if case == 'null':
                    rows[SOURCES[key]] = b'0'*len(old)
                if case == 'only':
                    rows = {SOURCES[key]: rows[SOURCES[key]]}
                if case == 'collision':
                    rows[b'refs/heads/base'] = new
                lines = [oid+b' '+name for name, oid in rows.items()]
                out.write(b':object-format '+os.environ['FORMAT'].encode()+b'\n'+b'\n'.join(lines)+b'\n\n')
            elif cmd.startswith(b'import '):
                assert cmd[7:] == SOURCES[key] and not read(), cmd
                stream = (root/('main' if key in ('head', 'main') else 'exact-old')).read_bytes()
                if case == 'substitute':
                    stream = stream.replace(DEST, PRIVATE+b'heads/alias')
                if case == 'extra':
                    stream = (root/'extra').read_bytes()
                if case == 'public':
                    stream = (root/'main-local').read_bytes()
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
    (root/'exact-old').write_bytes((root/'side').read_bytes().replace(PRIVATE+b'heads/topic', DEST))

    def pair(mode, *flags):
        key = mode.split('-')[0]
        ref = SOURCES[key]
        tip = old if key in ('topic', 'base') else new
        revision = any(flag.startswith('--revision=') for flag in flags)
        detached = revision or key == 'base'
        bare = '--bare' in flags
        states = []
        for tool in (git, client):
            result, names = invoke(tool, mode, flags)
            assert result.returncode == 0, (tool.name, mode, flags, names, result.stderr[:200])
            assert names == [ref], (mode, names)
            assert setup('-C', 'copy', 'rev-parse', 'HEAD').strip() == tip
            attached = sp.run([git, '-C', 'copy', 'symbolic-ref', '-q', 'HEAD'], cwd=root, env=env,
                              capture_output=True, timeout=10)
            assert (attached.returncode, attached.stdout) == ((1, b'') if detached else (0, ref+b'\n')), attached
            refs = setup('-C', 'copy', 'for-each-ref', '--format=%(refname) %(objectname) %(symref)')
            private = setup('-C', 'copy', 'for-each-ref', '--format=%(refname) %(objectname)', 'refs/private')
            assert private == DEST+b' '+tip+b'\n', private
            if revision:
                assert refs == DEST+b' '+tip+b' \n', refs
            if bare:
                assert not (copy/'data').exists() and b'refs/remotes/' not in refs
            else:
                assert (copy/'data').read_bytes() == (b'base\n' if tip == old else b'new\n')
                assert not setup('-C', 'copy', 'status', '--porcelain')
            config = setup('-C', 'copy', 'config', '--get-regexp', '^(remote\\.origin|branch)\\.')
            assert b'refs/private/' not in config and (b'remote.origin.fetch' in config) == (not revision and not bare)
            setup('-C', 'copy', 'fsck', '--strict')
            states.append((refs, sorted(config.splitlines()), result.stdout))
            shutil.rmtree(copy)
        assert states[0] == states[1], (mode, flags, states)
        print(fmt, mode, flags, 'paired', flush=True)

    for case in ('plain', 'only', 'fallback', 'mandatory', 'unknown'):
        pair('head-'+case, '--revision=HEAD')
    pair('head-plain', '--revision=HEAD', '--bare')
    pair('head-plain', '--revision=HEAD', '--ref-format=reftable')
    pair('main-symbolic', '--revision=HEAD')
    pair('base-collision', '--revision=base')
    pair('topic-plain', '--single-branch', '-b', 'topic')
    pair('main-plain', '--single-branch', '-b', 'main')
    for key in ('main', 'topic', 'base'):
        pair(key+'-plain', '--revision='+key)
        pair(key+'-unknown', '--revision='+SOURCES[key].decode())
        pair(key+'-plain', '--single-branch', '-b', key, '--no-tags')
        pair(key+'-fallback', '--single-branch', '-b', key, '--bare', '--no-tags')
    if client == git:
        return

    for key in ('head', 'main', 'base'):
        revision = '--revision='+('HEAD' if key == 'head' else key)
        for case in ('missing', 'null', 'mismatch', 'substitute', 'extra', 'public', 'cut', 'late'):
            result, names = invoke(client, key+'-'+case, [revision])
            assert result.returncode == 128 and not copy.exists(), (key, case, result.stderr[:200])
            assert names == ([] if case in ('missing', 'null') else [SOURCES[key]]), names
            if case in ('mismatch', 'substitute', 'extra', 'public'):
                assert b'imported refs do not match' in result.stderr, result.stderr[:200]
        print(fmt, key, 'eight failed imports without publication or replay', flush=True)
        pair(key+'-plain', revision)

    for case in ('outside', 'local', 'short', 'remote', 'bad', 'forced', 'empty', 'wild', 'multiple', 'bidi', 'marks'):
        calls = root/'calls'
        calls.write_bytes(b'')
        result = sp.run([client, '-c', 'protocol.directhead.allow=always', 'clone', '-q', '--revision=HEAD',
                         'directhead::head-'+case, 'copy'], cwd=root, env=env, timeout=15, capture_output=True)
        assert result.returncode == 128 and not copy.exists(), (case, result.stderr[:180])
        assert calls.read_bytes().splitlines() == [b'capabilities'], (case, calls.read_bytes())
    print(fmt, 'eleven ineligible mappings stopped at capabilities', flush=True)

    for mode, flags in [('base-collision', ['--single-branch', '-b', 'base']),
                        ('head-plain', []), ('head-plain', ['--single-branch']),
                        ('head-symbolic', ['--revision=HEAD']), ('head-plain', ['--revision=main']),
                        ('main-plain', ['--revision=HEAD']), ('main-plain', ['--revision=alias']),
                        ('main-plain', ['--single-branch', '-b', 'base']), ('base-plain', ['--revision=main']),
                        ('main-plain', ['--revision='+new.decode()]), ('main-plain', ['--mirror'])]:
        result, names = invoke(client, mode, flags)
        assert result.returncode == 128 and not names and not copy.exists(), (mode, flags, names, result.stderr[:180])
    print(fmt, 'eleven unsupported selections refused before import', flush=True)

    private_peer(root, env, git, old)
    for backend in ('files', 'reftable'):
        (root/'written').unlink(missing_ok=True)
        flags = ['--revision=HEAD', '--ref-format='+backend]
        result, names = invoke(client, 'head-plain', flags, peer=True)
        assert result.returncode == 128 and (root/'written').exists(), (backend, result.stderr[:180])
        assert names == [b'HEAD'] and not (copy/'data').exists()
        refs = setup('-C', 'copy', 'for-each-ref', '--format=%(objectname) %(refname)')
        assert refs == old+b' '+DEST+b'\n', refs
        shutil.rmtree(copy)
        print(fmt, backend, 'exact private peer retained before checkout', flush=True)
        pair('head-plain', *flags)


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(sys.argv[2])
    else:
        for algorithm in ('sha1', 'sha256'):
            with tempfile.TemporaryDirectory() as tmp:
                check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), algorithm)
