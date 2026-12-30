"""Full GC storage comparisons across independently encoded packs."""
import hashlib
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

import gc_faults
import late_retry
import overlap
import writers


@unittest.skipUnless(overlap.GIT.is_file(), 'requires the comparison Git')
class Outputs(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.base = Path(tmp.name).resolve()
        # As in the writer trials, every copy starts with the seed index, not
        # a freshly refreshed index referring to the current directory's inodes.
        seed = overlap.Repo(self.base/'seed', overlap.GIT, {}, True, algorithm='sha1')
        self.repo = overlap.Repo(self.base/'original', overlap.GIT, {}, True, seed=seed)

    def image(self, repo):
        return gc_faults.outputs(repo, repo.root, 'sha1', writers.retry_state(repo, 'sha1'))

    def repack(self, repo, level):
        repo.git(f'-c pack.compression={level} -c pack.writeReverseIndex=true repack -adF')
        repo.git('update-server-info')
        pack, = repo.packs.glob('*.pack')
        return pack

    def test_different_encodings_require_complete_index_and_exact_advertisement(self):
        other = overlap.Repo(self.base/'other', overlap.GIT, {}, True, seed=self.repo)
        left = self.repack(self.repo, 0)
        right = self.repack(other, 9)
        self.assertNotEqual(left.name, right.name)
        expected = self.image(self.repo)
        self.assertEqual(self.image(other), expected)
        ad = other.dot/'objects/info/packs'
        correct = ad.read_bytes()
        for invalid in (correct[:-1], correct+correct, f'P {left.name}\n\n'.encode()):
            ad.write_bytes(invalid)
            with self.assertRaisesRegex(RuntimeError, 'advertised the wrong pack'):
                self.image(other)
        ad.write_bytes(correct)
        right.chmod(0o644)
        self.assertNotEqual(self.image(other), expected)

    def test_unreadable_or_ambiguous_storage_is_not_a_match(self):
        with self.assertRaisesRegex(RuntimeError, 'unreadable GC object inventory'):
            gc_faults.outputs(self.repo, self.repo.root, 'sha1', {'objects': {'error': b'failed'}})
        pack = self.repack(self.repo, 1)
        image = writers.retry_state(self.repo, 'sha1')
        extra = self.repo.packs/'pack-extra.pack'
        extra.touch()
        with self.assertRaisesRegex(RuntimeError, 'unexpected GC pack count'):
            gc_faults.outputs(self.repo, self.repo.root, 'sha1', image)
        extra.unlink()
        rev = pack.with_suffix('.rev')
        rev.unlink()
        rev.symlink_to(pack.name)
        with self.assertRaisesRegex(RuntimeError, 'non-regular GC pack component'):
            gc_faults.outputs(self.repo, self.repo.root, 'sha1', image)

    def test_reverse_positions_are_checked_even_with_a_valid_checksum(self):
        rev = self.repack(self.repo, 1).with_suffix('.rev')
        before = self.image(self.repo)
        raw = rev.read_bytes()
        rev.chmod(0o644)
        body = raw[:12] + raw[16:20] + raw[12:16] + raw[20:-20]
        rev.write_bytes(body + hashlib.sha1(body).digest())
        with self.assertRaisesRegex(AssertionError, 'verify-pack'):
            self.image(self.repo)
        rev.unlink()
        with self.assertRaises(FileNotFoundError):
            self.image(self.repo)
        self.assertIn('installed pack', before)

    def test_loose_and_unpublished_files_are_not_hidden_by_object_equality(self):
        original = self.image(self.repo)
        self.assertTrue(original['loose objects'])
        for path in (self.repo.packs/'draft', self.repo.dot/'reftable/draft', self.repo.dot/'info/refs'):
            path.write_bytes(b'data')
            changed = self.image(self.repo)
            self.assertEqual(original['objects'], changed['objects'])
            self.assertNotEqual(original, changed)
            path.unlink()
        ad = self.repo.dot/'objects/info/packs'
        ad.write_bytes(b'P missing.pack\n\n')
        with self.assertRaisesRegex(RuntimeError, 'advertised a missing pack'):
            self.image(self.repo)
        ad.unlink()
        self.repack(self.repo, 1)
        packed = self.image(self.repo)
        self.assertEqual(original['objects'], packed['objects'])
        self.assertEqual(packed['loose objects'], [])

    def test_maintenance_cannot_change_unrelated_files(self):
        first = late_retry.state(self.repo, 'sha1', gc=True)
        run = self.repo.run

        def damage(command, *args, **kwargs):
            result = run(command, *args, **kwargs)
            if command == 'pack-refs --auto':
                (kwargs['cwd']/'.git/description').write_bytes(b'changed')
            return result

        with patch.object(self.repo, 'run', side_effect=damage):
            with self.assertRaisesRegex(RuntimeError, 'maintenance changed GC outputs'):
                late_retry.maintenance(self.repo, 'sha1', first)
        self.assertEqual(first, late_retry.state(self.repo, 'sha1', gc=True))
