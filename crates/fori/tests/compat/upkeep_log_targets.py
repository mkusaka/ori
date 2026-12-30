"""Resolve explicit reflog edits against live refs without guessing a different log."""
import argparse
import os
from pathlib import Path
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, Repo, build_trace, check, require_dynamic
from upkeep_expiry import log_rows, stack
from upkeep_faults import locks, private_stamp


MAIN = b'refs/heads/main'
ORPHAN = b'refs/heads/orphan'
CASES = {
    'empty': ('', None),
    'orphan': ('orphan', None),
    'exact-orphan': ('refs/heads/orphan', None),
    'unborn': ('HEAD', None),
    'unlogged-tag': ('no-log', None),
    'at': ('@', b'HEAD'),
    'symbolic': ('alias', MAIN),
    'chain': ('chain', MAIN),
    'own-log': ('own', b'refs/heads/own'),
    'unlogged-shadow': ('main', MAIN),
    'logged-shadow': ('choice', b'refs/tags/choice'),
    'literal': ('slot', b'slot'),
    'literal-unlogged': ('bare', b'refs/heads/bare'),
    'exact-branch': ('refs/heads/slot', b'refs/heads/slot'),
    'remote-default': ('origin', b'refs/remotes/origin/HEAD'),
}


def seed_repo(base, kind):
    repo = Repo(base, GIT, {}, kind.endswith('reftable'), algorithm=kind.split('-')[0])
    repo.git('branch slot HEAD')
    repo.git('update-ref --create-reflog -m literal slot HEAD~')
    repo.git('update-ref -m second slot HEAD')
    repo.git('branch bare HEAD')
    repo.git('-c core.logAllRefUpdates=false update-ref bare HEAD~')
    check(repo.run('reflog exists bare').returncode == 1, 'unexpected literal log')
    repo.git('branch choice HEAD')
    repo.git('tag --create-reflog choice')
    repo.git('tag no-log')
    repo.git('symbolic-ref -m local refs/heads/own refs/heads/main')
    for name, target in [('alias', 'main'), ('chain', 'alias')]:
        repo.git(f'-c core.logAllRefUpdates=false symbolic-ref refs/heads/{name} refs/heads/{target}')
        check(repo.run('reflog exists refs/heads/' + name).returncode == 1, 'unexpected symbolic log')
    repo.git('update-ref -m remote refs/remotes/origin/HEAD HEAD')
    repo.git(f'reflog write refs/heads/orphan {repo.a} {repo.b} pending')
    repo.git('tag main')
    repo.git('fsck --strict --full --no-dangling')
    return repo


def rows(repo, table):
    if table:
        return log_rows(stack(repo))
    directory = repo.dot / 'logs'
    return {os.fsencode(path.relative_to(directory)): private_stamp(path)[-1]
            for path in directory.rglob('*') if path.is_file()}


def observe(base, seed, table, tool, case, action):
    name, target = CASES[case]
    repo = Repo(base, tool, {}, table, seed=seed)
    if case == 'unborn':
        repo.git('symbolic-ref HEAD refs/heads/unborn')
    before = rows(repo, table)
    check(ORPHAN in before and b'HEAD' in before and MAIN in before, 'missing log witnesses')
    refs = repo.git('show-ref')
    args = ['reflog', action]
    if action == 'expire':
        args.append('--expire=all')
    if action == 'delete':
        name += '@{0}'
    if target is None:
        original = {p: private_stamp(p) for p in repo.dot.rglob('*') if p.is_file()}
    p = repo.run([*args, name], exe=tool)
    key = (tool.name, case, action)
    check(p.returncode == (255 if target is None else 0) and not p.stdout, (key, 'status', p.returncode))
    check(not locks(repo), (key, 'left locks'))
    if target is None:
        check(p.stderr and original == {p: private_stamp(p) for p in repo.dot.rglob('*') if p.is_file()},
              (key, 'mutated repository on refusal'))
    after = rows(repo, table)
    changed = {k for k in before.keys() | after.keys() if before.get(k) != after.get(k)}
    check(changed == ({target} if target else set()), (key, 'wrong log', changed))
    check(repo.git('show-ref') == refs, (key, 'changed refs'))
    repo.git('fsck --full --strict --no-dangling')
    return after


def reserved(base, seed):
    repo = Repo(base, FORI, {}, False, seed=seed)
    logs = repo.dot / 'logs'
    for name in ('config', 'index'):
        repo.git('branch ' + name + ' HEAD')
        (logs / name).write_bytes((logs / 'refs/heads/main').read_bytes())
        before = {p: private_stamp(p) for p in repo.dot.rglob('*') if p.is_file()}
        for args in (['drop', 'HEAD', name], ['delete', 'HEAD@{0}', name + '@{0}'],
                     ['expire', '--expire=all', 'HEAD', name]):
            p = repo.run(['reflog', *args], exe=FORI)
            check(p.returncode == 128 and b'ambiguous literal reflog' in p.stderr, ('reserved name', args, p.returncode))
            check(before == {p: private_stamp(p) for p in repo.dot.rglob('*') if p.is_file()}, 'edited a shadowed log')
        print('PASS reserved metadata shadow', name, flush=True)


