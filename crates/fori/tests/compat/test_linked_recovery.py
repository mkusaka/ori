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

    def test_ordinary_retry_stops_on_same_byte_peer_replacement(self):
        opts = SimpleNamespace(io_seed=self.seed, fori=overlap.GIT, trace_env={}, kind='sha1-reftable')
        run = overlap.Repo.run
        replays = []

        def capture(repo, cmd, *args, **kwargs):
            if 'update-ref -m inspected' in cmd:
                replays.append(cmd)
            return run(repo, cmd, *args, **kwargs)

        def substitute(trace, base, root, args, env, data, site, writer):
            live = root/site[2]
            peer = live.with_name('peer')
            peer.write_bytes(live.read_bytes())
            peer.chmod(live.stat().st_mode)
            peer.replace(live)
            return CompletedProcess(args, 128), [site[:3]]

        with patch.object(io, 'run', side_effect=substitute), patch.object(overlap.Repo, 'run', capture):
            for target, admin in (('HEAD', 'worktrees/linked/'), ('refs/heads/linked', '')):
                site = ('rename', 1, '.git/'+admin+'reftable/tables.list', errno.EIO)
                with self.assertRaisesRegex(RuntimeError, 'not replaying'):
                    io.linked_update(opts, target, self.seed.a, site, {})
        self.assertEqual(replays, [])

    def test_offline_copy_must_recover_both_original_stacks_without_touching_source(self):
        r = overlap.Repo(self.seed.base.parent/'trial', overlap.GIT, {}, True, seed=self.seed)
        r.git('worktree add -q -b linked ../linked main')
        old = [r.git('-C ../linked reflog --format=%H:%gs '+ref) for ref in ('HEAD', 'refs/heads/linked')]
        before = io.physical_tree(r.base)
        common = r.dot/'reftable'
        private = r.dot/'worktrees/linked/reftable'
        # Make only the manifest delta here. The live fault trial independently
        # decodes the extra table and checks its raw record before this step.
        live = private/'tables.list'
        saved = private/'tables.list.prev'
        member = private/'extra.ref'
        member.write_bytes(b'retain for inspection')
        live.rename(saved)
        live.write_bytes(saved.read_bytes()+b'extra.ref\n')
        paths = saved, live, common/'tables.list', member
        split = io.physical_tree(r.base)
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
