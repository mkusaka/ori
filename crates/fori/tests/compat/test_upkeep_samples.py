"""Check upkeep timing inventory without running any measurements."""
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest


FORI = Path(__file__).resolve().parents[2]


class UpkeepSamples(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory(prefix='sample reports ')
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.client = 'target/aarch64-unknown-linux-gnu/release/fori'
        self.producer = hashlib.sha256(f"{'a' * 64}  {self.client}\n".encode()).hexdigest()
        for script in ('upkeep_samples.py', 'check_samples.py', 'client_receipt.py'):
            shutil.copyfile(FORI / 'bench' / script, self.root / script)
        (self.root / 'join.py').write_text('''import os, sys
from pathlib import Path
print('joined:', *(Path(path).parent.name for path in sys.argv[1:]))
if any(Path(path).parent.name == os.getenv('FAIL') for path in sys.argv[1:]):
    raise SystemExit(7)
''')
        for size in ('go', 'linux'):
            for number in range(1, 6):
                self.sample(size, number)

    def sample(self, size, number, **changes):
        directory = self.root / f'sample-{size}-{number}'
        directory.mkdir(exist_ok=True)
        rows = [dict(name=f'{size}/{cmd}', state='ok', size_ok=True, memory_ok=True,
                     rss_limit=2147483648, pairs=[{}] * 20) for cmd in ('gc', 'repack', 'commit-graph')]
        rows[0].update(changes)
        data = json.dumps(rows).encode()
        (directory / 'samples.json').write_bytes(data)
        receipt = dict(artifact=directory.name, run='42', commit='b' * 40, client=self.client,
                       candidate_sha256='a' * 64, samples_sha256=hashlib.sha256(data).hexdigest())
        (directory / 'client.json').write_text(json.dumps(receipt))

    def summarize(self, expected, **changes):
        env = dict(os.environ, GITHUB_RUN_ID='42', GITHUB_SHA='b' * 40, BENCH='success',
                   PRODUCER=self.producer, DOWNLOAD='success', FAIL='')
        result = subprocess.run([sys.executable, '-B', 'upkeep_samples.py'], cwd=self.root,
                                env={**env, **changes}, text=True, capture_output=True)
        self.assertEqual(result.returncode, expected, result.stderr)
        self.assertEqual('Incomplete benchmark' in result.stdout, bool(expected))
        return [line for line in result.stdout.splitlines() if line.startswith('joined:')], result.stderr

    def test_all_ten_inputs_reach_the_existing_join_in_sample_order(self):
        lines, errors = self.summarize(0)
        self.assertEqual(errors, '')
        self.assertEqual(lines, ['joined: ' + ' '.join(f'sample-{size}-{n}' for n in range(1, 6))
                                 for size in ('go', 'linux')])

    def test_wrong_fifth_id_is_not_a_complete_panel(self):
        (self.root / 'sample-go-5').rename(self.root / 'sample-go-6')
        lines, errors = self.summarize(1)
        self.assertIn('missing: sample-go-5', errors)
        self.assertIn('unplanned: sample-go-6', errors)
        self.assertNotIn('sample-go-6', lines[0])
        self.assertIn('sample-linux-5', lines[-1])

    def test_no_first_panel_still_reports_the_second(self):
        for path in self.root.glob('sample-go-*/samples.json'):
            path.unlink()
        lines, errors = self.summarize(1)
        self.assertEqual(errors.count('missing or empty'), 5)
        self.assertEqual(len(lines), 1)
        self.assertIn('sample-linux-1', lines[0])

    def test_bad_join_does_not_suppress_a_peer_or_turn_green(self):
        lines, errors = self.summarize(1, FAIL='sample-go-3')
        self.assertIn('join exited 7', errors)
        self.assertEqual(len(lines), 1)  # Discard the failed join's partial output.
        self.assertIn('sample-linux-5', lines[0])

    def test_empty_or_extra_input_keeps_summary_red(self):
        (self.root / 'sample-go-4/samples.json').write_bytes(b'')
        self.sample('linux', 6)
        lines, errors = self.summarize(1)
        self.assertIn('sample-go-4/samples.json', errors)
        self.assertIn('unplanned: sample-linux-6', errors)
        self.assertNotIn('sample-linux-6', lines[-1])

    def test_checkpoint_rows_are_not_finished_samples(self):
        for change in (dict(size_ok=False), dict(memory_ok=False), dict(state='failed'),
                       dict(rss_limit=0), dict(name='go/repack'), dict(pairs=[{}] * 19)):
            with self.subTest(change=change):
                self.sample('go', 2, **change)
                lines, errors = self.summarize(1)
                self.assertIn('sample-go-2: invalid sample', errors)
                self.assertNotIn('sample-go-2', lines[0])
                self.assertIn('sample-go-3', lines[0])

    def test_evidence_requires_producer_matrix_and_download(self):
        lines, errors = self.summarize(1, BENCH='failure')
        self.assertEqual(len(lines), 2)
        self.assertIn('expected success, got failure', errors)
        lines, errors = self.summarize(1, DOWNLOAD='failure')
        self.assertFalse(lines)
        self.assertIn('artifact download', errors)
        lines, errors = self.summarize(1, PRODUCER='0' * 64)
        self.assertFalse(lines)
        self.assertEqual(errors.count('invalid client receipt'), 10)

    def test_shared_uploads_do_not_gate_each_other_on_job_success(self):
        workflow = (FORI.parents[1] / '.github/workflows/fori-upkeep.yml').read_text()
        producer, rest = workflow.split('\n  bench-tools:', 1)[1].split('\n  bench:', 1)
        self.assertIn('measurement: ${{ steps.measurement.outcome }}', producer)
        self.assertIn('functional: ${{ steps.functional.outcome }}', producer)
        self.assertIn("!cancelled() && steps.native.outcome == 'success' && runner.os == 'Linux' "
                      '&& !vars.FORI_LINUX_X64 && !vars.FORI_LINUX_ARM }}', producer)
        self.assertIn("!cancelled() && steps.bundle.outcome == 'success' }}", producer)
        self.assertIn("!cancelled() && needs.bench-tools.outputs.measurement == 'success' }}", rest)
        self.assertIn("!cancelled() && needs.bench-tools.outputs.functional == 'success' }}", workflow)
        order = ['- id: native', '- id: package', '- id: measurement', '- id: bundle',
                 'run: *pack-release', '- id: functional', 'with: *release-artifact']
        positions = [producer.index(token) for token in order]
        self.assertEqual(positions, sorted(positions))
        self.assertEqual(producer.count('uses: ./crates/fori/ci'), 1)
        self.assertIn('run: &pack-release bash "$SUITE/upkeep_install.sh" --pack-release', workflow)
        self.assertIn('with: &release-artifact\n          name: upkeep-release-${{ runner.arch }}', workflow)

    def test_hosted_consumers_keep_the_same_matrices_and_step_lists(self):
        workflow = (FORI.parents[1] / '.github/workflows/fori-upkeep.yml').read_text()
        for name, minutes in [('random', 45), ('storage', 25)]:
            with self.subTest(name=name):
                jobs = workflow.split(f'\n  {name}:\n', 1)[1]
                native, hosted = jobs.split(f'\n  {name}-hosted:\n', 1)
                hosted = re.split(r'\n  \S', hosted, maxsplit=1)[0]
                self.assertIn('needs: release', native)
                self.assertIn(f'strategy: &{name}-matrix', native)
                self.assertIn(f'steps: &{name}-steps', native)
                self.assertIn('fail-fast: false', native)
                self.assertIn('needs: bench-tools', hosted)
                self.assertIn('runs-on: ubuntu-24.04-arm', hosted)
                self.assertIn(f'timeout-minutes: {minutes}', hosted)
                self.assertIn(f'strategy: *{name}-matrix', hosted)
                self.assertIn(f'steps: *{name}-steps', hosted)
                gate = '&shared-release' if name == 'random' else '*shared-release'
                self.assertIn('if: ' + gate, hosted)

    def test_hosted_build_is_shared_but_sample_machines_are_not(self):
        workflow = (FORI.parents[1] / '.github/workflows/fori-upkeep.yml').read_text()
        producer, rest = workflow.split('\n  bench-tools:', 1)[1].split('\n  bench:', 1)
        samples, summary = rest.split('\n  summary:', 1)
        timing, functional = producer.split('      - id: bundle', 1)
        self.assertNotIn('vars.', timing + samples)
        self.assertIn("runner.os == 'Linux' && !vars.FORI_LINUX_X64 && !vars.FORI_LINUX_ARM", functional)
        self.assertIn("runs-on: &bench-host ${{ startsWith(github.ref_name, 'fori-ci/upkeep-mac-') && "
                      "'macos-26' || 'ubuntu-24.04-arm' }}", producer)
        self.assertIn('compat_clients.sh pack-bench', producer)
        self.assertIn('name: &bench-client upkeep-client-${{ runner.os }}-${{ runner.arch }}', producer)
        self.assertIn('needs: bench-tools\n    runs-on: *bench-host', samples)
        for selector in ('fail-fast: false', 'size: [go, linux]', 'sample: [1, 2, 3, 4, 5]',
                         'SAMPLE_NAME: &sample-name sample-${{ matrix.size }}-${{ matrix.sample }}',
                         'name: *sample-name', '--pairs 20 --rss-limit 2147483648'):
            self.assertIn(selector, samples)
        order = ['mode: controls', 'name: *bench-client', 'compat_clients.sh restore-bench',
                 'fori-packs-v2-', 'hdiutil create', 'upkeep_bench.py', 'client_receipt.py', 'client.json']
        positions = [samples.index(item) for item in order]
        self.assertEqual(positions, sorted(positions))
        self.assertIn('pattern: sample-*', summary)
        self.assertIn('needs: [bench, bench-tools]', summary)
        self.assertIn('BENCH: ${{ needs.bench.result }}', summary)
        self.assertIn('PRODUCER: *producer', summary)
        self.assertIn('python3 -B crates/fori/bench/upkeep_samples.py', summary)
