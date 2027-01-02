"""Check proof selection and control isolation without running a verifier."""

import io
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

    def test_only_workspace_kani_needs_build_libraries(self):
        # Source the same shell code as CI without calling the package manager.
        command = ['sh', '-ec', 'sudo() { echo stub; }; . "$0"', 'compat/verify/ci.sh', 'libraries']
        for ids, calls in [('F01 F233 F241', 0), ('E01', 2), ('F01 E01', 2)]:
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


class KaniSelection(unittest.TestCase):
    plan = run.items_of(proofs.PROOFS)

    def selected(self, path, *args):
        with (patch.object(run, 'git', return_value=path + '\0'),
              patch.object(sys, 'argv', ['run.py', '--changed', 'base', '--list', *args]),
              patch.object(sys, 'stdout', new_callable=io.StringIO) as output):
            run.main()
        return output.getvalue().splitlines()

    def test_fori_standalone_checks_select_their_production_inputs(self):
        with patch.object(run, 'costs', return_value={}):
            names = self.selected('crates/fori/net/src/error/invalid.rs', 'F233', 'F241')
            self.assertEqual([name.split()[0] for name in names], ['F233', 'F233-control1', 'F241', 'F241-control1'])
            self.assertEqual(self.selected('crates/gitcore/src/lib.rs', 'F233', 'F241'), [])

    def test_delta_edit_runs_the_original_even_without_controls(self):
        # CBMC reported checks in patch_delta.rs, but apply moved to a child file.
        names = [name for name, item in self.plan.items() if item[0] == 'E30']
        self.assertEqual(len(names), 3)
        stale = {name: (1, ['crates/gitcore/src/patch_delta.rs']) for name in names}
        with patch.object(run, 'costs', return_value=stale):
            self.assertEqual(self.selected(proofs.DELTA_APPLY, 'E30'), names)
            self.assertEqual(self.selected(proofs.DELTA_APPLY, 'E30', '--no-controls'), names[:1])
            self.assertEqual(self.selected('crates/gitcore/src/patch_delta.rs', 'E30'), names)
            self.assertEqual(self.selected('crates/gitcore/src/preload_index.rs', 'E30'), [])

    def test_named_harness_sees_other_harness_mutation_paths(self):
        # No control on this variant: the LogRecord::key mutation is registered
        # against the deletion case, not the SHA-256 round trip.
        leaf = 'e22_log_hashes_sha256'
        names = [name for name, item in self.plan.items() if item[2].endswith('::' + leaf)]
        self.assertEqual(len(names), 1)
        stale = {names[0]: (1, ['crates/gitcore/src/reftable/record.rs'])}
        with patch.object(run, 'costs', return_value=stale):
            self.assertEqual(self.selected('crates/gitcore/src/reftable/key.rs', leaf), names)
            self.assertEqual(self.selected('crates/gitcore/src/lib.rs', leaf), names)
            self.assertEqual(self.selected(proofs.DELTA_APPLY, leaf), [])

    def test_filtered_kani_comparison_does_not_read_unrequested_verus_roots(self):
        with patch.object(run, 'verus_files', side_effect=AssertionError('unrequested root')):
            self.assertEqual(len(self.selected(proofs.DELTA_APPLY, 'E30')), 3)

    def test_recorded_control_input_is_shared_with_the_whole_harness(self):
        items = {name: item for name, item in self.plan.items() if item[0] == 'E30'}
        proof, first, second = items
        known = {proof: (1, ['main.rs']), first: (1, ['helper.rs']), second: (1, ['other.rs'])}
        with patch.object(run, 'costs', return_value=known), patch.object(run, 'git') as diff:
            for path in ('main.rs', 'helper.rs', 'other.rs'):
                diff.return_value = path + '\0'
                self.assertEqual(run.affected(items, 'base'), items)
            diff.return_value = 'unknown.rs\0'
            self.assertEqual(run.affected(items, 'base'), {})
            # A control can fail before reaching the checks in the original.
            # Neither its locations nor a timing-only positive are a fallback.
            known[proof] = (1, [])
            self.assertEqual(run.affected(items, 'base'), items)
            del known[proof]
            self.assertEqual(run.affected(items, 'base'), items)
            diff.return_value = 'crates/fori/index/src/lib.rs\0'
            self.assertEqual(run.affected(items, 'base'), {})

    def test_changed_target_reselects_unchanged_users(self):
        def table(path):
            return [('A', 'kani', 'a', {'shared'}, [('shared', path, 'old', 'new', 'error')]),
                    ('B', 'kani', 'b', {'shared'}, []), ('C', 'kani', 'c', {'other'}, [])]

        plan = run.items_of(table('new.rs'))
        known = {name: (1, ['common.rs']) for name in plan}
        with (patch.object(run, 'costs', return_value=known),
              patch.object(run, 'git', side_effect=['compat/verify/proofs.py\0', 'PROOFS = ' + repr(table('old.rs'))])):
            self.assertEqual(list(run.affected(plan, 'base')), ['A a', 'A-control1 a', 'B b'])

    def test_shared_labels_keep_all_paths_but_not_verus_inputs(self):
        rows = [(id, tool, id, {'rename'}, [('rename', path, 'old', 'new', 'error')])
                for id, tool, path in [('A', 'kani', 'one.rs'), ('B', 'kani', 'two.rs'), ('V', 'verus', 'three.rs')]]
        inputs = run.kani_inputs(run.items_of(rows), {})
        self.assertEqual(set(inputs), {'A', 'B'})
        for paths in inputs.values():
            self.assertEqual(paths, {'one.rs', 'two.rs', 'crates/gitcore/src/lib.rs'})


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
            finish.return_value = 1, 'error: assertion failed\nverification results:: 0 verified, 1 errors'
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
                    return 1, 'error: postcondition not satisfied\nverification results:: 0 verified, 1 errors'

                finish.side_effect = check_copy
                self.assertEqual(run.verus_control(path, control, log, args)[0], 'failed')
            self.assertEqual(finish.call_count, len(controls))
            unrelated = ('root', 'crates/gitcore/src/lib.rs', 'x', 'y', 'postcondition not satisfied')
            with self.assertRaisesRegex(SystemExit, 'not an input'):
                run.verus_control(path, unrelated, log, args)


