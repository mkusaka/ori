"""Audit native retirement probes separately from ordinary mixed-io retries."""
import argparse
import json
from collections import defaultdict
from pathlib import Path
import re
from zipfile import BadZipFile

from io_delta import logs, planned_sites, read_log


KINDS = ('sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable')
RESOLUTION = {'merge-pending': ('bare', 'merge'), 'cherry-pick': ('pick', 'revert', 'range')}
GITFILES = ('module-rm-embedded', 'module-rm-populated')
WRITERS = ('commit-staged', 'push-quiet', 'import-checkpoint', *RESOLUTION, *GITFILES, 'refs-migrate', 'merge-driver')
RECEIPT = 'verified retirement '
CLEAN = 'verified resolution tip, hook order, marker visibility and log '
MARKS = 'verified two marks generations and relative alias '
CLEANUP = 'verified merge cleanup without replay '
PENDING = 'verified pending merge markers, tree, index and worktree'


def check(writer, kind, rows):
    """Require the ordered cases, not just the same number of successful trials."""
    tables = kind.endswith('-reftable')
    pending = iter(rows)

    def expect(label):
        if next(pending, None) != label:
            raise ValueError(f'missing or out of order: {label}')

    def site(case, op, path, *, peer=False, previous=0, phase=None):
        # Ordinals depend on the tested executable. Both errors must hit the same occurrence.
        prefix = f'{case} ' + (f"('{phase}', " if phase else '') + f"('{op}', "
        suffix = f", '{path}', 28)" + (')' if phase else '')
        line = next(pending, '')
        match = re.fullmatch(re.escape(prefix) + r'([1-9][0-9]*)' + re.escape(suffix), line)
        if not match or int(match[1]) <= previous:
            raise ValueError(f'missing or shifted {case} {op} {path}')
        nth = int(match[1])
        if peer:
            expect(f"{case} {('peer', (op, nth, path, 28))}")
        fault = (op, nth, path, 5)
        expect(f'{case} {(phase, fault) if phase else fault}')
        if peer:
            expect(f"{case} {('peer', (op, nth, path, 5))}")
        return nth

    if writer == 'commit-staged':
        for case in ('AUTO_MERGE', 'CHERRY_PICK_HEAD', 'REVERT_HEAD'):
            expect(f'{case} clean hook input')
        for state in ('attached', 'detached', 'unborn', 'merge'):
            for phase in ('message', 'preparing', 'prepared'):
                if phase != 'prepared' or not tables:
                    expect(f"markers {('redirect', state, phase)}")
        for phase in ('pre-commit', 'prepared', 'committed'):
            changes = ['new', 'edit', 'replace', 'journal', 'lock', 'merge']
            if not tables or phase != 'prepared':
                changes.extend(('pick', 'revert', 'auto', 'start', 'tree'))
            if phase == 'prepared':
                changes.append('cleanup')
            if phase != 'pre-commit':
                changes.append('last')
            for change in changes:
                expect(f'markers {(phase, change)}')
        for op, suffix in (('close', '.lock'), ('unlink', ''), ('unlink', '.lock')):
            for marker in ('MERGE_MSG', 'MERGE_MODE'):
                site('markers', op, '.git/' + marker + suffix)
        for case in ('preview-all', 'preview-include', 'preview-only', 'partial'):
            if case != 'partial':
                for op in ('close', 'unlink'):
                    site(case, op, '.git/index.lock')
            if case in ('preview-only', 'partial'):
                for op in ('close', 'unlink'):
                    site(case, op, '.git/next-index-#.lock')
        for event in (('editor', 'replace'), ('prepared', 'edit'), ('committed', 'replace'), ('committed', 'edit')):
            expect(f'partial {event}')
    elif writer == 'push-quiet':
        earlier = {}
        for phase in ('before', 'after'):
            for op in ('close', 'unlink'):
                earlier[op] = site('reservations', op, '.git/index.lock', phase=phase, previous=earlier.get(op, 0))
    elif writer == 'import-checkpoint':
        expect(MARKS + 'marks')
        for change in ('replace', 'edit', 'remove', 'symlink', 'locked'):
            expect('marks ' + change)
        for op in ('write', 'close', 'rename'):
            path = '../marks' if op == 'rename' else '../marks.lock'
            first = site('marks', op, path)
            site('marks', op, path, previous=first)
        if tables and not re.fullmatch(r"marks \('persistent', \('write', [1-9][0-9]*, '\.git/reftable/tmp', 28\)\)",
                                       next(pending, '')):
            raise ValueError('missing persistent compaction fault')
    elif writer in RESOLUTION:
        if writer == 'merge-pending':
            expect(PENDING)
            for n in (1, 2):
                expect(f"markers {('published', n)}")
            for last, name in enumerate(('MERGE_HEAD', 'MERGE_MODE', 'MERGE_MSG')):
                expect(f"markers {(name, 'last-create')}")
                for index in range(last + 1):
                    for change in ('create', 'draft', 'replace', 'edit', 'remove'):
                        if name == 'MERGE_HEAD' and change not in ('create', 'draft'):
                            continue
                        if name == 'MERGE_MSG' and index == 0 and change == 'draft':
                            continue
                        expect(f'markers {(name, index, change)}')
        for case in RESOLUTION[writer]:
            expect(CLEAN + case)
            for stage in ('prepared', 'committed', 'operation', 'auto-prepared', 'auto-committed'):
                expect(f'{case} {stage}')
            if writer == 'merge-pending':
                for stage in ('pre-commit', 'prepare-commit-msg', 'editor', 'commit-msg'):
                    expect(f'{case} {stage}')
            if case != 'range':
                site(case, 'close', '.git/MERGE_MSG.lock')
    elif writer in GITFILES:
        site(writer, 'unlink', 'sub/.git', peer=True)
    elif writer == 'refs-migrate':
        for case in ('remotes', 'branches'):
            for change in ('edit', 'remove', 'replace', 'unrelated', 'held', 'saved', 'collision', 'redirect'):
                expect(f'{case} {change}')
            site(case, 'close', '.git/config.lock')
            site(case, 'rename', '.migrated-#')
            first = site(case, 'unlink', f'.git/{case}/.migrated-#')
            site(case, 'unlink', '.git/config.lock', previous=first)
    elif writer == 'merge-driver':
        for case, a, b in ((True, '1', '0'), (False, '0', '1')):
            line = next(pending, '')
            match = re.fullmatch(r"(True|False) \(\('rename', ([1-9][0-9]*), '([01])'\), "
                                 r"\('rename', ([1-9][0-9]*), '([01])'\), 'link', 28\)", line)
            if (not match or (match[1], match[3], match[5]) != (str(case), a, b)
                    or int(match[2]) >= int(match[4])):
                raise ValueError('wrong merge input retirement order')
            first = ('rename', int(match[2]), a)
            second = ('rename', int(match[4]), b)
            for op, error in (('link', 5), ('unlink', 28), ('unlink', 5)):
                expect(f'{case} {(first, second, op, error)}')
        for suffix in ('/0', ''):
            for error in (28, 5):
                expect(CLEANUP + repr(('unlink', 1, '.git/.fori-stage-#' + suffix, error)))
    else:
        raise ValueError(f'unknown retirement writer: {writer}')
    if next(pending, None) is not None:
        raise ValueError('extra retirement receipt')


