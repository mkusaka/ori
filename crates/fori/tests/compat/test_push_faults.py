"""A local tracking error cannot undo or repeat an acknowledged remote update."""
from contextlib import ExitStack
import errno
import os
from pathlib import Path
import stat
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import patch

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

    def test_idle_guard_needs_the_complete_image(self):
        lock = ('close', 9, push.LOCK, errno.EIO)
        with patch.object(writers, 'retry_state', return_value=self.received), patch.object(retry_tables, 'compaction_diagnostic'):
            with self.assertRaisesRegex(RuntimeError, 'idle guard failure'):
                push.acknowledged(None, None, self.initial, self.clean, 'sha1', 'guard', lock, self.error, self.tip)

    def test_receiver_order_and_path_local_closes(self):
        move = ('rename', 1, push.RECEIVED[1])
        maintenance = ('close', 1, '../source/.git/objects/maintenance.lock')
        local = [('write', 1, push.TRACK+'.lock'), ('write', 2, push.TRACK+'.lock'), self.site[:3],
                 ('close', 1, push.LOG+'.lock'), ('write', 3, push.LOG), ('close', 1, push.LOG),
                 ('rename', 2, push.TRACK)]
        for i in range(len(local)+1):
            trace = [move, *local[:i], maintenance, *local[i:]]
            self.assertEqual(list(push.phases(trace, False, set()).values()), ['ref']*3+['log']*4)
        for bad in (local, local+[move], [move, move]+local):
            with self.assertRaisesRegex(RuntimeError, 'receiver publication'):
                push.phases(bad, False, set())
        for i, (op, n, path) in enumerate(local):
            for damage in ([], [(op, n+1, path)], [local[i]]*2, [(op, n, path+'.wrong')]):
                with self.assertRaises(RuntimeError):
                    push.phases([move]+local[:i]+damage+local[i+1:], False, set())
