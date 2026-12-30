"""An injected close alone cannot distinguish publication, compaction and cleanup."""
import errno
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import retry_tables as tables
import writers


class Publication(unittest.TestCase):
    def setUp(self):
        self.initial = {'references': {}}
        self.clean = {'references': {b'refs/heads/imported': (b'', b'a', b'')}, 'marks': (0, b':1 a\n')}
        self.pending = self.clean | {'uncompacted': True}
        self.site = ('close', 10, '.git/reftable/tables.list.lock', errno.EIO)
        self.result = SimpleNamespace(returncode=1, stderr=b'error: cannot close\n')
        self.repo = SimpleNamespace(git=lambda *args: b'a')

    def inspect(self, actual, compacting):
        with (patch.object(writers, 'check_listed_tables'), patch.object(writers, 'retry_state', return_value=actual),
              patch.object(tables, 'parts', return_value=[]), patch.object(tables, 'split_publication', return_value={})):
            tables.check_publication(self.repo, 'import-checkpoint', self.initial, self.clean, 'sha1',
                                     self.result, self.site, [], False, 'old', compacting)

    def test_cannot_claim_early_refusal_or_final_guard_during_compaction(self):
        for image in (self.initial, self.clean):
            self.inspect(image, False)
            with self.assertRaisesRegex(RuntimeError, 'expected a published, uncompacted transaction'):
                self.inspect(image, True)

    def test_require_the_warning_even_after_an_imported_ref_is_visible(self):
        with self.assertRaisesRegex(RuntimeError, 'missing published transaction diagnostic'):
            self.inspect(self.pending, True)
        with self.assertRaisesRegex(RuntimeError, 'outside maintenance'):
            self.inspect(self.pending, False)

    def test_split_tracking_stack_requires_the_actual_guard(self):
        root = '.git/reftable/'
        tmp, lock = root+'tmp', root+'tables.list.lock'
        trace = [('write', 7, tmp)] + [('write', n, lock) for n in (8, 9, 10)]
        trace += [('close', 7, lock), ('close', 1, tmp), ('link', 10, root+'0x000000000006-0x000000000006-#.ref'),
                  ('rename', 2, root+'tables.list'), ('close', 9, lock)]
        clean = {tables.LIST: (0, b'base\ntracking\n'), tables.ROOT+'base': (0, {'range': (1, 5)}),
                 tables.ROOT+'tracking': (0, {'range': (6, 6)})}
        tables.check_split_push(trace, clean)
        for i in range(len(trace)):
            with self.assertRaises(RuntimeError):
                tables.check_split_push(trace[:i]+trace[i+1:], clean)
        with self.assertRaises(RuntimeError):
            tables.check_split_push(trace + [('write', 11, tmp)], clean)
