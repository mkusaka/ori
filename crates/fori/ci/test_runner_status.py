"""Offline checks for runner interruption triage."""
from contextlib import redirect_stdout
from io import StringIO
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from runner_status import classify, inspect, peak


START = '2026-01-01T01:00:00Z'
END = '2026-01-01T01:03:00Z'
OPEN = dict(started_at=START, completed_at=None, conclusion=None)
JOB = dict(id=1, run_id=2, name='trial', labels=['linux'], runner_id=3,
           status='completed', conclusion='failure', created_at=START,
           started_at=START, completed_at=END, steps=[OPEN])


class RunnerStatus(unittest.TestCase):
    def test_only_assigned_unfinished_steps_suggest_an_interruption(self):
        self.assertEqual(classify(JOB), 'interrupted?')
        for override in (dict(runner_id=0), dict(steps=[]), dict(steps=[dict(OPEN, started_at=None)]),
                         dict(steps=[dict(OPEN, conclusion='cancelled')])):
            self.assertEqual(classify(dict(JOB, **override)), 'unexplained')
        self.assertEqual(classify(dict(JOB, conclusion='cancelled')), 'cancelled')
        self.assertEqual(classify(dict(JOB, status='in_progress', conclusion=None)), 'in_progress')

    def test_failure_wins_even_if_cleanup_loses_contact(self):
        failed = dict(OPEN, completed_at=END, conclusion='failure')
        self.assertEqual(classify(dict(JOB, steps=[failed, OPEN])), 'failed-step')
        self.assertEqual(classify(dict(JOB, steps=[dict(failed, conclusion='success'), OPEN])), 'interrupted?')

    def test_pickup_requires_assignment_and_progress_not_a_queued_timestamp(self):
        step = dict(OPEN, completed_at=END, conclusion='success')
        live = dict(JOB, status='in_progress', conclusion=None, completed_at=None, steps=[step, OPEN])
        queued = dict(live, id=5, started_at=END, runner_id=0, status='queued')
        stalled = dict(live, id=6, started_at=END, steps=[OPEN])
        with TemporaryDirectory() as tmp, redirect_stdout(StringIO()) as output:
            path = Path(tmp) / 'jobs.json'
            path.write_text(json.dumps(dict(total_count=3, jobs=[live, queued, stalled])))
            self.assertEqual(inspect([path]), 1)
            self.assertIn('latest start with a successful step: ' + START + ' job 1', output.getvalue())
            self.assertNotIn('closed job intervals', output.getvalue())

    def test_half_open_intervals_do_not_double_count_runner_handoffs(self):
        self.assertEqual(peak([(1, 2), (2, 3), (2, 2), (3, 1)]), (1, 1))
        self.assertEqual(peak([(1, 3), (2, 3), (3, 4)]), (2, 2))

    def test_queued_timestamp_is_not_a_start_and_missing_evidence_is_not_green(self):
        queued = dict(JOB, id=4, status='queued', conclusion=None, runner_id=0, completed_at=None)
        with TemporaryDirectory() as tmp, redirect_stdout(StringIO()) as output:
            path = Path(tmp) / 'jobs.json'
            path.write_text(json.dumps(dict(total_count=2, jobs=[queued, JOB])))
            self.assertEqual(inspect([path]), 1)
            self.assertIn('unassigned', output.getvalue())
            self.assertIn('peak 1 at ' + START + ' minutes 3.0', output.getvalue())
            with self.assertRaisesRegex(ValueError, 'duplicate job'):
                inspect([path, path])
            path.write_text(json.dumps(dict(total_count=2, jobs=[JOB])))
            with self.assertRaisesRegex(ValueError, 'incomplete'):
                inspect([path])
            for conclusion, expected in [('success', 0), ('skipped', 1), ('failure', 1)]:
                path.write_text(json.dumps(dict(total_count=1, jobs=[dict(JOB, conclusion=conclusion)])))
                self.assertEqual(inspect([path]), expected)
