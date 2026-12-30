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
        io.linked_receipts(b'\n'.join([self.warning, *self.rows]), self.paths)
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
            return CompletedProcess(args, 128), []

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
