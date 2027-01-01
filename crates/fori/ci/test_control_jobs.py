"""Check control scheduling and exercise the actual workflow shell fragment."""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import textwrap
import unittest


ROOT = Path(__file__).resolve().parents[3]
WORKFLOW = (ROOT / '.github/workflows/fori.yml').read_text()
LINT = WORKFLOW.split('\n  lint:\n')[1].split('\n  tests:')[0]
TESTS = WORKFLOW.split('\n  tests:\n')[1].split('\n  compat-linux-tools:')[0]
CONTROLS = WORKFLOW.split('\n  controls:\n')[1].split('\n  static-tools:')[0]
SCRIPT = textwrap.dedent(LINT.split('run: &mutations |\n')[1].split('      - &publish-controls')[0])


class CompatibilityJobs(unittest.TestCase):
    shared = WORKFLOW.split('steps: &compat-steps\n')[1].split('\n  compat-macos:')[0]
    tls, public = shared.split('Test HTTPS with disposable certificates')[1].split(
        '      - name: Verify the public repository with the system trust store')
    public = public.split('      - &compat-compare')[0]

    def test_official_share_is_one_argument_from_the_planned_row(self):
        workflow = (ROOT / '.github/workflows/fori-official.yml').read_text()
        compare = workflow.split('\n  compare:', 1)[1]
        self.assertIn('KIND: ${{ matrix.kind }}', compare)
        self.assertIn('SHARE: ${{ matrix.part }}/${{ matrix.parts }}', compare)
        script = compare.split('run: |\n', 1)[1].split('      - if:', 1)[0]
        self.assertNotIn('${{', script)
        command = script[script.index('python3 '):]
        env = dict(os.environ, SUITE='official suite', ORI_WORK='work dir', KIND='sha256-reftable',
                   SHARE='11/12', SCOPE='focused')
        result = subprocess.run(['bash', '-ec', 'python3() { printf "%s\\n" "$@"; }\n' + command],
                                env=env, capture_output=True, text=True, check=True)
        self.assertEqual(result.stdout.splitlines(), ['official suite/run.py', '--upstream', 'work dir/upstream',
                         '--wrapper', 'work dir/git', '--fori', 'work dir/fori', '--out', 'results',
                         '--kind', 'sha256-reftable', '--scope', 'focused', '--balanced-share', '11/12'])

    def test_shared_and_standalone_clients_gate_the_same_comparison(self):
        jobs = WORKFLOW.split('\n  compat-macos:')[1].split('\n  overlap-tools:')[0]
        mac, arm = jobs.split('\n  compat-arm:')
        self.assertIn('steps: *compat-steps', mac)
        self.assertIn('- &native-clients\n        id: clients\n        uses: ./crates/fori/ci', WORKFLOW)
        self.assertIn('- *native-clients\n      - *compat-writers\n      - *compat-compare\n      - *compat-log', arm)
        self.assertIn('id: clients\n        run: bash crates/fori/ci/compat_clients.sh restore', self.shared)
        self.assertLess(self.shared.index('id: clients'), self.shared.index('&compat-writers'))
        self.assertIn('revision_writers.py', self.shared.split('Test HTTPS')[0])
        self.assertIn("if: ${{ !cancelled() && steps.clients.outcome == 'success' && matrix.kind == 'sha1-files' && matrix.part <= 1 }}",
                      self.tls)
        # Keep implicit success for live network access after local checks.
        self.assertIn("if: matrix.kind == 'sha1-files' && runner.os == 'Linux' && matrix.part != 2", self.public)
        self.assertEqual(self.shared.count('timeout-minutes: 5\n'), 3)
        compare, publish = self.shared.split('      - &compat-compare')[1].split('      - &compat-log')
        self.assertIn("if: ${{ !cancelled() && steps.clients.outcome == 'success' }}", compare)
        self.assertIn("runner.os == 'Linux' && matrix.kind == 'sha1-files' && '1' || ''", compare)
        self.assertIn("if: ${{ !cancelled() && steps.compare.outcome != 'skipped' }}", publish)
        self.assertIn('name: compat-${{ matrix.os }}-${{ matrix.kind }}', publish)
        self.assertIn('path: ${{ steps.compare.outputs.report }}', publish)
        self.assertIn('if-no-files-found: error', publish)
        self.assertNotIn('continue-on-error', self.shared + jobs)

    def test_git_controls_keep_independent_parts_and_self_review(self):
        parts, join = WORKFLOW.split('\n  self-comparison:\n')[1].split('\n  controls:\n')[0].split('\n  self-join:\n')
        self.assertIn('part: [1, 2]', parts)
        self.assertIn('FORI_PART: ${{ matrix.part }}', parts)
        self.assertIn('FORI="$FORI_GIT" bash crates/fori/ci/compare.sh', parts)
        self.assertIn('name: upstream-self-${{ matrix.kind }}-part-${{ matrix.part }}', parts)
        self.assertNotIn('FORI_NAMES_STRESS', parts)
        self.assertIn('needs: self-comparison', join)
        self.assertIn('runs-on: *self-runner', join)
        self.assertIn('!cancelled()', join)
        self.assertIn('--timings --self-test', join)
        self.assertIn('--join "$RUNNER_TEMP/part-1/run.json" "$RUNNER_TEMP/part-2/run.json"', join)
        for part in (1, 2):
            self.assertIn('name: upstream-self-${{ matrix.kind }}-part-' + str(part), join)
        self.assertIn('name: upstream-self-${{ matrix.kind }}\n', join)
        for job in (parts, join):
            self.assertIn('kind: *compat-kinds', job)
            self.assertIn('if-no-files-found: error', job)
            self.assertNotIn('continue-on-error', job)

    def test_native_arm_has_two_distinct_artifacts_and_a_complete_format_gate(self):
        primary, rest = WORKFLOW.split('\n  compat:\n')[1].split('\n  compat-macos:\n')
        mac, rest = rest.split('\n  compat-arm:\n')
        arm, join = rest.split('\n  compat-join:\n')
        join, mac_join = join.split('\n  overlap-tools:')[0].split('\n  compat-macos-join:')
        self.assertIn("vars.FORI_LINUX_X64 && '[0]' || '[1,2]'", primary)
        self.assertIn('part: [1, 2, 3]', mac)
        self.assertIn('timeout-minutes: 60', mac)
        self.assertIn("FORI_PARTS: ${{ matrix.os == 'macos-26' && 3 || 2 }}", primary)
        self.assertIn('needs: compat-macos', mac_join)
        self.assertIn("!cancelled() && needs.compat-macos.result != 'skipped'", mac_join)
        self.assertIn("vars.FORI_LINUX_ARM || 'ubuntu-24.04-arm'", mac_join)
        self.assertIn('steps: *native-join', mac_join)
        self.assertIn('steps: &native-join', join)
        self.assertIn("Download comparison part 3\n        if: matrix.os == 'macos-26'", join)
        self.assertIn('name: compat-${{ matrix.os }}-${{ matrix.kind }}-part-3', join)
        self.assertIn('part: [1, 2]', arm)
        self.assertIn('FORI_PART: ${{ matrix.part }}', primary)
        self.assertIn("format('-part-{0}', matrix.part)", primary)
        self.assertIn('needs: [compat, compat-arm]', join)
        self.assertIn('!cancelled()', join)
        for part in (1, 2):
            self.assertIn('name: compat-${{ matrix.os }}-${{ matrix.kind }}-part-' + str(part), join)
        self.assertIn('files=("$RUNNER_TEMP/part-1/run.json" "$RUNNER_TEMP/part-2/run.json")', join)
        self.assertIn('files+=("$RUNNER_TEMP/part-3/run.json")', join)
        self.assertIn('--parts "${#files[@]}" --join "${files[@]}"', join)
        self.assertIn('if-no-files-found: error', join)

    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix='compat controls ')
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.calls = self.root / 'calls'
        self.env = dict(os.environ, PATH=str(self.root) + os.pathsep + os.environ['PATH'],
                        FORI=str(self.root / 'release client'), FORI_GIT=str(self.root / 'oracle/bin/git'),
                        RUNNER_TEMP=str(self.root), GITHUB_STEP_SUMMARY=str(self.root / 'summary'),
                        GITHUB_OUTPUT=str(self.root / 'outputs'), RUNNER_OS='Linux')

    def tool(self, name, body):
        path = self.root / name
        path.write_text('#!/bin/sh\nset -eu\n' + body + '\n')
        path.chmod(0o755)

    def shell(self, block, **env):
        script = textwrap.dedent(block.split('run: |\n')[1])
        return subprocess.run(['bash', '-eo', 'pipefail', '-c', script], cwd=self.root,
                              env=dict(self.env, **env), text=True, capture_output=True)

    def test_local_probes_are_independent_and_neither_failure_turns_green(self):
        self.tool('rustc', 'echo host: fixture')
        self.tool('brew', 'test "$*" = "--prefix openssl@3"; echo "${RUNNER_TEMP}/openssl"')
        self.tool('python3', '''
if test "$RUNNER_OS" = macOS; then
  test "${PATH%%:*}" = "$RUNNER_TEMP/openssl/bin"
fi
test "$1" = -B
case "$2" in
  tests/compat/https.py)
    test "$#" = 4 && test "$3" = target/fixture/release/fori-http && test "$4" = "$FORI" || exit 90
    echo https >> calls
    exit "$HTTPS_EXIT" ;;
  net/tls/socks.py)
    test "$#" = 3 && test "$3" = "$FORI" || exit 91
    echo socks >> calls
    exit "$SOCKS_EXIT" ;;
  *) exit 92 ;;
esac''')
        for system in ('Linux', 'macOS'):
            for https, socks in [(0, 0), (7, 0), (0, 8), (7, 8)]:
                with self.subTest(system=system, https=https, socks=socks):
                    result = self.shell(self.tls, RUNNER_OS=system, HTTPS_EXIT=str(https), SOCKS_EXIT=str(socks))
                    self.assertEqual(result.returncode, https or socks, result.stderr)
                    self.assertIn(f'Local transport exits: HTTPS={https} SOCKS={socks}', result.stdout)
                    self.assertEqual(self.calls.read_text(), 'https\nsocks\n')
                    self.calls.unlink()

    def test_local_probe_setup_errors_do_not_fall_back_to_other_clients(self):
        self.tool('python3', 'echo unexpected >> calls')
        self.tool('brew', 'exit 12')
        self.tool('rustc', 'exit 13')
        self.assertEqual(self.shell(self.tls, RUNNER_OS='macOS').returncode, 12)
        self.assertEqual(self.shell(self.tls, RUNNER_OS='Linux').returncode, 13)
        self.assertFalse(self.calls.exists())

    def test_live_probe_requires_https_and_uses_the_system_trust_store(self):
        self.tool('release client', '''
echo started >> calls
test -z "${GIT_SSL_NO_VERIFY+x}${GIT_SSL_CAINFO+x}${GIT_SSL_CAPATH+x}"
test "$GIT_CONFIG_NOSYSTEM" = 1
test "$GIT_CONFIG_GLOBAL" = /dev/null
test "$*" = 'ls-remote --exit-code https://example.invalid/owner/repo.git HEAD'
echo checked >> calls
exit 9''')
        env = dict(GITHUB_REPOSITORY='owner/repo', GIT_SSL_NO_VERIFY='1', GIT_SSL_CAINFO='wrong', GIT_SSL_CAPATH='wrong')
        self.assertNotEqual(self.shell(self.public, GITHUB_SERVER_URL='http://example.invalid', **env).returncode, 0)
        self.assertFalse(self.calls.exists())
        result = self.shell(self.public, GITHUB_SERVER_URL='https://example.invalid', **env)
        self.assertEqual(result.returncode, 9, result.stderr)
        self.assertEqual(self.calls.read_text(), 'started\nchecked\n')

    def test_failed_trial_and_failed_review_keep_their_own_reports(self):
        # Run the real CI shell and reviewer with a one-scenario registry.
        suite = self.root / 'crates/fori/tests/compat'
        suite.mkdir(parents=True)
        for name in ('results.py', 'tables.py'):
            (suite / name).write_bytes((ROOT / 'crates/fori/tests/compat' / name).read_bytes())
        (suite / 'run.py').write_text('''import json, os, sys
from pathlib import Path
cases = ['case']
KINDS = ['sha1-files']
PROGRESS_STEPS = {}
PROGRESS_ERROR = b''
files_only_gap = None
comparison_part = None
if __name__ == '__main__':
    args = sys.argv[1:]
    assert args[:4] == ['--upstream', str(Path.cwd() / 'oracle'), '--fori', os.environ['FORI']]
    assert args[6:16] == ['--kinds', 'sha1-files', '--filter', '', '--part', '0', '--parts', '2', '--timings', '--json']
    if os.environ['STATE'] != 'empty':
        check = dict(exit=0, stdout='', stderr='')
        row = dict(kind='sha1-files', scenario='case', result=os.environ['STATE'], steps=1,
                   fsck=dict(upstream=check, candidate=check))
        if os.environ['STATE'] != 'equal, other wording':
            row['timing'] = dict(workers=int(args[5]), start_ns=1000, elapsed_ns=2000)
        with Path(args[-1]).open('x') as report:
            json.dump([row], report)
    sys.exit(int(os.environ['STATUS']))
''')
        stale = self.root / 'run.json'
        stale.write_text('old')
        outputs = self.root / 'outputs'
        paths = set()
        for state, status, expected in [('equal', 0, 0), ('different', 0, 1), ('failed', 7, 7),
                                        ('equal, other wording', 0, 1), ('empty', 0, 1)]:
            result = subprocess.run(['bash', ROOT / 'crates/fori/ci/compare.sh', 'run', 'sha1-files'], cwd=self.root,
                                    env=dict(self.env, STATE=state, STATUS=str(status), FORI_FILTER=''),
                                    text=True, capture_output=True)
            self.assertEqual(result.returncode, expected, result.stderr)
            report = Path(outputs.read_text().splitlines()[-1].removeprefix('report='))
            self.assertEqual(report.parent.parent, self.root)
            self.assertEqual(report.name, 'run.json')
            self.assertNotIn(report, paths)
            paths.add(report)
            if state == 'empty':
                self.assertFalse(report.exists())
                self.assertIn('No compatibility report produced', result.stderr)
            else:
                self.assertEqual(json.loads(report.read_text())[0]['result'], state)
                if state == 'equal, other wording':
                    self.assertIn('missing worker timing', result.stderr)
            self.assertEqual(stale.read_text(), 'old')


