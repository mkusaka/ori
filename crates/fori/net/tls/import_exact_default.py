"""Check exact private imports for full clones and symbolic default selection."""
import os
from pathlib import Path
import shutil
import sys
import tempfile

from import_direct_head import ALIAS, BASE, MAIN, PRIVATE, SIDE, fixture
from import_exact_set import DEST, HEAD
from import_private import private_peer

BRANCHES = [MAIN, ALIAS, SIDE]
ALL = BRANCHES + [BASE]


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
        if mode == 'one':
            specs = [(MAIN, DEST[MAIN])]
        if mode == 'heads':
            specs = [(name, DEST[name]) for name in BRANCHES]
        if mode == 'unmapped':
            specs.remove((SIDE, DEST[SIDE]))
        if mode == 'unused':
            specs.append((b'refs/heads/unused', PRIVATE+b'heads/other'))
        for source, dst in specs:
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
                branch = {'topic': SIDE, 'alias': ALIAS, 'dangling': b'refs/heads/gone', 'tag': BASE}.get(mode, MAIN)
                rows = {MAIN: new, ALIAS: new, SIDE: old, BASE: old}
                if mode in ('unknown', 'unknown-extra'):
                    rows = dict.fromkeys(ALL, b'?')
                if mode == 'one':
                    rows = {MAIN: new}
                if mode == 'mismatch':
                    rows[SIDE] = new
                lines = [b'@'+branch+b' HEAD', *(oid+b' '+name for name, oid in rows.items())]
                if mode == 'reverse':
                    lines.reverse()
                out.write(b':object-format '+os.environ['FORMAT'].encode()+b'\n'+b'\n'.join(lines)+b'\n\n')
            elif cmd.startswith(b'import '):
                names = set()
                while cmd:
                    assert cmd.startswith(b'import ')
                    names.add(cmd[7:])
                    cmd = read()
                key = {frozenset([MAIN]): 'main', frozenset([ALIAS]): 'alias-only', frozenset([SIDE]): 'side',
                       frozenset(BRANCHES): 'branches', frozenset(ALL): 'full'}[frozenset(names)]
                if mode in ('missing', 'public', 'extra-head', 'swapped', 'unknown-extra', 'sibling'):
                    key = mode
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
    tips = {MAIN: new, ALIAS: new, SIDE: old, BASE: old}

    def stream(names):
        specs = [b'--refspec='+name+b':'+DEST[name] for name in names]
        return setup('-C', 'source', 'fast-export', '--use-done-feature', *specs, *names)

    full = stream(ALL)
    (root/'full').write_bytes(full)
    (root/'branches').write_bytes(stream(BRANCHES))
    (root/'alias-only').write_bytes(stream([ALIAS]))
    (root/'missing').write_bytes(stream([MAIN, ALIAS, BASE]))
    (root/'public').write_bytes(full.replace(DEST[SIDE], SIDE))
    (root/'extra-head').write_bytes(full.replace(DEST[SIDE], DEST[HEAD]))
    (root/'swapped').write_bytes(full.replace(DEST[ALIAS], b'refs/private/temp')
                                 .replace(DEST[SIDE], DEST[ALIAS]).replace(b'refs/private/temp', DEST[SIDE]))
    (root/'unknown-extra').write_bytes(full)
    (root/'sibling').write_bytes(stream([ALIAS]))

    def pair(mode, *flags):
        branch = {'topic': SIDE, 'alias': ALIAS}.get(mode, MAIN)
        selected = SIDE if 'topic' in flags else branch
        single = '--single-branch' in flags
        bare = '--bare' in flags or '--mirror' in flags
        wanted = BRANCHES if '--no-tags' in flags else ALL
        if single or mode == 'one':
            wanted = [branch]
        elif mode == 'reverse':
            wanted = list(reversed(wanted))
        states = []
        for tool in (git, client):
            result, names = invoke(tool, mode, flags)
            assert result.returncode == 0, (tool.name, mode, flags, names, result.stderr[:180])
            # Git requests the symbolic target first; the native batch requests each name once.
            assert names == ([branch]+wanted if tool == git else wanted), names
            assert setup('-C', 'copy', 'symbolic-ref', 'HEAD').strip() == selected
            assert setup('-C', 'copy', 'rev-parse', 'HEAD').strip() == tips[selected]
            private = setup('-C', 'copy', 'for-each-ref', '--format=%(refname) %(objectname)', 'refs/private')
            assert private.splitlines() == sorted(DEST[n]+b' '+tips[n] for n in wanted), private
            refs = setup('-C', 'copy', 'for-each-ref', '--format=%(refname) %(objectname) %(symref)')
            if bare:
                assert b'refs/remotes/' not in refs and not (copy/'data').exists()
            else:
                assert setup('-C', 'copy', 'symbolic-ref', 'refs/remotes/origin/HEAD').strip() == (
                    b'refs/remotes/origin/'+branch.split(b'/', 2)[2])
                assert (copy/'data').read_bytes() == (b'base\n' if selected == SIDE else b'new\n')
                assert not setup('-C', 'copy', 'status', '--porcelain')
            config = setup('-C', 'copy', 'config', '--get-regexp', '^(remote\\.origin|branch)\\.')
            assert b'refs/private/' not in config
            setup('-C', 'copy', 'fsck', '--strict')
            states.append((result.stdout, refs, sorted(config.splitlines())))
            shutil.rmtree(copy)
        assert states[0] == states[1], (mode, flags, states)
        print(fmt, mode, flags, 'paired', flush=True)

    for flags in ([], ['--single-branch']):
        pair('plain', *flags)
        pair('one', *flags)
        pair('unknown', *flags)
        pair('reverse', *flags, '--no-tags')
        pair('topic', *flags, '--ref-format=reftable')
        pair('alias', *flags, '--bare')
        pair('fallback', *flags, '--bare', '--no-tags')
    pair('plain', '--mirror')
    pair('heads', '--no-tags')
    pair('heads', '--single-branch')
    pair('unmapped', '--single-branch')
    pair('unused', '-b', 'topic')
    pair('plain', '--single-branch', '--no-tags')
    if client == git:
        return

    for mode, flags in [('dangling', []), ('dangling', ['--single-branch']), ('tag', []), ('unmapped', []),
                        ('heads', []), ('heads', ['--mirror'])]:
        result, names = invoke(client, mode, flags)
        assert result.returncode == 128 and not names and not copy.exists(), (mode, names, result.stderr[:180])
    for mode in ('mismatch', 'missing', 'public', 'extra-head', 'swapped', 'unknown-extra', 'sibling', 'cut', 'late'):
        single = mode in ('unknown-extra', 'sibling')
        result, names = invoke(client, mode, ['--single-branch'] if single else [])
        assert result.returncode == 128 and not copy.exists(), (mode, names, result.stderr[:180])
        assert names == ([MAIN] if single else ALL), names
        if mode not in ('cut', 'late'):
            assert b'imported refs do not match' in result.stderr, (mode, result.stderr[:180])
    print(fmt, 'fifteen incomplete or invalid snapshots refused without publication or replay', flush=True)
    pair('plain')

    private_peer(root, env, git, old)
    for backend in ('files', 'reftable'):
        for flags in ([], ['--single-branch']):
            (root/'written').unlink(missing_ok=True)
            args = [*flags, '--ref-format='+backend]
            result, names = invoke(client, 'plain', args, peer=True)
            assert result.returncode == 128 and (root/'written').exists(), (args, result.stderr[:180])
            assert names == ([MAIN] if flags else ALL) and not (copy/'data').exists()
            refs = setup('-C', 'copy', 'for-each-ref', '--format=%(objectname) %(refname)')
            assert refs == old+b' '+DEST[MAIN]+b'\n', refs
            shutil.rmtree(copy)
            print(fmt, backend, flags, 'private peer retained before checkout', flush=True)
            pair('plain', *args)


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(sys.argv[2])
    else:
        for algorithm in ('sha1', 'sha256'):
            with tempfile.TemporaryDirectory() as tmp:
                check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), algorithm)
