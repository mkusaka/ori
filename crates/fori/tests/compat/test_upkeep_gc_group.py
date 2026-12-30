"""A failed detached comparison must retain its first observation and stay red."""
from contextlib import redirect_stdout
import io
import json
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import upkeep_gc_group as group


class DetachedEvidence(unittest.TestCase):
    def test_first_failure(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 'events').write_bytes(b'new trace\n')
            repo = SimpleNamespace(base=root, root=root, dot=root, packs=root, env={})
            trace = b'{"event":"region_enter","category":"maintenance","label":"detach"}\n{"partial"'

            def run(base, kind, tool, case, order, observed):
                tip = b'left' if base.name.startswith('git-') else b'right'
                state = (b'head', tip, b'log', b'object')
                snapshot = (0o644, [(0o644, {'range': (1, 3), ('ref', b'main'): tip})])
                observed.update(repo=repo, trace=trace, receipts=state, stack=snapshot, names=b'object\n')
                return [], state, snapshot

            out = io.StringIO()
            with patch.object(group, 'run', side_effect=run) as calls, redirect_stdout(out), \
                    patch.object(group, 'receipts', side_effect=OSError('later read failed')):
                with self.assertRaisesRegex(AssertionError, 'receipts'):
                    group.paired(root, 0, 'sha256-reftable', 'detach', group.TASKS)
            self.assertEqual(calls.call_count, 2)
            lines = out.getvalue().splitlines()
            for side, tip in [('control', b'left'), ('candidate', b'right')]:
                prefix = f'DETACH trace {side} '
                event, = [json.loads(line[len(prefix):]) for line in lines if line.startswith(prefix)]
                self.assertFalse(event['complete'])
                self.assertEqual(event['events'][0], ['region_enter', 'maintenance', 'detach'])
                self.assertEqual(event['events'][1][0], 'invalid')
                self.assertIn(f'DETACH receipt {side} git refs {tip.hex()}', lines)
                self.assertIn(f'DETACH receipts unavailable {side} candidate OSError', lines)
                image, = [json.loads(line) for line in lines if line.startswith('{')
                          and json.loads(line)['phase'] == 'detach-' + side]
                self.assertEqual(image['layers'][0][1][1][1], {'hex': tip.hex()})
