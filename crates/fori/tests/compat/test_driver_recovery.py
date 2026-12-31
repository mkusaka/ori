import errno
import hashlib
import os
import unittest
import zlib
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

    def test_ordinary_driver_inventory_must_match_both_clean_traces(self):
        lock = '.git/reftable/tables.list.lock'
        native = [('write', 17, '.git/reftable/tmp'), ('write', 18, lock), ('write', 19, lock)]
        git = [('write', 16, '.git/reftable/0x000000000001-0x00000000000b-#.temp'), ('write', 19, lock)]
        late = dict(zip(native, git + git[1:], strict=True))
        pairs = [(a+(errno.ENOSPC,), b+(errno.ENOSPC,)) for a, b in late.items()]
        baseline = {'references': {b'HEAD': b'main'}}
        reference = late_retry.State(baseline['references'], {'table': 1}, b'logs')
        full = [(site, None, True) for site in native]
        once = [(site, None, False) for site in native]

        def plan(rows=full, peers=late, clean=reference):
            return driver.ordinary_plan(native, git, rows+once, peers, baseline, clean)

        with patch.object(driver, 'schedule', return_value=pairs), \
                patch.object(driver.tables, 'members', return_value=reference.layers):
            self.assertEqual(plan(), dict(pairs))
            for rows in ([], full[:-1], full + full[-1:], full[::-1], once):
                with self.assertRaisesRegex(AssertionError, 'ordinary driver schedule'):
                    plan(rows)
            for peers in ({}, late | {native[0]: git[1]}, late | {native[1]: None}):
                with self.assertRaisesRegex(AssertionError, 'ordinary driver schedule'):
                    plan(peers=peers)
            for clean in (replace(reference, refs={}), replace(reference, layers={})):
                with self.assertRaisesRegex(AssertionError, 'uninterrupted driver'):
                    plan(clean=clean)

    def test_ordinary_driver_requires_two_fresh_cuts_and_exact_preimage_difference(self):
        site = ('write', 18, '.git/reftable/tables.list.lock', errno.ENOSPC)
        peer = ('write', 19, site[2], errno.ENOSPC)
        first = late_retry.State({b'HEAD': b'main'}, {'table': 1}, b'logs')
        changed = ('lost clean merge preimage', site, 'changed')
        calls = []

        def run(native=(changed,), git=(), outcome=first):
            def trial(opts, writer, *, io_site, full, oracle, diagnostics, baseline, compacting, driver_trace):
                self.assertEqual(writer, 'merge-driver')
                self.assertTrue(full and compacting)
                calls.append((io_site, oracle, driver_trace))
                diagnostics.extend(git if oracle else native)
                return outcome if oracle else first
            driver.ordinary(None, trial, site, peer, {}, 'native-trace', 'git-trace')

        run()
        self.assertEqual(calls, [(site, False, 'native-trace'), (peer, True, 'git-trace')])
        for damage in ((), (changed, changed), (('lost clean merge preimage', peer, 'changed'),),
                       (('lost clean merge preimage', site, 'missing'),)):
            with self.assertRaisesRegex(AssertionError, 'missing driver evidence'):
                run(native=damage)
        with self.assertRaisesRegex(AssertionError, 'missing driver evidence'):
            run(git=(changed,))
        with self.assertRaisesRegex(AssertionError, 'missing driver evidence'):
            run(outcome=(128, None))
        for damaged in (replace(first, refs={}), replace(first, layers={}), replace(first, logs=b'')):
            with self.assertRaisesRegex(AssertionError, 'different interrupted driver'):
                run(outcome=damaged)

    def test_publication_sequence_and_surviving_generations(self):
        with TemporaryDirectory() as td:
            root = Path(td).resolve()/'repo'
            folder = root/'.git/reftable'
            folder.mkdir(parents=True)
            manifest = folder/'tables.list'
            receipts = root.parent/'receipts'
            receipts.mkdir()

            def table(lo, hi):
                return folder/f'0x{lo:012x}-0x{hi:012x}-deadbeef.ref'

            orig, auto = table(10, 10), table(11, 11)
            merged, update, compacted = table(1, 11), table(12, 12), table(1, 12)
            appends = [orig, manifest, auto, manifest]
            split = [table(1, 8), table(9, 9), orig, auto]
            for exe, operation in ((driver.GIT, 'rename'), ('native', 'link')):
                for action, steps, live in [('append', appends, split),
                                            ('rewrite', appends+[merged, manifest], [merged]),
                                            ('compact-all', [update, manifest, compacted, manifest], [compacted]),
                                            ('unchanged', [], split)]:
                    manifest.write_text(''.join(p.name+'\n' for p in live))
                    for p in live:
                        p.write_bytes(b'member')
                    for i, p in enumerate(steps):
                        op = 'rename' if p == manifest else operation
                        if p in live or i == len(steps)-1:
                            info = p.stat()
                            dev, ino = info.st_dev, info.st_ino
                        else:
                            dev, ino = 1, i+1
                        (receipts/f'{i}-{op}-{dev}-{ino}').symlink_to(p)

                    def verify(site=None):
                        driver.check_publications(receipts, root, exe, action, site)

                    verify()
                    extra = receipts/f'{len(steps)}-rename-1-10'
                    extra.symlink_to(merged)
                    with self.assertRaisesRegex(RuntimeError, 'incomplete driver publication'):
                        verify()
                    if action == 'append':
                        site = 'write', 19, '.git/reftable/tables.list.lock', errno.ENOSPC
                        if exe == driver.GIT:
                            verify(site)
                            extra.unlink()
                            extra.symlink_to(compacted)
                            with self.assertRaisesRegex(RuntimeError, 'publication order'):
                                verify(site)
                        else:
                            with self.assertRaisesRegex(RuntimeError, 'incomplete driver publication'):
                                verify(site)
                    extra.unlink()
                    for i, row in enumerate(sorted(receipts.iterdir())):
                        target = Path(os.readlink(row))
                        row.unlink()
                        row.symlink_to(folder/'wrong.ref')
                        with self.subTest(action=action, row=i), self.assertRaisesRegex(RuntimeError, 'publication order'):
                            verify()
                        row.unlink()
                        row.symlink_to(target)
                        if target in live or i == len(steps)-1:
                            wrong = row.with_name(row.name+'0')
                            row.rename(wrong)
                            with self.assertRaisesRegex(RuntimeError, 'wrong installed driver generation'):
                                verify()
                            wrong.rename(row)
                    for row in receipts.iterdir():
                        row.unlink()

    def test_whole_stack_compaction_retires_even_the_last_input(self):
        with TemporaryDirectory() as td:
            root = Path(td)
            folder = root/'.git/reftable'
            folder.mkdir(parents=True)
            manifest = folder/'tables.list'
            members = [folder/f'0x{n:012x}-0x{n:012x}-deadbeef.ref' for n in range(8, 12)]
            for damage in ('retain', 'write', 'alias', 'none'):
                for p in members:
                    p.write_bytes(b'original')
                manifest.write_text(''.join(p.name+'\n' for p in members))
                before = io_errors.physical_tree(root)

                def compact():
                    with driver.tables.table_inputs(root, before, 'compact-all', 'driver'):
                        if damage == 'write':
                            members[-1].write_bytes(b'changed')
                        if damage == 'alias':
                            os.link(members[-1], root/'alias')
                        manifest.unlink()
                        for p in members:
                            if p != members[-1] or damage != 'retain':
                                p.unlink()

                if damage == 'none':
                    compact()
                else:
                    with self.subTest(damage=damage), self.assertRaisesRegex(RuntimeError, 'driver input retirement'):
                        compact()
                (root/'alias').unlink(missing_ok=True)

    def test_the_hit_alone_does_not_prove_the_driver_write_sequence(self):
        for git, n in ((True, 16), (True, 19), (False, 17), (False, 18), (False, 19)):
            paths = ['input']*n
            paths[8 if git else 3] = 'driver-output'
            paths[11] = 'two'
            paths[-1] = '.git/reftable/tables.list.lock'
            if git:
                paths[5:8] = ['.merge_file_'+s for s in ('XyZ123', '#', 'abcDEF')]
                if n == 16:
                    paths[-1] = '.git/reftable/0x000000000001-0x00000000000b-#.temp'
            elif n == 17:
                paths[-1] = '.git/reftable/tmp'
            clean = [('write', i, path) for i, path in enumerate(paths, 1)]
            site = (*clean[-1], errno.ENOSPC)
            events = clean.copy()
            if git:
                events[5] = ('write', 6, '.merge_file_abcdef')
                events += [('write', n+1, 'two'), ('write', n+2, 'two')]
            else:
                events.append(('write', n+1, '.git/index.lock'))
            driver.check_writes(clean, events, site, git)
            for i in range(len(events)):
                with self.subTest(git=git, n=n, i=i), self.assertRaises(AssertionError):
                    driver.check_writes(clean, events[:i]+[('write', i+1, 'other')]+events[i+1:], site, git)
            for rows in (events[:-1], events+events[-1:], events+[('close', 1, 'two')], events[1:]):
                with self.assertRaises(AssertionError):
                    driver.check_writes(clean, rows, site, git)
            with self.assertRaises(AssertionError):
                driver.check_writes(clean, events, (*site[:3], errno.EIO), git)

    def test_full_disk_diagnostics_bind_both_failures_to_their_targets(self):
        root = Path('repo')
        full = b"': "+os.strerror(errno.ENOSPC).encode()+b' (os error 28)\n'
        native = (b'warning: reference transaction was published; automatic reftable compaction failed; do not repeat the update\n'
                  b'hint: after correcting the error, run \'pack-refs --auto\' for stack "repo/.git/reftable"; '
                  b'verify other command outputs separately\n')
        table = b"error: cannot write reftable 'repo/.git/reftable/0x000000000001-0x00000000000b-01234567.ref"+full
        lock = b"error: cannot write tables.list 'repo/.git/reftable/tables.list.lock"+full
        index = b"fatal: cannot write index 'repo/.git/index.lock"+full
        git = (b"error: update_ref failed for ref 'AUTO_MERGE': reftable: transaction failure: I/O error\n"
               b'error: unable to write file two\nfatal: read-tree failed\n')
        for n, text in ((16, git), (17, native+table+index), (18, native+lock+index)):
            site = ('write', n, 'target', errno.ENOSPC)
            def verify(status=128, output=b'', error=text):
                p = SimpleNamespace(returncode=status, stdout=output, stderr=error)
                driver.check_failure(p, root, site, n == 16)
            verify()
            for args in [(0,), (128, b'extra'), (128, b'', text+b'fatal: other\n'), (128, b'', text[:-1]),
                         (128, b'', text.replace(b'two', b'one').replace(b'index.lock', b'other.lock')),
                         (128, b'', text.replace(b'AUTO_MERGE', b'HEAD').replace(b'000b-', b'000c-')
                          .replace(b'tables.list.lock', b'tables.list.new'))]:
                with self.subTest(n=n, args=args), self.assertRaises((AssertionError, RuntimeError)):
                    verify(*args)

    def test_retry_preserves_unrelated_generations_and_validates_new_loose_objects(self):
        for algorithm in ('sha1', 'sha256'):
            with TemporaryDirectory() as td:
                root = Path(td)
                old = root/'.git/objects/aa/old'
                config = root/'.git/config'
                manifest = root/'.git/reftable/tables.list'
                for path in (old, config, manifest):
                    path.parent.mkdir(parents=True, exist_ok=True)
                    path.write_bytes(b'old')
                inputs = io_errors.physical_tree(root)
                start = {driver.OUTPUT: (33188, b'resolved\n'), 'objects': {}}
                raw = b'blob 3\0new'
                oid = hashlib.new(algorithm, raw).hexdigest()
                new = root/'.git/objects'/oid[:2]/oid[2:]
                new.parent.mkdir(exist_ok=True)
                new.write_bytes(zlib.compress(raw))
                args = root, algorithm, inputs, start, {oid.encode(): (b'blob', b'new')}
                driver.driver_files(*args)
                for path in (old, config, manifest):
                    with TemporaryDirectory() as outside:
                        saved = Path(outside)/'saved'
                        path.rename(saved)
                        path.write_bytes(saved.read_bytes())
                        with self.assertRaisesRegex(RuntimeError, 'changed retained'):
                            driver.driver_files(*args)
                        saved.replace(path)
                os.link(new, root/'alias')
                with self.assertRaisesRegex(AssertionError, 'shared'):
                    driver.driver_files(*args)
                (root/'alias').unlink()
                new.write_bytes(new.read_bytes()+b'extra')
                with self.assertRaisesRegex(AssertionError, 'wrong saved'):
                    driver.driver_files(*args)

    @unittest.skipUnless(driver.GIT.is_file(), 'requires the comparison Git')
    def test_driver_prediction_matches_git_and_excludes_unrelated_objects(self):
        for algo in ('sha1', 'sha256'):
            with TemporaryDirectory() as td:
                r = driver.Repo(Path(td).resolve(), driver.GIT, {}, True, algorithm=algo)
                cmd, data = writers.prepare(r, driver.WRITER)
                r.git('branch keep-tip')
                initial = writers.retry_state(r, algo)
                objects, tree = driver.resolution(initial, algo)
                r.run(cmd, data).check_returncode()
                self.assertEqual(r.oid('AUTO_MERGE'), tree)
                self.assertEqual(writers.retry_state(r, algo)['objects'], objects)
                self.assertEqual(len(objects) - len(initial['objects']), 2)
                r.git('hash-object -w --stdin', b'unrelated')
                damaged = writers.retry_state(r, algo)
                with self.assertRaisesRegex(RuntimeError, 'wrong clean driver objects'):
                    driver.interrupted(r, algo, initial, damaged, r.oid(), None, {}, {})

    def test_interrupted_driver_only_appends_to_the_original_stack(self):
        with TemporaryDirectory() as td:
            root = Path(td)/'repo'
            stack = root/'.git/reftable'
            stack.mkdir(parents=True)
            manifest = stack/'tables.list'
            names = [f'0x{low:012x}-0x{high:012x}-1234abcd.ref' for low, high in ((1, 8), (9, 9), (10, 10), (11, 11))]
            for name in names[:2]:
                (stack/name).write_bytes(b'input')
            manifest.write_text(''.join(n+'\n' for n in names[:2]))
            for name in ('.git/config', '.git/index', 'one', 'two'):
                (root/name).write_bytes(b'input')
            original = io_errors.physical_tree(root)
            for name in names[2:]:
                (stack/name).write_bytes(b'new')
            text = ''.join(n+'\n' for n in names)
            manifest.write_text(text)
            (root/'two').write_bytes(b'resolved\n')
            args = root, 'sha1', original, {'objects': {}}, {}

            def verify():
                return driver.driver_files(*args, stopped=True)

            self.assertEqual(verify(), io_errors.physical_tree(root))
            for path in (stack/names[0], stack/names[1], root/'.git/config', root/'one'):
                saved = Path(td)/'saved'
                path.rename(saved)
                path.write_bytes(saved.read_bytes())
                with self.subTest(path=path), self.assertRaisesRegex(RuntimeError, 'changed retained'):
                    verify()
                saved.replace(path)
            for bad in (text.replace('1234abcd', '9876abcd', 1), text.rstrip(), text.replace('\n', '\r\n'),
                        text+names[0]+'\n', text.replace(names[-1], '../one')):
                manifest.write_text(bad)
                with self.subTest(text=bad), self.assertRaises((RuntimeError, AssertionError)):
                    verify()
            manifest.write_text(text)
            for path in (stack/names[-1], manifest, root/'.git/index', root/'two'):
                alias = Path(td)/'alias'
                os.link(path, alias)
                with self.subTest(path=path), self.assertRaisesRegex(AssertionError, 'shared driver'):
                    verify()
                alias.unlink()

    @unittest.skipUnless(driver.GIT.is_file(), 'requires the comparison Git')
    def test_retry_index_is_the_exact_file_from_the_dirty_merge(self):
        for algo in ('sha1', 'sha256'):
            with self.subTest(algo=algo), TemporaryDirectory() as td:
                r = driver.Repo(Path(td).resolve(), driver.GIT, {}, True, algorithm=algo)
                cmd, data = writers.prepare(r, driver.WRITER)
                r.git('branch keep-tip')
                (r.root/'two').write_bytes(b'resolved\n')
                initial = writers.retry_state(r, algo)
                files = io_errors.physical_tree(r.root)
                with driver.driver_inputs(r.root, files, retry=driver.GIT):
                    result = r.run(cmd, data)
                self.assertEqual((result.returncode, result.stdout, result.stderr), (2, b'', driver.REFUSAL))
                raw = (r.dot/'index').read_bytes()
                driver.check_retry_index(r.root, initial, algo, raw)
                parsed = driver.state.index(raw, r.root, algo)
                driver.refreshed_index(initial, {driver.INDEX: (0o100644, parsed)})
                width = hashlib.new(algo).digest_size
                stride = 72 if algo == 'sha1' else 80
                self.assertEqual(len(raw), 12 + stride*2 + 14 + width)
                padding = (12 + stride - 1, 12 + stride*2 - 1)
                # A valid checksum and the entire decoded view can both match
                # when an index writer leaves nonzero bytes after the NUL.
                for offset in (*padding, 12, 12 + stride, 12 + stride + 40, len(raw)-width-2):
                    damaged = bytearray(raw)
                    damaged[offset] ^= 1
                    damaged[-width:] = hashlib.new(algo, damaged[:-width]).digest()
                    if offset in padding:
                        self.assertEqual(driver.state.index(bytes(damaged), r.root, algo), parsed)
                    with self.subTest(offset=offset), self.assertRaisesRegex(AssertionError, 'wrong raw driver'):
                        driver.check_retry_index(r.root, initial, algo, damaged)
                for bad in (raw[:-1], raw + b'\0', raw[:-width] + bytes(width)):
                    with self.assertRaisesRegex(AssertionError, 'wrong raw driver'):
                        driver.check_retry_index(r.root, initial, algo, bad)

    def test_only_git_restores_the_dirty_output_during_refusal(self):
        with TemporaryDirectory() as td:
            root = Path(td)/'repo'
            (root/'.git/info').mkdir(parents=True)
            index, output = root/'.git/index', root/'two'
            index.write_bytes(b'index')
            output.write_bytes(b'resolved\n')
            native = Path('candidate')

            def replace(path):
                other = root/'new'
                other.write_bytes(path.read_bytes())
                other.chmod(path.stat().st_mode)
                other.replace(path)

            def exercise(exe, *, swap, update=True):
                inputs = io_errors.physical_tree(root)
                with driver.driver_inputs(root, inputs, retry=exe):
                    if swap:
                        replace(output)
                    if update:
                        replace(index)

            for data in (b'resolved\n', b''):
                output.write_bytes(data)
                for exe, swap in ((native, False), (driver.GIT, True), (None, True)):
                    exercise(exe, swap=swap)
                    with self.subTest(exe=exe, data=data), self.assertRaisesRegex(AssertionError, 'output generation'):
                        exercise(exe, swap=not swap)
                with self.assertRaisesRegex(AssertionError, 'index in place'):
                    exercise(native, swap=False, update=False)

    def test_replacement_does_not_hide_edits_to_previous_files(self):
        for name in ('.git/index', 'two'):
            for damage in ('write', 'alias', 'mode', 'before', 'unrelated'):
                with self.subTest(name=name, damage=damage), TemporaryDirectory() as td:
                    root = Path(td)/'repo'
                    (root/'.git/info').mkdir(parents=True)
                    for item in ('.git/index', 'two', 'one'):
                        (root/item).write_bytes(b'original')
                    original = io_errors.physical_tree(root)
                    target = root/name
                    if damage == 'before':
                        target.rename(root/'saved')
                        target.write_bytes(b'original')
                    if damage == 'unrelated':
                        (root/'one').write_bytes(b'changed')
                    reason = {'write': 'modified prior', 'alias': 'aliased prior', 'mode': 'wrong installed',
                              'before': 'wrong driver input', 'unrelated': 'changed driver files'}[damage]
                    with self.assertRaisesRegex((AssertionError, RuntimeError), reason):
                        with driver.driver_inputs(root, original):
                            if damage in ('before', 'unrelated'):
                                self.fail('ran command with changed input')
                            if damage == 'write':
                                target.write_bytes(b'overwritten')
                            if damage == 'alias':
                                os.link(target, root/'alias')
                            for item in (root/'.git/index', root/'two'):
                                other = root/'replacement'
                                other.write_bytes(b'original')
                                other.chmod(item.stat().st_mode)
                                other.replace(item)
                            if damage == 'mode':
                                target.chmod(target.stat().st_mode ^ 0o100)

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

    def test_ordinary_trial_borrows_but_never_recreates_or_removes_the_lock(self):
        with TemporaryDirectory() as td:
            root = Path(td)
            lock = root/'.git/info/exclude.lock'
            lock.parent.mkdir(parents=True)
            with self.assertRaises(FileNotFoundError), driver.peer_lock(root, existing=True):
                self.fail('created missing ordinary lock')
            lock.write_bytes(b'held')
            before = lock.stat()
            with driver.peer_lock(root, existing=True):
                self.assertTrue(os.path.samestat(before, lock.stat()))
            self.assertTrue(os.path.samestat(before, lock.stat()))
            with self.assertRaisesRegex(AssertionError, 'foreign lock'):
                with driver.peer_lock(root, existing=True):
                    lock.unlink()
                    lock.write_bytes(b'held')
            self.assertEqual(lock.read_bytes(), b'held')
            self.assertFalse(os.path.samestat(before, lock.stat()))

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
                objects, tree = driver.saved_objects(r, source, before, 'sha1')
                self.assertEqual(objects[tree][0], b'tree')
                added = sorted(value[0] for key, value in objects.items() if key not in before['objects'])
                self.assertEqual(added, [b'blob', b'commit', b'commit', b'tree'])
                self.assertEqual(io_errors.physical_tree(r.root), source)
                with self.assertRaisesRegex(AssertionError, 'wrong saved driver tree'):
                    driver.saved_objects(r, source, before | {driver.OUTPUT: (33188, b'wrong')}, 'sha1')
                with self.assertRaisesRegex(RuntimeError, 'changed or reused driver'):
                    driver.saved_objects(r, {}, before, 'sha1')
                self.assertEqual(io_errors.physical_tree(r.root), source)

    @unittest.skipUnless(driver.GIT.is_file(), 'requires the comparison Git')
    def test_save_state_control_rejects_equal_replacements_and_dirty_entry_edits(self):
        with TemporaryDirectory() as td:
            r = driver.Repo(Path(td).resolve(), driver.GIT, {}, True, algorithm='sha256')
            writers.prepare(r, driver.WRITER)
            (r.root/'two').write_bytes(b'resolved\n')
            source = io_errors.physical_tree(r.root)
            before = writers.retry_state(r, 'sha256')
            git = r.git

            def change(cmd, *args, **kwargs):
                result = git(cmd, *args, **kwargs)
                if cmd == 'stash create':
                    target = kwargs['cwd']/name
                    if name == '.git/index':
                        raw = bytearray(target.read_bytes())
                        raw[12+80] ^= 1
                        raw[-32:] = hashlib.sha256(raw[:-32]).digest()
                        target.write_bytes(raw)
                    else:
                        peer = target.with_name('peer')
                        peer.write_bytes(target.read_bytes())
                        peer.chmod(target.stat().st_mode)
                        peer.replace(target)
                return result

            with patch.object(r, 'git', side_effect=change):
                for name in ('two', '.git/config', '.git/index'):
                    with self.subTest(name=name), self.assertRaisesRegex((AssertionError, RuntimeError), 'driver save-state'):
                        driver.saved_objects(r, source, before, 'sha256')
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

    @unittest.skipUnless(driver.GIT.is_file(), 'requires the comparison Git')
    def test_maintenance_preserves_generations_through_final_reads(self):
        with TemporaryDirectory() as td:
            r = driver.Repo(Path(td).resolve(), driver.GIT, {}, True, algorithm='sha1')
            before = writers.retry_state(r, 'sha1')
            layers = driver.tables.members(before)
            source = io_errors.physical_tree(r.root)
            args = r, 'sha1', before, layers, layers, driver.GIT
            compact = driver.tables.compact_copy
            git = r.git

            def replace_file(root, name):
                path = root/name
                other = root/'other'
                other.write_bytes(path.read_bytes())
                other.chmod(path.stat().st_mode)
                other.replace(path)

            def replace_after_compaction(repo, root, exe):
                compact(repo, root, exe)
                replace_file(root, name)

            for name in ('.git/config', 'two', '.git/index', '.git/reftable/tables.list'):
                with self.subTest(name=name), patch.object(driver.tables, 'compact_copy', replace_after_compaction), \
                        self.assertRaisesRegex(RuntimeError, 'maintenance replaced retained'):
                    driver.tables.maintenance_copy(*args, source=source)

            def replace_after_fsck(cmd, **kwargs):
                result = git(cmd, **kwargs)
                if cmd == 'fsck --full --strict':
                    replace_file(kwargs['cwd'], '.git/config')
                return result

            with patch.object(r, 'git', replace_after_fsck), self.assertRaisesRegex(RuntimeError, 'during inspection'):
                driver.tables.maintenance_copy(*args, source=source)
            self.assertEqual(io_errors.physical_tree(r.root), source)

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
