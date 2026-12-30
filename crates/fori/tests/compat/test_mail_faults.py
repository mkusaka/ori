"""Negative controls for mail publication and saved ordinary site inventories."""
from contextlib import redirect_stdout
from io import StringIO
from pathlib import Path
from subprocess import CompletedProcess
from tempfile import TemporaryDirectory
import unittest
from zipfile import ZipFile

import mail_faults as live
import mail_results as saved


KIND = 'sha1-files'
ARM = 'ubuntu-24.04-arm'
FAILURE = CompletedProcess([], 128, b'')


def receipt_log(kind=KIND):
    for writer in ('mailinfo', 'mailsplit'):
        yield from saved.expected(writer, kind)
    yield 'I/O writers 2 planned 18 passed 18 failures 0'


class MailFaults(unittest.TestCase):
    def test_inventory(self):
        for writer, events in saved.SITES.items():
            self.assertTrue(live.staged(writer, events))
            for i in range(len(events)):
                with self.subTest(writer=writer, i=i), self.assertRaises(RuntimeError):
                    live.staged(writer, events[:i] + events[i+1:])
            with self.assertRaises(RuntimeError):
                live.staged(writer, events[::-1])
        self.assertFalse(live.staged('mailsplit', [('write', 1, 'out/0001'), ('close', 1, 'out/0001')]))
        self.assertFalse(live.staged('mailinfo', [('close', 1, 'out/message'), ('write', 1, 'out/patch'),
                                                   ('close', 2, 'out/patch')]))

    def test_first_image_before_retry(self):
        with TemporaryDirectory() as td, redirect_stdout(StringIO()):
            root = Path(td)
            out = root / 'out'
            out.mkdir()
            early = 'close', 1, 'out/tmp', 28
            late = 'link', 2, 'out/patch', 5
            live.before_retry(root, 'mailsplit', early, FAILURE)
            for code, stdout in [(0, b''), (128, b'1\n')]:
                with self.assertRaises(RuntimeError):
                    live.before_retry(root, 'mailsplit', early, CompletedProcess([], code, stdout))
            with self.assertRaises(RuntimeError):
                live.before_retry(root, 'mailinfo', late, FAILURE)
            message = out / 'message'
            message.touch()
            live.before_retry(root, 'mailinfo', late, FAILURE)
            with self.assertRaises(RuntimeError):
                live.before_retry(root, 'mailinfo', early, FAILURE)
            alias = root / 'alias'
            alias.hardlink_to(message)
            with self.assertRaises(RuntimeError):
                live.before_retry(root, 'mailinfo', late, FAILURE)
            message.unlink()
            message.symlink_to(alias)
            with self.assertRaises(RuntimeError):
                live.before_retry(root, 'mailinfo', late, FAILURE)
            message.unlink()
            message.write_bytes(b'partial')
            with self.assertRaises(RuntimeError):
                live.before_retry(root, 'mailinfo', late, FAILURE)

    def test_missing_or_duplicate_evidence(self):
        lines = list(receipt_log())
        self.assertEqual(dict(saved.review(lines, KIND)), {'mailinfo': None, 'mailsplit': None})
        for i, line in enumerate(lines):
            if not line.startswith(('checked mail ', 'PASS retry state ', 'verified site ', 'full disk ')):
                continue
            for repeat in (0, 2):
                with self.subTest(line=line, repeat=repeat):
                    bad = lines[:i] + [line] * repeat + lines[i+1:]
                    try:
                        result = dict(saved.review(bad, KIND))
                    except ValueError:
                        continue  # shared reader rejects missing or duplicate ordinary sites
                    self.assertTrue(result['mailinfo' if 'mailinfo' in line else 'mailsplit'])
        with self.assertRaises(ValueError):
            list(saved.review(lines[:-1], KIND))

    def test_shifted_sites_do_not_clear_legacy_keys(self):
        for old, new in [('out/tmp', 'out/patch'), ('out/0001', 'out/0002'), ("'link', 2", "'link', 3"),
                         ('full disk', 'other'), ('empty', 'message'), ('unlink', 'close'),
                         ('after status 0', 'after status 128')]:
            with self.subTest(old=old):
                lines = [line.replace(old, new) for line in receipt_log()]
                if old == 'full disk':
                    with self.assertRaises(ValueError):
                        list(saved.review(lines, KIND))
                else:
                    self.assertTrue(any(dict(saved.review(lines, KIND)).values()))
        legacy = ["mailsplit sha1-files baseline {'write': 1, 'close': 1}",
                  "full disk mailsplit fori ('write', 1, 'out/0001', 28) before status 128 {}",
                  'I/O writers 1 planned 5 passed 5 failures 0']
        self.assertIn('no staged credit', dict(saved.review(legacy, KIND))['mailsplit'])

    def test_separate_body_failure(self):
        lines = list(receipt_log())[:-1] + ['FAIL mail body mailinfo RuntimeError()',
                                            'I/O writers 2 planned 18 passed 18 failures 1']
        result = dict(saved.review(lines, KIND))
        self.assertTrue(result['mailinfo'])
        self.assertIsNone(result['mailsplit'])

    def test_platforms_and_duplicates(self):
        with TemporaryDirectory() as td, redirect_stdout(StringIO()):
            root = Path(td)

            def archive(system, shard, kinds):
                with ZipFile(root / f'writer-errors-{system}-{shard}.zip', 'w') as z:
                    for kind in kinds:
                        z.writestr(kind + '.log', '\n'.join(receipt_log(kind)) + '\n')

            archive(ARM, 0, saved.KINDS[:2])
            archive('macos-26', 0, saved.KINDS[2:])
            self.assertFalse(saved.audit(root, ARM))
            archive(ARM, 1, saved.KINDS[2:])
            self.assertTrue(saved.audit(root, ARM))
            archive(ARM, 2, [KIND])
            with self.assertRaises(ValueError):
                saved.audit(root, ARM)


if __name__ == '__main__':
    unittest.main()
