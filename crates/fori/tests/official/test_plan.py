"""Exercise scheduling without building the upstream test suite."""
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import zipfile

import plan
from replay import replay
from run import share


class Scheduling(unittest.TestCase):
    def test_slow_scripts_no_longer_collide_by_position(self):
        scripts = ['t1000-a.sh', 't1001-b.sh', 't1002-c.sh', 't1003-d.sh',
                   't1004-e.sh', 't1005-f.sh']
        with patch.object(plan, 'WEIGHTS', {'t1000': 8, 't1002': 6}):
            self.assertEqual(share(scripts, '1/2'), scripts[::2])
            parts = [share(scripts, spec, balanced=True) for spec in ('1/2', '2/2')]
            self.assertEqual([sum(map(plan.weight, part)) for part in parts], [9, 9])
            self.assertEqual(sorted(parts[0] + parts[1]), scripts)
            self.assertEqual(parts, [sorted(part) for part in parts])
            self.assertEqual(share(scripts, '1/1', balanced=True), scripts)

    def test_share_validation_precedes_allocation(self):
        for spec in ('1/0', '0/1', '2/1', '1/1000000000', '1/2/3', ''):
            with self.subTest(spec=spec), self.assertRaises(ValueError):
                share(['t0000-example.sh'], spec, balanced=True)

    def test_replay_rejects_incomplete_or_duplicated_measurements(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 't').mkdir()
            script = 't9999-example.sh'
            (root / 't' / script).touch()
            with self.assertRaisesRegex(ValueError, 'missing result'):
                replay(root, 'sha1-files', root)
            row = dict(kind='sha1-files', script=script, scope='sha1-files',
                       baseline={'seconds': 2}, candidate={'seconds': 3})
            for part in (1, 2):
                with zipfile.ZipFile(root / f'official-sha1-files-{part}.zip', 'x') as archive:
                    archive.writestr(script + '.json', json.dumps(row))
            with self.assertRaisesRegex(ValueError, 'duplicate result'):
                replay(root, 'sha1-files', root)

    def test_all_scopes_reconstruct_each_selection_exactly_once(self):
        with tempfile.TemporaryDirectory() as tmp:
            build = Path(tmp)
            tests = build / 't'
            tests.mkdir()
            with self.assertRaisesRegex(ValueError, 'empty selection'):
                plan.matrix(build, 'focused')
            # Include a family match, an explicit format probe and an unweighted script.
            (tests / 't1400-family.sh').touch()
            (tests / 't1234-probe.sh').write_text('git update-ref HEAD main\n')
            (tests / 't9999-new.sh').touch()
            with patch.object(plan, 'TARGET', 4), patch.object(plan, 'WEIGHTS', {'t1400': 3}):
                for scope, expected in [('focused', 5), ('full', 8), ('sha1-files', 2)]:
                    with self.subTest(scope=scope):
                        jobs = plan.matrix(build, scope)['include']
                        self.assertEqual(len(jobs), expected)
                        for kind in plan.KINDS:
                            selected = plan.scripts(build, kind, scope)
                            found = []
                            for job in jobs:
                                if job['kind'] == kind:
                                    spec = '{part}/{parts}'.format(**job)
                                    part = share(selected, spec, balanced=True)
                                    self.assertTrue(part)
                                    found.extend(part)
                            self.assertEqual(sorted(found), selected)


if __name__ == '__main__':
    unittest.main()
