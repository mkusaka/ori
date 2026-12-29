import unittest

from mixed_jobs import plan


class MixedJobs(unittest.TestCase):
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