class VerusVerdicts(unittest.TestCase):
    log = Path('control.log')
    failure = 'verification results:: 138 verified, 1 errors\n'
    success = 'verification results:: 139 verified, 0 errors\n'
    expected = 'error: postcondition not satisfied\n'
    limit = 'error: function body check: resource limit (rlimit) exceeded; consider rerunning with `--profile` for more details\n'

    def test_expected_error_cannot_mask_an_inconclusive_query(self):
        # One failed query can produce more than one diagnostic. Checking
        # the process status and number of errors alone is insufficient.
        for other in (self.limit, 'error: while loop: resource limit (rlimit) exceeded\n',
                      'error: solver process exited unexpectedly\n', 'error[E0308]: mismatched types\n',
                      "thread 'worker' panicked at proof.rs:10\n", 'fatal runtime error: stack overflow\n'):
            for text in (other + self.expected + self.failure, self.expected + self.failure + other):
                with self.subTest(text=text):
                    status, messages = run.verus_result(1, text, self.log)
                    self.assertIn('postcondition not satisfied', messages)
                    self.assertTrue(status.startswith('no result:'), status)

    def test_multiple_proof_errors_and_warning_footer(self):
        text = (self.expected + 'error: assertion failed\n' + self.failure +
                'error: aborting due to 2 previous errors; 1 warning emitted\n')
        self.assertEqual(run.verus_result(1, text, self.log),
                         ('failed', ['postcondition not satisfied', 'assertion failed']))
        invariant = 'could not show invariant `one_holder` on the `post` state'
        self.assertEqual(run.verus_result(1, f'error: {invariant}\n' + self.failure, self.log),
                         ('failed', [invariant]))

    def test_ambiguous_or_missing_summaries_are_not_verdicts(self):
        for code, text in [(1, self.expected), (1, self.failure), (1, self.success + self.expected),
                           (1, self.expected + self.failure * 2), (0, self.success + self.failure),
                           (0, self.success + self.expected), (0, self.limit + self.success),
                           (0, 'note: ' + self.success), (0, 'verification results:: 0 verified, 0 errors')]:
            with self.subTest(code=code, text=text):
                status, _ = run.verus_result(code, text, self.log)
                self.assertTrue(status.startswith('no result:'), status)

    def test_mixed_failure_is_bad_in_the_share_and_upload(self):
        proof = (0, self.success)
        control = (1, self.expected + self.failure)
        mixed = (1, self.expected + self.limit + self.failure)
        with tempfile.TemporaryDirectory() as directory:
            work = Path(directory)
            result = work / 'share.tsv'
            with (patch.object(run, 'WORK', work), patch.object(run, 'LOGS', work / 'logs'),
                  patch.object(run, 'finish', side_effect=[proof, control, mixed, control]),
                  patch.object(sys, 'argv', ['run.py', '--results', str(result), 'F01']),
                  patch.object(sys, 'stdout', new_callable=io.StringIO) as output,
                  self.assertRaises(SystemExit) as exit_status):
                run.main()
            self.assertEqual(exit_status.exception.code, 1)
            self.assertIn('4 items, 1 without the expected result', output.getvalue())
            bad = [line for line in result.read_text().splitlines() if '\tBAD ' in line]
            self.assertEqual(len(bad), 1)
            self.assertTrue(bad[0].startswith('F01-control2 '))
            self.assertIn('no result: see F01-control2.log', bad[0])
            self.assertIn('resource limit', bad[0])
            self.assertIn('postcondition not satisfied', bad[0])

    def test_inconsistent_success_is_not_cached(self):
        with tempfile.TemporaryDirectory() as directory, patch.object(run, 'finish') as finish:
            tree = Path(directory)
            (tree / 'proof.rs').write_text('fn decision() {}')
            cache = {}
            finish.side_effect = [(0, self.success + self.limit), (0, self.success)]
            args = SimpleNamespace(timeout=5)
            status, *_ = run.verus(tree, 'proof.rs', self.log, args, cache)
            self.assertTrue(status.startswith('no result:'))
            self.assertFalse(cache)
            self.assertEqual(run.verus(tree, 'proof.rs', self.log, args, cache)[0], 'proved')
            self.assertEqual(finish.call_count, 2)


