"""A valid interrupted GC stack is not necessarily valid at the injected call."""
import errno
from contextlib import ExitStack
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import gc_faults as gc
import io_errors
import retry_tables as tables
import writers


class Expiry(unittest.TestCase):
    def setUp(self):
        header = {'version': 1, 'width': 20}
        zero = '0'*40
        live = {('log', name, i): (zero, '1'*40, b'user', b'', 1, 0, b'create\n')
                for i, name in enumerate(tables.LOGS, 2)}
        self.old = header | {'range': (1, 4)} | live
        marker = (zero, zero, b'', b'', 0, 0, b'\n')
        expiry = header | {'range': (5, 7)} | dict.fromkeys(live)
        for i, name in enumerate(tables.LOGS, 5):
            expiry['log', name, i] = marker
        seed = {tables.LIST: (420, b'old.ref\n'), tables.ROOT+'old.ref': (420, self.old)}
        self.initial = tables.assemble(seed, [self.old]) | {'references': {}}
        self.clean = tables.assemble(seed, [self.old, expiry]) | {'references': {}}
        first = header | {'range': (5, 5), ('log', b'HEAD', 2): None, ('log', b'HEAD', 5): (*marker[:-1], b'')}
        self.once = tables.assemble(seed, [self.old, first]) | {'references': {}}

    def test_valid_but_wrong_prefix(self):
        # The retry predictor accepts both nonempty prefixes without knowing the site.
        for image in (self.once, self.clean):
            tables.expected(self.clean, image, 'gc-full', {})
        cases = [(gc.BASE, self.initial), (gc.BASE+((5, 5),), self.once), (gc.BASE+((5, 7),), self.clean)]
        for ranges, expected in cases:
            gc.check_image(self.clean, expected, ranges)
            for _, other in cases:
                if expected != other:
                    with self.assertRaisesRegex(RuntimeError, 'wrong expiry prefix'):
                        gc.check_image(self.clean, other, ranges)

    def test_same_end_different_compaction(self):
        split = gc.BASE + ((5, 5), (6, 6))
        merged = gc.BASE + ((5, 6),)
        for actual, expected in ((split, merged), (merged, split)):
            layers, _ = tables.gc(self.clean, actual)
            image = tables.assemble(self.clean, layers) | {'references': {}}
            tables.expected(self.clean, image, 'gc-full', {})
            with self.assertRaisesRegex(RuntimeError, 'wrong expiry prefix'):
                gc.check_image(self.clean, image, expected)

    def test_only_successful_list_moves_advance_the_prefix(self):
        # Generate syscall ordinals with the actual tracer decoder.
        pid = '.git/gc.pid.lock'
        events = [('write', pid)]*3 + [('close', pid), ('rename', '.git/gc.pid'), ('close', gc.LOCK)]
        for low, high in ((5, 5), (6, 6), (5, 6), (7, 7), (5, 7)):
            if low != high:
                events.extend([('close', gc.table((high, high))+'.lock'),
                               ('close', gc.table((5, high-1))+'.lock'), ('close', gc.LOCK)])
            events += [('write', gc.TMP)] + [('write', gc.LOCK)]*3
            events += [('close', gc.LOCK), ('close', gc.TMP), ('link', gc.table((low, high))), ('rename', gc.LIST)]
            if high == 5:
                events.append(('close', gc.LOCK))
        events.append(('write', '.git/objects/pack/tmp'))
        with patch.object(io_errors, 'records', return_value=events):
            trace = list(io_errors.sites(None, None, 'gc-full'))
        plan = gc.phases(trace)
        self.assertEqual(plan['rename', 2, gc.LIST], ('append', gc.BASE))
        self.assertEqual(plan['close', 5, gc.LOCK], ('idle', gc.BASE+((5, 5),)))
        self.assertEqual(plan['rename', 4, gc.LIST], ('compact', gc.BASE+((5, 5), (6, 6))))
        self.assertEqual(plan['write', 16, gc.TMP], ('append', gc.BASE+((5, 6),)))
        self.assertEqual(plan[trace[-1]], ('objects', gc.BASE+((5, 7),)))
        for i, (op, n, path) in enumerate(trace):
            for damage in ([], [(op, n+1, path)], [trace[i]]*2, [(op, n, path+'.wrong')]):
                with self.assertRaisesRegex(RuntimeError, 'unexpected GC expiry'):
                    gc.phases(trace[:i]+damage+trace[i+1:])

    def test_equal_bytes_do_not_prove_ownership(self):
        with TemporaryDirectory() as td, ExitStack() as stack:
            r = SimpleNamespace(dot=Path(td))
            folder = r.dot/'reftable'
            folder.mkdir()
            name = self.initial[tables.LIST][1].decode().strip().replace('SALT', '01234567')
            (folder/'tables.list').write_text(name+'\n')
            (folder/name).write_bytes(b'original')
            args = (r, 'sha1', (self.clean, ('start', gc.BASE)), SimpleNamespace(stderr=b''),
                    ('write', 1, '.git/gc.pid.lock', errno.EIO))
            for path in (folder/name, folder/'tables.list'):
                state = gc.Expiry(r, stack)
                with patch.object(writers, 'retry_state', return_value=self.initial):
                    state.check(*args)
                    replacement = folder/'replacement'
                    replacement.write_bytes(path.read_bytes())
                    replacement.replace(path)
                    with self.assertRaisesRegex(RuntimeError, 'wrong manifest generation'):
                        state.check(*args)
