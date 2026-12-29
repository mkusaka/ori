import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from mixed_jobs import KINDS, native_shards, plan


def workflow_outputs(event, part, ref, x64, *, kinds='', systems=''):
    with tempfile.TemporaryDirectory() as tmp:
        output = Path(tmp) / 'outputs'
        env = dict(os.environ, GITHUB_OUTPUT=str(output), GITHUB_EVENT_NAME=event, GITHUB_REF_NAME=ref,
                   FORI_LINUX_X64='configured' if x64 else '', PART=part, KINDS=kinds, SYSTEMS=systems, SEEDS='170')
        subprocess.run([sys.executable, '-B', Path(__file__).with_name('mixed_jobs.py')],
                       env=env, check=True, stdout=subprocess.DEVNULL)
        matrices = {}
        for line in output.read_text().splitlines():
            name, matrix = line.split('=', 1)
            matrices[name] = json.loads(matrix)
        return matrices


class MixedJobs(unittest.TestCase):
    def test_arm_coverage_selector_is_independent_of_x64(self):
        workflows = Path(__file__).resolve().parents[4] / '.github/workflows'
        for name in ('fori.yml', 'fori-mixed.yml'):
            with self.subTest(workflow=name):
                selector = (workflows / name).read_text().split('runs-on: &platform', 1)[1].split('steps:', 1)[0]
                self.assertIn("matrix.os == 'ubuntu-24.04-arm' && vars.FORI_LINUX_ARM", ' '.join(selector.split()))

    def test_fast_main_does_not_wait_for_full_jobs(self):
        workflow = (Path(__file__).resolve().parents[4] / '.github/workflows/fori.yml').read_text()
        self.assertIn("github.ref == 'refs/heads/main' && 'fast'", workflow)
        self.assertIn("cancel-in-progress: ${{ github.ref != 'refs/heads/main' }}", workflow)
        self.assertIn("if: &full github.event_name != 'workflow_dispatch' && "
                      "(github.event_name != 'push' || github.ref != 'refs/heads/main')", workflow)
        for job in ('compat', 'compat-macos', 'overlap', 'faults'):
            self.assertIn('if: *full', workflow.split(f'\n  {job}:', 1)[1].split('runs-on:', 1)[0])
        self.assertIn("if: &counts github.event_name != 'push' || github.ref != 'refs/heads/main'", workflow)

    def test_proof_headers_use_configured_mac_with_hosted_fallback(self):
        workflow = (Path(__file__).resolve().parents[4] / '.github/workflows/proofs.yml').read_text()
        headers = workflow.split('\n  headers:', 1)[1].split('\n  plan:', 1)[0]
        self.assertIn("runs-on: ${{ matrix.os == 'macos-26' && vars.FORI_MACOS || matrix.os }}", headers)

    def test_writer_outputs_share_only_matching_platforms(self):
        systems = {'x64': 'ubuntu-24.04', 'arm': 'ubuntu-24.04-arm', 'macos': 'macos-26'}
        for x64 in (False, True):
            with self.subTest(x64=x64):
                outputs = workflow_outputs('push', '', 'fori-ci/mixed-21', x64)
                for platform, system in systems.items():
                    kinds = ('sha256-reftable',) if x64 and platform == 'arm' else KINDS
                    expected = [dict(os=system, kind=kind) for kind in kinds]
                    for part in ('races', 'kills'):
                        key = f'{part}_{platform}'
                        if platform == 'x64' and not x64:
                            self.assertNotIn(key, outputs)
                        else:
                            self.assertEqual(outputs.pop(key)['include'], expected)
                self.assertFalse(outputs)

    def test_manual_writer_filters_do_not_add_another_platform_or_suite(self):
        for part in ('races', 'kills', 'all'):
            with self.subTest(part=part):
                outputs = workflow_outputs('workflow_dispatch', part, 'main', True,
                                           kinds='sha1-files', systems='ubuntu-24.04-arm')
                if part == 'all':
                    series = outputs.pop('series')['include']
                    self.assertEqual([row['seed'] for row in series], [0, 60, 120])
                parts = ('races', 'kills') if part == 'all' else (part,)
                row = dict(os='ubuntu-24.04-arm', kind='sha1-files')
                self.assertEqual(outputs, {f'{name}_arm': {'include': [row]} for name in parts})

    def test_sequence_verifies_download_before_running_trials(self):
        workflow = (Path(__file__).resolve().parents[4] / '.github/workflows/fori-mixed.yml').read_text()
        trial = workflow.split('-xf clients.tar', 1)[1].split('sequence_interrupt.py', 1)[0]
        self.assertEqual(trial.strip().splitlines()[0], 'bash crates/fori/ci/upstream.sh --verify')

    def test_faults_and_counts_use_the_same_static_build(self):
        workflow = (Path(__file__).resolve().parents[4] / '.github/workflows/fori.yml').read_text()
        jobs = workflow.split('\n  static-tools:', 1)[1]
        producer, consumers = jobs.split('\n  faults:', 1)
        self.assertIn('name: static-tools', producer)
        faults, rest = consumers.split('\n  count-plan:', 1)
        counts = rest.split('\n  counts:', 1)[1]
        self.assertIn('needs: static-tools', faults)
        self.assertIn('needs: [count-plan, static-tools]', counts)
        self.assertIn('bash crates/fori/ci/static.sh "$FORI"', faults)
        self.assertIn('- *restore-tools', counts)
        self.assertNotIn('uses: ./crates/fori/ci', faults + counts)

    def test_effects_build_serves_only_the_eight_writer_shards(self):
        from writers import WRITERS

        workflow = (Path(__file__).resolve().parents[4] / '.github/workflows/fori-mixed.yml').read_text()
        producer = workflow.split('\n  writer-x64-tools:', 1)[0]
        consumers = workflow.split('\n  effects:', 1)[1].split('\n  io-linux-tools:', 1)[0]
        self.assertIn('name: effects-tools', producer)
        self.assertIn('name: effects-tools', consumers)
        self.assertNotIn('uses: ./crates/fori/ci', consumers)

        pushed = plan('push', '', '', '', 170, 'fori-ci/mixed-effects-1', x64=True)
        self.assertEqual(pushed, plan('workflow_dispatch', 'effects', '', '', 170))
        self.assertEqual(set(pushed), {'effects'})
        rows = pushed['effects']['include']
        self.assertEqual([row['shard'] for row in rows], list(range(8)))
        self.assertCountEqual([name for row in rows for name in row['writers'].split()], WRITERS)
        self.assertNotIn('effects', plan('push', '', '', '', 170, 'fori-ci/mixed-1'))

    def test_io_native_builds_keep_the_volume_on_x64(self):
        for x64 in (False, True):
            with self.subTest(x64=x64):
                ref = 'fori-ci/mixed-io-7'
                pushed = plan('push', '', '', '', 170, ref, x64=x64)
                groups = workflow_outputs('push', '', ref, x64)
                expected = {'io_linux', 'io_macos'} if x64 else {'io_linux', 'io_macos', 'io_volume'}
                self.assertEqual(set(groups), expected)
                all_rows = [row for matrix in groups.values() for row in matrix['include']]
                self.assertCountEqual(all_rows, pushed['io']['include'])
                self.assertEqual({row['os'] for row in groups['io_linux']['include']},
                                 {'ubuntu-24.04' if x64 else 'ubuntu-24.04-arm'})
                self.assertEqual({row['os'] for row in groups['io_macos']['include']}, {'macos-26'})
                volume = [row for row in all_rows if row['shard'] == 'volume']
                self.assertEqual(volume, [dict(os='ubuntu-24.04', shard='volume', writers='')])
                if not x64:
                    self.assertEqual(groups['io_volume']['include'], volume)

    def test_io_writer_and_durability_coverage_after_rebalancing(self):
        from writers import IO_WRITERS

        pushed = plan('push', '', '', '', 170, 'fori-ci/mixed-io-7', x64=True)
        for group, count in [('io_linux', 6), ('io_macos', 24)]:
            rows = [row for row in native_shards(pushed)[group]['include'] if row['shard'] != 'volume']
            self.assertEqual([row['shard'] for row in rows], list(range(count)))
            # Shards 0 through 5 also run one durability policy partition each.
            self.assertEqual([row['shard'] for row in rows if row['shard'] < 6], list(range(6)))
            trials = []
            for row in rows:
                self.assertTrue(row['writers'])
                for line in row['writers'].splitlines():
                    kind, *writers = line.split()
                    self.assertTrue(writers)
                    trials.extend((kind, name) for name in writers)
            self.assertCountEqual(trials, [(kind, name) for kind in KINDS for name in IO_WRITERS])

    def test_series_outputs_partition_pushes_but_not_manual_runs(self):
        ref = 'fori-ci/mixed-series-4'
        for event, x64 in [('push', True), ('push', False), ('workflow_dispatch', True)]:
            with self.subTest(event=event, x64=x64):
                expected = plan(event, 'series', '', '', 170, ref, x64=x64)['series']['include']
                rows = []
                for name, matrix in workflow_outputs(event, 'series', ref, x64).items():
                    for row in matrix['include']:
                        group = 'series_arm' if row['os'] == 'ubuntu-24.04-arm' else 'series_x64'
                        self.assertEqual(name, group if event == 'push' else 'series')
                        rows.append(row)
                self.assertCountEqual(rows, expected)

    def test_x64_push_retains_linux_work_and_unique_artifacts(self):
        for suffix in ('', 'series-', 'io-', 'effects-', 'sequence-'):
            args = ('push', '', '', '', 170, f'fori-ci/mixed-{suffix}1')
            original = plan(*args)
            moved = plan(*args, x64=True)
            self.assertEqual(original.keys(), moved.keys())
            for name, matrix in original.items():
                rows = moved[name]['include']
                expected = [dict(row, os='ubuntu-24.04') if row.get('os') == 'ubuntu-24.04-arm'
                            else row for row in matrix['include']]
                arm = [row for row in rows if row.get('os') == 'ubuntu-24.04-arm']
                if name in ('races', 'kills', 'series'):
                    self.assertEqual(arm, [row for row in matrix['include']
                                           if row['os'] == 'ubuntu-24.04-arm' and row['kind'] == 'sha256-reftable'])
                self.assertCountEqual(rows, expected + arm)
                keys = ('os', 'kind', 'seed', 'shard', 'case', 'producer')
                self.assertEqual(len(rows), len({tuple(row.get(k) for k in keys) for row in rows}))
