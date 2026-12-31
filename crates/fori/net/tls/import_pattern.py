"""Compare ordered helper imports that capture only part of a branch or tag name."""
import os
from pathlib import Path
import shutil
import sys
import tempfile

from import_direct_head import fixture
from import_namespaces import BRANCHES, HEADS, LABELS, MAIN, PRIVATE, TAGS
from import_private import private_peer

FEATURE = HEADS+b'topic/preteam/one-ready'
ALIAS = HEADS+b'topic/prealias-ready'
SIDE = HEADS+b'topic/other'
TAG = TAGS+b'v2/stable'
BASE = TAGS+b'base'
ROWS = [FEATURE, ALIAS, SIDE, MAIN, TAG, BASE]
NARROW = HEADS+b'topic/pre*-ready:'+PRIVATE+b'ready/*'
DIRECTORY = HEADS+b'topic/*:'+PRIVATE+b'topics/*'
SUFFIX = HEADS+b'*-ready:'+PRIVATE+b'pending/*'
VERSION = TAGS+b'v*:'+PRIVATE+b'versions/*'
EXACT = FEATURE+b':'+PRIVATE+b'pin'
SPECS = {'narrow': [NARROW, EXACT, DIRECTORY, VERSION, BRANCHES, LABELS],
         'directory': [DIRECTORY, NARROW, BRANCHES, VERSION, LABELS],
         'suffix': [SUFFIX, DIRECTORY, BRANCHES, LABELS, VERSION],
         'exact': [EXACT, NARROW, DIRECTORY, VERSION, BRANCHES, LABELS],
         'only': [NARROW], 'missing': [NARROW, BRANCHES, VERSION]}
CAPTURES = {'narrow': [b'ready/team/one', b'ready/alias', b'topics/other', b'heads/main', b'versions/2/stable', b'tags/base'],
            'directory': [b'topics/preteam/one-ready', b'topics/prealias-ready', b'topics/other', b'heads/main',
                          b'versions/2/stable', b'tags/base'],
            'suffix': [b'pending/topic/preteam/one', b'pending/topic/prealias', b'topics/other', b'heads/main',
                       b'tags/v2/stable', b'tags/base']}
CAPTURES['exact'] = [b'pin', *CAPTURES['narrow'][1:]]
CAPTURES['only'] = CAPTURES['narrow'][:2]
INVALID = {'empty': [b''], 'dot': [b'.hidden'], 'slash': [b'/child'], 'trailing': [b'child/'],
           'lock': [b'a.lock'], 'nested': [b'a', b'a-alt', b'a/child']}


def extra(overflow=False):
    return [HEADS+b'topic/pre%d-ready'%i for i in range(128-len(ROWS)+overflow)]


def serve(mode, specs=SPECS, extra_rows=None):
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
                rows = {FEATURE: new, ALIAS: new, SIDE: old, MAIN: new, TAG: new, BASE: old}
                if kind == 'only':
                    rows = {FEATURE: new, ALIAS: new}
                if case == 'unknown':
                    rows = dict.fromkeys(rows, b'?')
                if extra_rows is not None:
                    rows.update(dict.fromkeys(extra_rows.get(case, []), new))
                else:
                    for capture in INVALID.get(case, []):
                        rows[HEADS+b'topic/pre'+capture+b'-ready'] = new
                if case in ('limit', 'overflow'):
                    rows = {FEATURE: new, ALIAS: new, SIDE: old, MAIN: new,
                            **dict.fromkeys(extra(case == 'overflow'), new), TAG: new, BASE: old}
                out.write(b':object-format '+os.environ['FORMAT'].encode()+b'\n@'+FEATURE+b' HEAD\n')
                for name, oid in rows.items():
                    out.write(oid+b' '+name+b'\n')
                out.write(b'\n')
            elif cmd.startswith(b'import '):
                names = set()
                while cmd:
                    assert cmd.startswith(b'import ')
                    names.add(cmd[7:])
                    cmd = read()
                if case in ('shadow', 'extra', 'missing', 'same', 'wrong', 'limit'):
                    key = case
                elif len(names) == 1:
                    key = str(ROWS.index(names.pop()))
                else:
                    key = 'heads' if names == set(ROWS[:4]) else 'full'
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


def invalid_sources(root, client, fmt, env, setup, invoke):
    copy = root/'copy'
    for case in (*INVALID, 'overflow'):
        for capture in INVALID.get(case, []):
            setup('check-ref-format', HEADS+b'topic/pre'+capture+b'-ready')
        result, calls = invoke(client, 'narrow-'+case, [])
        assert result.returncode == 128 and not calls and not copy.exists(), (case, calls, result.stderr[:160])
        if case == 'nested':
            assert b'conflicting private helper destinations' in result.stderr, result.stderr
        if case == 'overflow':
            assert b'large partial helper mapping' in result.stderr, result.stderr
    result, calls = invoke(client, 'missing-plain', [])
    assert result.returncode == 128 and not calls and not copy.exists(), result.stderr[:160]
    print(fmt, 'eight invalid plans refused before import', flush=True)


