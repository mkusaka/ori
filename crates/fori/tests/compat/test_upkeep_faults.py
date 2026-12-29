"""Exercise control isolation without injecting a real process failure."""
from collections import Counter
from contextlib import redirect_stdout
from io import StringIO
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

import upkeep_faults as faults


class RecoveryControls(unittest.TestCase):
    def test_each_recovery_command_has_an_independent_ci_step(self):
        workflow = (Path(__file__).resolve().parents[4] / '.github/workflows/fori-upkeep.yml').read_text()
        job = workflow.split('\n  recovery:', 1)[1].split('\n  stress:', 1)[0]
        self.assertIn("&run-recovery ${{ !cancelled() && steps.oracle.outcome == 'success' }}", job)
        *steps, expiry = job.split('\n      - name: ')[1:]
        self.assertIn("if: ${{ !cancelled() && steps.oracle.outcome == 'success' && endsWith(matrix.kind, '-reftable') }}", expiry)
        self.assertIn('upkeep_expiry.py" --kind \'${{ matrix.kind }}\'', expiry)
        self.assertCountEqual([step.splitlines()[0] for step in steps], faults.COMMANDS.keys())
        for step in steps:
            name = step.splitlines()[0]
            self.assertIn('if: *run-recovery' if step != steps[0] else 'if: &run-recovery', step)
            self.assertIn('upkeep_faults.py" --kind \'${{ matrix.kind }}\' --command ' + name, step)

    def test_failed_control_cannot_mask_candidate_effect(self):
        args = SimpleNamespace(kind='sha1-files', command='pack-refs', git_site=[1], site=[1],
                               error=['EIO'], list=False)
        targets = [('unlink', 1, 'refs', 'refs'), ('rename', 1, 'refs', 'refs')]
        effect = [('skip', 'refs.lock')]
        # Even with the same executable on both sides, only a valid control can excuse an effect.
        with (TemporaryDirectory() as tmp, patch.object(faults, 'FORI', faults.GIT),
              patch.object(faults, 'execute', side_effect=[targets, (2, b''), targets, None]),
              patch.object(faults, 'recover', return_value=effect) as recover):
            with redirect_stdout(StringIO()), self.assertRaises(AssertionError) as failure:
                faults.replay(Path(tmp).resolve(), {}, args)
            self.assertEqual(recover.call_count, 2)
            self.assertEqual(failure.exception.args[0][1], [
                ('control', 1, 'EIO', 2), ('unpaired', 1, 'EIO', effect),
            ])

    def test_one_control_must_cover_every_pin_and_orphan(self):
        pin, orphan = ('pin', '.keep'), ('orphan', '.pack')
        trials = [Counter([pin, orphan]), Counter([pin, pin])]
        self.assertEqual(faults.extra_effects([pin, pin], trials), [])
        self.assertEqual(faults.extra_effects([orphan, orphan], trials), [orphan])
        self.assertTrue(faults.extra_effects([pin, pin, orphan], trials))
        self.assertEqual(faults.extra_effects([pin, pin], []), [pin, pin])


class RetryOwnership(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.repo = Mock(dot=self.root, packs=self.root)
        self.stage = self.root / 'packed-refs.new'
        self.lock = self.root / 'packed-refs.lock'
        self.lock.write_bytes(b'lock')
        self.stage.write_bytes(b'staged')
        self.denied = SimpleNamespace(returncode=128, stderr=b'packed-refs.lock')
        self.blocked = SimpleNamespace(returncode=128, stderr=b'packed-refs.new')

    def recover(self):
        with (redirect_stdout(StringIO()), patch.object(faults, 'verify'), patch.object(faults, 'result', return_value=1)):
            return faults.recover(self.repo, faults.GIT, 'pack-refs --all', None, None, [1])

    def test_only_unchanged_named_stage_can_be_a_matched_blocker(self):
        self.repo.run.side_effect = [self.denied, self.blocked]
        self.assertEqual(self.recover(), [('blocked-stage', 128)])
        self.assertFalse(self.lock.exists())
        self.assertEqual(self.stage.read_bytes(), b'staged')

    def test_same_inode_rewrite_is_not_the_original_obstruction(self):
        def retry(*args, **kwargs):
            if self.lock.exists():
                return self.denied
            self.stage.write_bytes(b'edited')
            return self.blocked

        self.repo.run.side_effect = retry
        with self.assertRaisesRegex(AssertionError, 'changed staging file'):
            self.recover()
        self.assertEqual(self.stage.read_bytes(), b'edited')

    def test_success_with_staging_debris_is_incomplete(self):
        self.repo.run.side_effect = [self.denied, SimpleNamespace(returncode=0, stderr=b'')]
        self.assertEqual(self.recover(), [('incomplete', 0)])
        self.assertEqual(self.stage.read_bytes(), b'staged')

    def test_same_suffix_files_survive_inventory_as_distinct_effects(self):
        self.stage.unlink()
        self.lock.unlink()
        for name in ('a.keep', 'b.keep', 'a.pack', 'b.pack'):
            (self.root / name).touch()
        self.repo.run.return_value = SimpleNamespace(returncode=0, stderr=b'')
        self.assertCountEqual(self.recover(), [('pin', '.keep'), ('orphan', '.pack')] * 2)

    def test_equal_byte_lock_substitution_survives_retry(self):
        replacement = self.root / 'replacement'
        replacement.write_bytes(self.lock.read_bytes())
        inode = replacement.stat().st_ino

        def retry(*args, **kwargs):
            replacement.replace(self.lock)
            return self.denied

        self.repo.run.side_effect = retry
        with self.assertRaisesRegex(AssertionError, 'lock changed'):
            self.recover()
        self.assertEqual(self.lock.stat().st_ino, inode)

    def test_nonprivate_stage_stops_before_retry_or_lock_removal(self):
        self.stage.unlink()
        self.stage.symlink_to(self.lock)
        with self.assertRaisesRegex(AssertionError, 'not a private file'):
            self.recover()
        self.repo.run.assert_not_called()
        self.assertTrue(self.stage.is_symlink())
        self.assertEqual(self.lock.read_bytes(), b'lock')
