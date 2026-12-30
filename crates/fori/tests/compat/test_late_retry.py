"""A published update is not permission to ignore an arbitrary retry difference."""
from dataclasses import replace
import unittest

import late_retry as late
import retry_tables as tables
import writers


class LateRetry(unittest.TestCase):
    def setUp(self):
        base = {tables.LIST: (420, b'base.ref\n'), tables.ROOT+'base.ref': (420, {})}
        old = {'range': (1, 4)}
        update = {('ref', b'HEAD'): (5, 1, ('a'*40,)), ('log', b'HEAD', 5): b'amend'}
        refs = {b'HEAD': (b'', b'a'*40, b'')}
        split = tables.assemble(base, [old, {'range': (5, 5)} | update])
        clean = tables.assemble(base, [{'range': (1, 5)} | update])
        retry = tables.assemble(base, [{'range': (1, 6)} | update])
        self.clean = clean | {'references': refs, 'index': b'unchanged'}
        self.reference = late.State(refs, clean, b'HEAD@{0}:amend')
        self.first = replace(self.reference, layers=split)
        self.git = late.Outcome(128, self.first, self.reference, 0, replace(self.reference, layers=retry))

    def compare(self, native, git=None):
        return late.compare('commit-amend', self.clean, self.reference, git or self.git, native, 'site')

    def test_push_requires_success_and_no_second_update(self):
        def compare(outcome):
            return late.compare('push', self.clean, self.reference, outcome, outcome, 'site')

        pushed = replace(self.git, status=0, retry=self.first)
        self.assertEqual(tables.members(compare(pushed)), self.first.layers)
        for damage in (dict(status=128), dict(retry_status=1), dict(retry=self.git.retry)):
            with self.subTest(damage=damage), self.assertRaises(RuntimeError):
                compare(replace(pushed, **damage))
        with self.assertRaisesRegex(RuntimeError, 'unconfirmed late failure'):
            self.compare(pushed, pushed)

    def test_only_the_proved_difference(self):
        expected = self.compare(self.git)
        self.assertEqual(tables.members(expected), self.git.retry.layers)
        self.assertEqual(expected['index'], b'unchanged')
        with self.assertRaisesRegex(RuntimeError, 'retry differs'):
            writers.compare_retry(expected, expected | {'index': b'changed'})
        unchanged = replace(self.git, retry=self.reference)
        with self.assertRaisesRegex(RuntimeError, 'did not reproduce'):
            self.compare(unchanged, unchanged)

    def test_lost_append_duplicate_update_and_missing_recovery(self):
        base, append = tables.parts(self.first.layers)
        lost = replace(self.first, layers=tables.assemble(self.clean, [base]))
        duplicate = append | {'range': (6, 6), ('log', b'HEAD', 6): b'amend'}
        repeated = replace(self.git.retry, layers=tables.assemble(self.clean, [base, append, duplicate]))
        for damage in (dict(first=lost), dict(retry=repeated), dict(maintenance=self.first),
                       dict(first=replace(self.first, logs=b'')), dict(retry=replace(self.git.retry, refs={})),
                       dict(status=0), dict(retry_status=1)):
            with self.subTest(damage=damage), self.assertRaisesRegex(RuntimeError, 'counterpart differs'):
                self.compare(replace(self.git, **damage))
        # Even agreement cannot authorize discarding the original log record.
        lost_log = tables.assemble(self.clean, [{'range': (1, 6)}])
        damaged = replace(self.git, retry=replace(self.git.retry, layers=lost_log))
        with self.assertRaisesRegex(RuntimeError, 'lost published state'):
            self.compare(damaged, damaged)
        neither = replace(self.git, maintenance=self.first)
        with self.assertRaisesRegex(RuntimeError, 'maintenance did not recover'):
            self.compare(neither, neither)

    def test_install_and_split_list_writes_need_the_same_range(self):
        target = late.ROOT+'1-5-#.ref'
        draft = late.ROOT+'1-5-#.temp'
        native = [('write', 7, late.ROOT+'tmp'), ('write', 8, late.LOCK), ('write', 9, late.LOCK),
                  ('link', 2, target), ('rename', 3, late.LIST)]
        git = [('write', 7, draft), ('write', 8, draft), ('rename', 4, target),
               ('write', 10, late.LOCK), ('rename', 5, late.LIST)]
        plan = late.plan('revert', native, git, native)
        self.assertEqual([plan[e] for e in native], [git[i] for i in (0, 3, 3, 2, 4)])
        other = [(op, n, path.replace('1-5', '1-6')) for op, n, path in git]
        self.assertEqual(set(late.plan('revert', native, other, native).values()), {None})
