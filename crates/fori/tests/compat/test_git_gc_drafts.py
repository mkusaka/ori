"""Check both Git pack writes before comparing independent GC retries."""
import errno
import hashlib
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest

import gc_faults
import io_errors


class GitDrafts(unittest.TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        base = Path(temp.name).resolve()
        root = base/'repo'
        self.repo = SimpleNamespace(base=base, root=root, packs=root/'.git/objects/pack')
        self.repo.packs.mkdir(parents=True)
        self.rows = [('write', 'other')]*16 + [('close', 'other')]*18
        self.names = []
        for i, role in enumerate(('pack', 'idx', 'rev')):
            body = role.encode()*24
            data = body + hashlib.sha256(body).digest()
            name = 'pack-example.'+role
            self.install(name, data)
            path = f'.git/objects/pack/tmp_{role}_abcde{i}'
            self.names.append(path)
            self.rows.extend([(f'write:{len(body)}', path), ('write:32', path),
                              (f'fsync:{len(data)}', path), (f'close:{len(data)}', path)])
        self.pack = gc_faults.pack_image(self.repo)
        self.check(self.rows)
        self.assertEqual(len(self.pack), 3)
        for name in self.pack:
            (self.repo.packs/name).unlink()

    def install(self, name, data):
        path = self.repo.packs/name
        path.write_bytes(data)
        path.chmod(0o444)
        return path

    def trace(self, rows):
        log = self.repo.base/'io.log'
        log.write_bytes(b''.join(f'{op} {path}'.encode().ljust(1024, b'\0') for op, path in rows))
        return list(io_errors.sites(log, self.repo.root, 'gc-full'))

    def check(self, rows, site=None):
        return gc_faults.git_drafts(self.repo, 'sha256', self.trace(rows), self.pack, site)

    def cut(self, nth):
        for path in self.repo.packs.iterdir():
            path.unlink()
        rows = [row for row in self.rows if row[0].startswith('write')][:nth]
        for i, role in enumerate(('pack', 'idx', 'rev')):
            if nth < 17+2*i:
                break
            _, data = self.pack['pack-example.'+role]
            if nth == 17+2*i:
                data = b''
            elif nth == 18+2*i:
                data = data[:-32]
            self.install(Path(self.names[i]).name, data)
        return rows, (*self.trace(rows)[-1], errno.ENOSPC)

    def test_each_body_and_checksum_cut_and_retry(self):
        for nth in range(17, 23):
            rows, site = self.cut(nth)
            drafts = self.check(rows, site)
            self.assertEqual(len(drafts), (nth-17)//2+1)
            for name, (_, data) in self.pack.items():
                self.install(name, data)
            gc_faults.check_git_retry(self.repo, self.pack, drafts)

    def test_persistent_expiry_cut_identifies_the_later_pack_body(self):
        name = self.names[0]
        draft = self.install(Path(name).name, b'')
        result = SimpleNamespace(returncode=128, stdout=b'', stderr=(
            b"error: failed to run reflog\nfatal: sha1 file '"+name.encode()+b"' write error. Out of diskspace\n"))
        body = next(row for row in self.rows if row[1] == name)
        for nth in (5, 7, 8, 10, 11, 13, 14, 16):
            index = 6 if nth < 11 else 7
            low = 5 if nth in (8, 10, 14, 16) else index
            path = gc_faults.table((low, index)).replace('#.ref', 'abcdef12.temp.ABC123')
            target = gc_faults.LOCK if nth in (7, 10, 13, 16) else path
            rows = [('write', 'other')]*(nth-1)+[('write', target)]
            site = (*self.trace(rows)[-1], errno.ENOSPC)
            if nth < 11:
                next_index = 6 if nth <= 7 else 7
                rows.append(('write', gc_faults.table((next_index, next_index)).replace('#.ref', '12345678.temp.123abc')))

            def check(trace):
                return gc_faults.git_drafts(self.repo, 'sha256', self.trace(trace), self.pack, site, expiry_failure=result)

            with self.subTest(nth=nth):
                saved = check(rows+[body])
                self.assertEqual(list(saved), [Path(draft.name)])
                for bad in (rows, rows+[body, body], rows[:-1]+[body], rows+[('write:32', name)],
                            rows+[(body[0], name[:-1]+'x')]):
                    with self.assertRaises(RuntimeError):
                        check(bad)
        draft.chmod(0o644)
        draft.write_bytes(b'partial')
        draft.chmod(0o444)
        with self.assertRaisesRegex(RuntimeError, 'wrong interrupted Git GC drafts'):
            check(rows+[body])
        draft.rename(self.repo.base/'saved')
        self.install(draft.name, b'')
        for filename, (_, data) in self.pack.items():
            self.install(filename, data)
        with self.assertRaisesRegex(RuntimeError, 'changed Git GC draft'):
            gc_faults.check_git_retry(self.repo, self.pack, saved)

    def test_same_normalized_target_does_not_authorize_another_write(self):
        for nth in (18, 20, 22):
            rows, site = self.cut(nth)
            swapped = rows[:-2]+rows[-2:][::-1]
            self.assertEqual(self.trace(rows), self.trace(swapped))
            with self.assertRaisesRegex(RuntimeError, 'shifted Git GC draft'):
                self.check(swapped, site)
            changed = rows[:-1]+[('write:32', rows[-1][1][:-6]+'abcdef')]
            self.assertEqual(self.trace(rows), self.trace(changed))
            with self.assertRaisesRegex(RuntimeError, 'changed Git GC draft name'):
                self.check(changed, site)

    def test_filtered_sync_and_close_need_the_complete_component(self):
        for op in ('fsync', 'close'):
            rows = [row for row in self.rows if row[0].partition(':')[0] == op]
            site = (*self.trace(rows)[-1], errno.EIO)
            self.assertIsNone(self.check(rows, site))
            rows[-2] = op+':32', rows[-2][1]
            with self.assertRaisesRegex(RuntimeError, 'shifted Git GC draft'):
                self.check(rows, site)

    def test_missing_or_wrong_measurement(self):
        for index in range(-12, 0):
            rows = self.rows.copy()
            tag, path = rows[index]
            rows[index] = tag.partition(':')[0], path
            with self.assertRaisesRegex(RuntimeError, 'shifted Git GC draft'):
                self.check(rows)
        with self.assertRaisesRegex(RuntimeError, 'incomplete Git GC draft trace'):
            self.check(self.rows[:-1])
        self.pack['pack-example.idx'] = 0o100444, bytes(80)
        with self.assertRaisesRegex(RuntimeError, 'wrong Git GC checksum'):
            self.check(self.rows)

    def test_interrupted_contents_and_modes_are_independent_of_trace(self):
        for name in self.names:
            rows, site = self.cut(22)
            path = self.repo.root/name
            path.chmod(0o644)
            with self.assertRaisesRegex(RuntimeError, 'wrong interrupted Git GC drafts'):
                self.check(rows, site)
            path.write_bytes(bytes(path.stat().st_size))
            path.chmod(0o444)
            with self.assertRaisesRegex(RuntimeError, 'wrong interrupted Git GC drafts'):
                self.check(rows, site)

    def test_retry_cannot_replace_a_draft_or_omit_a_component(self):
        rows, site = self.cut(21)
        drafts = self.check(rows, site)
        with self.assertRaisesRegex(RuntimeError, 'wrong Git GC retry component'):
            gc_faults.check_git_retry(self.repo, self.pack, drafts)
        for name, (_, data) in self.pack.items():
            self.install(name, data)
        path = self.repo.root/self.names[-1]
        with path.open('rb'):
            path.unlink()
            self.install(path.name, b'')
            with self.assertRaisesRegex(RuntimeError, 'changed Git GC draft across retry'):
                gc_faults.check_git_retry(self.repo, self.pack, drafts)
