"""Only independently verified late cleanup and strategy results can pass."""
from dataclasses import replace
import errno
import hashlib
import os
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest

import late_retry as late
import overlap
import state
import retry_tables as tables


class Maintenance(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.repo = overlap.Repo(Path(tmp.name).resolve()/'original', overlap.GIT, {}, True, algorithm='sha1')
        self.first = late.state(self.repo, 'sha1')

    def damage(self, change, *, index=False):
        run = self.repo.run
        changed = []

        def mutate(command, *args, **kwargs):
            result = run(command, *args, **kwargs)
            if command == 'pack-refs --auto':
                self.assertEqual(result.returncode, 0)
                root = kwargs['cwd']
                self.assertNotEqual(root, self.repo.root)
                change(root)
                changed.append(root)
            return result

        self.repo.run = mutate
        reason = 'maintenance changed the raw index' if index else 'maintenance changed non-table output'
        with self.assertRaisesRegex(RuntimeError, reason):
            late.maintenance(self.repo, 'sha1', self.first)
        if index:
            before = {'references': self.first.refs}
            with self.assertRaisesRegex(RuntimeError, reason):
                tables.maintenance_copy(self.repo, 'sha1', before, self.first.layers, self.first.layers, overlap.GIT)
        self.assertEqual(len(changed), 2 if index else 1)
        self.assertEqual(late.state(self.repo, 'sha1'), self.first)

    def test_maintenance_preserves_unrelated_output(self):
        late.maintenance(self.repo, 'sha1', self.first)
        self.damage(lambda root: (root/'.git/description').write_bytes(b'unrelated change'))

    def test_maintenance_preserves_raw_index_despite_stale_stats(self):
        def change(root):
            path = root/'.git/index'
            raw = path.read_bytes()
            # Different stale inodes have the same normalized representation.
            body = bytearray(raw[:-20])
            body[32:36] = b'\xff'*4
            changed = bytes(body) + hashlib.sha1(body).digest()
            self.assertNotEqual(raw, changed)
            self.assertEqual(state.index(raw, root, 'sha1'), state.index(changed, root, 'sha1'))
            path.write_bytes(changed)

        self.damage(change, index=True)


class LateMerge(unittest.TestCase):
    def setUp(self):
        seed = {tables.LIST: (420, b'a.ref\n'), tables.ROOT+'a.ref': (420, {})}
        refs = {b'HEAD': (b'refs/heads/main', b'1'*40, b'')}
        base = {'range': (1, 9)}
        split = tables.assemble(seed, [base, {'range': (10, 10)}, {'range': (11, 11)}])
        compact = tables.assemble(seed, [base, {'range': (10, 11)}])
        self.clean = compact | {'references': refs, 'repo/.git/MERGE_HEAD': (420, b'side')}
        self.first = split | {'references': refs, 'repo/three': (420, b'three\n')}
        self.reference = late.State(refs, compact, b'log')
        state = late.State(refs, split, b'log')
        self.result = late.Outcome(2, state, self.reference, 2, state, (self.first, self.first))
        self.close = ('close', 10, late.LOCK, errno.EIO)

    def compare(self, result, git=None, writer='merge-pending', cleanup=False):
        return late.compare(writer, self.clean, self.reference, git or result, result, self.close, cleanup=cleanup)

    def test_refused_retry_needs_the_exact_failed_checkout(self):
        self.assertEqual(self.compare(self.result), self.first)
        for change in (dict(status=0), dict(retry_status=0), dict(retry=self.reference), dict(images=None),
                       dict(images=(self.first, self.clean))):
            with self.assertRaises(RuntimeError):
                self.compare(replace(self.result, **change))
        for key in ('repo/three', 'repo/.git/MERGE_HEAD', 'repo/.git/index'):
            changed = self.first | {key: (420, b'other')}
            with self.assertRaisesRegex(RuntimeError, 'counterpart differs'):
                self.compare(replace(self.result, images=(changed, changed)), self.result)
        with self.assertRaisesRegex(RuntimeError, 'unsuccessful retry'):
            self.compare(self.result, writer='merge-driver')

    def test_pull_requires_both_images_even_if_clients_agree(self):
        main = b'refs/heads/main'
        refs = self.reference.refs | {main: (b'', b'1'*40, b''), b'ORIG_HEAD': (b'', b'2'*40, b'')}
        retried = refs | {b'ORIG_HEAD': refs[main]}
        compact = replace(self.reference, refs=refs)
        first = replace(self.result.first, refs=refs)
        end = replace(first, refs=retried)
        files = {'repo/.git/FETCH_HEAD': (420, b'tip'), 'repo/one': (420, b'one'),
                 'repo/.git/index': (420, b'index'), 'source/.git/HEAD': (420, b'main')}
        clean = files | compact.layers | {'references': refs}
        final = files | end.layers | {'references': retried}
        for cleanup in (False, True):
            start = compact if cleanup else first
            initial = files | start.layers | {'references': refs}
            result = late.Outcome(0 if cleanup else 128, start, compact, 0, end, (initial, final))

            def compare(git, native):
                return late.compare('pull', clean, compact, git, native, self.close, cleanup=cleanup)

            self.assertEqual(compare(result, result), final)
            missing = replace(result, images=None)
            with self.assertRaises(RuntimeError):
                compare(missing, missing)
            for step in (0, 1):
                for name in [*files, 'references', tables.LIST]:
                    images = list(result.images)
                    images[step] = images[step].copy()
                    del images[step][name]
                    damaged = replace(result, images=tuple(images))
                    with self.subTest(cleanup=cleanup, step=step, name=name):
                        with self.assertRaisesRegex(RuntimeError, 'counterpart differs'):
                            compare(damaged, result)
                        with self.assertRaises(RuntimeError):
                            compare(damaged, damaged)

    def test_refusal_cannot_replace_the_untracked_file(self):
        error = b'error: The following untracked working tree files would be overwritten by merge:\n\tthree\n'
        refused = SimpleNamespace(returncode=2, stderr=error)
        with TemporaryDirectory() as td:
            path = Path(td)/'three'
            path.write_bytes(b'three\n')
            with path.open('rb') as held:
                late.check_refusal(refused, path, held)
                for status, error in ((2, b'unrelated'), (128, refused.stderr)):
                    with self.assertRaises(RuntimeError):
                        late.check_refusal(SimpleNamespace(returncode=status, stderr=error), path, held)
                peer = Path(td)/'peer'
                peer.write_bytes(path.read_bytes())
                peer.replace(path)
                with self.assertRaisesRegex(RuntimeError, 'preserving untracked'):
                    late.check_refusal(refused, path, held)

    def test_zero_is_not_a_general_compaction_result(self):
        done = replace(self.result, status=0, first=self.reference, retry_status=0, images=(self.clean, self.first))
        self.compare(done, writer='commit-amend', cleanup=True)
        with self.assertRaises(RuntimeError):
            self.compare(done, writer='commit-amend')
        for writer in ('merge-driver', 'merge-pending', 'revert'):
            with self.assertRaises(RuntimeError):
                self.compare(done, writer=writer, cleanup=True)
        with self.assertRaises(RuntimeError):
            self.compare(replace(done, first=self.result.first), writer='commit-amend', cleanup=True)

    def test_driver_only_accepts_original_index_with_restored_file_ctime(self):
        two = dict(path=b'two', stat=('match',)*8, oid='old')
        key = 'repo/.git/index'
        initial = {key: (420, {1: two})}
        stale = ('stale', 'match', 'match', 'nonzero', 'match', 'match', 'match', 'match')
        moved = {key: (420, {1: two | {'stat': stale}})}
        self.assertEqual(late.merge_images('merge-driver', initial, moved, self.clean, False), (initial, self.clean))
        for change in (dict(oid='other'), dict(stat=('stale',)*8), dict(path=b'one')):
            with self.assertRaises(RuntimeError):
                late.merge_images('merge-driver', initial, {key: (420, {1: two | change})}, self.clean, False)
        self.assertEqual(late.merge_images('merge-driver', initial, moved, self.clean, True)[0], moved)

    def test_strategy_failure_requires_publication_warning_and_recovery_hint(self):
        lines = [b'warning: reference transaction was published; automatic reftable compaction failed; do not repeat the update',
                 b"hint: after correcting the error, run 'pack-refs --auto'; verify other command outputs separately",
                 b'error: strategy failed']
        result = SimpleNamespace(returncode=2, stderr=b'\n'.join(lines))
        tables.compaction_diagnostic(result, 'merge-driver', self.close, status=2)
        for altered in (lines[1:], lines[::2], lines[:2], lines+[lines[0]], lines[:2]+[b'fatal: other']):
            result.stderr = b'\n'.join(altered)
            with self.assertRaises(RuntimeError):
                tables.compaction_diagnostic(result, 'merge-driver', self.close, status=2)

    def test_cleanup_needs_complete_image_and_specific_warning(self):
        warning = b'warning: AUTO_MERGE was already absent: cannot close '+os.strerror(errno.EIO).encode()+b'\n'
        result = SimpleNamespace(returncode=0, stderr=warning)
        late.check_cleanup(self.close, result, self.clean, self.clean)
        for err in (b'', warning*2, warning+b'warning: unrelated\n', warning.replace(b'absent', b'changed'),
                    warning.replace(os.strerror(errno.EIO).encode(), b'other error')):
            with self.assertRaises(RuntimeError):
                late.check_cleanup(self.close, SimpleNamespace(returncode=0, stderr=err), self.clean, self.clean)
        with self.assertRaises(RuntimeError):
            late.check_cleanup(self.close, result, self.clean, self.first)

    def test_cleanup_cannot_consume_an_input_lock_release(self):
        move = ('rename', 5, late.LIST)
        close = self.close[:3]
        temp = late.ROOT+'0x000000000006-0x000000000006-#.temp'
        tail = [('write', 11, temp), ('write', 12, temp), ('close', 9, temp), close]
        self.assertEqual(late.cleanup_close('commit-amend', [move, close], False), close)
        self.assertEqual(late.cleanup_close('commit-amend', [move]+tail, True), close)
        for events in ([move, close], [close, move], [move]+tail+[close], [move]+tail[1:]):
            with self.assertRaises(RuntimeError):
                late.cleanup_close('commit-amend', events, True)
        with self.assertRaises(RuntimeError):
            late.cleanup_close('pull', [move]+tail, True)
