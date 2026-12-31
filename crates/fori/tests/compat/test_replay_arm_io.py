"""Separate time spent waiting for a free ARM slot from actual idle gaps."""
from contextlib import redirect_stdout
from datetime import datetime, timedelta
import hashlib
from io import StringIO
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
from zipfile import ZipFile, ZipInfo

from io_assignments import VOLUME_CHECKS
from mixed_jobs import io_jobs
from replay_arm_io import replay
from test_durability_results import sample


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

    def report(self, head=HEAD, *, workload=False):
        data = dict(total_count=len(self.jobs), jobs=self.jobs[::-1])
        (self.root / 'jobs.json').write_text(json.dumps(data))
        with redirect_stdout(StringIO()) as output:
            status = replay(self.root, split_head=head, with_workload=workload)
        return status, output.getvalue()

    def pack(self, *, offsets=(0, 2, 6), change=None, rows=None, durability=sample):
        platform = 'ubuntu-24.04-arm'
        artifacts = []
        for row in rows if rows is not None else io_jobs(platform):
            if row['os'] != platform:
                continue
            shard = row['shard']
            trial = self.jobs[2+shard]['steps'][0]
            start = datetime.strptime(trial['started_at'], '%Y-%m-%dT%H:%M:%SZ')
            name = f'writer-errors-{platform}-{shard}'
            path = self.root / (name + '.zip')
            members = [('durability.log', durability(shard))]
            for group in row['writers'].splitlines():
                kind, *writers = group.split()
                lines = [f'{writer} {kind} baseline {{}}' for writer in writers]
                lines.append(f'I/O writers {len(writers)} planned 100 passed 100 failures 0')
                if change and shard == 5:
                    change(lines)
                members.append((kind + '.log', '\n'.join(lines) + '\n'))
            self.assertEqual(len(members), 3)
            with ZipFile(path, 'w') as archive:
                # Member order is unrelated to execution order. Use DOS two-second ticks.
                for (member, text), offset in reversed(list(zip(members, offsets))):
                    stamp = start + timedelta(seconds=offset)
                    archive.writestr(ZipInfo(member, stamp.timetuple()[:6]), text)
            artifacts.append(dict(name=name, id=200+shard, workflow_run=dict(id=42, head_sha=HEAD),
                                  size_in_bytes=path.stat().st_size,
                                  digest='sha256:' + hashlib.sha256(path.read_bytes()).hexdigest()))
        self.manifest = self.root / 'artifacts.json'
        self.manifest.write_text(json.dumps(dict(total_count=6, artifacts=artifacts[::-1])))

    def test_failed_durability_is_not_a_shorter_workload(self):
        self.pack(durability=lambda shard: sample(shard) if shard else b'Traceback\n')
        with self.assertRaisesRegex(ValueError, 'invalid durability evidence: unexpected row 1'):
            self.report(workload=True)

    def test_workload_uses_verified_plan_order_and_planned_not_passed(self):
        self.jobs[-1]['conclusion'] = self.jobs[-1]['steps'][0]['conclusion'] = 'failure'

        def red(lines):
            lines[-1] = lines[-1].replace('passed 100 failures 0', 'passed 80 failures 20')

        self.pack(change=red)
        status, text = self.report(workload=True)
        self.assertEqual(status, 1)
        self.assertEqual(text.count('format job='), 12)
        self.assertIn('format job=8 artifact=205 sha256-reftable', text)
        self.assertIn('approx-seconds=2 planned=100 failures=20 ms/planned=20.0 peer-job=7', text)
        self.assertIn('approx-seconds=4 planned=100 failures=20 ms/planned=40.0 peer-job=7', text)
        self.assertEqual(text.count('relative-ms/planned=1.000'), 12)

    def test_workload_requires_all_six_bound_archives_and_split(self):
        self.pack()
        self.assertEqual(self.report(workload=True)[0], 0)
        for fields in (dict(run_attempt=True), dict(run_id=42.0)):
            with patch.dict(self.jobs[-1], **fields), self.assertRaises(ValueError):
                self.report(workload=True)
        with self.assertRaisesRegex(ValueError, 'requires --split'):
            self.report(None, workload=True)
        path = self.root / 'writer-errors-ubuntu-24.04-arm-5.zip'
        path.write_bytes(b'replaced')
        with self.assertRaisesRegex(ValueError, 'digest mismatch'):
            self.report(workload=True)
        path.unlink()
        with self.assertRaisesRegex(ValueError, 'no-zip'):
            self.report(workload=True)
        self.pack()
        data = json.loads(self.manifest.read_text())
        data['artifacts'][0]['workflow_run']['head_sha'] = 'b'*40
        self.manifest.write_text(json.dumps(data))
        with self.assertRaisesRegex(ValueError, 'wrong run'):
            self.report(workload=True)
        self.assertEqual(self.report()[0], 0)

    def test_workload_rejects_unordered_foreign_or_truncated_member_times(self):
        for offsets in ((-4, 2, 6), (0, 6, 4), (0, 2, 2), (0, 2, 4), (0, 2, 10)):
            self.pack(offsets=offsets)
            with self.subTest(offsets=offsets), self.assertRaisesRegex(ValueError, 'timestamp'):
                self.report(workload=True)

    def test_hash_peer_requires_the_same_writer_order_even_when_counts_match(self):
        rows = list(io_jobs('ubuntu-24.04-arm'))
        peer = next(row for row in rows if row['os'] == 'ubuntu-24.04-arm' and row['shard'] == 5)
        first, second = peer['writers'].splitlines()
        kind, *writers = second.split()
        peer['writers'] = first + '\n' + ' '.join([kind, *reversed(writers)])
        self.pack(rows=rows)
        with patch('replay_arm_io.io_jobs', return_value=rows):
            with self.assertRaisesRegex(ValueError, 'identical writer order'):
                self.report(workload=True)

    def test_no_rates_for_shortcuts_or_lost_verdicts(self):
        def missed(lines):
            lines[0] = 'FAIL ' + lines[0].split()[0] + ' baseline missing'
            lines[-1] = lines[-1].replace('failures 0', 'failures 1')

        def missing(lines):
            lines[-1] = lines[-1].replace('passed 100', 'passed 99')

        def hidden(lines):
            lines[-1] = lines[-1].replace('failures 0', 'failures 1')

        for change, reason in [(missed, 'baseline'), (missing, 'outcomes'), (hidden, 'verdict'),
                               (lambda lines: lines.insert(0, lines.pop()), 'after summary')]:
            self.pack(change=change)
            with self.subTest(reason=reason), self.assertRaisesRegex(ValueError, reason):
                self.report(workload=True)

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
