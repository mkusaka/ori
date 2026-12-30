"""Check automatic maintenance thresholds before hooks and irreversible work."""
import argparse
from pathlib import Path
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, Repo, check
from upkeep_worktrees import inventory


TASKS = ('loose-objects', 'incremental-repack', 'geometric-repack', 'commit-graph',
         'reflog-expire', 'worktree-prune', 'rerere-gc')
QUERY = ['maintenance', 'is-needed', '--auto']
RUN = ['maintenance', 'run', '--no-detach']
AUTO = [*RUN, '--auto']
BAD = ('=2147483648', '=-2147483649', '=2g', '=-2049m', '=0x80000000', '=bad', '=', '')


def command(settings, args, *tasks):
    return [arg for setting in settings for arg in ('-c', setting)] + args + ['--task=' + t for t in tasks]


def thresholds(r, tool):
    r.git('config gc.reflogExpire all')
    r.git('config gc.reflogExpireUnreachable all')
    logs = r.git('reflog show HEAD')
    check(len(logs.splitlines()) >= 2, 'missing expirable entries')
    pending = r.git('hash-object -w --stdin', b'pending\n').decode()
    hook = r.dot / 'hooks/pre-auto-gc'
    hook.parent.mkdir(exist_ok=True)
    hook.write_text('#!/bin/sh\ntest -f .git/objects/maintenance.lock || exit 2\necho locked >>calls\nexit 1\n')
    hook.chmod(0o755)
    calls = r.root / 'calls'
    (r.dot / 'info/exclude.lock').write_bytes(b'peer')
    before = inventory(r.dot)
    count = 0

    def unchanged(settings, args, tasks, status, veto=False):
        nonlocal count
        cmd = command(settings, args, *tasks)
        p = r.run(cmd, exe=tool)
        check(p.returncode == status and not p.stdout and bool(p.stderr) == (status == 128),
              (tool.name, cmd, 'expected', status, 'got', p.returncode, len(p.stderr)))
        check((calls.read_bytes() if calls.exists() else b'') == (b'locked\n' if veto else b''),
              ('scheduling hook', cmd))
        if veto:
            calls.unlink()
        check(inventory(r.dot) == before, ('changed repository', cmd))
        count += 1

    for task in TASKS:
        key = f'maintenance.{task}.auto'
        for bad in BAD:
            unchanged([key + bad], QUERY, [task], 128)
        for bad in BAD[:3]:
            unchanged([key + bad], AUTO, [task], 128)
        for value, status in (('-2g', 0), ('-2147483648', 0), ('0', 1), ('2147483647', 1), ('0x7fffffff', 1)):
            unchanged([key + '=' + value], QUERY, [task], status)
        unchanged([key + '=2g', key + '=0'], AUTO, [task], 0)
        unchanged([key + '=-2g'], AUTO, [task], 0, veto=True)
        unchanged([key + '=2g'], ['maintenance', 'is-needed'], [task], 0)
        unchanged([key + '=2g'], QUERY, ['pack-refs'], 1)
    # Query short-circuiting must not become eager validation of unrelated tasks.
    for other in ('commit-graph', 'geometric-repack', 'worktree-prune'):
        settings = ['maintenance.rerere-gc.auto=-1', f'maintenance.{other}.auto=2g']
        unchanged(settings, QUERY, ['rerere-gc', other], 0)
        unchanged(settings, QUERY, [other, 'rerere-gc'], 128)
    for bad in ('bad', '2g'):
        disabled = ['core.multiPackIndex=false', 'maintenance.incremental-repack.auto=' + bad]
        unchanged(disabled, QUERY, ['incremental-repack'], 1)
        unchanged(disabled, AUTO, ['incremental-repack'], 0)
        factor = ['maintenance.geometric-repack.splitFactor=' + bad]
        unchanged(factor, QUERY, ['geometric-repack'], 128)
        unchanged(factor, RUN, ['geometric-repack'], 128)
        unchanged(factor, AUTO, ['geometric-repack'], 128)
        unchanged([*factor, 'maintenance.geometric-repack.auto=-1'], QUERY, ['geometric-repack'], 0)
        unchanged([*factor, 'maintenance.geometric-repack.auto=0'], AUTO, ['geometric-repack'], 0)
        batch = ['maintenance.loose-objects.batchSize=' + bad]
        unchanged(batch, QUERY, ['loose-objects'], 1)
        unchanged(batch, AUTO, ['loose-objects'], 0)
    check(r.git('reflog show HEAD') == logs, 'lost HEAD history')
    r.git(f'update-ref refs/tags/pending {pending}')
    check(r.git('cat-file blob refs/tags/pending') == b'pending', 'lost pending object')
    r.git('fsck --full --strict')
    print('PASS signed thresholds', tool.name, count, 'unchanged, hooks and pending publication', flush=True)


def expiry(r, tool):
    # No veto: an incorrectly accepted negative value would actually expire the logs.
    r.git('config gc.reflogExpire all')
    r.git('config gc.reflogExpireUnreachable all')
    before = inventory(r.dot)
    for arg in ('-2147483649', '2g'):
        cmd = command(['maintenance.reflog-expire.auto=' + arg], AUTO, 'reflog-expire')
        p = r.run(cmd, exe=tool)
        check(p.returncode == 128 and p.stderr and inventory(r.dot) == before, ('expiry admission', arg))
    check(r.git('reflog show HEAD'), 'no HEAD history')
    p = r.run(command(['maintenance.reflog-expire.auto=-2g'], AUTO, 'reflog-expire'), exe=tool)
    check(not p.returncode and not r.git('reflog show HEAD'), 'forced expiry did not run')
    print('PASS expiry boundary', tool.name, flush=True)


