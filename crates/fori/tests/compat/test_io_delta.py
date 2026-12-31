"""Small controls for comparing writer faults, including legacy failure-only logs."""
from contextlib import redirect_stdout
from io import StringIO
import json
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch
from tempfile import TemporaryDirectory
import unittest
from zipfile import ZIP_DEFLATED, ZipFile

from io_delta import changes, load, lost_found_transition, main, read_log, writer_plan
from mixed_jobs import KINDS, SYSTEMS
from test_durability_results import sample as durability_sample
from writers import IO_WRITERS
import io_errors


KIND = 'sha1-files'
BASE = 'add sha1-files baseline {\'write\': 1}'
SITE = "add ENOSPC ('write', 1, '.git/index.lock', 28)"
FAIL = f"FAIL {SITE} RuntimeError(('Git retry succeeded', ('retry', 128)))"
PASS = 'verified site ' + SITE
RED = 'I/O writers 1 planned 1 passed 0 failures 1'
GREEN = 'I/O writers 1 planned 1 passed 1 failures 0'


def archive(root, lines, platform='ubuntu-24.04-arm', shard=0):
    root.mkdir(exist_ok=True)
    with ZipFile(root / f'writer-errors-{platform}-{shard}.zip', 'w') as z:
        z.writestr(KIND + '.log', '\n'.join(lines))


ARM = 'ubuntu-24.04-arm'


def receipts(writer='add', path='.git/index.lock'):
    lines = [BASE, 'site targets add [["write",1,".git/index.lock"]]', 'site trials add 3',
             PASS.replace('ENOSPC', 'full disk'), PASS, PASS.replace('ENOSPC', 'EIO').replace('28)', '5)'),
             'I/O writers 1 planned 3 passed 3 failures 0']
    return [line.replace('add', writer).replace('.git/index.lock', path) for line in lines]


def gc_log(kind):
    lock = '.git/reftable/tables.list.lock'
    paths = ([lock] * 7 + ['.git/reftable/tmp', lock, lock, lock] * 4
             + ['.git/objects/pack/tmp'] * 5 + ['.git/info/tmp', '.git/objects/info/tmp'])
    targets = [('write', n, path) for n, path in enumerate(paths, 1)]
    lines = [f"gc-full {kind} baseline {{'write': 30}}", 'site targets gc-full ' + json.dumps(targets),
             'site trials gc-full 90']
    markers = ['PASS Git server writes existing 4 forced 4']
    tables = {8: '0x000000000006-0x000000000006', 12: '0x000000000005-0x000000000006',
              16: '0x000000000007-0x000000000007', 20: '0x000000000005-0x000000000007'}
    peers = dict(zip(range(8, 24), (5, 7, 7, 7, 8, 10, 10, 10, 11, 13, 13, 13, 14, 16, 16, 16)))
    peers.update({29: 23, 30: 25})
    outputs = {29: '.git/info/refs_#', 30: '.git/objects/info/packs_#'}
    for n, ordinal in peers.items():
        target = f'.git/reftable/{tables[n]}-#.temp' if n in tables else outputs.get(n, lock)
        for error in (5, 28):
            site = (*targets[n-1], error)
            peer = ('write', ordinal, target, error)
            markers.append(f'GC recovery stops earlier than Git {site} Git {peer} full False')
    for n in (27, 28):
        for error, full in ((5, False), (28, False), (28, True)):
            site = (*targets[n-1], error)
            markers.append(f'GC recovery no Git counterpart, recovery verified {site} full {full}')
    for full in (True, False):
        for op, n, path in targets:
            for error, mode in ([(28, 'full disk')] if full else [(28, 'ENOSPC'), (5, 'EIO')]):
                site = (op, n, path, error)
                if n == 8 and mode == 'EIO':
                    lines.append(f"FAIL gc-full EIO {site} RuntimeError('retry differs from uninterrupted run')")
                else:
                    lines.append(f'verified site gc-full {mode} {site}')
    markers.append('GC recovery counts stops 36 private 6')
    return markers, lines + ['I/O writers 1 planned 90 passed 89 failures 1']


def driver_log(kind, *, classify=False):
    lock = '.git/reftable/tables.list.lock'
    paths = ['driver-output'] * 16 + ['.git/reftable/tmp', lock, lock]
    events = [('write', n, path) for n, path in enumerate(paths, 1)]
    lines = [f"merge-driver {kind} baseline {{'write': 19}}", 'site targets merge-driver ' + json.dumps(events),
             'site trials merge-driver 57']
    markers = []
    for op, n, path in events:
        site = (op, n, path, 28)
        if n <= 16:
            lines.append(f'verified site merge-driver full disk {site}')
        else:
            peer = (op, 16, '.git/reftable/0x000000000001-0x00000000000b-#.temp', 28) if n == 17 else (op, 19, lock, 28)
            markers.append(f'Driver recovery preserved output {site} Git {peer} full True')
            if classify:
                lines.append(f"full disk merge-driver fori {site} before status 128 {{'HEAD': '1234567890'}}")
                lines.append(f"failed first-state check ('lost clean merge preimage', {site}, 'changed')")
                lines.append(f"full disk merge-driver Git {peer} before status 128 {{'HEAD': '1234567890'}}")
                lines.append(f'persistent ENOSPC merge-driver {site} Git {peer} status 128/128 retry 2/2 preserved output')
            else:
                lines.append(f"FAIL merge-driver full disk {site} RuntimeError('retry differs from uninterrupted run')")
    for event in events:
        for mode, error in [('ENOSPC', 28), ('EIO', 5)]:
            lines.append(f'verified site merge-driver {mode} {event + (error,)}')
    if classify:
        lines += ["merge-driver late retry counts {'classified': 3}",
                  'I/O writers 1 planned 57 passed 54 failures 0 classified 3']
    else:
        lines.append('I/O writers 1 planned 57 passed 54 failures 3')
    return markers + ['Driver recovery counts preserved 3'], lines


