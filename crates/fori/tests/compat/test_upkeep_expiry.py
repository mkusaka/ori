"""Controls for the interrupted GC stack comparison."""
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace

from upkeep_expiry import check_logs, compare, log_rows, stack


class ExpiryTests(unittest.TestCase):
    def setUp(self):
        zero = '0' * 40
        self.old = ('log', b'HEAD', 2)
        self.marker = (zero, zero, b'', b'', 0, 0, b'')
        self.first = (0o644, {self.old: (zero, '1' * 40, b'A', b'a@example.org', 1, 0, b'one\n')})
        self.cut = {self.old: None, ('log', b'HEAD', 3): self.marker}
        self.saved = (0o644, [self.first, (0o644, self.cut)])
        self.original = log_rows((0o644, [self.first]))

    def test_another_empty_entry_requires_the_same_git_retry(self):
        twice = (0o644, [*self.saved[1], (0o644, {('log', b'HEAD', 4): self.marker})])
        self.assertEqual(check_logs(self.original, twice, complete=True), [(b'HEAD', 2)])
        with self.assertRaisesRegex(AssertionError, 'multiple markers'):
            check_logs(self.original, twice, complete=False)
        compare({}, {}, twice, twice)
        with self.assertRaisesRegex(AssertionError, 'stack differs'):
            compare({}, {}, self.saved, twice)

    def test_shadowed_tombstone_is_still_compared(self):
        extra = (0o644, [*self.saved[1], (0o644, {self.old: None})])
        self.assertEqual(log_rows(extra), log_rows(self.saved))
        with self.assertRaisesRegex(AssertionError, 'stack differs'):
            compare({}, {}, self.saved, extra)

    def test_partial_expiry_is_not_a_marker(self):
        del self.cut[self.old]
        with self.assertRaisesRegex(AssertionError, 'partial'):
            check_logs(self.original, self.saved, complete=False)

    def test_clean_index_still_required_when_both_retries_agree(self):
        with self.assertRaisesRegex(AssertionError, 'repo/.git/index'):
            compare({'repo/.git/index': b'old'}, {}, self.saved, self.saved)

    def test_unlisted_salt_and_duplicate_listing_fail_before_decoding(self):
        with TemporaryDirectory() as tmp:
            repo = SimpleNamespace(dot=Path(tmp).resolve())
            root = repo.dot / 'reftable'
            root.mkdir()
            names = [f'0x000000000001-0x000000000002-{salt}.ref' for salt in ('12345678', 'abcdefab')]
            for name in names:
                (root / name).touch()
            for listing in ([names[0]], [names[0], names[0]]):
                (root / 'tables.list').write_text('\n'.join(listing) + '\n')
                with self.assertRaisesRegex(AssertionError, 'unlisted table'):
                    stack(repo)
