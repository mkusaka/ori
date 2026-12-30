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
import writers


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

    def test_shared_driver_output_and_lock_are_not_private(self):
        with TemporaryDirectory() as td:
            root = Path(td)
            (root/'.git/info').mkdir(parents=True)
            path = root/'two'
            path.write_bytes(b'resolved\n')
            driver.check_output(root)
            os.link(path, root/'other')
            with self.assertRaisesRegex(AssertionError, 'non-private'):
                driver.check_output(root)
            lock = root/'.git/info/exclude.lock'
            with self.assertRaisesRegex(AssertionError, 'foreign lock'):
                with driver.peer_lock(root):
                    os.link(lock, root/'alias')
            self.assertTrue(lock.samefile(root/'alias'))

    @unittest.skipUnless(driver.GIT.is_file(), 'requires the comparison Git')
    def test_save_state_control_is_independent_of_the_retry(self):
        with TemporaryDirectory() as td:
            r = driver.Repo(Path(td).resolve(), driver.GIT, {}, True, algorithm='sha1')
            writers.prepare(r, driver.WRITER)
            for output in (b'', b'resolved\n'):
                (r.root/'two').write_bytes(output)
                source = io_errors.physical_tree(r.root)
                before = writers.retry_state(r, 'sha1')
                objects, tree = driver.saved_objects(r, source, before)
                self.assertEqual(objects[tree][0], b'tree')
                added = sorted(value[0] for key, value in objects.items() if key not in before['objects'])
                self.assertEqual(added, [b'blob', b'commit', b'commit', b'tree'])
                self.assertEqual(io_errors.physical_tree(r.root), source)
                with self.assertRaisesRegex(AssertionError, 'wrong saved driver tree'):
                    driver.saved_objects(r, source, before | {driver.OUTPUT: (33188, b'wrong')})
                with self.assertRaisesRegex(RuntimeError, 'changed or reused driver'):
                    driver.saved_objects(r, {}, before)
                self.assertEqual(io_errors.physical_tree(r.root), source)

    @unittest.skipUnless(driver.GIT.is_file(), 'requires the comparison Git')
    def test_driver_maintenance_validates_the_copy_and_the_untouched_source(self):
        with TemporaryDirectory() as td:
            r = driver.Repo(Path(td).resolve(), driver.GIT, {}, True, algorithm='sha1')
            before = writers.retry_state(r, 'sha1')
            layers = driver.tables.members(before)
            source = io_errors.physical_tree(r.root)
            args = r, 'sha1', before, layers, layers, driver.GIT
            compact = driver.tables.compact_copy
            with patch.object(driver.tables, 'compact_copy') as run:
                with self.assertRaisesRegex(RuntimeError, 'changed or reused driver recovery input'):
                    driver.tables.maintenance_copy(*args, source={})
                run.assert_not_called()

            def replace_source(repo, root, exe):
                compact(repo, root, exe)
                peer = repo.root/'peer'
                peer.write_bytes((repo.root/'two').read_bytes())
                peer.replace(repo.root/'two')

            with patch.object(driver.tables, 'compact_copy', side_effect=replace_source):
                with self.assertRaisesRegex(RuntimeError, 'maintenance changed driver source'):
                    driver.tables.maintenance_copy(*args, source=source)

    def test_retry_cannot_hide_damage(self):
        refs = {b'HEAD': b'tip', b'AUTO_MERGE': (b'', b'tree', b'')}
        first = late_retry.State(refs, {'layer': (1, 11)}, b'log')
        tree = ('extension', 156, b'TREE')
        old = {'version': 2, 'checksum': True, 0: {'path': b'one', 'stat': ('stale',)*8},
               1: {'path': b'two', 'flags': (3, None)}, tree: b'prior'}
        new = old | {0: old[0] | {'stat': ('match',)*8},
                     1: old[1] | {'metadata': (0, 0, 0), 'stat': ('zero',)*4 + ('match',) + ('zero',)*3},
                     tree: (((b'', -1, 0, ''),), b'\0-1 0\n')}
        image = {'references': refs, 'objects': {b'tip': b'commit'}, **first.layers,
                 driver.OUTPUT: (33188, b'resolved\n'), driver.INDEX: (33188, old), 'repo/one': b'one'}
        objects = image['objects'] | {b'saved': b'commit'}
        saved = objects, b'tree'
        result = image | {driver.INDEX: (33188, new), 'objects': objects}
        error = (b'error: Your local changes to the following files would be overwritten by merge:\n\ttwo\n'
                 b'Please commit your changes or stash them before you merge.\nAborting\nMerge with strategy ort failed.\n')
        p = SimpleNamespace(returncode=2, stderr=error, stdout=b'')
        driver.refused(p, image, result, first, first, {}, saved)
        for change in ({'objects': {}}, {'repo/one': b''}, {driver.OUTPUT: (33188, b'resolved')},
                       {'objects': objects | {b'extra': b'blob'}}, {'objects': image['objects']},
                       {'repo/.git/MERGE_HEAD': b'tip'}, {'layer': (1, 12)}):
            with self.assertRaises((AssertionError, RuntimeError)):
                driver.refused(p, image, result | change, first, first, {}, saved)
        for change in ({'version': 3}, {'checksum': False}, {tree: b'prior'}, {0: old[0]},
                       {1: new[1] | {'flags': (32771, None)}}, {1: new[1] | {'metadata': (0, 0, 5)}},
                       {1: new[1] | {'stat': ('match',)*8}}, {('extension', 180, b'other'): b''}):
            with self.subTest(change=change), self.assertRaisesRegex(AssertionError, 'wrong driver retry index'):
                driver.refused(p, image, result | {driver.INDEX: (33188, new | change)}, first, first, {}, saved)
        with self.assertRaisesRegex(AssertionError, 'wrong driver retry tree'):
            driver.refused(p, image, result, first, first, {}, (objects, b'other'))
        for end in (replace(first, logs=b''), replace(first, refs=refs | {b'HEAD': b'other'}),
                    replace(first, layers={'layer': (1, 12)})):
            with self.assertRaises(AssertionError):
                driver.refused(p, image, result | end.layers, first, end, {}, saved)
        for status, text, out in ((0, error, b''), (128, error, b''), (2, error.replace(b'two', b'one'), b''),
                                  (2, error+b'fatal: disk error\n', b''), (2, error[:-1], b''), (2, error, b'other')):
            with self.assertRaisesRegex(AssertionError, 'driver refusal'):
                driver.refused(SimpleNamespace(returncode=status, stderr=text, stdout=out),
                               image, result, first, first, {}, saved)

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
