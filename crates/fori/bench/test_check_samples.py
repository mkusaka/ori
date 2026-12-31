"""Offline planning checks. No fixtures, compilers or benchmark processes."""
from contextlib import redirect_stderr, redirect_stdout
from io import StringIO
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
from textwrap import dedent
import unittest

from check_samples import check, summarize
from client_receipt import record, verify


HERE = Path(__file__).resolve().parent
LINUX = 'ubuntu-24.04-arm'
MAC = 'macos-26'


def plan(ref, operations=''):
    # A branch may carry select.txt for its actual run, not these fixed controls.
    output = subprocess.check_output([sys.executable, HERE / 'shards.py', 'bench', '--runners'],
                                     text=True, env=dict(os.environ, OPS=operations or ' ', GITHUB_REF_NAME=ref))
    return {key: json.loads(value) for key, value in (line.split('=', 1) for line in output.splitlines())}


class BenchInventory(unittest.TestCase):
    def test_partitions_preserve_replica_ids_pair_counts_and_shards(self):
        for branch, ops in [('bench-hour-1', ''), ('bench-hour-perf13-1', ''), ('bench-apfs-1', 'log'),
                            ('ops-compact-status-1', 'status-clean'), ('bench-compact-1', 'log'),
                            ('bench-formats-1', ''), ('bench-design-local-sha1-files-1', '')]:
            with self.subTest(branch=branch):
                rows = plan('fori-ci/' + branch, ops)
                linux, mac = rows.get('linux', []), rows['macos']
                self.assertEqual(linux + mac, rows['runners'])
                self.assertTrue(all(r['os'] == LINUX for r in linux))
                self.assertTrue(all(r['os'] == MAC for r in mac))
                self.assertEqual('linux' not in rows, branch.startswith('bench-apfs-'))
                self.assertTrue(rows['shards'])
                if branch == 'bench-hour-perf13-1':
                    self.assertEqual(4 + len(rows['runners']) * len(rows['shards']), 20)
                if branch == 'ops-compact-status-1':
                    self.assertEqual([r['pairs'] for r in linux + mac], [34, 34, 32, 50, 50])

    def setUp(self):
        tmp = TemporaryDirectory(prefix='sample check ')
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.results = {LINUX: 'success', MAC: 'success'}
        self.clients = {}
        self.producers = {}
        for system, host in [(LINUX, 'aarch64-unknown-linux-gnu'), (MAC, 'aarch64-apple-darwin')]:
            client = self.root / 'target' / host / 'release/fori'
            client.parent.mkdir(parents=True)
            client.write_text(system)
            self.clients[system] = client
            digest = hashlib.sha256(system.encode()).hexdigest()
            manifest = f'{digest}  target/{host}/release/fori\n'
            self.producers[system] = hashlib.sha256(manifest.encode()).hexdigest()
        self.replicas = [dict(os=os_name, job=1) for os_name in self.results]
        self.shards = [dict(id='hour-go'), dict(id='hour-linux')]
        for os_name in self.results:
            for shard in self.shards:
                directory = self.root / f"raw-{os_name}-1-{shard['id']}"
                directory.mkdir()
                (directory / 'samples.json').write_text('[{}]')

    def verify(self):
        with redirect_stdout(StringIO()) as output:
            check(self.root, self.replicas, self.shards, self.results)
        return output.getvalue()

    def test_apfs_only_requires_an_intentionally_skipped_linux_matrix(self):
        self.assertIn('4 planned', self.verify())
        self.replicas.pop(0)
        for path in self.root.glob('raw-ubuntu*'):
            path.rename(self.root / ('old-' + path.name))
        with self.assertRaisesRegex(ValueError, 'expected skipped'):
            self.verify()
        self.results[LINUX] = 'skipped'
        self.assertIn('2 planned', self.verify())

    def test_equal_file_count_does_not_hide_a_replaced_replica(self):
        (self.root / 'raw-macos-26-1-hour-go').rename(self.root / 'raw-macos-26-2-hour-go')
        with self.assertRaisesRegex(ValueError, 'missing: raw-macos-26-1-hour-go\nunplanned: raw-macos-26-2-hour-go'):
            self.verify()

    def test_failed_or_skipped_matrix_is_not_evidence_even_if_files_exist(self):
        for result in ('failure', 'skipped', 'cancelled'):
            self.results[MAC] = result
            with self.assertRaisesRegex(ValueError, f'expected success, got {result}'):
                self.verify()

    def summary(self, ref='fori-ci/bench-hour-1', download='success'):
        with redirect_stdout(StringIO()) as output, redirect_stderr(StringIO()) as errors:
            code = summarize(self.root, self.replicas, self.shards, self.results, 'a' * 40, ref, download,
                             '123', self.producers)
        return code, output.getvalue(), errors.getvalue()

    def samples(self):
        # A recorded refusal exercises the real join without a benchmark or resampling.
        for path in self.root.glob('raw-*/samples.json'):
            path.write_text(json.dumps([dict(name=path.parent.name, group='test', reference='plain',
                                             cold=False, state='failed', error='fixture')]))
            system = LINUX if path.parent.name.startswith('raw-ubuntu-') else MAC
            self.receipt(path.parent, system)

    def receipt(self, directory, system):
        record(directory, self.clients[system], self.root, directory.name, '123', 'a' * 40, self.producers[system])

    def test_hour_supplement_schedule_is_separate_from_the_fixed_ten(self):
        rows = plan('fori-ci/bench-groups-hour-1', 'hour')
        self.assertEqual(rows['runners'], [dict(os=system, job=i, pairs=20)
                                           for system in (LINUX, MAC) for i in range(1, 6)])
        self.assertEqual(rows['shards'], [
            dict(id='hour-worktrees', size='small', hour=True, algo='sha1', refs='files',
                 ops='worktree-add worktree-list worktree-remove status-20 add-20 commit-20'),
            dict(id='hour-upkeep', size='small', hour=True, algo='sha1', refs='files', ops='upkeep'),
        ])
        original = plan('fori-ci/bench-hour-1')
        self.assertEqual(original, plan('main', 'hour'))
        self.assertEqual(original, plan('fori-ci/bench-hour-pilot-hosted-1'))
        self.assertEqual(sum(len(s['ops'].split()) for s in original['shards']), 10)
        self.assertEqual({s['id'] for s in original['shards']}, {'hour-linux', 'hour-go'})

    def test_hour_supplement_is_not_an_extra_design_replica(self):
        from unittest.mock import patch
        import join

        runs = [dict(head_sha='x', head_branch='fori-ci/bench-groups-hour-1', path='fori-bench.yml'),
                dict(id=42, head_sha='x', head_branch='fori-ci/bench-design-local-sha1-files-1',
                     path='fori-bench.yml')]
        replies = [json.dumps([dict(workflow_runs=runs)]), json.dumps([dict(artifacts=[])])]
        with patch.object(join.sp, 'check_output', side_effect=replies) as api:
            self.assertEqual(list(join.artifacts('x')), [])
            self.assertEqual(api.call_count, 2)
            self.assertIn('runs/42/artifacts?', api.call_args.args[0][-1])

    def test_hour_supplement_rejects_a_short_plan(self):
        ref = 'fori-ci/bench-groups-hour-1'
        rows = plan(ref)
        for n, k in [(9, 2), (10, 1)]:
            self.replicas = rows['runners'][:n]
            self.shards = rows['shards'][:k]
            with self.assertRaisesRegex(ValueError, 'five replicas'):
                self.summary(ref)

    def test_hour_supplement_joins_only_completed_shards(self):
        from unittest.mock import patch

        ref = 'fori-ci/bench-groups-hour-1'
        plan_rows = plan(ref)
        self.replicas = plan_rows['runners']
        self.shards = plan_rows['shards']
        for path in self.root.glob('raw-*'):
            path.rename(self.root / ('old-' + path.name))
        arm = dict(wall_ns=1000, cpu_s=0.000001, rss_bytes=1024)
        for replica in self.replicas:
            system = replica['os']
            for shard in self.shards:
                directory = self.root / f"raw-{system}-{replica['job']}-{shard['id']}"
                directory.mkdir()
                upkeep = shard['ops'] == 'upkeep'
                labels = ['gc', 'repack', 'commit-graph'] if upkeep else shard['ops'].split()
                rows = []
                for label in labels:
                    row = dict(name='small/' + label, group='Upkeep' if upkeep else 'Worktrees',
                               starts=5 if label == 'worktree-list' else 1, reference='plain', cold=False,
                               host=dict(cpu='common'), state='ok', pairs=[dict(a=arm, b=arm)] * 20)
                    if upkeep:
                        row.update(size_ok=True, memory_ok=True, rss_limit=2147483648)
                    else:
                        row['name'] += '/plain'
                    rows.append(row)
                (directory / 'samples.json').write_text(json.dumps(rows))
                self.receipt(directory, system)
        with patch.dict(os.environ, GITHUB_REF_NAME=ref):
            code, output, errors = self.summary(ref)
            self.assertEqual((code, errors), (0, ''))
            self.assertIn('not a DESIGN verdict', output)
            for group in ('Worktrees', 'Upkeep'):
                self.assertEqual(output.count(f'**{group} / plain**'), 2)
            for op in ('small/worktree-list/plain', 'small/commit-20/plain', 'small/gc', 'small/commit-graph'):
                self.assertEqual(output.count(op + ' (5 jobs)'), 2)

            # Return authentic receipts for bad data, not simply invalid digests.
            for system, shard, change in [(MAC, 'upkeep', dict(memory_ok=False)),
                                          (LINUX, 'worktrees', dict(starts=5))]:
                directory = self.root / f'raw-{system}-1-hour-{shard}'
                path = directory / 'samples.json'
                rows = json.loads(path.read_bytes())
                rows[0].update(change)
                path.write_text(json.dumps(rows))
                (directory / 'client.json').unlink()
                self.receipt(directory, system)
            code, output, errors = self.summary(ref)
            self.assertEqual(code, 1)
            self.assertIn('Incomplete benchmark run', output)
            self.assertIn('failed or incomplete upkeep checks', errors)
            self.assertIn('incomplete warm measurement', errors)
            self.assertIn('small/gc (4 jobs)', output)
            self.assertIn('small/status-20/plain (4 jobs)', output)

    def test_receipt_cli_matches_native_manifest_through_release_link(self):
        crate = self.root / 'crates/fori'
        crate.mkdir(parents=True)
        (self.root / 'target').rename(crate / 'target')
        link = crate / 'target/release/fori'
        link.parent.mkdir()
        link.symlink_to('../aarch64-apple-darwin/release/fori')
        manifest = subprocess.check_output(['shasum', '-a', '256', 'target/aarch64-apple-darwin/release/fori'],
                                          cwd=crate)
        producer = hashlib.sha256(manifest).hexdigest()
        digest = hashlib.sha256(MAC.encode()).hexdigest()
        samples = self.root / 'samples.json'
        samples.write_text(json.dumps([dict(host=dict(candidate_sha256=digest))]))
        env = dict(self.environment(), FORI=str(link), SAMPLE_NAME=self.root.name, PRODUCER=producer)
        subprocess.run([sys.executable, '-B', HERE / 'client_receipt.py'], env=env, cwd=self.root, check=True)
        verify(samples, '123', 'a' * 40, producer)
        receipt = json.loads((self.root / 'client.json').read_text())
        self.assertEqual(receipt['client'], 'target/aarch64-apple-darwin/release/fori')
        self.assertNotIn(str(self.root), str(receipt))

    def test_post_measurement_hash_must_match_both_producer_and_sample(self):
        directory = self.root / 'raw-macos-26-1-hour-go'
        samples = directory / 'samples.json'
        digest = hashlib.sha256(MAC.encode()).hexdigest()
        samples.write_text(json.dumps([dict(host=dict(candidate_sha256=digest)),
                                       dict(host=dict(candidate_sha256='0' * 64))]))
        with self.assertRaisesRegex(ValueError, 'sample candidate'):
            self.receipt(directory, MAC)
        samples.write_text(json.dumps([dict(host=dict(candidate_sha256=digest))]))
        client = self.clients[MAC]
        client.write_text('changed')
        with self.assertRaisesRegex(ValueError, 'native producer'):
            self.receipt(directory, MAC)
        self.assertFalse((directory / 'client.json').exists())
        client.write_text(MAC)
        self.receipt(directory, MAC)
        with self.assertRaises(FileExistsError):
            self.receipt(directory, MAC)

    def test_duplicate_json_fields_cannot_hide_another_candidate_or_run(self):
        directory = self.root / 'raw-macos-26-1-hour-go'
        samples = directory / 'samples.json'
        samples.write_text('[{"host":{"candidate_sha256":"wrong"},"host":{}}]')
        with self.assertRaisesRegex(ValueError, 'duplicate JSON field'):
            self.receipt(directory, MAC)
        samples.write_text('[{}]')
        self.receipt(directory, MAC)
        path = directory / 'client.json'
        path.write_text('{"run":"other",' + path.read_text()[1:])
        with self.assertRaisesRegex(ValueError, 'duplicate JSON field'):
            verify(samples, '123', 'a' * 40, self.producers[MAC])

    def test_receipts_are_specific_to_replica_run_head_and_producer(self):
        self.samples()
        directory = self.root / 'raw-macos-26-1-hour-go'
        path = directory / 'samples.json'
        for run, head, system in [('456', 'a' * 40, MAC), ('123', 'b' * 40, MAC), ('123', 'a' * 40, LINUX)]:
            with self.subTest(run=run, head=head, system=system), self.assertRaises(ValueError):
                verify(path, run, head, self.producers[system])
        (directory / 'client.json').write_bytes(b' ' * 4097)
        with self.assertRaisesRegex(ValueError, 'oversized'):
            verify(path, '123', 'a' * 40, self.producers[MAC])
        other = self.root / 'raw-macos-26-1-hour-linux/client.json'
        (directory / 'client.json').write_bytes(other.read_bytes())
        code, report, errors = self.summary()
        self.assertEqual(code, 1)
        self.assertIn('wrong replica', errors)
        self.assertNotIn(directory.name, report)
        self.assertIn('raw-macos-26-1-hour-linux', report)

    def test_missing_receipt_and_replaced_samples_cannot_reach_the_join(self):
        self.samples()
        (self.root / 'raw-ubuntu-24.04-arm-1-hour-go/client.json').unlink()
        (self.root / 'raw-ubuntu-24.04-arm-1-hour-linux/samples.json').write_text('[{}]')
        code, report, errors = self.summary()
        self.assertEqual(code, 1)
        self.assertEqual(errors.count('invalid client receipt'), 2)
        self.assertIn('sample bytes differ', errors)
        self.assertIn('No planned samples returned', report)
        self.assertIn('raw-macos-26-1-hour-go', report)

    def replace_for_join_error(self, path, content):
        # Keep the transport checks valid while exercising malformed input at the join itself.
        path.write_text(content)
        receipt = path.with_name('client.json')
        data = json.loads(receipt.read_text())
        data['samples_sha256'] = hashlib.sha256(path.read_bytes()).hexdigest()
        receipt.write_text(json.dumps(data))

    def test_unplanned_samples_never_contribute_to_statistics(self):
        self.samples()
        original = self.root / 'raw-macos-26-1-hour-go'
        original.rename(self.root / 'raw-macos-26-2-hour-go')
        code, report, errors = self.summary()
        self.assertEqual(code, 1)
        self.assertIn('unplanned: raw-macos-26-2-hour-go', errors)
        self.assertLess(report.index('Incomplete benchmark'), report.index('## ubuntu'))
        self.assertNotIn(original.name, report)
        self.assertIn('1 job(s)', report)
        self.assertIn('2 job(s)', report)

    def test_failed_matrix_keeps_available_diagnostics(self):
        self.samples()
        self.results[MAC] = 'failure'
        code, report, errors = self.summary()
        self.assertEqual(code, 1)
        self.assertIn('expected success, got failure', errors)
        self.assertIn('Incomplete benchmark', report)
        self.assertEqual(report.count('2 job(s)'), 2)

    def test_second_join_cannot_erase_first_or_leave_a_partial_table(self):
        self.samples()
        # Missing group fails after the join has printed the table header.
        self.replace_for_join_error(self.root / 'raw-macos-26-1-hour-go/samples.json', '[{"name":"bad"}]')
        result = subprocess.run([sys.executable, HERE / 'check_samples.py', '--summary'],
                                cwd=self.root, env=self.environment(), capture_output=True, text=True)
        self.assertEqual(result.returncode, 1)
        self.assertIn('macos-26: join exited', result.stderr)
        self.assertIn('raw-ubuntu-24.04-arm-1-hour-linux', result.stdout)
        self.assertEqual(result.stdout.count('2 job(s)'), 1)
        self.assertIn('Join failed', result.stdout)

    def test_failed_download_never_joins_partially_written_files(self):
        code, report, errors = self.summary(download='failure')
        self.assertEqual(code, 1)
        self.assertIn('artifact download: failure', errors)
        self.assertIn('No statistics calculated', report)
        self.assertNotIn('job(s)', report)

    def test_successful_inventory_keeps_sampling_caveats(self):
        self.samples()
        for branch, caveat in [('bench-hour-perf13-1', 'two jobs per OS'),
                               ('ops-compact-status-1', '3 Linux jobs, 2 macOS jobs')]:
            code, report, errors = self.summary('fori-ci/' + branch)
            self.assertEqual((code, errors), (0, ''))
            self.assertIn(caveat, report)
            self.assertNotIn('Incomplete benchmark', report)
            self.assertEqual(report.count('2 job(s)'), 2)

    def environment(self):
        return dict(os.environ, REPLICAS=json.dumps(self.replicas), SHARDS=json.dumps(self.shards),
                    GITHUB_STEP_SUMMARY='step.md', GITHUB_OUTPUT='outputs', GITHUB_SHA='a' * 40, GITHUB_RUN_ID='123',
                    LINUX_PRODUCER=self.producers[LINUX], MACOS_PRODUCER=self.producers[MAC],
                    GITHUB_REF_NAME='fori-ci/bench-hour-1', LINUX='success', MACOS='success', DOWNLOAD='success')

    def test_workflow_publishes_the_other_platform_without_hiding_join_failure(self):
        self.samples()
        workflow = (HERE.parents[2] / '.github/workflows/fori-bench.yml').read_text()
        block = workflow.split('id: report\n', 1)[1]
        self.assertIn("!cancelled() && steps.report.outputs.ready == 'true'", block)
        script = dedent(block.split('run: |\n', 1)[1].split('      - if:', 1)[0])
        (self.root / 'crates').symlink_to(HERE.parents[1], target_is_directory=True)
        self.replace_for_join_error(self.root / 'raw-ubuntu-24.04-arm-1-hour-go/samples.json', 'invalid')

        def run():
            return subprocess.run(['bash', '-e', '-c', script], env=self.environment(), cwd=self.root,
                                  text=True, capture_output=True)

        result = run()
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn('JSONDecodeError', result.stderr)
        report = (self.root / 'summary.md').read_text()
        self.assertIn('Incomplete benchmark', report)
        self.assertIn('Join failed', report)
        self.assertIn('raw-macos-26-1-hour-go', report)
        self.assertEqual((self.root / 'step.md').read_text(), report)
        outputs = self.root / 'outputs'
        self.assertEqual(outputs.read_text(), 'ready=true\n')
        outputs.unlink()
        self.assertNotEqual(run().returncode, 0)
        self.assertFalse(outputs.exists())
        self.assertEqual((self.root / 'summary.md').read_text(), report)

    def test_empty_file_or_duplicate_plan_fails(self):
        path = next(self.root.glob('raw-*/samples.json'))
        path.write_bytes(b'')
        with self.assertRaisesRegex(ValueError, 'missing or empty'):
            self.verify()
        self.shards.append(self.shards[0])
        with self.assertRaisesRegex(ValueError, 'duplicate'):
            self.verify()
