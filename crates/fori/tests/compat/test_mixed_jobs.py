from pathlib import Path
import unittest

from mixed_jobs import plan


class MixedJobs(unittest.TestCase):
    def test_arm_coverage_selector_is_independent_of_x64(self):
        workflows = Path(__file__).resolve().parents[4] / '.github/workflows'
        for name in ('fori.yml', 'fori-mixed.yml'):
            with self.subTest(workflow=name):
                selector = (workflows / name).read_text().split('runs-on: &platform', 1)[1].split('steps:', 1)[0]
                self.assertIn("matrix.os == 'ubuntu-24.04-arm' && vars.FORI_LINUX_ARM", ' '.join(selector.split()))

    def test_sequence_verifies_download_before_running_trials(self):
        workflow = (Path(__file__).resolve().parents[4] / '.github/workflows/fori-mixed.yml').read_text()
        trial = workflow.split('-xf clients.tar', 1)[1].split('sequence_interrupt.py', 1)[0]
        self.assertEqual(trial.strip().splitlines()[0], 'bash crates/fori/ci/upstream.sh --verify')

    def test_faults_and_counts_use_the_same_static_build(self):
        workflow = (Path(__file__).resolve().parents[4] / '.github/workflows/fori.yml').read_text()
        jobs = workflow.split('\n  static-tools:', 1)[1]
        producer, consumers = jobs.split('\n  faults:', 1)
        self.assertIn('name: static-tools', producer)
        faults, rest = consumers.split('\n  count-plan:', 1)
        counts = rest.split('\n  counts:', 1)[1]
        self.assertIn('needs: static-tools', faults)
        self.assertIn('needs: [count-plan, static-tools]', counts)
        self.assertIn('bash crates/fori/ci/static.sh "$FORI"', faults)
        self.assertIn('- *restore-tools', counts)
        self.assertNotIn('uses: ./crates/fori/ci', faults + counts)

    def test_effects_build_serves_only_the_eight_writer_shards(self):
        from writers import WRITERS

        workflow = (Path(__file__).resolve().parents[4] / '.github/workflows/fori-mixed.yml').read_text()
        producer = workflow.split('\n  races:', 1)[0]
        consumers = workflow.split('\n  effects:', 1)[1].split('\n  io:', 1)[0]
        self.assertIn('name: effects-tools', producer)
        self.assertIn('name: effects-tools', consumers)
        self.assertNotIn('uses: ./crates/fori/ci', consumers)

        pushed = plan('push', '', '', '', 170, 'fori-ci/mixed-effects-1', x64=True)
        self.assertEqual(pushed, plan('workflow_dispatch', 'effects', '', '', 170))
        self.assertEqual(set(pushed), {'effects'})
        rows = pushed['effects']['include']
        self.assertEqual([row['shard'] for row in rows], list(range(8)))
        self.assertCountEqual([name for row in rows for name in row['writers'].split()], WRITERS)
        self.assertNotIn('effects', plan('push', '', '', '', 170, 'fori-ci/mixed-1'))

    def test_series_outputs_partition_pushes_but_not_manual_runs(self):
        import json
        import os
        import subprocess
        import sys
        import tempfile

        ref = 'fori-ci/mixed-series-4'
        for event, x64 in [('push', True), ('push', False), ('workflow_dispatch', True)]:
            with self.subTest(event=event, x64=x64), tempfile.TemporaryDirectory() as tmp:
                output = Path(tmp) / 'outputs'
                env = dict(os.environ, GITHUB_OUTPUT=str(output), GITHUB_EVENT_NAME=event, GITHUB_REF_NAME=ref,
                           FORI_LINUX_X64='configured' if x64 else '', PART='series', KINDS='', SYSTEMS='', SEEDS='170')
                subprocess.run([sys.executable, '-B', Path(__file__).with_name('mixed_jobs.py')],
                               env=env, check=True, stdout=subprocess.DEVNULL)
                expected = plan(event, 'series', '', '', 170, ref, x64=x64)['series']['include']
                rows = []
                for line in output.read_text().splitlines():
                    name, matrix = line.split('=', 1)
                    for row in json.loads(matrix)['include']:
                        group = 'series_arm' if row['os'] == 'ubuntu-24.04-arm' else 'series_x64'
                        self.assertEqual(name, group if event == 'push' else 'series')
                        rows.append(row)
                self.assertCountEqual(rows, expected)

    def test_x64_push_retains_linux_work_and_unique_artifacts(self):
        for suffix in ('', 'series-', 'io-', 'effects-', 'sequence-'):
            args = ('push', '', '', '', 170, f'fori-ci/mixed-{suffix}1')
            original = plan(*args)
            moved = plan(*args, x64=True)
            self.assertEqual(original.keys(), moved.keys())
            for name, matrix in original.items():
                rows = moved[name]['include']
                expected = [dict(row, os='ubuntu-24.04') if row.get('os') == 'ubuntu-24.04-arm'
                            else row for row in matrix['include']]
                arm = [row for row in rows if row.get('os') == 'ubuntu-24.04-arm']
                if name in ('races', 'kills', 'series'):
                    self.assertEqual(arm, [row for row in matrix['include']
                                           if row['os'] == 'ubuntu-24.04-arm' and row['kind'] == 'sha256-reftable'])
                self.assertCountEqual(rows, expected + arm)
                keys = ('os', 'kind', 'seed', 'shard', 'case', 'producer')
                self.assertEqual(len(rows), len({tuple(row.get(k) for k in keys) for row in rows}))
