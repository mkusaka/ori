"""A blocked volume retry must remain a failure with its first image visible."""
from contextlib import redirect_stdout
from io import StringIO
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import faults
import full_volume
import overlap
import writers


class VolumeTransition(unittest.TestCase):
    def test_preexisting_empty_untracked_target_is_not_recovery_space(self):
        # No injection or volume here. Use fresh fixtures, never remove a
        # possible peer file from an interrupted checkout to make retry pass.
        with TemporaryDirectory() as td:
            base = Path(td).resolve()
            seed = overlap.Repo(base/'seed', overlap.GIT, {}, False, algorithm='sha1')
            for writer, status in (('reset-keep', 128), ('reset-merge', 128), ('smudge', 1)):
                for exe in (overlap.GIT, overlap.FORI):
                    for blocked in (True, False):
                        with self.subTest(writer=writer, exe=exe, blocked=blocked), TemporaryDirectory(dir=base) as tmp:
                            repo = overlap.Repo(Path(tmp), exe, {}, False, seed=seed)
                            self.check_transition(repo, writer, status if blocked else 0)

    def check_transition(self, repo, writer, status):
        with writers.fixture(repo, writer) as (command, data):
            target = repo.root/'three'
            self.assertFalse(os.path.lexists(target))
            if status:
                tip = repo.oid()
                index = (repo.dot/'index').read_bytes()
                with target.open('xb') as held:
                    result = repo.run(command, data, exe=repo.exe)
                    self.assertEqual(result.returncode, status, result.stderr)
                    self.assertIn(b'three', result.stderr)
                    self.assertTrue(os.path.samestat(os.fstat(held.fileno()), target.lstat()))
                    self.assertEqual(target.read_bytes(), b'')
                state = writers.volume_transition(repo, index, tip)
                self.assertFalse(state['tracked'])
                self.assertTrue(state['original_head'] and state['original_index'])
            else:
                repo.run(command, data, exe=repo.exe).check_returncode()
                self.assertEqual(repo.oid(), repo.published)
                writers.check_publication(repo, writer)
            self.assertEqual((repo.root/'two').read_bytes(), b'local edit\n')
            writers.check_locks(repo)

    def test_verified_git_refusal_requires_a_real_unchanged_retry(self):
        def interrupt(base, root, args, env, data):
            (root/'three').write_bytes(b'')
            return subprocess.CompletedProcess(args, 128, b'', b'error: unable to write file three\n')

        with TemporaryDirectory() as td:
            base = Path(td).resolve()
            seed = overlap.Repo(base/'seed', overlap.GIT, {}, False, algorithm='sha1')
            opts = SimpleNamespace(io_errors=True, io_seed=seed, upstream=overlap.GIT, fori=overlap.FORI)
            for writer, status in (('reset-keep', 128), ('reset-merge', 128), ('smudge', 1)):
                markers = []
                with (self.subTest(writer=writer), patch.object(full_volume, 'run_full', side_effect=interrupt),
                      redirect_stdout(StringIO()) as out):
                    result = faults.effect_trial(opts, writer, volume=base, oracle=True, volume_refusals=markers)
                    self.assertEqual(result, (128, status))
                    self.assertEqual(markers, [(writer, 128, status)])
                    self.assertEqual(out.getvalue(), '')
            markers = []
            with patch.object(full_volume, 'run_full', side_effect=interrupt):
                with self.assertRaisesRegex(RuntimeError, 'unexpected candidate volume interruption'):
                    faults.effect_trial(opts, 'reset-keep', volume=base, volume_refusals=markers)
            self.assertEqual(markers, [])

    def test_candidate_recovery_has_no_git_receipt(self):
        def interrupt(base, root, args, env, data):
            return subprocess.CompletedProcess(args, 128, b'', b'failed write')

        with TemporaryDirectory() as td:
            base = Path(td).resolve()
            seed = overlap.Repo(base/'seed', overlap.GIT, {}, False, algorithm='sha1')
            opts = SimpleNamespace(io_errors=True, io_seed=seed, upstream=overlap.GIT, fori=overlap.FORI)
            markers = []
            with patch.object(full_volume, 'run_full', side_effect=interrupt):
                for writer in ('reset-keep', 'reset-merge', 'smudge'):
                    result = faults.effect_trial(opts, writer, volume=base, volume_refusals=markers)
                    self.assertEqual(result, (128, 0))
            self.assertEqual(markers, [])

    def test_refusal_is_not_a_status_allowlist(self):
        initial = SimpleNamespace(returncode=128, stdout=b'', stderr=b'error: unable to write file three\n')
        retry = SimpleNamespace(returncode=128, stdout=b'', stderr=(
            b"error: Untracked working tree file 'three' would be overwritten by merge.\n"
            b"fatal: Could not reset index file to revision 'topic'.\n"))
        state = dict(available=57049088, three_bytes=0, tracked=False, original_head=True,
                     original_index=True, local_edit=True)
        original = {Path('two'): (1, 2, 0o100644, 1, b'local edit\n')}
        target = Path('three')
        files = original | {target: (1, 3, 0o100644, 1, b'')}
        args = ['reset-keep', initial, retry, state, state, original, files, files]
        writers.volume_refused(*args)

        def reject(position, value):
            changed = args.copy()
            changed[position] = value
            with self.subTest(position=position, value=value), self.assertRaises(RuntimeError):
                writers.volume_refused(*changed)

        for name in ('reset-hard', 'sparse-dirty', 'smudge'):
            reject(0, name)
        for pos, result in ((1, initial), (2, retry)):
            for change in ({'returncode': 1}, {'returncode': 0}, {'stdout': b'other'}, {'stderr': b'other three'}):
                reject(pos, SimpleNamespace(**(vars(result) | change)))
        for pos in (3, 4):
            for key, value in state.items():
                reject(pos, state | {key: 0 if key == 'available' else not value})
        reject(5, files)
        for pos in (6, 7):
            for entry in ((1, 4, 0o100644, 1, b''), (1, 3, 0o100644, 2, b''), (1, 3, 0o100644, 1, b'peer')):
                reject(pos, files | {target: entry})
            reject(pos, original)
            reject(pos, files | {Path('other'): files[target]})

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
