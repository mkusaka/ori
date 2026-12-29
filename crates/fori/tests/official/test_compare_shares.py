"""Small offline fixtures for regrouped official results."""
from contextlib import redirect_stdout
from io import StringIO
import json
from pathlib import Path
import tempfile
import unittest
import zipfile

from compare_shares import compare_shares
from run import compare, parse


class CompareShares(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.old = self.root / 'old'
        self.new = self.root / 'new'
        self.old.mkdir()
        self.new.mkdir()
        (self.root / 't').mkdir()
        self.scripts = ['t1234-one.sh', 't1235-two.sh']
        for i, script in enumerate(self.scripts, 1):
            (self.root / 't' / script).touch()
            self.write(self.old, i, script)

    def write(self, directory, part, script, *, candidate='ok', duplicate=False,
              trace=True, tamper=False, alert=False):
        path = directory / f'official-sha1-files-{part}.zip'
        with zipfile.ZipFile(path, 'a') as archive:
            sides = {}
            for side, status in [('baseline', 'ok'), ('candidate', candidate)]:
                line = f'{status} 1 - example\n' if status else ''
                tap = line * (2 if duplicate else 1) + '1..1\n'
                archive.writestr(f'{script}.{side}.tap', tap)
                sides[side] = dict(plan=1, timeout=False, cases=parse(tap))
            if trace:
                reason = 'changed' if alert else 'fori'
                archive.writestr(script + '.calls', f'1\t{reason}\tlog\tdetail\n')
            row = compare(script, sides['baseline'], sides['candidate'],
                          zipfile.Path(archive, script + '.calls'), {})
            if tamper:
                row['passed_by_fori_alone'] += 1
            row.update(kind='sha1-files', scope='sha1-files')
            archive.writestr(script + '.json', json.dumps(row))

    def check(self, **options):
        self.write(self.new, 1, self.scripts[1])
        self.write(self.new, 1, self.scripts[0], **options)
        output = StringIO()
        with redirect_stdout(output):
            status = compare_shares(self.root, 'sha1-files', self.old, self.new)
        return status, output.getvalue()

    def test_reordered_rows_and_fewer_archives_are_equivalent(self):
        status, output = self.check()
        self.assertEqual(status, 0)
        self.assertIn('Changes: {}', output)

    def test_matching_partial_runs_do_not_prove_coverage(self):
        (self.root / 't' / 't1236-omitted.sh').touch()
        with self.assertRaisesRegex(ValueError, 'missing results.*t1236-omitted'):
            self.check()

    def test_wrong_archive_format_is_not_credited(self):
        archive = self.old / 'official-sha1-files-1.zip'
        archive.rename(self.old / 'official-sha256-files-1.zip')
        with self.assertRaisesRegex(ValueError, 'mislabeled result'):
            self.check()

    def test_regression_identifies_script_number_and_format(self):
        status, output = self.check(candidate='not ok')
        self.assertEqual(status, 1)
        self.assertIn('sha1-files t1234-one.sh 1 candidate pass -> fail', output)

    def test_truncated_candidate_is_not_credited(self):
        status, output = self.check(candidate='')
        self.assertEqual(status, 1)
        self.assertIn('missing candidate cases: 1', output)

    def test_alert_on_passing_case_needs_review(self):
        status, output = self.check(alert=True)
        self.assertEqual(status, 1)
        self.assertIn('new alert 1 log changed', output)

    def test_duplicate_number_cannot_hide_in_parsed_json(self):
        with self.assertRaisesRegex(ValueError, 'duplicate TAP number'):
            self.check(duplicate=True)

    def test_missing_trace_is_not_a_skip(self):
        with self.assertRaisesRegex(ValueError, 'missing trace'):
            self.check(trace=False)

    def test_saved_coverage_must_match_trace(self):
        with self.assertRaisesRegex(ValueError, 'passed_by_fori_alone mismatch'):
            self.check(tamper=True)


if __name__ == '__main__':
    unittest.main()
