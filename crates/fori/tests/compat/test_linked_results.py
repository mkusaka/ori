"""Small saved-log controls for two-stack reftable updates."""
from contextlib import redirect_stdout
from io import StringIO
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from zipfile import ZipFile

from linked_results import audit, inspect, review


SHA1 = 'sha1-reftable'
SHA256 = 'sha256-reftable'
ARM = 'ubuntu-24.04-arm'
MAIN = '.git/reftable/'
LINKED = '.git/worktrees/linked/reftable/'


def records(kind=SHA1):
    fixed = 'a' * (40 if kind == SHA1 else 64)
    rows = []
    for target, first, second in [('HEAD', LINKED, MAIN), ('refs/heads/linked', MAIN, LINKED)]:
        for name in ('candidate', 'first', 'second', 'list'):
            rows.append(f'verified linked draft check {target} {name}')

        def trial(event, revision='HEAD~ HEAD', error=5, **options):
            rows.append(f'verified linked update-ref {target} {revision} {(*event, error)} {options}')

        moves = {first: ('rename', 1, first + 'tables.list'), second: ('rename', 2, second + 'tables.list')}
        for root in (MAIN, LINKED):
            trial(('write', 1 if root == first else 5, root + 'tmp'))
            trial(('close', 1 if root == MAIN else (2 if root == first else 4), root + 'tmp'))
            trial(('write', 2 if root == first else 6, root + 'tables.list.lock'))
            trial(('close', 1 if root == first else 3, root + 'tables.list.lock'))
            member = '0x000000000005-0x000000000005-#.ref' if root == MAIN else '0x000000000004-0x000000000004-#.ref'
            trial(('link', 1 if root == first else 2, root + member))
            trial(moves[root])
        for root in (MAIN, LINKED):
            trial(moves[root], fixed)
        for cmd in ('update-ref refs/heads/peer HEAD', '-C ../linked update-ref refs/worktree/peer HEAD'):
            trial(moves[second], fixed, race=(moves[first], '-c reftable.lockTimeout=0 ' + cmd))
        trial(moves[second], fixed, 28, restore=moves[first])
        for root in (MAIN, LINKED):
            trial(('fsync', 1 if root == first else 3, root + 'tmp'))
            trial(('fsync', 2 if root == first else 4, root + 'tables.list.lock'))
            trial(('unlink', 1 if root == first else 2, root + 'tmp'))
        trial(('write', 9, first + 'tables.list.new'))
        trial(('fsync', 5, first + 'tables.list.new'))
        trial(('close', 5, first + 'tables.list.new'))
        trial(('link', 3, first + 'tables.list.prev'))
        trial(('unlink', 3, first + 'tables.list.prev'))
    return rows


def writer_log(kind=SHA1):
    return records(kind) + [f'update-ref {kind} baseline {{}}', 'I/O writers 1 planned 64 passed 64 failures 0']


