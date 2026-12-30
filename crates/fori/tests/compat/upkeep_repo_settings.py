"""Check repository setting errors before object retirement and reflog edits."""
import argparse
from pathlib import Path
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, Repo, check
from upkeep_gc_config import AUTO, GC, MAX
from upkeep_worktrees import inventory


BAD = 'commitGraph.generationVersion=2g'
PRUNE = ['prune', '--expire=now']
EXPIRE = ['reflog', 'expire', '--all']
RUN = ['maintenance', 'run', '--no-detach']
TASK = '--task=reflog-expire'


def fixture(base, tool, seed):
    r = Repo(base, tool, {}, (seed.dot / 'reftable').is_dir(), seed)
    r.env['GIT_CONFIG_COUNT'] = '0'
    return r


def admission(r, tool):
    before = inventory(r.dot)
    count = 0

    def unchanged(setting, command, status=128):
        nonlocal count
        result = r.run(['-c', setting, *command], exe=tool)
        check(result.returncode == status and not result.stdout, (setting, command, result.returncode, status))
        if status in (128, 255) or (command[:2] == RUN[:2] and status == 1):
            check(result.stderr, (setting, command, 'missing diagnostic'))
        check(inventory(r.dot) == before and not (r.root / 'calls').exists(), (setting, command, 'side effect'))
        count += 1

    for setting in ('feature.manyFiles=bad', 'feature.experimental=bad', 'core.commitGraph=bad',
                    'commitGraph.readChangedPaths=bad', 'gc.writeCommitGraph=bad', 'fetch.writeCommitGraph=bad',
                    'pack.useSparse=bad', 'pack.usePathWalk=bad', 'core.multiPackIndex=bad', 'index.sparse=bad',
                    'index.skipHash=bad', 'pack.readReverseIndex=bad', 'pack.useBitmapBoundaryTraversal=bad',
                    'core.useReplaceRefs=bad', BAD, 'commitGraph.changedPathsVersion=-2147483649',
                    'index.version=2147483648', 'core.maxTreeDepth=0x80000000', 'core.untrackedCache',
                    'fetch.negotiationAlgorithm', 'fetch.negotiationAlgorithm=unknown', 'core.deltaBaseCacheLimit=-0',
                    'core.packedGitWindowSize=18446744073709551616', 'core.packedGitLimit=17179869184g'):
        unchanged(setting, PRUNE)
        unchanged(setting, ['reflog', 'delete', 'HEAD@{0}'])
    for setting in (BAD, 'gc.writeCommitGraph=bad', 'core.multiPackIndex=bad', 'core.commitGraph=bad'):
        for command in (['prune-packed'], ['prune-packed', '-n'], [*PRUNE, '--dry-run'], [*GC, '--prune=now'],
                        [*GC, '--auto'], AUTO, [*RUN, '--auto', '--task=gc'], EXPIRE, [*EXPIRE, '--dry-run'],
                        ['reflog', 'expire', '--stale-fix'], ['reflog', 'drop', 'main'],
                        ['reflog', 'expire', '--expire-unreachable=never', 'HEAD'],
                        ['reflog', 'delete', '--dry-run', 'main@{99}']):
            unchanged(setting, command)
        for task in (TASK, '--task=gc'):
            unchanged(setting, [*RUN, task], 1)
    # No pack inspection, no matching log or a syntax error: keep the earlier result.
    for command, status in ((['-c', 'gc.auto=0', *GC, '--auto'], 0),
                            (['-c', 'gc.autoPackLimit=0', *AUTO], 1),
                            (['-c', 'gc.auto=0', *AUTO], 1), (['reflog', 'expire'], 0),
                            (['reflog', 'expire', 'absent'], 255), (['reflog', 'delete', 'absent@{0}'], 255),
                            (['prune', '--expire'], 129), (['prune-packed', '--invalid'], 129),
                            (['-c', 'maintenance.reflog-expire.auto=0', *RUN, '--auto', TASK], 0)):
        unchanged(BAD, command, status)
    pending = r.git('hash-object --stdin', b'pending\n').decode()
    r.git(['update-ref', 'refs/tags/pending', pending])
    check(r.git('cat-file blob refs/tags/pending') == b'pending', 'lost pending object')
    (r.dot / 'info/exclude.lock').unlink()
    r.git('fsck --full --strict')
    print('PASS', tool.name, count, 'unchanged inventories and pending publication')


