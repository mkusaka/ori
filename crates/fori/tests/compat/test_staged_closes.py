"""A published staged commit has one cleanup guard, not two Git counterparts."""
from dataclasses import replace
import errno
import os
from types import SimpleNamespace
import unittest

import late_retry as late
import retry_tables as tables


LOCK = late.LOCK
SITE = ('close', 6, LOCK, errno.EIO)
MEMBER = late.ROOT+'0x000000000009-0x000000000009-#'
DRAFT = late.ROOT+'0x00000000000a-0x00000000000a-#.temp'


class StagedCloses(unittest.TestCase):
    def setUp(self):
        first = ('close', 1, '.git/index.lock')
        publish = ('rename', 2, late.LIST)
        self.idle = ('close', 5, LOCK)
        self.native = [first, ('close', 2, '.git/COMMIT_EDITMSG'), ('write', 3, late.ROOT+'tmp'),
                       ('write', 4, LOCK), ('write', 5, LOCK), ('write', 6, LOCK), ('close', 3, LOCK),
                       ('close', 1, late.ROOT+'tmp'), ('link', 1, MEMBER+'.ref'), publish, self.idle, SITE[:3]]
        self.git = [first, ('write', 3, MEMBER+'.temp'), ('write', 4, MEMBER+'.temp'),
                    ('write', 5, MEMBER+'.temp'), ('close', 2, MEMBER+'.temp'), ('rename', 1, MEMBER+'.ref'),
                    ('write', 6, LOCK), ('close', 3, LOCK), publish, ('write', 7, DRAFT), ('write', 8, DRAFT),
                    ('close', 4, DRAFT), ('close', 5, LOCK)]

    def test_only_the_last_guard_matches_the_discarded_git_draft(self):
        native = late.staged_closes(self.native, False)
        git = late.staged_closes(self.git, True)
        self.assertEqual(list(native), [self.idle, SITE[:3]])
        self.assertEqual(list(git), [('close', 5, LOCK)])
        self.assertNotEqual(native[self.idle], git[self.git[-1]])
        for events, oracle in ((self.native, False), (self.git, True)):
            for i, event in enumerate(events):
                if event[2].startswith(late.ROOT):
                    with self.subTest(oracle=oracle, missing=event), self.assertRaises(RuntimeError):
                        late.staged_closes(events[:i] + events[i+1:], oracle)
            with self.assertRaises(RuntimeError):
                late.staged_closes(events + [('close', 7, LOCK)], oracle)
            with self.assertRaises(RuntimeError):
                late.staged_closes([(op, n, p.replace('000009', '000008')) for op, n, p in events], oracle)

    def test_identical_hit_after_a_shifted_close_is_not_evidence(self):
        prefix = late.staged_closes(self.native, False)[SITE[:3]]
        warning = b'warning: AUTO_MERGE was already absent: cannot close '+LOCK.encode()+os.strerror(errno.EIO).encode()
        result = SimpleNamespace(returncode=0, stdout=b'', stderr=warning)
        late.staged_guard(prefix, prefix, SITE, result)
        changed = prefix[:-2] + [('close', 5, '.git/index.lock'), prefix[-1]]
        with self.assertRaisesRegex(RuntimeError, 'shifted'):
            late.staged_guard(changed, prefix, SITE, result)
        for bad in (b'', warning.replace(LOCK.encode(), b'other'), warning+b'\nfatal: other error',
                    warning.replace(os.strerror(errno.EIO).encode(), b'')):
            result.stderr = bad
            with self.assertRaises(RuntimeError):
                late.staged_guard(prefix, prefix, SITE, result)
        git = late.staged_closes(self.git, True)[self.git[-1]]
        with self.assertRaises(RuntimeError):
            late.staged_guard(git, git, (*self.git[-1], errno.EIO), result, git=True)

    def test_idle_compaction_requires_the_exact_head_warning(self):
        prefix = late.staged_closes(self.native, False)[self.idle]
        warning = b'warning: HEAD was updated to new (previously old); do not retry\n'
        error = (b'warning: reference transaction was published; automatic reftable compaction failed; do not repeat the update\n'
                 b"hint: after correcting the error, run 'pack-refs --auto'; verify other command outputs separately\n"
                 b'fatal: cannot close '+LOCK.encode()+os.strerror(errno.EIO).encode())
        result = SimpleNamespace(returncode=128, stdout=b'', stderr=warning+error)
        site = (*self.idle, errno.EIO)
        late.staged_guard(prefix, prefix, site, result, idle=('old', 'new'))
        for bad in (error, warning+warning+error, warning.replace(b'old', b'other')+error, warning):
            result.stderr = bad
            with self.assertRaises(RuntimeError):
                late.staged_guard(prefix, prefix, site, result, idle=('old', 'new'))

    def test_only_a_clean_nothing_to_commit_refusal_counts(self):
        message = b'On branch main\nnothing to commit, working tree clean\n'
        late.staged_refusal(SimpleNamespace(returncode=1, stdout=message, stderr=b''))
        for status, out, err in ((0, message, b''), (1, b'', b''), (1, message, b'error'), (128, message, b'')):
            with self.assertRaises(RuntimeError):
                late.staged_refusal(SimpleNamespace(returncode=status, stdout=out, stderr=err))

    def test_even_matching_clients_must_preserve_the_clean_result(self):
        layers = {tables.LIST: (420, b'a.ref\n'), tables.ROOT+'a.ref': (420, {'range': (9, 9)})}
        state = late.State({b'HEAD': b'new'}, layers, b'log')
        clean = layers | {'references': state.refs, 'repo/three': b'three'}
        expected = late.Outcome(0, state, state, 1, state, (clean, clean))

        def check(git, native):
            return late.compare('commit-staged', clean, state, git, native, SITE, cleanup=True)

        self.assertEqual(check(expected, expected), clean)
        changed = replace(state, logs=b'log\nlog')
        for field in ('first', 'maintenance', 'retry'):
            bad = replace(expected, **{field: changed})
            with self.assertRaises(RuntimeError):
                check(bad, bad)
        for bad in (replace(expected, retry_status=0), replace(expected, status=128),
                    replace(expected, images=(clean, layers)), replace(expected, images=(layers, clean))):
            with self.assertRaises(RuntimeError):
                check(bad, bad)
            with self.assertRaises(RuntimeError):
                check(expected, bad)
