"""Offline controls for retirement receipts; no writer or repository is needed."""
from contextlib import redirect_stdout
from io import StringIO
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from zipfile import ZipFile

from retirement_results import audit, check, review, CLEAN, MARKS, RECEIPT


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


class Retirement(unittest.TestCase):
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
