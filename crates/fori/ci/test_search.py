"""Check search job isolation with tiny retained comparison fixtures."""
from contextlib import redirect_stdout
from io import StringIO
import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

import search


class SearchPanels(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory(prefix='search reports ')
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.calls = []

    def panel(self, name, destination, *, fault=None):
        def compare(command, *, env, check):
            self.assertTrue(check)
            report = Path(command[command.index('--json') + 1])
            self.assertEqual(report.parent, Path(env['TMPDIR']))
            self.assertFalse(report.exists())
            self.assertEqual(command[2:9], ['--upstream', 'reference', '--fori', 'client', '--jobs', '2', '--keep'])
            self.calls.append(name)
            if name == 'all':
                self.assertEqual(command[-2:], ['--filter', r'^search\.'])
                self.assertNotIn('FORI_SEARCH_STRESS', env)
                self.assertEqual(env['FORI_SEARCH_PCRE'], '1')
                kinds = search.KINDS
                scenario = 'search.perl'
            else:
                self.assertEqual(command[-4:], ['--kinds', 'sha1-files', '--filter', rf'^search\.{name}-random$'])
                self.assertEqual(env['FORI_SEARCH_STRESS'], '1')
                kinds = ['sha1-files']
                scenario = f'search.{name}-random'
            rows = []
            for kind in kinds:
                case = report.parent / 'compat-fixture' / kind / scenario
                case.mkdir(parents=True)
                rows.append(dict(kind=kind, scenario=scenario, result='equal'))
                for side in ('upstream', 'candidate'):
                    for field in ('exit', 'stdout', 'stderr'):
                        data = b'wrong' if side == 'candidate' and field == fault else b'ok'
                        (case / f'1.{side}.{field}').write_bytes(data)
            if fault == 'duplicate':
                rows.append(rows[0])
            if fault == 'swap':
                rows[0]['scenario'] = 'search.blame-random'
            if fault == 'missing':
                rows.pop()
            if fault != 'crash':
                report.write_text(json.dumps(rows))
            if fault in ('crash', 'failed'):
                raise subprocess.CalledProcessError(1, command)

        argv = ['search.py', name, '--json', str(destination)]
        with patch.object(sys, 'argv', argv), patch.dict(os.environ, FORI_GIT='reference', FORI='client'), \
                patch.object(search.subprocess, 'run', compare), redirect_stdout(StringIO()):
            search.main()

    def test_failure_cannot_replace_another_panels_evidence(self):
        grep = self.root / 'grep-random.json'
        blame = self.root / 'blame-random.json'
        pcre = self.root / 'run.json'
        with patch.object(search, 'RANDOM', {'grep': 1, 'blame': 1}):
            with self.assertRaises(subprocess.CalledProcessError):
                self.panel('grep', grep, fault='failed')
            self.panel('blame', blame)
            self.panel('all', pcre)
        self.assertEqual(self.calls, ['grep', 'blame', 'all'])
        self.assertEqual(json.loads(grep.read_text()), [dict(kind='sha1-files', scenario='search.grep-random',
                                                           result='equal')])
        row, = json.loads(blame.read_text())
        self.assertEqual((row['scenario'], row['exact_steps'], row['stdout_bytes']), ('search.blame-random', 1, 2))
        self.assertEqual({r['kind'] for r in json.loads(pcre.read_text())}, search.KINDS)

    def test_missing_raw_report_is_not_replaced_with_stale_success(self):
        previous = self.root / 'run.json'
        previous.write_text('previous')
        path = self.root / 'random-grep/run.json'
        with self.assertRaises(subprocess.CalledProcessError):
            self.panel('grep', path, fault='crash')
        self.assertFalse(path.exists())
        with self.assertRaises(FileExistsError):
            self.panel('all', previous)
        self.assertEqual(previous.read_text(), 'previous')

    def test_random_checks_reject_wrong_selection_count_and_each_stream(self):
        self.assertEqual(search.RANDOM, {'grep': 300, 'blame': 200})
        for panel in search.RANDOM:
            with self.assertRaisesRegex(ValueError, f'expected {search.RANDOM[panel]}'):
                self.panel(panel, self.root / f'random-{panel}/run.json')
        with patch.object(search, 'RANDOM', {'grep': 1}):
            for fault in ('swap', 'duplicate', 'exit', 'stdout', 'stderr'):
                with self.subTest(fault=fault), self.assertRaises(ValueError):
                    self.panel('grep', self.root / fault, fault=fault)
        with self.assertRaisesRegex(ValueError, 'missing repository kind'):
            self.panel('all', self.root / 'all', fault='missing')

    def test_shared_build_keeps_separate_failure_gates_and_archive_names(self):
        workflow = (Path(__file__).resolve().parents[3] / '.github/workflows/fori-search.yml').read_text()
        random, rest = workflow.split('\n  random:', 1)[1].split('\n  middle:', 1)
        startup = rest.split('\n  startup:', 1)[1]
        self.assertEqual(random.count('uses: ./crates/fori/ci'), 1)
        self.assertNotIn('matrix:', random)
        self.assertIn("!cancelled() && steps.plain.outcome == 'success'", random)
        self.assertEqual(random.count('if: *built'), 3)
        self.assertIn("!cancelled() && steps.plain.outcome == 'success' && startsWith(github.ref_name,", startup)
        self.assertIn("!cancelled() && steps.pcre.outcome == 'success'", startup)
        for name in search.RANDOM:
            key = name.upper() + '_REPORT'
            self.assertIn(f'{key}: random-{name}/run.json', random)
            self.assertIn(f'name: random-{name}\n', random)
            self.assertIn('path: ${{ env.' + key + ' }}', random)
            self.assertIn(f'run: &{name} python3 crates/fori/ci/search.py {name} --json "${key}"', random)
            self.assertIn(f'{key}: {name}-random.json', startup)
            self.assertLess(startup.index(f'run: *{name}'), startup.index('id: pcre'))