class ProofTotals(unittest.TestCase):
    proof = 'F01 compat/verify/fori_cruft.rs'
    control = 'F01-control1 compat/verify/fori_cruft.rs'

    def total(self, items, results):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / 'items').write_text(''.join(name + '\n' for name in items))
            (root / 'share.tsv').write_text(results)
            command = [sys.executable, str(run.ROOT / 'compat/verify/count.py'), '--total', 'items', 'share.tsv']
            return subprocess.run(command, cwd=root, capture_output=True, text=True)

    def test_total_rechecks_uploaded_control_and_positive(self):
        good = 'postcondition not satisfied'
        limit = VerusVerdicts.limit.removeprefix('error: ').strip()
        for name, status, messages, valid in [
            (self.proof, 'ok proved', '', True),
            (self.proof, 'ok failed', good, False),
            (self.proof, 'ok proved', limit, False),
            (self.control, 'ok failed', good + '; assertion failed', True),
            (self.control, 'ok proved', '', False),
            (self.control, 'ok failed', 'assertion failed', False),
            (self.control, 'ok failed', good + '; ' + limit, False),
            (self.control, 'ok failed', limit + '; ' + good, False),
            (self.control, 'BAD failed', good, False),
            (self.control, 'ok failed', '', False),
        ]:
            with self.subTest(name=name, status=status, messages=messages):
                result = self.total([name], f'{run.RESULT_HEADER}\n{name}\t{status}\t{messages}\t1\t0.0\t\n')
                self.assertEqual(result.returncode, 0 if valid else 1, result.stdout + result.stderr)
                if not valid:
                    self.assertIn('rejected result', result.stdout)

    def test_no_silent_header_or_row_loss(self):
        row = f'{self.proof}\tok proved\t\t1\t0.0\t\n'
        for text, reason in [(row * 2, 'Invalid proof results header'),
                             (run.RESULT_HEADER + '\n' + row * 2, '2 results'),
                             (run.RESULT_HEADER + '\n' + self.proof + '\tok proved\n', 'incomplete row')]:
            with self.subTest(reason=reason):
                result = self.total([self.proof], text)
                self.assertEqual(result.returncode, 1)
                self.assertIn(reason, result.stdout + result.stderr)
                self.assertNotIn('Traceback', result.stderr)

    def test_duplicate_requests_and_unplanned_results_fail(self):
        share = f'{run.RESULT_HEADER}\n{self.proof}\tok proved\t\t1\t0.0\t\n'
        repeated = self.total([self.proof, self.proof], share)
        self.assertEqual(repeated.returncode, 1)
        self.assertIn('2 requests', repeated.stdout)
        extra = self.total([], share)
        self.assertEqual(extra.returncode, 1)
        self.assertIn('not asked for', extra.stdout)

    def test_kani_keeps_its_own_diagnostic_format(self):
        name = next(name for name, item in run.items_of(proofs.PROOFS).items() if item[1] == 'kani' and item[4])
        row = f'{name}\tok failed\trestore exact disposition; panic in restore\t1\t0.1\t\n'
        result = self.total([name], run.RESULT_HEADER + '\n' + row)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_absent_and_partial_uploads_both_fail(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / 'items').write_text(self.proof + '\n' + self.control + '\n')
            command = [sys.executable, str(Path(__file__).resolve().with_name('count.py')), '--total', 'items', 'results']
            missing = subprocess.run(command, cwd=root, capture_output=True, text=True)
            self.assertEqual(missing.returncode, 1)
            self.assertIn('Missing proof results: results', missing.stderr)
            self.assertNotIn('Traceback', missing.stderr)
            (root / 'results').mkdir()
            (root / 'results/one.tsv').write_text(f'{run.RESULT_HEADER}\n{self.proof}\tok proved\t\t1\t0.0\t\n')
            partial = subprocess.run(command, cwd=root, capture_output=True, text=True)
            self.assertEqual(partial.returncode, 1)
            self.assertIn(self.control + ': 0 results', partial.stdout)
            self.assertIn('1 without the expected result', partial.stdout)


