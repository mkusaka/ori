"""A published rewrite needs both the original backup and a verified maintenance path."""
import errno
from pathlib import Path
from subprocess import CompletedProcess
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import io_errors
import overlap
import retry_tables as tables
import writers


class FilterTables(unittest.TestCase):
    def test_full_trace_checks_global_and_per_leaf_ordinals(self):
        events = list(tables.filter_schedule())
        self.assertEqual(len(events), 27)
        self.assertEqual(events[-1], ('close', 10, '.git/reftable/tables.list.lock'))
        self.assertEqual(events[-4], ('close', 3, '.git/reftable/tmp'))
        for i, (op, n, path) in enumerate(events):
            with self.subTest(i=i), self.assertRaisesRegex(RuntimeError, 'wrong paired'):
                tables.filter_phases(events[:i]+[(op, n+1, path)]+events[i+1:])

    def test_exact_hit_with_wrong_prefix_is_not_the_same_failure(self):
        schedule = tables.filter_schedule()
        for event, phase in schedule.items():
            op, nth, path = event
            local = io_errors.unordered_leaf(op, path)
            site = (*event, errno.EIO)
            prefix = [e for e in schedule if e[0] == op and (not local or e[2] == path)][:nth]
            self.assertEqual(prefix[-1], event)
            tables.filter_prefix(site, phase, prefix)
            with self.assertRaisesRegex(RuntimeError, 'shifted filter fault'):
                tables.filter_prefix(site, 'other', prefix)
            if nth > 1:
                with self.assertRaisesRegex(RuntimeError, 'shifted filter fault'):
                    tables.filter_prefix(site, phase, [(op, 1, 'other')]+prefix[1:])
            if op == 'write':
                with self.assertRaisesRegex(RuntimeError, 'shifted filter fault'):
                    tables.filter_prefix(site, phase, prefix+[event])

    def test_maintenance_may_only_replace_the_compacted_prefix(self):
        stack = Path('.git/reftable')
        manifest = stack/'tables.list'
        def image(names):
            result = {manifest: (1, 2, 0o100644, 1, ''.join(n+'\n' for n in names).encode()),
                      Path('.git/index'): (1, 3, 0o100644, 1, b'index')}
            for name in names:
                result[stack/name] = (1, int(name), 0o100444, 1, name.encode())
            return result

        old = image(['14', '55'])
        pending = image(['14', '55', '66', '77'])
        clean = image(['16', '77'])
        for a, b, phase in [(old, old, 'rewrite'), (old, pending, 'compact'), (old, clean, 'guard'),
                            (pending, clean, 'maintenance'), (clean, clean, 'maintenance')]:
            tables.filter_preserved(a, b, phase)
            for path in a.keys() & b.keys():
                if path == manifest and a != b:
                    continue
                changed = b | {path: (1, 999, *b[path][2:])}
                with self.subTest(phase=phase, path=path), self.assertRaises(RuntimeError):
                    tables.filter_preserved(a, changed, phase)
        with self.assertRaisesRegex(RuntimeError, 'replaced filter inputs'):
            tables.filter_preserved(old, image(['41', '55', '66', '77']), 'compact')
        with self.assertRaisesRegex(RuntimeError, 'filter backup'):
            tables.filter_preserved(pending, image(['16', '78']), 'maintenance')

    def test_preparation_failure_needs_the_injected_errno_and_no_output(self):
        with TemporaryDirectory() as td:
            repo = SimpleNamespace(root=Path(td))
            initial = {'references': {b'refs/heads/topic': (b'', b'old'), b'HEAD': (b'', b'new')}}
            event = next(iter(tables.filter_schedule()))
            site = (*event, errno.ENOSPC)
            with patch.object(writers, 'check_listed_tables'), patch.object(writers, 'retry_state', return_value=initial):
                for error, out in [(errno.EIO, b''), (errno.ENOSPC, b'other')]:
                    result = CompletedProcess([], 128, out, f'fatal: error (os error {error})\n'.encode())
                    with self.assertRaisesRegex(RuntimeError, 'unexpected filter failure'):
                        tables.check_filter(repo, initial, {}, 'sha1', result, site, 'rewrite', [event], {})

    def test_published_backup_requires_exact_refusal_and_identical_files(self):
        with TemporaryDirectory() as td:
            repo = SimpleNamespace(root=Path(td))
            path = repo.root/'backup'
            path.write_bytes(b'original')
            source = io_errors.physical_tree(repo.root)
            before = {'references': {b'refs/original/refs/heads/topic': b'old'}}
            message = (b'Cannot create a new backup.\nA previous backup already exists in refs/original/\n'
                       b'Force overwriting the backup with -f\n')

            def verify(code, out, err):
                result = CompletedProcess([], code, out, err)
                return tables.check_filter_refusal(repo, before, before, 'sha1', result, source)

            with patch.object(writers, 'check_listed_tables'), patch.object(writers, 'retry_state', return_value=before):
                self.assertEqual(verify(1, b'', message), ('filter refusal', 1, []))
                for args in [(0, b'', b''), (1, b'other', message), (1, b'', message+b'fatal: other\n')]:
                    with self.assertRaisesRegex(RuntimeError, 'unexpected filter refusal'):
                        verify(*args)
                peer = path.with_name('replacement')
                peer.write_bytes(path.read_bytes())
                peer.replace(path)
                with self.assertRaisesRegex(RuntimeError, 'replaced files'):
                    verify(1, b'', message)

    @unittest.skipUnless(overlap.GIT.is_file(), 'requires the comparison Git')
    def test_no_work_maintenance_cannot_replace_a_member_with_identical_bytes(self):
        with TemporaryDirectory() as td:
            r = overlap.Repo(Path(td).resolve(), overlap.GIT, {}, True, algorithm='sha1')
            before = writers.retry_state(r, 'sha1')
            layers = tables.members(before)
            source = io_errors.physical_tree(r.root)
            args = r, 'sha1', before, layers, layers, overlap.GIT
            tables.maintenance_copy(*args, source=source, label='filter')
            compact = tables.compact_copy

            def replace(repo, root, exe):
                compact(repo, root, exe)
                manifest = root/'.git/reftable/tables.list'
                peer = manifest.with_name('replacement')
                peer.write_bytes(manifest.read_bytes())
                peer.chmod(manifest.stat().st_mode)
                peer.replace(manifest)

            with patch.object(tables, 'compact_copy', side_effect=replace), self.assertRaisesRegex(
                    RuntimeError, 'completed stack'):
                tables.maintenance_copy(*args, source=source, label='filter')
            self.assertEqual(io_errors.physical_tree(r.root), source)
