import errno
import os
import unittest
from dataclasses import replace
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
from unittest.mock import patch

import driver_recovery as driver
import faults
import io_errors
import late_retry


class DriverRecovery(unittest.TestCase):
    def test_only_three_full_disk_pairs(self):
        lock = '.git/reftable/tables.list.lock'
        native = [('write', 17, '.git/reftable/tmp'), ('write', 18, lock), ('write', 19, lock)]
        git = [('write', 16, '.git/reftable/0x000000000001-0x00000000000b-#.temp'), ('write', 19, lock)]
        plan = dict(zip(native, git + git[1:], strict=True))
        full = [(e, None, True) for e in native]
        with patch.object(driver.tables, 'final_compaction', return_value=set(native)), \
                patch.object(late_retry, 'plan', return_value=plan), patch.object(io_errors, 'replays') as replay:
            replay.return_value = full
            self.assertEqual(driver.schedule(native, git), [(a+(errno.ENOSPC,), b+(errno.ENOSPC,))
                                                            for a, b in plan.items()])
            for rows in (full[:-1], full + full[-1:], full[1:] + full[:1], [(native[0], None, False)] + full[1:]):
                replay.return_value = rows
                with self.assertRaises(AssertionError):
                    driver.schedule(native, git)
            replay.return_value = full
            plan[native[0]] = git[1]
            with self.assertRaises(AssertionError):
                driver.schedule(native, git)

    def test_peer_must_remain_the_same_file(self):
        with TemporaryDirectory() as td:
            root = Path(td)
            lock = root/'.git/info/exclude.lock'
            lock.parent.mkdir(parents=True)
            with self.assertRaisesRegex(AssertionError, 'foreign lock'):
                with driver.peer_lock(root):
                    lock.unlink()
                    lock.write_bytes(b'held')
            self.assertEqual(lock.read_bytes(), b'held')

    def test_retry_cannot_hide_damage(self):
        refs = {b'HEAD': b'tip', b'AUTO_MERGE': b'tree'}
        first = late_retry.State(refs, {'layer': (1, 11)}, b'log')
        image = {'references': refs, 'objects': {b'tip': b'commit'}, **first.layers,
                 driver.OUTPUT: (33188, b'resolved\n'), driver.INDEX: (33188, {}), 'repo/one': b'one'}
        error = b'error: Your local changes to the following files would be overwritten by merge:\n\ttwo\nPlease commit'
        p = SimpleNamespace(returncode=2, stderr=error)
        driver.refused(p, image, image, first, first, {})
        for change in ({'objects': {}}, {'repo/one': b''}, {driver.OUTPUT: (33188, b'resolved')},
                       {'repo/.git/MERGE_HEAD': b'tip'}, {'layer': (1, 12)}):
            with self.assertRaises((AssertionError, RuntimeError)):
                driver.refused(p, image, image | change, first, first, {})
        for end in (replace(first, logs=b''), replace(first, refs=refs | {b'HEAD': b'other'}),
                    replace(first, layers={'layer': (1, 12)})):
            with self.assertRaises(AssertionError):
                driver.refused(p, image, image | end.layers, first, end, {})
        for status, text in ((0, error), (128, error), (2, error.replace(b'two', b'one'))):
            with self.assertRaises(AssertionError):
                driver.refused(SimpleNamespace(returncode=status, stderr=text), image, image, first, first, {})

    def test_supplements_and_ordinary_verdicts_are_independent(self):
        opts = SimpleNamespace(upstream='git', fori='candidate', effects=['gc-full', 'merge-driver'],
                               io_errors=True, kind='sha256-reftable')
        with patch.dict(os.environ), patch.object(faults.subprocess, 'run') as run, \
                patch.object(io_errors, 'effects') as ordinary:
            for gc, driver_status, regular in ((1, 0, 0), (0, 1, 0), (0, 0, 1), (0, 0, 0)):
                run.reset_mock()
                ordinary.reset_mock()
                run.side_effect = [SimpleNamespace(returncode=status) for status in (gc, driver_status)]
                ordinary.return_value = regular
                self.assertEqual(faults.effects(opts), gc or driver_status or regular)
                self.assertEqual([c.args[0][2].name for c in run.call_args_list], ['gc_recovery.py', 'driver_recovery.py'])
                ordinary.assert_called_once_with(opts, faults.effect_trial)
            opts.fori = opts.upstream
            run.reset_mock()
            faults.effects(opts)
            run.assert_not_called()
