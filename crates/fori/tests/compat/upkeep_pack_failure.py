"""Exercise ref packing failures before maintenance can acknowledge background work."""
import argparse
from pathlib import Path
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, Repo, check
from upkeep_faults import diagnostic, locks, private_stamp, receipts, verify


PACK = 'pack-refs'
GC = 'gc'
VETO = 'reference-transaction'
STAGE = 'packed-refs.new'
LOCK = 'packed-refs.lock'


def install(repo, obstacle):
    if obstacle == VETO:
        path = repo.dot / 'hooks' / VETO
        path.parent.mkdir(exist_ok=True)
        path.write_text('#!/bin/sh\necho "$1" >> phases\ncat >/dev/null\n[ "$1" != prepared ]\n')
        path.chmod(0o755)
    else:
        path = repo.dot / obstacle
        path.write_bytes(b'pending peer publication\n')
    return path


def exercise(base, algo, tool, obstacle, tasks, *, detach=False, auto=False, direct=False):
    repo = Repo(base, tool, {}, False, algorithm=algo)
    repo.git('config gc.reflogExpire now')
    repo.git('config gc.packRefs true')
    repo.git('config core.packedRefsTimeout 0')
    if auto:
        repo.git('update-ref --stdin', b''.join(f'create refs/heads/b{i} HEAD\n'.encode() for i in range(24)))
        due = repo.run('maintenance is-needed --auto --task=pack-refs', exe=tool)
        check(not due.returncode, 'automatic ref packing not due')
    names = repo.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    expected = receipts(repo, GIT, names)
    head = repo.dot / 'logs/HEAD'
    loose = repo.dot / 'refs/heads/main'
    witness = {path: private_stamp(path) for path in (head, repo.dot / 'logs/refs/heads/main', loose)}
    check(expected[2] and witness[head][-1], 'missing expiry witness')
    peer = install(repo, obstacle)
    stamp = private_stamp(peer)
    held = locks(repo)
    mode = '--detach' if detach else '--no-detach'
    command = ['maintenance', 'run', mode, *('--task=' + task for task in tasks)]
    if auto:
        command.append('--auto')
    if direct:
        command = ['gc', '--no-detach'] if tasks == (GC,) else ['pack-refs', '--all']
    p = repo.run(command, exe=tool)
    check(p.returncode == (128 if direct else 1) and not p.stdout and p.stderr,
          ('wrong failure status', tool.name, command, p.returncode, diagnostic(tool, p.stderr)))
    if not direct:
        check(f"task '{tasks[0]}' failed".encode() in p.stderr, ('wrong task', command, diagnostic(tool, p.stderr)))
    if obstacle == VETO:
        events = repo.root / 'phases'
        check(events.is_file(), 'missing reference transaction hook')
        phases = events.read_text().splitlines()
        attempts = len(tasks) if tool == GIT else 1
        check(phases == ['preparing', 'prepared', 'aborted'] * attempts, ('unexpected phases', phases))
    else:
        check(peer.name.encode() in p.stderr, ('unnamed obstruction', command, diagnostic(tool, p.stderr)))
    check(private_stamp(peer) == stamp, 'peer replaced or edited')
    check(held == locks(repo) and not (repo.dot / 'gc.pid').exists(), 'lost or leaked lock')
    check(not (repo.dot / 'packed-refs').exists(), 'failed transaction was published')
    for path, original in witness.items():
        check(private_stamp(path) == original, ('unexpected prune or expiry', path.name))
    verify(repo, names, expected)
    # A failed native foreground transaction must stop the rest of this invocation.
    if tool != GIT or GC not in tasks:
        check(not list(repo.packs.iterdir()), 'pack work ran after failure')
        check(not (repo.dot / 'objects/info/commit-graph').exists(), 'graph written after failure')
    check(private_stamp(peer) == stamp, 'lost peer before release')
    peer.unlink()
    # This is an explicit new request by the owner after releasing the obstruction.
    retry = ['maintenance', 'run', '--no-detach', *('--task=' + task for task in tasks)]
    p = repo.run(retry, exe=tool)
    check(not p.returncode and not locks(repo), ('retry failed', tool.name, p.returncode, diagnostic(tool, p.stderr)))
    check(not loose.exists() and (repo.dot / 'packed-refs').is_file(), 'packing not completed')
    after = receipts(repo, GIT, names)
    check(after[:2] == expected[:2] and after[3] == expected[3], 'changed refs or objects')
    check(after[2] == (b'' if GC in tasks else expected[2]), 'wrong retry expiry')
    verify(repo, names, after)
    repo.git('fsck --full --strict --no-dangling')
    return expected, after


