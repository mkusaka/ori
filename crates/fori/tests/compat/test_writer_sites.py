"""Negative controls for message replacement and receiver trace coverage."""
from contextlib import ExitStack, redirect_stdout
import errno
from io import StringIO
import os
from pathlib import Path
from subprocess import CompletedProcess
from tempfile import TemporaryDirectory
import unittest

import io_errors
import trailer_faults as trailers
import writers


class ReceiverSites(unittest.TestCase):
    def test_require_each_loose_object_at_each_stage(self):
        objects = ['1' * 40, '2' * 40, '3' * 40]
        incoming = '../source/.git/objects/tmp_objdir-incoming/'
        paths = [root + oid[:2] + '/' + oid[2:] for root in (incoming + 'tmp_objdir/', incoming, './objects/')
                 for oid in reversed(objects)]
        events = [('send', 1, 'socket')] + [('link', n, path) for n, path in enumerate(paths, 1)]
        io_errors.check_receiver(events, objects)
        for i in range(len(events)):
            with self.assertRaises(RuntimeError):
                io_errors.check_receiver(events[:i] + events[i+1:], objects)
        for i in range(1, len(events)):
            with self.assertRaises(RuntimeError):
                io_errors.check_receiver(events[:i] + [events[i-1]] + events[i+1:], objects)


