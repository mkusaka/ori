"""A barrier needs the right draft, publication and position in the trace."""
import errno
import os
from pathlib import Path
from subprocess import CompletedProcess, run
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

import durability as d
import sync_interrupts as intr


class InterruptedSync(unittest.TestCase):
    def setUp(self):
        self.draft = '.git/index.lock'
        self.target = '.git/index'
        self.write = ('write', self.draft)
        self.barrier = ('fsync', self.draft)
        self.close = ('close', self.draft)
        self.rename = ('rename', self.target)
        self.clean = [self.write, self.barrier, self.close, self.rename]
        self.interrupt = ('fsync-intr', self.draft)
        self.prefix = [self.write, self.interrupt, self.interrupt]
        self.complete = self.prefix + self.clean[1:]
        self.failure = ('fsync-error', self.draft)
        self.failed = self.prefix + [self.failure, self.close]

    def test_gate_runs_both_clients_and_only_native_terminal_errors(self):
        for candidate in ('native', 'git'):
            calls = []

            def record(seed, trace, exe, case, error, clean=None, reference=None):
                calls.append((case[2], exe, error))
                if error is not None:
                    self.assertEqual(clean, (exe, case))
                if exe != 'git' or error is not None:
                    self.assertEqual(reference, ('git', case))
                return (exe, case), ('git', case)

            with (patch.object(intr.overlap, 'GIT', 'git'), patch.object(intr.overlap, 'FORI', candidate),
                  patch.object(intr, 'trial', side_effect=record)):
                intr.check_interrupts(None, None)
            expected = []
            for draft in ('.git/index.lock', '.git/refs/heads/new.lock', '.git/packed-refs.new',
                          '.git/objects/info/commit-graph.lock'):
                expected.extend((draft, 'git', error) for error in (None, 0))
                if candidate == 'native':
                    expected.extend((draft, candidate, error) for error in (None, 0, errno.EIO, errno.ENOSPC))
            self.assertEqual(calls, expected)

    def test_only_the_same_barrier_can_repeat(self):
        intr.check_trace(self.clean, self.complete, self.draft, self.target, 0)
        for events in (self.clean, self.complete[:2]+self.clean[1:], self.prefix+self.clean,
                       self.prefix+self.clean[2:], self.prefix+[self.rename, self.barrier, self.close],
                       self.prefix+[('fsync', '.git/other')]+self.clean[2:], self.complete+[self.rename]):
            with self.subTest(events=events), self.assertRaisesRegex(RuntimeError, 'wrong interrupted'):
                intr.check_trace(self.clean, events, self.draft, self.target, 0)
        for baseline in ([], self.complete, self.clean+[self.barrier], self.clean[1:],
                         [self.write, self.rename, self.barrier], self.clean[:-1]):
            with self.assertRaises(RuntimeError):
                intr.check_trace(baseline, self.complete, self.draft, self.target, 0)

    def test_real_error_ends_the_operation_without_publication(self):
        intr.check_trace(self.clean, self.failed, self.draft, self.target, errno.EIO)
        for events in (self.complete, self.failed[:-1], self.failed+[self.rename], self.failed+self.clean,
                       self.prefix+[self.failure, self.barrier, self.close]):
            with self.assertRaises(RuntimeError):
                intr.check_trace(self.clean, events, self.draft, self.target, errno.EIO)

    def test_procfs_suffix_only_on_the_final_close_after_a_terminal_error(self):
        deleted = ('close', self.draft+' (deleted)')
        with patch.object(sys, 'platform', 'linux'):
            for error in (errno.EIO, errno.ENOSPC):
                intr.check_trace(self.clean, self.failed[:-1]+[deleted], self.draft, self.target, error)
                for events in (self.failed+[deleted], self.failed[:-1]+[deleted, self.rename],
                               self.prefix+[('fsync-error', deleted[1]), deleted],
                               self.failed[:-1]+[('close', self.target+' (deleted)')],
                               self.failed[:-1]+[('close', deleted[1]+' (deleted)')]):
                    with self.assertRaisesRegex(RuntimeError, 'wrong interrupted'):
                        intr.check_trace(self.clean, events, self.draft, self.target, error)
            with self.assertRaisesRegex(RuntimeError, 'wrong interrupted'):
                intr.check_trace(self.clean, self.prefix+[self.barrier, deleted, self.rename], self.draft, self.target, 0)
        with patch.object(sys, 'platform', 'darwin'), self.assertRaisesRegex(RuntimeError, 'wrong interrupted'):
            intr.check_trace(self.clean, self.failed[:-1]+[deleted], self.draft, self.target, errno.EIO)

    def test_interposer_tracks_the_failed_descriptor_through_close(self):
        program = r'''
#include <errno.h>
#include <fcntl.h>
#include <unistd.h>
int main(int argc, char **argv) {
    char mode = argv[1][0];
    const char *path = mode == 'l' ? "draft (deleted)" : "draft";
    int fd = open(path, O_WRONLY|O_CREAT|O_TRUNC, 0600);
    if (fd < 0 || write(fd,"x",1) != 1 || fsync(fd) != -1 || errno != EINTR) return 1;
    if (mode == 's') fd = dup(fd);
    if (mode == 'r' && dup2(open("other", O_WRONLY|O_CREAT, 0600),fd) != fd) return 2;
    if (fsync(fd) != -1 || errno != EINTR || fsync(fd) != -1 || errno != EIO) return 3;
    if (mode == 'c') fd = dup(fd);
    if (mode == 'u' && unlink(path)) return 4;
    return close(fd);
}
'''
        with TemporaryDirectory() as td:
            base = Path(td).resolve()
            trace = intr.overlap.build_trace(base, durability=True)
            exe = base/'sync'
            run(['cc', '-x', 'c', '-', '-o', exe], input=program.encode(), check=True)
            log = base/'log'
            env = dict(os.environ, **trace, OV_IO_LOG=str(log), OV_IO_SYNC_INTR=str(errno.EIO))
            for mode in ('normal', 'unlink', 'sync-dup', 'reuse', 'close-dup', 'literal'):
                log.write_bytes(b'')
                result = run([exe, mode], env=env, cwd=base)
                rejected = mode in ('sync-dup', 'reuse', 'close-dup') or (mode == 'literal' and sys.platform == 'linux')
                self.assertEqual(result.returncode, 125 if rejected else 0, mode)
                if mode == 'unlink':
                    path = 'draft (deleted)' if sys.platform == 'linux' else 'draft'
                    self.assertEqual(list(intr.io_errors.records(log, base))[-1], ('close', path))

    def test_refusal_requires_original_image_and_correct_errno(self):
        before = {self.target: b'original'}
        after = {self.target: b'new'}
        success = CompletedProcess([], 0, b'', b'')
        intr.check_result(success, 0, before, after, after)
        for image in (before, after | {self.draft: b'leftover'}):
            with self.assertRaises(RuntimeError):
                intr.check_result(success, 0, before, image, after)
        for error in (errno.EIO, errno.ENOSPC):
            failed = CompletedProcess([], 128, b'', os.fsencode(os.strerror(error)))
            intr.check_result(failed, error, before, before, after)
            for result, image in ((success, before), (failed, after), (failed, before | {self.draft: b''}),
                                  (CompletedProcess([], 128, b'', b'interrupted'), before)):
                with self.assertRaises(RuntimeError):
                    intr.check_result(result, error, before, image, after)