class RunnerPlacement(unittest.TestCase):
    def test_arm_readers_do_not_move_measurements_or_x64_clients(self):
        bench = (ROOT / '.github/workflows/fori-bench.yml').read_text()

        def runner(workflow, job):
            lines = workflow.split(f'\n  {job}:\n', 1)[1].splitlines()
            for line in lines:
                if line.startswith('    runs-on: '):
                    return line.removeprefix('    runs-on: ')
                if line and not line.startswith('    '):
                    break
            self.fail(f'missing runner for {job}')

        self.assertEqual(runner(bench, 'plan'), "&reader ${{ vars.FORI_LINUX_ARM || 'ubuntu-24.04-arm' }}")
        for job in ('hour-linux', 'join'):
            self.assertEqual(runner(bench, job), '*reader')
        self.assertEqual(runner(bench, 'linux-tools'), 'ubuntu-24.04-arm')
        self.assertEqual(runner(bench, 'macos-tools'), 'macos-26')
        self.assertEqual(runner(bench, 'sample-macos'), '${{ matrix.replica.os }}')
        self.assertEqual(runner(bench, 'sample'),
                         "${{ needs.plan.outputs.pilot == 'pool' && vars.FORI_LINUX_ARM || matrix.replica.os }}")
        self.assertEqual(runner(WORKFLOW, 'count-plan'),
                         "${{ (github.event_name == 'push' || github.event_name == 'workflow_dispatch' || "
                         "github.event_name == 'schedule') && vars.FORI_LINUX_ARM || 'ubuntu-24.04-arm' }}")
        self.assertIn("vars.FORI_LINUX_X64 || 'ubuntu-24.04'", runner(WORKFLOW, 'static-tools'))
        for job in ('faults', 'counts'):
            self.assertEqual(runner(WORKFLOW, job), '*linux-x64')

    def test_proof_pool_caps_concurrency_not_share_count(self):
        workflow = (ROOT / '.github/workflows/proofs.yml').read_text()
        plan, rest = workflow.split('\n  plan:\n')[1].split('\n  proofs:\n')
        shares, total = rest.split('\n  total:\n')
        self.assertIn("runs-on: &linux ${{ vars.FORI_LINUX_ARM || 'ubuntu-24.04-arm' }}", plan)
        for job in (shares, total):
            self.assertIn('runs-on: *linux', job)
        self.assertIn('max-parallel: 8\n      matrix: ${{ fromJSON(needs.plan.outputs.matrix) }}', shares)
        self.assertIn('fail-fast: false', shares)
        self.assertIn('sh compat/verify/ci.sh run "$SHARE"', shares)
        self.assertIn('if: always() && needs.plan.outputs.any', total)
        self.assertIn("pattern: 'results-*', path: '${{ runner.temp }}/results'", total)
        self.assertIn('count.py --total items "$RUNNER_TEMP/results"', total)

    def test_hour_pilots_are_explicit_and_linux_only(self):
        bench = (ROOT / '.github/workflows/fori-bench.yml').read_text()
        plan = bench.split('      - id: select')[1].split('  # A queued Mac')[0]
        script = textwrap.dedent(plan.split('run: |\n')[1])
        self.assertIn('pilot: ${{ steps.select.outputs.pilot }}', bench)
        self.assertIn('PILOT: ${{ needs.plan.outputs.pilot }}', bench)
        self.assertIn('if [[ -n $PILOT ]]; then export FORI_ARM_SAMPLE="$PILOT"; fi', bench)
        for job in ('macos-tools', 'join'):
            self.assertIn("needs.plan.outputs.pilot == ''", bench.split(f'\n  {job}:')[1].split('runs-on:')[0])
        for branch, pool, expected in [('ordinary', 'arm-pool', ''), ('pilot-hosted', '', 'hosted'),
                                       ('pilot-pool', 'arm-pool', 'pool'), ('pilot-pool', '', None),
                                       ('pilot-pool', 'ubuntu-24.04-arm', None), ('pilot-unknown', '', None)]:
            with self.subTest(branch=branch, pool=pool), tempfile.TemporaryDirectory() as tmp:
                output = Path(tmp) / 'plan'
                env = dict(os.environ, POOL=pool, OPS='', GITHUB_OUTPUT=str(output),
                           GITHUB_REF_NAME=f'fori-ci/bench-hour-{branch}-1')
                result = subprocess.run(['bash', '-eo', 'pipefail', '-c', script], cwd=ROOT, env=env, timeout=10)
                if expected is None:
                    self.assertNotEqual(result.returncode, 0)
                    continue
                self.assertEqual(result.returncode, 0)
                rows = dict(line.split('=', 1) for line in output.read_text().splitlines())
                self.assertEqual(rows.get('pilot', ''), expected)
                self.assertEqual(len(json.loads(rows['linux'])) * len(json.loads(rows['shards'])), 10)


