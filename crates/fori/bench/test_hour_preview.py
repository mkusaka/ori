"""Exercise the early Linux report with tiny synthetic rows, not benchmark processes."""
from contextlib import redirect_stdout
import hashlib
from io import StringIO
import json
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
from textwrap import dedent
import unittest

import bench
from client_receipt import record
from hour_preview import LINUX, preview
from test_check_samples import HERE, plan


class HourPreview(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.cli = self.root / 'target/aarch64-unknown-linux-gnu/release/fori'
        self.cli.parent.mkdir(parents=True)
        self.cli.write_bytes(b'release')
        self.digest = hashlib.sha256(self.cli.read_bytes()).hexdigest()
        line = f'{self.digest}  {self.cli.relative_to(self.root)}\n'
        self.producer = hashlib.sha256(line.encode()).hexdigest()
        schedule = plan('fori-ci/bench-hour-test')
        self.replicas, self.shards = schedule['linux'], schedule['shards']
        ops = {label: (group, starts) for group, label, _, _, starts in bench.OPS}
        for replica in self.replicas:
            for shard in self.shards:
                directory = self.root / f"raw-{LINUX}-{replica['job']}-{shard['id']}"
                directory.mkdir()
                rows = []
                for op in shard['ops'].split():
                    group, starts = ops[op]
                    arm = dict(wall_ns=1000, cpu_s=0.000001, rss_bytes=1024)
                    if group == 'Network':
                        arm.update(server_ns=100, server_calls=1)
                    rows.append(dict(name=f"{shard['size']}/{op}/plain", group=group, starts=starts,
                                     reference='plain', state='ok', cold=False, pairs=[dict(a=arm, b=arm)] * 20,
                                     host=dict(cpu='other' if replica['job'] == 3 else 'common',
                                               candidate_sha256=self.digest)))
                self.save(directory, rows)
        self.first = self.root / f'raw-{LINUX}-1-hour-go'
        self.rows = json.loads((self.first / 'samples.json').read_bytes())

    def save(self, directory, rows):
        (directory / 'samples.json').write_text(json.dumps(rows))
        (directory / 'client.json').unlink(missing_ok=True)
        record(directory, self.cli, self.root, directory.name, '12', 'a' * 40, self.producer)

    def reject(self, reason):
        with redirect_stdout(StringIO()) as report, self.assertRaisesRegex(ValueError, reason):
            preview(self.root, self.replicas, self.shards, '12', 'a' * 40, self.producer)
        self.assertEqual(report.getvalue(), '')

    def test_report_runs_before_mac_without_changing_the_final_join(self):
        workflow = (HERE.parents[2] / '.github/workflows/fori-bench.yml').read_text()
        job, final = workflow.split('\n  hour-linux:\n')[1].split('\n  join:\n')
        self.assertIn('needs: [plan, linux-tools, sample]', job)
        self.assertIn("!startsWith(github.ref_name, 'fori-ci/bench-hour-perf13-')", job)
        self.assertIn('pattern: raw-ubuntu-24.04-arm-*', job)
        self.assertIn('needs: [plan, sample, sample-macos, linux-tools, macos-tools]', final)
        script = dedent(job.split('run: |\n')[1].split('      - uses:', 1)[0])
        (self.root / 'crates').symlink_to(HERE.parents[1], target_is_directory=True)
        env = dict(os.environ, GITHUB_STEP_SUMMARY='step.md', GITHUB_RUN_ID='12', GITHUB_SHA='a' * 40,
                   PRODUCER=self.producer, REPLICAS=json.dumps(self.replicas), SHARDS=json.dumps(self.shards))
        command = ['bash', '-e', '-o', 'pipefail', '-c', script]
        subprocess.run(command, cwd=self.root, env=env, check=True)
        output = self.root / 'hour-linux.md'
        text = output.read_text()
        self.assertIn('Diagnostic only.', text)
        self.assertIn('Mixed CPU models', text)
        self.assertIn('10 job(s)', text)
        self.assertIn(self.digest, text)
        self.assertEqual(text.count('`other`'), 2)
        self.assertEqual(text.count('`common`'), 8)
        self.assertEqual((self.root / 'step.md').read_text(), text)
        self.assertNotEqual(subprocess.run(command, cwd=self.root, env=env).returncode, 0)
        self.assertEqual(output.read_text(), text)

    def test_pilot_requires_real_controls_and_separates_machines(self):
        from unittest.mock import patch
        with patch.dict(os.environ, GITHUB_REF_NAME='fori-ci/bench-hour-pilot-pool-1'):
            self.reject('pilot control')
            for path in self.root.glob('raw-*/samples.json'):
                rows = json.loads(path.read_bytes())
                for row in rows:
                    row['host']['arm_sample'] = dict(cores=4, source='pool', git_sha256='a' * 64,
                                                     version_ns=[[100, 100]] * 20)
                self.save(path.parent, rows)
            with redirect_stdout(StringIO()) as report:
                preview(self.root, self.replicas, self.shards, '12', 'a' * 40, self.producer)
            text = report.getvalue()
            self.assertEqual(text.count('Git/Git median 1.0000'), 10)
            self.assertIn('8 job(s). Git / fori', text)
            self.assertIn('2 job(s). Git / fori', text)
            self.assertNotIn('10 job(s). Git / fori', text)
        with patch.dict(os.environ, GITHUB_REF_NAME='fori-ci/bench-hour-pilot-hosted-1'):
            self.reject('pilot control')

    def test_reject_short_or_wrong_panel(self):
        self.replicas.pop()
        self.reject('standard warm')

    def test_reject_missing_replica_and_wrong_producer(self):
        self.producer = 'c' * 64
        self.reject('native producer')
        self.first.rename(self.root / 'other')
        self.reject('missing: raw-')

    def test_reject_duplicate_operation_with_same_count(self):
        self.rows[1] = self.rows[0]
        self.save(self.first, self.rows)
        self.reject('repeated')

    def test_reject_mixed_cpu_within_one_replica(self):
        self.rows[0]['host']['cpu'] = 'different'
        self.save(self.first, self.rows)
        self.reject('inconsistent CPU')

    def test_reject_short_pairs_or_missing_server_observation(self):
        ssh = next(row for row in self.rows if row['group'] == 'Network')
        ssh['pairs'][0]['b']['server_ns'] = True
        self.save(self.first, self.rows)
        self.reject('service observation')
        del ssh['pairs'][0]['b']['server_ns']
        self.save(self.first, self.rows)
        self.reject('service observation')
        ssh['pairs'].pop()
        self.save(self.first, self.rows)
        self.reject('incomplete warm')