def filter_log(kind, platform):
    from retry_tables import filter_schedule
    from io_delta import FILTER_TIPS

    trace = filter_schedule()
    lines = [f"filter-branch {kind} baseline {{'write': 12, 'close': 10, 'link': 3, 'rename': 2}}",
             'site targets filter-branch ' + json.dumps(list(trace)), 'site trials filter-branch 66']
    new, old = FILTER_TIPS[kind]
    head = {'HEAD': new[:10]}
    peers = {('rename', 2): 5, ('close', 1): 1}
    if platform == 'macos-26':
        peers.update({('close', 7): 7, ('close', 8): 9})
        write = 13
    else:
        peers.update({('close', 7): 23, ('close', 8): 25})
        write = 17
    for mode, error in [('full disk', 28), ('ordinary', None)]:
        for (op, n, path), phase in trace.items():
            if error and op != 'write':
                continue
            for label, errno in ([(mode, error)] if error else [('ENOSPC', 28), ('EIO', 5)]):
                site = op, n, path, errno
                if error:
                    lines.append(f'full disk filter-branch fori {site} before status 128 {head}')
                if phase == 'rewrite':
                    lines += [f'verified filter unchanged before retry {site}', f'PASS retry state filter-branch {site}']
                    if error:
                        lines.append(f'full disk filter-branch fori {site} after status 0 {head}')
                    lines.append(f'verified site filter-branch {label} {site}')
                    continue
                lines.append(f'verified filter pair before retry {phase} {site} {new} {old}')
                if error:
                    lines.append(f'full disk filter-branch fori {site} after status 1 {head}')
                ordinal = write if op == 'write' and n >= 9 else peers.get((op, n))
                title = 'filter-branch published with its backup'
                if ordinal:
                    peer = op, ordinal, path, errno
                    if error:
                        lines += [f'full disk filter-branch Git {peer} before status 1 {head}',
                                  f'full disk filter-branch Git {peer} after status 0 {head}']
                    lines.append(f'{title} {label} {site} Git {peer} status 128/1 retry 1/0 recovery 0 fsck clean')
                else:
                    lines.append(f'{title}, no Git counterpart {label} {site} status 128 retry 1 recovery 0 fsck clean')
    return lines + ['I/O writers 1 planned 66 passed 33 failures 0 classified 33']


class FilterRecovery(unittest.TestCase):
    def test_platform_and_hash_bound_even_when_summary_balances(self):
        from replay_io import receipts as replay

        for kind in ('sha1-reftable', 'sha256-reftable'):
            for system in SYSTEMS:
                lines = filter_log(kind, system)
                pairs = {}
                _, sites, other = read_log(lines, kind, platform=system, require_filter=True, pairs=pairs)
                self.assertFalse(pairs or other)
                for suffix, count in [('passed', 33), ('Git retry succeeded', 24), ('pending compaction', 7),
                                      ('already compact', 2)]:
                    self.assertEqual(sum(value.endswith(suffix) for value in sites.values()), count)
                with TemporaryDirectory() as tmp:
                    path = Path(tmp)/f'writer-errors-{system}-12.zip'
                    with ZipFile(path, 'w') as archive:
                        archive.writestr(kind + '.log', '\n'.join(lines))
                    row = dict(shard=12, writers=kind + ' filter-branch', os=system)
                    counts = replay(path, row)
                    self.assertEqual((counts['passed'], counts['classified'], counts['failures']), (33, 33, 0))
                    self.assertFalse(load(Path(tmp))[2])
                    wrong = ARM if system == 'macos-26' else 'macos-26'
                    with self.assertRaisesRegex(ValueError, 'filter recovery'):
                        replay(path, dict(row, os=wrong))
                    path.rename(Path(tmp)/f'writer-errors-{wrong}-12.zip')
                    self.assertIn('filter recovery', load(Path(tmp))[2][0][-1])
                with self.assertRaises(ValueError):
                    read_log(lines, kind)
                with self.assertRaises(ValueError):
                    read_log([s.replace(kind, 'sha1-files') for s in lines], 'sha1-files', platform=system)

    def test_each_image_retry_and_verdict_is_required_once_in_order(self):
        kind = 'sha1-reftable'
        lines = filter_log(kind, ARM)
        for i in range(3, len(lines) - 1):
            for replacement in ([], [lines[i]] * 2, [lines[i + 1], lines[i]]):
                skip = 2 if replacement and replacement[0] != lines[i] else 1
                with self.subTest(index=i), self.assertRaises(ValueError):
                    read_log(lines[:i] + replacement + lines[i+skip:], kind, platform=ARM)

    def test_wrong_peers_tips_phases_and_success_claims_are_not_evidence(self):
        kind = 'sha256-reftable'
        lines = filter_log(kind, ARM)
        for old, new in [('status 128/1', 'status 128/0'), ('retry 1/0', 'retry 0/0'),
                         ('recovery 0', 'recovery 1'), ('fsck clean', 'fsck failed'), ('guard', 'compact'),
                         ('5c9acbfa97', 'aaaaaaaaaa'), ('842cc351fd', 'bbbbbbbbbb'),
                         ("Git ('close', 25", "Git ('close', 23"), ("Git ('rename', 5", "Git ('rename', 2"),
                         ('no Git counterpart', 'Git counterpart'), ('passed 33', 'passed 66'),
                         ('after status 1', 'after status 0')]:
            changed = [line.replace(old, new) for line in lines]
            self.assertNotEqual(lines, changed)
            with self.subTest(old=old), self.assertRaises(ValueError):
                read_log(changed, kind, platform=ARM)
        for extra in ["filter-branch late retry counts {'verified': 1}", 'late counterpart filter-branch',
                      'PASS retry state filter-branch unexpected']:
            with self.assertRaises(ValueError):
                read_log(lines[:-1] + [extra, lines[-1]], kind, platform=ARM)

    def test_driver_and_filter_classifications_do_not_hide_a_failure_or_turn_green(self):
        from replay_io import receipts as replay

        kind = 'sha1-reftable'
        markers, ordinary = driver_log(kind, classify=True)
        lines = markers + ordinary[:-1] + filter_log(kind, ARM)[:-1]
        lines.append('I/O writers 2 planned 123 passed 87 failures 0 classified 36')
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            path = root / f'writer-errors-{ARM}-4.zip'
            row = dict(os=ARM, shard=4, writers=kind + ' merge-driver filter-branch')
            with ZipFile(path, 'w') as archive:
                archive.writestr(kind + '.log', '\n'.join(lines))
                archive.writestr('durability.log', durability_sample(row['shard']))
            totals = replay(path, row)
            self.assertEqual((totals['planned'], totals['passed'], totals['classified']), (123, 87, 36))
            plan = {(path.name, kind): {'merge-driver', 'filter-branch'}}
            args = ['io_delta', str(root), str(root), '--require-plan', ARM, '--require-filter-recovery',
                    '--require-driver-recovery']
            with patch('io_delta.writer_plan', return_value=plan), patch('sys.argv', args), redirect_stdout(StringIO()) as out:
                self.assertEqual(main(), 1)
            self.assertIn("'still classified': 36", out.getvalue())
            self.assertNotIn('invalid log', out.getvalue())
        lines[-1] = 'I/O writers 2 planned 123 passed 87 failures 0 classified 33'
        with self.assertRaisesRegex(ValueError, 'inconsistent classified'):
            read_log(lines, kind, platform=ARM)

    def test_legacy_logs_are_not_proof_of_the_new_schedule(self):
        kind = 'sha1-reftable'
        lines = [s.replace(KIND, kind) for s in receipts('filter-branch')]
        self.assertEqual(len(read_log(lines, kind, platform=ARM)[1]), 3)
        with self.assertRaisesRegex(ValueError, 'incomplete classified filter'):
            read_log(lines, kind, platform=ARM, require_filter=True)


