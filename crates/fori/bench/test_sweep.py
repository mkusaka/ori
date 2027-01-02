import json
from pathlib import Path
from subprocess import CalledProcessError
import sys
import tempfile
import unittest

from many_worktrees import ROUNDS, reference_sample, run
from sweep import GRAPHS, ROWS, instruction_total, row_name
from sweep_summary import ARCHES, CALLS, SHARDS, joined


class SweepResults(unittest.TestCase):
    def test_cachegrind_counts_include_children(self):
        self.assertEqual(13023, instruction_total(b'==1== I   refs:   12,023\n==2== I   refs:    1,000\n'))
        with self.assertRaises(RuntimeError):
            instruction_total(b'valgrind: error')

    def test_reference_retry_recovers_between_attempts_and_can_be_missing(self):
        attempted, recovered = [], []

        def attempt(trial):
            attempted.append(trial)
            if trial < 3:
                raise CalledProcessError(1, 'git')
            return (1, 2, 3)

        def recover():
            recovered.append(attempted[-1])

        self.assertEqual(reference_sample(attempt, recover), (1, 2, 3))
        self.assertEqual(attempted, [0, 1, 2, 3])
        self.assertEqual(recovered, [0, 1, 2])
        attempted.clear()
        recovered.clear()

        def fail(trial):
            attempted.append(trial)
            raise CalledProcessError(1, 'git')

        self.assertIsNone(reference_sample(fail, recover))
        self.assertEqual(recovered, [0, 1, 2, 3])

    def test_writer_wait_observations_include_chained_children(self):
        waits = []
        wall, _, _ = run(sys.executable, [(None, [['-c', 'pass'], ['-c', 'pass']])], waits)
        self.assertEqual([row['command'] for row in waits], ['-c', '-c'])
        for row in waits:
            self.assertLessEqual(0, row['spawn_ms'])
            self.assertLessEqual(row['spawn_ms'], row['observed_ms'])
            self.assertLessEqual(row['observed_ms'], wall)
            self.assertGreater(row['minor_faults'], 0)

    def test_slow_rows_sort_first_and_missing_shard_fails(self):
        self.assertEqual(len(ROWS), 106)
        self.assertEqual(len(set(ROWS)), 106)
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            normal = dict(git=[1.0, 0.5, 0.2], fori=[1.0, 0.5, 0.2])
            for arch in ARCHES:
                for shard in range(SHARDS):
                    folder = root / f'sweep-{arch}-{shard}'
                    folder.mkdir()
                    counts = dict(seed=shard + 1, start=0, calls=CALLS, different=3, refused=2, timeout=1)
                    (folder / 'real.json').write_text(json.dumps(counts))
                    rows = dict.fromkeys((row_name(g, row) for g in GRAPHS for row in ROWS[shard::SHARDS]), normal)
                    if arch == ARCHES[0] and shard == 0:
                        rows[row_name(GRAPHS[0], ROWS[0])] = dict(normal, fori=[2.0, 0.8, 0.4])
                    (folder / 'commands.json').write_text(json.dumps(rows))
                    if shard < 2:
                        trees = (20, 50)[shard]
                        worktrees = dict.fromkeys((f'{trees} worktrees, cache={cache}: {label}'
                                                   for cache in ('false', 'true') for label in ROUNDS), normal)
                        if arch == ARCHES[0] and shard == 1:
                            worktrees['50 worktrees, cache=false: worktree-add'] = dict(normal, git=None)
                        (folder / 'worktrees.json').write_text(json.dumps(worktrees))
            timings, counts, errors = joined(root)
            self.assertFalse(errors)
            self.assertEqual(timings[0][:3], (0.5, ARCHES[0], row_name(GRAPHS[0], ROWS[0])))
            self.assertEqual(len(timings), len(ARCHES) * (len(GRAPHS) * 106 + 4 * len(ROUNDS)))
            self.assertEqual(sum(row[2] for row in counts), 10000)
            self.assertEqual(timings[-1][2:5], ('50 worktrees, cache=false: worktree-add', None, normal['fori']))
            (folder / 'commands.json').unlink()
            self.assertTrue(joined(root)[2])
