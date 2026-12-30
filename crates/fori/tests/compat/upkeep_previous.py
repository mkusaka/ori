"""Compare destructive previous-checkout selections with independent checkout histories."""
import argparse
from pathlib import Path
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, Repo, build_trace, check, require_dynamic
from upkeep_faults import locks, private_stamp
from upkeep_log_targets import MAIN, rows


SIDE = b'refs/heads/side'
FIRST = '@{-1}'
CASES = {
    'previous': (FIRST, SIDE),
    'older': ('@{-2}', MAIN),
    'leading-zero': ('@{-01}', SIDE),
    'preview': (FIRST, SIDE),
    'detached': (FIRST, None),
    'before-detach': ('@{-2}', MAIN),
    'missing': ('@{-3}', None),
    'zero': ('@{-0}', None),
    'partial': ('@{-1}suffix', None),
    'removed': (FIRST, None),
    'dropped-head': (FIRST, None),
    'expired-head': (FIRST, None),
    'literal': (FIRST, b'side'),
    'tag': (FIRST, b'refs/tags/side'),
    'unlogged-tag': (FIRST, SIDE),
    'remote': (FIRST, b'refs/remotes/side/HEAD'),
}


def seed_repo(base, kind):
    repo = Repo(base, GIT, {}, kind.endswith('reftable'), algorithm=kind.split('-')[0])
    repo.git('switch -c side')
    repo.commit('three')
    repo.git('switch main')
    # Only checkout records count; the newest entry is not a switch.
    repo.commit('four')
    return repo


def setup(repo, case):
    if case in ('detached', 'before-detach'):
        repo.git('switch --detach HEAD~')
        repo.git('switch main')
    if case in ('removed', 'remote'):
        repo.git('branch -D side')
    if case == 'remote':
        repo.git('update-ref -m remote refs/remotes/side/HEAD HEAD')
    if case == 'dropped-head':
        repo.git('reflog drop HEAD')
    if case == 'expired-head':
        repo.git('reflog expire --expire=all HEAD')
    if case == 'literal':
        repo.git('update-ref --create-reflog -m literal side HEAD~')
    if case == 'tag':
        repo.git('tag --create-reflog side HEAD~')
    if case == 'unlogged-tag':
        repo.git('tag side HEAD~')


def observe(base, seed, table, tool, case, action):
    repo = Repo(base, tool, {}, table, seed=seed)
    setup(repo, case)
    operand, target = CASES[case]
    args = ['reflog', action]
    if action == 'expire':
        args.append('--expire=all')
    if case == 'preview':
        args.extend(['--dry-run', '--verbose'])
    before = rows(repo, table)
    refs = repo.git('show-ref')
    if target is not None:
        check(target in before, ('missing witness', case, target))
    unchanged = target is None or case == 'preview'
    if unchanged:
        original = {p: private_stamp(p) for p in repo.dot.rglob('*') if p.is_file()}
    p = repo.run([*args, operand], exe=tool)
    key = (tool.name, case, action)
    check(p.returncode == (255 if target is None else 0), (key, 'unexpected status', p.returncode))
    check(not locks(repo) and repo.git('show-ref') == refs, (key, 'lost ref or leaked lock'))
    if unchanged:
        check(original == {p: private_stamp(p) for p in repo.dot.rglob('*') if p.is_file()}, (key, 'mutated'))
    after = rows(repo, table)
    changed = {name for name in before.keys() | after.keys() if before.get(name) != after.get(name)}
    check(changed == (set() if unchanged else {target}), (key, 'wrong log', changed))
    repo.git('fsck --strict --full --no-dangling')
    return p.stdout, after


def linked(base, seed, table, tool):
    repo = Repo(base, tool, {}, table, seed=seed)
    path = base / 'linked'
    repo.git(['worktree', 'add', '-b', 'linked-start', str(path), 'HEAD'])
    repo.git('switch -c linked-end', cwd=path)
    before = rows(repo, table)
    local = repo.git('reflog show --format=%H:%gs HEAD', cwd=path)
    p = repo.run('reflog drop @{-1}', exe=tool, cwd=path)
    check(not p.returncode and not locks(repo), ('linked checkout', tool.name, p.returncode))
    check(repo.git('reflog show --format=%H:%gs HEAD', cwd=path) == local, 'changed private HEAD log')
    after = rows(repo, table)
    check(before.pop(b'refs/heads/linked-start') and before == after, 'used main checkout history')
    repo.git('fsck --full --strict --no-dangling')
    return after


def delete(base, seed, table, tool):
    repo = Repo(base, tool, {}, table, seed=seed)
    before = rows(repo, table)
    for operand in (FIRST, FIRST + '@{0}'):
        p = repo.run(['reflog', 'delete', operand], exe=tool)
        check(p.returncode == 255 and p.stderr and not p.stdout, (tool.name, operand, p.returncode))
        check(before == rows(repo, table) and not locks(repo), 'deleted from an implicit log')
    p = repo.run('reflog delete @{-1}@{0} main@{0}', exe=tool)
    check(p.returncode == 255 and p.stderr and not locks(repo), ('mixed delete status', p.returncode))
    after = rows(repo, table)
    check(before.pop(MAIN) != after.pop(MAIN) and before == after, 'wrong mixed delete target')
    repo.git('fsck --full --strict --no-dangling')


