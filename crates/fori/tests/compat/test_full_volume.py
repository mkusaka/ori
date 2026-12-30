"""Check the recovery gate without filling a device or requiring a mount."""
from contextlib import redirect_stdout
from io import StringIO
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import faults
import full_volume
import overlap
import writers
from volume_results import review
from test_volume_results import log


class KernelTrace(unittest.TestCase):
    def test_requires_an_errno_result_not_quoted_text(self):
        rows = [b'314 openat(AT_FDCWD, "example = -1 ENOSPC text", O_RDONLY) = -1 ENOENT (Missing)\n',
                b'314 write(7, "x) = -1 ENOSPC (No space)", 24) = -1 EIO (Input/output error)\n',
                b'314 write(7, "x", 1) = -1 ENOSPC (No space',
                b'314 write(7, "x", 1) = -1 EDQUOT (Disk quota exceeded)\n',
                b'314 +++ exited with 128 +++\n']
        self.assertFalse(full_volume.kernel_failure([]))
        self.assertFalse(full_volume.kernel_failure(rows))

    def test_completed_and_resumed_calls_stop_at_first_hit(self):
        for call in (b'432 write(3, "data", 4)', b'433 <... openat resumed> 0666)', b'434 close(9)'):
            def trace():
                yield b'432 access("absent", F_OK) = -1 ENOENT (Missing)\n'
                yield call + b'   = -1 ENOSPC (No space left on device)\n'
                self.fail('read past the first kernel failure')

            with self.subTest(call=call):
                self.assertTrue(full_volume.kernel_failure(trace()))


