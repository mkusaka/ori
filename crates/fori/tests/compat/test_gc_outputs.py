"""Full GC storage comparisons across independently encoded packs."""
import errno
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import patch
import zlib

import gc_faults
import io_errors
import late_retry
import overlap
import retry_tables
import writers


class Drafts(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        base = Path(tmp.name).resolve()
        self.repo = SimpleNamespace(base=base, root=base/'repo')
        self.log = base/'io.log'
        self.pack = {'pack-one.'+ext: (0o100444, bytes(size))
                     for ext, size in [('pack', 428), ('rev', 76), ('idx', 1240)]}
        self.paths = [f'.git/objects/pack/tmp_fori_123_{i}' for i in range(4)]
        pack, rev, idx, keep = self.paths
        self.rows = [('write:428', pack), ('write:76', rev), ('write:1240', idx),
                     ('fsync:428', pack), ('close:428', pack), ('fsync:76', rev), ('close:76', rev),
                     ('fsync:1240', idx), ('close:1240', idx), ('write:31', keep), ('write:1', keep),
                     ('close:32', keep)]

    def trace(self, rows, selected=None, *, unwind=None):
        prefix = [('write', 'other')]*23 + [('close', 'other')]*19
        records = [row for row in prefix + rows if not selected or row[0].partition(':')[0] == selected]
        self.log.write_bytes(b''.join(f'{op} {name}'.encode().ljust(1024, b'\0') for op, name in records))
        return list(io_errors.sites(self.log, self.repo.root, 'gc-full', unwind=unwind))

    def test_interposer_records_attempt_not_result_and_stays_opt_in(self):
        base, root = self.repo.base, self.repo.root
        trace = overlap.build_trace(base, io_errors=True)
        exe = io_errors.build_control(base)
        draft = root/self.paths[0]
        draft.parent.mkdir(parents=True)
        draft.touch()
        args = [exe, 'writeback', draft]
        env = dict(os.environ, OV_IO_GC_DRAFTS='1')
        for settings, tags in [(os.environ, ['write', 'close']), (env, ['write:10', 'close:10'])]:
            proc, events = io_errors.run(trace, base, root, args, settings, b'', None, 'gc-full')
            proc.check_returncode()
            self.assertEqual([op for op, _ in io_errors.records(self.log, root)], tags)
            self.assertEqual(events, [(op, 1, '.git/objects/pack/tmp') for op in ('write', 'close')])
        hit = (*events[0], errno.ENOSPC)
        proc, events = io_errors.run(trace, base, root, args, env, b'', hit, 'gc-full', full=True)
        self.assertEqual(proc.returncode, 2)
        self.assertEqual(draft.read_bytes(), b'')
        self.assertEqual(events, [hit[:3]])
        self.assertEqual(list(io_errors.records(self.log, root)), [('write:10', self.paths[0])])

    def test_clean_trace_and_each_filtered_cut(self):
        events = self.trace(self.rows)
        gc_faults.check_drafts(self.repo, events, self.pack, None)
        for event in events[-12:]:
            op, nth, _ = event
            filtered = self.trace(self.rows, op)
            self.assertEqual(filtered[nth-1], event)
            if gc_faults.draft_unwind(event):
                rows = self.unwound(nth)
                filtered = self.trace(rows, 'close', unwind=nth)
            else:
                filtered = filtered[:nth]
            gc_faults.check_drafts(self.repo, filtered, self.pack, (*event, 5))

    def test_server_write_requires_all_prior_pack_lengths(self):
        rows = [row for row in self.rows if row[0].startswith('write')]+[('write', '.git/info/tmp_fori_123_4')]
        events = self.trace(rows, 'write')
        site = (*events[-1], errno.EIO)
        gc_faults.check_drafts(self.repo, events, self.pack, site)
        for i in range(5):
            bad = rows.copy()
            bad[i] = 'write:99', rows[i][1]
            self.assertEqual(events, self.trace(bad, 'write'))
            with self.assertRaisesRegex(RuntimeError, 'wrong GC draft length'):
                gc_faults.check_drafts(self.repo, events, self.pack, site)

    def unwound(self, nth):
        return [(tag if i <= nth else tag.replace('close:', 'close:unlinked:'), path)
                for i, (tag, path) in enumerate(self.rows[4:9:2], 20)]

    def test_unlink_witness_is_only_for_remaining_drafts_after_the_hit(self):
        for nth in (20, 21):
            site = ('close', nth, '.git/objects/pack/tmp', errno.EIO)
            rows = self.unwound(nth)
            with self.assertRaisesRegex(RuntimeError, 'invalid GC draft record'):
                self.trace(rows, 'close')
            for i, (tag, path) in enumerate(rows):
                for bad in [(tag, path+' (deleted)'), (tag, self.paths[(i+1) % 3]),
                            (tag+'0', path), (tag, path.replace('123', '321')),
                            (tag.replace(':unlinked', '') if i+20 > nth else 'close:unlinked:76', path)]:
                    changed = rows[:i]+[bad]+rows[i+1:]
                    with self.subTest(nth=nth, bad=bad), self.assertRaisesRegex(RuntimeError, 'GC draft'):
                        gc_faults.check_drafts(self.repo, self.trace(changed, 'close', unwind=nth), self.pack, site)
            for bad in (rows[:-1], rows+[rows[-1]], rows[:1]+rows[2:]+rows[1:2]):
                with self.assertRaisesRegex(RuntimeError, 'GC draft'):
                    gc_faults.check_drafts(self.repo, self.trace(bad, 'close', unwind=nth), self.pack, site)

    def test_interposer_requires_the_original_unlinked_descriptor(self):
        program = r'''
#include <errno.h>
#include <fcntl.h>
#include <unistd.h>
int main(int argc, char **argv) {
    int fd[3];
    char mode = *argv[1];
    for (int i = 0; i < 3; i++) {
        fd[i] = open(argv[i+2], O_CREAT|O_WRONLY|O_TRUNC, 0600);
        if (fd[i] < 0 || write(fd[i], "abc", i+1) != i+1) return 1;
    }
    if (close(fd[0]) != -1 || errno != EIO) return 2;
    if (mode == 'a' && link(argv[3], "alias")) return 3;
    if (mode == 'r') {
        if (unlink(argv[3])) return 4;
        int other = open(argv[3], O_WRONLY|O_CREAT, 0600);
        if (ftruncate(other,2) || dup2(other,fd[1]) != fd[1]) return 4;
    }
    if (mode == 'd') fd[1] = dup(fd[1]);
    if (mode == 's' && ftruncate(fd[1], 1)) return 5;
    if (mode != 'l' && unlink(argv[3])) return 6;
    if (close(fd[1]) || unlink(argv[4]) || close(fd[2])) return 7;
    return 0;
}
'''
        base = self.repo.base
        trace = overlap.build_trace(base, io_errors=True)
        exe = base/'draft'
        subprocess.run(['cc', '-x', 'c', '-', '-o', exe], input=program.encode(), check=True)
        for mode in ('normal', 'linked', 'alias', 'reuse', 'dup', 'short'):
            root = base/mode
            (root/'.git/objects/pack').mkdir(parents=True)
            self.log.write_bytes(b'')
            env = dict(os.environ, **trace, OV_IO_GC_DRAFTS='close', OV_IO_LOG=str(self.log), OV_IO_OP='close',
                       OV_IO_NTH='1', OV_IO_ERR=str(errno.EIO), OV_IO_HIT=str(root/'hit'))
            result = subprocess.run([exe, mode, *self.paths[:3]], cwd=root, env=env)
            self.assertTrue((root/'hit').is_dir())
            self.assertEqual(result.returncode, 0 if mode == 'normal' else 125, mode)
            tags = [tag for tag, _ in io_errors.records(self.log, root)]
            self.assertEqual(tags, ['close:1']+(['close:unlinked:2', 'close:unlinked:3'] if mode == 'normal' else []))

    def test_normalized_trace_cannot_distinguish_swapped_drafts(self):
        events = self.trace(self.rows)
        for i, j in [(0, 1), (1, 2), (3, 5), (4, 8), (9, 10)]:
            rows = self.rows.copy()
            rows[i], rows[j] = rows[j], rows[i]
            self.assertEqual(events, self.trace(rows))
            with self.assertRaisesRegex(RuntimeError, 'GC draft'):
                gc_faults.check_drafts(self.repo, events, self.pack, None)
            op, nth, target = events[42+i]
            filtered = self.trace(rows, op)
            with self.assertRaisesRegex(RuntimeError, 'GC draft'):
                gc_faults.check_drafts(self.repo, filtered, self.pack, (op, nth, target, 28))

    def test_right_length_on_wrong_name_is_not_a_witness(self):
        for i, name in [(1, self.paths[0]), (5, self.paths[2]), (7, self.paths[2]+'0'),
                        (10, self.paths[0]), (11, self.paths[3].replace('123', '321'))]:
            rows = self.rows.copy()
            rows[i] = rows[i][0], name
            with self.assertRaisesRegex(RuntimeError, 'GC draft'):
                gc_faults.check_drafts(self.repo, self.trace(rows), self.pack, None)

    def test_git_self_requires_all_three_git_drafts_and_never_substitutes_for_native(self):
        git = [('write', i, f'.git/objects/pack/tmp_{ext}_#')
               for i, ext in enumerate(('pack', 'pack', 'idx', 'idx', 'rev', 'rev'), 17)]
        trials = list(io_errors.replays('gc-full', git, git_self=True))
        self.assertEqual([site for site, _, full in trials if full], git)
        self.assertEqual([site for site, _, full in trials if not full], git)
        for i in (0, 2, 4):
            with self.assertRaisesRegex(RuntimeError, 'missing full disk target'):
                list(io_errors.replays('gc-full', git[:i] + git[i+2:], git_self=True))
        with self.assertRaisesRegex(RuntimeError, 'missing full disk target'):
            list(io_errors.replays('gc-full', git))

    def test_size_tags_are_only_for_pack_drafts(self):
        for tag, path in [('close:0', '.git/index.lock'), ('link:1', self.paths[0]),
                          ('write:-1', self.paths[0]), ('fsync:', self.paths[1])]:
            with self.assertRaisesRegex(RuntimeError, 'invalid GC draft record'):
                self.trace([(tag, path)])

    def test_missing_or_ambiguous_measurement(self):
        for i, tag in [(0, 'write'), (2, 'write:0'), (3, 'fsync:427'), (11, 'close:31')]:
            rows = self.rows.copy()
            rows[i] = tag, rows[i][1]
            with self.assertRaisesRegex(RuntimeError, 'wrong GC draft length'):
                gc_faults.check_drafts(self.repo, self.trace(rows), self.pack, None)
        with self.assertRaisesRegex(RuntimeError, 'incomplete GC draft trace'):
            gc_faults.check_drafts(self.repo, self.trace(self.rows[:-1]), self.pack, None)
        self.pack['pack-one.idx'] = self.pack['pack-one.rev']
        with self.assertRaisesRegex(RuntimeError, 'ambiguous GC draft lengths'):
            gc_faults.check_drafts(self.repo, self.trace(self.rows), self.pack, None)


class Publication(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        dot = Path(tmp.name).resolve()/'.git'
        self.repo = SimpleNamespace(dot=dot, packs=dot/'objects/pack')
        self.repo.packs.mkdir(parents=True)
        self.clean = {'repo/.git/'+name: (0o100644, name.encode()) for name in gc_faults.ADS}
        self.clean['repo/.git/objects/info/packs'] = 0o100644, b'P pack-one.pack\n\n'
        self.pack = {'pack-one.'+ext: (0o100444, ext.encode()) for ext in ('pack', 'rev', 'idx')}
        self.events = [('link', n, '.git/objects/pack/pack-one.'+ext)
                       for n, ext in enumerate(('pack', 'keep', 'rev', 'idx'), 6)]
        self.events.extend(('rename', n, '.git/'+name) for n, name in enumerate(gc_faults.ADS, 7))
        self.plan = gc_faults.storage_plan(self.events, self.clean, self.pack)

    def install(self, files):
        for name, (mode, data) in files.items():
            path = self.repo.packs/name
            path.write_bytes(data)
            path.chmod(mode & 0o777)

    def test_only_earlier_publications_survive_each_cut(self):
        stages = [((), 0), (('pack',), 0), (('pack',), 0), (('pack', 'rev'), 0),
                  (('pack', 'rev', 'idx'), 0), (('pack', 'rev', 'idx'), 1), (('pack', 'rev', 'idx'), 2)]
        for event, (suffixes, count) in zip(self.events, stages, strict=True):
            files, published = self.plan[event]
            self.assertEqual(tuple(files), tuple('pack-one.'+ext for ext in suffixes))
            self.assertEqual(published, count)
        for i, event in enumerate(self.events):
            for replacement in ([], [event, event], [(event[0], event[1], event[2]+'.wrong')]):
                with self.subTest(event=event, replacement=replacement), self.assertRaises(RuntimeError):
                    gc_faults.storage_plan(self.events[:i]+replacement+self.events[i+1:], self.clean, self.pack)
        with self.assertRaisesRegex(RuntimeError, 'pack baseline'):
            gc_faults.storage_plan(self.events, self.clean | {'repo/.git/objects/info/packs': (420, b'')}, self.pack)

    def test_unindexed_pack_and_loose_generation_before_index_link(self):
        from upkeep_late_gc import loose_inputs
        obj = self.repo.dot/'objects/ab/cd'
        obj.parent.mkdir()
        obj.write_bytes(b'loose')
        loose = loose_inputs(self.repo)
        event = self.events[3]
        installed, _ = self.plan[event]
        self.install(installed)

        def validate():
            gc_faults.check_storage(self.repo, self.clean, {}, loose, self.plan[event], event)

        validate()
        path = self.repo.packs/'pack-one.rev'
        path.chmod(0o644)
        with self.assertRaisesRegex(RuntimeError, 'pack inventory'):
            validate()
        path.write_bytes(b'bad')
        path.chmod(0o444)
        with self.assertRaisesRegex(RuntimeError, 'pack inventory'):
            validate()
        path.unlink()
        with self.assertRaisesRegex(RuntimeError, 'pack inventory'):
            validate()
        self.install({path.name: self.pack[path.name]})
        copy = obj.with_name('peer')
        copy.write_bytes(obj.read_bytes())
        copy.replace(obj)
        with self.assertRaisesRegex(RuntimeError, 'loose object generations'):
            validate()

    def test_early_and_lost_advertisements_and_damaged_retry(self):
        self.install(self.pack)
        event = self.events[-1]
        image = self.clean.copy()
        del image['repo/.git/objects/info/commit-graph']

        def validate(actual):
            gc_faults.check_storage(self.repo, self.clean, actual, {'previous': b'input'}, self.plan[event], event)

        validate(image)
        for wrong in (self.clean, {}, image | {'repo/.git/reftable/draft': (0o100600, b'')},
                      image | {'repo/.git/info/refs': (0o100644, b'wrong')}):
            with self.assertRaisesRegex(RuntimeError, 'publication prefix'):
                validate(wrong)
        for name in gc_faults.ADS:
            path = self.repo.dot/name
            path.parent.mkdir(exist_ok=True)
            mode, data = self.clean['repo/.git/'+name]
            path.write_bytes(data)
            path.chmod(mode & 0o777)
        gc_faults.check_retried(self.repo, self.clean, self.pack)
        os.link(path, self.repo.dot/'alias')
        with self.assertRaisesRegex(RuntimeError, 'wrong GC output after retry'):
            gc_faults.check_retried(self.repo, self.clean, self.pack)
        path.unlink()
        with self.assertRaisesRegex(RuntimeError, 'missing GC output after retry'):
            gc_faults.check_retried(self.repo, self.clean, self.pack)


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

    def test_next_gc_preserves_unrelated_files_and_existing_advertisements(self):
        import gc_recovery as recovery
        repo = self.repo
        repo.git('config gc.reflogExpire all')
        repo.git('config gc.reflogExpireUnreachable all')
        seed = gc_faults.physical(repo.root)
        repo.git('gc --quiet')
        packed = gc_faults.physical(repo.root)
        recovery.recovery_files(seed, packed, native=False)
        repo.git('gc --quiet')
        after = gc_faults.physical(repo.root)
        recovery.recovery_files(packed, after, native=False)
        # A successful Git repack can replace a pack with the same name.
        # A native retry on the packed input retains all three components.
        for path in (Path('.git/config'), Path('.git/index'), Path('.git/info/refs'),
                     Path('.git/objects/info/packs'), Path('.git/objects/pack')):
            entry = after[path]
            replaced = after | {path: (entry[0], 0, *entry[2:])}
            with self.subTest(path=path), self.assertRaisesRegex(AssertionError, 'changed GC recovery file'):
                recovery.recovery_files(packed, replaced, native=False)
        for path in packed:
            if path.parent != Path('.git/objects/pack'):
                continue
            entry = packed[path]
            replaced = packed | {path: (entry[0], 0, *entry[2:])}
            recovery.recovery_files(packed, replaced, native=False)
            with self.subTest(path=path), self.assertRaisesRegex(AssertionError, 'changed GC recovery file'):
                recovery.recovery_files(packed, replaced, native=True)
        extra = after | {Path('.git/objects/pack/unlisted.rev'): after[Path('.git/config')]}
        with self.assertRaisesRegex(AssertionError, 'wrong recovery pack files'):
            recovery.recovery_files(packed, extra, native=False)

    def test_only_published_tables_can_change_before_packing(self):
        import gc_recovery as recovery
        repo = self.repo
        repo.env['GIT_TEST_REFTABLE_AUTOCOMPACTION'] = '0'
        before = gc_faults.physical(repo.root)
        repo.git('update-ref refs/heads/next HEAD')
        after = gc_faults.physical(repo.root)
        recovery.recovery_files(before, after, native=True, packed=False)
        manifest = Path('.git/reftable/tables.list')
        retained = manifest.with_name(before[manifest][-1].splitlines()[0].decode())
        obj = next((repo.dot/'objects').glob('??/*')).relative_to(repo.root)
        for path in (retained, obj, Path('.git/objects'), Path('.git/config')):
            entry = after[path]
            changed = after | {path: (entry[0], 0, *entry[2:])}
            with self.subTest(path=path), self.assertRaisesRegex(AssertionError, 'changed GC recovery file'):
                recovery.recovery_files(before, changed, native=True, packed=False)
        for path in (Path('.git/reftable/leak.ref'), Path('.git/info/refs')):
            with self.assertRaisesRegex(AssertionError, 'changed GC recovery file'):
                recovery.recovery_files(before, after | {path: after[retained]}, native=True, packed=False)

    def test_recovery_copy_is_private_and_exact_before_maintenance(self):
        original = gc_faults.physical(self.repo.root)
        copy = shutil.copytree(self.repo.root, self.base/'copy')
        gc_faults.check_copy(original, copy)
        with self.assertRaisesRegex(RuntimeError, 'changed or reused'):
            gc_faults.check_copy(original, self.repo.root)
        obj = next((copy/'.git/objects').glob('??/*'))
        os.link(obj, self.base/'alias')
        with self.assertRaisesRegex(RuntimeError, 'shared GC recovery input'):
            gc_faults.check_copy(original, copy)
        (self.base/'alias').unlink()
        obj.chmod(0o644)
        with self.assertRaisesRegex(RuntimeError, 'changed or reused'):
            gc_faults.check_copy(original, copy)
        obj.unlink()
        obj.symlink_to(self.repo.root/obj.relative_to(copy))
        with self.assertRaisesRegex(RuntimeError, 'unexpected physical entry'):
            gc_faults.check_copy(original, copy)
        gc_faults.check_source(original, self.repo.root)

    def test_table_directory_is_not_a_blanket_exception(self):
        stack = self.repo.dot/'reftable'
        manifest = stack/'tables.list'
        draft = stack/'draft'
        draft.write_bytes(b'private')
        before = gc_faults.physical(self.repo.root)
        for path in (manifest, draft):
            replacement = self.base/'replacement'
            shutil.copy2(path, replacement)
            replacement.replace(path)
            if path == manifest:
                gc_faults.check_maintenance(before, self.repo.root)
            else:
                with self.assertRaisesRegex(RuntimeError, 'maintenance replaced non-table input'):
                    gc_faults.check_maintenance(before, self.repo.root)

    def test_identical_object_set_is_not_an_unchanged_maintenance_copy(self):
        run = self.repo.run

        def damage(command, *args, **kwargs):
            result = run(command, *args, **kwargs)
            if command == 'pack-refs --auto':
                objects = kwargs['cwd']/'.git/objects'
                if packed:
                    path = next((objects/'pack').glob('*.pack'))
                    replacement = path.with_name('replacement')
                    shutil.copy2(path, replacement)
                    replacement.replace(path)
                else:
                    path = next(objects.glob('??/*'))
                    raw = path.read_bytes()
                    rewritten = zlib.compress(zlib.decompress(raw), level=0)
                    self.assertNotEqual(raw, rewritten)
                    mode = path.stat().st_mode
                    path.chmod(0o644)
                    path.write_bytes(rewritten)
                    path.chmod(mode)
            return result

        for packed in (False, True):
            if packed:
                self.repack(self.repo, 1)
            first = late_retry.state(self.repo, 'sha1', gc=True)
            self.assertEqual(late_retry.maintenance(self.repo, 'sha1', first), first)
            with patch.object(self.repo, 'run', side_effect=damage):
                with self.assertRaisesRegex(RuntimeError, 'maintenance replaced non-table input'):
                    late_retry.maintenance(self.repo, 'sha1', first)
            self.assertEqual(late_retry.state(self.repo, 'sha1', gc=True), first)

    def test_same_state_git_retry_cannot_repair_or_change_its_source(self):
        r = self.repo
        cmd, _ = writers.prepare(r, 'gc-full')
        r.git('branch keep-tip')
        r.git('config gc.reflogExpire all')
        r.git('config gc.reflogExpireUnreachable all')
        r.git(cmd)
        clean = writers.retry_state(r, 'sha1')
        original = gc_faults.physical(r.root)
        self.assertEqual(retry_tables.paired(r, 'gc-full', cmd, clean, 'sha1')[1], b'')
        gc_faults.check_source(original, r.root)
        git = r.git
        copytree = shutil.copytree
        retries = []

        def changed_input(src, dst, *args, **kwargs):
            result = copytree(src, dst, *args, **kwargs)
            if src == r.root:
                next((dst/'.git/objects/pack').glob('*.pack')).chmod(0o600)
            return result

        def run(command, *args, **kwargs):
            result = git(command, *args, **kwargs)
            if command == cmd:
                retries.append(command)
                path = next(r.packs.glob('*.idx'))
                replacement = self.base/'replacement'
                shutil.copy2(path, replacement)
                replacement.replace(path)
            return result

        with patch.object(r, 'git', side_effect=run):
            with patch.object(shutil, 'copytree', side_effect=changed_input):
                with self.assertRaisesRegex(RuntimeError, 'changed or reused GC recovery input'):
                    retry_tables.paired(r, 'gc-full', cmd, clean, 'sha1')
            self.assertEqual(retries, [])
            with self.assertRaisesRegex(RuntimeError, 'changed interrupted source'):
                retry_tables.paired(r, 'gc-full', cmd, clean, 'sha1')
            self.assertEqual(retries, [cmd])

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
