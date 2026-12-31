"""Compare large partial imports when only the requested source names are disjoint."""
from pathlib import Path
import shutil
import sys
import tempfile

from import_compact import BRANCH, DEFAULT, HEAD, HEADS, PRIVATE, TAGS, prepare, private_peer, serve

FIRST = HEADS+b'team/pre0-ready'
PIN = HEADS+b'pin'
TAG = TAGS+b'v1'
OTHER = TAGS+b'release/old'
DRAFT = HEADS+b'team/pre*-draft:'+PRIVATE+b'drafts/*/next'
EXACT = PIN+b':'+PRIVATE+b'pinned'
READY = HEADS+b'team/*-ready:'+PRIVATE+b'ready-*'
PREFIX = HEADS+b'team/pre*:'+PRIVATE+b'prefix/*'
ARCHIVE = HEADS+b'team/*-old:'+PRIVATE+b'archive/*'
LABELS = [TAGS+b'v*:'+PRIVATE+b'labels/v*', TAGS+b'release/*:'+PRIVATE+b'releases/*']
LATE = HEADS+b'team/pre128-ready'
OVERRIDE = LATE+b':'+PRIVATE+b'override'
SPECS = {
    'suffix': [BRANCH, DRAFT, EXACT, *LABELS],
    'reverse': [*reversed(LABELS), EXACT, DRAFT, BRANCH],
    'latent': [PREFIX, ARCHIVE, EXACT, *LABELS],
    'direct': [HEAD+b':'+DEFAULT, EXACT, DRAFT, READY, *LABELS],
    'unused': [HEADS+b'unlisted:'+PRIVATE+b'unused', BRANCH, EXACT, DRAFT, *LABELS],
    'late': [BRANCH, OVERRIDE, *LABELS],
    'early': [OVERRIDE, BRANCH, *LABELS],
    'tag': [BRANCH, DRAFT, EXACT, *LABELS, OTHER+b':'+PRIVATE+b'shadow'],
}
CONFLICTS = {
    'third': [BRANCH, READY, HEADS+b'team/*:'+PRIVATE+b'fallback/*', EXACT, *LABELS],
    'tags': [BRANCH, DRAFT, EXACT, OTHER+b':'+PRIVATE+b'shadow', TAGS+b'*:'+PRIVATE+b'all/*'],
}


def rows(kind, case):
    count = 125 if case == 'boundary' else 129
    if kind in ('early', 'late'):
        names = [HEADS+b'team/pre%d-ready'%i for i in range(129)]
        if case == 'boundary':
            names.remove(names[1])  # Keep the contested name last at both 128 and 129.
        return names
    names = [HEAD] if kind == 'direct' else []
    for i in range(count):
        if not i % 2:
            names.append(HEADS+b'team/pre%d-ready'%i)
        elif kind == 'latent':
            names.append(HEADS+b'team/group/%d-old'%i)
        else:
            names.append(HEADS+b'team/pre%d-draft'%i)
    if case == 'overlap':
        names[-1] = HEADS+b'team/pre128-old'
    if case == 'missingrule':
        names[-1] = HEADS+b'team/unknown'
    if case == 'nested':
        names[-1] = HEADS+b'team/pre0/child-ready'
    if case == 'invalid':
        names[-1] = HEADS+b'team/pre.lock-draft'
    return names+[PIN, TAG, OTHER]


def outputs(kind):
    # Literal expected destinations, independent of the helper's advertised refspecs.
    dest = {HEAD: DEFAULT, PIN: PRIVATE+b'pinned', TAG: PRIVATE+b'labels/v1', OTHER: PRIVATE+b'releases/old'}
    for i in range(129):
        if i % 2 and kind not in ('early', 'late'):
            if kind == 'latent':
                dest[HEADS+b'team/group/%d-old'%i] = PRIVATE+b'archive/group/%d'%i
            else:
                dest[HEADS+b'team/pre%d-draft'%i] = PRIVATE+b'drafts/%d/next'%i
        else:
            pattern = {'latent': b'prefix/%d-ready', 'direct': b'ready-pre%d'}.get(kind, b'branches/%d')
            dest[HEADS+b'team/pre%d-ready'%i] = PRIVATE+pattern%i
    if kind == 'early':
        dest[LATE] = PRIVATE+b'override'
    return dest


