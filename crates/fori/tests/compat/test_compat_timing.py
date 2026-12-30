"""Exercise compatibility worker accounting without running a scenario matrix."""
from contextlib import redirect_stderr, redirect_stdout
from io import StringIO
import json
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

import results
import run


SECOND = 1_000_000_000


def sample(name, start, duration):
    return dict(scenario=name, result='equal', steps=1, kind='sha1-files',
                timing=dict(start_ns=start * SECOND, elapsed_ns=duration * SECOND, workers=2))


class PoolReplay(unittest.TestCase):
    def setUp(self):
        self.rows = [sample('first', 0, 2), sample('second', 0, 2), sample('long', 2, 5)]
        registry = patch.object(results, 'cases', ['first', 'excluded', 'second', 'long'])
        registry.start()
        self.addCleanup(registry.stop)

    def report(self):
        with redirect_stdout(StringIO()) as out:
            results.timings(self.rows)
        return out.getvalue()

    def test_registry_not_completion_order_and_half_open_intervals(self):
        self.rows.reverse()
        text = self.report()
        self.assertIn('2 slots, peak 2, last finish 7.000s, summed worker time 9.000s', text)
        self.assertIn('registry 7.000s, longest first 5.000s, lower bound 5.000s', text)
        self.assertLess(text.index('`long`'), text.index('`first`'))
        self.assertNotIn('excluded', text)

    def test_last_scenario_need_not_be_the_longest(self):
        self.rows[0] = sample('first', 7, 1)
        text = self.report()
        self.assertIn('last finish 8.000s', text)
        self.assertIn('last scenario `first`', text)
        self.assertIn('- `long`: 5.000s', text)

    def test_idle_time_does_not_inflate_service_time_or_hide_failure(self):
        self.rows[-1] = dict(sample('long', 12, 5), result='failed', steps=0)
        text = self.report()
        self.assertIn('last finish 17.000s, summed worker time 9.000s', text)
        self.assertIn('registry 7.000s', text)
        self.assertIn('start 12.000s, 0 commands, failed', text)

    def test_no_cost_for_missing_or_contradictory_evidence(self):
        for key, value in [('workers', 0), ('workers', 3), ('workers', True), ('elapsed_ns', False),
                           ('elapsed_ns', 0), ('elapsed_ns', 2**63), ('start_ns', 0.5), ('start_ns', -1)]:
            with self.subTest(key=key, value=value), self.assertRaisesRegex(ValueError, 'invalid worker'):
                self.rows[-1] = sample('long', 2, 5)
                self.rows[-1]['timing'][key] = value
                self.report()
        del self.rows[-1]['timing']
        with self.assertRaisesRegex(ValueError, 'missing worker'):
            self.report()
        self.rows[-1] = sample('long', 1, 5)
        with self.assertRaisesRegex(ValueError, 'simultaneous'):
            self.report()

    def test_more_workers_than_tasks_and_work_bound(self):
        self.assertEqual(results.pool_span([3, 5], 1000), 5)
        self.assertEqual(results.pool_span([3, 5], 1), 8)
        self.rows[-1] = sample('long', 2, 2)
        self.assertIn('lower bound 3.000s', self.report())


class WorkerIntervals(unittest.TestCase):
    def invoke(self, timed):
        # One worker makes the synthetic monotonic clock deterministic.
        with TemporaryDirectory() as tmp:
            report = Path(tmp) / 'run.json'
            argv = ['run.py', '--upstream', sys.executable, '--fori', sys.executable,
                    '--jobs', '1', '--kinds', 'sha1-files', '--json', str(report)]
            if timed:
                argv.append('--timings')
            clock = [42]
            remove = run.shutil.rmtree

            def compare(base, git, candidate, kind, scenario, row):
                clock[0] += scenario
                row.update(steps=1, fsck={})
                if scenario == 7:
                    raise RuntimeError('fixture failed')
                return 'equal', ''

            def cleanup(base):
                remove(base)
                clock[0] += 2

            with patch.object(run, 'cases', {'one': 7, 'two': 3}), patch.object(run, 'compare', compare), \
                    patch.object(run.shutil, 'rmtree', cleanup), patch.object(sys, 'argv', argv), \
                    patch.object(run.time, 'monotonic_ns', lambda: clock[0]), redirect_stdout(StringIO()):
                self.assertEqual(run.main(), 1)
            return json.loads(report.read_text())

    def test_timing_requires_a_single_cleaned_panel_before_starting_workers(self):
        base = ['run.py', '--upstream', sys.executable, '--fori', sys.executable, '--timings']
        for args in (['--json', 'unused'], ['--kinds', 'sha1-files'],
                     ['--json', 'unused', '--kinds', 'sha1-files', '--keep']):
            with patch.object(sys, 'argv', base + args), patch.object(run, 'ThreadPoolExecutor') as pool, \
                    redirect_stderr(StringIO()) as errors, self.assertRaises(SystemExit) as error:
                run.main()
            self.assertEqual(error.exception.code, 2)
            self.assertIn('--timings requires', errors.getvalue())
            pool.assert_not_called()

    def test_cleanup_and_failure_included_without_changing_scenarios(self):
        rows = self.invoke(True)
        self.assertEqual([row.pop('timing') for row in rows], [
            dict(workers=1, start_ns=0, elapsed_ns=9), dict(workers=1, start_ns=9, elapsed_ns=5)])
        self.assertEqual([r['result'] for r in rows], ['failed', 'equal'])
        self.assertEqual(rows, self.invoke(False))
