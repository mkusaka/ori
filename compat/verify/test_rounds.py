"""Check proof selection and control isolation without running a verifier."""

import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import proofs
import run


class ProofSelection(unittest.TestCase):
    def test_fori_edit_does_not_schedule_uncosted_gitcore_harnesses(self):
        items = {name: item for name, item in run.items_of(proofs.PROOFS).items() if item[0] in ('E01', 'F01')}
        cruft = {name: item for name, item in items.items() if item[0] == 'F01'}
        self.assertGreater(len(cruft), 1)
        self.assertGreater(len(items), len(cruft))
        with patch.object(run, 'costs', return_value={}), patch.object(run, 'git') as git:
            git.return_value = proofs.CRUFT_SELECTION + '\0'
            self.assertEqual(run.affected(items, 'base'), cruft)
            git.return_value += 'crates/gitcore/src/lib.rs\0'
            self.assertEqual(run.affected(items, 'base'), items)
            # A new table row still runs even if no Rust file changed.
            git.side_effect = ['compat/verify/proofs.py\0', 'PROOFS = []']
            self.assertEqual(run.affected(items, 'base'), items)

    def test_only_verus_shares_skip_build_libraries(self):
        # Source the same shell code as CI without calling the package manager.
        command = ['sh', '-ec', 'sudo() { echo stub; }; . "$0"', 'compat/verify/ci.sh', 'libraries']
        for ids, calls in [('F01', 0), ('E01', 2), ('F01 E01', 2)]:
            env = dict(os.environ, BEFORE='', SHARE='1/1', IDS=ids)
            output = subprocess.check_output(command, env=env, cwd=run.ROOT, text=True)
            self.assertEqual(output.splitlines(), ['stub'] * calls, ids)

    def test_current_verus_modules_override_stale_costs(self):
        items = {name: item for name, item in run.items_of(proofs.PROOFS).items()
                 if item[0] == 'O01' and item[1] == 'verus'}
        self.assertGreater(len(items), 1)  # Both the proof and its controls.
        stale = {name: (1, ['compat/verify/orders.rs']) for name in items}
        with patch.object(run, 'costs', return_value=stale), patch.object(run, 'git') as diff:
            for path in ('compat/verify/index_laws.rs', 'crates/gitcore/src/read_cache/order.rs'):
                diff.return_value = path + '\0'
                self.assertEqual(run.affected(items, 'base'), items)
            stale.clear()
            diff.return_value = 'compat/verify/prune.rs\0'
            self.assertEqual(run.affected(items, 'base'), {})


