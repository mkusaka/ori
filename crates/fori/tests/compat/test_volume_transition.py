"""A blocked volume retry must remain a failure with its first image visible."""
from contextlib import redirect_stdout
from io import StringIO
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import faults
import full_volume
import overlap


class VolumeTransition(unittest.TestCase):
    def test_refused_checkout_records_both_images_without_credit(self):
        def obstruction(base, root, args, env, data):
            (root/'three').write_bytes(b'peer\n')
            return subprocess.CompletedProcess(args, 128, b'', b'initial refusal')

        with TemporaryDirectory() as td:
            base = Path(td).resolve()
            seed = overlap.Repo(base/'seed', overlap.GIT, {}, False, algorithm='sha1')
            opts = SimpleNamespace(io_errors=True, io_seed=seed, upstream=overlap.GIT, fori=overlap.GIT)
            for writer, status in (('reset-keep', 128), ('reset-merge', 128), ('smudge', 1)):
                out = StringIO()
                with (self.subTest(writer=writer), patch.object(full_volume, 'run_full', side_effect=obstruction),
                      redirect_stdout(out)):
                    result = faults.effect_trial(opts, writer, volume=base, oracle=True)
                    self.assertEqual(result, (128, status))
                    line = out.getvalue()
                    self.assertTrue(line.startswith(f'volume refusal {writer} Git initial 128 '), line)
                    self.assertIn(f' retry {status} ', line)
                    for field in ("'three_bytes': 5", "'tracked': False", "'original_index': True",
                                  "'original_head': True", "'local_edit': True", "'available': "):
                        self.assertEqual(line.count(field), 2, line)
                    self.assertTrue(line.endswith('names target True\n'))
                    self.assertNotIn('PASS', line)
                    self.assertNotIn('peer', line)
