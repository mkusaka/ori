"""Exercise publication boundaries without kills, reductions or client builds."""
import os
from pathlib import Path
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[3]
SCRIPT = ROOT / 'crates/fori/ci/mixed_trial.sh'
WORKFLOW = (ROOT / '.github/workflows/fori-mixed.yml').read_text()
STUB = '''
import os
from pathlib import Path
import sys

prog = Path(__file__).name
args = sys.argv[1:]
clients = ['--upstream', 'git fixture', '--fori', 'candidate fixture']
kind = ['--kind', 'sha1-files']
kill = clients + kind + ['--seed', '3001']
mode = os.environ['MODE']
if args[-1] == '--controls':
    assert (prog, args[:-1]) in [('faults.py', kill), ('sequences.py', clients + kind)]
    Path('controls').touch()
    sys.exit(13 if mode == 'controls' else 0)
if prog == 'mixed_receipts.py':
    assert args == ['.', 'sha1-files', '3001']
    assert Path('run.log').read_text() == 'stdout\\nstderr\\n'
    Path('reviewed').touch()
    sys.exit(14 if mode == 'review' else 0)
if prog == 'mixed_jobs.py':
    assert args == kind + ['--seed', '60', '--count', '2']
    folder = Path('mixed-failures')
    folder.mkdir()
    for seed in (60, 61):
        Path(f'series-{seed}.log').write_text('' if mode == 'short' and seed == 61 else 'trial')
        if mode != 'missing' or seed != 61:
            (folder / f'sha1-files-{seed}.full.refs.jsonl.gz').write_text('history')
    if mode == 'failed':
        (folder / 'sha1-files-60.json').write_text('reduction')
else:
    assert prog == 'faults.py'
    assert args in (kill + ['--sample', '250'], clients + ['--effects', 'add', 'commit'])
if mode != 'empty':
    print('stdout')
    print('stderr', file=sys.stderr)
sys.exit(17 if mode == 'failed' else 0)
'''


class MixedTrial(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix='mixed trial ')
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        suite = self.root / 'test suite'
        suite.mkdir()
        for name in ('faults', 'sequences', 'mixed_jobs', 'mixed_receipts'):
            (suite / f'{name}.py').write_text(STUB)
        (self.root / 'peer').write_text('earlier')
        (self.root / 'run.log').symlink_to('peer')
        (self.root / 'series-60.log').symlink_to('peer')
        (self.root / 'mixed-failures').mkdir()
        (self.root / 'mixed-failures/old.json').touch()

    def trial(self, part, mode='ok', status=0, **extra):
        output = self.root / 'output'
        output.unlink(missing_ok=True)
        (self.root / 'controls').unlink(missing_ok=True)
        args = {'series': ['sha1-files', '60', '2'], 'kills': ['sha1-files'], 'effects': []}
        env = dict(os.environ, SUITE='test suite', FORI_GIT='git fixture', FORI='candidate fixture',
                   RUNNER_TEMP=str(self.root), GITHUB_OUTPUT=str(output), WRITERS='add commit', MODE=mode)
        env.update(extra)
        result = subprocess.run(['bash', SCRIPT, part, *args[part]], cwd=self.root, env=env,
                                capture_output=True, text=True, timeout=10)
        self.assertEqual(result.returncode, status, result.stderr + result.stdout)
        self.assertEqual((self.root / 'controls').exists(), part != 'effects')
        self.assertEqual((self.root / 'peer').read_text(), 'earlier')
        if not output.exists():
            return None
        line, = output.read_text().splitlines()
        self.assertTrue(line.startswith('dir='))
        folder = Path(line[4:])
        self.assertEqual(folder.parent, self.root)
        self.assertFalse((folder / 'mixed-failures/old.json').exists())
        self.assertEqual((folder / 'run.log').read_text(), '' if mode == 'empty' else 'stdout\nstderr\n')
        return folder

    def test_no_output_from_setup_or_control_failure(self):
        for part in ('series', 'kills'):
            self.assertIsNone(self.trial(part, 'controls', 13))
        self.assertIsNone(self.trial('effects', status=1, WRITERS=''))
        self.assertIsNone(self.trial('effects', status=1, RUNNER_TEMP='absent'))

    def test_invalid_series_ranges_stop_before_controls_or_publication(self):
        output = self.root / 'output'
        env = dict(os.environ, SUITE='test suite', FORI_GIT='git fixture', FORI='candidate fixture',
                   RUNNER_TEMP=str(self.root), GITHUB_OUTPUT=str(output), MODE='ok')
        for seed, count in [('08', '1'), ('-1', '2'), ('1+1', '2'), ('0', '0'), ('0', '61')]:
            result = subprocess.run(['bash', SCRIPT, 'series', 'sha1-files', seed, count],
                                    cwd=self.root, env=env, capture_output=True, timeout=10)
            self.assertEqual(result.returncode, 2, result.stderr)
            self.assertFalse((self.root / 'controls').exists())
            self.assertFalse(output.exists())

    def test_partial_logs_are_isolated_and_keep_the_trial_failure(self):
        for part in ('series', 'kills', 'effects'):
            folder = self.trial(part, 'failed', 17)
            self.assertFalse((folder / 'reviewed').exists())
            if part == 'series':
                self.assertEqual((folder / 'mixed-failures/sha1-files-60.json').read_text(), 'reduction')
            fresh = self.trial(part)
            self.assertNotEqual(folder, fresh)
            self.assertEqual((fresh / 'reviewed').exists(), part == 'kills')
        self.assertTrue((self.trial('kills', 'review', 14) / 'reviewed').exists())

    def test_zero_exit_requires_nonempty_logs_and_each_seed_history(self):
        for part in ('series', 'kills', 'effects'):
            self.assertIsNotNone(self.trial(part, 'empty', 1))
        for mode in ('short', 'missing'):
            self.assertIsNotNone(self.trial('series', mode, 1))

    def test_workflow_only_publishes_from_the_trial_directory(self):
        self.assertIn("if: &mixed-results ${{ !cancelled() && steps.trial.outputs.dir != '' }}", WORKFLOW)
        for role, start, end in [('kills', 'steps: &kill-steps', '  kills-arm:'),
                                 ('effects', '\n  effects:', '\n  io-linux-tools:'),
                                 ('series', '- &run-series', '\n  series-x64:')]:
            block = WORKFLOW.split(start, 1)[1].split(end, 1)[0]
            self.assertIn('id: trial', block)
            self.assertIn('run: bash crates/fori/ci/mixed_trial.sh ' + role, block)
            self.assertIn('if-no-files-found: error', block)
            if role != 'kills':
                self.assertIn('if: *mixed-results', block)
            if role == 'effects':
                self.assertIn('path: *mixed-log', block)
            else:
                self.assertIn('${{ steps.trial.outputs.dir }}/run.log', block)
            if role == 'series':
                for name in ('series-*.log', 'mixed-failures/'):
                    self.assertIn('${{ steps.trial.outputs.dir }}/' + name, block)