class Durability(unittest.TestCase):
    def test_buffered_packed_refs_need_flush_then_barrier_then_rename(self):
        draft = d.PACKED
        flush = ('flush', draft)
        sync = (d.HARD, draft)
        publish = ('rename', '.git/packed-refs')
        for native in (False, True):
            output = ('write', draft) if native else flush
            for mask, barriers in ((0, []), (32, [sync])):
                self.assertEqual(d.check([output, *barriers, publish], 'pack-refs', mask, 'fsync', native),
                                 {'reference'})
            for damaged in ([publish], [sync, publish], [output, publish], [sync, output, publish],
                            [output, publish, sync], [output, sync, ('rename', '.git/index')],
                            [output, sync, ('link', '.git/packed-refs')]):
                with self.subTest(native=native, events=damaged), self.assertRaises(RuntimeError):
                    d.check(damaged, 'pack-refs', 32, 'fsync', native)
            with self.assertRaisesRegex(RuntimeError, 'disabled component'):
                d.check([output, sync, publish], 'pack-refs', 0, 'fsync', native)
        with self.assertRaisesRegex(RuntimeError, 'missing packed reference write'):
            d.check([flush, sync, publish], 'pack-refs', 32, 'fsync', True)
        with self.assertRaisesRegex(RuntimeError, 'missing packed reference flush'):
            d.check([('write', draft), sync, publish], 'pack-refs', 32, 'fsync', False)

    def test_reftable_append_and_compaction_use_distinct_list_barriers(self):
        manifest = d.LIST+'.lock'

        def transaction(start, native):
            draft = f'.git/reftable/tmp-{start}'
            target = f'.git/reftable/0x{start:012x}-0x000000000004-9876abcd.ref'
            table = [('write', draft), (d.HARD, draft)]
            install = [('link' if native else 'rename', target)]
            listing = [('write', manifest), (d.HARD, manifest)]
            return table + (listing+install if native else install+listing) + [('rename', d.LIST)]

        for native in (False, True):
            append, compact = (transaction(i, native) for i in (4, 1))
            events = append+compact
            self.assertEqual(d.check(events, 'update-ref', 32, 'fsync', native), {'reference'})
            for i in range(len(events)):
                with self.subTest(native=native, dropped=events[i]), self.assertRaises(RuntimeError):
                    d.check(events[:i]+events[i+1:], 'update-ref', 32, 'fsync', native)
            for damaged in (append, compact, compact+append, append+transaction(2, native),
                            append+compact+compact, append[:-1]+compact+[append[-1]]):
                with self.assertRaises(RuntimeError):
                    d.check(damaged, 'update-ref', 32, 'fsync', native)

    def test_loose_ref_and_log_cannot_be_covered_by_another_command(self):
        ref = '.git/refs/heads/new'
        write, sync = ('write', ref+'.lock'), (d.HARD, ref+'.lock')
        log = ('write', '.git/logs/refs/heads/new')
        rename = ('rename', ref)
        self.assertEqual(d.check([write, sync, log, rename], 'update-ref', 32, 'fsync', True),
                         {'reference', 'reflog'})
        for damaged in ([log, rename], [write, sync, rename], [write, sync, rename, log],
                        [write, sync, log, ('rename', ref+'-other')]):
            with self.assertRaises(RuntimeError):
                d.check(damaged, 'update-ref', 32, 'fsync', True)

    def test_batch_needs_its_own_hardware_barrier_and_public_link(self):
        obj = '.git/objects/tmp_objdir-transaction-abcdef/aa/tmp_obj_123456'
        link = ('link', '.git/objects/aa/'+'b'*38)
        for native, name in ((False, 'bulk_fsync_123456'), (True, 'tmp_fori_10_2')):
            soft = d.HARD if native and sys.platform == 'linux' else d.SOFT
            write = [('write', obj), (soft, obj)]
            barrier = (d.HARD, '.git/objects/'+name)
            index = [('write', '.git/index.lock'), ('rename', '.git/index')]
            self.assertEqual(d.check([*write, barrier, link, *index], 'add', 1, 'batch', native),
                             {'loose-object', 'index'})
            for damaged in ([*write, link, barrier], [*write, (d.HARD, '.git/unrelated'), link],
                            [*write, barrier], [*write, barrier, ('link', obj+'-private')]):
                with self.assertRaises(RuntimeError):
                    d.check(damaged+index, 'add', 1, 'batch', native)

    def test_commit_needs_two_distinct_objects_and_both_logs(self):
        events = []
        for n in (1, 2):
            events.extend([('write', f'.git/objects/tmp_{n}'), ('link', str(n)*38)])
            if n == 1:
                events.extend([('write', '.git/index.lock'), ('rename', '.git/index')])
        events.extend([('write', '.git/refs/heads/main.lock'), ('write', '.git/logs/HEAD'),
                       ('write', '.git/logs/refs/heads/main'), ('rename', '.git/refs/heads/main')])
        draft = d.MESSAGE+'.lock'
        message = [('write', draft), ('close', draft), ('rename', d.MESSAGE)]
        native = events[:4]+message+events[4:]
        for client, trace in ((False, events), (True, native)):
            self.assertEqual(d.check(trace, 'commit', 0, None, client), {'loose-object', 'index', 'reference', 'reflog'})
            for i in range(len(trace)):
                with self.subTest(native=client, dropped=trace[i]), self.assertRaises(RuntimeError):
                    d.check(trace[:i]+trace[i+1:], 'commit', 0, None, client)
            with self.assertRaises(RuntimeError):
                d.check(trace, 'commit', 0, None, not client)
        for wrong in (message[::-1], message*2, message[:1]+message, message[:2]+[('link', d.MESSAGE)],
                      [('write', d.MESSAGE), *message], [message[0], (d.HARD, draft), *message[1:]]):
            with self.subTest(message=wrong), self.assertRaises(RuntimeError):
                d.check(events[:4]+wrong+events[4:], 'commit', 0, None, True)
        for offset in (2, 3, 5, 6):
            with self.assertRaises(RuntimeError):
                d.check(events[:offset]+message+events[offset:], 'commit', 0, None, True)
        with self.assertRaises(RuntimeError):
            d.check(events[:4]+message[:2]+events[4:], 'commit', 0, None, False)
        with self.assertRaisesRegex(RuntimeError, 'missing barrier'):
            d.check(native[:5]+[(d.HARD, draft)]+native[5:], 'commit', 16, 'fsync', True)

    def test_graph_publication_needs_its_own_draft_and_destination(self):
        graph = '.git/objects/info/commit-graph'
        draft = graph+'.lock'
        output = [('write', draft), (d.HARD, draft)]
        rename = ('rename', graph)
        self.assertEqual(d.check([*output, rename], 'commit-graph', 8, 'fsync', True), {'commit-graph'})
        for damaged in ([rename], [*output, ('rename', graph+'-other')], [*output, rename, rename]):
            with self.assertRaises(RuntimeError):
                d.check(damaged, 'commit-graph', 8, 'fsync', True)

    def test_pack_components_must_share_the_same_stem_and_publish_index_last(self):
        drafts = [('write', '.git/objects/pack/tmp_'+kind) for kind in ('pack', 'idx', 'rev')]
        stem = '.git/objects/pack/pack-'+'a'*40
        pack, rev, idx = [('link', stem+'.'+kind) for kind in ('pack', 'rev', 'idx')]
        self.assertEqual(d.check([*drafts, pack, rev, idx], 'pack-objects', 0, None, True),
                         {'pack', 'pack-metadata'})
        for damaged in ([pack], [pack, idx, rev], [pack, rev, ('link', stem+'b.idx')], [pack, rev, rev]):
            with self.assertRaises(RuntimeError):
                d.check(drafts+damaged, 'pack-objects', 0, None, True)
