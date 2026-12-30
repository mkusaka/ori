"""Controls for private-volume evidence without creating a filesystem."""
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from zipfile import ZipFile

from volume_results import audit, blob_sites, review


KERNEL = ['PASS kernel ENOSPC smudge retry 0 {}', 'PASS kernel ENOSPC module-absorb retry 0 {}']
WRITERS = ['smudge', 'module-absorb']


def log(workers):
    rows = []
    for command in ('add', 'commit', 'stash'):
        for site in blob_sites(command, workers):
            if site.startswith('gc'):
                rows.append("writer/collector exits ['128', '0']")
            rows.append(f'PASS {command} {site}')
    return rows


class Volume(unittest.TestCase):
    def test_worker_boundaries(self):
        for workers in (2, 3, 4):
            rows = log(workers)
            self.assertEqual(review(KERNEL, rows, WRITERS),
                             {'add': 8 * workers + 8, 'commit': 8 * workers + 10, 'stash': 8 * workers + 10})
        self.assertIn('PASS add link:87:kill', log(3))
        with self.assertRaises(ValueError):
            review(KERNEL, log(1), WRITERS)

    def test_missing_or_shifted_site(self):
        rows = log(4)
        for i in range(len(rows)):
            with self.assertRaises(ValueError):
                review(KERNEL, rows[:i] + rows[i+1:], WRITERS)
        for site in ('PASS commit rename:refs/heads/main:kill', 'PASS stash volume', 'PASS add gc-private'):
            i = rows.index(site)
            with self.assertRaises(ValueError):
                review(KERNEL, rows[:i] + rows[i-1:i] + rows[i+1:], WRITERS)
        with self.assertRaises(ValueError):
            review(KERNEL, [r.replace("'128', '0'", "'0', '128'") for r in rows], WRITERS)

    def test_kernel_receipts_are_exact(self):
        for index, row in enumerate(KERNEL):
            for counters in ("{'both refused': 1}", "{'Git not stopped': 1}", "{'unmatched': 1}",
                             '{invalid}', '{} {}', '{ }', '{} ', ''):
                with self.subTest(index=index, counters=counters):
                    bad = KERNEL.copy()
                    bad[index] = row.replace('{}', counters)
                    with self.assertRaisesRegex(ValueError, WRITERS[index]):
                        review(bad, log(4), WRITERS)
            for bad in (KERNEL + [row], [row, row], [row]):
                with self.assertRaises(ValueError):
                    review(bad, log(4), WRITERS)

    def test_kernel_and_archive(self):
        for bad in (KERNEL[:-1], KERNEL[::-1], [KERNEL[0].replace('retry 0', 'retry 128'), KERNEL[1]]):
            with self.assertRaises(ValueError):
                review(bad, log(2), WRITERS)
        with TemporaryDirectory() as tmp:
            path = Path(tmp)/'volume.zip'
            with ZipFile(path, 'w') as z:
                z.writestr('volume.log', '\n'.join(KERNEL))
            with self.assertRaises(ValueError):
                audit(path, WRITERS)
            with ZipFile(path, 'a') as z:
                z.writestr('blobs.log', '\n'.join(log(4)))
            self.assertEqual(audit(path, WRITERS)['commit'], 42)


if __name__ == '__main__':
    unittest.main()