def tracking(base, seed, table, tool):
    repo = Repo(base, tool, {}, table, seed=seed)
    marks = ('@{u}', '@{UPSTREAM}', 'side@{u}', 'side@{P}', '@{Push}', '@{-1}@{u}', '@{-1}@{push}', '@{-1}@{u}x')
    original = {p: private_stamp(p) for p in repo.dot.rglob('*') if p.is_file()}
    for mark in marks:
        p = repo.run(['reflog', 'drop', mark, 'main'], exe=tool)
        check(p.returncode == 128 and p.stderr, (tool.name, mark, p.returncode))
        check(original == {p: private_stamp(p) for p in repo.dot.rglob('*') if p.is_file()},
              ('continued past a failed branch expansion', mark))
    if tool != GIT:
        repo.git('branch --set-upstream-to=side main')
        before = {p: private_stamp(p) for p in repo.dot.rglob('*') if p.is_file()}
        for args in ('drop main @{u}', 'expire --expire=all main HEAD@{upstream}', 'delete main@{0} @{-1}@{u}'):
            p = repo.run('reflog ' + args, exe=tool)
            check(p.returncode == 128 and b'reflog tracking selector' in p.stderr, ('unsupported mark', args))
            check(before == {p: private_stamp(p) for p in repo.dot.rglob('*') if p.is_file()}, 'partial publication')
    print('PASS tracking expansion guards', tool.name, len(marks), flush=True)


def blocked(base, seed, table, tool):
    repo = Repo(base, tool, {}, table, seed=seed)
    repo.git('config reftable.lockTimeout 1')
    repo.git('config core.filesRefLockTimeout 1')
    path = repo.dot / ('reftable/tables.list.lock' if table else 'refs/heads/side.lock')
    before = rows(repo, table)
    path.write_bytes(b'peer')
    original = {p: private_stamp(p) for p in repo.dot.rglob('*') if p.is_file()}
    cases = [('expire --expire=all @{-1}', 251 if table else 255)]
    if table:
        cases.extend([('drop @{-1}', 251), ('drop side', 251), ('drop absent @{-1}', 255)])
    elif tool != GIT:
        cases.append(('drop @{-1}', 128))
    for args, status in cases:
        p = repo.run('reflog ' + args, exe=tool)
        check(p.returncode == status and not p.stdout, ('locked selector', tool.name, args, p.returncode))
        check(original == {p: private_stamp(p) for p in repo.dot.rglob('*') if p.is_file()},
              ('changed locked repository', args))
    path.unlink()
    p = repo.run('reflog drop @{-1}', exe=tool)
    check(not p.returncode and not locks(repo), ('failed retry', tool.name, p.returncode))
    check(before.pop(SIDE) and rows(repo, table) == before, 'retry dropped the wrong log')
    repo.git('fsck --full --strict --no-dangling')
    print('PASS blocked previous checkout', tool.name, len(cases), 'checks and retry', flush=True)


def switch_race(base, seed, table):
    trace = build_trace(base)
    require_dynamic(FORI, trace, base)
    repo = Repo(base / 'race', FORI, trace, table, seed=seed)
    repo.git('branch gate HEAD')
    repo.git('branch peer HEAD')
    before = rows(repo, table)
    gate = 'reftable/tables.list.lock' if table else 'refs/heads/gate.lock'
    code, other = repo.overlap('reflog drop gate @{-1}', 'create ' + gate, 'switch peer',
                               pause_candidate=True, success=(False, True))
    check(not repo.errors and code == 128 and not other, ('switch race', code, other, repo.errors))
    check(repo.gated_stderr.splitlines() == [
        b"warning: reflog edit 2 of 2 for 'refs/heads/side' failed; inspect the logs before retrying",
        b'fatal: reflog target changed before update'], 'lost previous checkout warning or original error')
    check(repo.git('symbolic-ref HEAD') == b'refs/heads/peer', 'lost peer checkout')
    after = rows(repo, table)
    check(before.pop(b'refs/heads/gate') and before.pop(b'HEAD') != after.pop(b'HEAD'), 'missing first edit or switch')
    check(before == after and not locks(repo), 'deleted from old or new previous branch')
    repo.git('fsck --full --strict --no-dangling')
    print('PASS previous checkout changed between edits', flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True)
    parser.add_argument('--race', action='store_true')
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        seed = seed_repo(root / 'seed', args.kind)
        table = args.kind.endswith('reftable')
        for case in CASES:
            for action in ('expire', 'drop'):
                if case == 'preview' and action == 'drop':
                    continue
                base = root / case / action
                left = observe(base / 'control', seed, table, GIT, case, action)
                right = observe(base / 'candidate', seed, table, FORI, case, action)
                check(left == right, ('checkout log differs', case, action))
                print('PASS previous', args.kind, case, action, flush=True)
        check(linked(root / 'control', seed, table, GIT) == linked(root / 'candidate', seed, table, FORI),
              'linked log differs')
        print('PASS linked private checkout', flush=True)
        for index, exe in enumerate((GIT, FORI)):
            delete(root / f'delete-{index}', seed, table, exe)
            blocked(root / f'locked-{index}', seed, table, exe)
            tracking(root / f'tracking-{index}', seed, table, exe)
        print('PASS delete requires an explicit log', flush=True)
        if args.race and FORI != GIT:
            switch_race(root, seed, table)
