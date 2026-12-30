"""Controls for the interrupted GC stack comparison."""
import io
import json
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace

from upkeep_expiry import check_logs, check_passes, compare, log_rows, record, stack, visible_before_retry


class PassTests(unittest.TestCase):
    def setUp(self):
        zero = '0' * 40
        self.marker = (zero, zero, b'', b'', 0, 0, b'')
        self.head = ('log', b'HEAD', 2)
        self.main = ('log', b'refs/heads/main', 2)
        self.ref = ('ref', b'HEAD')
        self.base = {'version': 1, 'width': 20, 'range': (1, 2), self.ref: (0, 3, b'refs/heads/main'),
                     self.head: (zero, '1' * 40, b'A', b'a@example.org', 1, 0, b'one\n')}
        self.base[self.main] = self.base[self.head]
        self.seed = (0o644, [(0o644, self.base)])
        self.expired = [(b'HEAD', 1)]
        self.cut = {'version': 1, 'width': 20, 'range': (3, 3),
                    ('log', b'HEAD', 3): self.marker, self.head: None}
        self.retry = {'version': 1, 'width': 20, 'range': (4, 5), self.main: None,
                      ('log', b'HEAD', 4): self.marker, ('log', b'refs/heads/main', 5): self.marker}

    def image(self, *layers):
        return (0o644, [(0o644, layer) for layer in layers])

    def test_retry_keeps_previous_marker_across_compaction(self):
        check_passes(self.seed, self.image(self.base, self.cut), self.expired)
        check_passes(self.seed, self.image(self.base, self.cut, self.retry), self.expired, retry=True)
        combined = self.base | self.cut | {'range': (1, 3)}
        del combined[self.head]
        check_passes(self.seed, self.image(combined, self.retry), self.expired, retry=True)
        del combined['log', b'HEAD', 3]
        with self.assertRaisesRegex(AssertionError, 'missing expiry marker'):
            check_passes(self.seed, self.image(combined, self.retry), self.expired, retry=True)

    def test_same_count_wrong_transaction_order(self):
        self.retry['log', b'HEAD', 5] = self.retry.pop(('log', b'HEAD', 4))
        self.retry['log', b'refs/heads/main', 4] = self.retry.pop(('log', b'refs/heads/main', 5))
        with self.assertRaisesRegex(AssertionError, 'missing expiry marker'):
            check_passes(self.seed, self.image(self.base, self.cut, self.retry), self.expired, retry=True)

    def test_expiry_must_be_a_prefix(self):
        with self.assertRaisesRegex(AssertionError, 'not an expiry prefix'):
            check_passes(self.seed, self.image(self.base, self.cut), [(b'refs/heads/main', 1)])

    def test_tombstone_must_cover_the_original_key(self):
        self.cut['log', b'HEAD', 1] = self.cut.pop(self.head)
        with self.assertRaisesRegex(AssertionError, 'unexpected expiry records'):
            check_passes(self.seed, self.image(self.base, self.cut), self.expired)

    def test_unrelated_ref_rewrite_is_not_expiry(self):
        self.cut[self.ref] = self.base[self.ref]
        with self.assertRaisesRegex(AssertionError, 'unexpected expiry records'):
            check_passes(self.seed, self.image(self.base, self.cut), self.expired)

    def test_layers_must_be_contiguous(self):
        for bounds in ((2, 3), (4, 4)):
            self.cut['range'] = bounds
            with self.assertRaisesRegex(AssertionError, 'unexpected expiry range'):
                check_passes(self.seed, self.image(self.base, self.cut), self.expired)

    def test_cannot_skip_final_transaction(self):
        with self.assertRaisesRegex(AssertionError, 'missing expiry transactions'):
            check_passes(self.seed, self.image(self.base, self.cut), self.expired, retry=True)

    def test_symbolic_head_view_survives_only_while_target_has_entries(self):
        initial = b'refs/heads/main@{1}:one\nHEAD@{1}:one\n'
        self.assertEqual(visible_before_retry(initial, self.expired), initial)
        self.assertEqual(visible_before_retry(initial, self.expired + [(b'refs/heads/main', 1)]), b'')

    def test_artifact_keeps_layer_order_and_binary_values(self):
        stream = io.StringIO()
        self.cut['log', b'HEAD', 3] = (*self.marker[:-1], b'\n')
        record(stream, 'sha1-reftable', 'interrupted', self.image(self.base, self.cut),
               {'git': b'\xff', 'candidate': b''}, site=('write', 8, 'tmp', 28), full=True)
        row = json.loads(stream.getvalue())
        self.assertEqual(row['site'], ['write', 8, 'tmp', 28])
        self.assertTrue(row['persistent'])
        self.assertEqual(row['visible'], {'git': {'hex': 'ff'}, 'candidate': {'hex': ''}})
        self.assertEqual([dict((k, v) for k, v in items if isinstance(k, str))['range']
                          for _, items in row['layers']], [[1, 2], [3, 3]])
        marker, tombstone = row['layers'][1][1][-2:]
        self.assertEqual(marker[1][-1], {'hex': '0a'})
        self.assertEqual(tombstone, [['log', {'hex': '48454144'}, 2], None])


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
