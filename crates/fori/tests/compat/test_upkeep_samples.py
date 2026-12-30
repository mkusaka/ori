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
from textwrap import dedent
import unittest


FORI = Path(__file__).resolve().parents[2]


class MacCounts(unittest.TestCase):
    workflow = (FORI.parents[1] / '.github/workflows/fori-upkeep.yml').read_text()
    configured = workflow.split('\n  retention:\n', 1)[1].split('\n  bench-tools:', 1)[0]
    scale, hosted = workflow.split('\n  scale:\n', 1)[1].split('\n  retention-hosted:\n', 1)

    def test_hosted_counts_share_the_verified_release_not_a_sample_machine(self):
        companion = "startsWith(github.ref_name, 'fori-ci/upkeep-mac-')"
        for job, gate in [(self.scale, ''), (self.hosted, '!vars.FORI_MACOS && ')]:
            self.assertIn('needs: bench-tools', job)
            self.assertIn('if: ${{ !cancelled() && ' + companion + ' && ' + gate +
                          "needs.bench-tools.outputs.measurement == 'success' }}", job)
            self.assertIn('runs-on: macos-26', job)
            self.assertIn('- *checkout\n      - *bench-oracle\n      - *bench-download\n      - *bench-restore', job)
            self.assertNotIn('uses: ./crates/fori/ci', job)
            self.assertNotIn('upkeep_bench.py', job)
        self.assertNotIn('vars.', self.scale)
        self.assertIn("if: " + companion + " && vars.FORI_MACOS != ''", self.configured)
        self.assertIn("runs-on: ${{ vars.FORI_MACOS || 'macos-26' }}", self.configured)
        self.assertIn('uses: ./crates/fori/ci', self.configured)
        self.assertNotIn('needs:', self.configured)
        for block, token in [('bench-oracle', 'mode: controls'), ('bench-download', 'name: *bench-client'),
                             ('bench-restore', 'FORI_CLIENT_DIGEST: ${{ needs.bench-tools.outputs.digest }}')]:
            step = self.workflow.split('      - &' + block + '\n', 1)[1].split('\n      - ', 1)[0]
            self.assertIn(token, step)
            if block == 'bench-restore':
                self.assertIn('run: bash crates/fori/ci/compat_clients.sh restore-bench', step)

    def test_exact_baseline_and_trials_are_shared_across_retention_routes(self):
        steps = ['before-checkout', 'before-build', 'retention-trial', 'retention-log']
        for marker, job in [('&', self.configured), ('*', self.hosted)]:
            positions = [job.index('- ' + marker + name) for name in steps]
            self.assertEqual(positions, sorted(positions))
        self.assertIn('ref: &before-revision aa4c05da660564963d4db63b3a0d2958b4c5890f', self.configured)
        self.assertIn('BEFORE: *before-revision', self.configured)
        self.assertIn('working-directory: before/crates/fori', self.configured)
        self.assertIn('persist-credentials: false', self.configured)
        self.assertIn('name: retention-counts', self.configured)
        self.assertIn("!cancelled() && steps.retention.outputs.started == 'true'", self.configured)
        self.assertIn('if-no-files-found: error', self.configured)
        self.assertNotIn('continue-on-error', self.configured + self.scale + self.hosted)

    def setUp(self):
        tmp = TemporaryDirectory(prefix='count client ')
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.current = self.root / 'current client'
        self.before = self.root / 'before/crates/fori/target/native/release/fori'
        self.before.parent.mkdir(parents=True)
        self.output = self.root / 'output'
        for path in (self.current, self.before):
            path.write_text(path.name)
            path.chmod(0o755)
        for tool, body in [('rustc', 'echo host: native'), ('git', 'echo "$REVISION"'),
                           ('cargo', 'echo "$*" > build')]:
            path = self.root / tool
            path.write_text('#!/bin/sh\n' + body + '\n')
            path.chmod(0o755)
        self.env = dict(os.environ, PATH=str(self.root) + os.pathsep + os.environ['PATH'],
                        SUITE=str(self.root), FORI_GIT='pinned git', FORI=str(self.current),
                        GITHUB_OUTPUT=str(self.output))

    def step(self, anchor, **env):
        job = self.scale if anchor == 'id: tools' else self.configured
        block = job.split('      - ' + anchor + '\n', 1)[1].split('\n      - ', 1)[0]
        script = dedent(block.split('run: |\n', 1)[1])
        return subprocess.run(['bash', '-eo', 'pipefail', '-c', script], cwd=self.root,
                              env=dict(self.env, **env), capture_output=True, text=True)

    def test_checkout_mismatch_stops_before_the_historical_build(self):
        bad = self.step('&before-build', BEFORE='old', REVISION='other')
        self.assertNotEqual(bad.returncode, 0)
        self.assertFalse((self.root / 'build').exists())
        good = self.step('&before-build', BEFORE='old', REVISION='old')
        self.assertEqual(good.returncode, 0, good.stderr)
        self.assertEqual((self.root / 'build').read_text(), 'build --locked --release -p fori\n')

    def test_retention_keeps_partial_results_but_fails_empty_or_failed_runs(self):
        (self.root / 'upkeep_retention.py').write_text('''import os, sys
assert sys.argv[1:] == ['--upstream', 'pinned git', '--before', 'before/crates/fori/target/native/release/fori',
                        '--fori', os.environ['FORI']]
sys.stdout.write(os.environ['ROW'])
sys.exit(int(os.environ['STATUS']))
''')
        report = self.root / 'retention.jsonl'
        for row, status, expected in [('complete', 0, 0), ('partial', 7, 7), ('', 0, 1)]:
            result = self.step('&retention-trial', ROW=row, STATUS=str(status))
            self.assertEqual(result.returncode, expected, result.stderr)
            for client in (self.current, self.before):
                self.assertIn(hashlib.sha256(client.read_bytes()).hexdigest(), result.stdout)
            self.assertEqual(self.output.read_text(), 'started=true\n')
            self.assertEqual(report.read_text(), row)
            self.output.unlink()
            report.unlink()

    def test_reject_missing_linked_or_identical_baseline_before_publication(self):
        self.before.unlink()
        for form in ('missing', 'symlink', 'hardlink', 'not executable'):
            if form == 'symlink':
                self.before.symlink_to(self.current)
            elif form == 'hardlink':
                os.link(self.current, self.before)
            elif form == 'not executable':
                self.before.write_text('old')
            self.assertNotEqual(self.step('&retention-trial').returncode, 0)
            self.assertFalse(self.output.exists())
            self.before.unlink(missing_ok=True)

    def test_count_outputs_are_fresh_before_any_trial_or_upload(self):
        self.assertEqual(self.step('id: tools').returncode, 0)
        self.assertEqual(self.scale.count("!cancelled() && steps.tools.outcome == 'success'"), 3)
        self.assertIn('name: upkeep-scale', self.scale)
        self.assertIn('if-no-files-found: error', self.scale)
        for name in ('idle.jsonl', 'idle.stderr', 'foreground.jsonl', 'foreground.stderr', 'scale.jsonl',
                     'retention.jsonl'):
            anchor = '&retention-trial' if name == 'retention.jsonl' else 'id: tools'
            path = self.root / name
            path.write_text('old')
            self.assertNotEqual(self.step(anchor).returncode, 0)
            self.assertEqual(path.read_text(), 'old')
            path.unlink()
            path.symlink_to('missing')
            self.assertNotEqual(self.step(anchor).returncode, 0)
            self.assertTrue(path.is_symlink())
            self.assertFalse(self.output.exists())
            path.unlink()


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

    def test_hosted_consumers_keep_the_same_matrix_and_step_list(self):
        workflow = (FORI.parents[1] / '.github/workflows/fori-upkeep.yml').read_text()
        native, rest = workflow.split('\n  storage:\n')[1].split('\n  storage-hosted:\n')
        hosted = rest.split('\n  random-macos:\n')[0]
        self.assertIn('needs: release', native)
        self.assertIn('runs-on: *linux', native)
        self.assertIn('strategy: &storage-matrix', native)
        self.assertIn('steps: &storage-steps', native)
        self.assertIn('max-parallel: 4', native)
        self.assertIn('fail-fast: false', native)
        self.assertIn('needs: bench-tools', hosted)
        self.assertIn("!cancelled() && needs.bench-tools.outputs.functional == 'success'", hosted)
        self.assertIn('runs-on: ubuntu-24.04-arm', hosted)
        self.assertIn('strategy: *storage-matrix', hosted)
        self.assertIn('steps: *storage-steps', hosted)
        self.assertIn('name: *storage-name', hosted)
        for job in (native, hosted):
            self.assertIn('timeout-minutes: 95', job)
        pairs = re.findall(r'- \{kind: ([\w-]+), start: (\d+)\}', native)
        self.assertEqual(pairs, [('sha1-files', '150'), ('sha256-files', '0'),
                                 ('sha1-reftable', '100'), ('sha256-reftable', '50')])
        self.assertEqual(sorted(i for _, s in pairs for i in range(int(s), int(s)+50)), list(range(200)))
        self.assertIn('start: [0]', rest.split('\n  linked:')[0])
        self.assertEqual(workflow.count('upkeep_random.py'), 1)
        self.assertIn("--start '${{ matrix.start }}' --count 50", native)
        self.assertNotIn('continue-on-error', native)
        order = ['id: tools', '&verify-release', 'id: oracle', 'test_upkeep_*.py', 'id: storage',
                 'timeout-minutes: 25', 'upkeep_storage.py', 'run.py', 'assert rows and not refused',
                 'upkeep_schedule.py', 'upkeep_graph_gc.py', 'Publish storage-',
                 "!cancelled() && steps.storage.outputs.dir != ''", 'id: random',
                 "!cancelled() && steps.oracle.outcome == 'success'", 'timeout-minutes: 45',
                 'upkeep_random.py', 'Publish random-', "!cancelled() && steps.random.outputs.dir != ''"]
        positions = [native.index(marker) for marker in order]
        self.assertEqual(positions, sorted(positions))
        self.assertEqual(native.count('if-no-files-found: error'), 2)

    def test_shared_machine_keeps_partial_storage_and_random_logs_separate(self):
        workflow = (FORI.parents[1] / '.github/workflows/fori-upkeep.yml').read_text()
        with TemporaryDirectory(prefix='paired outputs ') as tmp:
            base = Path(tmp)
            for name in ('upkeep_storage', 'upkeep_schedule', 'upkeep_graph_gc', 'upkeep_random'):
                (base / (name + '.py')).write_text(f'import os\nprint("{name}")\n'
                                                   f'if os.environ["FAIL"] == "{name}": raise SystemExit(7)\n')
            (base / 'run.py').write_text('import sys, json, os\n'
                                         'json.dump([dict(scenario="case", result=os.environ["RESULT"])], '
                                         'open(sys.argv[-1], "w"))\n')
            (base / 'run.log').write_text('stale')
            (base / 'run.json').write_text('stale')
            outputs = set()
            for trial, failure, result in [('storage', 'upkeep_storage', 'equal'), ('random', '', 'equal'),
                                            ('storage', '', 'different'), ('random', 'upkeep_random', 'equal'),
                                            ('storage', '', 'equal')]:
                block = workflow.split('      - id: ' + trial + '\n')[1].split('\n      - ')[0]
                script = dedent(block.split('|\n', 1)[1]).replace('${{ matrix.kind }}', 'sha1-files')
                script = script.replace('${{ matrix.start }}', '150')
                env = dict(os.environ, SUITE=tmp, RUNNER_TEMP=tmp, GITHUB_OUTPUT=str(base / 'output'),
                           FAIL=failure, RESULT=result, FORI='candidate', FORI_GIT='oracle')
                proc = subprocess.run(['bash', '-eo', 'pipefail', '-c', script], cwd=tmp, env=env,
                                      capture_output=True, text=True)
                self.assertEqual(proc.returncode, 7 if failure else int(result != 'equal'), proc.stderr)
                path = Path((base / 'output').read_text().splitlines()[-1].split('=', 1)[1])
                self.assertNotIn(path, outputs)
                outputs.add(path)
                lines = (path / 'run.log').read_text().splitlines()
                self.assertEqual(lines[0], 'upkeep_' + trial)
                if trial == 'storage' and not failure and result == 'equal':
                    self.assertEqual(lines[1:], ['upkeep_schedule', 'upkeep_graph_gc'])
                else:
                    self.assertEqual(len(lines), 1)
                self.assertEqual((path / 'run.json').exists(), trial == 'storage' and not failure)
            for filename in ('run.log', 'run.json'):
                self.assertEqual((base / filename).read_text(), 'stale')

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
