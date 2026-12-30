"""A published staged commit has one cleanup guard, not two Git counterparts."""
from dataclasses import replace
import errno
import os
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import io_errors
import overlap
import late_retry as late
import retry_tables as tables
import writers


LOCK = late.LOCK
SITE = ('close', 6, LOCK, errno.EIO)
MEMBER = late.ROOT+'0x000000000009-0x000000000009-#'
DRAFT = late.ROOT+'0x00000000000a-0x00000000000a-#.temp'


class StagedCloses(unittest.TestCase):
    def setUp(self):
        first = ('close', 1, '.git/index.lock')
        publish = ('rename', 3, late.LIST)
        self.idle = ('close', 5, LOCK)
        self.native = [('write', 1, '.git/index.lock'), first, ('rename', 1, '.git/index'),
                       ('write', 2, '.git/COMMIT_EDITMSG.lock'), ('close', 2, '.git/COMMIT_EDITMSG.lock'),
                       ('rename', 2, '.git/COMMIT_EDITMSG'), ('write', 3, late.ROOT+'tmp'),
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

    def test_message_publication_must_precede_the_reference_transaction(self):
        for i, (op, n, path) in enumerate(self.native[:6]):
            for wrong in ((op, n+1, path), (op, n, path.removesuffix('.lock')+'.peer')):
                with self.subTest(i=i, wrong=wrong), self.assertRaisesRegex(RuntimeError, 'message publication'):
                    late.staged_closes(self.native[:i]+[wrong]+self.native[i+1:], False)
        for events in (self.native[:3]+[('close', 2, '.git/COMMIT_EDITMSG')]+self.native[6:],
                       self.native[:5]+self.native[6:]+self.native[5:6], self.native+self.native[3:6]):
            with self.assertRaisesRegex(RuntimeError, 'message publication'):
                late.staged_closes(events, False)

    def test_refused_retry_must_install_the_recorded_message_and_nothing_else(self):
        events = [('close', 1, '.git/index.lock'), ('write', 1, '.git/COMMIT_EDITMSG.lock'),
                  ('close', 2, '.git/COMMIT_EDITMSG.lock'), ('rename', 1, '.git/COMMIT_EDITMSG')]
        late.message_retry(events)
        for i in range(len(events)):
            with self.assertRaisesRegex(RuntimeError, 'message retry'):
                late.message_retry(events[:i]+events[i+1:])
        with TemporaryDirectory() as td:
            root = Path(td)/'repo'
            (root/'.git').mkdir(parents=True)
            path = root/late.MESSAGE
            path.write_bytes(b'three\n')
            receipt = root.parent/'receipt'
            before = io_errors.physical_tree(root)
            saved = root.parent/'saved'
            path.rename(saved)
            path.write_bytes(saved.read_bytes())
            stamp = path.stat()
            receipt.write_text(f'{stamp.st_dev}:{stamp.st_ino}')
            late.staged_unchanged(root, before, receipt)
            with self.assertRaisesRegex(RuntimeError, 'wrong staged message'):
                late.staged_unchanged(root, io_errors.physical_tree(root), receipt)
            path.write_bytes(b'peer\n')
            with self.assertRaisesRegex(RuntimeError, 'wrong staged message'):
                late.staged_unchanged(root, before, receipt)
            path.rename(root.parent/'installed')
            path.write_bytes(saved.read_bytes())
            with self.assertRaisesRegex(RuntimeError, 'wrong staged message'):
                late.staged_unchanged(root, before, receipt)

    def test_failure_cannot_publish_even_an_identical_message(self):
        with TemporaryDirectory() as td:
            root = Path(td)/'repo'
            (root/'.git').mkdir(parents=True)
            (root/'.git/index').write_bytes(b'index')
            path = root/late.MESSAGE
            path.write_bytes(b'old')
            old = io_errors.physical_tree(root)
            events = [('rename', 1, '.git/index'), ('rename', 2, late.MESSAGE)]
            site = (*events[-1], errno.EIO)
            fatal = b'fatal: '+io_errors.file_error(b'rename to', path, errno.EIO)+b'\n'
            result = SimpleNamespace(returncode=128, stdout=b'', stderr=fatal)
            late.message_failure(root, old, events, site, result)
            with self.assertRaisesRegex(RuntimeError, 'wrong commit message failure'):
                late.message_failure(root, old, events[1:], site, result)
            path.rename(root.parent/'prior')
            path.write_bytes(b'old')
            with self.assertRaisesRegex(RuntimeError, 'changed files'):
                late.message_failure(root, old, events, site, result)

    def test_identical_hit_after_a_shifted_close_is_not_evidence(self):
        prefix = late.staged_closes(self.native, False)[SITE[:3]]
        warning = (b"warning: AUTO_MERGE was already absent: cannot close 'repo/.git/reftable/tables.list.lock': "
                   +os.strerror(errno.EIO).encode()+b' (os error 5)\n')
        result = SimpleNamespace(returncode=0, stdout=b'', stderr=warning)
        late.staged_guard(Path('repo'), prefix, prefix, SITE, result)
        changed = prefix[:-2] + [('close', 5, '.git/index.lock'), prefix[-1]]
        with self.assertRaisesRegex(RuntimeError, 'shifted'):
            late.staged_guard(Path('repo'), changed, prefix, SITE, result)
        with self.assertRaisesRegex(RuntimeError, 'shifted'):
            late.staged_guard(Path('repo'), prefix+[prefix[-1]], prefix, SITE, result)
        for bad in (b'', warning.replace(LOCK.encode(), b'other'), warning+b'\nfatal: other error',
                    warning.replace(b'.lock', b'.lock.peer'), warning.replace(b'error 5', b'error 28'),
                    warning.replace(b'absent', b'present'), warning.replace(b'repo/', b'other/'), warning[:-1],
                    warning.replace(os.strerror(errno.EIO).encode(), b'')):
            result.stderr = bad
            with self.assertRaises(RuntimeError):
                late.staged_guard(Path('repo'), prefix, prefix, SITE, result)
        git = late.staged_closes(self.git, True)[self.git[-1]]
        for bad in (warning, b'\n'):
            result.stderr = bad
            with self.assertRaises(RuntimeError):
                late.staged_guard(Path('repo'), git, git, (*self.git[-1], errno.EIO), result, git=True)
        result.stderr = b''
        late.staged_guard(Path('repo'), git, git, (*self.git[-1], errno.EIO), result, git=True)

    def test_idle_compaction_requires_the_exact_head_warning(self):
        prefix = late.staged_closes(self.native, False)[self.idle]
        warning = b'warning: HEAD was updated to new (previously old); do not retry\n'
        notice = (b'warning: reference transaction was published; automatic reftable compaction failed; do not repeat the update\n'
                  b'hint: after correcting the error, run \'pack-refs --auto\' for stack "repo/.git/reftable"; '
                  b'verify other command outputs separately\n')
        fatal = b"fatal: cannot close 'repo/.git/reftable/tables.list.lock': "+os.strerror(errno.EIO).encode()+b' (os error 5)\n'
        full = notice+warning+fatal
        result = SimpleNamespace(returncode=128, stdout=b'', stderr=full)
        site = (*self.idle, errno.EIO)
        late.staged_guard(Path('repo'), prefix, prefix, site, result, idle=('old', 'new'))
        for bad in (notice+fatal, notice+warning+warning+fatal, full.replace(b'old', b'other'), warning,
                    full+fatal, warning+notice+fatal, full.replace(b'.lock', b'.lock.peer'),
                    full.replace(b'repo/', b'other/', 1), full.replace(b'error 5', b'error 28')):
            result.stderr = bad
            with self.assertRaises(RuntimeError):
                late.staged_guard(Path('repo'), prefix, prefix, site, result, idle=('old', 'new'))

    def test_clean_guard_ordinals_include_private_and_global_closes(self):
        for events, git in ((self.native, False), (self.git, True)):
            for i, (op, n, path) in enumerate(events):
                if op == 'close':
                    for change in ((op, n+1, path), (op, n, 'other')):
                        with self.subTest(git=git, i=i), self.assertRaises(RuntimeError):
                            late.staged_closes(events[:i]+[change]+events[i+1:], git)
            with self.assertRaises(RuntimeError):
                late.staged_closes(events+[('close', 7, '.git/index.lock')], git)

    def test_only_a_clean_nothing_to_commit_refusal_counts(self):
        message = b'On branch main\nnothing to commit, working tree clean\n'
        late.staged_refusal(SimpleNamespace(returncode=1, stdout=message, stderr=b''))
        for status, out, err in ((0, message, b''), (1, b'', b''), (1, message, b'error'), (128, message, b'')):
            with self.assertRaises(RuntimeError):
                late.staged_refusal(SimpleNamespace(returncode=status, stdout=out, stderr=err))

    @unittest.skipUnless(overlap.GIT.is_file(), 'requires the comparison Git')
    def test_publication_maintenance_and_refusal_keep_the_same_files(self):
        with TemporaryDirectory() as td:
            r = overlap.Repo(Path(td).resolve(), overlap.GIT, {}, True, algorithm='sha1')
            cmd, data = writers.prepare(r, 'commit-staged')
            r.git('branch keep-tip')
            original = io_errors.physical_tree(r.root)
            r.run(cmd, data).check_returncode()
            source = late.staged_publication(r.root, original)
            first = late.state(r, 'sha1')
            self.assertEqual(late.maintenance(r, 'sha1', first, staged=source), first)
            late.staged_refusal(r.run(cmd, data))
            late.staged_unchanged(r.root, source)
            manifest = Path(late.LIST)
            prior = manifest.parent/os.fsdecode(original[manifest][-1].splitlines()[0])
            added = manifest.parent/os.fsdecode(source[manifest][-1].splitlines()[-1])
            for path in (prior, Path('three'), Path('.git/config')):
                replaced = original | {path: (0, 0, *original[path][2:])}
                with self.assertRaisesRegex(RuntimeError, 'retained staged'):
                    late.staged_publication(r.root, replaced)
            with self.assertRaisesRegex(RuntimeError, 'retained staged'):
                late.staged_publication(r.root, original | {added: source[added]})
            bad = (*original[manifest][:-1], b'other.ref\n')
            with self.assertRaisesRegex(RuntimeError, 'retained staged'):
                late.staged_publication(r.root, original | {manifest: bad})
            for path in (prior, added, manifest, Path('.git/index'), Path('three')):
                alias = r.base/'alias'
                os.link(r.root/path, alias)
                with self.assertRaisesRegex(RuntimeError, 'retained staged'):
                    late.staged_publication(r.root, original)
                alias.unlink()
                live = r.root/path
                saved = r.base/'saved'
                live.rename(saved)
                live.write_bytes(saved.read_bytes())
                live.chmod(saved.stat().st_mode)
                with self.assertRaisesRegex(RuntimeError, 'changed staged commit generation'):
                    late.staged_unchanged(r.root, source)
                saved.replace(live)
            late.staged_unchanged(r.root, source)

    @unittest.skipUnless(overlap.GIT.is_file(), 'requires the comparison Git')
    def test_no_work_maintenance_cannot_replace_copy_or_source(self):
        with TemporaryDirectory() as td:
            r = overlap.Repo(Path(td).resolve(), overlap.GIT, {}, True, algorithm='sha1')
            cmd, data = writers.prepare(r, 'commit-staged')
            r.git('branch keep-tip')
            r.run(cmd, data).check_returncode()
            first = late.state(r, 'sha1')
            source = io_errors.physical_tree(r.root)
            compact = tables.compact_copy

            def damage(repo, root, exe):
                compact(repo, root, exe)
                path = (repo.root if change_source else root)/late.LIST
                peer = path.with_name('new')
                peer.write_bytes(path.read_bytes())
                peer.chmod(path.stat().st_mode)
                peer.replace(path)

            with patch.object(tables, 'compact_copy') as call:
                with self.assertRaisesRegex(RuntimeError, 'changed or reused staged commit'):
                    late.maintenance(r, 'sha1', first, staged={})
                call.assert_not_called()
            for change_source in (False, True):
                with patch.object(tables, 'compact_copy', side_effect=damage):
                    with self.assertRaisesRegex(RuntimeError, 'changed staged commit generation'):
                        late.maintenance(r, 'sha1', first, staged=source)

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
