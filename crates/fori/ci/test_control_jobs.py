"""Check control scheduling and exercise the actual workflow shell fragment."""
import os
from pathlib import Path
import subprocess
import tempfile
import textwrap
import unittest


ROOT = Path(__file__).resolve().parents[3]
WORKFLOW = (ROOT / '.github/workflows/fori.yml').read_text()
TESTS = WORKFLOW.split('\n  tests:\n')[1].split('\n  compat-linux-tools:')[0]
CONTROLS = WORKFLOW.split('\n  controls:\n')[1].split('\n  static-tools:')[0]
SCRIPT = textwrap.dedent(TESTS.split('run: &mutations |\n')[1].split('      - &publish-controls')[0])


class ControlJobs(unittest.TestCase):
    def test_exactly_one_owner_for_each_selected_test_platform(self):
        # The two jobs must expand the same OS list, including hosted PRs.
        self.assertIn('os: &systems', TESTS)
        self.assertIn('os: *systems', CONTROLS)
        self.assertIn('if: &check github.event_name != \'workflow_dispatch\'', WORKFLOW)
        self.assertIn('    if: *check', TESTS)
        for block in (TESTS, CONTROLS):
            self.assertIn('runs-on: *platform', block)
            self.assertIn('fail-fast: false', block)
            self.assertEqual(block.count('id: mutations'), 1)
        together = "github.event_name == 'schedule' || (github.event_name == 'push' && github.ref != 'refs/heads/main')"
        separate = "github.event_name == 'pull_request' || (github.event_name == 'push' && github.ref == 'refs/heads/main')"
        self.assertIn('if: ' + together, TESTS)
        self.assertIn('(' + together + ') && 80 || 45', TESTS)
        self.assertIn('if: ' + separate, CONTROLS)
        self.assertIn('run: *mutations', CONTROLS)
        self.assertIn('- *publish-controls', CONTROLS)
        self.assertEqual(WORKFLOW.count('name: controls-${{ matrix.os }}'), 1)

    def test_control_or_upload_failure_does_not_skip_workspace_or_http(self):
        order = ['id: native', 'id: mutations', 'timeout-minutes: 30', '&publish-controls',
                 "!cancelled() && steps.mutations.outputs.started == 'true'", 'timeout-minutes: 5',
                 'if-no-files-found: error', 'path: controls.txt', 'id: workspace',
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
