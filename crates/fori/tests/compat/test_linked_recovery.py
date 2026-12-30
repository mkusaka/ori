"""Recovery evidence is not permission to retry an interrupted linked update."""
import errno
import hashlib
import os
from pathlib import Path
from subprocess import CompletedProcess
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import io_errors as io
import overlap


class LinkedReceipts(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.paths = [Path(tmp.name)/name for name in ('tables.list.prev', 'tables.list', 'second', 'new.ref')]
        self.warning = (b'warning: linked update may be split; do not retry; check linked stack recovery at '
                        + os.fsencode(self.paths[0]))
        self.rows = []
        for path in self.paths:
            data = os.fsencode(path.name)
            path.write_bytes(data)
            meta = path.stat()
            self.rows.append(b'warning: expected '+os.fsencode(path)
                             +f' dev={meta.st_dev} ino={meta.st_ino} sha256={hashlib.sha256(data).hexdigest()}'.encode())

    def test_exact_warning_and_ordered_generations(self):
        full = b': '+os.strerror(errno.ENOSPC).encode()+b' (os error 28)'
        restore = b"warning: rollback failed: cannot restore tables.list '"+os.fsencode(self.paths[1])+b"'"+full
        failure = b"fatal: cannot rename to '"+os.fsencode(self.paths[2])+b"'"+full
        receipt = b'\n'.join([restore, self.warning, *self.rows, failure, b''])
        io.linked_receipts(receipt, self.paths)
        for damaged in (receipt.replace(restore, b''), receipt.replace(failure, b''), receipt+b'other\n',
                        receipt.replace(full, b': other', 1), receipt.replace(failure, restore),
                        receipt.replace(restore, restore.replace(b"'", b"X'", 1))):
            with self.assertRaisesRegex(RuntimeError, 'rollback or publication'):
                io.linked_receipts(damaged, self.paths)
        for warnings in ([], [self.warning+b'.other'], [self.warning, self.warning],
                         [self.warning.split(b'check')[0]], [self.warning.replace(b'do not retry', b'retry')]):
            with self.assertRaisesRegex(RuntimeError, 'split warning'):
                io.linked_receipts(b'\n'.join(warnings+self.rows), self.paths)
        for rows in (self.rows[::-1], self.rows[1:], self.rows+self.rows[:1]):
            with self.assertRaisesRegex(RuntimeError, 'recovery generations'):
                io.linked_receipts(b'\n'.join([self.warning, *rows]), self.paths)

    def test_same_bytes_at_another_inode_do_not_match(self):
        saved = self.paths[0]
        peer = saved.with_name('peer')
        peer.write_bytes(saved.read_bytes())
        peer.replace(saved)
        with self.assertRaisesRegex(RuntimeError, 'recovery generations'):
            io.linked_receipts(b'\n'.join([self.warning, *self.rows]), self.paths)


class LinkedPublication(unittest.TestCase):
    def test_second_rename_failure_requires_the_first_move_and_exact_restore(self):
        common = Path(io.linked_sites.COMMON)
        private = Path(io.linked_sites.PRIVATE)
        for first, second, target in ((common, private, io.linked_sites.BRANCH), (private, common, 'HEAD')):
            with self.subTest(target=target), TemporaryDirectory() as td:
                root = Path(td).resolve()/'repo'
                receipts = root.parent/'receipts'
                receipts.mkdir()
                one, two = first/'tables.list', second/'tables.list'
                original = {Path('repo')/one: (1, 30, 0o100644, 1, b'first\n')}
                boundary = {}
                rows = []
                for i, directory in enumerate((first, second)):
                    n = 5 if directory == common else 4
                    member = directory/f'0x{n:012x}-0x{n:012x}-1234abcd.ref'
                    boundary[Path('repo')/member] = (1, 10+i, 0o100644, 1, b'addition')
                    live = directory/('tables.list.lock' if i else 'tables.list')
                    boundary[Path('repo')/live] = (1, 20+i, 0o100644, 1, b'prior\n'+member.name.encode()+b'\n')
                    rows.append(('link', member, 10+i))
                rows.extend([('link', first/'tables.list.prev', 30), ('rename', one, 20), ('rename', one, 30)])

                def verify(restored):
                    io.linked_rollback(receipts, root, original, boundary, target, restored=restored)

                for i, (op, name, ino) in enumerate(rows):
                    (receipts/f'{i}-{op}-1-{ino}').symlink_to(root/name)
                verify(True)
                with self.assertRaisesRegex(RuntimeError, 'incomplete'):
                    verify(False)
                for row in sorted(receipts.iterdir()):
                    wrong = row.with_name(row.name+'9')
                    row.rename(wrong)
                    with self.subTest(row=row.name), self.assertRaisesRegex(RuntimeError, 'generation'):
                        verify(True)
                    wrong.rename(row)
                restore = receipts/'4-rename-1-30'
                restore.unlink()
                restore.symlink_to(root/two)
                with self.assertRaisesRegex(RuntimeError, 'order'):
                    verify(True)
                restore.unlink()
                verify(False)
                with self.assertRaisesRegex(RuntimeError, 'incomplete'):
                    verify(True)
                (receipts/'3-rename-1-20').rename(receipts/'3-rename-1-21')
                with self.assertRaisesRegex(RuntimeError, 'generation'):
                    verify(False)

    def test_lock_refusal_alone_does_not_prove_exclusion(self):
        with TemporaryDirectory() as td:
            controls = Path(td)
            receipts = controls/'peer'
            receipts.mkdir()
            r = SimpleNamespace(base=controls/'fixture', root=controls/'fixture/repo')
            r.root.mkdir(parents=True)
            lock = r.root/'tables.list.lock'
            lock.write_bytes(b'candidate')
            moves = [e for e in io.linked_sites.publication('HEAD', False) if e[0] == 'rename']
            peer = 'update-ref refs/heads/peer HEAD'
            error = b"fatal: update_ref failed for ref 'refs/heads/peer': cannot lock references\n"

            def overlap_trial(*args, **kwargs):
                kwargs['before_peer']()
                if transient:
                    (receipts/'0-rename-1-2').symlink_to(lock)
                else:
                    lock.write_bytes(b'changed')
                kwargs['failed_peer'](CompletedProcess([], 128, b'', error))

            r.overlap = overlap_trial
            for transient, reason in ((False, 'paused checkout'), (True, 'blocked linked peer publication')):
                with patch.object(io, 'linked_prefix') as prefix, self.assertRaisesRegex(RuntimeError, reason):
                    io.linked_peer(r, {}, 'update-ref', moves[0], (*moves[1], errno.EIO), peer, controls, {}, 'HEAD')
                prefix.assert_called_once()

    def test_clean_order_and_prefix_through_each_hit(self):
        for target in ('HEAD', 'refs/heads/linked'):
            for sync in (False, True):
                plan = io.linked_sites.publication(target, sync)
                self.assertEqual(len(plan), 27 if sync else 19)
                io.linked_trace(target, sync, plan, None)
                for i in range(len(plan)):
                    with self.subTest(target=target, i=i), self.assertRaisesRegex(RuntimeError, 'shifted linked'):
                        io.linked_trace(target, sync, plan[:i]+plan[i+1:], None)
                repeated = (*plan[4 if sync else 3], errno.EIO)
                with self.assertRaisesRegex(RuntimeError, 'wrong linked injection'):
                    io.linked_trace(target, sync, [e for e in plan if e[0] == 'write'], repeated)
                trials = list(io.linked_trials(plan, sync, False))
                self.assertEqual(len(trials), 11 if sync else 12)
                for site, _ in trials:
                    op, n, path, _ = site
                    local = io.unordered_leaf(op, path)
                    prefix = [e for e in plan if e[0] == op and (not local or e[2] == path)][:n]
                    io.linked_trace(target, sync, prefix, site)
                    if n > 1:
                        with self.assertRaisesRegex(RuntimeError, 'shifted linked'):
                            io.linked_trace(target, sync, [(op, 1, 'other')]+prefix[1:], site)
                    with self.assertRaisesRegex(RuntimeError, 'wrong linked injection'):
                        io.linked_trace(target, sync, prefix, (op, n+50, path, errno.EIO))

    def test_failure_requires_the_actual_path_and_operation_before_replay(self):
        root = Path('repo')
        for target in ('HEAD', io.linked_sites.BRANCH):
            for sync in (False, True):
                plan = io.linked_sites.publication(target, sync)
                for site, _ in io.linked_trials(plan, sync, False):
                    op, _, path, code = site
                    if path.endswith('.prev') and op == 'unlink':
                        continue
                    raw = path.replace('#', 'abcd1234').replace('/tmp', '/tmp_fori_42_0')
                    reported = raw
                    action = {'rename': 'rename to', 'fsync': 'sync'}.get(op, op)
                    if op in ('write', 'fsync'):
                        if path.endswith('/tmp'):
                            n = 4 if 'worktrees/' in path else 5
                            reported = path[:-3]+f'0x{n:012x}-0x{n:012x}-abcd1234.ref'
                            action += ' reftable'
                        else:
                            action += ' paired tables.list' if path.endswith('.new') else ' tables.list'
                    if path.endswith('.prev'):
                        action = 'save tables.list'
                    message = b'fatal: '+io.file_error(action.encode(), root/reported, code)+b'\n'

                    def verify(status=128, out=b'', err=message):
                        io.linked_failure(root, CompletedProcess([], status, out, err), site, raw)

                    verify()
                    for args in ((0,), (128, b'extra'), (128, b'', message+b'warning: other\n'),
                                 (128, b'', message.replace(b'error 5', b'error 28')),
                                 (128, b'', message.replace(b'cannot ', b'cannot remove ')),
                                 (128, b'', message.replace(os.fsencode(reported), os.fsencode(reported+'.other')))):
                        with self.subTest(site=site, args=args), self.assertRaises(RuntimeError):
                            verify(*args)
                    if raw != reported:
                        for bad in (raw, reported.replace(f'{n:012x}', '000000000006'), reported.replace('abcd', 'abc')):
                            with self.assertRaisesRegex(RuntimeError, 'wrong linked draft range'):
                                verify(err=message.replace(reported.encode(), bad.encode()))

    def test_discard_failure_requires_the_original_link_and_exact_diagnostics(self):
        with TemporaryDirectory() as td:
            live = Path(td)/'tables.list'
            saved = live.with_suffix('.list.prev')
            live.write_bytes(b'member.ref\n')
            original = io.physical_tree(live.parent)[Path(live.name)]
            saved.hardlink_to(live)
            live.unlink()
            error = (b"cannot remove saved tables.list '"+os.fsencode(saved)+b"': "
                     +os.strerror(errno.EIO).encode()+b' (os error 5)\n')
            warning = b'warning: both reference stacks were published; do not repeat the update: '+error
            head = b'warning: HEAD was updated to new (previously old); do not retry\n'
            for target in ('HEAD', 'refs/heads/linked'):
                stderr = warning+(head if target == 'HEAD' else b'')+b'fatal: '+error

                def check(code=128, out=b'', err=stderr):
                    io.linked_discard(CompletedProcess([], code, out, err), saved, original, target, 'old', 'new')

                check()
                for args in [(0,), (128, b'extra'), (128, b'', stderr.replace(b'.prev', b'.prev.other')),
                             (128, b'', stderr.replace(b'error 5', b'error 28')), (128, b'', stderr+head),
                             (128, b'', warning), (128, b'', stderr.replace(b'fatal: ', b''))]:
                    with self.assertRaisesRegex(RuntimeError, 'unreported committed'):
                        check(*args)
            live.write_bytes(saved.read_bytes())
            live.replace(saved)
            with self.assertRaisesRegex(RuntimeError, 'replaced retained'):
                check()


class LinkedRecovery(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.seed = overlap.Repo(Path(tmp.name).resolve()/'seed', overlap.GIT, {}, True, algorithm='sha1')

    def test_both_compacted_stacks_are_predicted_from_the_git_inputs(self):
        for target in ('HEAD', io.linked_sites.BRANCH):
            r = overlap.Repo(self.seed.base.parent/target, overlap.GIT, {}, True, seed=self.seed)
            r.git('worktree add -q -b linked ../linked main')
            before = io.physical_tree(r.base)
            r.git('-C ../linked update-ref -m inspected '+target+' HEAD~ HEAD')
            after = io.physical_tree(r.base)
            first, second = Path(io.linked_sites.PRIVATE), Path(io.linked_sites.COMMON)
            if target != 'HEAD':
                first, second = second, first
            receipts = r.base.parent/'receipts'
            receipts.mkdir()
            plan = [(op, path.replace('#', '1234abcd')) for op, _, path in io.linked_sites.publication(target, False)
                    if op in ('link', 'rename')]
            for directory in (first, second):
                manifest = directory/'tables.list'
                member = directory/os.fsdecode(after[Path('repo')/manifest][-1].strip())
                plan.extend([('link', str(member)), ('rename', str(manifest))])
            for i, (op, name) in enumerate(plan):
                path = Path('repo')/name
                entry = before[path.with_suffix('')] if name.endswith('.prev') else after.get(path, (1, 2))
                (receipts/f'{i}-{op}-{entry[0]}-{entry[1]}').symlink_to(r.root/name)

            def verify(image, phase='complete'):
                io.linked_prefix(r, before, first, second, phase, current=image)
                io.linked_installed(receipts, r.root, before, image, target)

            verify(after)
            backup = Path('repo')/first/'tables.list.prev'
            verify(after | {backup: before[backup.with_suffix('')]}, 'discard')
            with self.assertRaisesRegex(RuntimeError, 'boundary'):
                verify(after, 'discard')
            for path, entry in after.items():
                if path.suffix != '.ref' and path.name not in ('tables.list', 'config', 'index', 'gitdir', '.git', 'one'):
                    continue
                with self.subTest(path=path), self.assertRaisesRegex(RuntimeError, 'generation|boundary'):
                    verify(after | {path: (entry[0], 0, *entry[2:])})
                if path.suffix == '.ref':
                    with self.assertRaisesRegex(RuntimeError, 'unexpected linked draft'):
                        verify(after | {path: (*entry[:3], 2, entry[-1])})
            row = next(receipts.glob('2-link-*'))
            row.rename(receipts/'2-link-0-1')
            with self.assertRaisesRegex(RuntimeError, 'generation'):
                verify(after)
            (receipts/'2-link-0-1').unlink()
            with self.assertRaisesRegex(RuntimeError, 'incomplete'):
                verify(after)

    def test_released_git_peer_appends_only_to_its_own_stack(self):
        from tables import table
        for private in (False, True):
            name = 'refs/worktree/peer' if private else 'refs/heads/peer'
            folder = Path(io.linked_sites.PRIVATE if private else io.linked_sites.COMMON)
            r = overlap.Repo(self.seed.base.parent/name, overlap.GIT, {}, True, seed=self.seed)
            r.git('worktree add -q -b linked ../linked main')
            r.git('-C ../linked update-ref -m inspected HEAD HEAD~ HEAD')
            before = io.physical_tree(r.base)
            r.git(('-C ../linked ' if private else '')+'update-ref '+name+' HEAD')
            after = io.physical_tree(r.base)
            member, = after.keys() - before.keys()
            live = Path('repo')/folder/'tables.list'
            receipts = r.base.parent/'receipts'
            receipts.mkdir()
            for i, path in enumerate((member, live)):
                dev, ino = after[path][:2]
                (receipts/f'{i}-rename-{dev}-{ino}').symlink_to(r.base/path)

            def verify(image):
                io.linked_peer_append(r, before, image, receipts, name)

            verify(after)
            for path, entry in after.items():
                if path not in (live, member, Path('repo/.git/index'), Path('repo/.git/config'), Path('linked/.git')):
                    continue
                with self.subTest(name=name, path=path), self.assertRaises(RuntimeError):
                    verify(after | {path: (entry[0], 0, *entry[2:])})
            for path in (member, live):
                entry = after[path]
                for mode, links in ((entry[2], 2), (entry[2] ^ 0o100, 1)):
                    with self.assertRaisesRegex(RuntimeError, 'manifest or member'):
                        verify(after | {path: (*entry[:2], mode, links, entry[-1])})
            with self.assertRaisesRegex(RuntimeError, 'additions'):
                verify(after | {Path('repo/other'): after[member]})
            prior = live.with_name(os.fsdecode(before[live][-1].strip()))
            base = table(before[prior][-1])
            decoded = table(after[member][-1])
            for key in [k for k in decoded if isinstance(k, tuple)]:
                bad = decoded.copy()
                del bad[key]
                with patch('tables.table', side_effect=[base, bad]), self.assertRaisesRegex(RuntimeError, 'records'):
                    verify(after)

    def test_ordinary_retry_stops_on_same_byte_peer_replacement(self):
        opts = SimpleNamespace(io_seed=self.seed, fori=overlap.GIT, trace_env={}, kind='sha1-reftable')
        run = overlap.Repo.run
        replays = []

        def capture(repo, cmd, *args, **kwargs):
            if 'update-ref -m inspected' in cmd:
                replays.append(cmd)
            return run(repo, cmd, *args, **kwargs)

        def substitute(trace, base, root, args, env, data, site, writer):
            live = root/site[2] if replacement is None else root.parent/replacement
            self.substitute(live)
            return CompletedProcess(args, 128), [site[:3]]

        with patch.object(io, 'run', side_effect=substitute), patch.object(overlap.Repo, 'run', capture):
            for target, admin in (('HEAD', 'worktrees/linked/'), ('refs/heads/linked', '')):
                site = ('rename', 1, '.git/'+admin+'reftable/tables.list', errno.EIO)
                for replacement in (None, 'repo/.git/config', 'linked/.git', 'repo/.git/worktrees/linked/gitdir',
                                    'linked/one', 'repo/.git/index'):
                    with self.subTest(target=target, replacement=replacement), self.assertRaisesRegex(RuntimeError, 'not replaying'):
                        io.linked_update(opts, target, self.seed.a, site, {})
        self.assertEqual(replays, [])

    def test_recheck_after_inspecting_both_stacks_before_retry(self):
        opts = SimpleNamespace(io_seed=self.seed, fori=overlap.GIT, trace_env={}, kind='sha1-reftable')
        site = ('rename', 1, '.git/worktrees/linked/reftable/tables.list', errno.EIO)
        failure = CompletedProcess([], 128), [site[:3]]
        snapshot = io.writers.retry_state
        calls = []

        def damage(r, algorithm):
            image = snapshot(r, algorithm)
            calls.append(r.root)
            if len(calls) == 2:
                self.substitute(r.base/'linked/.git')
            return image

        with patch.object(io, 'run', return_value=failure), patch.object(io.writers, 'retry_state', damage):
            with self.assertRaisesRegex(RuntimeError, 'not replaying'):
                io.linked_update(opts, 'HEAD', self.seed.a, site, {})
        self.assertEqual(len(calls), 2)

    def split_fixture(self, private_first=True):
        r = overlap.Repo(self.seed.base.parent/('private' if private_first else 'common'), overlap.GIT, {}, True, seed=self.seed)
        r.git('worktree add -q -b linked ../linked main')
        old = [r.git('-C ../linked reflog --format=%H:%gs '+ref) for ref in ('HEAD', 'refs/heads/linked')]
        before = io.physical_tree(r.base)
        common = r.dot/'reftable'
        private = r.dot/'worktrees/linked/reftable'
        # Make only the manifest delta here. The live fault trial independently
        # decodes the extra table and checks its raw record before this step.
        first, second = (private, common) if private_first else (common, private)
        live = first/'tables.list'
        saved = first/'tables.list.prev'
        member = first/'extra.ref'
        member.write_bytes(b'retain for inspection')
        live.rename(saved)
        live.write_bytes(saved.read_bytes()+b'extra.ref\n')
        paths = saved, live, second/'tables.list', member
        return r, before, io.physical_tree(r.base), paths, old

    def test_offline_copy_must_recover_both_original_stacks_without_touching_source(self):
        r, before, split, paths, old = self.split_fixture()
        saved, live, _, member = paths
        io.offline_linked_copy(r, before, split, paths, old)
        self.assertEqual(io.physical_tree(r.base), split)
        with self.assertRaisesRegex(RuntimeError, 'changed linked logs'):
            io.offline_linked_copy(r, before, split, paths, old[::-1])
        with self.assertRaisesRegex(RuntimeError, 'not an isolated'):
            io.offline_linked_copy(r, before, split, (saved, paths[2], live, member), old)
        for path in paths:
            data = path.read_bytes()
            path.write_bytes(data+b'x')
            with self.assertRaisesRegex(RuntimeError, 'changed linked recovery source'):
                io.offline_linked_copy(r, before, split, paths, old)
            path.write_bytes(data)
        self.assertEqual(io.physical_tree(r.base), split)
        pointer = r.base/'linked/.git'
        pointer.write_bytes(b'gitdir: elsewhere\n')
        with self.assertRaisesRegex(RuntimeError, 'unexpected linked recovery pointers'):
            io.offline_linked_copy(r, before, io.physical_tree(r.base), paths, old)
        pointer.write_bytes(split[pointer.relative_to(r.base)][-1])
        self.assertEqual(io.physical_tree(r.base), split)
        peer = member.with_name('peer')
        peer.write_bytes(member.read_bytes())
        peer.replace(member)
        with self.assertRaisesRegex(RuntimeError, 'changed linked recovery source'):
            io.offline_linked_copy(r, before, split, paths, old)

    @staticmethod
    def substitute(path):
        peer = path.with_name('peer')
        peer.write_bytes(path.read_bytes())
        peer.chmod(path.stat().st_mode)
        peer.replace(path)

    def test_relocation_must_not_launder_a_replaced_input(self):
        write = Path.write_bytes
        for private_first in (True, False):
            r, before, split, paths, old = self.split_fixture(private_first)
            pointers = (r.base/'linked/.git', r.dot/'worktrees/linked/gitdir')
            for victim in (*paths, *pointers, r.dot/'config'):
                changes = []

                def damage(path, data):
                    result = write(path, data)
                    if path.name == '.git' and path.parent.name == 'linked':
                        copy = path.parent.parent
                        self.substitute(copy/victim.relative_to(r.base))
                        changes.append(victim.name)
                    return result

                with self.subTest(first=private_first, victim=victim.name), patch.object(Path, 'write_bytes', damage):
                    with patch.object(Path, 'replace', autospec=True, side_effect=Path.replace) as replace:
                        with self.assertRaisesRegex(RuntimeError, 'changed offline'):
                            io.offline_linked_copy(r, before, split, paths, old)
                        self.assertEqual(changes, [victim.name])
                        self.assertEqual(replace.call_count, 1)  # The substitution, not a restore over it.
                self.assertEqual(io.physical_tree(r.base), split)

    def test_restore_preserves_the_backup_and_checks_before_quarantine(self):
        r, before, split, paths, old = self.split_fixture(False)
        replace = Path.replace
        for victim in paths[1:]:
            def damage(path, dest):
                result = replace(path, dest)
                if path.name == 'tables.list.prev':
                    copy = next(p for p in path.parents if p.name == 'copy')
                    self.substitute(copy/victim.relative_to(r.base))
                return result

            with self.subTest(victim=victim.name), patch.object(Path, 'replace', damage), patch.object(Path, 'rename') as move:
                with self.assertRaisesRegex(RuntimeError, 'changed offline'):
                    io.offline_linked_copy(r, before, split, paths, old)
                move.assert_not_called()
        self.assertEqual(io.physical_tree(r.base), split)

    def test_quarantine_never_overwrites_an_obstruction(self):
        r, before, split, paths, old = self.split_fixture()
        replace = Path.replace
        obstructions = []

        def obstruct(saved, live):
            result = replace(saved, live)
            scratch = next(p.parent for p in live.parents if p.name == 'copy')
            peer = scratch/paths[-1].name
            peer.write_bytes(b'peer')
            obstructions.append(peer)
            return result

        with patch.object(Path, 'replace', obstruct), patch.object(Path, 'rename') as move:
            with self.assertRaisesRegex(RuntimeError, 'changed offline'):
                io.offline_linked_copy(r, before, split, paths, old)
            self.assertEqual(len(obstructions), 1)
            move.assert_not_called()
        self.assertEqual(io.physical_tree(r.base), split)

    def test_offline_inspection_keeps_the_quarantined_member_and_recovered_files(self):
        r, before, split, paths, old = self.split_fixture()
        git = r.git
        for victim in ('extra.ref', 'copy/repo/.git/config', 'copy/linked/.git',
                       'copy/repo/.git/worktrees/linked/reftable/tables.list'):
            changes = []

            def damage(cmd, *, cwd):
                result = git(cmd, cwd=cwd)
                if cmd == 'fsck --full --strict' and cwd.name == 'linked':
                    self.substitute(cwd.parent.parent/victim)
                    changes.append(victim)
                return result

            with self.subTest(victim=victim), patch.object(r, 'git', damage):
                with self.assertRaisesRegex(RuntimeError, 'changed offline'):
                    io.offline_linked_copy(r, before, split, paths, old)
                self.assertEqual(changes, [victim])
            self.assertEqual(io.physical_tree(r.base), split)
