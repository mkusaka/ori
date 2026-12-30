"""Reconcile full job logs without treating log activity as a CI verdict."""
from contextlib import redirect_stdout
from io import StringIO
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from zipfile import ZipFile

from log_spans import inspect


HEAD = 'a' * 40


def job(number, name):
    return dict(id=number, name=name, run_id=42, head_sha=HEAD, run_attempt=1,
                status='completed', conclusion='success', runner_id=9, steps=[])


def log(name, start, end, *, source='  run-id: 42', errors=False):
    def line(second, text):
        return f'2026-01-01T10:00:{second:02}.1234567Z {text}\n'

    text = '\ufeff' + line(start, 'Starting') + line(start, 'Complete job name: ' + name)
    text += line(start, '[command]/bin/git log -1 --format=%H') + line(start, HEAD)
    text += line(start, source)
    if errors:
        text += line(start, '##[error]trial failed')
    if end is not None:
        text += line(end, 'Cleaning up orphan processes')
    return text


class LogSpans(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.jobs = [job(91, 'ci / first'), job(14, 'second')]
        self.logs = {'0_second.txt': log('second', 10, 30),
                     '8_ci _ first.txt': log('ci / first', 0, 10,
                         source='Artifact download URL: https://example.invalid/actions/runs/42/artifacts/18'),
                     'second/1_step.txt': log('second', 10, 30)}

    def report(self):
        (self.root / 'jobs.json').write_text(json.dumps(dict(total_count=len(self.jobs), jobs=self.jobs)))
        with ZipFile(self.root / 'logs.zip', 'w') as archive:
            for name, text in self.logs.items():
                archive.writestr(name, text)
        with redirect_stdout(StringIO()) as output:
            code = inspect(self.root)
        return code, output.getvalue()

    def test_nested_steps_and_numeric_prefixes_do_not_change_identity_or_peak(self):
        code, text = self.report()
        self.assertEqual(code, 0)
        self.assertIn('job=91 snapshot=success errors=0 log=10.00s ci / first', text)
        self.assertIn('logs=2 timed=2 no-log=0', text)
        self.assertIn('minutes=0.50 span=30.00s peak=1', text)

    def test_stale_snapshot_measures_missing_and_open_jobs_without_inventing_verdicts(self):
        self.jobs[0].update(status='queued', conclusion=None, runner_id=0)
        self.logs['3_summary.txt'] = log('summary', 5, 25, errors=True)
        code, text = self.report()
        self.assertEqual(code, 1)
        self.assertIn('job=- snapshot=unlisted errors=1 log=20.00s summary', text)
        self.assertIn('job=91 snapshot=queued', text)
        self.assertIn('peak=2', text)

    def test_longest_job_is_not_always_the_last_to_finish(self):
        self.logs['8_ci _ first.txt'] = log('ci / first', 0, 25)
        code, text = self.report()
        self.assertEqual(code, 0)
        self.assertIn('longest=25.00s ci / first', text)
        self.assertIn('last-cleanup=2026-01-01 10:00:30.123456Z second', text)

    def test_no_cleanup_or_run_identity_never_adds_minutes(self):
        self.logs['0_second.txt'] = log('second', 1, None)
        self.logs['8_ci _ first.txt'] = log('ci / first', 0, 20, source='42')
        self.jobs.append(job(99, 'third'))
        code, text = self.report()
        self.assertEqual(code, 1)
        self.assertIn('excluded=no-cleanup', text)
        self.assertIn('excluded=no-run-marker', text)
        self.assertIn('no-log job=99', text)
        self.assertNotIn('minutes=', text)

    def test_errors_request_review_even_in_successful_metadata(self):
        self.logs['0_second.txt'] = log('second', 10, 30, errors=True)
        self.logs['8_ci _ first.txt'] = log('ci / first', 0, 10, errors=True)
        self.assertEqual(self.report()[0], 1)

    def test_wrong_checkout_run_or_duplicate_full_job_is_not_a_timing(self):
        for text in [log('second', 0, 2, source='  run-id: 43'),
                     log('second', 0, 2).replace(HEAD, 'b' * 40), log('second', 2, 1),
                     log('ci / first', 0, 2)]:
            self.logs['0_second.txt'] = text
            with self.assertRaises(ValueError):
                self.report()

    def test_unassigned_success_and_missing_snapshot_rows_need_review(self):
        self.jobs[0]['runner_id'] = 0
        code, text = self.report()
        self.assertEqual(code, 1)
        self.assertIn('snapshot=unassigned', text)
        self.jobs.pop()
        code, text = self.report()
        self.assertEqual(code, 1)
        self.assertIn('snapshot=unlisted', text)

    def test_rerun_and_duplicate_names_are_ambiguous(self):
        self.jobs.append(job(92, 'second'))
        with self.assertRaisesRegex(ValueError, 'ambiguous'):
            self.report()
        self.jobs.pop()
        for row in self.jobs:
            row['run_attempt'] = 2
        with self.assertRaisesRegex(ValueError, 'original attempt'):
            self.report()
