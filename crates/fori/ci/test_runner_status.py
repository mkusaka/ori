"""Offline checks for runner interruption triage."""
from contextlib import redirect_stdout
from io import StringIO
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from runner_status import classify, inspect, job_times, native_times, peak


START = '2026-01-01T01:00:00Z'
END = '2026-01-01T01:03:00Z'
OPEN = dict(started_at=START, completed_at=None, conclusion=None)
JOB = dict(id=1, run_id=2, run_attempt=1, name='trial', labels=['linux'], runner_id=3,
           status='completed', conclusion='failure', created_at=START,
           started_at=START, completed_at=END, steps=[OPEN])


class Timings(unittest.TestCase):
    def test_step_times_clip_overlaps_and_never_charge_an_open_trial(self):
        def step(name, start, end):
            return dict(name=name, started_at=f'2026-01-01T01:{start}:00Z',
                        completed_at=f'2026-01-01T01:{end}:00Z', conclusion='success')

        steps = [step('Set up job', '00', '01'), step('Run ./crates/fori/ci', '00', '02'), OPEN]
        totals, longest = job_times(dict(JOB, steps=steps))
        self.assertEqual(totals, {'setup': 60, 'native': 60, 'gap': 60})
        self.assertEqual(longest[0], 60)
        steps[-1] = step('Run actions/upload-artifact@pin', '02', '04')
        totals, _ = job_times(dict(JOB, steps=steps))
        self.assertEqual(totals['artifacts'], 60)
        self.assertEqual(sum(totals.values()), 180)

    def test_nested_estimates_stop_at_other_steps_or_a_truncated_log(self):
        with TemporaryDirectory() as tmp:
            path = Path(tmp) / '1.log'
            self.assertFalse(native_times(path))
            commands = ['actions/cache@outside', './crates/fori/ci', 'rustup toolchain install stable',
                        'actions/cache@pin', 'bash crates/fori/ci/upstream.sh', 'actions/cache@pin',
                        'host=$(rustc -vV)', 'host=$(rustc -vV)']
            lines = [f'2026-01-01T01:00:{i:02}.0000000Z ##[group]Run {cmd}\n'
                     for i, cmd in enumerate(commands)]
            path.write_text(''.join(lines))
            self.assertEqual(native_times(path), {'wrapper': 1, 'rustup': 1, 'restore': 2, 'git': 1, 'build': 1})
            path.write_text(''.join(lines) + '2026-01-01T01:00:09.0000000Z ##[group]Run tests\n'
                            '2026-01-01T01:00:15.0000000Z ##[group]Run actions/cache@outside\n')
            self.assertEqual(native_times(path)['build'], 3)

    def test_partial_snapshot_separates_wait_and_overlapping_pool_minutes(self):
        with TemporaryDirectory() as tmp, redirect_stdout(StringIO()) as output:
            path = Path(tmp) / 'jobs.json'
            first = dict(JOB, created_at='2026-01-01T00:59:30Z')
            other = dict(JOB, id=2, runner_id=4, labels=['mac'], completed_at='2026-01-01T01:01:00Z')
            pending = dict(JOB, id=3, runner_id=0, status='queued', conclusion=None, completed_at=None)
            skipped = dict(JOB, id=4, conclusion='skipped')
            path.write_text(json.dumps(dict(total_count=4, jobs=[first, other, pending, skipped])))
            self.assertEqual(inspect([path], timings=True), 1)
            text = output.getvalue()
            self.assertIn('timing partial jobs=2/3 wait=30s minutes=4.00 span=210s last=1', text)
            self.assertIn('combined closed job intervals: peak 2 at ' + START, text)
            self.assertIn('step seconds: gap=240', text)
            self.assertNotIn('job 3 wait=', text)
            self.assertLess(text.index('job 1 wait='), text.index('job 2 wait='))

    def test_success_without_an_assignment_is_not_timing_evidence(self):
        with TemporaryDirectory() as tmp, redirect_stdout(StringIO()) as output:
            path = Path(tmp) / 'jobs.json'
            job = dict(JOB, runner_id=0, conclusion='success')
            path.write_text(json.dumps(dict(total_count=1, jobs=[job])))
            self.assertEqual(inspect([path]), 0)
            self.assertEqual(inspect([path], timings=True), 1)
            self.assertIn('no closed assigned jobs', output.getvalue())

    def test_mixed_attempts_cannot_be_reported_as_one_elapsed_run(self):
        with TemporaryDirectory() as tmp:
            path = Path(tmp) / 'jobs.json'
            path.write_text(json.dumps(dict(total_count=2, jobs=[JOB, dict(JOB, id=2, run_attempt=2)])))
            with self.assertRaisesRegex(ValueError, 'one run attempt'):
                inspect([path], timings=True)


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