class LinkedResults(unittest.TestCase):
    def test_complete_schedule_and_each_missing_receipt(self):
        for kind in (SHA1, SHA256):
            rows = records(kind)
            passed, failed = inspect(rows, kind)
            self.assertFalse(failed)
            self.assertEqual(sum(passed.values()), 64)
            for i in range(len(rows)):
                with self.subTest(kind=kind, i=i), self.assertRaises(ValueError):
                    inspect(rows[:i] + rows[i+1:], kind)
            with self.assertRaises(ValueError):
                inspect(rows + rows[:1], kind)

    def test_rejected_substitutions_even_with_correct_totals(self):
        for i, old, new in [(1, 'first', 'candidate'), (4, '5,', '0,'), (5, 'tmp', 'tables.list.lock'),
                            (8, '#.ref', 'other.ref'), (9, '2,', '1,'), (10, LINKED, MAIN),
                            (16, 'a'*40, 'b'*40), (17, 'a'*40, '0'*40), (18, '2,', '5,'),
                            (19, 'worktree/peer', 'heads/peer'), (20, '28)', '5)'),
                            (20, '1,', '2,'), (21, 'fsync', 'write'), (27, '.new', '.prev'),
                            (31, 'unlink', 'link'), (36, 'refs/heads/linked', 'HEAD')]:
            rows = records()
            self.assertIn(old, rows[i])
            rows[i] = rows[i].replace(old, new)
            with self.subTest(row=i), self.assertRaises(ValueError):
                inspect(rows, SHA1)
        with self.assertRaises(ValueError):
            inspect(records(SHA1), SHA256)

    def test_later_hits_and_wrong_ranges_do_not_count_as_first_additions(self):
        for kind in (SHA1, SHA256):
            rows = records(kind)
            for i, row in enumerate(rows):
                if 'update-ref' not in row:
                    continue
                prefix, _, rest = row.partition("', ")
                ordinal, _, tail = rest.partition(', ')
                shifted = f"{prefix}', {int(ordinal)+1}, {tail}"
                with self.subTest(i=i, kind=kind), self.assertRaisesRegex(ValueError, 'shifted'):
                    inspect(rows[:i] + [shifted] + rows[i+1:], kind)
                if '#.ref' in row:
                    wrong = row.replace('0x00000000000', '0x00000000001', 1)
                    with self.assertRaisesRegex(ValueError, 'shifted'):
                        inspect(rows[:i] + [wrong] + rows[i+1:], kind)

    def test_failed_restoration_is_not_a_single_rename_failure(self):
        lines = writer_log()
        for i in (1, 2, 3, 20, 33, 34, 35, 52):
            lines[i] = lines[i].replace('verified', 'FAIL') + ' RuntimeError()'
        lines[-1] = 'I/O writers 1 planned 64 passed 56 failures 8'
        passed, failed = review(lines, SHA1)
        self.assertEqual(failed, {'restore': 2, 'draft-first': 2, 'draft-second': 2, 'draft-list': 2})
        self.assertEqual((passed['relative'], passed['fixed'], passed['peer'], passed['discard']), (4, 4, 4, 2))
        with self.assertRaisesRegex(ValueError, 'inconsistent totals'):
            review(lines[:-1] + ['I/O writers 1 planned 56 passed 56 failures 8'], SHA1)
        lines[20] = lines[20].removesuffix(' RuntimeError()')
        with self.assertRaises(ValueError):
            review(lines, SHA1)

    def test_wrong_baseline_and_summary(self):
        for change in (['verified linked update-ref Git baseline HEAD HEAD~ HEAD False'], [],
                       ['FAIL linked update-ref HEAD HEAD~ HEAD baseline or coverage RuntimeError()']):
            with self.assertRaises(ValueError):
                review(change + writer_log()[-2:], SHA1)
        for lines in (writer_log()[:-1], writer_log()[:-1] + ['I/O writers 1 planned 63 passed 63 failures 0'],
                      writer_log()[:-2] + ['other sha1-reftable baseline {}', writer_log()[-1]]):
            with self.assertRaises(ValueError):
                review(lines, SHA1)

    def test_archive_requires_both_hashes_on_one_platform(self):
        with TemporaryDirectory() as td, redirect_stdout(StringIO()) as output:
            root = Path(td)

            def save(platform, shard, kind, rows):
                with ZipFile(root / f'writer-errors-{platform}-{shard}.zip', 'w') as archive:
                    archive.writestr(kind + '.log', '\n'.join(rows))

            save(ARM, 4, SHA1, writer_log())
            save('macos-26', 5, SHA256, writer_log(SHA256))
            self.assertFalse(audit(root, ARM))
            save(ARM, 5, SHA256, writer_log(SHA256))
            self.assertTrue(audit(root, ARM))
            save(ARM, 6, SHA256, writer_log(SHA256))
            with self.assertRaisesRegex(ValueError, 'duplicate'):
                audit(root, ARM)
            save(ARM, 6, SHA256, writer_log(SHA256)[:-1])
            self.assertFalse(audit(root, ARM))
            self.assertIn('incomplete', output.getvalue())


if __name__ == '__main__':
    unittest.main()