class VerusReuse(unittest.TestCase):
    def test_shared_root_keeps_each_control_independent(self):
        items = {name: item for name, item in run.items_of(proofs.PROOFS).items()
                 if item[2] == 'compat/verify/orders.rs'}
        groups = run.shares(items, 3)
        self.assertCountEqual([name for group in groups for name in group], items.keys())
        self.assertEqual(sum(any(not item[4] for item in group.values()) for group in groups), 1)
        self.assertEqual(len(run.work_units(items)), 1 + sum(bool(item[4]) for item in items.values()))

    def test_reuse_requires_unchanged_inputs_and_success(self):
        with tempfile.TemporaryDirectory() as directory, patch.object(run, 'finish') as finish:
            tree = Path(directory)
            (tree / 'proof.rs').write_text('mod decision;\n')
            source = tree / 'decision.rs'
            source.write_text('fn decision() {}')
            log = tree / 'first.log'
            log.write_text('verification results:: 1 verified, 0 errors')
            args = SimpleNamespace(timeout=5)
            cache = {}
            finish.return_value = 0, 'verification results:: 1 verified, 0 errors'
            run.verus(tree, 'proof.rs', log, args, cache)
            run.verus(tree, 'proof.rs', tree / 'second.log', args, cache)
            self.assertEqual(finish.call_count, 1)
            self.assertEqual((tree / 'second.log').read_text(), log.read_text())
            source.write_text('fn changed() {}')
            finish.return_value = 1, 'verification results:: 0 verified, 1 errors'
            for _ in range(2):
                self.assertEqual(run.verus(tree, 'proof.rs', log, args, cache)[0], 'failed')
            self.assertEqual(finish.call_count, 3)

    def test_edit_during_verification_does_not_populate_cache(self):
        with tempfile.TemporaryDirectory() as directory, patch.object(run, 'finish') as finish:
            tree = Path(directory)
            source = tree / 'proof.rs'
            source.write_text('fn first() {}')

            def edit(*args):
                source.write_text('fn other() {}')
                return 0, 'verification results:: 1 verified, 0 errors'

            finish.side_effect = edit
            cache = {}
            run.verus(tree, 'proof.rs', tree / 'proof.log', SimpleNamespace(timeout=5), cache)
            self.assertEqual(cache, {})

    def test_unsupported_imports_disable_reuse(self):
        with tempfile.TemporaryDirectory() as directory, patch.object(run, 'finish') as finish:
            tree = Path(directory)
            (tree / 'proof.rs').write_text('mod outer;\n')
            (tree / 'outer.rs').write_text('mod nested;\n')
            finish.return_value = 0, 'verification results:: 1 verified, 0 errors'
            cache = {}
            for _ in range(2):
                run.verus(tree, 'proof.rs', tree / 'proof.log', SimpleNamespace(timeout=5), cache)
            self.assertEqual(finish.call_count, 2)
            self.assertEqual(cache, {})

    def test_failed_summary_does_not_mask_a_timeout_or_crash(self):
        path = 'compat/verify/fori_cruft.rs'
        text = 'error: postcondition not satisfied\nverification results:: 1 verified, 1 errors\n'
        with patch.object(run, 'finish') as finish:
            for code in (None, -9, 101):
                finish.return_value = code, text
                status, messages, *_ = run.verus(run.ROOT, path, Path('control.log'), SimpleNamespace(timeout=1))
                self.assertTrue(status.startswith('no result:'), status)
                self.assertEqual(messages, [])

    def test_control_copies_only_its_inputs_and_never_reuses_a_proof(self):
        path = 'compat/verify/fori_cruft.rs'
        controls = [item[4] for item in run.items_of(proofs.PROOFS).values() if item[2] == path and item[4]]
        self.assertGreater(len(controls), 1)
        with tempfile.TemporaryDirectory() as directory, patch.object(run, 'finish') as finish:
            log = Path(directory) / 'control.log'
            args = SimpleNamespace(timeout=5)
            for control in controls:
                def check_copy(argv, env, output, timeout):
                    tree = Path(argv[-1]).parents[2]
                    self.assertNotEqual(tree, run.ROOT)
                    self.assertFalse((tree / 'Cargo.toml').exists())
                    _, target, old, new, _ = control
                    self.assertEqual((tree / target).read_text(), (run.ROOT / target).read_text().replace(old, new))
                    return 1, 'verification results:: 0 verified, 1 errors'

                finish.side_effect = check_copy
                self.assertEqual(run.verus_control(path, control, log, args)[0], 'failed')
            self.assertEqual(finish.call_count, len(controls))
            unrelated = ('root', 'crates/gitcore/src/lib.rs', 'x', 'y', 'postcondition not satisfied')
            with self.assertRaisesRegex(SystemExit, 'not an input'):
                run.verus_control(path, unrelated, log, args)


class ProofTotals(unittest.TestCase):
    def test_absent_and_partial_uploads_both_fail(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / 'items').write_text('F09\nF09-control1\n')
            command = [sys.executable, str(Path(__file__).resolve().with_name('count.py')), '--total', 'items', 'results']
            missing = subprocess.run(command, cwd=root, capture_output=True, text=True)
            self.assertEqual(missing.returncode, 1)
            self.assertIn('Missing proof results: results', missing.stderr)
            self.assertNotIn('Traceback', missing.stderr)
            (root / 'results').mkdir()
            (root / 'results/one.tsv').write_text('item\tstatus\tmessage\nF09\tok proved\tproved\n')
            partial = subprocess.run(command, cwd=root, capture_output=True, text=True)
            self.assertEqual(partial.returncode, 1)
            self.assertIn('F09-control1: 0 results', partial.stdout)


class ControlRounds(unittest.TestCase):
    def test_entry_layout_does_not_mask_chunk_rollover(self):
        # A shorter entry can make the filler fit, skipping the intended panic.
        controls = {name: item for name, item in run.items_of(proofs.PROOFS).items()
                    if item[4] and item[2].endswith(('::u01_layout', '::e15_name_is_stored_in_a_new_chunk'))}
        self.assertEqual(len(controls), 2)
        self.assertEqual(len(run.rounds(controls)), 2)
