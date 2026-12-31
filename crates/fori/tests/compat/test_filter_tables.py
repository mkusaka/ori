"""A published rewrite needs both the original backup and a verified maintenance path."""
import errno
import os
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

    def test_published_cuts_require_the_platform_peer_or_an_exact_unmapped_site(self):
        from collections import Counter
        for platform, write, close in [('darwin', 13, 7), ('linux', 17, 23)]:
            counts = Counter()
            with patch('sys.platform', platform):
                for event, phase in tables.filter_schedule().items():
                    op, n, path = event
                    trials = [(False, errno.ENOSPC), (False, errno.EIO)]
                    if op == 'write':
                        trials.append((True, errno.ENOSPC))
                    for full, error in trials:
                        site = *event, error
                        if phase == 'rewrite':
                            with self.assertRaisesRegex(RuntimeError, 'unexpected published'):
                                tables.filter_peer(site, full, phase)
                            continue
                        peer = tables.filter_peer(site, full, phase)
                        if (op, n) in [('write', 8), ('close', 3), ('link', 3), ('close', 10)]:
                            self.assertIsNone(peer)
                            counts[phase] += 1
                        else:
                            ordinal = {'write': write, 'rename': 5, 'close': {1: 1, 7: close, 8: close+2}.get(n)}[op]
                            self.assertEqual(peer, (op, ordinal, path, error))
                            counts['mapped'] += 1
                        for wrong, persistent in [(('write', n, 'wrong', error), full),
                                                  ((*event, errno.EIO), True), ((*event, errno.EACCES), False)]:
                            with self.assertRaisesRegex(RuntimeError, 'unexpected published'):
                                tables.filter_peer(wrong, persistent, phase)
                        if op != 'write':
                            with self.assertRaisesRegex(RuntimeError, 'unexpected published'):
                                tables.filter_peer((*event, errno.ENOSPC), True, phase)
            self.assertEqual(counts, {'mapped': 24, 'compact': 7, 'guard': 2})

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

    def test_retired_manifest_and_members_must_not_be_damaged(self):
        def trial(root, action, retire, damage=None, slot=None):
            folder = root/'.git/reftable'
            folder.mkdir(parents=True)
            manifest = folder/'tables.list'
            ends = (4, 5, 6, 7) if action == 'maintenance' else (4, 5)
            paths = [manifest]
            for n in ends:
                low = 1 if n == 4 else n
                member = folder/f'0x{low:012x}-0x{n:012x}-12345678.ref'
                member.write_bytes(f'member {n}'.encode())
                paths.append(member)
            manifest.write_text(''.join(path.name+'\n' for path in paths[1:]))
            source = io_errors.physical_tree(root)
            with tables.table_inputs(root, source, action):
                if damage == 'alias':
                    os.link(paths[slot], root/'extra')
                if damage == 'write':
                    paths[slot].write_bytes(b'damaged')
                if damage == 'mode':
                    paths[slot].chmod(paths[slot].stat().st_mode ^ 0o100)
                if damage == 'replace':
                    other = root/'other'
                    other.write_bytes(paths[slot].read_bytes())
                    other.replace(paths[slot])
                for path in paths[:retire]:
                    if damage != 'keep' or path != paths[slot]:
                        path.unlink()

        for action, retire in [('unchanged', 0), ('append', 1), ('rewrite', 3), ('maintenance', 4)]:
            with TemporaryDirectory() as td:
                trial(Path(td), action, retire)
            for slot in range(5 if action == 'maintenance' else 3):
                for damage in ('alias', 'write', 'mode', 'keep' if slot < retire else 'replace'):
                    with self.subTest(action=action, slot=slot, damage=damage), TemporaryDirectory() as td:
                        with self.assertRaisesRegex(RuntimeError, 'wrong filter input retirement'):
                            trial(Path(td), action, retire, damage, slot)

    def test_refuse_changed_or_unbounded_inputs_before_starting_filter(self):
        with TemporaryDirectory() as td:
            root = Path(td)
            folder = root/'.git/reftable'
            folder.mkdir(parents=True)
            manifest = folder/'tables.list'
            names = [f'0x{n:012x}-0x{n:012x}-12345678.ref' for n in range(5)]
            for rows in (names, names[:1], names[:1]*2, [names[0], '../other']):
                manifest.write_text(''.join(row+'\n' for row in rows))
                with self.assertRaisesRegex(RuntimeError, 'unexpected filter input manifest'):
                    with tables.table_inputs(root, io_errors.physical_tree(root), 'unchanged'):
                        self.fail('started with wrong inputs')
            manifest.write_text(''.join(row+'\n' for row in names[:2]))
            for name in names[:2]:
                (folder/name).write_bytes(b'table')
            original = io_errors.physical_tree(root)
            other = root/'peer'
            other.write_bytes(b'table')
            other.replace(folder/names[1])
            with self.assertRaisesRegex(RuntimeError, 'changed filter input before command'):
                with tables.table_inputs(root, original, 'rewrite'):
                    self.fail('used a replacement member')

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
        for path, entry in clean.items():
            if path.parent == stack:
                alias = clean | {path: (*entry[:3], 2, entry[-1])}
                with self.assertRaisesRegex(RuntimeError, 'shared filter'):
                    tables.filter_preserved(old, alias, 'guard')
        with self.assertRaisesRegex(RuntimeError, 'replaced filter inputs'):
            tables.filter_preserved(old, image(['41', '55', '66', '77']), 'compact')
        with self.assertRaisesRegex(RuntimeError, 'filter backup'):
            tables.filter_preserved(pending, image(['16', '78']), 'maintenance')

    def test_each_failure_stops_before_the_selected_publication(self):
        folder = Path('.git/reftable')
        manifest = folder/'tables.list'
        a, b, rewrite, backup, merged = [folder/f'0x{lo:012x}-0x{hi:012x}-1234abcd.ref'
                                        for lo, hi in ((1, 4), (5, 5), (6, 6), (7, 7), (1, 6))]
        publications = [('link', rewrite), ('link', backup), ('rename', manifest), ('link', merged), ('rename', manifest)]
        # A link can succeed without its member ever appearing in a live list.
        counts = [0]*10 + [1, 1, 2] + [3]*12 + [4, 5]
        events = list(tables.filter_schedule())
        self.assertEqual(len(counts), len(events))
        for i, count in enumerate(counts+[5]):
            site = (*events[i], errno.EIO) if i < len(events) else None
            with self.subTest(site=site), TemporaryDirectory() as td:
                root = Path(td).resolve()/'repo'
                receipts = root.parent/'receipts'
                receipts.mkdir()
                for n, (op, name) in enumerate(publications[:count]):
                    (receipts/f'{n}-{op}-1-{n+10}').symlink_to(root/name)
                members = [a, b] if count < 3 else [merged, backup] if count == 5 else [a, b, rewrite, backup]
                raw = b''.join(os.fsencode(path.name)+b'\n' for path in members)
                installed = {manifest: (1, 14 if count == 5 else 12, 0o100644, 1, raw)}
                for n, (_, path) in enumerate(publications):
                    if path in members:
                        installed[path] = (1, n+10, 0o100444, 1, b'content')
                tables.filter_publications(receipts, root, installed, site)
                if count >= 3:
                    for path, entry in installed.items():
                        changed = installed | {path: (1, 99, *entry[2:])}
                        with self.assertRaisesRegex(RuntimeError, 'wrong installed filter generation'):
                            tables.filter_publications(receipts, root, changed, site)
                if count:
                    row = next(receipts.glob('0-link-*'))
                    row.unlink()
                    with self.assertRaisesRegex(RuntimeError, 'incomplete filter'):
                        tables.filter_publications(receipts, root, installed, site)
                    row.symlink_to(root/backup)
                    with self.assertRaisesRegex(RuntimeError, 'publication order'):
                        tables.filter_publications(receipts, root, installed, site)
                else:
                    (receipts/'0-link-1-10').symlink_to(root/rewrite)
                    with self.assertRaisesRegex(RuntimeError, 'incomplete filter'):
                        tables.filter_publications(receipts, root, installed, site)

    def test_refusal_permits_no_transient_publication(self):
        with TemporaryDirectory() as td:
            receipts = Path(td).resolve()
            root = receipts.parent/'repo'
            tables.filter_publications(receipts, root, {}, refused=True)
            (receipts/'0-rename-1-20').symlink_to(root/'.git/reftable/tables.list')
            with self.assertRaisesRegex(RuntimeError, 'incomplete filter'):
                tables.filter_publications(receipts, root, {}, refused=True)

    def test_compaction_receipts_bind_the_new_member_and_list_for_both_clients(self):
        with TemporaryDirectory() as td:
            root = Path(td).resolve()
            folder = root/'.git/reftable'
            folder.mkdir(parents=True)
            manifest = folder/'tables.list'
            merged = folder/'0x000000000001-0x000000000006-1234abcd.ref'
            repo = SimpleNamespace(env={}, upstream='git')

            def compact(child, checkout, exe):
                self.assertEqual(checkout, root)
                self.assertNotIn('OV_LINKED_PUBLICATIONS', repo.env)
                receipts = Path(child.env['OV_LINKED_PUBLICATIONS'])
                for n, (op, path) in enumerate(((operation, merged), ('rename', manifest))):
                    path.write_bytes(b'body' if n == 0 else os.fsencode(merged.name)+b'\nbackup\n')
                    meta = path.stat()
                    (receipts/f'{n}-{op}-{meta.st_dev}-{meta.st_ino}').symlink_to(path)
                if changed:
                    replacement = folder/'replacement'
                    replacement.write_bytes(changed.read_bytes())
                    replacement.replace(changed)

            with patch.object(tables, 'compact_copy', side_effect=compact):
                for exe, operation in [('git', 'rename'), ('native', 'link')]:
                    changed = None
                    tables.traced_maintenance(repo, root, exe, {}, True)
                    with self.assertRaisesRegex(RuntimeError, 'incomplete filter maintenance'):
                        tables.traced_maintenance(repo, root, exe, {}, False)
                    for changed in (manifest, merged):
                        with self.assertRaisesRegex(RuntimeError, 'wrong installed filter maintenance generation'):
                            tables.traced_maintenance(repo, root, exe, {}, True)

    def test_preparation_failure_needs_the_injected_errno_and_no_output(self):
        with TemporaryDirectory() as td:
            repo = SimpleNamespace(root=Path(td)/'repo', base=Path(td))
            repo.root.mkdir()
            receipts = repo.base/'receipts'
            receipts.mkdir()
            initial = {'references': {b'refs/heads/topic': (b'', b'old'), b'HEAD': (b'', b'new')}}
            event = list(tables.filter_schedule())[2]
            site = (*event, errno.ENOSPC)
            (repo.base/'io.log').write_bytes(b'write .git/reftable/tmp_fori_1_0'.ljust(1024, b'\0')
                                            +b'write .git/reftable/tmp_fori_1_1'.ljust(1024, b'\0')
                                            +b'write .git/reftable/tables.list.lock'.ljust(1024, b'\0'))
            with patch.object(writers, 'check_listed_tables'), patch.object(writers, 'retry_state', return_value=initial):
                for error, out in [(errno.EIO, b''), (errno.ENOSPC, b'other')]:
                    err = io_errors.file_error(b'write tables.list', repo.root/event[2], error)
                    result = CompletedProcess([], 128, out, b'fatal: '+err+b'\n')
                    with self.assertRaisesRegex(RuntimeError, 'wrong filter diagnostic'):
                        tables.check_filter(repo, initial, {}, 'sha1', result, site, 'rewrite',
                                            list(tables.filter_schedule())[:3], {}, receipts=receipts)

    def test_matching_close_diagnostic_for_a_different_member_is_not_a_lock_witness(self):
        with TemporaryDirectory() as td:
            r = SimpleNamespace(base=Path(td), root=Path(td)/'repo')
            event = list(tables.filter_schedule())[13]
            path = event[2].replace('#', 'aabbccdd')
            (r.base/'io.log').write_bytes(('close '+path).encode().ljust(1024, b'\0'))
            error = io_errors.file_error(b'close', r.root/path, errno.EIO)
            message = tables.compaction_notice(r.root)+b'fatal: '+error+b'\n'
            result = CompletedProcess([], 128, b'', message)
            other = r.root/path.replace('aabbccdd', '11223344').removesuffix('.lock')
            other.parent.mkdir(parents=True)
            other.touch()
            with (patch.object(tables, 'filter_publications'), patch.object(tables, 'filter_preserved'),
                  patch.object(writers, 'check_listed_tables'), patch.object(writers, 'retry_state'),
                  self.assertRaisesRegex(RuntimeError, 'lock did not protect a live member')):
                tables.check_filter(r, {}, {}, 'sha1', result, (*event, errno.EIO), 'compact', [event], {},
                                    receipts=r.base)

    def test_failed_table_write_identifies_the_intended_generation(self):
        root = Path('repo')
        path = '.git/reftable/tmp_fori_123_0'
        for nth, low, high in ((1, 6, 6), (2, 7, 7), (8, 1, 6)):
            phase = 'compact' if nth == 8 else 'rewrite'
            notice = tables.compaction_notice(root) if nth == 8 else b''
            name = f'0x{low:012x}-0x{high:012x}-1234abcd.ref'
            for error in (errno.EIO, errno.ENOSPC):
                site = 'write', nth, '.git/reftable/tmp', error
                fatal = (b"fatal: cannot write reftable 'repo/.git/reftable/"+name.encode()+b"': "
                         +os.strerror(error).encode()+f' (os error {error})\n'.encode())
                message = notice+fatal
                result = CompletedProcess([], 128, b'', message)
                tables.filter_error(root, result, site, phase, path)
                for bad in (message.replace(name.encode(), b'tmp_fori_123_0'),
                            message.replace(name.encode(), name.replace(f'0x{low:012x}', '0x000000000009').encode()),
                            message.replace(b'1234abcd', b'1234abc'), message.replace(b'write reftable', b'close'),
                            message.replace(b'repo/', b'other/'), message+fatal, b'warning: extra\n'+message,
                            fatal if notice else tables.compaction_notice(root)+fatal):
                    result.stderr = bad
                    with self.subTest(site=site, bad=bad), self.assertRaisesRegex(RuntimeError, 'wrong filter'):
                        tables.filter_error(root, result, site, phase, path)

    def test_random_leaf_and_compaction_warning_must_match_the_hit(self):
        root = Path('repo')
        for i in (7, 8, 9, 12, 13, 16, 22, 23, 24, 25, 26):
            event, phase = list(tables.filter_schedule().items())[i]
            op, _, path = event
            path = path.replace('#', '12345678').replace('/tmp', '/tmp_fori_1_2')
            site = *event, errno.EIO
            action = b'rename to' if op == 'rename' else op.encode()
            fatal = b'fatal: '+io_errors.file_error(action, root/path, errno.EIO)+b'\n'
            notice = b'' if phase == 'rewrite' else tables.compaction_notice(root)
            result = CompletedProcess([], 128, b'', notice+fatal)
            tables.filter_error(root, result, site, phase, path)
            for bad in (notice+fatal.replace(os.fsencode(path), os.fsencode(path+'.other')),
                        notice+fatal+fatal, fatal if notice else tables.compaction_notice(root)+fatal):
                result.stderr = bad
                with self.subTest(site=site), self.assertRaisesRegex(RuntimeError, 'wrong filter diagnostic'):
                    tables.filter_error(root, result, site, phase, path)

    @unittest.skipUnless(overlap.GIT.is_file(), 'requires the comparison Git')
    def test_input_predicts_the_git_rewrite_without_learning_from_the_result(self):
        with TemporaryDirectory() as td:
            r = overlap.Repo(Path(td).resolve(), overlap.GIT, {}, True, algorithm='sha1')
            cmd, data = writers.prepare(r, 'filter-branch')
            r.git('branch keep-tip')
            initial = writers.retry_state(r, 'sha1')
            pending, completed = tables.filter_images(initial)
            result = r.run(cmd, data)
            tables.filter_success(result, initial)
            actual = writers.retry_state(r, 'sha1')
            self.assertEqual(tables.members(completed), tables.members(actual))
            self.assertEqual(completed['references'], actual['references'])
            base, keep, rewrite, backup = tables.parts(pending)
            self.assertEqual([x['range'] for x in (base, keep, rewrite, backup)], [(1, 4), (5, 5), (6, 6), (7, 7)])
            self.assertEqual([base, keep], tables.parts(initial))
            merged, saved = tables.parts(actual)
            self.assertEqual(backup, saved)
            key = 'log', b'refs/heads/topic', 6
            self.assertEqual(rewrite[key], merged[key])
            self.assertEqual(rewrite[key][2:-1], keep['log', b'refs/heads/keep-tip', 5][2:-1])
            self.assertEqual(rewrite['ref', b'refs/heads/topic'][0], 0)
            self.assertEqual(merged['ref', b'refs/heads/topic'][0], 5)
            output = result.stdout
            rows, _, summary = output.partition(b'\n')
            prefixes = [row.split(b' (', 1)[0] for row in rows.split(b'\r')[1:]]

            def progress(samples):
                lines = [prefix+b' '+sample for prefix, sample in zip(prefixes, samples, strict=True)]
                return CompletedProcess([], 0, b'\r'+b'\r'.join(lines)+b'\n'+summary, b'')

            first = b'(1/3) (1 seconds passed, remaining 2 predicted)    '
            second = b'(2/3) (2 seconds passed, remaining 1 predicted)    '
            last = b'(3/3) (3 seconds passed, remaining 0 predicted)    '
            for samples in ((first, first, last), (first, second, second)):
                tables.filter_success(progress(samples), initial)
            for samples in ((first, second, first), (first, first.replace(b'1 seconds', b'2 seconds'), last)):
                with self.assertRaisesRegex(RuntimeError, 'unexpected successful filter progress'):
                    tables.filter_success(progress(samples), initial)
            for bad in (output.replace(b'seconds passed', b'error: failed'), output.replace(b'/3)', b'/4)'),
                        output.replace(b'    \r', b'\r'), output.replace(b'predicted', b'predicted!'),
                        output.replace(b'(1/3)', b'(2/3)'), output.replace(b'topic', b'main'), output.replace(r.a.encode(), r.b.encode()),
                        output+output, output.split(b'\n', 1)[1], b''):
                with self.assertRaisesRegex(RuntimeError, 'unexpected successful'):
                    tables.filter_success(CompletedProcess([], 0, bad, b''), initial)
            for code, error in [(1, b''), (0, b'warning: unexpected\n')]:
                with self.assertRaisesRegex(RuntimeError, 'unexpected successful'):
                    tables.filter_success(CompletedProcess([], code, output, error), initial)

    @unittest.skipUnless(overlap.GIT.is_file(), 'requires the comparison Git')
    def test_reject_a_damaged_clean_baseline_even_before_publication(self):
        with TemporaryDirectory() as td, TemporaryDirectory() as receipts:
            r = overlap.Repo(Path(td).resolve(), overlap.GIT, {}, True, algorithm='sha1')
            writers.prepare(r, 'filter-branch')
            r.git('branch keep-tip')
            initial = writers.retry_state(r, 'sha1')
            source = io_errors.physical_tree(r.root)
            _, clean = tables.filter_images(initial)
            events = list(tables.filter_schedule())[:1]
            site = (*events[0], errno.EIO)
            (r.base/'io.log').write_bytes(b'write .git/reftable/tmp_fori_123_0'.ljust(1024, b'\0'))
            member = r.dot/'reftable/0x000000000006-0x000000000006-1234abcd.ref'
            error = io_errors.file_error(b'write reftable', member, errno.EIO)
            result = CompletedProcess([], 128, b'', b'fatal: '+error+b'\n')

            def check(baseline):
                return tables.check_filter(r, initial, baseline, 'sha1', result, site, 'rewrite', events, source,
                                           receipts=Path(receipts))

            self.assertEqual(check(clean), (initial, source))
            merged, backup = tables.parts(clean)
            key = 'log', b'refs/heads/topic', 6
            wrong_actor = (*merged[key][:2], b'other', *merged[key][3:])
            missing = merged.copy()
            del missing['log', b'HEAD', 2]
            for damaged in (merged | {key: wrong_actor}, missing,
                            merged | {('ref', b'refs/heads/keep-tip'): (0, *merged['ref', b'refs/heads/keep-tip'][1:])}):
                with self.assertRaisesRegex(RuntimeError, 'wrong uninterrupted'):
                    check(clean | tables.assemble(initial, [damaged, backup]))
            with self.assertRaisesRegex(RuntimeError, 'wrong uninterrupted'):
                check(clean | {'repo/unrelated': (0o100644, b'peer')})

    @unittest.skipUnless(overlap.GIT.is_file(), 'requires the comparison Git')
    def test_git_rewrite_checks_the_complete_image_on_both_attempts(self):
        with TemporaryDirectory() as td:
            r = overlap.Repo(Path(td).resolve(), overlap.GIT, {}, True, algorithm='sha1')
            writers.prepare(r, 'filter-branch')
            r.git('branch keep-tip')
            initial = writers.retry_state(r, 'sha1')
            pending, clean = tables.filter_images(initial)
            expected = tables.git_filter_image(initial, clean)
            for bad in (clean | {'objects': {}}, clean | {'references': {}}, pending):
                with self.assertRaisesRegex(RuntimeError, 'different filter fixtures'):
                    tables.git_filter_image(initial, bad)
            r.git('update-index --refresh')
            with patch.dict(r.env, GIT_TEST_REFTABLE_AUTOCOMPACTION='0'):
                r.git(['update-ref', '-m', 'filter-branch: rewrite', 'refs/heads/topic', 'HEAD'])
            image = writers.retry_state(r, 'sha1')
            base, keep, rewrite = tables.parts(expected)
            refs = expected['references']
            self.assertEqual(refs[b'refs/heads/topic'][1], initial['references'][b'HEAD'][1])
            self.assertNotIn(b'refs/original/refs/heads/topic', refs)
            self.assertEqual(rewrite['range'], (6, 6))
            self.assertEqual(image, expected)
            damaged = [initial, pending, clean, image | {'objects': {}}, image | {'repo/untracked': (420, b'new')},
                       image | {'references': pending['references']}, image | {'repo/.git/index': (420, {})}]
            rewrite = rewrite.copy()
            del rewrite['log', b'refs/heads/topic', 6]
            damaged.append(image | tables.assemble(initial, [base, keep, rewrite]))
            for retry, code, message in [(False, 1, b'Could not rewrite refs/heads/topic\n'),
                                         (True, 0, b"WARNING: Ref 'refs/heads/topic' is unchanged\n")]:
                result = CompletedProcess([], code, b'', message)
                tables.check_git_filter(r, 'sha1', expected, result, retry=retry)
                for bad in (CompletedProcess([], 128, b'', message), CompletedProcess([], code, b'', b'')):
                    with self.assertRaisesRegex(RuntimeError, 'wrong Git filter result'):
                        tables.check_git_filter(r, 'sha1', expected, bad, retry=retry)
                for wrong in damaged:
                    with patch.object(writers, 'retry_state', return_value=wrong), self.assertRaisesRegex(
                            RuntimeError, 'wrong Git filter image'):
                        tables.check_git_filter(r, 'sha1', expected, result, retry=retry)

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

    def test_class_requires_unchanged_refusal_then_both_maintenance_results(self):
        repo = SimpleNamespace(upstream='comparison', exe='native')
        before = {tables.LIST: (420, b'pending')}
        clean = {tables.LIST: (420, b'compacted')}
        source = {'source': 'original'}
        trace = {'trace': 'enabled'}
        for fail_at in ('refusal', 'comparison', 'native', None):
            actions = []

            def record(action):
                actions.append(action)
                if action == fail_at:
                    raise RuntimeError('incomplete recovery')

            def refusal(*args):
                record('refusal')
                return 'filter refusal', 1, [tables.LIST]

            def recover(r, algorithm, image, original, compacted, exe, **kwargs):
                self.assertEqual((image, original, compacted), (before, before, clean))
                self.assertEqual(kwargs, dict(source=source, trace=trace, label='filter'))
                record(exe)

            with patch.object(tables, 'check_filter_refusal', refusal), patch.object(tables, 'maintenance_copy', recover):
                args = repo, before, clean, 'sha1', None, source, trace
                if fail_at:
                    with self.assertRaisesRegex(RuntimeError, 'incomplete recovery'):
                        tables.recover_filter(*args)
                else:
                    self.assertEqual(tables.recover_filter(*args), ('filter recovered', 'compact'))
            order = ['refusal', 'comparison', 'native']
            self.assertEqual(actions, order[:order.index(fail_at)+1] if fail_at else order)

    def test_maintenance_must_be_quiet_even_when_the_stack_matches(self):
        with TemporaryDirectory() as td:
            root = Path(td)
            for code, out, err in ((0, b'extra', b''), (0, b'', b'warning: failed'), (1, b'', b'')):
                def run(cmd, **kwargs):
                    self.assertEqual(cmd, 'pack-refs --auto')
                    return CompletedProcess([], code, out, err)
                with self.assertRaisesRegex(RuntimeError, 'maintenance failed'):
                    tables.compact_copy(SimpleNamespace(run=run), root, overlap.GIT)

    @unittest.skipUnless(overlap.GIT.is_file(), 'requires the comparison Git')
    def test_copy_inspection_cannot_substitute_an_input_before_maintenance(self):
        with TemporaryDirectory() as td:
            r = overlap.Repo(Path(td).resolve(), overlap.GIT, {}, True, algorithm='sha1')
            original = io_errors.physical_tree(r.root)
            read = writers.retry_state
            before = read(r, 'sha1')
            layers = tables.members(before)

            def substitute(repo, algorithm, base):
                result = read(repo, algorithm, base)
                path = base/'repo/.git/reftable/tables.list'
                other = base/'peer'
                other.write_bytes(path.read_bytes())
                other.chmod(path.stat().st_mode)
                other.replace(path)
                return result

            args = r, 'sha1', before, layers, layers, overlap.GIT
            with patch.object(tables.shutil, 'copytree') as copy:
                with self.assertRaisesRegex(RuntimeError, 'filter recovery input before copy'):
                    tables.maintenance_copy(*args, source={}, label='filter')
                copy.assert_not_called()
            with patch.object(writers, 'retry_state', substitute), patch.object(tables, 'compact_copy') as compact:
                with self.assertRaisesRegex(RuntimeError, 'changed filter copy before maintenance'):
                    tables.maintenance_copy(*args, source=original, label='filter')
                compact.assert_not_called()
            self.assertEqual(io_errors.physical_tree(r.root), original)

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
