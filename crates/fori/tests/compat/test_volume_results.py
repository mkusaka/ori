"""Controls for private-volume evidence without creating a filesystem."""
import hashlib
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from zipfile import ZipFile

from io_assignments import VOLUME_CHECKS
from volume_results import VOLUME, audit, blob_sites, review, saved_run
from writers import LOCAL_WRITERS, NATIVE_RECOVERY


WRITERS = ['smudge', 'module-absorb']


def log(workers):
    rows = []
    for command in ('add', 'commit', 'stash'):
        for site in blob_sites(command, workers):
            if site.startswith('gc'):
                rows.append("writer/collector exits ['128', '0']")
            rows.append(f'PASS {command} {site}')
    return rows


def kernel_rows(names=(*LOCAL_WRITERS, 'module-absorb')):
    rows = []
    for name in names:
        rows.append(f'kernel retry {name} candidate initial 128 retry 0')
        if name not in NATIVE_RECOVERY:
            rows.append(f'kernel retry {name} Git initial 1 retry 0')
        rows.append(f'PASS kernel ENOSPC {name} retry 0 {{}}')
    return rows


KERNEL = kernel_rows(WRITERS)


class Volume(unittest.TestCase):
    def test_require_actual_retries_for_both_clients_where_applicable(self):
        names = [*LOCAL_WRITERS, 'module-absorb']
        rows = kernel_rows()
        self.assertEqual(sum(' candidate ' in row for row in rows), 13)
        self.assertEqual(sum(' Git ' in row for row in rows), 5)
        self.assertEqual(review(rows, log(2), names)['add'], 24)
        for i, row in enumerate(rows):
            for replacing in ([], [row, row], [rows[i-1]]):
                with self.subTest(i=i, replacing=replacing), self.assertRaises(ValueError):
                    review(rows[:i] + replacing + rows[i+1:], log(2), names)
        with self.assertRaisesRegex(ValueError, 'candidate'):
            review([r for r in rows if r.startswith('PASS')], log(2), names)
        with self.assertRaises(ValueError):
            review([rows[0], rows[0].replace('candidate', 'Git'), *rows[1:]], log(2), names)

    def test_reject_bad_or_reordered_client_statuses(self):
        lines = ['kernel retry smudge candidate initial 2 retry 0', 'kernel retry smudge Git initial 255 retry 0',
                 KERNEL[2]]
        self.assertEqual(review(lines, log(3), ['smudge'])['commit'], 34)
        for i in (0, 1):
            for status in ('initial 0 retry 0', 'initial 128 retry 128', 'initial -9 retry 0', 'initial 1 retry None'):
                bad = lines.copy()
                bad[i] = bad[i].split('initial')[0] + status
                with self.assertRaises(ValueError):
                    review(bad, log(3), ['smudge'])
        with self.assertRaises(ValueError):
            review([lines[1], lines[0], lines[2]], log(3), ['smudge'])

    def test_git_refusal_cannot_replace_a_missing_or_failed_candidate_retry(self):
        candidate = 'kernel retry smudge candidate initial 128 retry 0'
        refused = 'Git retry refused smudge initial 128 retry 1 state verified'
        for rows in ([refused], [refused, candidate], [candidate, refused, refused],
                     [candidate, refused, 'PASS kernel ENOSPC smudge retry 0 {}'],
                     [candidate.replace('retry 0', 'retry 1'), refused],
                     [candidate.replace('initial 128', 'initial 1'), refused],
                     [candidate, refused.replace('retry 1', 'retry 128')],
                     [candidate, refused.removesuffix(' state verified')],
                     [candidate, refused.replace('smudge', 'reset-keep')]):
            with self.subTest(rows=rows), self.assertRaises(ValueError):
                review(rows, log(2), ['smudge'])

    def test_worker_boundaries(self):
        for workers in (2, 3, 4):
            rows = log(workers)
            self.assertEqual(review(KERNEL, rows, WRITERS),
                             {'add': 8 * workers + 8, 'commit': 8 * workers + 10, 'stash': 8 * workers + 10})
        self.assertIn('PASS add link:87:kill', log(3))
        with self.assertRaises(ValueError):
            review(KERNEL, log(1), WRITERS)

    def test_missing_or_shifted_site(self):
        rows = log(4)
        for i in range(len(rows)):
            with self.assertRaises(ValueError):
                review(KERNEL, rows[:i] + rows[i+1:], WRITERS)
        for site in ('PASS commit rename:refs/heads/main:kill', 'PASS stash volume', 'PASS add gc-private'):
            i = rows.index(site)
            with self.assertRaises(ValueError):
                review(KERNEL, rows[:i] + rows[i-1:i] + rows[i+1:], WRITERS)
        with self.assertRaises(ValueError):
            review(KERNEL, [r.replace("'128', '0'", "'0', '128'") for r in rows], WRITERS)

    def test_kernel_receipts_are_exact(self):
        for index, writer in enumerate(WRITERS):
            row = KERNEL[3 * index + 2]
            for counters in ("{'both refused': 1}", "{'Git not stopped': 1}", "{'unmatched': 1}",
                             '{invalid}', '{} {}', '{ }', '{} ', ''):
                with self.subTest(index=index, counters=counters):
                    bad = KERNEL.copy()
                    bad[3 * index + 2] = row.replace('{}', counters)
                    with self.assertRaisesRegex(ValueError, writer):
                        review(bad, log(4), WRITERS)
            for bad in (KERNEL + [row], [row, row], [row]):
                with self.assertRaises(ValueError):
                    review(bad, log(4), WRITERS)

    def test_kernel_and_archive(self):
        for bad in (KERNEL[:-1], KERNEL[::-1], [KERNEL[0].replace('retry 0', 'retry 128'), *KERNEL[1:]]):
            with self.assertRaises(ValueError):
                review(bad, log(2), WRITERS)
        with TemporaryDirectory() as tmp:
            path = Path(tmp)/'volume.zip'
            with ZipFile(path, 'w') as z:
                z.writestr('volume.log', '\n'.join(KERNEL))
            with self.assertRaises(ValueError):
                audit(path, WRITERS)
            with ZipFile(path, 'a') as z:
                z.writestr('blobs.log', '\n'.join(log(4)))
            self.assertEqual(audit(path, WRITERS)['commit'], 42)