class RestoredChecks(unittest.TestCase):
    overlap = WORKFLOW.split('steps: &overlap-steps\n')[1].split('\n  overlap-macos:')[0]
    faults = WORKFLOW.split('\n  faults:\n')[1].split('\n  count-plan:')[0]
    counts = WORKFLOW.split('\n  counts:\n')[1]

    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix='restored checks ')
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.output = self.root / 'output'
        self.env = dict(os.environ, RUNNER_TEMP=str(self.root), GITHUB_OUTPUT=str(self.output),
                        GITHUB_STEP_SUMMARY=str(self.root / 'summary'), FORI='candidate', FORI_GIT='oracle')

    @staticmethod
    def command(block, name):
        step = block.split('      - name: ' + name, 1)[1].split('\n      - ', 1)[0]
        script = step.split('        run: ', 1)[1]
        return textwrap.dedent(script.removeprefix('|\n'))

    def shell(self, script, **env):
        return subprocess.run(['bash', '-eo', 'pipefail', '-c', script], cwd=self.root,
                              env={**self.env, **env}, text=True, capture_output=True, timeout=10)

    def test_checkpoints_require_the_correct_build_not_previous_trial_success(self):
        setup, trials = self.overlap.split('      - name: Stop writers during', 1)
        self.assertLess(setup.index('restore-static'), setup.index('id: release'))
        self.assertLess(setup.index('env: *release-input'), setup.index('id: release'))
        self.assertLess(setup.index('id: release'), setup.index('restore-dynamic'))
        self.assertLess(setup.index('restore-dynamic'), setup.index('id: dynamic'))
        probes, release = trials.split('      - name: Damaged repositories', 1)
        self.assertIn("if: &checkpoints ${{ !cancelled() && steps.release.outcome == 'success' && "
                      "(runner.os == 'macOS' || steps.dynamic.outcome == 'success') }}", probes)
        later = probes.split('      - name: ')[2:]
        self.assertTrue(later)
        for step in later:
            self.assertIn('if: *checkpoints', step, step.splitlines()[0])
        self.assertIn("if: &release-ready ${{ !cancelled() && steps.release.outcome == 'success' }}", release)
        self.assertIn('if: *release-ready\n        run: bash crates/fori/ci/metrics.sh', release)
        self.assertIn('if: *release-ready\n        uses: actions/upload-artifact@', release)
        self.assertIn('path: *overlap-files', release)

    def test_stopped_branches_have_more_time_only_on_mac(self):
        step = self.overlap.split('      - name: Stop branch writers\n')[1].split('\n      - ')[0]
        self.assertIn("timeout-minutes: ${{ runner.os == 'macOS' && 10 || 5 }}", step)
        self.assertIn('shell: bash', step)
        self.assertIn('names_stopped.py 2>&1 | tee names-stopped.txt', step)

    def test_linux_helpers_log_both_clients_in_order_and_propagate_each_failure(self):
        for title, name in (('import formats', 'import_format'), ('exports', 'helper_export')):
            script = self.command(self.overlap, f'Check helper {title} against Git and the native client')
            probe = 'python3() { printf "%s\\n" "$@"; }\n' + script
            log = self.root / (name.replace('_', '-') + '.txt')
            self.assertEqual(self.shell(probe, RUNNER_OS='macOS').stdout, '')
            self.assertFalse(log.exists())
            result = self.shell(probe, RUNNER_OS='Linux', FORI_GIT='pinned git', FORI='native client')
            self.assertEqual(result.returncode, 0, result.stderr)
            args = ['-Bu', f'crates/fori/net/tls/{name}.py']
            self.assertEqual(result.stdout.splitlines(), [*args, 'pinned git', *args, 'native client'])
            self.assertEqual(log.read_text(), result.stdout)
            for client in ('oracle', 'candidate'):
                fail = 'python3() { echo "$3" >&2; [[ $3 != "$FAIL" ]] || return 128; }\n'
                self.assertEqual(self.shell(fail + script, RUNNER_OS='Linux', FAIL=client).returncode, 128)
                self.assertEqual(log.read_text().splitlines(), ['oracle'] if client == 'oracle' else ['oracle', 'candidate'])

    def test_helper_selection_failure_does_not_hide_later_clients_or_suites(self):
        first = self.command(self.overlap, 'Check helper options, reference bytes and branch selection')
        second = self.command(self.overlap, 'Check helper HEAD selection and export options')
        stub = 'python3() { echo "$1 $2 <$3>" >&2; [[ $2:$3 != "$FAIL" ]]; }\n'
        suites = ('helper_options', 'helper_ref_bytes', 'export_branches', 'import_selected',
                  'import_default', 'import_branches', 'import_duplex', 'import_tags', 'import_private',
                  'import_namespaces', 'import_tag_checkout', 'import_bare', 'import_unknown', 'import_revision',
                  'import_local_revision', 'import_direct_head', 'import_unresolved_head', 'import_guess',
                  'import_exact', 'import_exact_set', 'import_exact_default', 'import_mixed', 'import_exact_guess',
                  'export_shared', 'helper_push_options', 'export_options')
        for failed, client in [('helper_options', 'oracle'), ('helper_options', 'candidate'),
                               ('import_revision', 'oracle'), ('import_local_revision', 'oracle'),
                               ('import_unresolved_head', 'candidate'),
                               ('import_guess', 'oracle'), ('import_exact_set', 'candidate'),
                               ('import_exact_default', 'candidate'), ('import_mixed', 'oracle'),
                               ('import_exact_guess', 'oracle'), ('import_exact_guess', 'candidate'),
                               ('export_options', 'candidate'), ('', None)]:
            with tempfile.TemporaryDirectory(dir=self.root) as tmp:
                prefix = 'cd "$WORK"\n' + stub
                failure = f'crates/fori/net/tls/{failed}.py:{client}'
                for script in (first, second):
                    self.assertEqual(self.shell(prefix + script, WORK=tmp, RUNNER_OS='macOS').returncode, 0)
                self.assertFalse(list(Path(tmp).iterdir()))
                for script, group in ((first, suites[:14]), (second, suites[14:])):
                    result = self.shell(prefix + script, WORK=tmp, RUNNER_OS='Linux', FAIL=failure)
                    self.assertEqual(result.returncode, int(failed in group), result.stderr)
                for suite in suites:
                    log = Path(tmp) / (suite.replace('_', '-') + '.txt')
                    self.assertEqual(log.read_text().splitlines(),
                                     [f'-Bu crates/fori/net/tls/{suite}.py <{name}>' for name in ('oracle', 'candidate')])

    def test_receiver_checks_keep_both_clients_and_later_transports_after_failure(self):
        script = self.command(self.overlap, 'Check receive-pack pipes and child exits')
        stub = '''python3() { echo "$1 $2 <$3>" >&2; [[ $2:$3 != "$FAIL" ]]; }
tee() {
  command tee "$@" && [[ $2 != "$FAIL" ]]
}
'''
        self.assertEqual(self.shell(stub + script, RUNNER_OS='macOS').returncode, 0)
        self.assertFalse(list(self.root.iterdir()))
        calls = [(f'crates/fori/net/tls/{suite}.py', client) for suite in ('ssh_push', 'receive_close')
                 for client in ('Git control', 'native client')]
        expected = [f'-Bu {path} <{client}>' for path, client in calls]
        for failure in ['', 'ssh-push.txt', 'receive-close.txt', *(f'{path}:{client}' for path, client in calls)]:
            with self.subTest(failure=failure), tempfile.TemporaryDirectory(dir=self.root) as tmp:
                result = self.shell('cd "$WORK"\n' + stub + script, WORK=tmp, RUNNER_OS='Linux', FAIL=failure,
                                    FORI_GIT='Git control', FORI='native client')
                self.assertEqual(result.returncode, int(bool(failure)), result.stderr)
                self.assertEqual(result.stdout.splitlines(), expected)
                self.assertEqual((Path(tmp)/'ssh-push.txt').read_text().splitlines(), expected[:2])
                self.assertEqual((Path(tmp)/'receive-close.txt').read_text().splitlines(), expected[2:])

    def test_helper_log_write_failure_keeps_later_evidence_but_fails_the_step(self):
        script = self.command(self.overlap, 'Check helper HEAD selection and export options')
        stub = '''python3() { echo "$3"; }
tee() {
  if [[ $2 == import-mixed.txt ]]; then
    cat > /dev/null
    return 1
  fi
  command tee "$@"
}
'''
        result = self.shell(stub + script, RUNNER_OS='Linux')
        self.assertEqual(result.returncode, 1)
        self.assertFalse((self.root / 'import-mixed.txt').exists())
        for log in ('import-exact-default.txt', 'export-options.txt'):
            self.assertEqual((self.root / log).read_text().splitlines(), ['oracle', 'candidate'])

    def test_overlap_rejects_existing_files_and_dangling_links_before_trials(self):
        script = self.command(self.overlap, 'Check release clients')
        files = textwrap.dedent(self.overlap.split('FILES: &overlap-files |\n')[1].split('        run:')[0])
        for name in ('oracle', 'candidate'):
            self.assertNotEqual(self.shell(script, FILES=files).returncode, 0)
            (self.root / name).touch(mode=0o755)
        self.assertEqual(self.shell(script, FILES=files).returncode, 0)
        for name in files.splitlines():
            path = self.root / name
            path.write_text('earlier')
            self.assertNotEqual(self.shell(script, FILES=files).returncode, 0)
            self.assertEqual(path.read_text(), 'earlier')
            path.unlink()
            path.symlink_to('missing')
            self.assertNotEqual(self.shell(script, FILES=files).returncode, 0)
            self.assertTrue(path.is_symlink())
            path.unlink()

    def test_faults_keep_independent_failures_only_in_reserved_logs(self):
        self.assertIn("if: &fault-ready ${{ !cancelled() && steps.logs.outcome == 'success' && "
                      "steps.logs.outputs.dir != '' }}", self.faults)
        self.assertEqual(self.faults.count('if: *fault-ready'), 4)
        self.assertEqual(self.faults.count('if-no-files-found: error'), 2)
        self.assertIn('path: ${{ steps.logs.outputs.dir }}/faults.txt', self.faults)
        self.assertIn('path: ${{ steps.logs.outputs.dir }}/fori-faults-*.txt', self.faults)
        (self.root / 'faults.txt').symlink_to('peer')
        (self.root / 'fori-faults-old.txt').write_text('stale')
        reserve = self.command(self.faults, 'Reserve fault logs')
        self.assertNotEqual(self.shell(reserve, RUNNER_TEMP='missing').returncode, 0)
        self.assertFalse(self.output.exists())
        self.assertEqual(self.shell(reserve).returncode, 0)
        folder = Path(self.output.read_text().removeprefix('dir=').strip())
        stub = 'python3() { echo "$*"; case "$*" in *"--fori oracle"|*"--command add") return 7;; esac; }\n'
        for name, status in [('Upstream recovery', 7), ('Recover after killing', 1), ('Inject disk errors', 0)]:
            result = self.shell(stub + self.command(self.faults, name), LOGS=str(folder))
            self.assertEqual(result.returncode, status, result.stderr)
        self.assertFalse((self.root / 'peer').exists())
        self.assertEqual(sorted(p.name for p in folder.iterdir()), ['faults.txt', 'fori-faults-add.txt',
                         'fori-faults-commit.txt', 'fori-faults-full.txt', 'fori-faults-index-pack.txt'])
        for op in ('add', 'commit', 'index-pack'):
            self.assertIn('--trials 8 --command ' + op, (folder / f'fori-faults-{op}.txt').read_text())

    def test_count_baseline_prefers_reachable_main_per_panel(self):
        script = ROOT / 'crates/fori/bench/count-baseline.sh'
        stubs = '''
        git() {
            case "$*" in
                'rev-parse HEAD^1') echo parent ;;
                'rev-parse HEAD') echo head ;;
                'rev-list --first-parent refs/remotes/origin/main') printf '%s\\n' ahead head recent older ;;
                'merge-base --is-ancestor recent head'|'merge-base --is-ancestor older head') return 0 ;;
                *) return 1 ;;
            esac
        }
        gh() {
            case "$*" in
                *'event=schedule'*) printf 'older\\t1\\nrecent\\t2\\nhead\\t3\\nahead\\t4\\n' ;;
                *'/runs/2/artifacts'*) echo counts-a-recent ;;
                *'/runs/1/artifacts'*) printf '%s\\n' counts-a-older counts-b-older ;;
                *'artifacts?name=counts-c-parent'*) echo 5 ;;
                *'artifacts?name=counts-d-parent'*) return 0 ;;
                'run download '*) mkdir -p "$7"; printf '%s\\n' "$3" > "$7/counts.json" ;;
                *) return 97 ;;
            esac
        }
        export -f git gh
        '''
        result = self.shell(stubs + '\nbash "$SCRIPT" previous', SCRIPT=str(script), GITHUB_REPOSITORY='local/test',
                            SHARDS=json.dumps([{'id': p} for p in 'abcd']))
        self.assertEqual(result.returncode, 0, result.stderr)
        previous = self.root / 'previous'
        self.assertEqual({p.parent.name: p.read_text().strip() for p in previous.glob('*/counts.json')},
                         {'a': '2', 'b': '1', 'c': '5'})

    def test_count_batches_keep_each_comparison_and_publication_independent(self):
        plan = WORKFLOW.split('\n  count-plan:\n')[1].split('\n  counts:\n')[0]
        self.assertIn('shards.py counts --count-batches', plan)
        self.assertIn('SHARDS: ${{ steps.select.outputs.shards }}', plan)
        self.assertIn('batches: ${{ steps.select.outputs.batches }}', plan)
        self.assertIn('matrix: ${{ fromJSON(needs.count-plan.outputs.batches) }}', self.counts)
        setup, *trials = self.counts.split('      - name: Compare work counts ')
        self.assertEqual(len(trials), 3)
        self.assertIn('max-parallel: 4', setup)
        self.assertIn('fail-fast: false', setup)
        self.assertIn('timeout-minutes: 100', setup)
        self.assertNotIn('continue-on-error', self.counts)
        self.assertNotIn('if:', setup)
        self.assertLess(setup.index('- *restore-tools'), setup.index('- id: parents'))
        self.assertIn('name: baseline-counts', setup.split('- id: parents')[1])
        self.assertIn('fetch-depth: 0', plan)
        self.assertIn('bench/count-baseline.sh previous', plan)
        for i, (step, block) in enumerate(zip(('measure', 'second', 'third'), trials)):
            panel = f'matrix.panels[{i}]'
            label = '${{ ' + panel + '.id }}'
            trial, publish = block.split('      - name: Publish work counts ')
            self.assertTrue(trial.startswith(label + '\n'))
            self.assertTrue(publish.startswith(label + '\n'))
            self.assertIn('id: ' + step + '\n', trial)
            self.assertIn('timeout-minutes: 25', trial)
            self.assertIn('SHARD: ' + label, trial)
            self.assertIn('OPS: ${{ ' + panel + '.ops }}', trial)
            if i:
                self.assertIn("if: ${{ !cancelled() && steps.parents.outcome == 'success' && "
                              + panel + ".id != '' }}", trial)
                self.assertIn('run: *measure-counts', trial)
            else:
                self.assertNotIn('if:', trial)
                self.assertIn('run: &measure-counts |', trial)
            self.assertIn('uses: actions/upload-artifact@', publish)
            report = 'steps.' + step + '.outputs.report'
            self.assertIn("if: ${{ !cancelled() && " + report + " != '' }}", publish)
            self.assertIn('path: ${{ ' + report + ' }}', publish)
            self.assertIn("'workflow_dispatch' && 'manual-' || '' }}counts-" + label + '-${{ github.sha }}', publish)
            self.assertIn('if-no-files-found: error', publish)
            self.assertIn('timeout-minutes: 5', publish)

    def count_script(self):
        script = self.command(self.counts, 'Compare work counts')
        return textwrap.dedent(script.removeprefix('&measure-counts |\n'))

    def test_failed_middle_panel_retains_distinct_reports_and_parent_inputs(self):
        stub = '''python3() {
  echo "$*" > "$7"
  if [[ $SHARD == read-both ]]; then return 7; fi
}
'''
        reports = {}
        for panel in ('clone-both', 'read-both', 'linked-both'):
            if panel != 'read-both':
                parent = self.root / 'previous' / panel / 'counts.json'
                parent.parent.mkdir(parents=True)
                parent.write_text(panel)
            self.output.write_text('')
            result = self.shell(stub + self.count_script(), OPS=panel + '-op', SHARD=panel)
            self.assertEqual(result.returncode, 7 if panel == 'read-both' else 0, result.stderr)
            reports[panel] = Path(self.output.read_text().removeprefix('report=').strip())
        self.assertEqual(len(set(reports.values())), 3)
        for panel, report in reports.items():
            options = report.read_text().strip().split('--ops ')[1]
            expected = panel + '-op'
            if panel != 'read-both':
                expected += ' --previous previous/' + panel + '/counts.json'
            self.assertEqual(options, expected)

    def test_counts_keep_parent_input_and_never_republish_checkout_output(self):
        self.assertIn("!cancelled() && steps.measure.outputs.report != ''", self.counts)
        self.assertIn('path: ${{ steps.measure.outputs.report }}', self.counts)
        stale = self.root / 'counts.json'
        stale.write_text('stale')
        parent = self.root / 'previous/panel/counts.json'
        parent.parent.mkdir(parents=True)
        script = self.count_script()
        stub = '''python3() {
  echo "$*"
  test "$6" = --json
  if [[ $STATE != empty ]]; then echo measured > "$7"; fi
  if [[ $STATE == failed ]]; then return 8; fi
}
'''
        for state, status in [('ok', 0), ('failed', 8), ('empty', 1)]:
            self.output.write_text('')
            result = self.shell(stub + script, STATE=state, OPS='one two', SHARD='panel')
            self.assertEqual(result.returncode, status, result.stderr)
            report = Path(self.output.read_text().removeprefix('report=').strip())
            self.assertEqual(report.name, 'counts.json')
            self.assertNotEqual(report, stale)
            self.assertEqual(stale.read_text(), 'stale')
            if state != 'empty':
                self.assertEqual(report.read_text(), 'measured\n')
            command = (self.root / 'summary').read_text().splitlines()[-1]
            self.assertIn('--ops one two', command)
            self.assertEqual('--previous previous/panel/counts.json' in command, parent.exists())
            parent.write_text('parent')