def migration_trace(kind):
    stage = '.git/ref_migration.#/'
    if kind.endswith('-files'):
        drafts = ['HEAD', 'refs/heads', 'reftable/0x000000000001-0x000000000005-#.ref', 'reftable/tables.list']
        install, retire = ['reftable'], ['HEAD', 'logs', 'refs']
    else:
        drafts = ['HEAD', 'logs/HEAD', 'logs/refs/heads/keep-tip', 'logs/refs/heads/main', 'packed-refs']
        install, retire = ['HEAD', 'logs', 'packed-refs', 'refs'], ['reftable']
    paths = ['.git/config.lock', *(stage + name for name in drafts)]
    for i, path in enumerate(paths, 1):
        yield ['write', i, path]
        yield ['close', i, path]
    targets = [stage + 'refs'] * 2 + ['.git/' + name for name in [*install, 'config']]
    for i, path in enumerate(targets, 1):
        yield ['rename', i, path]
    # The second reservation closes after the format switch and before retiring the old store.
    yield ['close', len(paths) + 1, '.git/config.lock']
    for i, name in enumerate(retire, len(targets) + 1):
        yield ['rename', i, stage + name]


def migration_evidence(kind):
    for peer in 'config replace draft member foreign adopt cleanup'.split():
        yield 'verified migration peer ' + peer
    events = list(migration_trace(kind))
    yield 'site targets refs-migrate ' + json.dumps(events, separators=(',', ':'))
    files = kind.endswith('-files')
    counts = {'write': 5, 'close': 6, 'rename': 7} if files else {'write': 6, 'close': 7, 'rename': 8}
    for writer, mode, site in planned_sites('refs-migrate', events, str(counts)):
        yield f'verified site {writer} {mode} {site}'
    yield f"refs-migrate retry counts {{'unmatched': {8 if files else 4}}}"


