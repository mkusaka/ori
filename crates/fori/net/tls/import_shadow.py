"""Check first-match helper plans after dropping rules with no winning source."""
from pathlib import Path
import shutil
import sys
import tempfile

from import_compact import BRANCH, DEFAULT, DEST, HEAD, HEADS, LABEL, PRIVATE, TAGS, prepare, private_peer, serve
from import_disjoint import FIRST, TAG

PIN = FIRST+b':'+PRIVATE+b'pin'
ALL = HEADS+b'*:'+PRIVATE+b'heads/*'
TAGS_ALL = TAGS+b'*:'+PRIVATE+b'tags/*'
LAST = TAGS+b'v129'
LOSER = TAGS+b'v1*:'+PRIVATE+b'ignored/*'
SPECS = {
    'competing': [BRANCH, DEST, LABEL],
    'literal': [PIN, ALL, TAGS_ALL],
    'direct': [HEAD+b':'+DEFAULT, PIN, ALL, TAGS_ALL],
    'multiple': [PIN, BRANCH, DEST, LABEL, LOSER, TAGS_ALL],
    'split': [TAGS+b'v1*:'+PRIVATE+b'ones/id-*', TAGS+b'v2*:'+PRIVATE+b'twos/id-*',
              TAGS+b'v*:'+PRIVATE+b'ignored/*', TAGS_ALL, PIN, BRANCH],
}


def rows(kind, case):
    if kind == 'competing':
        return [HEADS+b'team/pre%d-ready'%i for i in range(129)]+[TAGS+b'v2/stable', TAG]
    names = [HEAD, FIRST] if kind == 'direct' else [FIRST]
    if kind == 'split':
        names += [TAGS+b'v%d'%i for i in range(100, 228)]+[TAG]
    else:
        names += [TAGS+b'v%d'%i for i in range(1, 130)]
    if case == 'also':
        names.append(HEADS+b'other')
    if case == 'fallbackwins':
        names.append(TAGS+b'v3')
    return names


def destinations(kind):
    dest = {FIRST: PRIVATE+b'pin', HEAD: DEFAULT}
    if kind == 'competing':
        for i in range(129):
            dest[HEADS+b'team/pre%d-ready'%i] = PRIVATE+b'branches/%d'%i
        dest[TAG] = PRIVATE+b'labels/1'
        dest[TAGS+b'v2/stable'] = PRIVATE+b'labels/2/stable'
    elif kind == 'split':
        dest[TAG] = PRIVATE+b'ones/id-'
        for i in range(100, 228):
            dest[TAGS+b'v%d'%i] = PRIVATE+(b'ones/id-' if i < 200 else b'twos/id-')+b'%02d'%(i % 100)
    else:
        pattern = b'labels/%d' if kind == 'multiple' else b'tags/v%d'
        for i in range(1, 130):
            dest[TAGS+b'v%d'%i] = PRIVATE+pattern%i
    return dest


def check(root, client, fmt):
    git, env, setup, invoke, old, compare = prepare(root, client, fmt, __file__, rows)
    copy = root/'copy'
    for kind in SPECS:
        dest = destinations(kind)
        names = rows(kind, 'plain')
        data = setup('-C', 'source', 'fast-export', '--use-done-feature', b'--refspec='+FIRST+b':'+dest[FIRST],
                     b'--refspec='+TAG+b':'+dest[TAG], FIRST, TAG)
        resets = []
        for n in names:
            if n not in (FIRST, TAG):
                origin = TAG if n.startswith(TAGS) else FIRST
                resets.append(b'reset '+dest[n]+b'\nfrom '+dest[origin]+b'\n\n')
        full = data[:-5]+b''.join(resets)+b'done\n'
        (root/(kind+'-full')).write_bytes(full)
        compare(kind, 'plain', dest)
        compare(kind, 'unknown', dest, '--ref-format=reftable')
        if kind == 'split':
            compare(kind, 'required', dest, '--bare')
        if kind == 'direct':
            compare(kind, 'fallback', dest, '--mirror')
        if client == git or kind != 'multiple':
            continue
        for mode in ('literal-also', 'direct-also', 'multiple-also', 'split-fallbackwins'):
            result, calls = invoke(client, mode, [])
            assert result.returncode == 128 and not calls and not copy.exists(), (mode, result.stderr[:180])
            error = b'large partial' if mode.startswith(('multiple', 'split')) else b'large overlapping'
            assert error+b' helper mapping' in result.stderr, (mode, result.stderr[:180])
        # A losing wildcard cannot provide a substitute or an extra result, even with the right ID.
        losing = PRIVATE+b'ignored/29'
        (root/'multiple-foreign').write_bytes(full.replace(dest[LAST], losing))
        (root/'multiple-missing').write_bytes(data[:-5]+b''.join(resets[:-1])+b'done\n')
        (root/'multiple-wrong').write_bytes(full[:-5]+b'reset '+losing+b'\nfrom '+dest[TAG]+b'\n\ndone\n')
        # Cleanup must not hide attempts to publish a losing mapping.
        hooks = root/'hooks'
        hooks.mkdir()
        witness = hooks/'reference-transaction'
        witness.write_text('''#!/bin/sh
[ "$1" = preparing ] || exit 0
while read -r old new name; do
    case "$name" in
        refs/private/*|refs/remotes/*) echo "$name" >>"$HOME/prepared" ;;
    esac
done
''')
        witness.chmod(0o700)
        prepared = root/'prepared'
        for case in ('foreign', 'missing', 'wrong', 'cut', 'late'):
            result, calls = invoke(client, kind+'-'+case, [], peer=True)
            assert not prepared.exists(), case
            assert result.returncode == 128 and calls == names and not copy.exists(), (case, result.stderr[:180])
            if case not in ('cut', 'late'):
                assert b'imported refs do not match' in result.stderr, result.stderr[:180]
        result, calls = invoke(client, kind+'-plain', ['--ref-format=files'], peer=True)
        assert not result.returncode and calls == names, result.stderr[:180]
        # Files prepares once before and again under the packed-refs lock.
        actual = [n for n in prepared.read_bytes().splitlines() if n.startswith(PRIVATE)]
        assert sorted(actual) == sorted([dest[n] for n in names]*2)
        setup('-C', 'copy', 'fsck', '--strict')
        shutil.rmtree(copy)
        shutil.rmtree(hooks)
        print(fmt, 'four real overlaps and five failed imports before preparation, witnessed retry', flush=True)
        private_peer(root, env, git, old)
        hook = root/'hooks/reference-transaction'
        hook.write_bytes(hook.read_bytes().replace(PRIVATE+b'heads/main', dest[FIRST]))
        for backend in ('files', 'reftable'):
            (root/'written').unlink(missing_ok=True)
            flags = ['--ref-format='+backend]
            result, calls = invoke(client, kind+'-plain', flags, peer=True)
            assert result.returncode == 128 and (root/'written').exists(), result.stderr[:180]
            assert calls == names and not (copy/'data').exists()
            assert setup('-C', 'copy', 'for-each-ref', '--format=%(objectname) %(refname)') == old+b' '+dest[FIRST]+b'\n'
            shutil.rmtree(copy)
            print(fmt, backend, 'winning literal peer retained', flush=True)
            compare(kind, 'plain', dest, *flags)


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(sys.argv[2], SPECS, rows)
    else:
        for algorithm in ('sha1', 'sha256'):
            with tempfile.TemporaryDirectory() as tmp:
                check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), algorithm)
