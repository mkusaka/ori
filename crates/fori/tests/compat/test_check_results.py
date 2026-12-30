"""Saved branch checks need an assigned job as well as a readable ZIP."""
from contextlib import redirect_stdout
from hashlib import sha256
from io import StringIO
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch
from zipfile import ZipFile

import check_results as checks


HEAD = 'a' * 40
KIND = 'sha1-files'
ARM = 'ubuntu-24.04-arm'
HG = 'patches.am-hg-dates'
UPLOAD = 'Run actions/upload-artifact@' + 'b' * 40


class SavedCheck(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.directory = Path(tmp.name) / '76'
        self.directory.mkdir()
        self.job = dict(id=12, run_id=76, run_attempt=1, head_sha=HEAD, runner_id=1,
                        workflow_name='fori branch', head_branch='fori-ci/check-integrated-1',
                        name='ci / compat (ubuntu-24.04-arm, sha1-files, false)',
                        status='completed', conclusion='success')
        self.steps = ['Run bash crates/fori/ci/compat_clients.sh restore',
                      "Run bash crates/fori/ci/compare.sh run 'sha1-files'", UPLOAD]
        self.artifact = dict(id=34, name='compat-ubuntu-24.04-arm-sha1-files',
                             workflow_run=dict(id=76, head_sha=HEAD, head_branch=self.job['head_branch']))
        errors = [dict(step=i, upstream='error: invalid Date line', candidate='error: invalid Date line',
                       candidate_unchanged=True, exits=[128, 128]) for i in range(1, 6)]
        self.row = dict(scenario=HG, kind=KIND, steps=6, result='equal', hg_date_errors=errors,
                        timing=dict(workers=1, start_ns=0, elapsed_ns=1),
                        fsck={side: dict(exit=0, stdout='', stderr='') for side in ('upstream', 'candidate')})
        self.enterContext(patch.object(checks.results, 'cases', {HG: None}))
        self.output = self.enterContext(redirect_stdout(StringIO()))

    def save(self, *, duplicate=None, skipped=None):
        self.job['steps'] = [dict(name=s, conclusion='skipped' if s == skipped else 'success') for s in self.steps]
        path = self.directory / (self.artifact['name'] + '.zip')
        with ZipFile(path, 'w') as archive:
            archive.writestr('run.json', json.dumps([self.row]))
        self.artifact.update(size_in_bytes=path.stat().st_size, digest='sha256:' + sha256(path.read_bytes()).hexdigest())
        for key, row in [('jobs', self.job), ('artifacts', self.artifact)]:
            rows = [row, row | dict(id=90)] if duplicate == key else [row]
            (self.directory / (key + '.json')).write_text(json.dumps({'total_count': len(rows), key: rows}))
        return path

    def audit(self, **kw):
        checks.audit(self.directory, HEAD, ARM, KIND, **kw)

    def test_full_comparison_and_optional_hg_requirement(self):
        self.save()
        self.audit(require_hg=True)
        self.assertIn('job=12 artifact=34', self.output.getvalue())
        for change in (dict(candidate_unchanged=1), dict(exits=[128, 0]), dict(exits=[128.0, 128]),
                       dict(candidate='error: invalid timestamp')):
            row = self.row['hg_date_errors'][0]
            with patch.dict(row, change):
                self.save()
                self.audit()  # Wording and raw observations do not drive the ordinary comparison.
                with self.assertRaises(ValueError):
                    self.audit(require_hg=True)
        self.row['hg_date_errors'][0].pop('candidate_unchanged')
        self.save()
        with self.assertRaises(ValueError):
            self.audit(require_hg=True)

    def test_not_enough_to_match_wording(self):
        for change in (dict(steps=5), dict(result='different'), dict(timing={}), dict(kind='sha256-files'),
                       dict(hg_date_errors=self.row['hg_date_errors'][::-1]),
                       dict(hg_date_errors=self.row['hg_date_errors'][1:])):
            with patch.dict(self.row, change):
                self.save()
                with self.assertRaises(ValueError):
                    self.audit()
        for side in self.row['fsck'].values():
            side['exit'] = 1
        self.save()
        with self.assertRaises(ValueError):
            self.audit(require_hg=True)

    def test_wrong_revision_attempt_assignment_or_digest(self):
        for change in (dict(head_sha='c' * 40), dict(run_attempt=2), dict(run_id=75), dict(runner_id=0),
                       dict(head_branch='main'), dict(workflow_name='other'), dict(conclusion='cancelled'),
                       dict(name='ci / self-comparison (sha1-files)')):
            with patch.dict(self.job, change):
                self.save()
                with self.assertRaises(ValueError):
                    self.audit()
        for change in (dict(id=77), dict(head_sha='d' * 40), dict(head_branch='fori-ci/check-other')):
            with patch.dict(self.artifact['workflow_run'], change):
                self.save()
                with self.assertRaises(ValueError):
                    self.audit()
        for key in ('jobs', 'artifacts'):
            self.save(duplicate=key)
            with self.assertRaises(ValueError):
                self.audit()
        path = self.save()
        path.write_bytes(path.read_bytes() + b'changed')
        with self.assertRaisesRegex(ValueError, 'digest mismatch'):
            self.audit()

    def test_read_the_verified_file_even_if_the_cache_is_replaced(self):
        path = self.save()
        read = checks.results.load_zip

        def replace(stream):
            fresh = path.with_suffix('.tmp')
            fresh.write_bytes(b'unverified replacement')
            fresh.replace(path)
            return read(stream)

        with patch.object(checks.results, 'load_zip', side_effect=replace):
            self.audit()
        with self.assertRaisesRegex(ValueError, 'digest mismatch'):
            self.audit()

    def test_every_phase_must_run_in_order(self):
        for name in self.steps:
            self.save(skipped=name)
            with self.assertRaises(ValueError):
                self.audit()
        self.steps.reverse()
        self.save()
        with self.assertRaises(ValueError):
            self.audit()

    def test_self_must_use_the_oracle(self):
        self.job['name'] = 'ci / self-comparison (sha1-files)'
        self.artifact['name'] = 'upstream-self-sha1-files'
        self.save()
        with self.assertRaises(ValueError):
            checks.audit(self.directory, HEAD, 'self', KIND)
        self.steps = ["Run FORI=\"$FORI_GIT\" bash crates/fori/ci/compare.sh run 'sha1-files'", UPLOAD]
        self.save()
        checks.audit(self.directory, HEAD, 'self', KIND)
        self.row['result'] = 'not supported'
        self.save()
        with self.assertRaisesRegex(ValueError, 'Git self-comparison'):
            checks.audit(self.directory, HEAD, 'self', KIND)

    def test_overlap_runner_is_bound_to_the_job(self):
        self.job['name'] = 'ci / overlap (macos-26)'
        self.artifact['name'] = 'overlap-macos-26'
        self.steps = ['Check release clients and overlap output paths',
                      'Verify overlap schedules and transport checkpoints', UPLOAD]
        self.save()
        with patch.object(checks.overlap_results, 'audit') as review:
            checks.audit(self.directory, HEAD, 'macos-26')
            self.assertEqual(review.call_args.args[1], 'macOS')
            with self.assertRaises(ValueError):
                checks.audit(self.directory, HEAD, ARM)
            review.assert_called_once()
        with self.assertRaisesRegex(AssertionError, 'overlap.txt'):
            checks.audit(self.directory, HEAD, 'macos-26')
