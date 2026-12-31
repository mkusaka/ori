"""Offline controls for retirement receipts; no writer or repository is needed."""
from collections import Counter
from contextlib import redirect_stdout
import json
from io import StringIO
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from zipfile import ZipFile

from retirement_results import audit, check, migration_trace, review, CLEAN, MARKS, RECEIPT


FILES = 'sha256-files'
TABLE = 'sha1-reftable'
ARM = 'ubuntu-24.04-arm'


def faults(case, op, nth, path):
    return [f'{case} {(op, nth, path, error)}' for error in (28, 5)]


def gitfile(writer):
    result = []
    for error in (28, 5):
        site = ('unlink', 5, 'sub/.git', error)
        result.extend([f'{writer} {site}', f"{writer} {('peer', site)}"])
    return result


def commit(tables):
    rows = [name + ' clean hook input' for name in ('AUTO_MERGE', 'CHERRY_PICK_HEAD', 'REVERT_HEAD')]
    phases = ('message', 'preparing') if tables else ('message', 'preparing', 'prepared')
    for state in ('attached', 'detached', 'unborn', 'merge'):
        rows.extend(f"markers {('redirect', state, phase)}" for phase in phases)
    common = 'new edit replace journal lock merge'
    full = common + ' pick revert auto start tree'
    for phase, moves in [('pre-commit', full), ('prepared', (common if tables else full) + ' cleanup last'),
                         ('committed', full + ' last')]:
        rows.extend(f'markers {(phase, move)}' for move in moves.split())
    for op, nth, path in [('close', 10, 'MERGE_MSG.lock'), ('close', 11, 'MERGE_MODE.lock'),
                          ('unlink', 7, 'MERGE_MSG'), ('unlink', 8, 'MERGE_MODE'),
                          ('unlink', 9, 'MERGE_MSG.lock'), ('unlink', 10, 'MERGE_MODE.lock')]:
        rows.extend(faults('markers', op, nth, '.git/' + path))
    for case in ('preview-all', 'preview-include', 'preview-only'):
        for op in ('close', 'unlink'):
            rows.extend(faults(case, op, 13, '.git/index.lock'))
    for case in ('preview-only', 'partial'):
        for op in ('close', 'unlink'):
            rows.extend(faults(case, op, 17, '.git/next-index-#.lock'))
    rows.extend(["partial ('editor', 'replace')", "partial ('prepared', 'edit')",
                 "partial ('committed', 'replace')", "partial ('committed', 'edit')"])
    return rows


def log(writer, rows, kind=FILES):
    return [*(RECEIPT + writer + ' ' + row for row in rows), f'{writer} {kind} baseline {{}}',
            f'I/O writers 1 planned {len(rows)} passed {len(rows)} failures 0']


def migration_log(kind, events):
    lines = []
    for case in ('remotes', 'branches'):
        labels = [f'{case} {change}' for change in 'edit remove replace unrelated held saved collision redirect'.split()]
        labels += faults(case, 'close', 2, '.git/config.lock') + faults(case, 'rename', 2, '.migrated-#')
        labels += faults(case, 'unlink', 1, f'.git/{case}/.migrated-#') + faults(case, 'unlink', 2, '.git/config.lock')
        lines.extend(RECEIPT + 'refs-migrate ' + label for label in labels)
    lines.extend('verified migration peer ' + name for name in ('config', 'replace', 'draft', 'member', 'foreign',
                                                              'adopt', 'cleanup'))
    counts = Counter(event[0] for event in events)
    lines.append(f'refs-migrate {kind} baseline {dict(counts)}')
    lines.append('site targets refs-migrate ' + json.dumps(events, separators=(',', ':')))
    trials = counts['write'] + 2 * len(events)
    lines.append(f'site trials refs-migrate {trials}')
    for event in events:
        if event[0] == 'write':
            lines.append(f'verified site refs-migrate full disk {(*event, 28)}')
    for event in events:
        for mode, error in [('ENOSPC', 28), ('EIO', 5)]:
            lines.append(f'verified site refs-migrate {mode} {(*event, error)}')
    lines.append("refs-migrate retry counts {'unmatched': %d}" % (8 if kind.endswith('-files') else 4))
    lines.append(f'I/O writers 1 planned {39 + trials} passed {39 + trials} failures 0')
    return lines


