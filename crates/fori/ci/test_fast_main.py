"""Verify the fast-main timing boundaries against small Actions snapshots."""
from contextlib import redirect_stdout
from datetime import datetime, timedelta
from io import StringIO
import json
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from fast_main import CONTROLS, LINT, TESTS, report


def stamp(second):
    return (datetime(2026, 1, 1) + timedelta(seconds=second)).strftime('%Y-%m-%dT%H:%M:%SZ')


class FastMain(unittest.TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.path = Path(temp.name) / 'runs.json'
        self.runs = []

    def sample(self, separate=False, pool='arm'):
        n = len(self.runs) + 1
        run = dict(databaseId=n, headSha=f'{n:040x}', event='push', createdAt=stamp(0),
                   headBranch='main', workflowName='fori', status='completed', conclusion='success')
        self.runs.append(run)
        jobs = []

        def job(role, commands, start, end):
            steps = []
            for i, name in enumerate(['Run actions/checkout@' + 'a'*40, *commands]):
                if name == 'upload':
                    name = 'Run actions/upload-artifact@' + 'b'*40
                steps.append(dict(name=name, conclusion='success', started_at=stamp(start+i),
                                  completed_at=stamp(start+i+1)))
            jobs.append(dict(id=n*10+len(jobs), run_id=n, run_attempt=1, head_sha=run['headSha'],
                             labels=[pool], name=f'{role} (ubuntu-24.04-arm)', status='completed',
                             conclusion='success', runner_id=4, created_at=stamp(400),
                             started_at=stamp(start), completed_at=stamp(end), steps=steps))

        job('lint', LINT if separate else LINT + CONTROLS, 420, 450)
        job('tests', TESTS, 410, 600)
        if separate:
            job('controls', CONTROLS, 610, 630)
        return jobs

    def check(self, *snapshots):
        self.path.write_text(json.dumps(self.runs))
        for n, jobs in enumerate(snapshots, 1):
            path = self.path.parent / str(n) / 'jobs.json'
            path.parent.mkdir(exist_ok=True)
            path.write_text(json.dumps(dict(total_count=len(jobs), jobs=jobs[::-1])))
        with redirect_stdout(StringIO()) as out:
            result = report(self.path)
        return result, out.getvalue()

    def test_run_queue_is_not_a_runner_wait_and_the_deadline_is_strict(self):
        jobs = self.sample()
        status, text = self.check(jobs)
        self.assertEqual(status, 0)
        self.assertIn('runs=1 starts=2 minutes=3.67 span>=600s=1', text)
        self.assertIn('span=600s last=tests', text)
        self.assertIn('longest_run median=190s', text)
        self.assertIn('pre_jobs median=400s', text)
        self.assertIn('tests_wait median=10s', text)
        self.assertIn('control_finish median=431s', text)
        del self.runs[0]['createdAt']
        del self.runs[0]['event']
        _, text = self.check(jobs)
        self.assertIn('jobs-only/event-unknown on-lint', text)
        self.assertIn('span=200s last=tests', text)
        self.assertNotIn('pre_jobs', text)

    def test_never_pool_old_layout_other_labels_or_different_time_origins(self):
        samples = [self.sample(True), self.sample(), self.sample(pool='other'), self.sample()]
        del self.runs[-1]['createdAt']
        status, text = self.check(*samples)
        self.assertEqual(status, 0)
        self.assertEqual(text.count('runs=1 starts='), 4)
        self.assertIn('run standalone arm runs=1 starts=3', text)
        self.assertIn('span=630s last=controls', text)
        self.assertIn('jobs-only on-lint arm runs=1', text)

    def test_exclude_open_cancelled_and_failed_runs_without_reporting_zero_latency(self):
        good = self.sample()
        for status, verdict in [('completed', 'cancelled'), ('pending', ''), ('completed', 'failure')]:
            self.sample()
            self.runs[-1].update(status=status, conclusion=verdict)
        for key, value in [('event', 'schedule'), ('headBranch', 'other'), ('workflowName', 'Proofs')]:
            self.sample()
            self.runs[-1][key] = value
        status, text = self.check(good)
        self.assertEqual(status, 1)
        self.assertEqual(text.count('excluded'), 3)
        self.assertIn('runs=1 starts=2', text)

    def test_nearest_rank_and_ties_do_not_depend_on_listing_order(self):
        snapshots = []
        for end in range(609, 599, -1):
            jobs = self.sample()
            jobs[1]['completed_at'] = stamp(end)
            if end == 600:
                jobs[0]['completed_at'] = stamp(end)
            snapshots.append(jobs)
        _, text = self.check(*snapshots)
        self.assertIn('span median=604.5s p90=608s max=609s', text)
        self.assertIn('span=600s last=lint+tests', text)

    def test_skipped_placeholders_are_not_starts(self):
        jobs = self.sample()
        placeholder = dict(jobs[0], id=19, runner_id=None, name='controls', conclusion='skipped')
        self.assertIn('starts=2', self.check([*jobs, placeholder])[1])
        with self.assertRaises(ValueError):
            self.check([*jobs, dict(placeholder, runner_id=1)])

    def test_bound_both_snapshots_before_reading(self):
        jobs = self.sample()
        self.check(jobs)
        stat = Path.stat
        for filename in ('jobs.json', 'runs.json'):
            def size(path):
                if path.name != filename:
                    return stat(path)
                return SimpleNamespace(st_mode=0o100644, st_size=(8 << 20) + 1)
            with patch.object(Path, 'stat', size), self.assertRaisesRegex(ValueError, 'oversized'):
                report(self.path)

    def test_missing_or_reordered_checks_are_not_faster_samples(self):
        jobs = self.sample()
        for job in jobs:
            for step in job['steps']:
                step['conclusion'] = 'skipped'
                with self.assertRaisesRegex(ValueError, 'inventory'):
                    self.check(jobs)
                step['conclusion'] = 'success'
        jobs[0]['steps'].reverse()
        with self.assertRaisesRegex(ValueError, 'inconsistent step'):
            self.check(jobs)

    def test_wrong_identity_retry_labels_or_synthetic_assignment_are_not_comparable(self):
        lint, tests = self.sample()
        for change in [dict(head_sha='a'*40), dict(run_attempt=2), dict(id=lint['id']),
                       dict(labels=['other']), dict(runner_id=0), dict(name=lint['name']),
                       dict(completed_at=stamp(409)), dict(status='queued')]:
            with self.subTest(change=change), self.assertRaises(ValueError):
                self.check([lint, dict(tests, **change)])
        self.runs[0]['createdAt'] = stamp(401)
        with self.assertRaisesRegex(ValueError, 'after jobs'):
            self.check([lint, tests])
