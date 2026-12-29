"""Compare complete object inventories around GC with non-branch roots."""
import os
from pathlib import Path
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, Repo, check


CASES = (
    'worktree',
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


def collect(base, tool, case):
    r = Repo(base, tool, {}, False, algorithm='sha1')
    git = r.git
    stores = [r.root]
    if case == 'worktree':
        git('worktree add -q --detach ../linked')
        git('-C ../linked commit --allow-empty -qm linked')
        (base / 'linked/staged').write_bytes(b'linked-index')
        git('-C ../linked add staged')
    elif case == 'submodule':
        git('clone -q --no-local . ../child')
        git('-C ../child commit --allow-empty -qm gitlink')
        git('-c protocol.file.allow=always submodule add -q ../child sub')
        git('commit -qm add-sub')
        stores.append(r.root / 'sub')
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
    elif case == 'unborn':
        git('switch --orphan empty')
        (r.root / 'new').write_bytes(b'unborn-index')
        git('add new')
    elif case == 'detached':
        git('switch -q --detach HEAD')
        r.commit('only-detached')
    before = [inventory(r, cwd) for cwd in stores]
    dead = git('hash-object -w --stdin', b'old unreachable').decode()
    # Age the protected objects too: the normal grace period must not mask a missing root.
    for cwd in stores:
        directory = Path(os.fsdecode(git('rev-parse --absolute-git-dir', cwd=cwd)))
        for obj in (directory / 'objects').glob('??/*'):
            os.utime(obj, (1000000000, 1000000000))
        p = r.run('gc --no-detach', exe=tool, cwd=cwd)
        check(not p.returncode, (case, p.returncode, p.stderr[:300]))
    after = [inventory(r, cwd) for cwd in stores]
    for cwd, wanted, actual in zip(stores, before, after):
        check(wanted <= actual, (case, 'lost', wanted - actual))
        git('fsck --full --strict --no-dangling', cwd=cwd)
    if case in ('rebase', 'bisect'):
        git('rebase --abort' if case == 'rebase' else 'bisect reset')
    elif case == 'stash':
        git('stash apply --index')
    elif case == 'worktree':
        check(git('-C ../linked show :staged') == b'linked-index', 'lost staged blob')
    elif case == 'submodule':
        check(git('rev-parse HEAD:sub') == git('-C sub rev-parse HEAD'), 'lost gitlink')
    return before, after, dead.encode()


def main():
    with TemporaryDirectory() as tmp:
        for case in CASES:
            expected, actual, dead = collect(Path(tmp).resolve() / case / 'fori', FORI, case)
            if case == 'rebase':
                # During sequencing fori only adds coverage, even for expired objects.
                check(actual == [expected[0] | {dead}], 'unexpected sequencing inventory')
                print('PASS rebase required/fori', len(expected[0]), len(actual[0]), flush=True)
                continue
            wanted, reference, _ = collect(Path(tmp).resolve() / case / 'git', GIT, case)
            check(wanted == expected, (case, 'unequal seeds'))
            check(dead not in reference[0], (case, 'expiry control survived'))
            check(actual == reference, (case, 'unexpected retained set', actual[0] ^ reference[0]))
            print('PASS', case, 'required/git/fori', [(len(a), len(b), len(c)) for a, b, c in zip(wanted, reference, actual)], flush=True)


if __name__ == '__main__':
    main()