def skipped(base, algo, tool):
    repo = Repo(base, tool, {}, False, algorithm=algo)
    stage = install(repo, STAGE)
    lock = repo.dot / 'objects/maintenance.lock'
    cmd = 'maintenance run --quiet --no-detach --task=pack-refs'

    def image():
        return {p: private_stamp(p) for p in repo.dot.rglob('*') if p.is_file()}

    before = image()
    idle = repo.run(cmd + ' --auto', exe=tool)
    check(not idle.returncode and not idle.stdout and not idle.stderr and image() == before,
          'idle maintenance consulted a blocked writer')
    lock.write_bytes(b'other maintenance')
    held = image()
    busy = repo.run(cmd, exe=tool)
    check(not busy.returncode and not busy.stdout and not busy.stderr and image() == held,
          'maintenance ran through a peer lock')
    lock.unlink()
    blocked = repo.run(cmd, exe=tool)
    check(blocked.returncode == 1 and stage.name.encode() in blocked.stderr and image() == before,
          'quiet task lost a real packing failure')


def ordered(base, algo, tool, tasks):
    # Make the packed value stale so dropping the loose tip would lose a commit.
    repo = Repo(base, tool, {}, False, algorithm=algo)
    repo.git('pack-refs --all')
    repo.commit('third')
    repo.git('config gc.packRefs false')
    repo.git('config gc.reflogExpire now')
    names = repo.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    expected = receipts(repo, GIT, names)
    packed = repo.dot / 'packed-refs'
    loose = repo.dot / 'refs/heads/main'
    check(repo.b.encode() in packed.read_bytes() and repo.oid().encode() not in packed.read_bytes(),
          'missing stale packed value')
    peer = install(repo, STAGE)
    held = {path: private_stamp(path) for path in (packed, loose, peer)}
    cmd = ['maintenance', 'run', '--no-detach', *('--task=' + task for task in tasks)]
    p = repo.run(cmd, exe=tool)
    check(p.returncode == 1 and not p.stdout and b"task 'pack-refs' failed" in p.stderr,
          ('late packing failure', tool.name, tasks, p.returncode, diagnostic(tool, p.stderr)))
    check(not locks(repo) and not (repo.dot / 'gc.pid').exists(), 'leaked lock')
    for path, stamp in held.items():
        check(private_stamp(path) == stamp, ('changed during failed packing', path.name))
    # An earlier expiry stays published. Native maintenance stops before any later one.
    expired = tasks[0] != PACK or tool == GIT
    logs = b'' if expired else expected[2]
    verify(repo, names, (*expected[:2], logs, expected[3]))
    for name in ('HEAD', 'refs/heads/main'):
        check(bool((repo.dot / 'logs' / name).read_bytes()) != expired, ('wrong expiry boundary', name))
    if tool != GIT:
        check(not list(repo.packs.iterdir()), 'late failure started collection')
    check(private_stamp(peer) == held[peer], 'changed stage before release')
    peer.unlink()
    retry = repo.run(cmd, exe=tool)
    check(not retry.returncode and not locks(repo), ('ordered retry', retry.returncode, diagnostic(tool, retry.stderr)))
    check(not loose.exists() and repo.oid().encode() in packed.read_bytes(), 'new tip not packed')
    verify(repo, names, (*expected[:2], b'', expected[3]))
    repo.git('fsck --full --strict --no-dangling')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-files', 'sha256-files'])
    parser.add_argument('--veto', action='store_true', help='also check transaction hook vetoes')
    args = parser.parse_args()
    algo = args.kind.split('-')[0]
    with TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        skipped(root / 'skip-control', algo, GIT)
        skipped(root / 'skip-candidate', algo, FORI)
        print('PASS idle and blocked packing', args.kind, flush=True)
        for index, tasks in enumerate(((GC, PACK), ('reflog-expire', PACK, GC), (PACK, 'reflog-expire', GC))):
            ordered(root / f'ordered-control-{index}', algo, GIT, tasks)
            ordered(root / f'ordered-candidate-{index}', algo, FORI, tasks)
            print('PASS ordered failure', args.kind, tasks, flush=True)
        for obstacle in (STAGE, LOCK, VETO) if args.veto else (STAGE, LOCK):
            cases = [((PACK,), {}), ((GC,), {}), ((PACK, GC), {}), ((GC, PACK), {}),
                     ((PACK,), {'direct': True})]
            if obstacle == STAGE:
                cases.append(((PACK,), {'auto': True}))
            for index, (tasks, options) in enumerate(cases):
                base = root / obstacle / str(index)
                left = exercise(base / 'control', algo, GIT, obstacle, tasks, **options)
                right = exercise(base / 'candidate', algo, FORI, obstacle, tasks, **options)
                check(left == right, ('retry receipts differ', obstacle, tasks))
                print('PASS packing failure', args.kind, obstacle, tasks, options, flush=True)
            if FORI != GIT:
                for index, (tasks, options) in enumerate([((GC,), {'direct': True}), ((GC,), {'detach': True}),
                                                           ((PACK, GC), {'detach': True})]):
                    exercise(root / obstacle / f'native-{index}', algo, FORI, obstacle, tasks, **options)
                    print('PASS native stop', args.kind, obstacle, tasks, options, flush=True)
