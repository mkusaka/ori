"""Independent publication, retry and supplementary evidence in a saved GC log."""
from collections import Counter
from contextlib import redirect_stdout
from io import StringIO
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from zipfile import ZipFile

import gc_faults
import gc_results
import io_delta
import test_gc_faults
from test_io_delta import gc_log


KIND = 'sha1-reftable'


def log():
    events = test_gc_faults.Expiry.expiry_trace()[:-1]
    tmp, graph = '.git/objects/pack/tmp', '.git/objects/info/commit-graph.lock'
    events.extend(('write', n, tmp) for n in range(24, 27))
    for n in range(1, 4):
        events.extend([('fsync', n, tmp), ('close', n+19, tmp)])
    events.extend([('write', 27, tmp), ('write', 28, tmp), ('close', 23, tmp)])
    events.extend(('link', n, '.git/objects/pack/pack-' + 'a'*40 + suffix)
                  for n, suffix in enumerate(('.pack', '.keep', '.rev', '.idx'), 6))
    for n, directory, name in [(29, '.git/info/', 'refs'), (30, '.git/objects/info/', 'packs')]:
        events.extend([('write', n, directory+'tmp'), ('close', n-5, directory+'tmp'), ('rename', n-22, directory+name)])
    events.extend([('write', 31, graph), ('fsync', 4, graph), ('close', 26, graph), ('rename', 9, graph[:-5])])
    markers, _ = gc_log(KIND)
    peers = {}
    for row in markers[1:37]:
        site, peer = row.removeprefix('GC recovery stops earlier than Git ').split(' Git ')
        peers[site] = peer.removesuffix(' full False')
    phases = gc_faults.phases(events)
    counts = dict(Counter(e[0] for e in events))
    lines = markers + [f'gc-full {KIND} baseline {counts}', 'site targets gc-full ' + json.dumps(events),
                       'site trials gc-full 189']
    for mode, error in [('full disk', 28), ('single', 0)]:
        full = mode == 'full disk'
        for event, (phase, ranges) in phases.items():
            op, n, path = event
            if full and op != 'write':
                continue
            for label, code in ([(mode, error)] if full else [('ENOSPC', 28), ('EIO', 5)]):
                site = repr((*event, code))
                disk = 'full disk gc-full fori ' + site
                if full:
                    packs = int(n >= 29)
                    lines.append(f"{disk} before status 128 {{'packs': {packs}, 'indexes': {packs}}}")
                lines.append(f'verified GC expiry prefix {phase} {ranges} {site}')
                trial = f'gc-full {label} {site}'
                if op == 'write' and n in (27, 28):
                    lines.append(f"FAIL {trial} RuntimeError(('no equivalent Git fault', 'gc-full', {site}))")
                    continue
                if op == 'write' and n >= 8:
                    if n in (24, 25, 26):
                        ordinal, suffix = {24: (17, 'pack'), 25: (21, 'rev'), 26: (19, 'idx')}[n]
                        peer = repr(('write', ordinal, tmp+'_'+suffix+'_#', code))
                    elif n == 31:
                        peer = repr(('write', 27, path, code))
                    else:
                        peer = peers[site]
                    pair = f'gc-full {site} Git {peer} full {full}'
                    lines.append('late counterpart ' + pair)
                    if site in peers and not full:
                        lines.append(f"FAIL {trial} RuntimeError('different')")
                        continue
                if op == 'write':
                    lines.append('PASS retry state gc-full ' + site)
                    if n >= 8:
                        lines.append('verified late Git retry ' + pair)
                if full:
                    lines.append(disk + " after status 0 {'packs': 1, 'indexes': 1}")
                lines.append('verified site ' + trial)
    return lines + ["gc-full late retry counts {'verified': 30, 'failed': 42}",
                    'I/O writers 1 planned 189 passed 147 failures 42']


