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
