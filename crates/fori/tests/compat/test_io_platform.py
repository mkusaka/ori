"""Tiny original-attempt fixtures for independent native writer inventories."""
from contextlib import redirect_stdout
import hashlib
from io import StringIO
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch
from zipfile import ZipFile

from io_assignments import LINUX_MATRIX, MAC_MATRIX, assignments, zip_evidence
from io_platform import KINDS, RETIREMENTS, audit, schedule, writer_evidence
from replay_io import receipts
from test_durability_results import sample
from test_io_delta import receipts as ordinary
from test_retirement_results import migration_log, migration_trace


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

    def build(self, platform, change=None, *, durability=sample):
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
                    archive.writestr('durability.log', durability(row['shard']))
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
            self.artifacts.append(dict(id=100 + len(self.artifacts), name=name, size_in_bytes=path.stat().st_size,
                workflow_run=dict(id=9, head_sha=HEAD), digest='sha256:' + hashlib.sha256(path.read_bytes()).hexdigest()))

    def report(self, platform=ARM, head=HEAD, *, strict=False):
        for key, rows in [('jobs', list(self.jobs.values())), ('artifacts', self.artifacts)]:
            (self.root / (key + '.json')).write_text(json.dumps({'total_count': len(rows), key: rows[::-1]}))
        with redirect_stdout(StringIO()) as output:
            status = audit(self.root, platform, head, require_writer_evidence=strict)
        return status, output.getvalue()

    def cancelled_matrix(self):
        stamp = '2026-01-01T00:00:00Z'
        self.jobs[MAC_MATRIX] = dict(id=900, name=MAC_MATRIX, run_id=9, run_attempt=1,
            head_sha=HEAD, runner_id=None, labels=[], status='completed', conclusion='cancelled',
            steps=[], created_at=stamp, started_at=stamp, completed_at=stamp)
        return self.jobs[MAC_MATRIX]

    def test_inventory_is_not_evidence_of_ordinary_sites(self):
        for platform, shards in ((ARM, 6), (MAC, 24)):
            self.build(platform)
            self.assertEqual(self.report(platform)[0], 0)
            status, text = self.report(platform, strict=True)
            self.assertEqual(status, 1)
            self.assertIn('incomplete writer target inventory', text)
            self.assertIn(f'successful-handoffs=0/{shards}', text)
            self.assertIn('retirement-markers=36/36', text)
            self.assertIn(f'writer-evidence=0/{shards} ordered-retirements=0/36', text)
            self.assertIn('durability=284/284 assigned=284/284', text)

    def small_plan(self, change=None):
        # Keep real assignment and durability checks, with just one retirement writer.
        rows = [dict(os=ARM, shard=i, writers=kind + ' refs-migrate') for i, kind in enumerate(KINDS)]
        rows.extend(dict(os=ARM, shard=i, writers='sha1-files add') for i in (4, 5))
        self.enterContext(patch('io_platform.io_jobs', return_value=rows))
        self.enterContext(patch.dict(RETIREMENTS, {'refs-migrate': (32, 32)}, clear=True))

        def populate(kind, writers, lines):
            if writers == ['add']:
                lines[:] = ordinary()
            else:
                lines[:] = migration_log(kind, list(migration_trace(kind)))
            if change:
                change(kind, writers, lines)

        self.build(ARM, populate)

    def test_strict_evidence_accepts_complete_sites_and_migration_reservations(self):
        self.small_plan()
        status, text = self.report(strict=True)
        self.assertEqual(status, 0, text)
        self.assertIn('successful-handoffs=6/6', text)
        self.assertIn('writer-evidence=6/6 ordered-retirements=4/4', text)

    def test_order_and_peer_identity_matter_even_when_every_count_balances(self):
        def swap(kind, writers, lines):
            if writers == ['add']:
                return
            if kind == 'sha1-files':
                lines[0], lines[1] = lines[1], lines[0]
            if kind == 'sha256-reftable':
                lines[lines.index('verified migration peer config')] = 'verified migration peer draft'

        self.small_plan(swap)
        self.assertEqual(self.report()[0], 0)
        status, text = self.report(strict=True)
        self.assertEqual(status, 1)
        self.assertIn('sha1-files refs-migrate: 32 receipts; missing or out of order', text)
        self.assertIn('sha256-reftable refs-migrate: 32 receipts; incomplete migration reservation', text)
        self.assertIn('retirement-markers=4/4', text)
        self.assertIn('writer-evidence=4/6 ordered-retirements=2/4', text)
        self.assertIn('durability=284/284 assigned=284/284', text)

    def test_changed_site_in_non_retirement_writer_cannot_borrow_clean_retirements(self):
        def shift(kind, writers, lines):
            if writers == ['add']:
                lines[3] = lines[3].replace('.git/index.lock', '.git/other.lock')

        self.small_plan(shift)
        self.assertEqual(self.report()[0], 0)
        status, text = self.report(strict=True)
        self.assertEqual(status, 1)
        self.assertIn('site does not match planned target', text)
        self.assertIn('successful-handoffs=4/6', text)
        self.assertIn('writer-evidence=4/6 ordered-retirements=4/4', text)

    def test_failed_baseline_cannot_count_as_reconciled_even_with_balanced_totals(self):
        def refuse(kind, writers, lines):
            if writers == ['add']:
                lines[:] = ['FAIL add baseline error', 'I/O writers 1 planned 1 passed 0 failures 1']

        self.small_plan(refuse)
        status, text = self.report(strict=True)
        self.assertEqual(status, 1)
        self.assertEqual(text.count('failed writer baselines=1'), 2)
        self.assertIn('writer-evidence=4/6 ordered-retirements=4/4', text)
        self.assertIn('successful-handoffs=4/6', text)
        self.assertIn('durability=284/284 assigned=284/284', text)

    def test_bad_sites_do_not_hide_the_other_format_in_the_same_archive(self):
        kind = 'sha256-files'
        row = dict(os=ARM, shard=7, writers='sha1-files add\n' + kind + ' refs-migrate')
        path = self.root / 'paired.zip'
        with ZipFile(path, 'w') as archive:
            archive.writestr('sha1-files.log', '\n'.join([ordinary()[0], ordinary()[-1]]))
            archive.writestr(kind + '.log', '\n'.join(migration_log(kind, list(migration_trace(kind)))))
        with path.open('rb') as stream, redirect_stdout(StringIO()) as output:
            self.assertEqual(receipts(path, row, stream=stream)['writers'], 2)
            self.assertEqual(writer_evidence(stream, row), (False, 1))
        self.assertIn('sha1-files invalid writer evidence', output.getvalue())

    def test_same_verified_stream_supplies_ordered_labels_after_cache_replacement(self):
        self.small_plan()
        item = self.artifacts[0]
        name = item['name']
        path = self.root / (name + '.zip')
        row, _, _ = schedule(ARM)[name]
        with zip_evidence(name, {name: path}, item) as (_, stream):
            receipts(path, row, stream=stream)
            newer = self.root / 'refresh'
            newer.write_bytes(b'not the verified archive')
            newer.replace(path)
            self.assertEqual(writer_evidence(stream, row), (True, 1))
        self.assertTrue(stream.closed)

    def test_complete_writer_totals_cannot_replace_failed_commit_publication(self):
        self.build(ARM, durability=lambda i: sample(i) if i else b'Traceback\nRuntimeError: unexpected publication\n')
        status, text = self.report()
        self.assertEqual(status, 1)
        self.assertIn('unexpected row 1; expected PASS durability -all default', text)
        self.assertIn('successful-handoffs=5/6', text)
        self.assertIn('failures=0 retirement-markers=36/36', text)
        self.assertIn('durability=236/284 assigned=236/284', text)
        self.assertNotIn('RuntimeError', text)

    def test_mac_peer_cannot_supply_another_partition_or_borrow_linux_rows(self):
        self.build(ARM)
        self.build(MAC, durability=lambda i: sample(4 if i == 5 else i))
        status, text = self.report(MAC)
        self.assertEqual(status, 1)
        self.assertIn('writer-errors-macos-26-5.zip: unexpected row 1', text)
        self.assertIn('successful-handoffs=23/24', text)
        self.assertIn('durability=240/284 assigned=240/284', text)
        status, text = self.report(ARM)
        self.assertEqual(status, 0)
        self.assertIn('durability=284/284 assigned=284/284', text)

    def test_published_failed_writer_retains_valid_durability_but_not_success(self):
        self.build(ARM)
        job = self.jobs[f'writer errors {ARM} 0']
        job['conclusion'] = job['steps'][0]['conclusion'] = 'failure'
        status, text = self.report()
        self.assertEqual(status, 1)
        self.assertIn('successful-handoffs=5/6', text)
        self.assertIn('durability=284/284 assigned=284/284', text)
        job['steps'][1]['conclusion'] = 'failure'
        self.assertIn('durability=284/284 assigned=236/284', self.report()[1])

    def test_durability_assignment_needs_integer_identities_before_grouping(self):
        self.build(ARM)
        job = self.jobs[f'writer errors {ARM} 0']
        artifact = self.artifacts[0]
        for row, key, value in [(job, 'run_attempt', True), (job, 'run_attempt', 1.0),
                                (job, 'run_id', 9.0), (job, 'id', False), (artifact, 'id', -1),
                                (artifact['workflow_run'], 'id', 9.0)]:
            original = row[key]
            row[key] = value
            with self.subTest(key=key, value=value), self.assertRaises(ValueError):
                self.report()
            row[key] = original

    def test_archive_without_a_completed_trial_is_not_assigned_durability(self):
        self.build(ARM)
        job = self.jobs[f'writer errors {ARM} 0']
        for change in [dict(runner_id=x) for x in (None, False, True, 0, -1, '7')] + [
                dict(status='in_progress'), dict(conclusion='cancelled'), dict(steps=job['steps'][1:]),
                dict(steps=[job['steps'][0] | dict(conclusion='failure'), job['steps'][1]])]:
            with self.subTest(change=change):
                self.jobs[job['name']] = job | change
                status, text = self.report()
                self.assertEqual(status, 1)
                self.assertIn('durability=284/284 assigned=236/284', text)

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

    def test_post_volume_cancellation_keeps_only_the_first_arm_matrix(self):
        self.build(ARM)
        placeholder = dict(self.cancelled_matrix(), id=901, name=LINUX_MATRIX)
        self.jobs[LINUX_MATRIX] = placeholder
        volume = 'writer errors ubuntu-24.04 volume'
        self.jobs[volume] = dict(placeholder, name=volume, id=902)
        with self.assertRaisesRegex(ValueError, 'ambiguous'):
            self.report()
        for n in (2, 4, 5):
            del self.jobs[f'writer errors {ARM} {n}']
        with self.assertRaisesRegex(ValueError, 'archive evidence'):
            self.report()
        self.artifacts = [a for a in self.artifacts if a['name'][-1] in '013']
        with self.assertRaisesRegex(ValueError, 'archive evidence'):
            self.report()
        for n in (2, 4, 5):
            (self.root / f'writer-errors-{ARM}-{n}.zip').unlink()
        status, text = self.report()
        self.assertEqual(status, 1)
        self.assertIn('job=901 post-volume matrix cancelled before assignment', text)
        self.assertIn('archives=3/6 successful-handoffs=3/6', text)
        for change in (dict(steps=[{'name': 'Set up job'}]), dict(runner_id=False), dict(conclusion='failure')):
            self.jobs[LINUX_MATRIX] = placeholder | change
            with self.assertRaisesRegex(ValueError, 'matrix cancellation'):
                self.report()
        self.jobs[LINUX_MATRIX] = placeholder
        for name in (volume, f'writer errors {ARM} 3'):
            job = self.jobs.pop(name)
            with self.assertRaisesRegex(ValueError, 'ambiguous'):
                self.report()
            self.jobs[name] = job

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

    def test_verified_zip_requires_the_reported_integer_byte_length(self):
        self.build(ARM)
        item = self.artifacts[0]
        size = item.pop('size_in_bytes')
        with self.assertRaisesRegex(ValueError, 'wrong ZIP size'):
            self.report()
        for wrong in (size - 1, size + 1, float(size), str(size), None, True):
            item['size_in_bytes'] = wrong
            with self.subTest(size=wrong), self.assertRaisesRegex(ValueError, 'wrong ZIP size'):
                self.report()
        item['size_in_bytes'] = size
        self.assertEqual(self.report()[0], 0)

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