def check(root, client, fmt, driver=__file__, cases=CAPTURES, preflight=invalid_sources):
    git, env, setup, invoke, old, new = fixture(root, fmt)
    env['DRIVER'] = str(Path(driver).resolve())
    copy = root/'copy'
    ids = {FEATURE: new, ALIAS: new, SIDE: old, MAIN: new, TAG: new, BASE: old}
    setup('-C', 'source', 'update-ref', '-d', HEADS+b'topic', old)
    for name, oid in ids.items():
        setup('-C', 'source', 'update-ref', name, oid)
    for kind, captures in cases.items():
        names = ROWS[:len(captures)]
        destinations = dict(zip(names, (PRIVATE+c for c in captures), strict=True))

        def stream(wanted):
            specs = [b'--refspec='+name+b':'+destinations[name] for name in wanted]
            return setup('-C', 'source', 'fast-export', '--use-done-feature', *specs, *wanted)

        full = stream(names)
        (root/(kind+'-full')).write_bytes(full)
        (root/(kind+'-heads')).write_bytes(stream(names[:4]))
        for i, name in enumerate(names):
            (root/(kind+'-'+str(i))).write_bytes(stream([name]))

        def pair(case, wanted, *flags):
            states = []
            for tool in (git, client):
                result, calls = invoke(tool, kind+'-'+case, flags)
                assert result.returncode == 0, (tool.name, kind, case, flags, calls, result.stderr[:180])
                implicit = not any(s == '-b' or s.startswith('--revision=') for s in flags)
                assert calls == ([FEATURE]+wanted if tool == git and implicit else wanted), calls
                private = setup('-C', 'copy', 'for-each-ref', '--format=%(refname) %(objectname)', 'refs/private')
                assert private.splitlines() == sorted(destinations[n]+b' '+ids[n] for n in wanted), private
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

        pair('plain', names)
        pair('required', [FEATURE], '--single-branch')
        pair('unknown', [ALIAS], '--revision=topic/prealias-ready')
        if kind == 'only':
            continue
        pair('fallback', names, '--mirror')
        pair('unknown', names[:4], '--no-tags', '--ref-format=reftable')
        branch = MAIN if kind == 'empty' else SIDE
        pair('plain', [branch], '--single-branch', '-b', branch[len(HEADS):].decode(), '--bare')
        pair('plain', [TAG], '--single-branch', '-b', 'v2/stable', '--no-tags')
        if kind not in ('narrow', 'whole'):
            continue
        ids.update(dict.fromkeys(extra(), new))
        pattern = b'ready/%d' if kind == 'narrow' else b'branch-topic/pre%d-ready-tip'
        destinations.update({n: PRIVATE+pattern%i for i, n in enumerate(extra())})
        resets = [b'reset '+destinations[n]+b'\nfrom '+destinations[FEATURE]+b'\n\n' for n in extra()]
        (root/(kind+'-limit')).write_bytes(full[:-5]+b''.join(resets)+b'done\n')
        pair('limit', ROWS[:4]+extra()+ROWS[4:], '--ref-format=reftable')
        if client == git:
            continue
        dst = destinations[FEATURE]
        wrong_branch = PRIVATE+b'pin' if kind == 'narrow' else dst.removesuffix(b'-tip')
        wrong_tag = PRIVATE+b'tags/v2/stable' if kind == 'narrow' else destinations[TAG].removesuffix(b'/value')
        (root/(kind+'-shadow')).write_bytes(full.replace(dst, wrong_branch))
        (root/(kind+'-extra')).write_bytes(stream([FEATURE, ALIAS]))
        (root/(kind+'-missing')).write_bytes(stream(ROWS[1:]))
        (root/(kind+'-same')).write_bytes(stream([ALIAS]))
        (root/(kind+'-wrong')).write_bytes(full.replace(destinations[TAG], wrong_tag))
        preflight(root, client, fmt, env, setup, invoke)
        for case in ('shadow', 'extra', 'missing', 'same', 'wrong', 'cut', 'late'):
            flags = ['--single-branch'] if case in ('extra', 'same') else []
            result, calls = invoke(client, kind+'-'+case, flags)
            assert result.returncode == 128 and not copy.exists(), (case, result.stderr[:180])
            assert calls == ([FEATURE] if flags else ROWS), calls
            if case not in ('cut', 'late'):
                assert b'imported refs do not match' in result.stderr, (case, result.stderr[:180])
        print(fmt, 'seven failed batches without publication or replay', flush=True)
        private_peer(root, env, git, old)
        hook = root/'hooks/reference-transaction'
        hook.write_bytes(hook.read_bytes().replace(PRIVATE+b'heads/main', dst))
        for backend in ('files', 'reftable'):
            for single in (False, True):
                (root/'written').unlink(missing_ok=True)
                flags = ['--ref-format='+backend]+(['--single-branch'] if single else [])
                result, calls = invoke(client, kind+'-plain', flags, peer=True)
                assert result.returncode == 128 and (root/'written').exists(), result.stderr[:180]
                assert calls == ([FEATURE] if single else ROWS) and not (copy/'data').exists()
                assert setup('-C', 'copy', 'for-each-ref', '--format=%(objectname) %(refname)') == old+b' '+dst+b'\n'
                shutil.rmtree(copy)
                print(fmt, backend, single, 'private peer retained', flush=True)
                pair('plain', [FEATURE] if single else ROWS, *flags)


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(sys.argv[2])
    else:
        for algorithm in ('sha1', 'sha256'):
            with tempfile.TemporaryDirectory() as tmp:
                check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), algorithm)
