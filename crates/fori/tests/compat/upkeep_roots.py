"""Compare complete object inventories around GC with non-branch roots."""
import argparse
import os
from pathlib import Path
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, Repo, check
from upkeep_linked import verify


CASES = (
    'worktree',
    'linked-conflict',
    'submodule',
    'alternates',
    'notes',
    'stash',
    'bisect',
    'rebase',
    'unborn',
    'detached',
)


def inventory(r, cwd):
    return set(r.git('cat-file --batch-all-objects --batch-check=%(objectname)', cwd=cwd).splitlines())


def state(r, cwd):
    symbolic = r.run('symbolic-ref -q HEAD', cwd=cwd)
    check(symbolic.returncode in (0, 1), (cwd, symbolic.stderr))
    head = symbolic.stdout if not symbolic.returncode else r.git('rev-parse --verify HEAD', cwd=cwd)
    return (head, r.git('for-each-ref --format=%(refname):%(objectname):%(symref)', cwd=cwd),
            r.git('ls-files --stage -z', cwd=cwd))


def collect(base, tool, case, kind):
    algorithm, refs = kind.split('-')
    r = Repo(base, tool, {}, refs == 'reftable', algorithm=algorithm)
    r.algorithm = algorithm
    r.env['GIT_DEFAULT_REF_FORMAT'] = refs
    git = r.git
    stores = [r.root]
    views = [r.root]
    recent = set()
    if case == 'linked-conflict':
        git('worktree add -q -b other ../other')
        for cwd, content in [(base / 'other', 'theirs'), (r.root, 'ours')]:
            (cwd / 'one').write_text(content + '\n')
            git('commit -qam ' + content, cwd=cwd)
        git('worktree add -q -b resolve ../resolve')
        views.extend([base / 'other', base / 'resolve'])
        p = r.run('-C ../resolve cherry-pick other')
        check(p.returncode == 1 and git('-C ../resolve ls-files -u'), 'expected linked conflict')
        conflict = git('-C ../resolve rev-parse AUTO_MERGE AUTO_MERGE:one').splitlines()
        check(len(conflict) == 2, 'missing conflict tree or blob')
        recent.update(conflict)
    elif case == 'worktree':
        git('worktree add -q --detach ../linked')
        git('-C ../linked commit --allow-empty -qm linked')
        (base / 'linked/staged').write_bytes(b'linked-index')
        git('-C ../linked add staged')
        views.append(base / 'linked')
    elif case == 'submodule':
        git('clone -q --no-local . ../child')
        git('-C ../child commit --allow-empty -qm gitlink')
        git('-c protocol.file.allow=always submodule add -q ../child sub')
        git('commit -qm add-sub')
        stores.append(r.root / 'sub')
        (r.root / 'sub/pending').write_bytes(b'child index\0only')
        git('-C sub add pending')
    elif case == 'alternates':
        git('clone -q --no-local . ../pool')
        git('-C ../pool commit --allow-empty -qm borrowed')
        (r.dot / 'objects/info/alternates').write_bytes(os.fsencode(base / 'pool/.git/objects') + b'\n')
        git('branch borrowed ' + git('-C ../pool rev-parse HEAD').decode())
        stores.append(base / 'pool')
    elif case == 'notes':
        git('notes add -m annotation')
    elif case == 'stash':
        (r.root / 'one').write_bytes(b'index')
        git('add one')
        (r.root / 'one').write_bytes(b'worktree')
        (r.root / 'new').write_bytes(b'untracked')
        git('stash push -qu')
    elif case == 'bisect':
        r.commit('three')
        r.commit('four')
        git('bisect start HEAD HEAD~3')
        check((r.dot / 'BISECT_START').exists(), 'bisect did not start')
    elif case == 'rebase':
        git('switch -qc topic')
        for branch in ('topic', 'main'):
            git('switch -q ' + branch)
            (r.root / 'one').write_text(branch + '\n')
            git('commit -qam ' + branch)
        check(r.run('rebase topic').returncode == 1 and git('ls-files -u'), 'expected rebase conflict')
        check(r.oid('AUTO_MERGE'), 'missing conflict tree')
        git('config gc.reflogExpire all')
        git('config gc.reflogExpireUnreachable all')
        logs = git('reflog show --all --format=%gD:%H:%gs')
        check(b'HEAD@{' in logs, 'expected a nonempty HEAD log')
    elif case == 'unborn':
        git('switch --orphan empty')
        (r.root / 'new').write_bytes(b'unborn-index')
        git('add new')
    elif case == 'detached':
        git('switch -q --detach HEAD')
        r.commit('only-detached')
    views.extend(stores[1:])
    initial = {cwd: state(r, cwd) for cwd in views}
    before = [inventory(r, cwd) for cwd in stores]
    dead = []
    for i, cwd in enumerate(stores):
        check(git('rev-parse --show-object-format', cwd=cwd) == algorithm.encode(), (case, cwd, algorithm))
        check(git('rev-parse --show-ref-format', cwd=cwd) == refs.encode(), (case, cwd, refs))
        verify(r, before[i], cwd)
        expired = git('hash-object -w --stdin', f'old unreachable {i}'.encode(), cwd=cwd)
        check(expired not in before[i] and expired in inventory(r, cwd), (case, 'missing expiry control'))
        dead.append(expired)
        # Age every store before the first collector can observe an alternate.
        directory = Path(os.fsdecode(git('rev-parse --absolute-git-dir', cwd=cwd)))
        for obj in (directory / 'objects').glob('??/*'):
            if (obj.parent.name + obj.name).encode() not in recent:
                os.utime(obj, (1000000000, 1000000000))
    for cwd in stores:
        p = r.run('gc --no-detach', exe=tool, cwd=cwd)
        check(not p.returncode, (case, p.returncode, p.stderr[:300]))
        # A second collector must not hide damage from the first one.
        for view, expected in initial.items():
            check(state(r, view) == expected, (case, view, 'refs, HEAD or index changed'))
        for store, required in zip(stores, before):
            verify(r, required, store)
    after = [inventory(r, cwd) for cwd in stores]
    for cwd, wanted, actual in zip(stores, before, after):
        check(wanted <= actual, (case, 'lost', wanted - actual))
        git('fsck --full --strict --no-dangling', cwd=cwd)
    if case == 'linked-conflict':
        check(git('-C ../resolve rev-parse AUTO_MERGE AUTO_MERGE:one').splitlines() == conflict,
              'linked conflict changed')
        packed = set()
        for ages in r.packs.glob('*.mtimes'):
            rows = git('show-index', data=ages.with_suffix('.idx').read_bytes())
            packed.update(row.split()[1] for row in rows.splitlines())
        check(packed == recent, ('unexpected cruft membership', packed ^ recent))
        git('-C ../resolve cherry-pick --abort')
        check(git('-C ../resolve show :one') == b'ours', 'abort did not restore linked index')
    elif case in ('rebase', 'bisect'):
        if case == 'rebase':
            check(git('reflog show --all --format=%gD:%H:%gs') == logs, 'expired logs during rebase')
            graph = r.dot / 'objects/info/commit-graph'
            check(bytes.fromhex(r.oid('main')) in graph.read_bytes(), 'missing graph during rebase')
            git('commit-graph verify')
        git('rebase --abort' if case == 'rebase' else 'bisect reset')
    elif case == 'stash':
        git('stash apply --index')
    elif case == 'worktree':
        check(git('-C ../linked show :staged') == b'linked-index', 'lost staged blob')
    elif case == 'submodule':
        check(git('rev-parse HEAD:sub') == git('-C sub rev-parse HEAD'), 'lost gitlink')
        check(git('-C sub show :pending') == b'child index\0only', 'lost child index')
    return before, after, dead


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', default='sha1-files', choices=['sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable'])
    parser.add_argument('--case', choices=CASES, action='append')
    args = parser.parse_args()
    for case in args.case or CASES:
        with TemporaryDirectory() as tmp:
            expected, actual, dead = collect(Path(tmp).resolve() / 'fori', FORI, case, args.kind)
            if case == 'rebase':
                # During sequencing fori only adds coverage, even for expired objects.
                check(actual == [expected[0] | set(dead)], 'unexpected sequencing inventory')
                print('PASS rebase required/fori', len(expected[0]), len(actual[0]), flush=True)
                continue
            wanted, reference, controls = collect(Path(tmp).resolve() / 'git', GIT, case, args.kind)
            check(wanted == expected and dead == controls, (case, 'unequal seeds'))
            for i, (got, required) in enumerate(zip(actual, reference)):
                check(not set(dead).intersection(required), (case, i, 'expiry control survived'))
                check(got == required, (case, i, 'unexpected retained set', got ^ required))
            print('PASS', case, 'required/git/fori', [(len(a), len(b), len(c)) for a, b, c in zip(wanted, reference, actual)], flush=True)


if __name__ == '__main__':
    main()
