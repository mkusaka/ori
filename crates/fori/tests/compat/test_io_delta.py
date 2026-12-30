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

from io_delta import changes, load, main, read_log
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


class Delta(unittest.TestCase):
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
