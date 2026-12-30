"""Independent publication, retry and supplementary evidence in a saved GC log."""
from collections import Counter
from contextlib import redirect_stdout
from hashlib import sha256
from io import StringIO
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch
from zipfile import ZipFile

import gc_faults
import gc_results
import io_delta
import test_gc_faults
from test_io_delta import gc_log
from replay_io import receipts


KIND = 'sha1-reftable'


def log(kind=KIND, *, classify=False):
    events = test_gc_faults.Expiry.expiry_trace()[:-1]
    tmp, graph = '.git/objects/pack/tmp', '.git/objects/info/commit-graph.lock'
    events.extend(('write', n, tmp) for n in range(24, 27))
    for n in range(1, 4):
        events.extend([('fsync', n, tmp), ('close', n+19, tmp)])
    events.extend([('write', 27, tmp), ('write', 28, tmp), ('close', 23, tmp)])
    width = 40 if kind == KIND else 64
    events.extend(('link', n, '.git/objects/pack/pack-' + 'a'*width + suffix)
                  for n, suffix in enumerate(('.pack', '.keep', '.rev', '.idx'), 6))
    for n, directory, name in [(29, '.git/info/', 'refs'), (30, '.git/objects/info/', 'packs')]:
        events.extend([('write', n, directory+'tmp'), ('close', n-5, directory+'tmp'), ('rename', n-22, directory+name)])
    events.extend([('write', 31, graph), ('fsync', 4, graph), ('close', 26, graph), ('rename', 9, graph[:-5])])
    markers, _ = gc_log(kind)
    peers = {}
    for row in markers[1:37]:
        site, peer = row.removeprefix('GC recovery stops earlier than Git ').split(' Git ')
        peers[site] = peer.removesuffix(' full False')
    phases = gc_faults.phases(events)
    counts = dict(Counter(e[0] for e in events))
    lines = markers + [f'gc-full {kind} baseline {counts}', 'site targets gc-full ' + json.dumps(events),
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
                    if classify:
                        if full:
                            lines.append(disk + " after status 0 {'packs': 1, 'indexes': 1}")
                        lines.append(f'GC no Git counterpart, failed before publication {trial} status 128 retry 0 fsck clean')
                    else:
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
                    if classify and (n <= 28 or not full and n in (29, 30)):
                        if full:
                            lines.append(disk + " after status 0 {'packs': 1, 'indexes': 1}")
                        if 24 <= n <= 26:
                            label = 'GC draft retired'
                        else:
                            label = 'GC stopped before repack' if full else 'GC stopped earlier'
                        status = '128/0' if label == 'GC stopped earlier' else '128/128'
                        lines.append(f'{label} {trial} Git {peer} status {status} retry 0/0 fsck clean')
                        continue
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
    if classify:
        return lines + ["gc-full late retry counts {'classified': 67, 'verified': 5}",
                        'I/O writers 1 planned 189 passed 122 failures 0 classified 67']
    return lines + ["gc-full late retry counts {'verified': 30, 'failed': 42}",
                    'I/O writers 1 planned 189 passed 147 failures 42']


def classified_log(kind=KIND):
    lines = log(kind)
    for i, line in enumerate(lines):
        if line.endswith("RuntimeError('different')"):
            trial = line.split(' RuntimeError')[0].removeprefix('FAIL ')
            peer = lines[i-1].split(' Git ')[1].removesuffix(' full False')
            lines[i] = f'GC stopped earlier {trial} Git {peer} status 128/0 retry 0/0 fsck clean'
    lines[-2:] = ["gc-full late retry counts {'classified': 36, 'verified': 30, 'failed': 6}",
                  'I/O writers 1 planned 189 passed 147 failures 6 classified 36']
    return lines


class GCResults(unittest.TestCase):
    def test_complete_gc_classes_preserve_five_pairs_and_122_passes(self):
        for kind in (KIND, 'sha256-reftable'):
            lines = log(kind, classify=True)
            self.assertEqual(gc_results.review(lines, kind), (189, 5, 0, 67))
            pairs = {}
            _, sites, _ = io_delta.read_log(lines, kind, pairs=pairs)
            self.assertEqual(len(pairs), 5)
            self.assertEqual(Counter(sites.values()), {
                'passed': 122, io_delta.CLASSIFIED: 36, 'classified: GC stopped before repack': 16,
                'classified: GC draft retired': 9, 'classified: GC no Git counterpart, failed before publication': 6})
            with TemporaryDirectory() as tmp:
                path = Path(tmp) / 'shard.zip'
                with ZipFile(path, 'w') as z:
                    z.writestr(kind + '.log', '\n'.join(lines))
                counts = receipts(path, dict(shard=7, writers=kind + ' gc-full'))
                self.assertEqual((counts['passed'], counts['classified'], counts['failures']), (122, 67, 0))

    def test_zero_failures_with_classifications_is_not_a_clean_gc_panel(self):
        system = 'ubuntu-24.04-arm'
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            for shard, kind in enumerate((KIND, 'sha256-reftable')):
                with ZipFile(root / f'writer-errors-{system}-{shard}.zip', 'w') as z:
                    z.writestr(kind + '.log', '\n'.join(log(kind, classify=True)))
            with redirect_stdout(StringIO()) as output:
                self.assertFalse(gc_results.audit(root, system))
            self.assertEqual(output.getvalue().count('paired retries 5 ordinary failures 0 classified non-passes 67'), 2)

    def test_classification_requires_the_exact_fault_and_first_image(self):
        lines = log(classify=True)
        for prefix, old, new in [('GC stopped before repack ', '128/128', '128/0'),
                                 ('GC stopped before repack ', 'full disk', 'ENOSPC'),
                                 ('GC draft retired ', 'GC draft retired', 'GC stopped before repack'),
                                 ('GC draft retired ', "'write', 17,", "'write', 19,"),
                                 ('GC draft retired ', 'retry 0/0', 'retry 0/1'),
                                 ('GC no Git counterpart', 'status 128', 'status 0'),
                                 ('GC no Git counterpart', 'fsck clean', 'fsck skipped'),
                                 ('gc-full late retry counts', '67', '66'), ('I/O writers', '122', '189')]:
            i = next(i for i, line in enumerate(lines) if line.startswith(prefix))
            with self.subTest(old=old, new=new), self.assertRaises(ValueError):
                gc_results.review(lines[:i] + [lines[i].replace(old, new)] + lines[i+1:], KIND)
        i = next(i for i, line in enumerate(lines) if line.startswith('GC no Git counterpart'))
        for start, extra in [(i-3, []), (i-2, []), (i-1, []), (i, []), (i, [lines[i], lines[i]]),
                             (i, ['late counterpart gc-full bad', lines[i]]),
                             (i, ['PASS retry state gc-full bad', lines[i]])]:
            with self.assertRaises(ValueError):
                io_delta.read_log(lines[:start] + extra + lines[start+1:], KIND)

    def test_recovery_does_not_erase_ordinary_negatives(self):
        self.assertEqual(gc_results.review(log(), KIND), (189, 30, 42, 0))

    def test_classified_stops_never_increase_passes_or_paired_retries(self):
        for kind in (KIND, 'sha256-reftable'):
            lines = classified_log(kind)
            self.assertEqual(gc_results.review(lines, kind), (189, 30, 6, 36))
            pairs = {}
            _, sites, _ = io_delta.read_log(lines, kind, pairs=pairs)
            self.assertEqual(len(pairs), 30)
            self.assertEqual(Counter(sites.values()), {'passed': 147,
                                                     io_delta.CLASSIFIED: 36, 'failure: no equivalent Git fault': 6})
            with TemporaryDirectory() as tmp:
                path = Path(tmp)/'shard.zip'
                with ZipFile(path, 'w') as z:
                    z.writestr(kind + '.log', '\n'.join(lines))
                counts = receipts(path, dict(shard=7, writers=kind + ' gc-full'))
                self.assertEqual((counts['passed'], counts['failures'], counts['classified']), (147, 6, 36))
                with ZipFile(path, 'w') as z:
                    z.writestr(kind + '.log', '\n'.join(lines).replace('status 128/0', 'status 0/0', 1))
                with self.assertRaisesRegex(ValueError, 'classified GC'):
                    receipts(path, dict(shard=7, writers=kind + ' gc-full'))

    def test_classified_stops_require_exact_peer_prefix_and_recovery(self):
        lines = classified_log()
        i = next(i for i, line in enumerate(lines) if line.startswith('GC stopped earlier '))
        for row, old, new in [(i, 'status 128/0', 'status 0/128'), (i, 'retry 0/0', 'retry 0/1'),
                              (i, 'fsck clean', 'fsck skipped'), (i, 'ENOSPC', 'full disk'),
                              (i, "'write', 5,", "'write', 6,"), (i-1, 'full False', 'full True'),
                              (i-2, 'prefix', 'missing'), (1, 'stops earlier', 'late'),
                              (-2, "'classified': 36", "'classified': 35"), (-2, "'failed': 6", "'failed': 42"),
                              (-1, 'classified 36', ''), (-1, 'passed 147', 'passed 183')]:
            changed = lines.copy()
            changed[row] = changed[row].replace(old, new)
            self.assertNotEqual(lines, changed)
            with self.subTest(row=row, old=old), self.assertRaises(ValueError):
                gc_results.review(changed, KIND)
        for replacement in ([], [lines[i]]*2, [lines[i+3]], ['PASS retry state gc-full bad', lines[i]]):
            with self.assertRaises(ValueError):
                gc_results.review(lines[:i] + replacement + lines[i+1:], KIND)

    def test_gc_stop_counts_cannot_replace_a_classified_site_with_an_ordinary_failure(self):
        lines = classified_log()
        i = next(i for i, row in enumerate(lines) if row.startswith('GC stopped earlier '))
        lines[i] = log()[i]
        lines[-2] = "gc-full late retry counts {'verified': 30, 'failed': 7, 'classified': 35}"
        lines[-1] = 'I/O writers 1 planned 189 passed 147 failures 7 classified 35'
        with self.assertRaises(ValueError):
            io_delta.read_log(lines, KIND)

    def test_two_complete_supplements_cannot_clear_ordinary_failures(self):
        system = 'ubuntu-24.04-arm'
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            for shard, kind in enumerate((KIND, 'sha256-reftable')):
                with ZipFile(root / f'writer-errors-{system}-{shard}.zip', 'w') as z:
                    z.writestr(kind + '.log', '\n'.join(log(kind)))
                with redirect_stdout(StringIO()) as output:
                    self.assertFalse(gc_results.audit(root, system))
                text = output.getvalue()
                self.assertEqual(text.count('prefixes 189 paired retries 30 ordinary failures 42'), shard + 1)
                self.assertEqual(text.count('missing GC log'), 1 - shard)

    def test_targets_and_all_receipts_can_agree_on_the_wrong_publication(self):
        lines = log()
        for source, replacement in [('.keep', '.other'), ('.rev', '.idx2'),
                                    ('a'*40+'.idx', 'b'*40+'.idx'), ('a'*40, 'a'*64),
                                    ('a'*40, 'x'*40), ('.git/objects/info/commit-graph', '.git/graph'),
                                    ('.git/objects/info/packs', '.git/objects/info/other')]:
            changed = [line.replace(source, replacement) for line in lines]
            with self.subTest(source=source):
                self.assertNotEqual(changed, lines)
                self.assertEqual(len(io_delta.read_log(changed, KIND)[1]), 189)
                with self.assertRaisesRegex(ValueError, 'wrong GC (storage|pack)'):
                    gc_results.review(changed, KIND)

    def test_all_pack_close_and_sync_positions_are_fixed(self):
        events = [tuple(e) for e in json.loads(next(line[len(gc_results.TARGETS):] for line in log()
                                                    if line.startswith(gc_results.TARGETS)))]
        gc_results.storage_targets(events, KIND)
        for i in range(len(events)-26, len(events)):
            with self.subTest(event=events[i]):
                op, n, path = events[i]
                changed = events[:i] + [(op, n, path+'.other')] + events[i+1:]
                with self.assertRaises(ValueError):
                    gc_results.storage_targets(changed, KIND)
                if i+1 < len(events):
                    swapped = events[:i] + [events[i+1], events[i]] + events[i+2:]
                    with self.assertRaises(ValueError):
                        gc_results.storage_targets(swapped, KIND)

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


class SavedGC(unittest.TestCase):
    head = 'c'*40
    platform = 'ubuntu-24.04-arm'

    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.directory = Path(tmp.name)/'123'
        self.directory.mkdir()
        self.jobs, self.artifacts = [], []
        for n, kind in enumerate((KIND, 'sha256-reftable')):
            name = f'writer-errors-{self.platform}-{n}'
            path = self.directory/(name+'.zip')
            with ZipFile(path, 'w') as archive:
                archive.writestr(kind+'.log', '\n'.join(log(kind)))
            source = dict(id=123, head_sha=self.head, head_branch='fori-ci/mixed-io-test')
            self.artifacts.append(dict(name=name, id=100+n, workflow_run=source,
                                       size_in_bytes=path.stat().st_size,
                                       digest='sha256:'+sha256(path.read_bytes()).hexdigest()))
            steps = [dict(name='Restore interposable clients and install runtime dependencies', conclusion='success'),
                     dict(name='Trial '+name, conclusion='failure'), dict(name='Publish '+name, conclusion='success')]
            self.jobs.append(dict(name=f'writer errors {self.platform} {n}', id=200+n, run_id=123, runner_id=1,
                                  status='completed', conclusion='failure', steps=steps, run_attempt=1,
                                  workflow_name='fori mixed', head_branch=source['head_branch'], head_sha=self.head))

    def save(self):
        for key, rows in [('jobs', self.jobs), ('artifacts', self.artifacts)]:
            (self.directory/(key+'.json')).write_text(json.dumps({key: rows, 'total_count': len(rows)}))

    def audit(self):
        self.save()
        with redirect_stdout(StringIO()) as output:
            self.assertFalse(gc_results.audit(self.directory, self.platform, self.head))
        return output.getvalue()

    def test_complete_failed_trials_are_reviewed_not_credited(self):
        text = self.audit()
        self.assertEqual(text.count('prefixes 189 paired retries 30 ordinary failures 42'), 2)
        for kind in (KIND, 'sha256-reftable'):
            for n in (20, 21):
                for mode in ('EIO', 'ENOSPC'):
                    self.assertEqual(text.count(f'{kind} pack close {n} {mode} prefix=True passed'), 1)
        for i in range(2):
            self.assertIn(f'job={200+i} artifact={100+i} trial=failure', text)
        with self.assertRaisesRegex(ValueError, 'run or head'):
            gc_results.audit(self.directory, self.platform, 'd'*40)
        for job in self.jobs:
            job['run_attempt'] = 2
        with self.assertRaisesRegex(ValueError, 'original attempt'):
            self.audit()

    def test_incomplete_or_misassigned_trial_does_not_hide_other_hash(self):
        job, artifact = self.jobs[0], self.artifacts[0]
        steps = job['steps']
        for target, change in [(job, dict(status='in_progress')), (job, dict(conclusion='cancelled')),
                               (job, dict(conclusion='success')), (job, dict(runner_id=0)),
                               (job, dict(workflow_name='other')), (job, dict(head_branch='fori-ci/mixed-io-other')),
                               (job, dict(steps=[steps[1], steps[0], steps[2]])),
                               (job, dict(steps=steps[1:])), (artifact, dict(size_in_bytes=1)),
                               (artifact, dict(digest='sha256:'+'f'*64)),
                               *((s, dict(conclusion='skipped')) for s in steps)]:
            with self.subTest(change=change), patch.dict(target, change):
                text = self.audit()
                self.assertIn('sha1-reftable incomplete:', text)
                self.assertIn('sha256-reftable prefixes 189', text)

    def test_mac_shards_require_the_planned_peer_not_just_the_log_name(self):
        self.platform = 'macos-26'
        for i, (shard, peer) in enumerate(((8, 1), (9, 15))):
            job, artifact = self.jobs[i], self.artifacts[i]
            old = artifact['name']
            name = f'writer-errors-macos-26-{shard}'
            artifact['name'] = name
            (self.directory/(old+'.zip')).rename(self.directory/(name+'.zip'))
            job['name'] = f'writer errors macos-26 {shard} and {peer}'
            for step in job['steps']:
                step['name'] = step['name'].replace(old, name)
        self.assertEqual(self.audit().count('prefixes 189'), 2)
        self.jobs[0]['name'] = 'writer errors macos-26 8 and 2'
        self.assertIn('wrong GC assignment: expected writer errors macos-26 8 and 1', self.audit())

    def test_read_verified_stream_not_replacement_path(self):
        first = self.directory/(self.artifacts[0]['name']+'.zip')
        original = gc_results.ZipFile

        def replace(stream):
            if not first.with_suffix('.old').exists():
                first.rename(first.with_suffix('.old'))
                first.write_bytes(b'not an archive')
            return original(stream)

        with patch.object(gc_results, 'ZipFile', side_effect=replace):
            self.assertEqual(self.audit().count('prefixes 189'), 2)
        self.assertIn('digest mismatch', self.audit())
