"""A blocked volume retry must remain a failure with its first image visible."""
from contextlib import redirect_stdout
import hashlib
from io import StringIO
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import faults
import io_errors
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

    def test_successful_retry_checks_the_whole_publication(self):
        with TemporaryDirectory() as td:
            base = Path(td).resolve()
            seed = overlap.Repo(base/'seed', overlap.GIT, {}, False, algorithm='sha1')
            for writer in ('reset-keep', 'reset-merge', 'smudge'):
                with self.subTest(writer=writer), TemporaryDirectory(dir=base) as tmp:
                    repo = overlap.Repo(Path(tmp), overlap.FORI, {}, False, seed=seed)
                    with writers.fixture(repo, writer) as (command, data):
                        self.check_recovered_files(repo, writer, command, data)

    def check_recovered_files(self, repo, writer, command, data):
        tip = repo.oid()
        original = io_errors.physical_tree(repo.root)
        result = repo.run(command, data, exe=repo.exe)
        args = repo, writer, tip, original, result
        writers.volume_recovered(*args)
        for stream in (b'', b'other\n', b'M\ttwo\nM\ttwo\n'):
            if stream != result.stdout:
                wrong = subprocess.CompletedProcess(result.args, 0, stream, result.stderr)
                with self.assertRaisesRegex(RuntimeError, 'wrong volume retry output'):
                    writers.volume_recovered(*args[:-1], wrong)
        head = repo.dot/'logs/HEAD'
        branch = repo.dot/'logs/refs/heads/main'
        prior = repo.dot/'ORIG_HEAD'
        line = head.read_bytes().splitlines(keepends=True)[-1]
        wrong = line.replace(tip.encode(), repo.published.encode(), 1)
        self.assertNotEqual(line, wrong)
        for path, content in [(head, head.read_bytes()+line), (head, head.read_bytes()[:-len(line)]+wrong),
                              (branch, branch.read_bytes()+line), (prior, repo.published.encode()+b'\n'),
                              (repo.root/'extra', b'peer\n')]:
            old = path.read_bytes() if path.exists() else None
            path.write_bytes(content)
            with self.subTest(path=path.name), self.assertRaisesRegex(RuntimeError, 'volume publication|unrelated volume'):
                writers.volume_recovered(*args)
            if old is None:
                path.unlink()
            else:
                path.write_bytes(old)
        for path in (repo.dot/'index', head):
            alias = repo.base/'alias'
            os.link(path, alias)
            with self.assertRaisesRegex(RuntimeError, 'volume publication|shared volume'):
                writers.volume_recovered(*args)
            alias.unlink()
        # Preserve the original inode outside the checked tree during substitution.
        for path in (repo.root/'two', repo.dot/'config', repo.dot/'refs/heads/topic'):
            saved = repo.base/'saved'
            path.rename(saved)
            path.write_bytes(saved.read_bytes())
            path.chmod(saved.stat().st_mode)
            with self.assertRaisesRegex(RuntimeError, 'changed unrelated volume files'):
                writers.volume_recovered(*args)
            saved.replace(path)
        writers.volume_recovered(*args)
        # Linking the checkout changes its ctime even after removing the alias.
        # Keep it last so it cannot mask a separate index corruption.
        index = repo.dot/'index'
        valid = index.read_bytes()
        prior = original[Path('.git/index')][-1]
        # The v2 SHA-1 fixture has three 72-byte entries. Alter a stale
        # timestamp without changing its classification or the staged blob.
        self.assertEqual(valid[12+2*72+62:12+2*72+66], b'two\0')
        for offset in (12+2*72, valid.index(b'TREE', 12+3*72)+13):
            changed = bytearray(valid[:-20])
            changed[offset] ^= 1
            with self.assertRaisesRegex(RuntimeError, 'wrong volume retry index'):
                writers.volume_index(repo, prior, bytes(changed)+hashlib.sha1(changed).digest())
        with self.assertRaisesRegex(RuntimeError, 'wrong volume retry index'):
            writers.volume_index(repo, prior, valid[:-1]+bytes([valid[-1]^1]))
        repo.git('update-index --assume-unchanged two')
        self.assertFalse(repo.git('diff --cached --name-only HEAD'))
        with self.assertRaisesRegex(RuntimeError, 'wrong volume retry index'):
            writers.volume_recovered(*args)
        index.write_bytes(valid)
        writers.volume_recovered(*args)
        target = repo.root/'three'
        os.link(target, repo.base/'alias')
        with self.assertRaisesRegex(RuntimeError, 'wrong volume publication'):
            writers.volume_recovered(*args)
        (repo.base/'alias').unlink()
        target.write_bytes(b'other\n')
        with self.assertRaisesRegex(RuntimeError, 'wrong volume publication'):
            writers.volume_recovered(*args)

    def test_effect_trial_never_returns_success_after_retry_damage(self):
        run = subprocess.run
        command = None

        def interrupt(base, root, args, env, data):
            nonlocal command
            command = args.copy()
            return subprocess.CompletedProcess(args, 128, b'', b'failed write')

        def damage(args, *a, **kw):
            result = run(args, *a, **kw)
            if args == command:
                self.assertEqual(result.returncode, 0)
                log = kw['cwd']/'.git/logs/HEAD'
                with log.open('ab') as out:
                    out.write(log.read_bytes().splitlines(keepends=True)[-1])
            return result

        with TemporaryDirectory() as td:
            base = Path(td).resolve()
            seed = overlap.Repo(base/'seed', overlap.GIT, {}, False, algorithm='sha1')
            opts = SimpleNamespace(io_errors=True, io_seed=seed, upstream=overlap.GIT, fori=overlap.FORI)
            markers = []
            with (patch.object(full_volume, 'run_full', side_effect=interrupt),
                  patch.object(subprocess, 'run', side_effect=damage)):
                for oracle in (False, True):
                    command = None
                    with self.assertRaisesRegex(RuntimeError, 'wrong volume publication'):
                        faults.effect_trial(opts, 'reset-merge', volume=base, oracle=oracle, volume_refusals=markers)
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
