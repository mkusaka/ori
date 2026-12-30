"""The config probe, lock close and final rename need distinct replay evidence."""
from collections import Counter
from contextlib import redirect_stdout
from io import StringIO
import json
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch
from zipfile import ZipFile

import clone_faults as clone
import clone_results
import io_delta


def log(count):
    config = '../copy/.git/config'
    group = [('close', config), ('write', config+'.lock'), ('close', config+'.lock'), ('rename', config)]
    ops = [('rename', '../copy/.git/refs/heads/main')] + group*count + [('write', '../copy/one')]
    counts = Counter()
    events = []
    for op, path in ops:
        counts[op] += 1
        events.append([op, counts[op], path])
    baseline = str(dict(counts))
    sites = io_delta.planned_sites('clone-local', events, baseline)
    yield 'clone-local sha1-files baseline '+baseline
    yield 'site targets clone-local '+json.dumps(events)
    yield f'site trials clone-local {len(sites)}'
    for writer, mode, site in sites:
        if count == 1 and '/config' in site:
            label = 'full' if mode == 'full disk' else 'once'
            yield f'verified clone tracking {writer} parent {label} {site}'
        yield f'verified site {writer} {mode} {site}'
    yield f'I/O writers 1 planned {len(sites)} passed {len(sites)} failures 0'


class Tracking(unittest.TestCase):
    def test_cannot_substitute_old_or_unverified_sites(self):
        before = list(log(2))
        after = list(log(1))
        for count, lines in ((2, before), (1, after)):
            passed, other = clone_results.review(lines, 'sha1-files', count)['clone-local']
            self.assertEqual((len(passed), other), (9*count, []))
            with self.assertRaisesRegex(ValueError, 'tracking schedule'):
                clone_results.review(lines, 'sha1-files', 3-count)
        i = next(i for i, line in enumerate(after) if line.startswith(clone_results.RECEIPT))
        for replacement in ([], [after[i]]*2, [after[i].replace('parent', 'child')], [after[i].replace('full', 'once')]):
            with self.assertRaisesRegex(ValueError, 'tracking receipt'):
                clone_results.review(after[:i]+replacement+after[i+1:], 'sha1-files', 1)
        # Preserve receipt order but move the first one past its ordinary verdict.
        with self.assertRaisesRegex(ValueError, 'tracking receipt'):
            clone_results.review(after[:i] + [after[i+1], after[i]] + after[i+2:], 'sha1-files', 1)
        after[i+1] = after[i+1].replace('verified site', 'FAIL')+' RuntimeError("fault")'
        after[-1] = 'I/O writers 1 planned 14 passed 13 failures 1'
        with self.assertRaisesRegex(ValueError, 'unverified'):
            clone_results.review(after, 'sha1-files', 1)

    def test_missing_formats_are_not_coverage(self):
        with TemporaryDirectory() as td:
            root = Path(td)
            with ZipFile(root/'writer-errors-ubuntu-24.04-arm-1.zip', 'w') as z:
                z.writestr('sha1-files.log', '\n'.join(log(1)))
            for platform in ('ubuntu-24.04-arm', 'macos-26'):
                with self.assertRaisesRegex(ValueError, 'missing'):
                    clone_results.inventory(root, platform, 1)

    def test_lost_and_new_keys_are_not_paired_by_position(self):
        key = 'sha1-files', 'clone-local'
        old = {key: ({('EIO', 'before')}, [])}
        new = {key: ({('EIO', 'after')}, [])}
        with (patch.object(sys, 'argv', ['clone_results', 'before', 'after', 'macos-26']),
              patch.object(clone_results, 'inventory', side_effect=[old, new]), redirect_stdout(StringIO()) as output):
            clone_results.main()
        self.assertIn('lost EIO before', output.getvalue())
        self.assertIn('new EIO after', output.getvalue())

    def test_distinguish_child_tracking_and_relocation(self):
        root = clone.STAGE
        events = []
        for admin, next_path in (('.git/', '.gitmodules'), ('.git/modules/sub/', '.git/modules/sub/config.lock')):
            config = root+admin+'config'
            events += [('rename', 1, root+admin+'refs/heads/main'), ('close', 1, config), ('write', 1, config+'.lock'),
                       ('close', 2, config+'.lock'), ('rename', 2, config), ('write', 2, root+next_path)]
        plan = clone.tracking('clone-claimed', events)
        self.assertEqual(Counter(plan.values()), {'parent': 4, 'child': 4})
        self.assertNotIn(events[-1], plan)
        with self.assertRaises(ValueError):
            clone.tracking('clone-claimed', events[6:]+events[:6])
        for i in range(len(events)):
            with self.assertRaises(ValueError):
                clone.tracking('clone-claimed', events[:i]+events[i+1:])