class KernelRecovery(unittest.TestCase):
    def run_kernel(self, effect):
        output = StringIO()
        argv = ['full_volume.py', '--volume', 'unused', '--upstream', 'git', '--fori', 'fori']
        with (patch.object(sys, 'argv', argv), patch.object(overlap, 'Repo'),
              patch.object(faults, 'effect_trial', effect), redirect_stdout(output)):
            status = full_volume.main()
        return status, output.getvalue().splitlines()

    def test_success_requires_every_eligible_oracle_and_no_private_oracles(self):
        calls = []

        def effect(opts, writer, *, volume, oracle=False, diagnostics=None, volume_refusals=None):
            self.assertEqual(volume_refusals, [] if oracle and writer in full_volume.GIT_REFUSALS else None)
            calls.append((writer, oracle))
            self.assertEqual(volume, Path('unused'))
            self.assertEqual(diagnostics, None if oracle else [])
            return (1 if oracle else 128), 0

        status, rows = self.run_kernel(effect)
        names = [*writers.LOCAL_WRITERS, 'module-absorb']
        self.assertEqual(status, 0, rows)
        expected = []
        receipts = []
        for name in names:
            expected.append((name, False))
            receipts.append(f'kernel retry {name} candidate initial 128 retry 0')
            if name not in writers.NATIVE_RECOVERY:
                expected.append((name, True))
                receipts.append(f'kernel retry {name} Git initial 1 retry 0')
            receipts.append(f'PASS kernel ENOSPC {name} retry 0 {{}}')
        self.assertEqual(calls, expected)
        self.assertEqual(rows, receipts)
        self.assertEqual(review(rows, log(4), names), {'add': 40, 'commit': 42, 'stash': 42})

    def test_verified_git_refusal_is_separate_from_recovery(self):
        refusals = {'reset-keep': 128, 'reset-merge': 128, 'smudge': 1}

        def effect(opts, writer, *, volume_refusals=None, **kwargs):
            if kwargs.get('oracle') and writer in refusals:
                retry = refusals[writer]
                volume_refusals.append((writer, 128, retry))
                return 128, retry
            return 128, 0

        status, rows = self.run_kernel(effect)
        self.assertEqual(status, 0)
        self.assertEqual(sum(row.startswith('PASS ') for row in rows), 10)
        self.assertEqual([row for row in rows if row.startswith('Git retry refused')], [
            f'Git retry refused {name} initial 128 retry {code} state verified' for name, code in refusals.items()])
        with redirect_stdout(StringIO()) as out:
            review(rows, log(4), [*writers.LOCAL_WRITERS, 'module-absorb'])
        self.assertIn('candidate 13 Git 2', out.getvalue())
        self.assertIn('Git retry refused: reset-keep, reset-merge, smudge', out.getvalue())

    def test_refusal_requires_both_results_and_exact_live_proof(self):
        proof = ('smudge', 128, 1)
        for writer, candidate, git, evidence in [
                ('smudge', (128, 0), (128, 1), []), ('smudge', (128, 0), (128, 1), [proof, proof]),
                ('smudge', (128, 0), (128, 0), [proof]), ('smudge', (128, 0), (128, 128), [proof]),
                ('smudge', (1, 0), (128, 1), [proof]), ('smudge', (128, 1), (128, 1), [proof]),
                ('sparse-dirty', (128, 0), (128, 1), [('sparse-dirty', 128, 1)])]:
            def effect(opts, name, *, volume_refusals=None, **kwargs):
                if kwargs.get('oracle'):
                    if volume_refusals is not None:
                        volume_refusals.extend(evidence)
                    return git
                return candidate

            with patch.object(faults, 'effect_trial', effect), redirect_stdout(StringIO()) as out:
                with self.assertRaisesRegex(RuntimeError, 'failed volume recovery'):
                    full_volume.recover(SimpleNamespace(volume=Path('unused')), writer)
                self.assertEqual(out.getvalue(), '')

    def test_observer_without_state_proof_still_runs_and_rejects_raw_refusal(self):
        def legacy(opts, writer, *, volume, oracle=False, diagnostics=None):
            return (128, 1) if oracle and writer == 'smudge' else (128, 0)

        status, rows = self.run_kernel(legacy)
        self.assertEqual(status, 1)
        self.assertEqual(sum(row.startswith('PASS ') for row in rows), 12)
        failed, = [row for row in rows if row.startswith('FAIL ')]
        self.assertIn("'candidate': (128, 0), 'Git': (128, 1)", failed)
        self.assertNotIn('Git retry refused', '\n'.join(rows))

    def test_failure_stays_red_and_later_writers_still_run(self):
        def effect(opts, writer, **kwargs):
            if writer == 'checkout-merge':
                return 128, 128
            if writer == 'reset-keep':
                return 1, 1  # A matching refusal would still not be recovery.
            if writer == 'smudge' and kwargs.get('oracle'):
                return 128, 2
            if writer == 'sparse-dirty' and not kwargs.get('oracle'):
                kwargs['diagnostics'].append('missing advice')
            return 128, 0

        status, rows = self.run_kernel(effect)
        self.assertEqual(status, 1)
        self.assertEqual(sum(row.startswith(('FAIL ', 'PASS ')) for row in rows), len(writers.LOCAL_WRITERS) + 1)
        passed = {row.split()[3] for row in rows if row.startswith('PASS ')}
        self.assertEqual({row.split()[2] for row in rows if row.startswith('kernel retry ')}, passed)
        self.assertEqual([row.split()[2] for row in rows if row.startswith('FAIL volume ')],
                         ['checkout-merge', 'reset-keep', 'sparse-dirty', 'smudge'])
        self.assertIn('missing recovery location', '\n'.join(rows))
        self.assertIn("{'Git': (128, 2)}, 'all initial/retry statuses', {'candidate': (128, 0), 'Git': (128, 2)}",
                      next(row for row in rows if row.startswith('FAIL volume smudge ')))
        self.assertIn("'candidate': (1, 1), 'Git': (1, 1)", '\n'.join(rows))
        self.assertEqual(rows[-3:], ['kernel retry module-absorb candidate initial 128 retry 0',
                                     'kernel retry module-absorb Git initial 128 retry 0',
                                     'PASS kernel ENOSPC module-absorb retry 0 {}'])
        with self.assertRaises(ValueError):
            review(rows, log(4), [*writers.LOCAL_WRITERS, 'module-absorb'])

    def test_invalid_initial_status_and_missing_or_failed_retry(self):
        opts = SimpleNamespace(volume=Path('unused'))
        for result in [(0, 0), (-9, 0), (125, 0), (129, 0), (128, None), (128, -9), (128, 1),
                       (128, ('retry', 128, b'refused'))]:
            for oracle in (False, True):
                replies = [(128, 0), result] if oracle else [result, (128, 0)]
                with self.subTest(oracle=oracle, result=result), patch.object(faults, 'effect_trial', side_effect=replies):
                    with self.assertRaisesRegex(RuntimeError, 'failed volume recovery'):
                        full_volume.recover(opts, 'smudge')

    @unittest.skipUnless(overlap.GIT.is_file(), 'requires the comparison Git')
    def test_actual_retry_status_from_disposable_fixture(self):
        # Simulate only the first failure. The continuation, retry and state checks run normally.
        with TemporaryDirectory() as tmp:
            base = Path(tmp).resolve()
            seed = overlap.Repo(base/'seed', overlap.GIT, {}, False, algorithm='sha1')
            opts = SimpleNamespace(io_errors=True, io_seed=seed, upstream=overlap.GIT, fori=overlap.GIT)
            with patch.object(full_volume, 'run_full', return_value=subprocess.CompletedProcess([], 128, b'', b'')):
                for oracle in (False, True):
                    result = faults.effect_trial(opts, 'reset-keep', volume=base, oracle=oracle)
                    self.assertEqual(result, (128, 0))

            def changed_command(base, root, args, env, data):
                result = subprocess.CompletedProcess(args.copy(), 128, b'', b'')
                args.insert(1, '--no-pager')  # Still succeeds, but is not the same invocation.
                return result

            with patch.object(full_volume, 'run_full', side_effect=changed_command):
                with self.assertRaisesRegex(RuntimeError, 'different volume retry'):
                    faults.effect_trial(opts, 'reset-keep', volume=base)


if __name__ == '__main__':
    unittest.main()
