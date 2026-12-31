"""Saved action markers and tiny result archives; no runner or network required."""
from contextlib import redirect_stdout
import hashlib
from io import StringIO
import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch
import warnings
from zipfile import ZipFile

from arm_handoffs import TOOLS, UPKEEP_PAIRS, check, check_samples, plan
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

    def build(self, panel, *, change=None):
        self.panel = panel
        self.jobs, self.items = [], []
        producer, client, trials = plan(panel)
        bundles = {client: self.artifact(client)}
        if panel == 'upkeep':
            bundles['upkeep-release-ARM64'] = self.artifact('upkeep-release-ARM64')
        self.line = LINE.replace('unknown-linux-gnu', 'apple-darwin') if panel.endswith('-macos') else LINE
        client_digest = hashlib.sha256((self.line + '\n').encode()).hexdigest()
        self.record(producer, [self.line] + [line for _, _, lines in bundles.values() for line in lines])
        for name, (source, result) in trials.items():
            events = []
            if source:
                number, digest, _ = bundles[source]
                events = [f'- {source} (ID: {number}, Size: 43, Expected Digest: sha256:{digest})',
                          'SHA256 digest of downloaded artifact is ' + digest]
                if source == client:
                    events.extend(['  FORI_CLIENT_DIGEST: ' + client_digest, self.line])
            if panel not in ('upkeep', 'transfer'):
                name += ' more arguments...'
            timing = panel != 'transfer' and source == client
            self.record(name, events + self.artifact(result, timing, change)[2])

    def artifact(self, name, timing=False, change=None, candidate=CANDIDATE):
        number = len(self.items) + 90
        path = self.root / (name + '.zip')
        with ZipFile(path, 'w') as archive:
            if timing:
                rows = self.tool_rows(name) if self.panel in TOOLS else [dict(host=dict(candidate_sha256=candidate))]
                samples = json.dumps(rows).encode()
                receipt = dict(artifact=name, run='42', commit=HEAD, client=self.line.split()[1],
                               candidate_sha256=candidate, samples_sha256=hashlib.sha256(samples).hexdigest())
                if change:
                    change(receipt, archive)
                if receipt:
                    archive.writestr('client.json', json.dumps(receipt))
                archive.writestr('samples.json', samples)
            else:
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
        if self.panel in TOOLS:
            label = 'macos-26' if self.panel.endswith('-macos') else 'ubuntu-24.04-arm'
            self.jobs[-1].update(labels=[label], runner_group_name='GitHub Actions', runner_group_id=0,
                                 head_branch='fori-ci/bench-design-local-sha1-files-1', workflow_name='fori bench')
        if self.panel not in ('transfer', 'upkeep'):
            phases = (['Run bash crates/fori/ci/compat_clients.sh pack-bench'] if number == 1 else
                      ['Run actions/download-artifact@v8', 'Run bash crates/fori/ci/compat_clients.sh restore-bench',
                       'Run if [[ -n $PILOT ]]; then export FORI_ARM_SAMPLE="$PILOT"; fi',
                       'Bind returned samples to the restored client'])
            self.jobs[-1]['steps'] = [dict(name=phase, conclusion='success')
                                      for phase in [*phases, 'Run actions/upload-artifact@v7']]
        text = log(name, 1, 5, source='\n2026-01-01T10:00:02.1234567Z '.join(events))
        (self.root / f'{number}.log').write_text(text)

    def run_check(self, *, require_hosted=False, require_samples=False):
        for key, rows in [('jobs', self.jobs), ('artifacts', self.items)]:
            (self.root / (key + '.json')).write_text(json.dumps({'total_count': len(rows), key: rows}))
        with redirect_stdout(StringIO()) as output:
            status = check(self.root, self.panel, require_hosted=require_hosted, require_samples=require_samples)
        return status, output.getvalue()

    def tool_rows(self, name):
        size = name.split('-')[-1]
        host = dict(cpu='test', candidate_sha256=CANDIDATE)
        pair = dict(a=dict(wall_ns=1), b=dict(wall_ns=2))
        rows = [dict(name=f'{size}/{op}/plain', host=host, starts=starts, group='Asked by tools',
                     state='ok', reference='plain', cold=False, pairs=[pair] * 20)
                for op, starts in [('head', 10), ('branch', 5), ('for-each-ref', 5),
                                   ('ls-files', 2), ('batch', 1), ('merge-base', 5)]]
        if name.startswith('raw-ubuntu-'):
            rows.append(rows[0] | dict(name=f'{size}/head/plain/cold', starts=1, cold=True))
        rows.append(rows[0] | dict(name=f'{size}/rev-list-count/plain', starts=2))
        return rows

    def test_tool_handoffs_select_only_the_three_local_shards_per_replica(self):
        import shards
        for panel in TOOLS:
            self.build(panel)
            mac = panel.endswith('-macos')
            system = 'macos-26' if mac else 'ubuntu-24.04-arm'
            prefix = 'sample-macos' if mac else 'sample'
            matrix = shards.design('local', 'sha1', 'files')
            expected = {f"raw-{system}-{i}-{s['id']}" for s in matrix if 'batch' in s['ops'].split()
                        for i in range(1, 6)}
            self.assertEqual({a['name'] for a in self.items[1:]}, expected)
            self.jobs.append(self.jobs[1] | dict(id=99, name=f'{prefix} ({system}, 1, 20, many, many, many)'))
            self.artifact(f'raw-{system}-1-many')
            status, text = self.run_check()
            self.assertEqual(status, 0, text)
            self.assertIn('checked measurement inventories=15/15', text)
            self.assertIn('handoffs=15/15', text)
            with patch.dict(self.jobs[1], runner_group_id=1):
                self.assertEqual(self.run_check()[0], 1)
            with patch.dict(self.jobs[1]['steps'][2], conclusion='skipped'):
                self.assertIn('handoffs=14/15', self.run_check()[1])
            with patch.dict(self.jobs[1], head_branch='fori-ci/bench-hour-1'), self.assertRaisesRegex(ValueError, 'DESIGN'):
                self.run_check()
            self.artifact(f'raw-{system}-6-local-go')
            with self.assertRaisesRegex(ValueError, 'unplanned'):
                self.run_check()

    def test_diagnostics_and_cold_controls_cannot_fill_missing_tool_measurements(self):
        for system in ('ubuntu-24.04-arm', 'macos-26'):
            target = f'raw-{system}-1-local-go'
            rows = self.tool_rows(target)
            for i in range(len(rows) - 1):
                for replacement in ([], [rows[i], rows[i]], [rows[-1]], [rows[i] | dict(state='failed')],
                                    [rows[i] | dict(pairs=rows[i]['pairs'][:-1])], [rows[i] | dict(starts=True)],
                                    [rows[i] | dict(cold=not rows[i]['cold'])], [rows[i] | dict(group='Looking')]):
                    with self.assertRaises(ValueError):
                        check_samples(target, json.dumps(rows[:i] + replacement + rows[i+1:]).encode(), CANDIDATE)
            for change in (dict(name='linux/head/plain'), dict(host=dict(cpu='another')),
                           dict(pairs=[dict(a=dict(wall_ns=0), b=dict(wall_ns=1))] * 20)):
                with self.assertRaises(ValueError):
                    check_samples(target, json.dumps([rows[0] | change, *rows[1:]]).encode(), CANDIDATE)

    def test_valid_hashes_and_receipts_do_not_prove_a_complete_trial(self):
        with self.assertRaisesRegex(ValueError, 'not timing samples'):
            self.run_check(require_samples=True)
        for panel in ('hour', 'hour-macos', 'groups-hour', 'groups-hour-macos', 'upkeep'):
            self.build(panel)
            self.assertEqual(self.run_check()[0], 0)
            with self.assertRaisesRegex(ValueError, r'(raw|sample)-.*: invalid measurement'):
                self.run_check(require_samples=True)

    def test_hour_rows_need_the_assigned_operations_and_twenty_pairs(self):
        import bench
        import shards

        side = dict(wall_ns=2, server_ns=1)
        pair = dict(a=side, b=side)
        ops = {label: (group, starts) for group, label, _, _, starts in bench.OPS}
        for shard in shards.hour() + shards.hour_groups():
            target = 'raw-ubuntu-24.04-arm-1-' + shard['id']
            if shard['id'] == 'hour-upkeep':
                expected = {f'small/{op}': ('Upkeep', 1) for op in ('gc', 'repack', 'commit-graph')}
            else:
                expected = {f"{shard['size']}/{op}/plain": ops[op] for op in shard['ops'].split()}
            rows = [dict(name=name, group=group, starts=starts, state='ok', cold=False,
                         reference='plain', host=dict(cpu='test'), pairs=[pair] * 20,
                         rss_limit=2147483648, memory_ok=True, size_ok=True)
                    for name, (group, starts) in expected.items()]

            def validate(data):
                check_samples(target, json.dumps(data).encode(), CANDIDATE)

            validate(rows)
            for change in (dict(state='failed'), dict(pairs=[pair] * 19), dict(cold=True),
                           dict(name='other'), dict(group='wrong'), dict(host=dict(cpu=''))):
                with self.assertRaises(ValueError):
                    validate([rows[0] | change, *rows[1:]])
            if shard['id'] == 'hour-upkeep':
                with self.assertRaisesRegex(ValueError, 'upkeep checks'):
                    validate([rows[0] | dict(memory_ok=False), *rows[1:]])
                for size in ('go', 'linux'):
                    data = [row | dict(name=row['name'].replace('small/', size + '/')) for row in rows]
                    check_samples(f'sample-{size}-1', json.dumps(data).encode(), CANDIDATE)
                    with self.assertRaises(ValueError):
                        check_samples(f'sample-{size}-1', json.dumps(rows).encode(), CANDIDATE)

    def test_placement_checks_only_the_selected_producer_and_consumers(self):
        for panel in ('hour', 'hour-macos', 'groups-hour', 'groups-hour-macos', 'transfer'):
            self.build(panel)
            label = 'macos-26' if panel.endswith('-macos') else 'ubuntu-24.04-arm'
            for row in self.jobs:
                row.update(labels=[label], runner_group_name='GitHub Actions', runner_group_id=0)
            self.jobs.append(job(99, 'plan') | dict(labels=['pool'], runner_group_name='Default', runner_group_id=1))
            status, text = self.run_check(require_hosted=True)
            self.assertEqual(status, 0, text)
            self.assertEqual(text.count('hosted=True'), len(self.jobs)-1)
            for index in (0, 1, -2):
                original = self.jobs[index]
                for change in [dict(labels=['pool']), dict(labels=[label, 'pool']), dict(labels=[]),
                               dict(runner_group_name='Default'), dict(runner_group_id=1),
                               dict(runner_group_id=False), dict(runner_group_id=None)]:
                    self.jobs[index] = original | change
                    with self.subTest(panel=panel, index=index, change=change):
                        status, text = self.run_check(require_hosted=True)
                        self.assertEqual(status, 1, text)
                        self.assertIn(f"job={original['id']} required label={label} hosted=False", text)
                self.jobs[index] = original

    def test_hour_reader_matches_the_branch_matrix_before_job_name_truncation(self):
        planner = Path(__file__).resolve().parents[1] / 'bench/shards.py'
        for panel in ('hour', 'groups-hour'):
            env = dict(os.environ, GITHUB_REF_NAME=f'fori-ci/bench-{panel}-1')
            output = subprocess.check_output([sys.executable, '-B', planner, 'bench', '--runners'],
                                             env=env, text=True)
            rows = dict(line.split('=', 1) for line in output.splitlines())
            for system, suffix, sample in [('linux', '', 'sample'), ('macos', '-macos', 'sample-macos')]:
                expected = {}
                for replica in json.loads(rows[system]):
                    for shard in json.loads(rows['shards']):
                        self.assertEqual((shard['hour'], shard['algo'], shard['refs']), (True, 'sha1', 'files'))
                        args = [*replica.values(), *shard.values()]
                        prefix = ', '.join(map(str, args[:5]))
                        key = f'{sample} ({prefix},'
                        self.assertLess(len(key), 90)
                        expected[key] = f"raw-{replica['os']}-{replica['job']}-{shard['id']}"
                _, _, trials = plan(panel + suffix)
                self.assertEqual(expected, {key: result for key, (_, result) in trials.items()})

    def test_supplement_checks_both_small_shards_without_borrowing_ordinary_samples(self):
        for panel, os, sample, producer, client in [
                ('groups-hour', 'ubuntu-24.04-arm', 'sample', 'linux-tools', 'bench-client-Linux-ARM64'),
                ('groups-hour-macos', 'macos-26', 'sample-macos', 'macos-tools', 'bench-client-macOS-ARM64')]:
            self.build(panel)
            expected = {(f'{sample} ({os}, {replica}, 20, hour-{shard}, small, more arguments...',
                         f'raw-{os}-{replica}-hour-{shard}')
                        for replica in range(1, 6) for shard in ('worktrees', 'upkeep')}
            actual = [(j['name'], a['name']) for j, a in zip(self.jobs, self.items, strict=True)]
            self.assertEqual(actual[0], (producer, client))
            self.assertEqual(set(actual[1:]), expected)
            status, text = self.run_check()
            self.assertEqual(status, 0, text)
            self.assertIn('receipts=10/10', text)
            self.assertIn('logged=10/10 archives=10/10 handoffs=10/10', text)
            self.panel = panel.removeprefix('groups-')
            with self.assertRaisesRegex(ValueError, 'unplanned results'):
                self.run_check()
            self.panel = panel
            self.artifact(f'raw-{os}-1-hour-go')
            with self.assertRaisesRegex(ValueError, 'unplanned results'):
                self.run_check()
            self.items.pop()
            self.items.pop()
            status, text = self.run_check()
            self.assertEqual(status, 1)
            self.assertIn('archives=9/10 handoffs=9/10', text)

    def test_supplement_rejects_an_unpublished_extra_job_and_wrong_fixture(self):
        self.build('groups-hour')
        name = self.jobs[1]['name']
        for old, new in [('small', 'go'), ('20,', '10,'), ('1,', '6,'), ('worktrees', 'linux')]:
            with self.subTest(field=old):
                self.jobs.append(job(100, name.replace(old, new)))
                with self.assertRaisesRegex(ValueError, 'unexpected sample job'):
                    self.run_check()
                self.jobs.pop()
        self.jobs.append(job(100, 'sample-macos (macos-26, 1, 20, hour-worktrees, small, ...'))
        self.assertEqual(self.run_check()[0], 0)

    def test_supplement_requires_real_runner_ids_even_with_complete_receipts(self):
        self.build('groups-hour-macos')
        for row, expected in [(self.jobs[0], 0), (self.jobs[1], 9), (self.jobs[-1], 9)]:
            original = row['runner_id']
            for value in (True, -1, '9', 0, None):
                row['runner_id'] = value
                status, text = self.run_check()
                self.assertEqual(status, 1)
                self.assertIn(f'logged=10/10 archives=10/10 handoffs={expected}/10', text)
            row['runner_id'] = original

    def test_hour_publication_cannot_replace_restore_or_binding(self):
        for panel in ('hour', 'groups-hour-macos'):
            self.build(panel)
            for row, count in [(self.jobs[0], 0), (self.jobs[-1], 9)]:
                original = row['steps']
                changes = [original[::-1], original * 2]
                for i, phase in enumerate(original):
                    changes.append(original[:i] + original[i+1:])
                    for result in ('failure', 'skipped'):
                        changes.append(original[:i] + [phase | dict(conclusion=result)] + original[i+1:])
                for changed in changes:
                    row['steps'] = changed
                    status, text = self.run_check()
                    self.assertEqual(status, 1)
                    self.assertIn('incomplete hour handoff steps', text)
                    self.assertIn(f'logged=10/10 archives=10/10 handoffs={count}/10', text)
                row['steps'] = original

    def test_only_one_measurement_between_restore_and_binding(self):
        self.build('hour')
        steps = self.jobs[1]['steps']
        old = dict(name='Run if [[ $GITHUB_REF_NAME == fori-ci/bench-age-* ]]; then', conclusion='success')
        steps.insert(2, old)
        self.assertEqual(self.run_check()[0], 1)
        steps.pop(3)
        self.assertEqual(self.run_check()[0], 0)
        steps[2], steps[3] = steps[3], steps[2]
        self.assertEqual(self.run_check()[0], 1)

    def test_pool_receipts_prove_handoffs_not_hosted_placement(self):
        self.build('hour')
        for i, row in enumerate(self.jobs):
            row.update(labels=['pool'] if i else ['ubuntu-24.04-arm'], runner_group_id=int(bool(i)),
                       runner_group_name='Default' if i else 'GitHub Actions')
        self.assertEqual(self.run_check()[0], 0)
        status, text = self.run_check(require_hosted=True)
        self.assertEqual(status, 1)
        self.assertIn('receipts=10/10', text)
        self.assertIn('logged=10/10 archives=10/10 handoffs=0/10', text)
        self.build('upkeep')
        with self.assertRaisesRegex(ValueError, 'hour or transfer'):
            self.run_check(require_hosted=True)

    def test_macos_hour_requires_the_darwin_producer_restore_and_receipt(self):
        self.build('hour-macos')
        self.assertEqual(self.jobs[0]['name'], 'macos-tools')
        self.assertEqual(self.items[0]['name'], 'bench-client-macOS-ARM64')
        self.assertIn('raw-macos-26-5-hour-linux', self.run_check()[1])
        self.assertEqual(self.run_check()[0], 0)
        for number, count in [(1, 0), (2, 9)]:
            path = self.root / f'{number}.log'
            original = path.read_text()
            path.write_text(original.replace(self.line, LINE))
            status, text = self.run_check()
            self.assertEqual(status, 1)
            self.assertIn(f'handoffs={count}/10', text)
            path.write_text(original)
        self.build('hour-macos', change=lambda receipt, _: receipt.update(client=LINE.split()[1]))
        with self.assertRaisesRegex(ValueError, 'wrong ARM client'):
            self.run_check()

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

    def paired(self):
        self.build('upkeep')
        by_name = {j['name']: j for j in self.jobs}
        for name, (storage, random) in UPKEEP_PAIRS.items():
            owner = by_name[storage]
            peer = by_name[random]
            self.jobs.remove(peer)
            first = self.root / f"{owner['id']}.log"
            second = self.root / f"{peer['id']}.log"
            left = first.read_text().replace(storage, name).splitlines(keepends=True)
            right = second.read_text().splitlines(keepends=True)
            # One download, then both publications before cleanup.
            first.write_text(''.join(left[:-1] + right[-5:-1] + left[-1:]))
            owner['name'] = name
            for line in first.read_text().splitlines():
                if 'Uploading artifact: ' in line:
                    target = line.split('Uploading artifact: ')[1].removesuffix('.zip')
                    owner['steps'].extend(dict(name=f'{phase} {target}', conclusion='success')
                                          for phase in ('Trial', 'Publish'))
        return owner, first, peer

    def test_one_restore_can_account_for_two_distinct_upkeep_archives(self):
        owner, _, _ = self.paired()
        self.assertEqual(len(self.jobs), 16)  # producer, ten timing, four paired, one Mac
        status, text = self.run_check()
        self.assertEqual(status, 0)
        self.assertIn('logged=19/19 archives=19/19 handoffs=19/19', text)
        self.assertEqual(text.count(f"job={owner['id']} "), 2)
        self.bundle()
        for path in self.root.glob('*.log'):
            path.unlink()
        self.assertEqual(self.run_check()[0], 0)

    def test_paired_handoffs_require_both_named_phases_and_job_success(self):
        owner, _, _ = self.paired()
        for step in owner['steps']:
            step['conclusion'] = 'skipped'
            status, text = self.run_check()
            self.assertEqual(status, 1)
            self.assertIn('logged=19/19 archives=19/19 handoffs=17/19', text)
            step['conclusion'] = 'success'
        owner['conclusion'] = 'failure'
        self.assertIn('handoffs=17/19', self.run_check()[1])

    def test_missing_peer_zip_is_not_replaced_by_the_storage_zip(self):
        self.paired()
        (self.root / 'random-ubuntu-24.04-arm-50.zip').unlink()
        self.assertIn('archives=18/19 handoffs=18/19', self.run_check()[1])

    def test_paired_publication_order_and_job_owner_are_not_interchangeable(self):
        owner, path, peer = self.paired()
        lines = path.read_text().splitlines(keepends=True)
        path.write_text(''.join(lines[:-9] + lines[-5:-1] + lines[-9:-5] + lines[-1:]))
        self.assertIn('logged=17/19 archives=19/19 handoffs=17/19', self.run_check()[1])
        self.jobs.append(peer)
        with self.assertRaisesRegex(ValueError, 'mixed paired'):
            self.run_check()
        self.jobs.remove(peer)
        owner['name'] = owner['name'].replace(', 50)', ', 0)')
        with self.assertRaisesRegex(ValueError, 'unexpected functional job'):
            self.run_check()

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

    def bundle(self, *, duplicate=False):
        with ZipFile(self.root / 'logs.zip', 'w') as archive:
            for j in self.jobs:
                path = self.root / f"{j['id']}.log"
                archive.write(path, f"{100 + j['id']}_irrelevant.txt")
                archive.writestr(f"{j['id']}_steps/1_Step.txt", 'not a full log')
            if duplicate:
                archive.write(self.root / '1.log', '201_other.txt')
            # Unrelated summaries may have many download markers.
            source = '\n2026-01-01T10:00:02.1234567Z '.join([LINE] * 40)
            archive.writestr('200_summary.txt', log('join', 1, 5, source=source))

    def test_full_logs_recover_chains_but_not_missing_job_assignments(self):
        self.bundle()
        for path in self.root.glob('*.log'):
            path.unlink()
        status, text = self.run_check()
        self.assertEqual(status, 0)
        self.assertIn('logged=3/3 archives=3/3 handoffs=3/3', text)
        self.jobs.pop()
        status, text = self.run_check()
        self.assertEqual(status, 1)
        self.assertIn('transfer-profile-go job=None', text)
        self.assertIn('logged=3/3 archives=3/3 handoffs=2/3', text)
        self.jobs[0].update(status='queued', conclusion=None, runner_id=None)
        self.assertIn('logged=3/3 archives=3/3 handoffs=0/3', self.run_check()[1])

    def test_empty_download_needs_an_independent_full_log(self):
        self.bundle()
        for path in self.root.glob('*.log'):
            path.write_bytes(b'')
        status, text = self.run_check()
        self.assertEqual(status, 0)
        self.assertEqual(text.count('full log available=True'), 4)
        path = self.root / '2.log'
        path.write_bytes(b'partial')
        with self.assertRaisesRegex(ValueError, 'missing job name'):
            self.run_check()
        path.write_bytes(b'')
        (self.root / 'logs.zip').unlink()
        status, text = self.run_check()
        self.assertEqual(status, 1)
        self.assertIn('handoffs=0/3', text)

    def test_different_or_duplicate_log_sources_are_not_cherry_picked(self):
        self.bundle(duplicate=True)
        with self.assertRaisesRegex(ValueError, 'duplicate full log'):
            self.run_check()
        self.bundle()
        self.assertEqual(self.run_check()[0], 0)
        path = self.root / '2.log'
        path.write_text(path.read_text().replace(DIGEST, '0' * 64))
        with self.assertRaisesRegex(ValueError, 'conflicting log evidence'):
            self.run_check()

    def test_selected_log_marker_overflow_is_rejected(self):
        path = self.root / '2.log'
        path.write_text(path.read_text() + f'2026-01-01T10:00:02.1234567Z {LINE}\n' * 20)
        with self.assertRaisesRegex(ValueError, 'excess handoff'):
            self.run_check()

    def test_receipt_presence_and_restore_are_independent(self):
        for panel in ('hour', 'upkeep'):
            self.build(panel, change=lambda receipt, _: receipt.clear())
            status, text = self.run_check()
            self.assertEqual(status, 1)
            self.assertIn('receipts=0/10', text)
            self.assertIn('handoffs=0/10' if panel == 'hour' else 'handoffs=9/19', text)
        self.build('hour')
        for path in self.root.glob('*.log'):
            path.unlink()
        status, text = self.run_check()
        self.assertEqual(status, 1)
        self.assertIn('receipts=10/10', text)
        self.assertIn('logged=0/10 archives=10/10 handoffs=0/10', text)
        self.assertIn('returned=' + CANDIDATE, text)

    def test_matched_zip_digest_does_not_excuse_wrong_receipt_or_sample(self):
        for field, value, error in [('artifact', 'other', 'wrong replica'), ('run', '43', 'wrong replica'),
                                    ('commit', '0' * 40, 'wrong replica'), ('samples_sha256', '0' * 64, 'sample bytes'),
                                    ('client', 'target/other/release/fori', 'wrong ARM'),
                                    ('candidate_sha256', '0' * 64, 'sample candidate')]:
            with self.subTest(field=field):
                self.build('hour', change=lambda receipt, _: receipt.update({field: value}))
                with self.assertRaisesRegex(ValueError, error):
                    self.run_check()

    def test_returned_client_must_match_independent_build_even_if_rows_agree(self):
        self.build('hour')
        other = LINE.replace(CANDIDATE, 'd' * 64)
        path = self.root / '1.log'
        path.write_text(path.read_text().replace(LINE, other))
        with self.assertRaisesRegex(ValueError, 'inconsistent returned client'):
            self.run_check()

    def test_missing_producer_does_not_allow_mixed_clients(self):
        self.build('hour')
        for path in self.root.glob('*.log'):
            path.unlink()
        name = self.items.pop()['name']
        self.artifact(name, timing=True, candidate='c' * 64)
        with self.assertRaisesRegex(ValueError, 'inconsistent returned client'):
            self.run_check()

    def test_oversize_and_repeated_zip_members_are_rejected(self):
        self.build('hour', change=lambda receipt, _: receipt.update(extra='x' * 4096))
        with self.assertRaisesRegex(ValueError, 'invalid client.json'):
            self.run_check()
        for member in ('samples.json', 'client.json'):
            with warnings.catch_warnings():
                warnings.filterwarnings('ignore', 'Duplicate name:')
                self.build('hour', change=lambda _, archive: archive.writestr(member, '{}'))
            with self.assertRaisesRegex(ValueError, 'duplicate'):
                self.run_check()

    def test_reject_wrong_local_bytes(self):
        (self.root / 'transfer-profile-small.zip').write_bytes(b'wrong')
        with self.assertRaisesRegex(ValueError, 'wrong ZIP digest'):
            self.run_check()