def comparison(r, tool, case):
    args = ['-c', BAD]
    logs = (2, 2)
    if case in ('disabled', 'head', 'pattern'):
        if case == 'head':
            r.git('reflog drop main')
        if case == 'pattern':
            r.git('config gc.refs/heads/*.reflogExpireUnreachable never')
        args += [*EXPIRE, '--expire=all']
        if case == 'disabled':
            args.append('--expire-unreachable=never')
        logs = (0, 0)
    elif case == 'empty':
        r.git('reflog drop --all')
        args += EXPIRE
        logs = (0, 0)
    elif case == 'drop':
        args += ['reflog', 'drop', '--all']
        logs = (0, 0)
    elif case == 'valid':
        for key in ('commitGraph.generationVersion=0x7fffffff', 'commitGraph.changedPathsVersion=-2g',
                    'core.packedGitLimit=' + MAX, 'core.deltaBaseCacheLimit=1k', 'core.untrackedCache=keep',
                    'fetch.negotiationAlgorithm=SKIPPING', 'gc.writeCommitGraph', 'index.skipHash='):
            args += ['-c', key]
        args += ['reflog', 'delete', 'HEAD@{0}']
        logs = (1, 2)
    else:
        raise AssertionError(case)
    result = r.run(args, exe=tool)
    actual = tuple(len(r.git('reflog show ' + ref).splitlines()) for ref in ('HEAD', 'main'))
    check(not result.returncode and not result.stdout and actual == logs, (case, result.returncode, actual))


def repaired(r, tool):
    pending = r.git('hash-object --stdin', b'pending\n').decode()
    loose = [r.dot / 'objects' / oid[:2] / oid[2:] for oid in (pending, r.b)]
    check(all(path.is_file() for path in loose), 'missing retirement candidates')
    for command, expected in ((['prune-packed'], [True, False]), (PRUNE, [False, False])):
        result = r.run(['-c', BAD, '-c', 'commitGraph.generationVersion=2', *command], exe=tool)
        check(not result.returncode and not result.stdout and not result.stderr, (command, result.returncode))
        check([path.exists() for path in loose] == expected, (command, 'unexpected retirement'))
        check(r.git('cat-file -t HEAD') == b'commit', 'lost packed tip')
    r.git('fsck --full --strict')


def guarded(r):
    # Reject the whole plan before the first log or an earlier companion is published.
    r.git('config gc.reflogExpire all')
    before = inventory(r.dot)
    for command, status in ((EXPIRE, 128), ([*RUN, TASK], 1), ([*RUN, '--task=pack-refs', TASK], 1),
                            ([*RUN, TASK, '--task=pack-refs'], 1), ([*RUN, '--task=gc', TASK], 1),
                            (['-c', 'maintenance.reflog-expire.auto=-1', *RUN, '--auto', TASK], 1)):
        result = r.run(['-c', BAD, *command], exe=FORI)
        check(result.returncode == status and result.stderr and not result.stdout, (command, result.returncode))
        check(inventory(r.dot) == before and not (r.root / 'calls').exists(), ('partial publication', command))
    result = r.run([*RUN, '--auto', TASK, '--no-quiet'], exe=FORI)
    check(not result.returncode and not (r.root / 'calls').exists(), 'idle expiry')
    result = r.run(['-c', 'maintenance.reflog-expire.auto=-1', *RUN, '--auto', TASK], exe=FORI)
    check(not result.returncode and (r.root / 'calls').read_bytes() == b'ran\n', 'missed scheduling hook')
    check(not r.git('reflog show HEAD') and not r.git('reflog show main'), 'missed repaired expiry')
    print('PASS six guarded plans, idle and repaired automatic expiry')


def run(base, kind, native):
    algorithm, backend = kind.split('-')
    seed = Repo(base / 'seed', GIT, {}, backend == 'reftable', algorithm=algorithm)
    seed.git('config gc.packRefs false')
    seed.git('config gc.reflogExpire never')
    seed.git('config gc.reflogExpireUnreachable all')
    seed.git('hash-object -w --stdin', b'pending\n')
    seed.git('pack-objects .git/objects/pack/pack', seed.b.encode() + b'\n')
    hook = seed.dot / 'hooks/pre-auto-gc'
    hook.parent.mkdir(exist_ok=True)
    hook.write_text('#!/bin/sh\necho ran >>calls\n')
    hook.chmod(0o755)
    (seed.dot / 'info/exclude.lock').write_bytes(b'peer')
    for i, tool in enumerate((GIT, FORI)):
        admission(fixture(base / f'admit-{i}', tool, seed), tool)
        repaired(fixture(base / f'repaired-{i}', tool, seed), tool)
        for case in ('disabled', 'head', 'pattern', 'empty', 'drop', 'valid'):
            comparison(fixture(base / f'{case}-{i}', tool, seed), tool, case)
    print('PASS', kind, 'six lazy and valid settings pairs and two repaired retirements')
    if native:
        guarded(fixture(base / 'guarded', FORI, seed))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True)
    parser.add_argument('--native', action='store_true')
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        run(Path(tmp).resolve(), args.kind, args.native)
