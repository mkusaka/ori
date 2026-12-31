"""A clean crash count is not a complete comparison."""
from contextlib import redirect_stdout
from copy import deepcopy
from io import StringIO
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch
from zipfile import ZipFile

import damaged
from damage_results import audit, review


class DamageResults(unittest.TestCase):
    def setUp(self):
        # Completed workers may arrive out of seed order.
        self.cases = [dict(seed=n, file='.git/index', commands=[[i, 'ok', 'ok'] for i in range(6)]) for n in (41, 40)]
        self.cases[0]['commands'][2][1] = 'error'
        self.cases[1]['commands'][0][2] = 'error'
        self.rows = [dict(seed=41, file='.git/index', args=['log', '-p', '-2'], stderr='', result='upstream error, fori ok'),
                     dict(seed=40, file='.git/index', args=['status', '--porcelain=v2'], stderr='error',
                          result='upstream ok, fori error')]
        self.summary = '2 damaged repositories, 12 commands: 0 crashes or hangs, 2 other results than upstream'

    def verify(self, cases=None, rows=None, summary=None):
        return review(['First damage seed: 40', summary or self.summary],
                      list(map(json.dumps, self.cases if cases is None else cases)),
                      list(map(json.dumps, self.rows if rows is None else rows)), seed=40)

    def test_seed_range_targets_and_sample_are_bound(self):
        self.assertIn('1 Git-only successes, 1 native-only successes', self.verify())
        for change in (dict(seed=42), dict(seed=40), dict(seed=True), dict(file='.git/../config'),
                       dict(file='.git/hooks/pre-push'), dict(file='index'), dict(commands=[])):
            with self.subTest(change=change), self.assertRaises(AssertionError):
                self.verify([self.cases[0] | change, self.cases[1]])
        for key, bad in [(0, -1), (0, 20), (0, False), (0, 3), (1, None), (2, 'crash'), (2, 'hang'), (2, 'unknown')]:
            cases = deepcopy(self.cases)
            cases[0]['commands'][0][key] = bad
            with self.subTest(key=key, bad=bad), self.assertRaises(AssertionError):
                self.verify(cases)
        with self.assertRaisesRegex(ValueError, 'duplicate'):
            review([self.summary], ['{"seed":40,"seed":41}'], [])

    def test_summary_and_findings_must_match_each_command(self):
        for before, after in [('2 damaged', '1 damaged'), ('12 commands', '0 commands'), ('0 crashes', '1 crashes'),
                              ('2 other', '1 other')]:
            with self.assertRaises(AssertionError):
                self.verify(summary=self.summary.replace(before, after))
        for rows in ([], self.rows[::-1], self.rows[:1] * 2, self.rows + self.rows[:1]):
            with self.assertRaises(AssertionError):
                self.verify(rows=rows)
        for change in (dict(seed=41.0), dict(args=['log']), dict(file='.git/HEAD'), dict(stderr=None),
                       dict(result='upstream ok, fori error')):
            with self.assertRaises(AssertionError):
                self.verify(rows=[self.rows[0] | change, self.rows[1]])
        self.cases[0]['commands'][3][1] = 'hang'
        self.assertIn('1 unpaired', self.verify())

    def test_review_both_directory_and_archive_including_empty_findings(self):
        with TemporaryDirectory() as tmp, redirect_stdout(StringIO()) as output:
            root = Path(tmp)
            for case in self.cases:
                for command in case['commands']:
                    command[1] = command[2]
            (root/'damaged.txt').write_text('First damage seed: 40\n' + self.summary.replace('2 other', '0 other') + '\n')
            (root/'damaged.jsonl').touch()
            (root/'damaged-cases.jsonl').write_text('\n'.join(map(json.dumps, self.cases)))
            audit(root, seed=40)
            with ZipFile(root/'archive.zip', 'w') as archive:
                for path in root.glob('damaged*'):
                    archive.write(path, path.name)
            audit(root/'archive.zip')
            self.assertEqual(output.getvalue().count('12 commands, 0 unpaired'), 2)
            with self.assertRaises(AssertionError):
                audit(root, seed=41)
            (root/'damaged-cases.jsonl').unlink()
            with self.assertRaises(FileNotFoundError):
                audit(root)

    def test_real_sampler_records_matches_and_keeps_hard_failure(self):
        with TemporaryDirectory() as tmp:
            base = Path(tmp)
            dot = base/'sha1-files/.git'
            dot.mkdir(parents=True)
            (dot/'index').write_bytes(b'test')
            options = type('Options', (), dict(fori='candidate', upstream='oracle', compare=True, commands=6))
            with patch.object(damaged, 'run', return_value=('ok', 0, b'')):
                found, case = damaged.case(options, base, 40)
            self.assertEqual(found, [])
            self.assertEqual(len({entry[0] for entry in case['commands']}), 6)
            with patch.object(damaged, 'run', return_value=('crash', 1, b'failure')) as run:
                found, case = damaged.case(options, base, 40)
            self.assertEqual(run.call_count, 6)
            self.assertEqual([row['result'] for row in found], ['crash'] * 6)
            with self.assertRaisesRegex(AssertionError, 'crash'):
                self.verify([case], found)


if __name__ == '__main__':
    unittest.main()
