"""Two small saved shares, checked with the real proof result counter."""
from contextlib import redirect_stdout
from hashlib import sha256
from io import StringIO
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch
from zipfile import ZipFile

import proof_results as review

HEAD = 'a' * 40
UPLOAD = 'Run actions/upload-artifact@' + 'b' * 40


class ProofResults(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        items = review.proof_run.items_of(review.proof_run.table((review.VERIFY / 'proofs.py').read_text()))
        cls.samples = [next(name for name, item in items.items() if item[1] == 'kani' and bool(item[4]) == control)
                       for control in (False, True)]

    def setUp(self):
        self.root = Path(self.enterContext(TemporaryDirectory())) / '71'
        self.root.mkdir()
        self.enterContext(patch.object(review, 'plan', return_value=[{name: None} for name in self.samples]))
        self.jobs = []
        self.artifacts = []
        for label, step in review.CHECKS.items():
            self.job(label, [UPLOAD.replace('upload', 'download'), step] if label == review.TOTAL else [step])
        for n in (1, 2):
            self.job(f'{n} of 2', [review.TRIAL, UPLOAD, UPLOAD])
            for prefix in ('logs', 'results'):
                self.artifacts.append(dict(name=f'{prefix}-{n}', id=10+len(self.artifacts),
                                           workflow_run=dict(id=71, head_sha=HEAD, head_branch='main')))
            self.write(n)

    def job(self, name, steps):
        self.jobs.append(dict(id=len(self.jobs)+1, name=name, run_id=71, run_attempt=1, head_sha=HEAD,
                              head_branch='main', workflow_name='Proofs', runner_id=8, status='completed',
                              conclusion='success', steps=[dict(name=s, conclusion='success') for s in steps]))

    def write(self, n, *, name=None, status=None, member=None, copies=1):
        path = self.root / f'results-{n}.zip'
        verdict = status or ('ok proved' if n == 1 else 'ok failed')
        row = f'{name or self.samples[n-1]}\t{verdict}\t\t1\t0.1\t\n'
        with ZipFile(path, 'w') as archive:
            archive.writestr(member or f'results-{n}.tsv', review.proof_run.RESULT_HEADER + '\n' + row * copies)
        self.artifacts[2*n-1].update(size_in_bytes=path.stat().st_size, digest='sha256:' + sha256(path.read_bytes()).hexdigest())

    def audit(self):
        for key, rows in [('jobs', self.jobs), ('artifacts', self.artifacts)]:
            (self.root / (key + '.json')).write_text(json.dumps({'total_count': len(rows), key: rows}))
        with redirect_stdout(StringIO()) as output:
            code = review.audit(self.root, HEAD)
        return code, output.getvalue()

    def test_requires_every_share_and_the_aggregate(self):
        code, text = self.audit()
        self.assertEqual(code, 0)
        self.assertIn('2 items: 1 proofs, 1 controls; 0 without the expected result', text)
        for index in (0, 1, 2, 3, 4, 5):
            with patch.dict(self.jobs[index], status='queued', conclusion=None):
                code, text = self.audit()
                self.assertEqual(code, 1)
                self.assertIn('shares=1/2' if index >= 4 else 'shares=2/2', text)
        self.jobs.pop(3)
        code, text = self.audit()
        self.assertEqual(code, 1)
        self.assertIn('All items, each with a result: job=- absent', text)

    def test_skipped_count_or_reordered_download_cannot_pass(self):
        total = self.jobs[3]
        with patch.dict(total['steps'][-1], conclusion='skipped'), self.assertRaisesRegex(ValueError, 'missing successful'):
            self.audit()
        total['steps'].reverse()
        with self.assertRaisesRegex(ValueError, 'missing successful'):
            self.audit()

    def test_failed_share_names_the_trial_without_losing_the_other_share(self):
        self.jobs[-1]['conclusion'] = self.jobs[-1]['steps'][0]['conclusion'] = 'failure'
        code, text = self.audit()
        self.assertEqual(code, 1)
        self.assertIn('2 of 2: job=6 failure', text)
        self.assertIn(review.TRIAL, text)
        self.assertIn('shares=1/2', text)

    def test_successful_upload_step_does_not_prove_an_artifact_exists(self):
        self.artifacts.pop()
        code, text = self.audit()
        self.assertEqual(code, 1)
        self.assertIn('2 of 2: job=6 missing upload results-2', text)
        self.assertIn('1 items: 1 proofs', text)

    def test_newly_finished_share_needs_a_current_manifest_even_with_a_local_zip(self):
        current = self.artifacts[:]
        self.artifacts = current[:-2]
        code, text = self.audit()
        self.assertEqual(code, 1)
        self.assertIn('logs-2, results-2 in saved manifest; refresh', text)
        self.assertIn('shares=1/2', text)
        self.artifacts = current
        self.assertEqual(self.audit()[0], 0)

    def test_partial_or_failed_upload_and_duplicate_or_swapped_rows(self):
        self.jobs[-1]['steps'].pop()
        self.assertIn('both uploads', self.audit()[1])
        self.jobs[-1]['steps'].append(dict(name=UPLOAD, conclusion='success'))
        for change in [dict(copies=0), dict(copies=2), dict(name=self.samples[0])]:
            self.write(2, **change)
            self.assertIn('wrong share membership', self.audit()[1])
        self.write(2, member='results-1.tsv')
        self.assertIn('expected only results-2.tsv', self.audit()[1])

    def test_counter_rejects_proved_control_and_failed_proof(self):
        self.write(1, status='ok failed')
        self.write(2, status='ok proved')
        code, text = self.audit()
        self.assertEqual(code, 1)
        for n, name in enumerate(self.samples, 1):
            self.assertIn(f'{n} of 2: {name}: rejected result', text)

    def test_wrong_run_or_receipt_cannot_be_used(self):
        for row, key, value in [(self.jobs[0], 'run_attempt', 2), (self.jobs[-1], 'name', '3 of 3'),
                                (self.jobs[0], 'workflow_name', 'other'), (self.jobs[1], 'head_branch', 'other'),
                                (self.artifacts[-1]['workflow_run'], 'head_sha', 'b' * 40),
                                (self.artifacts[-1], 'name', 'results-1')]:
            with patch.dict(row, {key: value}), self.assertRaises(ValueError):
                self.audit()
        with patch.dict(self.artifacts[-1], size_in_bytes=1):
            self.assertIn('wrong ZIP size', self.audit()[1])
        (self.root / 'results-2.zip').write_bytes(b'changed')
        self.assertIn('digest mismatch', self.audit()[1])