class ControlJobs(unittest.TestCase):
    def test_main_checks_the_mixed_io_feature_graph_in_one_invocation(self):
        mixed = (ROOT / '.github/workflows/fori-mixed.yml').read_text().split('\n  io-linux-tools:\n')[1]
        selection = '-p fori -p fori-net --bins --features fori-net/plain-http'
        self.assertIn(f'cargo build --locked --release {selection}\n', mixed.split('\n  io-macos-tools:')[0])
        step = LINT.split('Check the CLI and plain HTTP helper together\n')[1].split('\n      - ', 1)[0]
        self.assertIn("github.event_name == 'push' && github.ref == 'refs/heads/main'", step)
        self.assertIn('working-directory: crates/fori', step)
        self.assertTrue(step.endswith(f'run: cargo check --locked {selection}'))

    def test_exactly_one_owner_for_each_selected_test_platform(self):
        # PR controls mirror tests. Only the single primary Linux job owns main controls.
        self.assertIn('os: &systems', TESTS)
        self.assertIn('os: *systems', CONTROLS)
        self.assertIn('if: &check github.event_name != \'workflow_dispatch\'', WORKFLOW)
        self.assertIn('    if: *check', TESTS)
        self.assertIn('runs-on: &platform', LINT)
        for block in (TESTS, CONTROLS):
            self.assertIn('runs-on: *platform', block)
            self.assertIn('name: *control-name', block)
            self.assertIn('run: *mutations', block)
            self.assertIn('- *publish-controls', block)
        for block in (LINT, TESTS, CONTROLS):
            self.assertIn('fail-fast: false', block)
            self.assertEqual(block.count('id: mutations'), 1)
        together = "github.event_name == 'schedule' || (github.event_name == 'push' && github.ref != 'refs/heads/main')"
        separate = "github.event_name == 'pull_request'"
        self.assertIn('if: ' + together, TESTS)
        self.assertIn('(' + together + ') && 80 || 45', TESTS)
        self.assertIn('if: ' + separate + '\n', CONTROLS)
        primary = ("github.event_name == 'push' && github.ref == 'refs/heads/main' &&\n"
                   "              (vars.FORI_LINUX_X64 && '[\"ubuntu-24.04\"]' || '[\"ubuntu-24.04-arm\"]')")
        self.assertIn(primary, TESTS)
        self.assertIn(primary, LINT)
        self.assertEqual(WORKFLOW.count('name: controls-${{ matrix.os }}'), 1)

    def test_main_oracle_and_controls_can_run_after_lint_failure_but_not_checkout_failure(self):
        main = "github.event_name == 'push' && github.ref == 'refs/heads/main'"
        self.assertIn('timeout-minutes: ${{ ' + main + ' && 55 || 20 }}', LINT)
        order = ['id: source', 'uses: actions/checkout@', 'persist-credentials: false', 'mode: lint',
                 'cargo clippy --locked --workspace --all-targets', 'test_control_jobs.py', 'id: oracle',
                 'if: ${{ !cancelled() && ' + main + " && steps.source.outcome == 'success' }}",
                 'uses: ./crates/fori/ci', "FORI_FUNCTIONAL_ONLY: 'true'", 'mode: oracle',
                 'id: mutations', 'name: &control-name Run bash crates/fori/ci/compare.sh controls',
                 "if: ${{ !cancelled() && steps.oracle.outcome == 'success' }}", 'timeout-minutes: 30',
                 'run: &mutations', '&publish-controls', "!cancelled() && steps.mutations.outputs.started == 'true'",
                 'timeout-minutes: 5', 'if-no-files-found: error', 'path: controls.txt']
        start = 0
        for marker in order:
            start = LINT.index(marker, start) + len(marker)
        self.assertNotIn('continue-on-error', LINT)
        self.assertNotIn('mode: oracle', TESTS + CONTROLS)
        self.assertEqual(WORKFLOW.count('mode: oracle'), 1)

    def test_control_or_upload_failure_does_not_skip_workspace_or_http(self):
        order = ['id: native', 'id: mutations', 'timeout-minutes: 30', 'run: *mutations',
                 '*publish-controls', 'id: workspace',
                 'timeout-minutes: 45', "!cancelled() && steps.native.outcome == 'success'",
                 'cargo test --locked --workspace --no-fail-fast',
                 "failure() && runner.os == 'Linux' && (steps.native.outcome != 'success' || steps.workspace.outcome == 'failure')",
                 'if: ${{ !cancelled() }}', 'cargo test --locked -p fori-net --features http']
        start = 0
        for marker in order:
            start = TESTS.index(marker, start) + len(marker)
        self.assertNotIn('continue-on-error', TESTS + CONTROLS)

    def run_controls(self, output, status, stale=None):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            ci = root / 'crates/fori/ci'
            ci.mkdir(parents=True)
            # Use the real summary and exit handling, not a mock that always passes.
            (ci / 'compare.sh').write_bytes((ROOT / 'crates/fori/ci/compare.sh').read_bytes())
            program = root / 'crates/fori/tests/compat/controls.py'
            program.parent.mkdir(parents=True)
            program.write_text(f'''import sys
assert sys.argv[1:] == ['--upstream', 'fixture git']
sys.stdout.write({output!r})
sys.exit({status})
''')
            log = root / 'controls.txt'
            if stale == 'file':
                log.write_text('old')
            if stale == 'link':
                log.symlink_to('missing')
            marker = root / 'output'
            summary = root / 'summary'
            env = dict(os.environ, FORI_GIT='fixture git', GITHUB_OUTPUT=str(marker),
                       GITHUB_STEP_SUMMARY=str(summary))
            result = subprocess.run(['bash', '-e', '-c', SCRIPT], cwd=root, env=env,
                                    text=True, capture_output=True)
            if stale:
                self.assertFalse(marker.exists())
                self.assertFalse(summary.exists())
                if stale == 'link':
                    self.assertTrue(log.is_symlink())
                    self.assertFalse((root / 'missing').exists())
                else:
                    self.assertEqual(log.read_text(), 'old')
            else:
                self.assertEqual(marker.read_text(), 'started=true\n')
                self.assertEqual(log.read_text(), output)
                self.assertIn('### Controls', summary.read_text())
            return result.returncode

    def test_publish_own_output_and_keep_failure_verdict(self):
        self.assertEqual(self.run_controls('complete\n', 0), 0)
        self.assertEqual(self.run_controls('partial\n', 7), 7)
        self.assertNotEqual(self.run_controls('', 0), 0)

    def test_do_not_use_or_publish_existing_control_output(self):
        for stale in ('file', 'link'):
            self.assertNotEqual(self.run_controls('complete\n', 0, stale), 0)