class Inventory(unittest.TestCase):
    def test_driver_classifications_need_ordinary_and_supplemental_receipts(self):
        from replay_io import receipts

        for kind in ('sha1-reftable', 'sha256-reftable'):
            markers, ordinary = driver_log(kind, classify=True)
            lines = markers + ordinary
            pairs = {}
            _, outcomes, _ = read_log(lines, kind, pairs=pairs)
            self.assertFalse(pairs)
            self.assertEqual(list(outcomes.values()).count('passed'), 54)
            self.assertEqual(list(outcomes.values()).count('classified: persistent ENOSPC merge-driver'), 3)
            with TemporaryDirectory() as tmp:
                path = Path(tmp) / 'driver.zip'
                with ZipFile(path, 'w') as z:
                    z.writestr(kind + '.log', '\n'.join(lines))
                counts = receipts(path, dict(shard=7, writers=kind + ' merge-driver'))
                self.assertEqual((counts['passed'], counts['classified'], counts['failures']), (54, 3, 0))
            i = next(i for i, line in enumerate(lines) if line.startswith('persistent ENOSPC'))
            for j in [0, 1, 2, 3, i-3, i-2, i-1, i, i+4, i+8, -2]:
                with self.subTest(j=j), self.assertRaises(ValueError):
                    read_log(lines[:j] + lines[j+1:], kind)
            for old, new in [('128/128', '0/128'), ('2/2', '2/0'), ("'write', 16", "'write', 19"),
                             ('persistent ENOSPC', 'ENOSPC'), ('preserved output', 'verified')]:
                with self.subTest(old=old), self.assertRaises(ValueError):
                    read_log(lines[:i] + [lines[i].replace(old, new)] + lines[i+1:], kind)
            for j, old, new in [(i-3, '128', '0'), (i-2, 'changed', 'missing'), (i-1, '1234567890', '123456789a'),
                                (i-1, "'write', 16", "'write', 19"), (-1, 'classified 3', 'classified 2')]:
                changed = lines.copy()
                changed[j] = changed[j].replace(old, new)
                with self.assertRaises(ValueError):
                    read_log(changed, kind)
            for extra in ['late counterpart merge-driver bad', 'PASS retry state merge-driver bad',
                          'failed first-state check bad', lines[i], lines[i-1]]:
                with self.assertRaises(ValueError):
                    read_log(lines[:i] + [extra] + lines[i:], kind)

    def test_trailer_prefix_and_retry_must_precede_each_pass(self):
        from trailer_faults import schedule

        events = schedule(False)
        lines = ["trailers-in-place sha1-files baseline {'close': 8, 'write': 2, 'rename': 2}",
                 'site targets trailers-in-place ' + json.dumps(events), 'site trials trailers-in-place 26']
        trials = [(i, 'full disk', 28) for i in (4, 8)]
        trials.extend((i, mode, error) for i in range(12) for mode, error in [('ENOSPC', 28), ('EIO', 5)])
        for i, mode, error in trials:
            site = repr((*events[i], error))
            prefix = 'empty' if i < 8 else 'first'
            lines.append(f'checked trailer prefix {site} {prefix}')
            disk = f'full disk trailers-in-place fori {site}'
            if mode == 'full disk':
                lines.append(disk + " before status 128 {'HEAD': '02ca6acbc5'}")
            lines.append(f'PASS retry state trailers-in-place {site}')
            if mode == 'full disk':
                lines.append(disk + " after status 0 {'HEAD': '02ca6acbc5'}")
            lines.append(f'verified site trailers-in-place {mode} {site}')
        lines.append('I/O writers 1 planned 26 passed 26 failures 0')
        self.assertEqual(len(read_log(lines, KIND, require_targets=True)[1]), 26)
        for j in (3, 8):
            for k in range(j, j+4):
                with self.assertRaisesRegex(ValueError, 'trailer publication'):
                    read_log(lines[:k] + lines[k+1:], KIND)
            for k, a, b in [(1, '128', '0'), (3, 'status 0', 'status 128'), (3, '02ca6acbc5', '02ca6acbc6')]:
                bad = lines.copy()
                bad[j+k] = bad[j+k].replace(a, b)
                with self.assertRaisesRegex(ValueError, 'trailer publication'):
                    read_log(bad, KIND)
        for j in range(13, len(lines)-1, 3):
            wrong = ' first' if lines[j].endswith(' empty') else ' empty'
            for replacement in (lines[j:j+1], lines[j+1:j+2], lines[j:j+2][::-1], lines[j:j+1] + lines[j:j+2],
                                [lines[j].rsplit(' ', 1)[0] + wrong, lines[j+1]]):
                with self.assertRaisesRegex(ValueError, 'trailer publication'):
                    read_log(lines[:j] + replacement + lines[j+2:], KIND)
        with self.assertRaisesRegex(ValueError, 'trailer targets'):
            read_log([lines[0], lines[1].replace('out/first', 'out/other'), *lines[2:]], KIND)

    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.old, self.new = Path(tmp.name)/'old', Path(tmp.name)/'new'
        archive(self.old, receipts())
        archive(self.new, receipts())

    def run_delta(self, *flags):
        output = StringIO()
        with redirect_stdout(output), patch('sys.argv', ['io_delta', str(self.old), str(self.new), *flags]):
            code = main()
        return code, output.getvalue()

    @patch('io_delta.io_jobs', return_value=[dict(os=ARM, shard=0, writers='sha1-reftable gc-full')])
    def test_supplemental_gc_does_not_turn_a_failure_into_equality(self, jobs):
        kind = 'sha1-reftable'
        markers, lines = gc_log(kind)
        for root in (self.old, self.new):
            with ZipFile(next(root.glob('*.zip')), 'w') as z:
                z.writestr(kind + '.log', '\n'.join((markers if root == self.new else []) + lines))
        code, out = self.run_delta('--require-plan', ARM, '--require-gc-recovery')
        self.assertEqual(code, 1)
        self.assertIn('Git server writes existing 4 forced 4;', out)
        self.assertIn('GC stopped earlier than Git 36, no Git counterpart 6; not equality', out)
        self.assertIn('verified late Git retries 0', out)
        self.assertIn('repeated ubuntu-24.04-arm sha1-reftable gc-full EIO', out)
        self.assertNotIn('now passed', out)
        self.assertNotIn('separate failure', out)

    @patch('io_delta.io_jobs', return_value=[dict(os=ARM, shard=0, writers='sha256-reftable gc-full')])
    def test_gc_receipts_require_both_exact_sites_and_the_ordinary_plan(self, jobs):
        kind = 'sha256-reftable'
        markers, lines = gc_log(kind)
        for damaged in ([], markers[:-1], markers[:-2] + markers[-1:], markers + markers[-1:],
                        markers[1:], [markers[0], *markers], [markers[1], markers[0], *markers[2:]],
                        [markers[0], markers[2], markers[1], *markers[3:]],
                        [markers[0].replace('existing 4', 'existing 3'), *markers[1:]],
                        [markers[0].replace('forced 4', 'forced 5'), *markers[1:]],
                        [line.replace('full True', 'full False') for line in markers],
                        [line.replace("Git ('write', 25,", "Git ('write', 23,") for line in markers],
                        [line.replace('006-0x', '007-0x') for line in markers],
                        [line.replace('counts stops 36', 'counts stops 35') for line in markers]):
            with ZipFile(next(self.new.glob('*.zip')), 'w') as z:
                z.writestr(kind + '.log', '\n'.join(damaged + lines))
            gc = set()
            _, sites, other = load(self.new, require_plan=ARM, require_gc=True, gc=gc)
            self.assertEqual(len(sites), 90)
            self.assertEqual(sum(v != 'passed' for v in sites.values()), 1)
            self.assertTrue(other)
            self.assertFalse(gc)
        for bad in (lines[:1] + markers + lines[1:], markers + [s.replace('info/tmp', 'info/other') for s in lines]):
            with ZipFile(next(self.new.glob('*.zip')), 'w') as z:
                z.writestr(kind + '.log', '\n'.join(bad))
            self.assertTrue(load(self.new, require_plan=ARM, require_gc=True)[2])

    @patch('io_delta.io_jobs', return_value=[dict(os=ARM, shard=0, writers='sha1-reftable merge-driver')])
    def test_driver_supplement_never_replaces_a_persistent_failure(self, jobs):
        kind = 'sha1-reftable'
        markers, lines = driver_log(kind)
        for root in (self.old, self.new):
            with ZipFile(next(root.glob('*.zip')), 'w') as z:
                z.writestr(kind + '.log', '\n'.join((markers if root == self.new else []) + lines))
        code, out = self.run_delta('--require-plan', ARM, '--require-driver-recovery')
        self.assertEqual(code, 1)
        self.assertIn('driver output preserved at 3 full-disk sites; not equality', out)
        self.assertEqual(out.count('repeated ubuntu-24.04-arm sha1-reftable merge-driver full disk'), 3)
        self.assertIn('verified late Git retries 0', out)
        self.assertNotIn('separate failure', out)

    @patch('io_delta.io_jobs', return_value=[dict(os=ARM, shard=0, writers='sha256-reftable merge-driver')])
    def test_driver_sites_peers_order_and_mode_must_match_the_assigned_log(self, jobs):
        kind = 'sha256-reftable'
        markers, lines = driver_log(kind)
        for bad in (lines, markers[:-1]+lines, markers+markers+lines, lines[:1]+markers+lines[1:],
                    [markers[1], markers[0], *markers[2:]]+lines,
                    [m.replace('full True', 'full False') for m in markers]+lines,
                    [m.replace("Git ('write', 19", "Git ('write', 18") for m in markers]+lines,
                    [m.replace('00b-#', '00a-#') for m in markers]+lines,
                    markers+[line.replace('.git/reftable/tmp', 'driver-output') for line in lines]):
            with ZipFile(next(self.new.glob('*.zip')), 'w') as z:
                z.writestr(kind + '.log', '\n'.join(bad))
            driver = set()
            _, sites, other = load(self.new, require_plan=ARM, require_driver=True, driver=driver)
            self.assertTrue(other)
            self.assertFalse(driver)
            self.assertEqual(sum(v != 'passed' for v in sites.values()), 3)

    def test_real_assignments(self):
        for platform in SYSTEMS:
            plan = writer_plan(platform)
            self.assertEqual(len({name for name, _ in plan}), 24 if platform == 'macos-26' else 6)
            self.assertCountEqual([(kind, writer) for (_, kind), writers in plan.items() for writer in writers],
                                  [(kind, writer) for kind in KINDS for writer in IO_WRITERS])

    def test_matching_partial_runs_do_not_prove_coverage(self):
        self.assertEqual(self.run_delta('--require-targets')[0], 0)
        code, output = self.run_delta('--require-plan', ARM)
        self.assertEqual(code, 1)
        self.assertIn('no valid log', output)
        self.assertIn('missing baselines', output)

    @patch('io_delta.io_jobs', return_value=[dict(os=ARM, shard=0, writers='sha1-files add')])
    def test_plan_requires_targets_but_does_not_freeze_before_sharding(self, jobs):
        next(self.old.glob('*.zip')).rename(self.old/f'writer-errors-{ARM}-9.zip')
        self.assertEqual(self.run_delta('--require-plan', ARM)[0], 0)
        lines = receipts()
        del lines[1]
        archive(self.new, lines)
        code, output = self.run_delta('--require-plan', ARM)
        self.assertEqual(code, 1)
        self.assertIn('incomplete writer target inventory', output)

    @patch('io_delta.io_jobs', return_value=[dict(os=ARM, shard=1, writers='sha1-files add')])
    def test_displaced_writer_cannot_repair_failure(self, jobs):
        archive(self.old, [BASE, FAIL, RED])
        code, output = self.run_delta('--require-plan', ARM, '--details')
        self.assertEqual(code, 1)
        self.assertIn("unassigned baselines: ['add']", output)
        self.assertIn('no later baseline', output)
        self.assertNotIn('now passed', output)

    @patch('io_delta.io_jobs', return_value=[dict(os=ARM, shard=0, writers='sha1-files add reset')])
    def test_missing_writer_keeps_valid_sibling_sites(self, jobs):
        archive(self.old, [BASE, FAIL, RED])
        code, output = self.run_delta('--require-plan', ARM)
        self.assertEqual(code, 1)
        self.assertIn("missing baselines: ['reset']", output)
        self.assertIn('now passed', output)

    @patch('io_delta.io_jobs', return_value=[dict(os=ARM, shard=0, writers='sha1-files add\nsha256-files add')])
    def test_missing_format_and_truncated_format_do_not_hide_sibling(self, jobs):
        for damage in ('missing', 'truncated', 'complete'):
            archive(self.new, receipts())
            if damage != 'missing':
                lines = receipts() if damage == 'complete' else receipts()[:-1]
                with ZipFile(next(self.new.glob('*.zip')), 'a') as z:
                    z.writestr('sha256-files.log', '\n'.join(lines).replace('sha1-files', 'sha256-files'))
            code, output = self.run_delta('--require-plan', ARM, '--details')
            self.assertEqual(code, int(damage != 'complete'))
            self.assertEqual('no valid log' in output, damage != 'complete')
            rows = [json.loads(line) for line in output.splitlines() if line.startswith('{')]
            self.assertEqual(sum(row['key'][1] == KIND for row in rows), 3)
            self.assertEqual(sum(row['key'][1] == 'sha256-files' for row in rows),
                             3 if damage == 'complete' else 0)

    @patch('io_delta.io_jobs', return_value=[dict(os=ARM, shard=0, writers='sha1-files add')])
    def test_plan_does_not_hide_another_platform_failure(self, jobs):
        archive(self.new, [BASE, FAIL, RED], platform='macos-26')
        code, output = self.run_delta('--require-plan', ARM, '--details')
        self.assertEqual(code, 1)
        self.assertIn('no earlier baseline', output)
        self.assertIn('macos-26', output)
        self.assertNotIn('no valid log', output)

    def test_details_distinguish_new_sites_from_exact_recovery(self):
        archive(self.old, [BASE, FAIL, RED])
        code, output = self.run_delta('--details')
        self.assertEqual(code, 0)
        rows = [json.loads(line) for line in output.splitlines() if line.startswith('{')]
        self.assertCountEqual([row['label'] for row in rows], ['new receipt', 'new receipt', 'now passed'])
        for row in rows:
            self.assertEqual(row['after'], 'passed')
            if row['label'] == 'now passed':
                self.assertEqual(row['before'], 'failure: Git retry succeeded')
                self.assertEqual(row['key'], [ARM, KIND, 'add', 'ENOSPC', "('write', 1, '.git/index.lock', 28)"])
            else:
                self.assertIsNone(row['before'])

    def test_shifted_positive_does_not_cancel_lost_site(self):
        archive(self.new, receipts(path='../copy/.git/config.lock'))
        code, output = self.run_delta('--details')
        self.assertEqual(code, 1)
        rows = [json.loads(line) for line in output.splitlines() if line.startswith('{')]
        self.assertCountEqual([row['label'] for row in rows], ['lost receipt'] * 3 + ['new receipt'] * 3)
        self.assertNotIn('now passed', output)
        self.assertEqual(self.run_delta()[0], code)

    def test_details_keep_unchanged_sites_and_failure_status(self):
        for lines, label, status in [(receipts(), 'still passed', 0), ([BASE, FAIL, RED], 'repeated', 1)]:
            archive(self.old, lines)
            archive(self.new, lines)
            code, output = self.run_delta('--details')
            self.assertEqual(code, status)
            self.assertEqual(code, self.run_delta()[0])
            self.assertIn(label, output)