def slot_guards(base, seed):
    repo = Repo(base, FORI, {}, False, seed=seed)
    repo.git('config core.filesRefLockTimeout 0')
    for path in ('slot.lock', 'logs/slot.lock'):
        peer = repo.dot / path
        peer.write_bytes(b'foreign')
        before = {p: private_stamp(p) for p in repo.dot.rglob('*') if p.is_file()}
        for args, status in [(['drop', 'slot'], 128), (['delete', '--updateref', 'slot@{0}'], 255),
                             (['expire', '--expire=all', 'slot'], 255)]:
            p = repo.run(['reflog', *args], exe=FORI)
            check(p.returncode == status and path.encode() in p.stderr, (path, args, p.returncode))
            check(before == {p: private_stamp(p) for p in repo.dot.rglob('*') if p.is_file()}, 'changed locked log')
        peer.unlink()
        print('PASS foreign slot lock', path, flush=True)
    log = repo.dot / 'logs/slot'
    target = repo.dot / 'logs/refs/heads/slot'
    log.unlink()
    log.symlink_to(target)
    before = {p: private_stamp(p) for p in repo.dot.rglob('*') if p.is_file() and not p.is_symlink()}
    for command in ('drop HEAD slot', 'delete HEAD@{0} slot@{0}', 'expire --expire=all HEAD slot'):
        p = repo.run('reflog ' + command, exe=FORI)
        check(p.returncode == 128 and log.is_symlink() and log.readlink() == target, 'followed symbolic log')
        check(before == {p: private_stamp(p) for p in repo.dot.rglob('*') if p.is_file() and not p.is_symlink()},
              'published before checking symbolic log')
    print('PASS symbolic slot log refused before first write', flush=True)


def update_slot(base, seed, table, tool):
    repo = Repo(base, tool, {}, table, seed=seed)
    before = rows(repo, table)
    p = repo.run('reflog delete --rewrite --updateref slot@{0}', exe=tool)
    check(not p.returncode and not locks(repo), ('slot update', tool.name, p.returncode))
    check(repo.oid('slot') == repo.a and repo.oid('refs/heads/slot') == repo.b, 'updated shadow branch')
    after = rows(repo, table)
    check(before.pop(b'slot') != after[b'slot'] and all(after[k] == v for k, v in before.items()), 'wrong update')
    repo.git('fsck --strict --full --no-dangling')
    return after


def retarget(base, seed, table):
    trace = build_trace(base)
    require_dynamic(FORI, trace, base)
    repo = Repo(base / 'race', FORI, trace, table, seed=seed)
    before = rows(repo, table)
    gate = 'reftable/tables.list.lock' if table else 'HEAD.lock'
    peer = '-c core.logAllRefUpdates=false symbolic-ref refs/heads/alias refs/heads/choice'
    code, other = repo.overlap('reflog delete HEAD@{0} alias@{0}', 'create ' + gate, peer,
                               pause_candidate=True, success=(False, True))
    check(not repo.errors and code == 128 and not other, ('unexpected race outcome', code, other, repo.errors))
    check(repo.gated_stderr.splitlines() == [
        b"warning: reflog edit 2 of 2 for 'refs/heads/main' failed; inspect the logs before retrying",
        b'fatal: reflog target changed before update'], 'lost retarget warning or original error')
    check(repo.git('symbolic-ref refs/heads/alias') == b'refs/heads/choice', 'lost peer alias')
    after = rows(repo, table)
    check(before.pop(b'HEAD') != after.pop(b'HEAD') and before == after, 'deleted a stale or retargeted row')
    check(not locks(repo), 'left lock after retarget')
    repo.git('fsck --strict --full --no-dangling')
    print('PASS stopped after symbolic retarget', flush=True)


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
            for action in ('expire', 'delete', 'drop'):
                base = root / case / action
                left = observe(base / 'reference', seed, table, GIT, case, action)
                right = observe(base / 'candidate', seed, table, FORI, case, action)
                check(left == right, ('log rows differ', case, action))
                print('PASS explicit log', args.kind, case, action, flush=True)
        check(update_slot(root / 'update-reference', seed, table, GIT) ==
              update_slot(root / 'update-candidate', seed, table, FORI), 'updated literal log differs')
        print('PASS updated literal slot without changing branch', flush=True)
        if FORI != GIT and not table:
            reserved(root / 'reserved', seed)
            slot_guards(root / 'guards', seed)
        if args.race and FORI != GIT:
            retarget(root, seed, table)
