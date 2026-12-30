"""Controls for incomplete and contradictory overlap evidence."""
from pathlib import Path
from subprocess import CompletedProcess
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch
import zipfile

from overlap import Repo, compare
from overlap_results import CASES, audit, interruptions, pairs, paths


def transport():
    rows = []
    for scheme in ('http', 'https', 'ssh', 'git'):
        rows.append(f'Transport: {scheme}')
        for op in ('clone', 'fetch', 'push'):
            if op == 'push':
                cuts = 'commands,input-pack,before-status,unpack,report,flush'
            else:
                extra = 'negotiation,' if op == 'fetch' else 'bundle-uri,' if scheme == 'git' else ''
                cuts = f'ls-refs,{extra}section,pack-header,body,trailer,flush'
                if scheme in ('http', 'https'):
                    cuts += ',uri-list,uri-first,uri-second'
            rows.append(f'{scheme} {op} clean refusals: greeting,capabilities,{cuts} control passed')
        rows.append(f'Transport: {scheme} exit 0')
    return rows


def schedules():
    rows = []
    for client in ('fori', 'git'):
        for writer in ('mv-batch', 'module-rm-populated', 'module-rm-embedded'):
            for order in ('path first', 'peer first', 'dirty commit first'):
                if order == 'dirty commit first':
                    if writer == 'mv-batch':
                        continue
                    if (client, writer) == ('fori', 'module-rm-embedded'):
                        order = 'external admin move'
                label = repr((client, writer, order))
                rows.extend([f"{label} 1 ('before', 'index.lock')", f'PASS {label}'])
    return rows


def registry():
    return ['PASS negative: detected missing ref + log with clean fsck',
            *(f'PASS {name}  ' for name in CASES), f'{len(CASES)} pairs, 0 failures, 1.0s']


class Evidence(unittest.TestCase):
    def test_observer(self):
        repo = Repo.__new__(Repo)
        for status, output, valid in [(0, b'refs/heads/main\n', True), (1, b'', True),
                                      (-9, b'', False), (128, b'', False), (0, b'', False), (1, b'x', False)]:
            def run(cmd, cwd=None):
                if cmd == 'symbolic-ref -q HEAD':
                    return CompletedProcess(cmd, status, output, b'')
                return CompletedProcess(cmd, 0, b'', b'')
            repo.run = run
            repo.errors = []
            self.assertEqual(repo.snapshot()['sym'], output)
            self.assertEqual(not repo.errors, valid, status)

    def test_missing_receipt(self):
        self.assertEqual(compare({'peer': None}, {}), ['peer'])
        self.assertEqual(compare({}, {'peer': None}), ['peer'])
        self.assertEqual(compare({'peer': None}, {'peer': None}), [])

    def test_registry(self):
        rows = registry()
        pairs(rows)
        for bad in (rows[1:], rows[:-1], [*rows[:2], *rows[1:2], *rows[3:]],
                    [*rows[:-1], rows[-1].replace('0 failures', '1 failures')]):
            with self.assertRaises(AssertionError):
                pairs(bad)

    def test_path_coverage(self):
        rows = schedules()
        self.assertEqual(paths(rows), '16 path schedules, 16 checkpoints')
        for bad in (rows[:20], rows[1:], rows + rows[:2], [rows[0].replace(' 1 ', ' 2 '), *rows[1:]]):
            with self.assertRaises(AssertionError):
                paths(bad)

    def test_transport(self):
        rows = transport()
        self.assertEqual(interruptions(rows), '12 transport groups, 113 interruptions')
        for missing in range(len(rows)):
            with self.assertRaises(AssertionError):
                interruptions(rows[:missing] + rows[missing+1:])
        for drop in ('before-status,', 'unpack,', 'uri-second', 'negotiation,', 'bundle-uri,', 'exit 0'):
            with self.assertRaises(AssertionError):
                interruptions([row.replace(drop, '') for row in rows])

    @patch('overlap_results.print')
    def test_archive(self, _print):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            data = {'overlap.txt': registry(), 'path-overlap.txt': schedules(), 'interrupt.txt': transport()}
            with zipfile.ZipFile(root/'results.zip', 'w') as archive:
                for name, rows in data.items():
                    (root/name).write_text('\n'.join(rows))
                    archive.write(root/name, name)
            audit(root)
            audit(root/'results.zip')
            (root/'interrupt.txt').unlink()
            (root/'overlap.txt').write_text('')
            with self.assertRaisesRegex(AssertionError, 'overlap.txt: .*interrupt.txt:'):
                audit(root)
            with patch.object(zipfile.ZipFile, 'namelist', return_value=[*data, 'interrupt.txt']):
                with self.assertRaisesRegex(AssertionError, 'expected one interrupt.txt'):
                    audit(root/'results.zip')


if __name__ == '__main__':
    unittest.main()
