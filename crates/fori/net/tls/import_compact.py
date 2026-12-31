"""Check large private helper selections with one pattern per namespace."""
import os
from pathlib import Path
import shutil
import sys
import tempfile

from import_direct_head import fixture
from import_namespaces import HEADS, PRIVATE, TAGS
from import_private import private_peer

HEAD = b'HEAD'
DEFAULT = PRIVATE+b'default'
BRANCH = HEADS+b'team/pre*-ready:'+PRIVATE+b'branches/*'
LABEL = TAGS+b'v*:'+PRIVATE+b'labels/*'
DEST = HEADS+b'*:'+PRIVATE+b'line-*-tip'
TAG_DEST = TAGS+b'*:'+PRIVATE+b'version-*/value'
SPECS = {'source': [BRANCH, LABEL], 'destination': [TAG_DEST, DEST],
         'both': [HEAD+b':'+DEFAULT, HEADS+b'team/pre*-ready:'+PRIVATE+b'line-*-tip', LABEL],
         'competing': [BRANCH, DEST, LABEL], 'budget': [DEST.replace(b'line-', b'part/'*105), LABEL]}


def rows(kind, case):
    count = 126 - (kind == 'both') if case == 'boundary' else 129
    names = [HEADS+b'team/pre%d-ready'%i for i in range(count)]
    names.extend([TAGS+b'v2/stable', TAGS+b'v1'])
    if case == 'collision':
        names[-3:] = [HEADS+b'team/prex-ready', HEADS+b'team/prex-alt-ready', HEADS+b'team/prex/y-ready']
    if case == 'invalid':
        names[-1] = TAGS+b'v.bad'
    if case == 'outside':
        names[-1] = HEADS+b'other'
    if kind == 'both':
        names.insert(0, HEAD)
    return names


def serve(mode, specs=SPECS, listing=rows):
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
        for spec in specs[kind]:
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
                names = listing(kind, case)
                out.write(b':object-format '+os.environ['FORMAT'].encode()+b'\n')
                if HEAD not in names:
                    out.write(b'@'+names[0]+b' HEAD\n')
                for name in names:
                    oid = old if name.startswith(TAGS) else new
                    if case == 'unknown' and name != HEAD:
                        oid = b'?'
                    out.write(oid+b' '+name+b'\n')
                out.write(b'\n')
            elif cmd.startswith(b'import '):
                while line := read():
                    assert line.startswith(b'import ')
                key = case if case in ('wrong', 'missing', 'foreign', 'boundary', 'heads') else 'full'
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


def prepare(root, client, fmt, driver, listing):
    git, env, setup, invoke, old, new = fixture(root, fmt)
    env['DRIVER'] = str(Path(driver).resolve())
    copy = root/'copy'
    first = HEADS+b'team/pre0-ready'
    tag = TAGS+b'v1'
    setup('-C', 'source', 'update-ref', first, new)
    setup('-C', 'source', 'update-ref', tag, old)

    def pair(kind, case, destinations, *flags):
        states = []
        names = [n for n in listing(kind, case) if case != 'heads' or not n.startswith(TAGS)]
        for tool in (git, client):
            result, calls = invoke(tool, kind+'-'+case, flags)
            assert not result.returncode, (tool.name, kind, case, len(calls), result.stderr[:180])
            assert calls == ([first]+names if tool == git and HEAD not in names else names), calls[:3]
            private = setup('-C', 'copy', 'for-each-ref', '--format=%(refname) %(objectname)', 'refs/private')
            expected = sorted(destinations[n]+b' '+(old if n.startswith(TAGS) else new) for n in names)
            assert private.splitlines() == expected, (kind, case, len(expected))
            refs = setup('-C', 'copy', 'for-each-ref', '--format=%(refname) %(objectname) %(symref)')
            head = setup('-C', 'copy', 'rev-parse', 'HEAD', '--abbrev-ref', 'HEAD')
            assert head.splitlines() == [new, first[len(HEADS):]], head
            config = setup('-C', 'copy', 'config', '--get-regexp', '^(remote\\.origin|branch)\\.')
            assert PRIVATE not in config
            if '--bare' not in flags and '--mirror' not in flags:
                assert (copy/'data').read_bytes() == b'new\n' and not setup('-C', 'copy', 'status', '--porcelain')
            setup('-C', 'copy', 'fsck', '--strict')
            states.append((refs, head, sorted(config.splitlines()), result.stdout))
            shutil.rmtree(copy)
        assert states[0] == states[1], (kind, case, flags)
        print(fmt, kind, case, len(names), flags, 'paired', flush=True)

    return git, env, setup, invoke, old, pair


