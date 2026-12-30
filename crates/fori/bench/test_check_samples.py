"""Offline planning checks. No fixtures, compilers or benchmark processes."""
from contextlib import redirect_stderr, redirect_stdout
from io import StringIO
import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
from textwrap import dedent
import unittest

from check_samples import check, summarize


HERE = Path(__file__).resolve().parent
LINUX = 'ubuntu-24.04-arm'
MAC = 'macos-26'


def plan(ref, operations=''):
    # A branch may carry select.txt for its actual run, not these fixed controls.
    output = subprocess.check_output([sys.executable, HERE / 'shards.py', 'bench', '--runners'],
                                     text=True, env=dict(os.environ, OPS=operations or ' ', GITHUB_REF_NAME=ref))
    return {key: json.loads(value) for key, value in (line.split('=', 1) for line in output.splitlines())}


class BenchInventory(unittest.TestCase):
    def test_partitions_preserve_replica_ids_pair_counts_and_shards(self):
        for branch, ops in [('bench-hour-1', ''), ('bench-hour-perf13-1', ''), ('bench-apfs-1', 'log'),
                            ('ops-compact-status-1', 'status-clean'), ('bench-compact-1', 'log'),
                            ('bench-formats-1', ''), ('bench-design-local-sha1-files-1', '')]:
            with self.subTest(branch=branch):
                rows = plan('fori-ci/' + branch, ops)
                linux, mac = rows.get('linux', []), rows['macos']
                self.assertEqual(linux + mac, rows['runners'])
                self.assertTrue(all(r['os'] == LINUX for r in linux))
                self.assertTrue(all(r['os'] == MAC for r in mac))
                self.assertEqual('linux' not in rows, branch.startswith('bench-apfs-'))
                self.assertTrue(rows['shards'])
                if branch == 'bench-hour-perf13-1':
                    self.assertEqual(4 + len(rows['runners']) * len(rows['shards']), 20)
                if branch == 'ops-compact-status-1':
                    self.assertEqual([r['pairs'] for r in linux + mac], [34, 34, 32, 50, 50])

    def setUp(self):
        tmp = TemporaryDirectory(prefix='sample check ')
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.results = {LINUX: 'success', MAC: 'success'}
        self.replicas = [dict(os=os_name, job=1) for os_name in self.results]
        self.shards = [dict(id='hour-go'), dict(id='hour-linux')]
        for os_name in self.results:
            for shard in self.shards:
                directory = self.root / f"raw-{os_name}-1-{shard['id']}"
                directory.mkdir()
                (directory / 'samples.json').write_text('[{}]')

    def verify(self):
        with redirect_stdout(StringIO()) as output:
            check(self.root, self.replicas, self.shards, self.results)
        return output.getvalue()

    def test_apfs_only_requires_an_intentionally_skipped_linux_matrix(self):
        self.assertIn('4 planned', self.verify())
        self.replicas.pop(0)
        for path in self.root.glob('raw-ubuntu*'):
            path.rename(self.root / ('old-' + path.name))
        with self.assertRaisesRegex(ValueError, 'expected skipped'):
            self.verify()
        self.results[LINUX] = 'skipped'
        self.assertIn('2 planned', self.verify())

    def test_equal_file_count_does_not_hide_a_replaced_replica(self):
        (self.root / 'raw-macos-26-1-hour-go').rename(self.root / 'raw-macos-26-2-hour-go')
        with self.assertRaisesRegex(ValueError, 'missing: raw-macos-26-1-hour-go\nunplanned: raw-macos-26-2-hour-go'):
            self.verify()

    def test_failed_or_skipped_matrix_is_not_evidence_even_if_files_exist(self):
        for result in ('failure', 'skipped', 'cancelled'):
            self.results[MAC] = result
            with self.assertRaisesRegex(ValueError, f'expected success, got {result}'):
                self.verify()

    def summary(self, ref='fori-ci/bench-hour-1', download='success'):
        with redirect_stdout(StringIO()) as output, redirect_stderr(StringIO()) as errors:
            code = summarize(self.root, self.replicas, self.shards, self.results, 'a' * 40, ref, download)
        return code, output.getvalue(), errors.getvalue()

    def samples(self):
        # A recorded refusal exercises the real join without a benchmark or resampling.
        for path in self.root.glob('raw-*/samples.json'):
            path.write_text(json.dumps([dict(name=path.parent.name, group='test', reference='plain',
                                             cold=False, state='failed', error='fixture')]))

    def test_unplanned_samples_never_contribute_to_statistics(self):
        self.samples()
        original = self.root / 'raw-macos-26-1-hour-go'
        original.rename(self.root / 'raw-macos-26-2-hour-go')
        code, report, errors = self.summary()
        self.assertEqual(code, 1)
        self.assertIn('unplanned: raw-macos-26-2-hour-go', errors)
        self.assertLess(report.index('Incomplete benchmark'), report.index('## ubuntu'))
        self.assertNotIn(original.name, report)
        self.assertIn('1 job(s)', report)
        self.assertIn('2 job(s)', report)

    def test_failed_matrix_keeps_available_diagnostics(self):
        self.samples()
        self.results[MAC] = 'failure'
        code, report, errors = self.summary()
        self.assertEqual(code, 1)
        self.assertIn('expected success, got failure', errors)
        self.assertIn('Incomplete benchmark', report)
        self.assertEqual(report.count('2 job(s)'), 2)

    def test_second_join_cannot_erase_first_or_leave_a_partial_table(self):
        self.samples()
        # Missing group fails after the join has printed the table header.
        (self.root / 'raw-macos-26-1-hour-go/samples.json').write_text('[{"name":"bad"}]')
        result = subprocess.run([sys.executable, HERE / 'check_samples.py', '--summary'],
                                cwd=self.root, env=self.environment(), capture_output=True, text=True)
        self.assertEqual(result.returncode, 1)
        self.assertIn('macos-26: join exited', result.stderr)
        self.assertIn('raw-ubuntu-24.04-arm-1-hour-linux', result.stdout)
        self.assertEqual(result.stdout.count('2 job(s)'), 1)
        self.assertIn('Join failed', result.stdout)

    def test_failed_download_never_joins_partially_written_files(self):
        code, report, errors = self.summary(download='failure')
        self.assertEqual(code, 1)
        self.assertIn('artifact download: failure', errors)
        self.assertIn('No statistics calculated', report)
        self.assertNotIn('job(s)', report)

    def test_successful_inventory_keeps_sampling_caveats(self):
        self.samples()
        for branch, caveat in [('bench-hour-perf13-1', 'two jobs per OS'),
                               ('ops-compact-status-1', '3 Linux jobs, 2 macOS jobs')]:
            code, report, errors = self.summary('fori-ci/' + branch)
            self.assertEqual((code, errors), (0, ''))
            self.assertIn(caveat, report)
            self.assertNotIn('Incomplete benchmark', report)
            self.assertEqual(report.count('2 job(s)'), 2)

    def environment(self):
        return dict(os.environ, REPLICAS=json.dumps(self.replicas), SHARDS=json.dumps(self.shards),
                    GITHUB_STEP_SUMMARY='step.md', GITHUB_OUTPUT='outputs', GITHUB_SHA='a' * 40,
                    GITHUB_REF_NAME='fori-ci/bench-hour-1', LINUX='success', MACOS='success', DOWNLOAD='success')

    def test_workflow_publishes_the_other_platform_without_hiding_join_failure(self):
        self.samples()
        workflow = (HERE.parents[2] / '.github/workflows/fori-bench.yml').read_text()
        block = workflow.split('id: report\n', 1)[1]
        self.assertIn("!cancelled() && steps.report.outputs.ready == 'true'", block)
        script = dedent(block.split('run: |\n', 1)[1].split('      - if:', 1)[0])
        (self.root / 'crates').symlink_to(HERE.parents[1], target_is_directory=True)
        (self.root / 'raw-ubuntu-24.04-arm-1-hour-go/samples.json').write_text('invalid')

        def run():
            return subprocess.run(['bash', '-e', '-c', script], env=self.environment(), cwd=self.root,
                                  text=True, capture_output=True)

        result = run()
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn('JSONDecodeError', result.stderr)
        report = (self.root / 'summary.md').read_text()
        self.assertIn('Incomplete benchmark', report)
        self.assertIn('Join failed', report)
        self.assertIn('raw-macos-26-1-hour-go', report)
        self.assertEqual((self.root / 'step.md').read_text(), report)
        outputs = self.root / 'outputs'
        self.assertEqual(outputs.read_text(), 'ready=true\n')
        outputs.unlink()
        self.assertNotEqual(run().returncode, 0)
        self.assertFalse(outputs.exists())
        self.assertEqual((self.root / 'summary.md').read_text(), report)

    def test_empty_file_or_duplicate_plan_fails(self):
        path = next(self.root.glob('raw-*/samples.json'))
        path.write_bytes(b'')
        with self.assertRaisesRegex(ValueError, 'missing or empty'):
            self.verify()
        self.shards.append(self.shards[0])
        with self.assertRaisesRegex(ValueError, 'duplicate'):
            self.verify()
