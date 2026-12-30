"""Offline controls for the six archived core.fsync partitions."""
from contextlib import redirect_stdout
from io import BytesIO, StringIO
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
import warnings
from zipfile import ZIP_DEFLATED, ZipFile

from durability_results import audit, policy, review


ARM = 'ubuntu-24.04-arm'
X64 = 'ubuntu-24.04'
MAC = 'macos-26'


def sample(shard):
    return ''.join(f'PASS durability {policy(number)} {method}\n'
                   for number in range(shard, 71, 6)
                   for method in ('default', 'fsync', 'writeout-only', 'batch')).encode()


class DurabilityResults(unittest.TestCase):
    def test_independent_component_masks(self):
        # Git adds positive matches after removing defaults. A prefix may match multiple names.
        bits = {'loose-object': 1, 'pack': 2, 'pack-metadata': 4, 'commit-graph': 8,
                'index': 16, 'reference': 32, 'all': 63}
        for mask in range(64):
            positive = negative = 0
            for term in policy(mask).split(','):
                for name, bit in bits.items():
                    if name.startswith(term.removeprefix('-')):
                        if term.startswith('-'):
                            negative |= bit
                        else:
                            positive |= bit
            self.assertEqual((14 & ~negative) | positive, mask, policy(mask))
        self.assertEqual([policy(i) for i in range(64, 71)],
                         ['default', 'none', 'objects', 'derived-metadata', 'committed', 'added', 'all'])

    def test_each_missing_row_and_reordered_methods(self):
        for shard in range(6):
            rows = sample(shard).splitlines(keepends=True)
            self.assertEqual(review(iter(rows), shard), 44 if shard == 5 else 48)
            for i in range(len(rows)):
                with self.subTest(shard=shard, i=i), self.assertRaises(ValueError):
                    review(iter(rows[:i] + rows[i+1:]), shard)
            for replacement in (rows[:1]*2, rows[1::-1], rows[4:6]):
                with self.assertRaises(ValueError):
                    review(iter(replacement + rows[2:]), shard)

    def test_no_credit_for_damage_or_after_failure(self):
        data = sample(0)
        for bad in (data[:-1], data.replace(b'-all ', b'none ', 1), data.replace(b'PASS', b'FAIL', 1),
                    data + b'Traceback\n', data + data, b'\xff\n' + data, sample(1)):
            with self.assertRaises(ValueError):
                review(BytesIO(bad), 0)

    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

    def save(self, platform, shard, *members):
        path = self.root / f'writer-errors-{platform}-{shard}.zip'
        with ZipFile(path, 'w') as archive:
            archive.writestr('sha1-files.log', 'unrelated writer outcome')
            for data in members:
                archive.writestr('durability.log', data)
        return path

    def check(self, platform, ok, expected):
        with redirect_stdout(StringIO()) as output:
            self.assertEqual(audit(self.root, platform), ok)
        self.assertIn(expected, output.getvalue())

    def test_platform_isolation_and_volume(self):
        for shard in range(6):
            self.save(ARM, shard, sample(shard))
            if shard != 5:
                self.save(X64, shard, sample(shard))
        self.save(X64, 'volume')
        self.check(ARM, True, '284/284')
        self.check(X64, False, '240/284')
        self.check(MAC, False, '0/284')
        self.save(X64, 5, sample(5))
        self.check(X64, True, '284/284')

    def test_only_first_six_shards_supply_receipts(self):
        for shard in range(24):
            self.save(MAC, shard, *([sample(shard)] if shard < 6 else []))
        self.check(MAC, True, '284/284')
        self.save(MAC, 23, sample(5))
        self.check(MAC, False, 'unexpected durability partition')
        self.save(MAC, 23)
        self.save(MAC, '05', sample(5))
        self.check(MAC, False, 'noncanonical')

    def test_damaged_partition_does_not_erase_siblings(self):
        for shard in range(6):
            self.save(ARM, shard, sample(shard))
        with warnings.catch_warnings():
            warnings.simplefilter('ignore', UserWarning)
            self.save(ARM, 0, sample(0), sample(0))
        self.check(ARM, False, '236/284')
        self.save(ARM, 0, b'X' * 10000)
        self.check(ARM, False, 'unexpected row 1')
        self.save(ARM, 0).write_bytes(b'bad zip')
        self.check(ARM, False, '236/284')
        path = self.save(ARM, 0)
        self.check(ARM, False, 'expected one durability.log')
        with ZipFile(path, 'w', compression=ZIP_DEFLATED) as archive:
            archive.writestr('durability.log', sample(0))
        with path.open('r+b') as stream:
            stream.seek(30 + len('durability.log'))  # First block after the local header and name.
            stream.write(b'\x07')  # Reserved DEFLATE block type.
        self.check(ARM, False, '236/284')


if __name__ == '__main__':
    unittest.main()