def batches(base, seed, table, tool, native):
    task = 'loose-objects'
    loose = int(seed.git('count-objects -v').splitlines()[0].split()[1])
    check(loose > 2, 'missing batch candidates')
    for i, (value, expected) in enumerate((('0', loose), ('2147483647', loose), ('2', 2), ('-2g', 1),
                                            ('2g', None), ('-2147483649', None), ('bad', None))):
        for auto in (False, True):
            r = Repo(base / f'{i}-{auto}', tool, {}, table, seed=seed)
            before = inventory(r.dot)
            settings = ['maintenance.loose-objects.batchSize=' + value, 'maintenance.loose-objects.auto=1']
            cmd = command(settings, AUTO if auto else RUN, task)
            p = r.run(cmd, exe=tool)
            if expected is None:
                check(p.returncode == 128 and p.stderr, ('batch refusal', tool.name, value, auto, p.returncode))
                if native:
                    check(inventory(r.dot) == before, 'bad batch started a writer')
                continue
            check(not p.returncode and not p.stdout, ('valid batch', tool.name, value, auto))
            packed = int(r.git('count-objects -v').splitlines()[2].split()[1])
            check(packed == expected, ('packed count', tool.name, value, auto, packed))
            r.git('fsck --full --strict')
    print('PASS manual and due batches', tool.name, 14, flush=True)


def grouped(r):
    # Even a later invalid task must not let earlier writers publish a prefix.
    r.git('config gc.reflogExpire all')
    r.git('config gc.reflogExpireUnreachable all')
    hook = r.dot / 'hooks/pre-auto-gc'
    hook.parent.mkdir(exist_ok=True)
    hook.write_text('#!/bin/sh\necho invoked >>calls\n')
    hook.chmod(0o755)
    before = inventory(r.dot)
    for task in TASKS:
        settings = ['maintenance.reflog-expire.auto=-1', f'maintenance.{task}.auto=-2147483649']
        first = 'gc' if task == 'reflog-expire' else 'reflog-expire'
        p = r.run(command(settings, AUTO, first, task), exe=FORI)
        check(p.returncode == 128 and p.stderr and not (r.root / 'calls').exists(), ('group admission', task))
        check(inventory(r.dot) == before, ('published prefix', task))
    print('PASS native grouped preflight', len(TASKS), flush=True)


def shallow(r, tool, native):
    oid = r.git('commit-tree HEAD^{tree}', b'pending\n').decode()
    r.git(f'update-ref refs/heads/pending {oid}')
    obj = r.dot / 'objects' / oid[:2] / oid[2:]
    saved = obj.read_bytes()
    obj.unlink()
    (r.dot / 'shallow').write_text(r.oid() + '\n')

    def query(value, status):
        before = inventory(r.dot)
        cmd = command([f'maintenance.commit-graph.auto={value}'], QUERY, 'commit-graph')
        p = r.run(cmd, exe=tool)
        check(p.returncode == status and not p.stdout and bool(p.stderr) == (status == 128),
              ('shallow graph', tool.name, value, status, p.returncode))
        check(inventory(r.dot) == before, 'graph query changed repository')

    for value, status in ((0, 1), (1, 0), (2, 1), (100, 1), (-1, 0)):
        query(value, status)
    obj.write_bytes(saved)
    query(2, 0)
    if native:
        obj.write_bytes(b'invalid')
        query(1, 128)  # A corrupt direct tip is not absent.
        obj.write_bytes(saved)
        r.git('tag -a witness -m witness pending')
        obj.unlink()
        query(1, 128)  # A tag exists, but its target is missing.
        obj.write_bytes(saved)
        query(2, 0)
        parent = r.git('commit-tree HEAD^{tree}', b'parent\n').decode()
        child = r.git(f'commit-tree HEAD^{{tree}} -p {parent}', b'child\n').decode()
        r.git(f'update-ref refs/heads/other {child}')
        path = r.dot / 'objects' / parent[:2] / parent[2:]
        data = path.read_bytes()
        path.unlink()
        query(100, 128)  # The missing parent is outside the declared shallow boundary.
        path.write_bytes(data)
        query(4, 0)
    r.git('fsck --full --strict')
    print('PASS shallow direct tips', tool.name, 'native guards' if native else 'comparison', flush=True)


def run(base, kind, native):
    table = kind.endswith('reftable')
    seed = Repo(base / 'seed', GIT, {}, table, algorithm=kind.split('-')[0])
    for i, tool in enumerate((GIT, FORI)):
        for test in (thresholds, expiry):
            test(Repo(base / f'{test.__name__}-{i}', tool, {}, table, seed=seed), tool)
        batches(base / f'batch-{i}', seed, table, tool, native and i == 1)
        shallow(Repo(base / f'shallow-{i}', tool, {}, table, seed=seed), tool, native and i == 1)
    if native:
        grouped(Repo(base / 'group', FORI, {}, table, seed=seed))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-files', 'sha1-reftable', 'sha256-files', 'sha256-reftable'])
    parser.add_argument('--native', action='store_true', help='require native preflight and strict graph integrity guards')
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        run(Path(tmp).resolve(), args.kind, args.native)
