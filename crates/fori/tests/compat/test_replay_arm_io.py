"""Separate time spent waiting for a free ARM slot from actual idle gaps."""
from contextlib import redirect_stdout
from datetime import datetime, timedelta
from io import StringIO
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from io_assignments import VOLUME_CHECKS
from replay_arm_io import replay


HEAD = 'a' * 40


def stamp(seconds):
    return (datetime(2026, 1, 1) + timedelta(seconds=seconds)).strftime('%Y-%m-%dT%H:%M:%SZ')


def step(name, start, end):
    return dict(name=name, started_at=stamp(start), completed_at=stamp(end), conclusion='success')


class SplitQueues(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name) / '42'
        self.root.mkdir()
        self.jobs = []
        self.add('io-linux-tools', 0, 20, [])
        volume = [step(name, 20 + i, 21 + i) for i, name in enumerate(VOLUME_CHECKS)]
        volume.append(step('Publish writer-errors-ubuntu-24.04-volume', 24, 25))
        self.add('writer errors ubuntu-24.04 volume', 0, 30, volume)
        # Shard 1 runs before 0; shard 3 starts exactly when 0 finishes.
        for shard, start in enumerate((35, 21, 31, 45, 44, 56)):
            suffix = f'writer-errors-ubuntu-24.04-arm-{shard}'
            phases = [step('Trial ' + suffix, start + 1, start + 8),
                      step('Publish ' + suffix, start + 8, start + 9)]
            self.add(f'writer errors ubuntu-24.04-arm {shard}', start, start + 10, phases)

    def add(self, name, start, end, steps):
        self.jobs.append(dict(step(name, start, end), id=len(self.jobs)+1, steps=steps, status='completed',
                              labels=['linux'], runner_id=4, run_id=42, run_attempt=1, head_sha=HEAD))

    def report(self, head=HEAD):
        data = dict(total_count=len(self.jobs), jobs=self.jobs[::-1])
        (self.root / 'jobs.json').write_text(json.dumps(data))
        with redirect_stdout(StringIO()) as output:
            status = replay(self.root, split_head=head)
        return status, output.getvalue()

    def test_dependency_delay_is_not_idle_and_matrix_order_is_not_pickup_order(self):
        status, text = self.report()
        self.assertEqual(status, 0)
        self.assertIn('direct delay=0s idle=5s trials=21s publish=3s other=6s tail=35s', text)
        self.assertIn('after-volume delay=10s idle=6s trials=21s publish=3s other=6s tail=46s', text)
        self.assertIn('observed Linux tail=46s', text)
        self.assertIn('direct job=3 gap=4s', text)
        self.assertIn('direct job=6 gap=0s', text)

    def test_keep_failed_volume_and_writer_trials_with_successful_uploads(self):
        for job in self.jobs[1:3]:
            job['conclusion'] = job['steps'][0]['conclusion'] = 'failure'
        status, text = self.report()
        self.assertEqual(status, 1)
        self.assertIn('volume job=2 trials=4s publish=1s', text)
        self.assertIn('direct job=3 gap=4s trial=7s', text)

    def test_cannot_charge_setup_or_publication_failure_as_a_short_trial(self):
        job = self.jobs[-1]
        trial, publish = job['steps']
        for steps in ([publish], [trial], [dict(trial, conclusion='skipped'), publish],
                      [dict(trial, completed_at=trial['started_at']), publish],
                      [trial, dict(publish, started_at=trial['started_at'])],
                      [trial, dict(publish, conclusion='failure')],
                      [dict(step('Restore', 56, 57), conclusion='failure'), trial, publish]):
            status = 'failure' if any(s['conclusion'] == 'failure' for s in steps) else 'success'
            with self.subTest(steps=steps), patch.dict(job, steps=steps, conclusion=status), self.assertRaises(ValueError):
                self.report()
        self.jobs[1]['steps'].pop(1)
        with self.assertRaisesRegex(ValueError, 'incomplete trials'):
            self.report()

    def test_overlapping_same_slot_or_early_deferred_job_is_not_a_valid_split(self):
        for index, start in ((2, 30), (4, 29)):
            with patch.dict(self.jobs[index], started_at=stamp(start)), self.assertRaises(ValueError):
                self.report()

    def test_matching_nonnumeric_directory_is_not_a_run(self):
        self.root = self.root.rename(self.root.with_name('fake'))
        for job in self.jobs:
            job['run_id'] = self.root.name
        with self.assertRaisesRegex(ValueError, 'matching run'):
            self.report()

    def test_wrong_run_attempt_revision_and_pool(self):
        with self.assertRaisesRegex(ValueError, 'checkout'):
            self.report('b' * 40)
        with patch.dict(self.jobs[-1], labels=['other']), self.assertRaisesRegex(ValueError, 'labels'):
            self.report()
        for key, value in [('run_attempt', 2), ('run_id', 43), ('head_sha', 'abcd')]:
            for job in self.jobs:
                job[key] = value
            with self.assertRaises(ValueError):
                self.report(value if key == 'head_sha' else HEAD)
            for job in self.jobs:
                job[key] = dict(run_attempt=1, run_id=42, head_sha=HEAD)[key]