class Retirement(unittest.TestCase):
    def test_migration_requires_reservation_between_switch_and_first_retirement(self):
        for kind, close, switch, leaf in [(FILES, 6, 4, 'HEAD'), (TABLE, 7, 7, 'reftable')]:
            events = list(migration_trace(kind))
            i = events.index(['close', close, '.git/config.lock'])
            self.assertEqual(events[i-1], ['rename', switch, '.git/config'])
            self.assertEqual(events[i+1], ['rename', switch+1, '.git/ref_migration.#/' + leaf])
            good = migration_log(kind, events)
            self.assertEqual(review(good, kind, require_migration=True), {'refs-migrate': 32})
            # Regenerate the baselines, targets, individual passes and totals together.
            for changed in [events[:i] + events[i+1:], events[:i-1] + events[i-1:i+1][::-1] + events[i+1:],
                            events[:i] + events[i:i+2][::-1] + events[i+2:],
                            events[:i] + [['close', close, '.git/HEAD.lock']] + events[i+1:]]:
                lines = migration_log(kind, changed)
                self.assertEqual(review(lines, kind), {'refs-migrate': 32})
                self.assertIn('migration reservation', review(lines, kind, require_migration=True)['refs-migrate'])
            for i, line in enumerate(good):
                if line.startswith('verified migration peer '):
                    bad = good[:i] + [good[32 if i != 32 else 33]] + good[i+1:]
                    self.assertIn('migration reservation', review(bad, kind, require_migration=True)['refs-migrate'])
            passed = 80 if kind == FILES else 87
            failed = good[:-1] + ["FAIL migration peer cleanup RuntimeError('retry')",
                                  f'I/O writers 1 planned {passed + 1} passed {passed} failures 1']
            for bad in (failed, good[:-2] + good[-1:], good[:-2] + [good[-2].replace('unmatched', 'verified'), good[-1]],
                        good[:-3] + good[-3:-1][::-1] + good[-1:]):
                self.assertIn('migration reservation', review(bad, kind, require_migration=True)['refs-migrate'])

    def test_failed_reservation_does_not_discard_an_independent_retirement(self):
        lines = migration_log(FILES, list(migration_trace(FILES)))
        i = lines.index("verified site refs-migrate EIO ('close', 6, '.git/config.lock', 5)")
        lines[i] = lines[i].replace('verified site', 'FAIL') + " RuntimeError('retry')"
        lines[-1:] = log('module-rm-embedded', gitfile('module-rm-embedded'))[:-2]
        lines.extend(["module-rm-embedded sha256-files baseline {'close': 1}",
                      'site targets module-rm-embedded [["close",1,"sub/.git"]]',
                      'site trials module-rm-embedded 2',
                      "verified site module-rm-embedded ENOSPC ('close', 1, 'sub/.git', 28)",
                      "verified site module-rm-embedded EIO ('close', 1, 'sub/.git', 5)",
                      'I/O writers 2 planned 86 passed 85 failures 1'])
        result = review(lines, FILES, require_migration=True)
        self.assertIn('migration reservation', result['refs-migrate'])
        self.assertEqual(result['module-rm-embedded'], 4)

    def test_redirects_cannot_be_replaced_by_duplicate_markers(self):
        for kind, tables, count in [(FILES, False, 87), (TABLE, True, 78)]:
            rows = commit(tables)
            self.assertEqual(review(log('commit-staged', rows, kind), kind), {'commit-staged': count})
            rows[3] = rows[4]
            with self.assertRaisesRegex(ValueError, 'redirect'):
                check('commit-staged', kind, rows)
        with self.assertRaises(ValueError):
            check('commit-staged', TABLE, commit(False))

    def test_reservations_straddle_stash_publication(self):
        rows = []
        for phase, n in [('before', 11), ('after', 18)]:
            for op in ('close', 'unlink'):
                for error in (28, 5):
                    rows.append(f"reservations {(phase, (op, n, '.git/index.lock', error))}")
        self.assertEqual(review(log('push-quiet', rows), FILES), {'push-quiet': 8})
        for old, new in [('18,', '11,'), ('after', 'before'), ('close', 'write')]:
            with self.assertRaises(ValueError):
                check('push-quiet', FILES, [row.replace(old, new) for row in rows])
        with self.assertRaisesRegex(ValueError, 'preview-all'):
            check('commit-staged', FILES, commit(False)[:-24])

    def test_each_gitfile_fault_needs_its_own_peer(self):
        writer = 'module-rm-embedded'
        rows = gitfile(writer)
        check(writer, TABLE, rows)
        for i in range(4):
            with self.assertRaises(ValueError):
                check(writer, TABLE, rows[:i] + rows[i+1:])
        for old, new in [('5, ', '6, '), ('sub/.git', 'other/.git'), ('peer', 'clean'), ('28)', '5)')]:
            with self.assertRaises(ValueError):
                check(writer, TABLE, [rows[0], rows[1].replace(old, new), *rows[2:]])

    def test_marks_generation_and_persistent_fault(self):
        rows = [MARKS + 'marks', 'marks replace', 'marks edit', 'marks remove', 'marks symlink', 'marks locked']
        for op, path in [('write', '../marks.lock'), ('close', '../marks.lock'), ('rename', '../marks')]:
            for n in (3, 7):
                rows.extend(faults('marks', op, n, path))
        check('import-checkpoint', FILES, rows)
        with self.assertRaisesRegex(ValueError, 'persistent'):
            check('import-checkpoint', TABLE, rows)
        rows.append("marks ('persistent', ('write', 8, '.git/reftable/tmp', 28))")
        check('import-checkpoint', TABLE, rows)
        rows[8:10] = rows[6:8]
        with self.assertRaisesRegex(ValueError, 'shifted'):
            check('import-checkpoint', TABLE, rows)

    def test_clean_resolution_is_not_an_injected_fault(self):
        rows = []
        for case in ('pick', 'revert', 'range'):
            rows.append(CLEAN + case)
            rows.extend(case + ' ' + stage for stage in 'prepared committed operation auto-prepared auto-committed'.split())
            if case != 'range':
                rows.extend(faults(case, 'close', 64, '.git/MERGE_MSG.lock'))
        check('cherry-pick', TABLE, rows)
        with self.assertRaises(ValueError):
            check('cherry-pick', TABLE, rows[1:])
        with self.assertRaises(ValueError):
            check('cherry-pick', TABLE, rows + faults('range', 'close', 64, '.git/MERGE_MSG.lock'))

    def test_pending_merge_needs_all_marker_generations(self):
        rows = []
        for case in ('bare', 'merge'):
            rows.append(CLEAN + case)
            stages = ('prepared committed operation auto-prepared auto-committed '
                      'pre-commit prepare-commit-msg editor commit-msg')
            rows.extend(case + ' ' + stage for stage in stages.split())
            rows.extend(faults(case, 'close', 58, '.git/MERGE_MSG.lock'))
        resolutions = rows
        rows = ['verified pending merge markers, tree, index and worktree']
        with self.assertRaisesRegex(ValueError, 'published'):
            check('merge-pending', FILES, rows + resolutions)
        rows.extend(["markers ('published', 1)", "markers ('published', 2)"])
        all_changes = 'create draft replace edit remove'
        schedules = {'MERGE_HEAD': ['create draft'], 'MERGE_MODE': [all_changes, all_changes],
                     'MERGE_MSG': ['create replace edit remove', all_changes, all_changes]}
        for name, generations in schedules.items():
            rows.append(f"markers {(name, 'last-create')}")
            for n, changes in enumerate(generations):
                rows.extend(f'markers {(name, n, change)}' for change in changes.split())
        self.assertEqual(len(rows + resolutions), 56)  # Three clean comparisons and 53 injected trials.
        check('merge-pending', FILES, rows + resolutions)
        rows[-1] = rows[-1].replace('2,', '1,')
        with self.assertRaisesRegex(ValueError, 'MERGE_MSG'):
            check('merge-pending', FILES, rows + resolutions)

    def test_both_compensation_orders(self):
        rows = []
        for case, a, b in [(True, '1', '0'), (False, '0', '1')]:
            for op in ('link', 'unlink'):
                for error in (28, 5):
                    rows.append(f"{case} {(('rename', 3, a), ('rename', 4, b), op, error)}")
        with self.assertRaisesRegex(ValueError, 'without replay'):
            check('merge-driver', FILES, rows)
        for leaf in ('.git/.fori-stage-#/0', '.git/.fori-stage-#'):
            rows.extend(faults('verified merge cleanup without replay', 'unlink', 1, leaf))
        check('merge-driver', FILES, rows)
        with self.assertRaises(ValueError):
            check('merge-driver', FILES, rows[:4] * 2 + rows[8:])
        rows[2] = rows[2].replace('4,', '5,')
        with self.assertRaises(ValueError):
            check('merge-driver', FILES, rows)

    def test_separate_ordinary_failure_and_reject_impossible_totals(self):
        writer = 'module-rm-populated'
        lines = log(writer, gitfile(writer))
        lines[-1] = 'I/O writers 1 planned 5 passed 4 failures 1'
        lines.insert(-1, f"FAIL {writer} EIO ('unlink', 5, 'sub/.git', 5) RuntimeError('retry')")
        self.assertEqual(review(lines, FILES), {writer: 4})
        with self.assertRaises(ValueError):
            review(lines[:-1], FILES)
        lines[-1] = 'I/O writers 1 planned 4 passed 3 failures 1'
        with self.assertRaises(ValueError):
            review(lines, FILES)
        lines[-2:] = ['FAIL retirement baseline module-rm-populated clean RuntimeError()',
                      'I/O writers 1 planned 4 passed 4 failures 1']
        self.assertIn('failed retirement', review(lines, FILES)[writer])
        other = 'module-rm-embedded'
        combined = lines[:-1] + log(other, gitfile(other))[:-1] + ['I/O writers 2 planned 8 passed 8 failures 1']
        results = review(combined, FILES)
        self.assertEqual(results[other], 4)
        self.assertIn('failed retirement', results[writer])
        with self.assertRaisesRegex(ValueError, 'standalone verification'):
            review(log(writer, ['verified pending merge markers, tree, index and worktree']), FILES)

    def test_no_cross_platform_credit_or_duplicate_selection(self):
        writer = 'commit-staged'
        with TemporaryDirectory() as tmp, redirect_stdout(StringIO()) as out:
            root = Path(tmp)
            for host, kind in [(ARM, FILES), ('macos-26', TABLE)]:
                with ZipFile(root / f'writer-errors-{host}-0.zip', 'w') as z:
                    z.writestr(kind + '.log', '\n'.join(log(writer, commit(kind == TABLE), kind)))
            self.assertFalse(audit(root, ARM))
            self.assertIn('1/36 retirement selections verified', out.getvalue())
            (root / f'writer-errors-{ARM}-1.zip').write_bytes((root / f'writer-errors-{ARM}-0.zip').read_bytes())
            with self.assertRaisesRegex(ValueError, 'duplicate retirement'):
                audit(root, ARM)


if __name__ == '__main__':
    unittest.main()