def check(root, client, fmt):
    git, env, setup, invoke, old, compare = prepare(root, client, fmt, __file__, rows)
    copy = root/'copy'
    first = HEADS+b'team/pre0-ready'
    tag = TAGS+b'v1'
    for kind in ('source', 'destination', 'both'):
        branches = {'source': b'branches/%d', 'destination': b'line-team/pre%d-ready-tip', 'both': b'line-%d-tip'}
        tags = b'version-v%s/value' if kind == 'destination' else b'labels/%s'
        destinations = {HEAD: DEFAULT, tag: PRIVATE+tags%b'1', TAGS+b'v2/stable': PRIVATE+tags%b'2/stable'}
        for i in range(129):
            destinations[HEADS+b'team/pre%d-ready'%i] = PRIVATE+branches[kind]%i

        def wanted(case):
            return [n for n in rows(kind, case) if case != 'heads' or not n.startswith(TAGS)]

        def stream(case):
            names = wanted(case)
            seeds = [first] + ([tag] if tag in names else [])
            options = [b'--refspec='+n+b':'+destinations[n] for n in seeds]
            base = setup('-C', 'source', 'fast-export', '--use-done-feature', *options, *seeds)
            resets = []
            for name in names:
                if name in seeds or (case == 'missing' and name == names[-2]):
                    continue
                dst = destinations[name]
                if case == 'foreign' and name == names[-2]:
                    dst = PRIVATE+b'other'
                origin = tag if name.startswith(TAGS) and case != 'wrong' else first
                resets.append(b'reset '+dst+b'\nfrom '+destinations[origin]+b'\n\n')
            (root/(kind+'-'+case)).write_bytes(base[:-5]+b''.join(resets)+b'done\n')

        for case in ('full', 'heads', 'boundary'):
            stream(case)

        def pair(case, *flags):
            compare(kind, case, destinations, *flags)

        pair('plain')
        pair('boundary', '--bare')
        pair('heads', '--no-tags')
        pair('fallback', '--mirror')
        pair('required', '--ref-format=reftable')
        pair('unknown')
        if client == git or kind != 'source':
            continue
        for mode in ('source-collision', 'source-invalid', 'source-outside', 'competing-outside', 'budget-plain'):
            result, calls = invoke(client, mode, [])
            assert result.returncode == 128 and not calls and not copy.exists(), (mode, result.stderr[:180])
            if mode == 'source-collision':
                assert b'conflicting private helper destinations' in result.stderr
            if mode == 'competing-outside':
                assert b'large partial helper mapping' in result.stderr
            if mode == 'budget-plain':
                assert b'large private helper mapping' in result.stderr
        for case in ('wrong', 'missing', 'foreign', 'cut', 'late'):
            stream(case)
            result, calls = invoke(client, kind+'-'+case, [])
            assert result.returncode == 128 and calls == wanted(case) and not copy.exists(), (case, result.stderr[:180])
            if case not in ('cut', 'late'):
                assert b'imported refs do not match' in result.stderr
        print(fmt, 'five preflight and five stream failures without publication or replay', flush=True)
        private_peer(root, env, git, old)
        hook = root/'hooks/reference-transaction'
        dst = destinations[HEADS+b'team/pre128-ready']
        hook.write_bytes(hook.read_bytes().replace(PRIVATE+b'heads/main', dst))
        for backend in ('files', 'reftable'):
            (root/'written').unlink(missing_ok=True)
            flags = ['--ref-format='+backend]
            result, calls = invoke(client, kind+'-plain', flags, peer=True)
            assert result.returncode == 128 and (root/'written').exists(), result.stderr[:180]
            assert calls == wanted('plain') and not (copy/'data').exists()
            assert setup('-C', 'copy', 'for-each-ref', '--format=%(objectname) %(refname)') == old+b' '+dst+b'\n'
            shutil.rmtree(copy)
            print(fmt, backend, 'late private peer retained', flush=True)
            pair('plain', *flags)


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(sys.argv[2])
    else:
        for algorithm in ('sha1', 'sha256'):
            with tempfile.TemporaryDirectory() as tmp:
                check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), algorithm)