class RunEvidence(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name) / '42'
        self.root.mkdir()
        self.head = 'a' * 40
        self.path = self.root / (VOLUME + '.zip')
        self.save(kernel_rows())
        setup = 'Run test "$RUNNER_OS/$RUNNER_ARCH" = Linux/X64'
        steps = [dict(name=name, conclusion='success') for name in (setup, *VOLUME_CHECKS, 'Publish ' + VOLUME)]
        self.job = dict(id=5, name='writer errors ubuntu-24.04 volume', status='completed', conclusion='success',
                        runner_id=2, run_id=42, run_attempt=1, head_sha=self.head, steps=steps)

    def save(self, rows):
        with ZipFile(self.path, 'w') as z:
            z.writestr('volume.log', '\n'.join(rows))
            z.writestr('blobs.log', '\n'.join(log(4)))
        self.artifact = dict(id=7, name=VOLUME, workflow_run=dict(id=42, head_sha=self.head),
                             size_in_bytes=self.path.stat().st_size,
                             digest='sha256:' + hashlib.sha256(self.path.read_bytes()).hexdigest())

    def check_run(self):
        for key, row in [('jobs', self.job), ('artifacts', self.artifact)]:
            (self.root / (key + '.json')).write_text(json.dumps({'total_count': 1, key: [row]}))
        return saved_run(self.root, self.head)

    def test_require_independent_job_and_archive_success(self):
        self.assertEqual(self.check_run(), {'add': 40, 'commit': 42, 'stash': 42})
        for step in self.job['steps']:
            step['conclusion'] = 'skipped'
            with self.assertRaises(ValueError):
                self.check_run()
            step['conclusion'] = 'success'
        self.job['conclusion'] = 'failure'
        with self.assertRaises(ValueError):
            self.check_run()
        self.job['conclusion'] = 'success'
        self.save([row for row in kernel_rows() if row.startswith('PASS')])
        with self.assertRaisesRegex(ValueError, 'candidate'):
            self.check_run()

    def test_wrong_run_revision_attempt_or_digest(self):
        for obj, key, value in [(self.job, 'run_attempt', 2), (self.job, 'runner_id', 0),
                                (self.artifact['workflow_run'], 'id', 41), (self.job, 'head_sha', 'b' * 40),
                                (self.artifact, 'digest', 'sha256:' + '0' * 64)]:
            saved = obj[key]
            obj[key] = value
            with self.assertRaises(ValueError):
                self.check_run()
            obj[key] = saved
        self.head = 'c' * 40
        with self.assertRaisesRegex(ValueError, 'wrong volume run or head'):
            self.check_run()

    def test_oversized_member(self):
        self.save(['x' * (1 + (1 << 20))])
        with self.assertRaisesRegex(ValueError, 'oversized'):
            self.check_run()


if __name__ == '__main__':
    unittest.main()