def review(lines, kind, *, platform=None, require_migration=False, require_targets=False):
    receipts = defaultdict(list)
    migration = migration_evidence(kind)
    seen = migration_error = False

    def collect():
        nonlocal seen, migration_error
        for line in lines:
            if require_migration and line.startswith(('verified migration peer ', 'FAIL migration peer ',
                                                      'site targets refs-migrate ',
                                                      'verified site refs-migrate ', 'refs-migrate retry counts ')):
                seen = True
                if line != next(migration, None):
                    migration_error = True
            if line.startswith(RECEIPT):
                writer, label = line[len(RECEIPT):].split(' ', 1)
                if label.startswith('verified '):
                    raise ValueError('trial cannot replace a standalone verification')
                receipts[writer].append(label)
            elif line.startswith(CLEAN):
                case = line[len(CLEAN):]
                writer, = [w for w, cases in RESOLUTION.items() if case in cases]
                receipts[writer].append(line)
            elif line == PENDING:
                receipts['merge-pending'].append(line)
            elif line.startswith(CLEANUP):
                receipts['merge-driver'].append(line)
            elif line.startswith(MARKS):
                receipts['import-checkpoint'].append(line)
            yield line

    baselines, _, failures = read_log(collect(), kind, platform=platform, require_targets=require_targets)
    if seen and 'refs-migrate' not in baselines:
        raise ValueError('migration evidence without baseline')
    failed = set()
    for row in failures:
        if row.startswith('merge-driver retirement '):
            failed.add('merge-driver')
        elif row.startswith('retirement '):
            failed.add(row.removeprefix('retirement ').removeprefix('baseline ').partition(' ')[0])
    selected = baselines.intersection(WRITERS)
    if (receipts.keys() | failed) - selected:
        raise ValueError('unexpected retirement writer or missing baseline')
    results = {}
    for writer in sorted(selected):
        count = sum(not row.startswith((CLEAN, MARKS, PENDING)) for row in receipts[writer])
        if writer == 'refs-migrate' and require_migration and (migration_error or next(migration, None)):
            results[writer] = f'{count} receipts; incomplete migration reservation or peer checks'
            continue
        if writer in failed:
            results[writer] = f'{count} receipts; failed retirement trial or baseline'
            continue
        try:
            check(writer, kind, receipts[writer])
        except ValueError as exc:
            results[writer] = f'{count} receipts; {exc}'
        else:
            results[writer] = count
    return results


def audit(directory, platform, *, require_migration=False):
    seen = set()
    verified = 0
    valid = True
    for name, system, kind, lines in logs(directory):
        if system != platform:
            continue
        try:
            results = review(lines, kind, platform=platform, require_migration=require_migration)
        except ValueError as exc:
            print(name, kind, 'invalid:', exc)
            valid = False
            continue
        for writer, count in results.items():
            key = kind, writer
            if key in seen:
                raise ValueError(f'duplicate retirement selection: {key}')
            seen.add(key)
            print(name, kind, writer, count)
            if isinstance(count, int):
                verified += 1
                if require_migration and writer == 'refs-migrate':
                    print(kind, 'migration reservation close ENOSPC and EIO, seven peer checks verified')
    for kind in KINDS:
        missing = [w for w in WRITERS if (kind, w) not in seen]
        if missing:
            print(kind, 'missing:', *missing)
    total = len(KINDS) * len(WRITERS)
    scope = 'other ordinary retries not assessed' if require_migration else 'ordinary retries not assessed'
    print(f'{platform}: {verified}/{total} retirement selections verified; {scope}')
    return valid and verified == total


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory', type=Path)
    parser.add_argument('platform', choices=('ubuntu-24.04-arm', 'ubuntu-24.04', 'macos-26'))
    parser.add_argument('--require-migration-reservation', action='store_true',
                        help='check the post-switch config reservation and all migration trials')
    args = parser.parse_args()
    try:
        raise SystemExit(not audit(args.directory, args.platform, require_migration=args.require_migration_reservation))
    except (BadZipFile, OSError, ValueError) as error:
        parser.error(str(error))
