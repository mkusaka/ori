"""Saved action markers and tiny result archives; no runner or network required."""
from contextlib import redirect_stdout
import hashlib
from io import StringIO
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from zipfile import ZipFile

from arm_handoffs import check, plan
from test_log_spans import HEAD, job, log


CANDIDATE = 'b' * 64
LINE = CANDIDATE + '  target/aarch64-unknown-linux-gnu/release/fori'
DIGEST = hashlib.sha256((LINE + '\n').encode()).hexdigest()


class Handoffs(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.build('transfer')

    def build(self, panel):
        self.panel = panel
        self.jobs, self.items = [], []
        producer, client, trials = plan(panel)
        bundles = {client: self.artifact(client)}
        if panel == 'upkeep':
            bundles['upkeep-release-ARM64'] = self.artifact('upkeep-release-ARM64')
        self.record(producer, [LINE] + [line for _, _, lines in bundles.values() for line in lines])
        for name, (source, result) in trials.items():
            events = []
            if source:
                number, digest, _ = bundles[source]
                events = [f'- {source} (ID: {number}, Size: 43, Expected Digest: sha256:{digest})',
                          'SHA256 digest of downloaded artifact is ' + digest]
                if source == client:
                    events.extend(['  FORI_CLIENT_DIGEST: ' + DIGEST, LINE])
            if panel == 'hour':
                name += ' more arguments...'
            self.record(name, events + self.artifact(result)[2])

    def artifact(self, name):
        number = len(self.items) + 90
        path = self.root / (name + '.zip')
        with ZipFile(path, 'w') as archive:
            archive.writestr('data', name)
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        self.items.append(dict(id=number, name=name, digest='sha256:' + digest,
                               workflow_run=dict(id=42, head_sha=HEAD)))
        return number, digest, [f'Uploading artifact: {name}.zip',
                                'SHA256 digest of uploaded artifact is ' + digest,
                                f'Artifact {name} successfully finalized. Artifact ID {number}',
                                f'Artifact download URL: https://example.invalid/actions/runs/42/artifacts/{number}']

    def record(self, name, events):
        number = len(self.jobs) + 1
        self.jobs.append(job(number, name))
        text = log(name, 1, 5, source='\n2026-01-01T10:00:02.1234567Z '.join(events))
        (self.root / f'{number}.log').write_text(text)

    def run_check(self):
        for key, rows in [('jobs', self.jobs), ('artifacts', self.items)]:
            (self.root / (key + '.json')).write_text(json.dumps({'total_count': len(rows), key: rows}))
        with redirect_stdout(StringIO()) as output:
            status = check(self.root, self.panel)
        return status, output.getvalue()

    def test_transfer_and_truncated_hour_matrix(self):
        self.assertIn('handoffs=3/3', self.run_check()[1])
        self.build('hour')
        self.assertIn('handoffs=10/10', self.run_check()[1])
        self.jobs.append(job(56, self.jobs[-1]['name'] + 'other'))
        with self.assertRaisesRegex(ValueError, 'ambiguous job'):
            self.run_check()

    def test_upkeep_requires_both_publications_in_one_job(self):
        self.build('upkeep')
        status, text = self.run_check()
        self.assertEqual(status, 0)
        self.assertIn('archives=19/19 handoffs=19/19', text)
        path = self.root / '1.log'
        path.write_text(path.read_text().replace('upkeep-release-ARM64', 'other'))
        self.assertEqual(self.run_check()[0], 1)

    def test_zip_integrity_is_not_producer_or_trial_proof(self):
        (self.root / '1.log').unlink()
        status, text = self.run_check()
        self.assertEqual(status, 1)
        self.assertIn('archives=3/3 handoffs=0/3', text)

    def test_failed_consumer_or_missing_zip_stays_incomplete(self):
        self.jobs[1]['conclusion'] = 'failure'
        (self.root / 'transfer-profile-go.zip').unlink()
        self.assertIn('archives=2/3 handoffs=1/3', self.run_check()[1])

    def test_reject_mismatched_restore_or_upload_evidence(self):
        path = self.root / '2.log'
        original = path.read_text()
        for token in ['ID: 90', 'SHA256 digest of downloaded artifact is ', DIGEST, CANDIDATE,
                      'Artifact ID 91', 'artifacts/91', 'Cleaning up orphan processes']:
            with self.subTest(token=token):
                self.assertIn(token, original)
                path.write_text(original.replace(token, 'missing'))
                self.assertIn('handoffs=2/3', self.run_check()[1])

    def test_reject_swapped_job_logs(self):
        (self.root / '2.log').write_bytes((self.root / '3.log').read_bytes())
        with self.assertRaisesRegex(ValueError, 'wrong job log'):
            self.run_check()

    def test_reject_cross_run_or_ambiguous_artifacts(self):
        self.items[1]['workflow_run']['id'] = 43
        with self.assertRaisesRegex(ValueError, 'wrong artifact'):
            self.run_check()
        self.items[1]['workflow_run']['id'] = 42
        self.items[1]['id'] = self.items[0]['id']
        with self.assertRaisesRegex(ValueError, 'ambiguous artifact'):
            self.run_check()

    def test_reject_extra_replica_but_allow_unrelated_platform(self):
        self.build('hour')
        self.artifact('raw-macos-26-1-hour-go')
        self.assertEqual(self.run_check()[0], 0)
        self.artifact('raw-ubuntu-24.04-arm-6-hour-go')
        with self.assertRaisesRegex(ValueError, 'unplanned results'):
            self.run_check()

    def test_reject_swapped_or_repeated_upload_markers(self):
        self.build('upkeep')
        path = self.root / '1.log'
        lines = path.read_text().splitlines(keepends=True)
        first, last = [i for i, line in enumerate(lines) if 'Uploading artifact:' in line]
        path.write_text(''.join(lines[:first] + lines[last:-1] + lines[first:last] + lines[-1:]))
        self.assertEqual(self.run_check()[0], 1)
        path.write_text(''.join(lines[:last] + lines[last:] + lines[last:last+1]))
        self.assertEqual(self.run_check()[0], 1)

    def test_reject_wrong_local_bytes(self):
        (self.root / 'transfer-profile-small.zip').write_bytes(b'wrong')
        with self.assertRaisesRegex(ValueError, 'wrong ZIP digest'):
            self.run_check()
