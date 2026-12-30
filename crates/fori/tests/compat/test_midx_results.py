"""Synthetic log controls for the independent MIDX receipt reader."""
from contextlib import redirect_stdout
from io import StringIO
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from zipfile import ZipFile

import midx_results as reader


KIND = 'sha1-files'
ARM = 'ubuntu-24.04-arm'
ORDINARY = "repack-rollup ENOSPC ('write', 1, 'tmp', 28)"


def rows(kind=KIND):
    # Independent close order: compact starts with a flat guard; detached never moves a chain.
    pack = '.git/objects/pack/'
    layer = pack + 'multi-pack-index.d/'
    chain = 'multi-pack-index-chain.lock'
    guard = 'multi-pack-index.lock'
    paths = {guard: pack + guard, chain: layer + chain}
    for case, order in [('write', ['.midx', '.rev', '.bitmap', chain]),
                        ('detached', ['.midx', '.rev', '.bitmap']),
                        ('compact', [guard, '.midx', '.rev', '.bitmap', chain])]:
        for mode, sequence in [('new', order), ('adopt', [p for p in order if p != '.midx'])]:
            for n, purpose in enumerate(sequence, 1):
                path = paths.get(purpose, layer + 'tmp')
                for error in (28, 5):
                    yield f"verified MIDX repack-rollup {case} ('{mode}', '{purpose}', ('close', {n}, '{path}', {error}))"
    yield f"repack-rollup {kind} baseline {{'write': 1}}"
    yield 'site trials repack-rollup 1'
    yield 'verified site ' + ORDINARY
    yield 'I/O writers 1 planned 43 passed 43 failures 0'


class MidxResults(unittest.TestCase):
    def test_complete(self):
        self.assertTrue(reader.review(rows(), KIND))
        self.assertEqual(list(reader.schedule()), list(rows())[:42])

    def test_reject_every_missing_or_duplicated_close(self):
        lines = list(rows())
        for i in range(42):
            with self.subTest(i=i), self.assertRaises(ValueError):
                reader.review(lines[:i] + lines[i+1:], KIND)
            with self.subTest(i=i), self.assertRaises(ValueError):
                reader.review(lines[:i+1] + lines[i:], KIND)

    def test_same_totals_wrong_sites(self):
        lines = list(rows())
        for before, after in [("'adopt'", "'new'"), ("'.bitmap'", "'.rev'"), ('close', 'fsync'),
                              ('multi-pack-index.d/tmp', 'tmp'), ('28))', '5))'),
                              ("'close', 2", "'close', 1"), ('detached', 'compact'),
                              ('multi-pack-index-chain.lock', 'multi-pack-index.lock')]:
            changed = [line.replace(before, after) for line in lines]
            self.assertNotEqual(changed, lines)
            with self.subTest(before=before), self.assertRaises(ValueError):
                reader.review(changed, KIND)
        lines[0], lines[1] = lines[1], lines[0]
        with self.assertRaises(ValueError):
            reader.review(lines, KIND)

    def test_summary_and_baseline(self):
        lines = list(rows())
        for bad in (lines[:-1], lines + ['trailing'], lines[:-4] + lines[-1:],
                    lines[:-3] + lines[-1:], lines[:-1] + ['I/O writers 1 planned 42 passed 42 failures 0'],
                    ['verified retirement other trial'] + lines,
                    lines[:-1] + ['FAIL MIDX setup repack-rollup compact error',
                                  'I/O writers 1 planned 43 passed 43 failures 1']):
            with self.assertRaises(ValueError):
                reader.review(bad, KIND)
        with self.assertRaises(ValueError):
            reader.review(rows('sha256-files'), KIND)

    def test_ordinary_failure_is_separate(self):
        lines = list(rows())[:-2] + ['FAIL ' + ORDINARY + ' RuntimeError()',
                                    'I/O writers 1 planned 43 passed 42 failures 1']
        self.assertTrue(reader.review(lines, KIND))

    def test_failure_only_archive_still_needs_planner(self):
        lines = list(rows())[:-3] + ['FAIL ' + ORDINARY + ' RuntimeError()',
                                    'I/O writers 1 planned 43 passed 42 failures 1']
        with self.assertRaisesRegex(ValueError, 'trial inventory'):
            reader.review(lines, KIND)

    def test_no_cross_platform_or_duplicate_credit(self):
        with TemporaryDirectory() as td, redirect_stdout(StringIO()):
            root = Path(td)

            def archive(system, n, kinds):
                with ZipFile(root / f'writer-errors-{system}-{n}.zip', 'w') as z:
                    for kind in kinds:
                        z.writestr(kind + '.log', '\n'.join(rows(kind)) + '\n')

            archive(ARM, 0, reader.KINDS[:2])
            archive('macos-26', 1, reader.KINDS[2:])
            self.assertFalse(reader.audit(root, ARM))
            archive(ARM, 1, reader.KINDS[2:])
            self.assertTrue(reader.audit(root, ARM))
            self.assertFalse(reader.audit(root, 'macos-26'))
            archive(ARM, 2, [KIND])
            with self.assertRaises(ValueError):
                reader.audit(root, ARM)


if __name__ == '__main__':
    unittest.main()