class TrailerFaults(unittest.TestCase):
    def setUp(self):
        stack = self.enterContext(ExitStack())
        self.root = Path(stack.enter_context(TemporaryDirectory()))
        trailers.prepare(self.root)
        self.out = self.root/'out'
        self.files = [stack.enter_context((self.out/name).open('rb')) for name in ('first', 'second')]

    def replace(self, i):
        name, mode, _, after = trailers.MESSAGES[i]
        draft = self.out/'draft'
        draft.write_bytes(after)
        draft.chmod(mode)
        draft.replace(self.out/name)

    def test_inventory(self):
        self.assertIn('trailers-in-place', writers.IO_WRITERS)
        self.assertNotIn('trailers-in-place', writers.WRITERS)
        self.assertIn('interpret-trailers', writers.NO_FILE_EFFECT)
        for git, first, second in [(False, 'out/tmp_fori_1_0', 'out/tmp_fori_1_1'),
                                   (True, 'out/git-interpret-trailers-a0BcDe', 'out/git-interpret-trailers-fG1HiJ')]:
            events = trailers.schedule(git)
            raw = [(op, path) for path in (first, second) for op in ('write', 'close')]
            trailers.inventory(events, raw, git)
            self.assertEqual(len(events), 6 if git else 12)
            for i, (op, n, path) in enumerate(events):
                for replacement in ([], [events[i]]*2, [(op, n+1, path)], [(op, n, 'other')]):
                    with self.assertRaises(RuntimeError):
                        trailers.inventory(events[:i] + replacement + events[i+1:], raw, git)
            for invalid in (raw[:2]*2, raw[::-1], raw[:-1], [raw[0], raw[-1], raw[2], raw[1]]):
                with self.assertRaises(RuntimeError):
                    trailers.inventory(events, invalid, git)

    def test_only_git_temporary_suffix_is_variable(self):
        log = self.root/'trace'
        name = 'out/git-interpret-trailers-A2B3Cd'
        records = [('write', name), ('close', name), ('rename', name), ('write', name+'x'), ('write', 'x/'+name)]
        log.write_bytes(b''.join(f'{op} {path}'.encode().ljust(1024, b'\0') for op, path in records))
        self.assertEqual([path for _, _, path in io_errors.sites(log, self.root)], [p for _, p in records])
        self.assertEqual(trailers.target('write', name), 'out/git-interpret-trailers-#')
        for op, path in records[2:] + [('write', 'out/tmp'), ('close', 'out/tmp_graph_123')]:
            with self.assertRaises(RuntimeError):
                trailers.target(op, path)

    def test_deleted_draft_is_only_the_last_close_after_input_failure(self):
        log = self.root/'trace'
        for i, nth in enumerate((5, 7)):
            paths = ['out/first', 'out/second'] * 2 + ['out/first', 'out/tmp_fori_42_0', 'out/second']
            draft = f'out/tmp_fori_42_{i} (deleted)'
            log.write_bytes(b''.join(f'close {p}'.encode().ljust(1024, b'\0') for p in paths[:nth] + [draft]))
            events = list(io_errors.sites(log, self.root, trailers.WRITER))
            with self.assertRaises(RuntimeError):
                trailers.inventory(events, [], False)
            for error in (errno.EIO, errno.ENOSPC):
                failure = CompletedProcess([], 128, b'', b'fatal: ' + os.fsencode(os.strerror(error)))
                site = (*events[nth - 1], error)
                args = self.out, self.files, failure, site
                with redirect_stdout(StringIO()):
                    trailers.failure(*args, False, events)
                with self.assertRaises(RuntimeError):
                    trailers.failure(*args, True, events)
                wrong = ('close', nth + 1, f'out/deleted-{1-i}')
                for bad in (events[:-1] + [wrong], events + events[-1:], events[:-2] + events[-1:]):
                    with self.assertRaises(RuntimeError):
                        trailers.failure(*args, False, bad)
                with self.assertRaises(RuntimeError):
                    trailers.failure(self.out, self.files, failure, (*events[-1], error), False, events)
            for op, path in [('write', draft), ('rename', draft), ('close', draft + ' (deleted)'),
                             ('close', 'out/git-interpret-trailers-123abc (deleted)'), ('close', 'x/' + draft)]:
                with self.assertRaises(RuntimeError):
                    trailers.target(op, path)
            self.replace(i)

    def test_publication_boundary(self):
        failure = CompletedProcess([], 128, b'', b'fatal: ' + os.fsencode(os.strerror(errno.EIO)))
        with redirect_stdout(StringIO()):
            for published in (0, 1, 2):
                for git in (False, True):
                    sites = trailers.schedule(git)
                    for i, event in enumerate(sites):
                        prefix = [e for e in sites[:i+1] if e[0] == event[0]]
                        if not git and i in (5, 9):
                            prefix.append(sites[i+1])
                        args = self.out, self.files, failure, (*event, errno.EIO), git, prefix
                        if published == int(i >= (3 if git else 8)):
                            trailers.failure(*args)
                            with self.assertRaises(RuntimeError):
                                trailers.failure(*args[:-1], prefix[:-1])
                            with self.assertRaises(RuntimeError):
                                trailers.failure(*args[:-1], prefix + [event])
                        else:
                            with self.assertRaises(RuntimeError):
                                trailers.failure(*args)
                if published < 2:
                    self.replace(published)
        trailers.success(self.out, self.files, CompletedProcess([], 0, b'', b''))
        for result in (CompletedProcess([], 1, b'', b''), CompletedProcess([], 0, b'extra', b'')):
            with self.assertRaises(RuntimeError):
                trailers.success(self.out, self.files, result)

    def test_reject_damage(self):
        first = self.out/'first'
        draft = self.out/'tmp'
        draft.write_bytes(b'')
        with self.assertRaises(RuntimeError):
            trailers.check(self.out, self.files, 0)
        draft.unlink()
        first.chmod(0o600)
        with self.assertRaises(RuntimeError):
            trailers.check(self.out, self.files, 0)
        first.chmod(0o640)
        draft.write_bytes(first.read_bytes())
        draft.chmod(0o640)
        draft.replace(first)
        with self.assertRaises(RuntimeError):
            trailers.check(self.out, self.files, 0)

    def test_in_place_overwrite_is_not_atomic_replacement(self):
        (self.out/'first').write_bytes(trailers.MESSAGES[0][3])
        with self.assertRaises(RuntimeError):
            trailers.check(self.out, self.files, 1)
        self.replace(0)
        with self.assertRaises(RuntimeError):
            trailers.check(self.out, self.files, 1)
