"""Exercise control isolation without injecting a real process failure."""
from collections import Counter
from contextlib import nullcontext, redirect_stdout
import hashlib
from io import StringIO
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

import upkeep_faults as faults


class RecoveryControls(unittest.TestCase):
    def test_private_unlinks_are_counted_per_pinned_directory(self):
        with TemporaryDirectory() as tmp:
            base = Path(tmp).resolve()
            repo = SimpleNamespace(base=base, root=base / 'repo', env={})
            candidate = Path('candidate')
            paths = ['.git/objects/pack/tmp_fori_1_1', '.git/reftable/tmp_fori_1_2', '.git/objects/pack/tmp_fori_1_3']

            def run(args, *, env, **kwargs):
                names = (repo.root / p if '/' in p else p for p in paths)
                Path(env['OV_IO_LOG']).write_bytes(b''.join(f'unlink {p}'.encode().ljust(1024, b'\0') for p in names))
                proc = Mock(returncode=0)
                proc.communicate.return_value = (b'', b'')
                return nullcontext(proc)

            with patch.object(faults.subprocess, 'Popen', side_effect=run) as spawn, \
                    patch.object(faults.os, 'killpg', side_effect=ProcessLookupError):
                for tool in (candidate, faults.GIT):
                    for name, command in faults.COMMANDS.items():
                        targets = faults.execute(repo, {}, tool, command)
                        enabled = tool == candidate and name in ('gc', 'repack', 'maintenance')
                        self.assertEqual(spawn.call_args.kwargs['env'].get('OV_IO_UNLINK_AT'), '1' if enabled else None)
                        self.assertEqual([target[1] for target in targets], [1, 1, 2])
                paths[:] = ['tmp_fori_1_1']
                with self.assertRaisesRegex(AssertionError, 'unqualified private draft'):
                    faults.execute(repo, {}, candidate, faults.COMMANDS['gc'])
                paths[:] = ['.git/reftable/tmp_fori_1_2']
                with self.assertRaisesRegex(AssertionError, 'missing pack draft'):
                    faults.execute(repo, {}, candidate, faults.COMMANDS['gc'])

    def test_each_recovery_command_has_an_independent_ci_step(self):
        workflow = (Path(__file__).resolve().parents[4] / '.github/workflows/fori-upkeep.yml').read_text()
        job = workflow.split('\n  recovery:', 1)[1].split('\n  stress:', 1)[0]
        self.assertIn("&run-recovery ${{ !cancelled() && steps.oracle.outcome == 'success' }}", job)
        *steps, logs, expiry, upload, late = job.split('\n      - name: ')[1:]
        self.assertIn('if: ${{ !cancelled() }}', logs)
        self.assertIn('name: recovery-${{ matrix.kind }}', logs)
        self.assertIn('if-no-files-found: error', logs)
        paths = logs.split('path: |', 1)[1].split('if-no-files-found:', 1)[0].split()
        self.assertCountEqual(paths, [name + '.log' for name in faults.COMMANDS])
        self.assertIn('upkeep_late_gc.py" --kind \'${{ matrix.kind }}\'', late)
        for step in (expiry, upload, late):
            self.assertIn("if: ${{ !cancelled() && steps.oracle.outcome == 'success' && endsWith(matrix.kind, '-reftable') }}", step)
        self.assertIn('upkeep_expiry.py" --kind \'${{ matrix.kind }}\' --evidence gc-expiry.jsonl', expiry)
        self.assertIn('name: gc-expiry-${{ matrix.kind }}', upload)
        self.assertIn('path: gc-expiry.jsonl', upload)
        self.assertIn('if-no-files-found: error', upload)
        self.assertCountEqual([step.splitlines()[0] for step in steps], faults.COMMANDS.keys())
        for step in steps:
            name = step.splitlines()[0]
            self.assertIn('if: *run-recovery' if step != steps[0] else 'if: &run-recovery', step)
            self.assertIn('shell: bash', step)
            self.assertIn('python3 -u "$SUITE/upkeep_faults.py" --kind \'${{ matrix.kind }}\' --command '
                          + name + ' 2>&1 | tee ' + name + '.log', step)

    def test_failed_control_cannot_mask_candidate_effect(self):
        args = SimpleNamespace(kind='sha1-files', command='pack-refs', git_site=[1], site=[1],
                               error=['EIO'], list=False)
        targets = [('unlink', 1, 'refs', 'refs'), ('rename', 1, 'refs', 'refs')]
        effect = [('skip', 'refs.lock')]
        diagnostic = b'synthetic control detail'
        output = StringIO()
        # Even with the same executable on both sides, only a valid control can excuse an effect.
        with (TemporaryDirectory() as tmp, patch.object(faults, 'FORI', faults.GIT),
              patch.object(faults, 'execute', side_effect=[targets, (2, diagnostic), targets, None]),
              patch.object(faults, 'recover', return_value=effect) as recover):
            with redirect_stdout(output), self.assertRaises(AssertionError) as failure:
                faults.replay(Path(tmp).resolve(), {}, args)
            self.assertNotIn(diagnostic.decode(), output.getvalue() + str(failure.exception))
            self.assertIn('stderr-sha256 ' + hashlib.sha256(diagnostic).hexdigest(), output.getvalue())
            self.assertEqual(recover.call_count, 2)
            self.assertEqual(failure.exception.args[0][1], [
                ('control', 1, 'EIO', 2), ('unpaired', 1, 'EIO', effect),
            ])

    def test_one_control_must_cover_every_pin_and_orphan(self):
        pin, orphan = ('pin', '.keep'), ('orphan', '.pack')
        trials = [Counter([pin, orphan]), Counter([pin, pin])]
        self.assertEqual(faults.extra_effects([pin, pin], trials), [])
        self.assertEqual(faults.extra_effects([orphan, orphan], trials), [orphan])
        self.assertTrue(faults.extra_effects([pin, pin, orphan], trials))
        self.assertEqual(faults.extra_effects([pin, pin], []), [pin, pin])


