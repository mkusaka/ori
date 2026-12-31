"""Untimed controls for the upkeep samples used by the benchmark workflow."""
import contextlib
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

import upkeep_bench as upkeep


class UpkeepOutput(unittest.TestCase):
    def setUp(self):
        stack = contextlib.ExitStack()
        self.addCleanup(stack.close)
        tmp = stack.enter_context(tempfile.TemporaryDirectory())
        stack.enter_context(contextlib.chdir(tmp))
        stack.enter_context(patch.dict(os.environ))
        self.git = Path(os.getenv('FORI_GIT', 'git'))
        stack.enter_context(patch.object(upkeep.bench, 'A', self.git, create=True))
        upkeep.bench.environment(Path.cwd())

    def test_graph_must_be_written_complete_and_include_requested_filters(self):
        git = upkeep.bench.git
        git('init', '-q', '-b', 'main')
        Path('tracked').write_text('base\n')
        git('add', 'tracked')
        git('commit', '-qm', 'base')
        base = git('rev-parse', 'HEAD').strip()
        # Both absence and a valid graph of just the old history pass Git verify.
        git('commit-graph', 'verify')
        with self.assertRaisesRegex(ValueError, 'missing commit-graph'):
            upkeep.verify_graph([base], False)
        git('commit-graph', 'write', '--reachable', '--no-changed-paths')
        upkeep.verify_graph([base], False)
        with self.assertRaisesRegex(ValueError, 'changed-path'):
            upkeep.verify_graph([base], True)
        Path('tracked').write_text('next\n')
        git('commit', '-qam', 'next')
        expected = sorted(git('rev-list', '--all').splitlines())
        git('commit-graph', 'verify')
        with self.assertRaisesRegex(ValueError, 'reachable commits'):
            upkeep.verify_graph(expected, False)
        git('commit-graph', 'write', '--reachable', '--changed-paths')
        upkeep.verify_graph(expected, True)

    def test_checkpoint_is_not_success_until_replay_finishes(self):
        binary = str(Path(sys.executable).resolve())
        argv = ['upkeep_bench.py', '--size', 'small', '--upstream', binary,
                '--fori', binary, '--rss-limit', '2147483648']
        with patch.object(sys, 'argv', argv), patch.object(upkeep.bench, 'launcher'), \
                patch.object(upkeep, 'snapshot', return_value=lambda: None), \
                patch.object(upkeep.bench, 'machine', return_value={}), \
                patch.object(upkeep.bench, 'git', return_value=b'head\n'), \
                patch.object(upkeep.bench, 'run'), patch.object(upkeep.subprocess, 'run'), \
                patch.object(upkeep, 'verify_graph', side_effect=ValueError('missing graph')):
            with self.assertRaisesRegex(ValueError, 'missing graph'):
                upkeep.main()
        row, = json.loads(Path('samples.json').read_bytes())
        self.assertEqual(row['name'], 'small/gc')
        self.assertEqual(row['state'], 'unverified')
        self.assertNotIn('size_ok', row)
        self.assertNotIn('memory_ok', row)
