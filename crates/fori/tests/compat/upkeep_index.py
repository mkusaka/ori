"""Do not sweep blobs held only by another writer's unpublished index."""
import argparse
from pathlib import Path
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, Repo, build_trace, check, require_dynamic
from upkeep_faults import private_stamp
from upkeep_recent import COMMANDS
from upkeep_worktrees import inventory


DATA = b'pending worktree contents\n'


def writer(r, location):
    root = r.root
    index = r.dot / 'index'
    prefix = []
    if location == 'linked':
        root = r.base / 'linked'
        r.git('worktree add -q --detach ../linked')
        index = r.dot / 'worktrees/linked/index'
        prefix = ['-C', '../linked']
    elif location == 'custom':
        index = r.dot / 'custom.index'
        r.env['GIT_INDEX_FILE'] = str(index)
    elif location == 'split':
        r.git('update-index --split-index')
    else:
        check(location == 'main', location)
    (root / 'one').write_bytes(DATA)
    return prefix, index


def exercise(r, location, command, pause):
    prefix, index = writer(r, location)
    oid = r.git('hash-object --stdin', DATA)
    unrelated = r.git('hash-object -w --stdin', b'unrelated victim')
    lock = index.with_name(index.name + '.lock')
    if pause:
        before = None

        def captured():
            nonlocal before
            before = inventory(r.dot)
            check(lock in before and r.git('cat-file blob ' + oid.decode()) == DATA.rstrip(),
                  'writer did not store blob')
            check(bytes.fromhex(oid.decode()) in lock.read_bytes(), 'missing staged entry in draft')

        def refused(p):
            check(not p.stdout and b'index is locked' in p.stderr, (command, location, p.stderr))
            check(before == inventory(r.dot), ('changed during refusal', command, location))

        codes = r.overlap([*prefix, 'add', 'one'], 'rename /' + index.name, command,
                          held=[str(lock.relative_to(r.dot))], success=(True, False),
                          before_peer=captured, failed_peer=refused)
        check(codes == (0, 128) and not r.errors, (location, command, codes, r.errors))
    else:
        r.git([*prefix, 'add', 'one'])
    check(r.git([*prefix, 'rev-parse', ':one']) == oid, 'index did not publish')
    saved = private_stamp(index)
    for retry in (False, True):
        if retry:
            p = r.run(command, exe=r.exe)
            check(not p.returncode and not p.stderr, (command, location, p.stderr))
            check(r.run('cat-file -e ' + unrelated.decode()).returncode == 1, 'retry did not prune')
        for tool in (GIT, FORI):
            p = r.run(['cat-file', 'blob', oid.decode()], exe=tool)
            check(not p.returncode and p.stdout == DATA, (command, location, 'lost staged blob', retry))
        check(r.git([*prefix, 'show', ':one']) == DATA.rstrip(), 'broken index')
        r.git([*prefix, 'fsck', '--full', '--strict', '--no-dangling'])
        check(not lock.exists() and private_stamp(index) == saved, 'published index changed')


def run(base, kind, native):
    algo, backend = kind.split('-')
    table = backend == 'reftable'
    seed = Repo(base / 'seed', GIT, {}, table, algorithm=algo)
    for client, tool in enumerate((GIT, FORI)):
        for i, command in enumerate(COMMANDS):
            exercise(Repo(base / f'ordinary-{client}-{i}', tool, {}, table, seed=seed), 'main', command, False)
    print('PASS published index 4 pairs', flush=True)
    if not native:
        return
    trace = build_trace(base)
    require_dynamic(GIT, trace, base)
    for location in ('main', 'linked', 'custom', 'split'):
        for i, command in enumerate(COMMANDS):
            exercise(Repo(base / f'{location}-{i}', FORI, trace, table, seed=seed), location, command, True)
        print('PASS unpublished index', location, '4 refusals and retries', flush=True)

    for case in ('empty', 'directory', 'symlink'):
        r = Repo(base / case, FORI, {}, table, seed=seed)
        lock = r.dot / 'index.lock'
        if case == 'directory':
            lock.mkdir()
        elif case == 'symlink':
            lock.symlink_to('missing')
        else:
            lock.touch()
        unrelated = r.git('hash-object -w --stdin', b'unrelated victim')
        stamp = lock.lstat()
        before = inventory(r.dot)
        for command in COMMANDS:
            p = r.run(command, exe=FORI)
            check(p.returncode == 128 and inventory(r.dot) == before and lock.lstat() == stamp,
                  (case, command, p.returncode, p.stderr))
        p = r.run('prune -n', exe=FORI)
        check(not p.returncode and unrelated in p.stdout and inventory(r.dot) == before, 'dry run')
        p = r.run('prune --expire=never', exe=FORI)
        check(not p.returncode and inventory(r.dot) == before, 'no expiry')
        print('PASS index reservation', case, flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True)
    parser.add_argument('--native', action='store_true')
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        run(Path(tmp).resolve(), args.kind, args.native)