class TableRecovery(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.repo = SimpleNamespace(dot=Path(tmp.name).resolve())
        self.root = self.repo.dot / 'reftable'
        self.root.mkdir()
        self.repo.packs = self.repo.dot / 'packs'
        self.repo.packs.mkdir()
        self.listing = self.root / 'tables.list'
        self.first = self.root / '0x000000000001-0x000000000004-12345678.ref'
        self.last = self.root / '0x000000000005-0x000000000005-87654321.ref'
        self.first.write_bytes(b'old')
        self.last.write_bytes(b'new')
        self.listing.write_text(self.first.name + '\n' + self.last.name + '\n')
        self.stage = self.root / 'tmp_fori_42_1'
        self.final = self.root / '0x000000000001-0x000000000005-abcdefab.ref'
        self.layers = {b'old': {'range': (1, 4), ('log', b'HEAD', 1): None}, b'new': {'range': (5, 5)}}
        decode = patch.object(faults, 'table', side_effect=self.layers.__getitem__)
        decode.start()
        self.addCleanup(decode.stop)
        self.seed = faults.table_inventory(self.repo, clean=True)[0]

    def test_unlisted_link_pair_is_not_a_single_temp(self):
        self.stage.write_bytes(b'contents')
        self.final.hardlink_to(self.stage)
        stack, residue = faults.table_inventory(self.repo)
        self.assertEqual(stack, self.seed)
        self.assertEqual(residue[self.final.name], residue[self.stage.name])
        orphan = ('orphan', faults.pattern(self.final.name))
        draft = ('table-stage', 'written')
        effects = faults.table_effects(residue)
        self.assertCountEqual(effects, [orphan, draft, ('table-alias', (2, (orphan, draft)))])
        self.assertTrue(faults.extra_effects(effects, [Counter([draft, orphan])]))
        self.assertEqual(self.stage.stat().st_nlink, 2)
        with self.assertRaisesRegex(AssertionError, 'unlisted table'):
            faults.table_inventory(self.repo, clean=True)

    def test_suffixes_and_multiplicity_are_not_discarded(self):
        self.stage.touch()
        self.final.with_suffix('.temp.a2c4e6').touch()
        (self.root / 'tables.list.prev').write_bytes(b'prior')
        (self.root / 'tables.list.lock').touch()
        _, residue = faults.table_inventory(self.repo)
        self.assertCountEqual(faults.table_effects(residue), [('table-stage', 'empty')] * 2 +
                              [('table-extra', 'tables.list.prev')])
        self.assertEqual(len(faults.locks(self.repo)), 1)

    def test_listed_or_staged_aliases_are_not_followed(self):
        self.stage.symlink_to(self.first)
        with self.assertRaisesRegex(AssertionError, 'unexpected recovery entry'):
            faults.table_inventory(self.repo)
        self.stage.unlink()
        self.stage.hardlink_to(self.first)
        with self.assertRaisesRegex(AssertionError, 'not a private file'):
            faults.table_inventory(self.repo)

    def test_order_and_shadowed_records_survive_comparison(self):
        self.listing.write_text(self.last.name + '\n' + self.first.name + '\n')
        self.assertNotEqual(faults.table_inventory(self.repo)[0], self.seed)
        self.listing.write_text(self.first.name + '\n' + self.last.name + '\n')
        self.layers[b'old'] = {'range': (1, 4)}
        self.assertNotEqual(faults.table_inventory(self.repo)[0], self.seed)

    def test_gate_follows_the_link_not_a_fixed_ordinal(self):
        link = ('link', 1, '.git/reftable/' + self.final.name, '')
        remove = ('unlink', 1, '.git/reftable/tmp', '')
        other = ('link', 1, '.git/objects/pack/other.pack', '')
        self.assertEqual(faults.linked_drafts([other, remove, link, remove, link, other, remove]), {4})

    def retry(self, run, stacks):
        self.repo.run = run
        self.repo.git = Mock()
        with (redirect_stdout(StringIO()), patch.object(faults, 'verify'), patch.object(faults, 'result', return_value=1)):
            faults.recover(self.repo, faults.GIT, 'pack-refs --all', None, None, [1], stacks=stacks, protected={})

    def test_same_table_count_is_not_retry_success(self):
        completed = (self.seed[0], list(reversed(self.seed[1])))
        with self.assertRaisesRegex(AssertionError, 'differs from completed'):
            self.retry(Mock(return_value=SimpleNamespace(returncode=0)), (self.seed, completed))

    def test_unlisted_substitution_stops_before_table_lock_removal(self):
        lock = self.stage.parent / 'tables.list.lock'
        lock.write_bytes(b'locked')
        self.stage.write_bytes(b'contents')
        replacement = self.repo.dot / 'replacement'
        replacement.write_bytes(self.stage.read_bytes())

        def substitute(*args, **kwargs):
            replacement.replace(self.stage)
            return SimpleNamespace(returncode=128, stderr=b'tables.list.lock')

        with self.assertRaisesRegex(AssertionError, 'changed unlisted table before lock removal'):
            self.retry(substitute, (self.seed, self.seed))
        self.assertTrue(lock.exists())

    def test_substituted_stage_does_not_inherit_an_allowance(self):
        self.stage.write_bytes(b'contents')
        replacement = self.repo.dot / 'replacement'
        replacement.write_bytes(self.stage.read_bytes())

        def substitute(*args, **kwargs):
            replacement.replace(self.stage)
            return SimpleNamespace(returncode=0)

        with self.assertRaisesRegex(AssertionError, 'changed unlisted'):
            self.retry(substitute, (self.seed, self.seed))
        self.assertEqual(self.stage.read_bytes(), b'contents')


class FileRecovery(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.refs = self.root / 'refs/heads'
        self.refs.mkdir(parents=True)
        self.packed = self.root / 'packed-refs'
        self.stage = self.root / 'packed-refs.new'
        self.lock = self.root / 'packed-refs.lock'
        self.repo = Mock(dot=self.root, packs=self.root / 'objects/pack')
        self.repo.packs.mkdir(parents=True)
        self.main = self.refs / 'main'
        self.witness = self.refs / 'witness'
        self.main.write_bytes(b'a' * 40 + b'\n')
        self.witness.write_bytes(b'b' * 40 + b'\n')
        self.header = b'# pack-refs with: peeled fully-peeled sorted \n'
        self.first = b'a' * 40 + b' refs/heads/main\n'
        self.second = b'b' * 40 + b' refs/heads/witness\n'
        self.complete = self.header + self.first + self.second
        self.packed.write_bytes(self.header + b'c' * 40 + b' refs/heads/main\n')
        self.done = ((self.packed.stat().st_mode, self.complete), {})
        self.files = faults.FilePublication(self.repo, self.done)
        self.ok = SimpleNamespace(returncode=0, stderr=b'')
        self.denied = SimpleNamespace(returncode=128, stderr=b'packed-refs.lock')

    def recover(self):
        with (redirect_stdout(StringIO()), patch.object(faults, 'verify'), patch.object(faults, 'result', return_value=1)):
            return faults.recover(self.repo, faults.GIT, 'pack-refs --all', None, None, [1],
                                  stacks=None, protected={}, files=self.files)

    def test_one_publication_then_incremental_loose_pruning(self):
        self.files.observe(self.repo, None)
        self.assertFalse(self.files.finished())
        self.packed.write_bytes(self.complete)
        self.files.observe(self.repo, None)
        self.witness.unlink()
        self.files.observe(self.repo, None)
        self.assertFalse(self.files.finished())
        self.main.unlink()
        self.files.observe(self.repo, None)
        self.assertTrue(self.files.finished())

    def test_early_loose_prune_does_not_reach_retry(self):
        self.main.unlink()
        with self.assertRaisesRegex(AssertionError, 'before packed publication'):
            self.recover()
        self.repo.run.assert_not_called()

    def test_wrong_packed_rows_cannot_hide_behind_loose_refs(self):
        for wrong in (self.complete[:-1], self.header + self.second + self.first,
                      self.complete + self.second, self.complete.replace(b'a' * 40, b'd' * 40)):
            self.packed.write_bytes(wrong)
            with self.assertRaisesRegex(AssertionError, 'torn or reverted'):
                self.recover()
            self.repo.run.assert_not_called()

    def test_original_packed_image_cannot_return_after_publication(self):
        old = self.packed.read_bytes()
        self.packed.write_bytes(self.complete)
        self.files.observe(self.repo, None)
        self.packed.write_bytes(old)
        with self.assertRaisesRegex(AssertionError, 'torn or reverted'):
            self.recover()

    def test_partial_draft_must_be_an_exact_prefix(self):
        for size in (0, 1, len(self.header), len(self.complete) - 1, len(self.complete)):
            self.stage.write_bytes(self.complete[:size])
            self.files.observe(self.repo, faults.private_stamp(self.stage))
        self.stage.write_bytes(self.header + self.second)
        with self.assertRaisesRegex(AssertionError, 'invalid packed reference draft'):
            self.recover()
        self.repo.run.assert_not_called()

    def test_published_stack_cannot_also_have_a_draft(self):
        self.packed.write_bytes(self.complete)
        self.stage.write_bytes(self.complete)
        with self.assertRaisesRegex(AssertionError, 'invalid packed reference draft'):
            self.recover()
        self.repo.run.assert_not_called()

    def test_changed_packed_mode_fails_before_lock_removal(self):
        self.lock.touch()
        self.packed.write_bytes(self.complete)

        def retry(*args, **kwargs):
            self.packed.chmod(self.packed.stat().st_mode ^ 0o100)
            return self.denied

        self.repo.run.side_effect = retry
        with self.assertRaisesRegex(AssertionError, 'torn or reverted'):
            self.recover()
        self.assertTrue(self.lock.exists())

    def test_same_bytes_cannot_replace_locked_packed_generation(self):
        self.lock.touch()
        peer = self.root / 'peer'
        peer.write_bytes(self.packed.read_bytes())
        inode = peer.stat().st_ino

        def retry(*args, **kwargs):
            peer.replace(self.packed)
            return self.denied

        self.repo.run.side_effect = retry
        with self.assertRaisesRegex(AssertionError, 'packed reference generation under lock'):
            self.recover()
        self.assertTrue(self.lock.exists())
        self.assertEqual(self.packed.stat().st_ino, inode)
        self.assertEqual(self.repo.run.call_count, 1)

    def test_unrelated_command_cannot_prune_a_clean_survivor(self):
        files = faults.FilePublication(self.repo, faults.file_image(self.repo))
        self.witness.unlink()
        with self.assertRaisesRegex(AssertionError, 'lost or resurrected loose'):
            files.observe(self.repo, None)

    def test_equal_byte_loose_replacement_stops_before_unlock(self):
        self.lock.touch()
        peer = self.root / 'peer'
        peer.write_bytes(self.main.read_bytes())

        def retry(*args, **kwargs):
            peer.replace(self.main)
            return self.denied

        self.repo.run.side_effect = retry
        with self.assertRaisesRegex(AssertionError, 'changed loose reference generation'):
            self.recover()
        self.assertTrue(self.lock.exists())
        self.assertEqual(self.repo.run.call_count, 1)

    def test_loose_name_cannot_reappear_between_retries(self):
        self.packed.write_bytes(self.complete)
        self.witness.unlink()
        self.files.observe(self.repo, None)
        self.witness.write_bytes(b'b' * 40 + b'\n')
        with self.assertRaisesRegex(AssertionError, 'resurrected loose'):
            self.recover()

    def test_new_draft_stops_before_lock_removal(self):
        self.lock.touch()

        def retry(*args, **kwargs):
            self.stage.write_bytes(self.header)
            return self.denied

        self.repo.run.side_effect = retry
        with self.assertRaisesRegex(AssertionError, 'changed staging file'):
            self.recover()
        self.assertTrue(self.lock.exists())
        self.assertEqual(self.stage.read_bytes(), self.header)

    def test_success_at_valid_prefix_is_not_completion(self):
        self.repo.run.return_value = self.ok
        self.packed.write_bytes(self.complete)
        self.main.unlink()
        self.assertEqual(self.recover(), [('incomplete', 0)])

    def test_actual_loose_tip_masks_wrong_packed_row_until_retry(self):
        seed = faults.Repo(self.root / 'seed', faults.GIT, {}, False)
        seed.git('branch witness HEAD^')
        seed.git('pack-refs --all --no-prune')
        seed.commit('three')
        names = seed.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
        expected = faults.receipts(seed, faults.GIT, names)
        clean = faults.Repo(self.root / 'clean', faults.GIT, {}, False, seed=seed)
        clean.git('pack-refs --all')
        done = faults.file_image(clean)
        publication = faults.FilePublication(seed, done)
        path = seed.dot / 'packed-refs'
        path.write_bytes(done[0][1].replace(seed.oid().encode(), seed.a.encode()))
        faults.verify(seed, names, expected)
        with self.assertRaisesRegex(AssertionError, 'torn or reverted'):
            faults.recover(seed, faults.GIT, 'pack-refs --all', names, expected, [faults.result(clean)],
                           stacks=None, protected={}, files=publication)
        self.assertNotEqual(path.read_bytes(), done[0][1])
        # Running the writer first would erase the evidence of the wrong row.
        seed.git('pack-refs --all')
        self.assertEqual(faults.file_image(seed), done)


class RetryOwnership(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.repo = Mock(dot=self.root, packs=self.root)
        self.stage = self.root / 'packed-refs.new'
        self.lock = self.root / 'packed-refs.lock'
        self.lock.write_bytes(b'lock')
        self.stage.write_bytes(b'staged')
        self.denied = SimpleNamespace(returncode=128, stderr=b'packed-refs.lock')
        self.blocked = SimpleNamespace(returncode=128, stderr=b'packed-refs.new')
        self.log = self.root / 'HEAD'
        self.log.write_bytes(b'original')

    def recover(self):
        with (redirect_stdout(StringIO()), patch.object(faults, 'verify'), patch.object(faults, 'result', return_value=1)):
            return faults.recover(self.repo, faults.GIT, 'pack-refs --all', None, None, [1], stacks=None,
                                  protected={self.log: b'original'})

    def test_hidden_empty_log_stops_before_retry(self):
        self.log.write_bytes(b'')
        with self.assertRaisesRegex(AssertionError, 'changed protected file'):
            self.recover()
        self.repo.run.assert_not_called()
        self.assertTrue(self.lock.exists())

    def test_damaged_log_during_blocked_retry_stops_before_lock_removal(self):
        def retry(*args, **kwargs):
            self.log.write_bytes(b'changed')
            return self.denied

        self.repo.run.side_effect = retry
        with self.assertRaisesRegex(AssertionError, 'changed protected file'):
            self.recover()
        self.assertTrue(self.lock.exists())

    def test_only_unchanged_named_stage_can_be_a_matched_blocker(self):
        self.repo.run.side_effect = [self.denied, self.blocked]
        self.assertEqual(self.recover(), [('blocked-stage', 128)])
        self.assertFalse(self.lock.exists())
        self.assertEqual(self.stage.read_bytes(), b'staged')

    def test_retry_classification_uses_messages_without_printing_control_text(self):
        output = StringIO()
        self.repo.run.side_effect = [self.denied, self.blocked]
        with redirect_stdout(output), patch.object(faults, 'verify'), patch.object(faults, 'result', return_value=1):
            effects = faults.recover(self.repo, faults.GIT, 'pack-refs --all', None, None, [1],
                                     stacks=None, protected={self.log: b'original'})
        self.assertEqual(effects, [('blocked-stage', 128)])
        for result in (self.denied, self.blocked):
            self.assertIn('stderr-sha256 ' + hashlib.sha256(result.stderr).hexdigest(), output.getvalue())
        self.assertNotIn(self.blocked.stderr.decode(), output.getvalue())

    def test_same_inode_rewrite_is_not_the_original_obstruction(self):
        def retry(*args, **kwargs):
            if self.lock.exists():
                return self.denied
            self.stage.write_bytes(b'edited')
            return self.blocked

        self.repo.run.side_effect = retry
        with self.assertRaisesRegex(AssertionError, 'changed staging file'):
            self.recover()
        self.assertEqual(self.stage.read_bytes(), b'edited')

    def test_lost_staging_file_stops_before_lock_removal(self):
        def remove_stage(*args, **kwargs):
            self.stage.unlink()
            return self.denied

        self.repo.run.side_effect = remove_stage
        with self.assertRaisesRegex(AssertionError, 'lost or changed staging file'):
            self.recover()
        self.assertTrue(self.lock.exists())

    def test_success_with_staging_debris_is_incomplete(self):
        self.repo.run.side_effect = [self.denied, SimpleNamespace(returncode=0, stderr=b'')]
        self.assertEqual(self.recover(), [('incomplete', 0)])
        self.assertEqual(self.stage.read_bytes(), b'staged')

    def test_same_suffix_files_survive_inventory_as_distinct_effects(self):
        self.stage.unlink()
        self.lock.unlink()
        for name in ('a.keep', 'b.keep', 'a.pack', 'b.pack'):
            (self.root / name).touch()
        self.repo.run.return_value = SimpleNamespace(returncode=0, stderr=b'')
        self.assertCountEqual(self.recover(), [('pin', '.keep'), ('orphan', '.pack')] * 2)

    def test_correct_final_inventory_cannot_hide_pack_drafts(self):
        self.stage.unlink()
        self.lock.unlink()
        self.repo.run.return_value = SimpleNamespace(returncode=0, stderr=b'')
        files = {
            'tmp_fori_1_2': b'PACKpayload',
            'tmp_pack_aBc123': b'PACKpayload',
            'tmp_rev_abc123': b'RIDXdata',
            'tmp_idx_abc123': b'\xfftOcdata',
            'tmp_fori_1_3': b'fori repack in progress pid 12\n',
            'tmp_fori_1_4': b'',
            'tmp_fori_1_5': b'partial',
        }
        for name, data in files.items():
            (self.root / name).write_bytes(data)
        actual = self.recover()
        self.assertCountEqual(actual, [('pack-stage', ('temporary', kind)) for kind in
                                       ('pack', 'pack', 'reverse', 'index', 'pin', 'empty', 'other')])
        # Two independently interrupted controls cannot jointly excuse the drafts.
        controls = [Counter(actual[:3]), Counter(actual[3:])]
        self.assertTrue(faults.extra_effects(actual, controls))
        self.assertEqual(faults.extra_effects(actual, [Counter(actual)]), [])

    def test_pack_draft_digest_includes_the_type_header(self):
        path = self.root / 'tmp_fori_1_2'
        data = b'PACK' + b'contents' * 10000
        path.write_bytes(data)
        stamp = faults.pack_drafts(self.repo)[path]
        self.assertEqual(stamp.kind, 'pack')
        self.assertEqual(stamp.digest, hashlib.sha256(data).hexdigest())
        self.assertEqual(stamp.size, len(data))

    def test_draft_and_published_alias_are_not_independent_files(self):
        tmp = self.root / 'tmp_fori_1_2'
        tmp.write_bytes(b'PACKdata')
        final = self.root / 'pack-a.pack'
        final.hardlink_to(tmp)
        drafts = faults.pack_drafts(self.repo)
        linked = faults.pack_effects(self.repo, drafts)
        stage = ('pack-stage', ('temporary', 'pack'))
        alias = ('pack-alias', (2, (('published', '.pack'), ('temporary', 'pack'))))
        self.assertCountEqual(linked, [stage, alias])
        self.assertEqual(faults.extra_effects(linked, [Counter([stage, stage])]), [alias])
        final.unlink()
        final.write_bytes(tmp.read_bytes())
        with self.assertRaisesRegex(AssertionError, 'changed pack draft'):
            faults.check_drafts(self.repo, drafts)
        self.assertEqual(faults.pack_effects(self.repo, faults.pack_drafts(self.repo)), [stage])

    def test_retirement_only_changes_the_published_link(self):
        tmp = self.root / 'tmp_pack_aBc123'
        tmp.write_bytes(b'PACKdata')
        peer = self.root / ('pack-' + 'a' * 40 + '.pack')
        peer.hardlink_to(tmp)
        before = faults.pack_drafts(self.repo)
        published = faults.published_links(self.repo, before)
        peer.unlink()
        with self.assertRaisesRegex(AssertionError, 'changed pack draft'):
            faults.check_drafts(self.repo, before)
        with redirect_stdout(StringIO()):
            faults.check_drafts(self.repo, before, published)
        self.assertEqual(before[tmp].links, 1)
        self.assertEqual(faults.pack_effects(self.repo, before), [('pack-stage', ('temporary', 'pack'))])

    def test_detaching_a_published_link_does_not_allow_a_rewrite(self):
        tmp = self.root / 'tmp_pack_aBc123'
        tmp.write_bytes(b'PACKdata')
        peer = self.root / ('pack-' + 'b' * 64 + '.pack')
        peer.hardlink_to(tmp)
        before = faults.pack_drafts(self.repo)
        published = faults.published_links(self.repo, before)
        peer.unlink()
        tmp.write_bytes(b'PACKpeer')
        with self.assertRaisesRegex(AssertionError, 'changed pack draft'):
            faults.check_drafts(self.repo, before, published)

    def test_blocked_retry_cannot_claim_a_retirement(self):
        tmp = self.root / 'tmp_idx_aBc123'
        tmp.write_bytes(b'\xfftOcdata')
        peer = self.root / ('pack-' + 'c' * 40 + '.idx')
        peer.hardlink_to(tmp)

        def replace(*args, **kwargs):
            peer.unlink()
            return self.denied

        self.repo.run.side_effect = replace
        with self.assertRaisesRegex(AssertionError, 'changed pack draft'):
            self.recover()
        self.assertTrue(self.lock.exists())
        self.assertEqual(self.repo.run.call_count, 1)

    def test_named_stage_link_is_not_a_published_link(self):
        tmp = self.root / 'tmp_idx_aBc123'
        tmp.write_bytes(b'\xfftOcdata')
        named = self.root / '.tmp-12-pack-abc.idx'
        named.hardlink_to(tmp)
        effects = faults.pack_effects(self.repo, faults.pack_drafts(self.repo))
        self.assertCountEqual(effects, [
            ('pack-stage', ('temporary', 'index')), ('pack-stage', ('named', 'index')),
            ('pack-alias', (2, (('named', 'index'), ('temporary', 'index')))),
        ])

    def test_same_bytes_at_replaced_draft_stop_before_lock_removal(self):
        tmp = self.root / 'tmp_fori_1_2'
        tmp.write_bytes(b'PACKdata')
        peer = self.root / 'peer'
        peer.write_bytes(tmp.read_bytes())
        inode = peer.stat().st_ino

        def replace(*args, **kwargs):
            peer.replace(tmp)
            return self.denied

        self.repo.run.side_effect = replace
        with self.assertRaisesRegex(AssertionError, 'changed pack draft'):
            self.recover()
        self.assertTrue(self.lock.exists())
        self.assertEqual(tmp.stat().st_ino, inode)
        self.assertEqual(self.repo.run.call_count, 1)

    def test_draft_created_by_blocked_retry_is_protected(self):
        tmp = self.root / 'tmp_fori_1_2'

        def retry(*args, **kwargs):
            if self.lock.exists():
                tmp.write_bytes(b'PACKdata')
                return self.denied
            tmp.unlink()
            return self.blocked

        self.repo.run.side_effect = retry
        with self.assertRaisesRegex(AssertionError, 'changed pack draft'):
            self.recover()
        self.assertEqual(self.repo.run.call_count, 2)

    def test_unsafe_pack_drafts_stop_before_retry(self):
        for name in ('tmp_fori_1_1', '.tmp-1-pack-abc.idx'):
            path = self.root / name
            path.symlink_to(self.log)
            with self.assertRaisesRegex(AssertionError, 'unexpected recovery entry'):
                self.recover()
            self.repo.run.assert_not_called()
            self.assertTrue(self.lock.exists())
            path.unlink()

    def test_pinned_sidecars_cannot_be_silently_replaced(self):
        marker = self.root / 'pending.keep'
        marker.touch()
        for suffix in ('.mtimes', '.promisor', '.bitmap'):
            path = marker.with_suffix(suffix)
            path.write_bytes(b'original')
            pins = faults.pinned_files(self.repo)
            path.write_bytes(b'changed')
            with self.assertRaisesRegex(AssertionError, 'changed pinned file'):
                faults.check_pins(self.repo, pins)

    def test_equal_byte_pin_replacement_stops_before_lock_removal(self):
        marker = self.root / 'pending.keep'
        marker.write_bytes(b'peer')
        replacement = self.root / 'replacement'
        replacement.write_bytes(marker.read_bytes())
        inode = replacement.stat().st_ino

        def retry(*args, **kwargs):
            replacement.replace(marker)
            return self.denied

        self.repo.run.side_effect = retry
        with self.assertRaisesRegex(AssertionError, 'changed pinned file'):
            self.recover()
        self.assertEqual(marker.stat().st_ino, inode)
        self.assertTrue(self.lock.exists())

    def test_unchanged_pin_cannot_hide_a_lost_pack(self):
        marker = self.root / 'pending.keep'
        marker.touch()
        pack = marker.with_suffix('.pack')
        pack.write_bytes(b'only copy')

        def retry(*args, **kwargs):
            pack.unlink()
            return self.denied

        self.repo.run.side_effect = retry
        with self.assertRaisesRegex(AssertionError, 'changed pinned file'):
            self.recover()
        self.assertTrue(self.lock.exists())
        self.assertTrue(marker.exists())

    def test_new_index_is_protected_on_the_next_retry(self):
        marker = self.root / 'pending.keep'
        marker.touch()
        marker.with_suffix('.pack').touch()
        index = marker.with_suffix('.idx')

        def retry(*args, **kwargs):
            if self.lock.exists():
                index.write_bytes(b'published')
                return self.denied
            index.write_bytes(b'damaged')
            return self.blocked

        self.repo.run.side_effect = retry
        with self.assertRaisesRegex(AssertionError, 'changed pinned file'):
            self.recover()
        self.assertEqual(self.repo.run.call_count, 2)

    def test_interrupted_link_alias_cannot_disappear(self):
        marker = self.root / 'pending.keep'
        marker.touch()
        alias = self.root / 'draft'
        alias.hardlink_to(marker)
        pins = faults.pinned_files(self.repo)
        self.assertEqual(pins[marker].links, 2)
        alias.unlink()
        with self.assertRaisesRegex(AssertionError, 'changed pinned file'):
            faults.check_pins(self.repo, pins)

    def test_symlinked_pin_family_stops_before_retry(self):
        marker = self.root / 'pending.keep'
        marker.touch()
        marker.with_suffix('.pack').symlink_to(self.log)
        with self.assertRaisesRegex(AssertionError, 'unexpected recovery entry'):
            self.recover()
        self.repo.run.assert_not_called()
        self.assertTrue(self.lock.exists())

    def test_equal_byte_lock_substitution_survives_retry(self):
        replacement = self.root / 'replacement'
        replacement.write_bytes(self.lock.read_bytes())
        inode = replacement.stat().st_ino

        def retry(*args, **kwargs):
            replacement.replace(self.lock)
            return self.denied

        self.repo.run.side_effect = retry
        with self.assertRaisesRegex(AssertionError, 'lock changed'):
            self.recover()
        self.assertEqual(self.lock.stat().st_ino, inode)

    def test_nonprivate_stage_stops_before_retry_or_lock_removal(self):
        self.stage.unlink()
        self.stage.symlink_to(self.lock)
        with self.assertRaisesRegex(AssertionError, 'not a private file'):
            self.recover()
        self.repo.run.assert_not_called()
        self.assertTrue(self.stage.is_symlink())
        self.assertEqual(self.lock.read_bytes(), b'lock')
