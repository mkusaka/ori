"""Tiny original-attempt fixtures for independent native writer inventories."""
from contextlib import redirect_stdout
import hashlib
from io import StringIO
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from zipfile import ZipFile

from io_assignments import MAC_MATRIX, assignments, zip_evidence
from io_platform import RETIREMENTS, audit, schedule
from replay_io import receipts


HEAD = 'a' * 40
ARM = 'ubuntu-24.04-arm'
MAC = 'macos-26'


class Platform(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.jobs = {}
        self.artifacts = []

    def build(self, platform, change=None):
        for name, (row, owner, _) in schedule(platform).items():
            job = self.jobs.setdefault(owner, dict(id=len(self.jobs) + 1, name=owner, run_id=9,
                run_attempt=1, head_sha=HEAD, runner_id=7, status='completed', conclusion='success', steps=[]))
            # schedule() iterates shard numbers, not the order each pair runs.
            phases = [dict(name=phase + ' ' + name, conclusion='success') for phase in ('Trial', 'Publish')]
            if owner.endswith(f" and {row['shard']}"):
                job['steps'].extend(phases)
            else:
                job['steps'][:0] = phases
            path = self.root / (name + '.zip')
            with ZipFile(path, 'w') as archive:
                if row['shard'] < 6:
                    archive.writestr('durability.log', 'separate controls')
                for group in row['writers'].splitlines():
                    kind, *writers = group.split()
                    lines = []
                    for writer in writers:
                        if writer in RETIREMENTS:
                            count = RETIREMENTS[writer][kind.endswith('-reftable')]
                            lines.extend(f'verified retirement {writer} case {i}' for i in range(count))
                    if 'merge-driver' in writers:
                        for suffix in ('/0', ''):
                            for error in (28, 5):
                                lines.append('verified merge cleanup without replay '
                                             f"('unlink', 1, '.git/.fori-stage-#{suffix}', {error})")
                    planned = len(lines) + len(writers)
                    lines.extend(f'{writer} {kind} baseline {{}}' for writer in writers)
                    lines.append(f'I/O writers {len(writers)} planned {planned} passed {planned} failures 0')
                    if change:
                        change(kind, writers, lines)
                    archive.writestr(kind + '.log', '\n'.join(lines) + '\n')
            self.artifacts.append(dict(id=100 + len(self.artifacts), name=name,
                workflow_run=dict(id=9, head_sha=HEAD), digest='sha256:' + hashlib.sha256(path.read_bytes()).hexdigest()))

    def report(self, platform=ARM, head=HEAD):
        for key, rows in [('jobs', list(self.jobs.values())), ('artifacts', self.artifacts)]:
            (self.root / (key + '.json')).write_text(json.dumps({'total_count': len(rows), key: rows[::-1]}))
        with redirect_stdout(StringIO()) as output:
            status = audit(self.root, platform, head)
        return status, output.getvalue()

    def cancelled_matrix(self):
        stamp = '2026-01-01T00:00:00Z'
        self.jobs[MAC_MATRIX] = dict(id=900, name=MAC_MATRIX, run_id=9, run_attempt=1,
            head_sha=HEAD, runner_id=None, labels=[], status='completed', conclusion='cancelled',
            steps=[], created_at=stamp, started_at=stamp, completed_at=stamp)
        return self.jobs[MAC_MATRIX]

    def test_unexpanded_cancelled_mac_does_not_erase_arm_or_fill_any_mac_slot(self):
        self.build(ARM)
        self.cancelled_matrix()
        status, text = self.report()
        self.assertEqual(status, 0)
        self.assertIn('job=900 macos-26 matrix cancelled before assignment', text)
        self.assertIn('successful-handoffs=6/6', text)
        status, text = self.report(MAC)
        self.assertEqual(status, 1)
        self.assertIn('archives=0/24 successful-handoffs=0/24', text)
        with redirect_stdout(StringIO()) as output:
            self.assertEqual(assignments(self.root), 1)
        self.assertIn('6 assigned names, 6/31 verified ZIPs', output.getvalue())

    def test_cancelled_placeholder_can_finish_one_second_before_creation(self):
        self.build(ARM)
        job = self.cancelled_matrix()
        job['completed_at'] = '2025-12-31T23:59:59Z'
        self.assertEqual(self.report()[0], 0)
        status, text = self.report(MAC)
        self.assertEqual(status, 1)
        self.assertIn('archives=0/24 successful-handoffs=0/24', text)
        for field, value in [('completed_at', '2025-12-31T23:59:58Z'), ('completed_at', '2026-01-01T00:00:01Z'),
                             ('completed_at', None), ('completed_at', 'invalid'), ('runner_id', 1),
                             ('steps', [{'name': 'Set up job'}]), ('labels', ['macos-26'])]:
            self.jobs[MAC_MATRIX] = job | {field: value}
            with self.subTest(field=field, value=value), self.assertRaisesRegex(ValueError, 'matrix cancellation'):
                self.report()

    def test_only_an_unassigned_cancelled_placeholder_is_ignored(self):
        self.build(ARM)
        job = self.cancelled_matrix()
        for key, value in [('runner_id', 17), ('runner_name', 'assigned'), ('labels', ['macos-26']),
                           ('steps', [{'name': 'Set up job'}]), ('status', 'queued'),
                           ('conclusion', 'failure'), ('conclusion', 'success'),
                           ('started_at', '2026-01-01T00:00:01Z'), ('name', MAC_MATRIX + ' extra')]:
            with self.subTest(key=key, value=value), self.assertRaisesRegex(ValueError, 'matrix'):
                self.jobs[MAC_MATRIX] = dict(job, **{key: value})
                self.report()
        self.jobs[MAC_MATRIX] = job
        self.jobs['duplicate'] = dict(job, id=901)
        with self.assertRaisesRegex(ValueError, 'matrix cancellation'):
            self.report()

    def test_cancelled_matrix_cannot_coexist_with_mac_evidence(self):
        self.build(ARM)
        self.build(MAC)
        self.cancelled_matrix()
        with self.assertRaisesRegex(ValueError, 'assigned shards'):
            self.report()
        self.jobs = {name: job for name, job in self.jobs.items() if MAC not in name}
        with self.assertRaisesRegex(ValueError, 'archive evidence'):
            self.report()
        self.artifacts = [a for a in self.artifacts if MAC not in a['name']]
        with self.assertRaisesRegex(ValueError, 'archive evidence'):
            self.report()

    def test_mac_can_finish_before_any_numbered_linux_job(self):
        self.build(MAC)
        self.assertEqual(len(self.jobs), 12)
        status, text = self.report(MAC)
        self.assertEqual(status, 0)
        self.assertIn('successful-handoffs=24/24', text)
        self.assertIn('retirement-markers=36/36', text)
        self.assertIn('archives=0/6', self.report()[1])

    def test_other_platform_cannot_fill_missing_owner_or_missing_phases(self):
        self.build(ARM)
        self.build(MAC)
        self.assertEqual(self.report()[0], 0)
        first = next(iter(self.jobs.values()))
        first['steps'].clear()
        self.assertEqual(self.report()[0], 1)
        del self.jobs[first['name']]
        self.assertIn('successful-handoffs=5/6', self.report()[1])
        self.assertEqual(self.report(MAC)[0], 0)

    def test_macos_must_match_actual_pairing(self):
        self.build(MAC)
        for job in self.jobs.values():
            prefix, first, _, last = job['name'].rsplit(' ', 3)
            job['name'] = f'{prefix} {last} and {first}'
            job['steps'] = job['steps'][2:] + job['steps'][:2]
            break
        with self.assertRaisesRegex(ValueError, 'expected writer errors'):
            self.report(MAC)

    def test_cache_replacement_cannot_substitute_unverified_bytes(self):
        self.build(ARM)
        item = self.artifacts[0]
        name = item['name']
        path = self.root / (name + '.zip')
        with zip_evidence(name, {name: path}, item) as (_, stream):
            newer = self.root / 'refresh'
            newer.write_bytes(b'not the verified archive')
            newer.replace(path)
            row, _, _ = schedule(ARM)[name]
            self.assertGreater(receipts(path, row, stream=stream)['passed'], 0)
        self.assertTrue(stream.closed)
        self.assertEqual(path.read_bytes(), b'not the verified archive')

    def test_digest_head_attempt_and_platform_guards(self):
        self.build(ARM)
        with self.assertRaisesRegex(ValueError, 'checkout'):
            self.report(head='b' * 40)
        with self.assertRaisesRegex(ValueError, 'numbered Linux'):
            self.report('ubuntu-24.04')
        self.artifacts[0]['digest'] = 'sha256:' + '0' * 64
        with self.assertRaisesRegex(ValueError, 'digest mismatch'):
            self.report()
        for job in self.jobs.values():
            job['run_attempt'] = 2
        with self.assertRaisesRegex(ValueError, 'original attempt'):
            self.report()

    def test_verified_retirements_cannot_exceed_passed_trials(self):
        def undercount(kind, writers, lines):
            if 'commit-staged' in writers:
                lines[-1] = f'I/O writers {len(writers)} planned 1 passed 1 failures 0'
        self.build(ARM, undercount)
        with self.assertRaisesRegex(ValueError, 'invalid .* totals'):
            self.report()

    def test_ordinary_success_does_not_replace_one_missing_reservation(self):
        def omit(kind, writers, lines):
            if kind == 'sha256-files' and 'push-quiet' in writers:
                lines.remove('verified retirement push-quiet case 7')
                lines.append('PASS retry state push-quiet')
        self.build(ARM, omit)
        status, text = self.report()
        self.assertEqual(status, 1)
        self.assertIn('push-quiet verified-lines=7/8', text)
        self.assertIn('retirement-markers=35/36', text)

    def test_eight_relinks_are_not_four_cleanup_probes(self):
        def omit(kind, writers, lines):
            if kind == 'sha1-files' and 'merge-driver' in writers:
                lines.remove("verified merge cleanup without replay ('unlink', 1, '.git/.fori-stage-#/0', 5)")
        self.build(ARM, omit)
        status, text = self.report()
        self.assertEqual(status, 1)
        self.assertIn('merge-driver verified-lines=8/8 failure-lines=0 cleanup=3/4', text)
        self.assertIn('retirement-markers=35/36', text)

    def test_cleanup_ordinal_change_cannot_hide_duplicate_suffix_and_error(self):
        def duplicate(kind, writers, lines):
            if 'merge-driver' in writers:
                lines.insert(0, "verified merge cleanup without replay ('unlink', 9, '.git/.fori-stage-#', 28)")
        self.build(ARM, duplicate)
        with self.assertRaisesRegex(ValueError, 'repeated merge cleanup'):
            self.report()

    def test_repeated_marker_cannot_balance_a_missing_marker(self):
        def repeat(kind, writers, lines):
            if 'push-quiet' in writers:
                lines[lines.index('verified retirement push-quiet case 7')] = 'verified retirement push-quiet case 6'
        self.build(ARM, repeat)
        with self.assertRaisesRegex(ValueError, 'repeated retirement label'):
            self.report()

    def test_retirement_baseline_failure_is_not_an_extra_ordinary_writer(self):
        def fail(kind, writers, lines):
            if kind == 'sha1-files' and 'commit-staged' in writers:
                lines.insert(0, 'FAIL retirement baseline commit-staged case error')
                lines[-1] = lines[-1].replace('failures 0', 'failures 1')
        self.build(ARM, fail)
        status, text = self.report()
        self.assertEqual(status, 1)
        self.assertIn('commit-staged verified-lines=87/87 failure-lines=1', text)
        self.assertIn('failures=1 retirement-markers=35/36', text)