class ControlRounds(unittest.TestCase):
    def test_entry_layout_does_not_mask_chunk_rollover(self):
        # A shorter entry can make the filler fit, skipping the intended panic.
        controls = {name: item for name, item in run.items_of(proofs.PROOFS).items()
                    if item[4] and item[2].endswith(('::u01_layout', '::e15_name_is_stored_in_a_new_chunk'))}
        self.assertEqual(len(controls), 2)
        # Check the function-level guard even without any file evidence.
        self.assertEqual(len(run.rounds(controls, {item[2]: set() for item in controls.values()})), 2)

    def test_key_mutation_cannot_supply_the_object_round_trip_failure(self):
        # Dropping a key byte can fail E22's "the record" check before the
        # intended offset-count change is tested.
        plan = run.items_of(proofs.PROOFS)
        controls = {name: item for name, item in plan.items() if item[1] == 'kani' and item[4]
                    and (item[2].endswith('::e22_obj_7') or item[4][0] == 'ObjRecord::decode')}
        self.assertEqual(len(controls), 2)
        groups = run.rounds(controls, run.kani_inputs(plan, {}))
        self.assertEqual(len(groups), 2)
        # Reuse the actual copy directory like the runner. The second round
        # must restore the first mutation even though both edit record.rs.
        path = proofs.RECORD
        original = (run.ROOT / path).read_text()
        with tempfile.TemporaryDirectory() as directory:
            tree = Path(directory)
            for group in groups:
                (entry,) = group.values()
                _, target, old, new, _ = entry[2]
                self.assertEqual(target, path)
                run.broken_copy(tree, [(target, old, new)], [path])
                self.assertEqual((tree / path).read_text(), original.replace(old, new))

    def test_peer_input_conflict_is_symmetric_and_independent_controls_stay_together(self):
        def row(label):
            return label, 'kani', label, {label}, [(label, label + '.rs', 'before', 'after', 'failed')]

        plan = run.items_of([row('A'), row('B'), row('C')])
        controls = {name: item for name, item in plan.items() if item[4]}
        inputs = run.kani_inputs(plan, {'B B': (1, ['A.rs'])})
        for order in (controls, dict(reversed(controls.items()))):
            groups = run.rounds(order, inputs)
            self.assertEqual(len(groups), 2)
            self.assertCountEqual([name for group in groups for name in group], controls.keys())
            self.assertFalse(any('A-control1 A' in g and 'B-control1 B' in g for g in groups))

    def test_inventory_never_mutates_a_known_peer_input(self):
        plan = run.items_of(proofs.PROOFS)
        inputs = run.kani_inputs(plan, run.costs())
        controls = {name: item for name, item in plan.items() if item[1] == 'kani' and item[4]}
        groups = run.rounds(controls, inputs)
        self.assertCountEqual([name for group in groups for name in group], controls.keys())
        for group in groups:
            for name, (harness, uses, _) in group.items():
                for peer, (other, _, mutation) in group.items():
                    if name != peer:
                        self.assertNotEqual(other, harness)
                        self.assertNotIn(mutation[0], uses)
                        self.assertNotIn(mutation[1], inputs[harness], (name, peer))