def check(root, client, fmt):
    git, env, setup, invoke, old, compare = prepare(root, client, fmt, __file__, rows)
    copy = root/'copy'
    for kind in SPECS:
        dest = outputs(kind)

        def wanted(case):
            return [n for n in rows(kind, case) if case != 'heads' or not n.startswith(TAGS)]

        def export(case):
            names = wanted(case)
            seeds = [FIRST] + ([TAG] if TAG in names else [])
            options = [b'--refspec='+n+b':'+dest[n] for n in seeds]
            data = setup('-C', 'source', 'fast-export', '--use-done-feature', *options, *seeds)
            resets = []
            for name in names:
                if name in seeds or (case == 'missing' and name == LATE):
                    continue
                target = PRIVATE+b'unused' if case == 'foreign' and name == LATE else dest[name]
                source = TAG if name == OTHER or (case == 'wrong' and name == LATE) else FIRST
                resets.append(b'reset '+target+b'\nfrom '+dest[source]+b'\n\n')
            (root/(kind+'-'+case)).write_bytes(data[:-5]+b''.join(resets)+b'done\n')

        def pair(case, *flags):
            compare(kind, case, dest, *flags)

        if kind in ('early', 'late'):
            export('boundary')
            pair('boundary', '--ref-format=reftable')
            if kind == 'late':
                export('full')
                pair('plain')
            continue
        export('heads')
        pair('heads', '--no-tags')
        export('full')
        pair('plain')
        pair('unknown', '--ref-format=reftable')
        if kind == 'suffix':
            export('boundary')
            pair('boundary', '--bare')
            pair('required')
        if kind == 'latent':
            pair('fallback', '--mirror')
        if client == git or kind != 'unused':
            continue
        for mode in ('early-plain', 'third-plain', 'latent-overlap', 'tags-plain', 'suffix-missingrule',
                     'suffix-invalid', 'suffix-nested'):
            result, calls = invoke(client, mode, [])
            assert result.returncode == 128 and not calls and not copy.exists(), (mode, result.stderr[:180])
            if mode.startswith(('early', 'third', 'latent', 'tags')):
                assert b'large partial helper mapping' in result.stderr, (mode, result.stderr[:180])
            if mode == 'suffix-nested':
                assert b'conflicting private helper destinations' in result.stderr
        for case in ('wrong', 'foreign', 'missing', 'cut', 'late'):
            export(case)
            result, calls = invoke(client, kind+'-'+case, [])
            assert result.returncode == 128 and calls == wanted(case) and not copy.exists(), (case, result.stderr[:180])
            if case not in ('cut', 'late'):
                assert b'imported refs do not match' in result.stderr
        print(fmt, 'seven invalid plans and five failed streams without publication or replay', flush=True)
        private_peer(root, env, git, old)
        hook = root/'hooks/reference-transaction'
        hook.write_bytes(hook.read_bytes().replace(PRIVATE+b'heads/main', dest[LATE]))
        for backend in ('files', 'reftable'):
            (root/'written').unlink(missing_ok=True)
            flags = ['--ref-format='+backend]
            result, calls = invoke(client, kind+'-plain', flags, peer=True)
            assert result.returncode == 128 and (root/'written').exists(), result.stderr[:180]
            assert calls == wanted('plain') and not (copy/'data').exists()
            assert setup('-C', 'copy', 'for-each-ref', '--format=%(objectname) %(refname)') == old+b' '+dest[LATE]+b'\n'
            shutil.rmtree(copy)
            print(fmt, backend, 'peer retained at result 129', flush=True)
            pair('plain', *flags)


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(sys.argv[2], {**SPECS, **CONFLICTS}, rows)
    else:
        for algorithm in ('sha1', 'sha256'):
            with tempfile.TemporaryDirectory() as tmp:
                check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), algorithm)