class GCResults(unittest.TestCase):
    def test_recovery_does_not_erase_ordinary_negatives(self):
        self.assertEqual(gc_results.review(log(), KIND), (189, 30, 42))

    def test_two_complete_supplements_cannot_clear_ordinary_failures(self):
        system = 'ubuntu-24.04-arm'
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            for shard, kind in enumerate((KIND, 'sha256-reftable')):
                with ZipFile(root / f'writer-errors-{system}-{shard}.zip', 'w') as z:
                    z.writestr(kind + '.log', '\n'.join(log()).replace(KIND, kind))
                with redirect_stdout(StringIO()) as output:
                    self.assertFalse(gc_results.audit(root, system))
                text = output.getvalue()
                self.assertEqual(text.count('prefixes 189 paired retries 30 ordinary failures 42'), shard + 1)
                self.assertEqual(text.count('missing GC log'), 1 - shard)

    def test_same_summary_and_matching_pair_are_insufficient(self):
        lines = log()
        for source, replacement in [("Git ('write', 27,", "Git ('write', 23,"),
                                    ("Git ('write', 23, '.git/info/refs_#'", "Git ('write', 24, '.git/info/refs_#'"),
                                    ('tmp_rev_#', 'tmp_idx_#'), ('prefix idle', 'prefix append'),
                                    ('((1, 4), (5, 7))', '((1, 4), (5, 6))'),
                                    ('before status 128', 'before status 0'), ('after status 0', 'after status 1'),
                                    ("'packs': 0, 'indexes': 0", "'packs': 1, 'indexes': 0")]:
            changed = [line.replace(source, replacement) for line in lines]
            with self.subTest(source=source):
                self.assertEqual(len(io_delta.read_log(changed, KIND)[1]), 189)
                with self.assertRaisesRegex(ValueError, 'counterpart|publication'):
                    gc_results.review(changed, KIND)

    def test_failed_comparison_needs_its_actual_counterpart(self):
        lines = log()
        i = next(i for i, row in enumerate(lines) if row.startswith("late counterpart gc-full ('write', 29,")
                 and row.endswith('full False'))
        for altered in ([], [lines[i].replace('write\', 23,', 'write\', 24,')],
                        [lines[i].replace('False', 'True')], [lines[i].replace('refs_#', 'packs_#')]):
            changed = lines[:i] + altered + lines[i+1:]
            self.assertEqual(len(io_delta.read_log(changed, KIND)[1]), 189)
            with self.assertRaisesRegex(ValueError, 'publication'):
                gc_results.review(changed, KIND)

    def test_private_write_and_retry_totals_are_not_inferred_from_summary(self):
        lines = log()
        for old, new in [('no equivalent Git fault', 'different'), ("'failed': 42", "'failed': 1"),
                         ('PASS retry state gc-full', 'missing retry'), ('gc-full late retry counts', 'missing counts')]:
            with self.subTest(old=old), self.assertRaisesRegex(ValueError, 'counterpart|counts|publication|incomplete'):
                gc_results.review([row.replace(old, new) for row in lines], KIND)

    def test_missing_draft_closes_are_separate_from_late_write_failures(self):
        lines = []
        for line in log():
            if any(f"('close', {n}, '.git/objects/pack/tmp'" in line for n in (20, 21)):
                if line.startswith('verified GC expiry prefix'):
                    continue
                if line.startswith('verified site '):
                    line = line.replace('verified site ', 'FAIL ') + " RuntimeError(('invalid GC draft record',))"
            lines.append(line.replace('passed 147 failures 42', 'passed 143 failures 46'))
        with self.assertRaisesRegex(ValueError, '4/189 incomplete; reported late counts 30 verified, 42 failed') as error:
            gc_results.review(lines, KIND)
        self.assertEqual(str(error.exception).count('invalid GC draft record'), 4)
        for n in (20, 21):
            for mode in ('EIO', 'ENOSPC'):
                self.assertIn(f"{mode} ('close', {n},", str(error.exception))

    def test_missing_repeated_or_displaced_prefix(self):
        lines = log()
        i = next(i for i, line in enumerate(lines) if line.startswith('verified GC expiry prefix'))
        for first in ([], [lines[i]]*2, [lines[i].replace('write', 'rename')]):
            with self.assertRaisesRegex(ValueError, 'publication'):
                gc_results.review(lines[:i] + first + lines[i+1:], KIND)