class PublishedRetries(unittest.TestCase):
    kind = 'sha1-reftable'
    site = "('write', 1, '.git/reftable/tmp', 28)"
    maintenance = 'verified Git and native maintenance only commit-amend [(1, 5)]'
    published = 'verified exact published transaction and pending compaction commit-amend ' + site

    def trial(self, writer, markers):
        baseline = f"{writer} {self.kind} baseline {{'write': 1}}"
        failure = f"FAIL {writer} ENOSPC {self.site} RuntimeError(('retry differs from uninterrupted run', []))"
        return [baseline, *markers, failure, RED]

    def paired_lines(self):
        peer = "('write', 7, '.git/reftable/draft.temp', 28)"
        match = f'commit-amend {self.site} Git {peer} full True'
        lines = [line.replace(KIND, self.kind) for line in receipts('commit-amend', '.git/reftable/tmp')]
        lines[3:3] = ['late counterpart ' + match, 'verified late Git retry ' + match]
        lines.insert(-1, "commit-amend late retry counts {'verified': 1}")
        return lines, peer

    def test_paired_git_requires_a_success_at_the_identical_native_fault(self):
        lines, peer = self.paired_lines()
        pairs = {}
        _, sites, _ = read_log(lines, self.kind, require_targets=True, pairs=pairs)
        self.assertEqual(len(sites), 3)
        self.assertEqual(pairs, {('commit-amend', 'full disk', self.site): peer})
        for i in (3, 4, 5, 8):
            with self.subTest(missing=lines[i]), self.assertRaises(ValueError):
                read_log(lines[:i] + lines[i+1:], self.kind)
        for old, new in [('full True', 'full False'), (', 1,', ', 2,'), ('commit-amend', 'pull'),
                         (peer, peer.replace('28)', '5)')), ('verified\': 1', 'verified\': 2')]:
            changed = [line.replace(old, new) if i in (3, 4, 8) else line for i, line in enumerate(lines)]
            with self.subTest(change=new), self.assertRaises(ValueError):
                read_log(changed, self.kind)
        for damaged in (lines[3:5] + lines[:3] + lines[5:], lines[:2] + lines[3:5] + lines[2:3] + lines[5:],
                        lines[:3] + lines[3:5][::-1] + lines[5:], lines[:4] + lines[3:],
                        lines[:4] + [lines[4].replace('7,', '8,')] + lines[5:]):
            with self.assertRaises(ValueError):
                read_log(damaged, self.kind)

    def test_verified_counterpart_alone_does_not_pass_the_ordinary_trial(self):
        lines, _ = self.paired_lines()
        lines[5] = lines[5].replace('verified site ', 'FAIL ') + ' RuntimeError()'
        lines[-1] = 'I/O writers 1 planned 3 passed 2 failures 1'
        with self.assertRaisesRegex(ValueError, 'inconsistent late retry counts'):
            read_log(lines, self.kind)
        lines[8] = "commit-amend late retry counts {'failed': 1}"
        pairs = {}
        _, sites, _ = read_log(lines, self.kind, pairs=pairs)
        self.assertFalse(pairs)
        self.assertNotEqual(sites['commit-amend', 'full disk', self.site], 'passed')
        lines[8] = lines[8].replace('1', '2')
        with self.assertRaisesRegex(ValueError, 'exceed ordinary'):
            read_log(lines, self.kind)

    def test_late_subset_never_removes_failure(self):
        for writer, markers in [
                ('commit-amend', [self.maintenance, self.published]),
                ('pull', [self.maintenance.replace('commit-amend', 'pull'),
                          'verified committed HEAD and maintenance-only recovery pull old new']),
                ('merge-driver', [self.maintenance.replace('commit-amend', 'merge-driver'),
                                  f'verified pending merge reference only {self.site} tree original index']),
                ('filter-branch', [f'verified filter pair before retry compact {self.site} new old'])]:
            late = set()
            lines = self.trial(writer, markers)
            _, sites, _ = read_log(lines, self.kind, late=late)
            self.assertEqual(late, {(writer, 'ENOSPC', self.site)})
            self.assertEqual(sites, read_log(lines, self.kind)[1])
            self.assertEqual(sites[late.pop()], 'failure: retry differs from uninterrupted run')

    def test_do_not_infer_publication_from_a_retry_failure(self):
        for markers in ([], [self.maintenance], [self.published, self.maintenance],
                        [self.maintenance, self.published.replace('1,', '2,')],
                        [self.maintenance.replace('commit-amend', 'push'), self.published],
                        [self.maintenance, self.published, self.published]):
            late = set()
            read_log(self.trial('commit-amend', markers), self.kind, late=late)
            self.assertFalse(late)
        guard = f'verified filter pair before retry guard {self.site} new old'
        read_log(self.trial('filter-branch', [guard]), self.kind, late=late)
        self.assertFalse(late)

    def test_full_disk_evidence_does_not_leak_into_one_shot_fault(self):
        lines = self.trial('commit-amend', [self.maintenance, self.published])
        lines.insert(1, 'site trials commit-amend 2')
        lines.insert(-2, 'verified site commit-amend full disk ' + self.site)
        lines[-1] = 'I/O writers 1 planned 2 passed 1 failures 1'
        late = set()
        read_log(lines, self.kind, late=late)
        self.assertFalse(late)

    def test_invalid_summary_discards_late_evidence(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            lines = self.trial('commit-amend', [self.maintenance, self.published])
            with ZipFile(root/f'writer-errors-{ARM}-0.zip', 'w') as z:
                z.writestr(self.kind+'.log', '\n'.join(lines[:-1]))
            late = set()
            _, sites, issues = load(root, late=late)
            self.assertFalse(sites or late)
            self.assertIn('missing I/O summary', issues[0][-1])


class Delta(unittest.TestCase):
    def test_lost_found_transition_requires_every_alias_and_path_without_hiding_losses(self):
        def evidence(publication):
            selected, rows = set(), {}
            for kind in KINDS:
                oid = ('a50bcb6003fee24cd0dcb7d7da23c9150cd95457' if kind.startswith('sha1-') else
                       'f87841315e53790a6b3b94a39f0233e40fa52c9569019830419a6566667a88c6')
                for writer in ('fsck', 'fsck-objects'):
                    prefix = SYSTEMS[0], kind, writer
                    selected.add(prefix)
                    for op, leaf in [('write', 'tmp'), ('close', 'tmp'), (publication, oid)]:
                        modes = [('full disk', 28)] if op == 'write' else []
                        for mode, error in modes + [('ENOSPC', 28), ('EIO', 5)]:
                            site = op, 1, '.git/lost-found/other/' + leaf, error
                            rows[(*prefix, mode, repr(site))] = 'passed'
            return selected, rows, []

        before, after = evidence('rename'), evidence('link')
        lost_found_transition(before, after, SYSTEMS[0])
        self.assertEqual([label for label, *_ in changes(before, after)], ['lost receipt'] * 16)
        for a, b, system in [(before, before, SYSTEMS[0]), (after, after, SYSTEMS[0]), (before, after, SYSTEMS[1])]:
            with self.assertRaisesRegex(ValueError, 'publication trials'):
                lost_found_transition(a, b, system)
        for run in (before, after):
            for key in list(run[1]):
                with patch.dict(run[1], {key: 'failed'}), self.assertRaisesRegex(ValueError, key[2]):
                    lost_found_transition(before, after, SYSTEMS[0])
            extra = (*key[:4], key[4].replace('other', 'commit'))
            with patch.dict(run[1], {extra: 'passed'}), self.assertRaisesRegex(ValueError, key[2]):
                lost_found_transition(before, after, SYSTEMS[0])

    def compare(self, lines, platform='ubuntu-24.04-arm'):
        with TemporaryDirectory() as tmp:
            old, new = Path(tmp)/'old', Path(tmp)/'new'
            archive(old, [BASE, FAIL, RED])
            archive(new, lines, platform, 7)
            return list(changes(load(old), load(new)))

    def test_emit_only_verified_sites(self):
        opts = SimpleNamespace(kind=KIND, effects=['update-ref'], upstream='git', fori='fori')

        def trial(opts, writer, *, io_site=None, oracle=False, **kwargs):
            if not io_site:
                return [] if oracle else [('close', 1, 'draft')]
            # The unmatched retry takes the early continue. Silent success must stay red.
            return (128, ('retry', 128)) if io_site[-1] == 28 else (0, None)

        output = StringIO()
        with patch('overlap.build_trace'), patch('overlap.require_dynamic'), patch('overlap.Repo'), \
                patch('io_errors.controls'), redirect_stdout(output):
            self.assertEqual(io_errors.effects(opts, trial), 1)
        self.assertIn('site targets update-ref [["close",1,"draft"]]', output.getvalue())
        _, sites, extra = read_log(output.getvalue().splitlines(), KIND, require_targets=True)
        self.assertEqual(list(sites.values()), ['passed', 'failure: success without matching Git site'])
        self.assertFalse(extra)

    def test_lost_success_is_not_a_clean_comparison(self):
        with TemporaryDirectory() as tmp:
            old, new = Path(tmp)/'old', Path(tmp)/'new'
            archive(old, [BASE, 'site trials add 1', PASS, GREEN])
            archive(new, [BASE, 'site trials add 1', PASS.replace('index.lock', 'HEAD.lock'), GREEN])
            delta, = changes(load(old), load(new))
            self.assertEqual(delta, ('lost receipt', ('ubuntu-24.04-arm', KIND, 'add', 'ENOSPC',
                                                     "('write', 1, '.git/index.lock', 28)"), 'passed', None))
            archive(new, [BASE, 'site trials add 1', PASS, GREEN], platform='macos-26')
            (new/'writer-errors-ubuntu-24.04-arm-0.zip').unlink()
            self.assertEqual(next(changes(load(old), load(new)))[0], 'lost baseline')

    def test_ordered_targets(self):
        lines = [BASE, 'site targets add [["write",1,".git/index.lock"]]', 'site trials add 3',
                 PASS.replace('ENOSPC', 'full disk'), FAIL, PASS.replace('ENOSPC', 'EIO').replace('28)', '5)'),
                 'I/O writers 1 planned 3 passed 2 failures 1']
        _, sites, extra = read_log(lines, KIND, require_targets=True)
        self.assertEqual(len(sites), 3)
        self.assertFalse(extra)
        for i, change in ((0, lines[0].replace('write', 'close')), (1, lines[1].replace(',1,', ',2,')),
                          (1, lines[1].replace('index', 'HEAD')), (3, lines[3].replace('index', 'HEAD')),
                          (4, FAIL.replace('write', 'link')), (5, lines[5].replace('1,', '2,'))):
            with self.subTest(change=change), self.assertRaises(ValueError):
                read_log(lines[:i] + [change] + lines[i+1:], KIND)
        for bad in (lines[:1] + lines[2:], lines[:2] + lines[1:], lines[:3] + lines[3:6][::-1] + lines[6:],
                    lines[:2] + [lines[3], lines[2]] + lines[4:],
                    [*lines[:2], 'site trials add 2', *lines[4:6], 'I/O writers 1 planned 2 passed 1 failures 1']):
            with self.assertRaises(ValueError):
                read_log(bad, KIND, require_targets=True)

    def test_supplemental_trials_cannot_mask_missing_receipts(self):
        lines = [BASE, 'site targets add [["write",1,".git/index.lock"]]', 'site trials add 3',
                 PASS.replace('ENOSPC', 'full disk'), PASS, PASS.replace('ENOSPC', 'EIO').replace('28)', '5)')]
        extras = ['verified migration peer config', 'verified MIDX repack-rollup write output',
                  'FAIL retirement add peer RuntimeError()', 'FAIL MIDX setup repack-rollup write RuntimeError()']
        summary = 'I/O writers 1 planned 6 passed 5 failures 2'
        self.assertEqual(len(read_log(lines + extras + [summary], KIND)[2]), 2)
        for changed in (summary.replace('6', '7'), summary.replace('6 passed 5', '7 passed 6')):
            with self.assertRaisesRegex(ValueError, 'summary does not match'):
                read_log(lines + extras + [changed], KIND)
        with self.assertRaisesRegex(ValueError, 'summary does not match'):
            read_log(lines + extras[1:] + [summary], KIND)

    def test_require_targets_on_later_run_only(self):
        with TemporaryDirectory() as tmp, redirect_stdout(StringIO()):
            old, new = Path(tmp)/'old', Path(tmp)/'new'
            archive(old, [BASE, FAIL, RED])
            lines = [BASE, 'site trials add 3', PASS.replace('ENOSPC', 'full disk'), PASS,
                     PASS.replace('ENOSPC', 'EIO').replace('28)', '5)'),
                     'I/O writers 1 planned 3 passed 3 failures 0']
            with patch('sys.argv', ['io_delta', str(old), str(new), '--require-targets']):
                archive(new, lines)
                self.assertEqual(main(), 1)
                lines.insert(1, 'site targets add [["write",1,".git/index.lock"]]')
                archive(new, lines)
                self.assertEqual(main(), 0)

    def test_leaf_and_global_ordinals(self):
        temp = '.git/reftable/tmp'
        events = [('close', 1, temp), ('close', 2, "draft's (new) name"), ('close', 2, temp)]
        lines = ["add sha1-files baseline {'close': 3}", 'site targets add ' + json.dumps(events),
                 'site trials add 6']
        for event in events:
            for mode, code in [('ENOSPC', 28), ('EIO', 5)]:
                lines.append(f'verified site add {mode} {(*event, code)}')
        lines.append('I/O writers 1 planned 6 passed 6 failures 0')
        self.assertEqual(len(read_log(lines, KIND)[1]), 6)
        for index in (1, 2):
            bad = events.copy()
            bad[index] = ('close', 3, events[index][2])
            lines[1] = 'site targets add ' + json.dumps(bad)
            with self.assertRaisesRegex(ValueError, 'shifted close'):
                read_log(lines, KIND)

    def test_malformed_targets(self):
        for raw in ('null', '{}', '[]', '[' * 2000 + ']' * 2000, '[["write",true,"file"]]', '[["write",1,""]]',
                    '[["write",1]]', '[[1,1,"file"]]', '[["write",1,"a\\u0000b"]]'):
            with self.subTest(raw=raw), self.assertRaises(ValueError):
                read_log([BASE, 'site targets add ' + raw, 'site trials add 1', PASS, GREEN], KIND)

    def test_damaged_member_keeps_other_format(self):
        with TemporaryDirectory() as tmp:
            path = Path(tmp)/'writer-errors-ubuntu-24.04-arm-0.zip'
            with ZipFile(path, 'w', ZIP_DEFLATED) as z:
                z.writestr('sha256-files.log', BASE.replace('sha1', 'sha256') + '\n' + GREEN)
                z.writestr(KIND + '.log', '\n'.join([BASE, FAIL, RED]))
            raw = bytearray(path.read_bytes())
            start = raw.index(b'sha256-files.log') + len(b'sha256-files.log')
            raw[start] |= 6  # Reserved DEFLATE block type.
            path.write_bytes(raw)
            selected, sites, other = load(Path(tmp))
            self.assertEqual(selected, {('ubuntu-24.04-arm', KIND, 'add')})
            self.assertEqual(len(sites), 1)
            self.assertEqual(other[0][1:], ('sha256-files', 'invalid log: damaged sha256-files.log'))

    def test_same_site_required(self):
        self.assertEqual(self.compare([BASE, GREEN])[0][0], 'not reported')
        lines = [BASE, 'site trials add 1', PASS, GREEN]
        self.assertEqual(self.compare(lines)[0][0], 'now passed')
        for change in (PASS.replace('ENOSPC', 'full disk'), PASS.replace('1,', '2,'),
                       PASS.replace('index.lock', 'index'), PASS.replace('write', 'close'),
                       PASS.replace('ENOSPC', 'EIO').replace('28)', '5)')):
            self.assertEqual(self.compare([BASE, 'site trials add 1', change, GREEN])[0][0], 'not reported')
        self.assertEqual(self.compare(lines, 'ubuntu-24.04')[0][0], 'no later baseline')

    def test_failure_changes(self):
        self.assertEqual(self.compare([BASE, FAIL, RED])[0][0], 'repeated')
        changed = FAIL.replace('Git retry succeeded', 'retry differs from uninterrupted run')
        self.assertEqual(self.compare([BASE, changed, RED])[0][0], 'changed failure')
        later = FAIL.replace('index.lock', 'HEAD.lock')
        labels = [row[0] for row in self.compare([BASE, later, RED])]
        self.assertCountEqual(labels, ['newly reported', 'not reported'])

    def test_special_failures_never_imply_repair(self):
        missing = ['FAIL add baseline RuntimeError()', 'I/O writers 1 planned 0 passed 0 failures 1']
        self.assertEqual(self.compare(missing)[0][0], 'no later baseline')
        failure = 'FAIL linked draft check HEAD list RuntimeError()'
        _, _, extra = read_log([failure, BASE, RED], KIND)
        self.assertEqual(extra, [failure.removeprefix('FAIL ')])
        _, _, extra = read_log(['FAIL retirement baseline add peer RuntimeError()', BASE,
                                'I/O writers 1 planned 1 passed 1 failures 1'], KIND)
        self.assertEqual(len(extra), 1)

    def test_corrupt_or_incomplete(self):
        for lines in ([BASE], [BASE, FAIL, GREEN], [BASE, FAIL, RED, RED], [BASE, PASS, GREEN],
                      [BASE, 'site trials add 1', GREEN], [BASE, 'site trials add 1', PASS, FAIL, RED],
                      [BASE, 'site trials add 1', PASS.replace('28)', '5)'), GREEN],
                      [BASE.replace('sha1', 'sha256'), GREEN], [BASE, BASE, GREEN]):
            with self.subTest(lines=lines), self.assertRaises(ValueError):
                read_log(lines, KIND)

    def test_exit_status(self):
        with TemporaryDirectory() as tmp, redirect_stdout(StringIO()):
            old, new = Path(tmp)/'old', Path(tmp)/'new'
            with patch('sys.argv', ['io_delta', str(old), str(new)]):
                archive(new, [BASE, 'site trials add 1', PASS, GREEN])
                for lines in ([BASE], ['FAIL add baseline RuntimeError()',
                                       'I/O writers 1 planned 0 passed 0 failures 1']):
                    archive(old, lines)
                    self.assertEqual(main(), 1)
                archive(old, [BASE, FAIL, RED])
                self.assertEqual(main(), 0)
                archive(new, [BASE, GREEN])
                self.assertEqual(main(), 1)

    def test_truncated_sibling_is_not_a_baseline(self):
        with TemporaryDirectory() as tmp:
            archive(Path(tmp), [BASE, FAIL, RED])
            with ZipFile(next(Path(tmp).glob('*.zip')), 'a') as z:
                z.writestr('sha256-files.log', BASE.replace('sha1', 'sha256') + '\n' + FAIL)
            selected, sites, other = load(Path(tmp))
            self.assertEqual(selected, {('ubuntu-24.04-arm', KIND, 'add')})
            self.assertEqual(len(sites), 1)
            self.assertEqual(other[0][1:], ('sha256-files', 'invalid log: missing I/O summary'))

    def test_repeated_selection(self):
        with TemporaryDirectory() as tmp:
            for shard in (1, 4):
                archive(Path(tmp), [BASE, FAIL, RED], shard=shard)
            with self.assertRaisesRegex(ValueError, 'duplicate selection'):
                load(Path(tmp))

    def test_quoted_path(self):
        path = "file's (new) name"
        line = PASS.replace("'.git/index.lock'", repr(path))
        _, sites, _ = read_log([BASE, 'site trials add 1', line, GREEN], KIND)
        self.assertIn(path, next(iter(sites))[2])


if __name__ == '__main__':
    unittest.main()
