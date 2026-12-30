"""Offline planning checks. No fixtures, compilers or benchmark processes."""
from contextlib import redirect_stdout
from io import StringIO
import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest

from check_samples import check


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

    def test_empty_file_or_duplicate_plan_fails(self):
        path = next(self.root.glob('raw-*/samples.json'))
        path.write_bytes(b'')
        with self.assertRaisesRegex(ValueError, 'missing or empty'):
            self.verify()
        self.shards.append(self.shards[0])
        with self.assertRaisesRegex(ValueError, 'duplicate'):
            self.verify()
