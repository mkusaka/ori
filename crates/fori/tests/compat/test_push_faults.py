"""A local tracking error cannot undo or repeat an acknowledged remote update."""
from contextlib import ExitStack, redirect_stdout
import errno
from io import StringIO
import json
import os
from pathlib import Path
import stat
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import io_errors
import overlap
import push_faults as push
import retry_tables
import writers


class Push(unittest.TestCase):
    def setUp(self):
        self.tip = '1'*40
        self.site = ('close', 1, push.TRACK+'.lock', errno.EIO)
        self.error = SimpleNamespace(returncode=128, stderr=(b'To ../source\n * [new branch]      main -> published\n'
                                                           b'fatal: '+os.strerror(errno.EIO).encode()+b'\n'))
        self.ref = 'source/.git/'+push.REMOTE
        self.log = 'source/.git/logs/'+push.REMOTE
        self.initial = {'references': {}, 'repo/one': (0, b'one')}
        self.received = self.initial | {self.ref: (0, self.tip.encode()+b'\n'),
                                        self.log: (0, b'0'*40+b' '+self.tip.encode()+b' a <b> 1 +0000\tpush\n')}
        self.clean = self.received | {'references': {writers.TRACKING.encode(): (b'', self.tip.encode(), b'')}}

    def receiver_trace(self):
        lock = '../'+self.ref+'.lock'
        return [('write', 4, lock), ('write', 5, lock), ('close', 4, lock), ('write', 6, '../'+self.log),
                ('close', 5, '../'+self.log), ('rename', 1, '../'+self.ref)]

    def test_receiver_close_is_bound_to_the_creation(self):
        trace = self.receiver_trace()
        self.assertEqual(push.receiver_close(trace+[self.site[:3]]), trace[4])
        for i, e in enumerate(trace):
            for replacement in ([], [e, e], [(e[0], e[1], push.LOG)]):
                with self.assertRaisesRegex(RuntimeError, 'receiver publication'):
                    push.receiver_close(trace[:i]+replacement+trace[i+1:])
        with self.assertRaisesRegex(RuntimeError, 'receiver publication'):
            push.receiver_close(trace[:-2]+trace[-2:][::-1])

    def test_global_close_needs_the_entire_prefix_for_that_client(self):
        incoming = [('close', n, f'../source/object-{n}') for n in (1, 2, 3)]
        maintenance = ('close', 1, io_errors.PUSH_CLOSE[0])
        remote = incoming + self.receiver_trace() + [maintenance]
        draft = ('close', 1, '.git/reftable/tmp')
        first, second = ('close', 8, push.LOCK), ('close', 9, push.LOCK)
        plans = {}
        for exe, path in (('native', draft), ('peer', ('close', 7, '.git/reftable/draft.temp'))):
            events = remote + [path, first, second]
            io_errors.push_closes(plans, exe, events, None)
            io_errors.push_closes(plans, exe, events, None)
            closes = [e for e in events if e[0] == 'close']
            for target in (first, second):
                site = (*target, errno.EIO)
                # Failure can truncate or change only the suffix after the hit.
                io_errors.push_closes(plans, exe, closes[:target[1]], site)
                for i in range(target[1]):
                    damaged = closes.copy()
                    damaged[i] = ('close', i+1, 'other')
                    with self.assertRaisesRegex(RuntimeError, 'shifted push close prefix'):
                        io_errors.push_closes(plans, exe, damaged, site)
            # A late maintenance close shifts the second lock onto the first one's ordinal.
            shifted = closes[:5] + [path, ('close', 7, push.LOCK), first, maintenance]
            self.assertEqual(shifted[7], closes[7])
            with self.assertRaisesRegex(RuntimeError, 'shifted push close prefix'):
                io_errors.push_closes(plans, exe, shifted, (*first, errno.ENOSPC))
        with self.assertRaisesRegex(RuntimeError, 'shifted push close prefix'):
            io_errors.push_closes(plans, 'native', plans['peer'], (*second, errno.EIO))
        with self.assertRaisesRegex(RuntimeError, 'changed push close baseline'):
            io_errors.push_closes(plans, 'native', events, None)

    def test_list_close_trace_ends_at_the_hit_not_cleanup(self):
        # Path-local 1 for maintenance is position 6 in the global close trace.
        closes = [('close', i, 'receiver') for i in range(1, 6)] + [('close', 1, io_errors.PUSH_CLOSE[0]),
                  ('close', 7, push.LOCK), ('close', 1, '.git/reftable/tmp'), ('close', 1, 'new.ref.lock'),
                  ('close', 1, 'old.ref.lock'), ('close', 11, push.LOCK), ('close', 12, push.LOCK)]
        for n, positions in ((7, [7]), (11, [7, 11]), (12, [7, 11, 12])):
            site = (*closes[n-1], errno.EIO)
            output = StringIO()
            with redirect_stdout(output):
                io_errors.tracking_trace('native', closes, site)
            self.assertEqual(output.getvalue(), f'tracking close trace native {site} maintenance 6 list {positions}\n')

    def test_push_baseline_requires_maintenance_and_tracking_in_order(self):
        maintenance = ('close', 1, io_errors.PUSH_CLOSE[0])
        tracking = self.site[:3]
        for tail in ([maintenance], [tracking], [maintenance, maintenance, tracking], [tracking, maintenance],
                     [maintenance, tracking, ('close', 8, '../source/late')]):
            with self.assertRaisesRegex(RuntimeError, 'receiver close order'):
                io_errors.push_closes({}, 'client', self.receiver_trace()+tail, None)

    def test_path_local_close_still_needs_its_own_occurrence(self):
        path = '.git/reftable/tmp'
        first, second = [('close', n, path) for n in (1, 2)]
        plans = {'client': [first, ('close', 2, push.LOCK), second]}
        site = (*second, errno.ENOSPC)
        io_errors.push_closes(plans, 'client', [first, second], site)
        for trace in ([second], [first], [second, second], [('close', 1, push.LOCK), second]):
            with self.assertRaisesRegex(RuntimeError, 'shifted push close prefix'):
                io_errors.push_closes(plans, 'client', trace, site)

    def test_stale_child_marker_rejected_before_launch(self):
        with TemporaryDirectory() as td, patch.object(io_errors.subprocess, 'run') as launch:
            base = Path(td)
            hit = base/'injected'
            log = base/'io.log'
            log.write_bytes(b'previous')
            hit.mkdir()
            for target in (None, base, base/'absent'):
                if target:
                    hit.symlink_to(target)
                with self.assertRaisesRegex(RuntimeError, 'preexisting injection marker'):
                    io_errors.run({}, base, base, ['client'], {}, b'', self.site, 'push')
                self.assertEqual(log.read_bytes(), b'previous')
                if target:
                    hit.unlink()
                else:
                    hit.rmdir()
            launch.assert_not_called()

    def test_marker_must_be_a_real_directory_created_by_this_attempt(self):
        with TemporaryDirectory() as td:
            base = Path(td)
            def child(*args, **kwargs):
                (base/'injected').symlink_to(base)
                (base/'io.log').write_bytes(('close '+self.site[2]).encode().ljust(1024, b'\0'))
                return SimpleNamespace(returncode=0, stderr=b'')
            with patch.object(io_errors.subprocess, 'run', child), self.assertRaisesRegex(RuntimeError, 'missed or shifted'):
                io_errors.run({}, base, base, ['client'], {}, b'', self.site, 'push')

    def test_rejected_creation_cannot_publish_or_damage_either_repository(self):
        self.clean['source/.git/objects/ab/cd'] = (0, b'object')
        first = self.received.copy()
        del first[self.ref]
        with self.assertRaisesRegex(RuntimeError, 'unexpected rejected push'):
            push.rejected_image(self.initial, self.clean, first, self.tip)
        first['source/.git/objects/ab/cd'] = (0, b'object')
        push.rejected_image(self.initial, self.clean, first, self.tip)
        entry = first[self.log][1]
        for damage in ({self.ref: self.clean[self.ref]}, {'references': self.clean['references']},
                       {'repo/one': (0, b'other')}, {self.log: (0, entry[:-1])}, {self.log: (0, entry*2)}):
            with self.assertRaises(RuntimeError):
                push.rejected_image(self.initial, self.clean, first | damage, self.tip)

    def test_rejection_needs_a_failed_push_and_no_visible_branch(self):
        site = (*self.receiver_trace()[4], errno.EIO)
        stderr = os.strerror(errno.EIO).encode()+b'\n ! [remote rejected] main -> published (failed to update refs)\n'
        result = SimpleNamespace(returncode=1, stdout=b'', stderr=stderr)
        with TemporaryDirectory() as td, ExitStack() as stack:
            r = SimpleNamespace(base=Path(td), git=lambda *args, **kwargs: b'')
            stack.enter_context(patch.object(writers, 'retry_state', return_value=self.initial))

            def reject(p):
                return push.rejected(r, stack, self.initial, self.clean, 'sha1', site, p, self.tip)

            self.assertEqual(reject(result), (self.initial, None))
            for change in ({'returncode': 0}, {'stdout': b'ok'}, {'stderr': stderr.splitlines()[1]},
                           {'stderr': stderr.splitlines()[0]}, {'stderr': stderr+b'[new branch]'}):
                with self.assertRaisesRegex(RuntimeError, 'wrong push rejection'):
                    reject(SimpleNamespace(**(vars(result) | change)))
            r.git = lambda *args, **kwargs: self.tip.encode()
            with self.assertRaisesRegex(RuntimeError, 'branch is visible'):
                reject(result)

    def test_retry_needs_the_original_prefix_and_one_new_entry(self):
        retry = SimpleNamespace(returncode=0, stdout=b'', stderr=b'To ../source\n * [new branch]      main -> published\n')
        entry = self.clean[self.log][1]
        with TemporaryDirectory() as td:
            r = SimpleNamespace(base=Path(td))
            path = r.base/self.log
            path.parent.mkdir(parents=True)
            path.write_bytes(entry)
            first = self.initial | {self.log: (0, entry)}
            image = self.clean | {self.log: (0, entry*2)}
            with path.open('rb') as held:
                held.read()
                with path.open('ab') as out:
                    out.write(entry)
                push.received_retry(r, self.clean, first, held, retry, image)
                for data in (b'', entry, entry*3):
                    held.seek(len(entry))
                    with self.assertRaisesRegex(RuntimeError, 'exactly one creation'):
                        push.received_retry(r, self.clean, first, held, retry, image | {self.log: (0, data)})
                copy = r.base/'copy'
                copy.write_bytes(entry*2)
                copy.replace(path)
                held.seek(len(entry))
                with self.assertRaisesRegex(RuntimeError, 'original log'):
                    push.received_retry(r, self.clean, first, held, retry, image)

    def test_matching_final_image_does_not_excuse_a_different_git_rejection(self):
        site = (*self.receiver_trace()[4], errno.EIO)
        first = self.initial | {self.log: self.clean[self.log]}

        def trial(opts, writer, *, oracle, baseline, io_site=None):
            self.assertTrue(oracle)
            if not io_site:
                baseline.update(self.clean)
                return self.receiver_trace()
            self.assertEqual(io_site, site)
            return self.initial, self.initial, self.clean

        with self.assertRaisesRegex(RuntimeError, 'different Git receiver input or rejection'):
            push.paired_retry(trial, None, site, self.initial, self.clean, first)

    def test_sender_stack_alone_cannot_prove_receiver_success(self):
        # A retry can repair a missing ref and mask the failure of the first push.
        push.check_image(self.initial, self.clean, self.received, 'append')
        for key in (self.ref, self.log, 'repo/one'):
            for damage in (None, (0, b'truncated')):
                image = self.received.copy()
                if damage is None:
                    del image[key]
                else:
                    image[key] = damage
                self.assertEqual(retry_tables.members(image), retry_tables.members(self.initial))
                with self.assertRaisesRegex(RuntimeError, 'incorrect push image'):
                    push.check_image(self.initial, self.clean, image, 'append')
        with self.assertRaisesRegex(RuntimeError, 'incorrect push image'):
            push.check_image(self.initial, self.clean, self.clean, 'append')

    def test_same_contents_do_not_prove_no_second_update(self):
        with TemporaryDirectory() as td, ExitStack() as stack:
            r = SimpleNamespace(base=Path(td))
            image = self.received | {'repo/.git/refs/remotes': stat.S_IFDIR | 0o755}
            self.clean['repo/.git/refs/remotes'] = image['repo/.git/refs/remotes']
            for key in (self.ref, self.log):
                path = r.base/key
                path.parent.mkdir(parents=True)
                path.write_bytes(image[key][1])
            with patch.object(writers, 'retry_state', return_value=image), patch.object(writers, 'check_peer'):
                for key in (self.ref, self.log):
                    pins = push.acknowledged(r, stack, self.initial, self.clean, 'sha1', 'ref', self.site, self.error, self.tip)
                    push.unchanged(pins, 'ref', self.site)
                    path = r.base/key
                    replacement = r.base/'replacement'
                    replacement.write_bytes(path.read_bytes())
                    replacement.replace(path)
                    with self.assertRaisesRegex(RuntimeError, 'rewrote acknowledged receiver'):
                        push.unchanged(pins, 'ref', self.site)

    def test_success_is_only_for_required_tracking_compaction(self):
        for phase in ('ref', 'log', 'append', 'guard', 'compact'):
            result = SimpleNamespace(returncode=128 if phase == 'compact' else 0, stderr=self.error.stderr)
            with self.subTest(phase=phase), self.assertRaisesRegex(RuntimeError, 'missing push acknowledgement'):
                push.acknowledged(None, None, self.initial, self.clean, 'sha1', phase, self.site, result, self.tip)

    def test_idle_guard_needs_the_complete_image(self):
        lock = ('close', 9, push.LOCK, errno.EIO)
        with patch.object(writers, 'retry_state', return_value=self.received), patch.object(retry_tables, 'compaction_diagnostic'):
            with self.assertRaisesRegex(RuntimeError, 'idle guard failure'):
                push.acknowledged(None, None, self.initial, self.clean, 'sha1', 'guard', lock, self.error, self.tip)

    def test_receiver_waits_for_maintenance_even_on_rejection(self):
        # A fast detached child can finish before check_locks. Check its actual launch too.
        with TemporaryDirectory() as td:
            r = overlap.Repo(Path(td).resolve(), overlap.GIT, {}, False)
            with writers.fixture(r, 'push') as (cmd, data):
                peer = r.base/'source'
                r.git('config core.filesRefLockTimeout 0', cwd=peer)
                lock = peer/'.git/refs/heads/published.lock'
                lock.write_bytes(b'held')
                for expected in (1, 0):
                    trace = r.base/f'receiver-{expected}.json'
                    r.env['GIT_TRACE2_EVENT'] = str(trace)
                    result = r.run(cmd, data)
                    self.assertEqual(result.returncode, expected, result.stderr)
                    events = map(json.loads, trace.read_bytes().splitlines())
                    runs = [e['argv'] for e in events if e['event'] == 'child_start'
                            and e['argv'][1:3] == ['maintenance', 'run']]
                    self.assertEqual(len(runs), 1, runs)
                    self.assertIn('--auto', runs[0])
                    self.assertIn('--no-detach', runs[0])
                    if expected:
                        self.assertIn(b'[remote rejected]', result.stderr)
                        self.assertFalse(r.git('for-each-ref refs/heads/published', cwd=peer))
                        self.assertEqual(lock.read_bytes(), b'held')
                        lock.unlink()
                    writers.check_locks(r)
                writers.check_peer(r, 'push', r.oid(), False)

    def test_receiver_order_and_path_local_closes(self):
        move = ('rename', 1, push.RECEIVED[1])
        maintenance = ('close', 1, '../source/.git/objects/maintenance.lock')
        local = [('write', 1, push.TRACK+'.lock'), ('write', 2, push.TRACK+'.lock'), self.site[:3],
                 ('close', 1, push.LOG+'.lock'), ('write', 3, push.LOG), ('close', 1, push.LOG),
                 ('rename', 2, push.TRACK)]
        self.assertEqual(list(push.phases([move, maintenance]+local, False, set()).values()), ['ref']*3+['log']*4)
        for prefix in ([move], [maintenance, move], [move, maintenance, maintenance],
                       [move, ('close', 2, maintenance[2])], [move, ('close', 1, maintenance[2]+'.wrong')]):
            with self.assertRaisesRegex(RuntimeError, 'receiver maintenance'):
                push.phases(prefix+local, False, set())
        for i in range(1, len(local)+1):
            with self.assertRaisesRegex(RuntimeError, 'receiver maintenance'):
                push.phases([move, *local[:i], maintenance, *local[i:]], False, set())
        for bad in (local, local+[move], [move, move]+local):
            with self.assertRaisesRegex(RuntimeError, 'receiver publication'):
                push.phases(bad, False, set())
        for i, (op, n, path) in enumerate(local):
            for damage in ([], [(op, n+1, path)], [local[i]]*2, [(op, n, path+'.wrong')]):
                with self.assertRaises(RuntimeError):
                    push.phases([move, maintenance]+local[:i]+damage+local[i+1:], False, set())
