"""A valid interrupted GC stack is not necessarily valid at the injected call."""
import errno
import os
from contextlib import ExitStack
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

import gc_faults as gc
import io_errors
import retry_tables as tables
import writers


class ServerControls(unittest.TestCase):
    def test_advertisements_are_checked_independently_after_one_write_fails(self):
        import gc_recovery as recovery
        from overlap import GIT, Repo, build_trace

        with TemporaryDirectory() as td:
            base = Path(td).resolve()
            trace = build_trace(base, io_errors=True)
            seed = Repo(base/'seed', GIT, {}, True, algorithm='sha1')
            seed.git('branch keep-tip')
            seed.git('repack -ad')
            seed.git('update-server-info')
            original = gc.physical(seed.root)
            recovery.server_controls(trace, seed)
            self.assertEqual(gc.physical(seed.root), original)
            clean = {Path('.git')/name: (seed.dot/name).read_bytes() for name in recovery.SERVER.values()}
            site = ('write', 1, '.git/info/refs_#', errno.EIO)
            real = io_errors.run

            def damaged(*args):
                result, events = real(*args)
                peer = repo.dot/'objects/info/packs'
                if fault == 'replace':
                    data = peer.read_bytes()
                    peer.unlink()
                    peer.write_bytes(data)
                elif fault == 'mode':
                    peer.chmod(peer.stat().st_mode ^ 0o100)
                elif fault == 'unrelated':
                    (repo.root/'two').write_bytes(b'changed')
                elif fault == 'stdout':
                    result.stdout = b'unexpected'
                elif fault == 'stderr':
                    result.stderr += b'fatal: unrelated\n'
                elif fault == 'missing':
                    events.pop()
                elif fault == 'method':
                    log = repo.base/'io.log'
                    log.write_bytes(log.read_bytes().replace(b'write:buffer:', b'write:wrong::', 1))
                return result, events

            for fault in ('replace', 'mode', 'unrelated', 'stdout', 'stderr', 'missing', 'method'):
                repo = Repo(base/fault, GIT, {}, True, seed=seed)
                with self.subTest(fault=fault), patch.object(io_errors, 'run', side_effect=damaged), self.assertRaisesRegex(
                        AssertionError, 'changed server input|wrong server (result|operations|write method)'):
                    recovery.server_trial(trace, repo, 'existing', site, clean)


class Expiry(unittest.TestCase):
    def setUp(self):
        header = {'version': 1, 'width': 20}
        zero = '0'*40
        live = {('log', name, i): (zero, '1'*40, b'user', b'', 1, 0, b'create\n')
                for i, name in enumerate(tables.LOGS, 2)}
        self.old = header | {'range': (1, 4)} | live
        marker = (zero, zero, b'', b'', 0, 0, b'\n')
        expiry = header | {'range': (5, 7)} | dict.fromkeys(live)
        for i, name in enumerate(tables.LOGS, 5):
            expiry['log', name, i] = marker
        seed = {tables.LIST: (420, b'old.ref\n'), tables.ROOT+'old.ref': (420, self.old)}
        self.initial = tables.assemble(seed, [self.old]) | {'references': {}}
        self.clean = tables.assemble(seed, [self.old, expiry]) | {'references': {}}
        first = header | {'range': (5, 5), ('log', b'HEAD', 2): None, ('log', b'HEAD', 5): (*marker[:-1], b'')}
        self.once = tables.assemble(seed, [self.old, first]) | {'references': {}}

    def test_valid_but_wrong_prefix(self):
        # The retry predictor accepts both nonempty prefixes without knowing the site.
        for image in (self.once, self.clean):
            tables.expected(self.clean, image, 'gc-full', {})
        cases = [(gc.BASE, self.initial), (gc.BASE+((5, 5),), self.once), (gc.BASE+((5, 7),), self.clean)]
        for ranges, expected in cases:
            gc.check_image(self.clean, expected, ranges)
            for _, other in cases:
                if expected != other:
                    with self.assertRaisesRegex(RuntimeError, 'wrong expiry prefix'):
                        gc.check_image(self.clean, other, ranges)

    def test_retry_must_continue_the_exact_published_sequence(self):
        clean = self.clean | {'repo/.git/config': (0o100644, b'[core]\n'), 'objects': {'a': 'blob'}}
        cases = [(gc.BASE, [(1, 4), (5, 7)]),
                 (gc.BASE+((5, 5),), [(1, 5), (6, 8)]),
                 (gc.BASE+((5, 5), (6, 6)), [(1, 6), (7, 9)]),
                 (gc.BASE+((5, 6),), [(1, 6), (7, 9)]),
                 (gc.BASE+((5, 6), (7, 7)), [(1, 10)]),
                 (gc.BASE+((5, 7),), [(1, 10)])]
        for ranges, wanted in cases:
            layers = tables.parts(clean) if ranges == gc.BASE else tables.gc(clean, ranges)[1]
            self.assertEqual([part['range'] for part in layers], wanted)
            files = {k: v for k, v in clean.items() if not k.startswith(tables.ROOT)}
            actual = files | tables.assemble(clean, layers)
            gc.check_retry_image(clean, actual, ranges)
            for key, value in [('references', {b'peer': b'tip'}), ('repo/extra', b'peer'),
                               ('objects', {}), ('repo/.git/config', (0o100644, b'[core]\n# changed'))]:
                with self.subTest(ranges=ranges, key=key), self.assertRaisesRegex(RuntimeError, 'unrelated state'):
                    gc.check_retry_image(clean, actual | {key: value}, ranges)
            if ranges != gc.BASE:
                with self.assertRaisesRegex(RuntimeError, 'wrong GC retry layers'):
                    gc.check_retry_image(clean, clean, ranges)
            # Preserve the update range but remove a single log existence marker.
            damaged = layers[-1].copy()
            del damaged['log', b'refs/heads/main', wanted[-1][1]]
            with self.assertRaisesRegex(RuntimeError, 'wrong GC retry layers'):
                gc.check_retry_image(clean, files | tables.assemble(clean, layers[:-1]+[damaged]), ranges)

    def test_quiet_retry_and_original_generations(self):
        from overlap import GIT, Repo
        with TemporaryDirectory() as td, ExitStack() as stack:
            r = Repo(Path(td).resolve()/'trial', GIT, {}, True, algorithm='sha1')
            r.git('branch keep-tip')
            state = gc.Expiry(r, stack)
            clean = writers.retry_state(r, 'sha1')
            expected = clean, ('start', gc.BASE), ({}, 0)
            result = SimpleNamespace(returncode=0, stdout=b'', stderr=b'')
            state.check_retry(r, 'sha1', expected, result)
            for code, out, err in [(1, b'', b''), (0, b'output', b''), (0, b'', b'warning: cleanup failed')]:
                with self.assertRaisesRegex(RuntimeError, 'unexpected quiet GC retry'):
                    state.check_retry(r, 'sha1', expected, SimpleNamespace(returncode=code, stdout=out, stderr=err))
            for path in (r.dot/'index', r.dot/'config', r.dot/'HEAD'):
                saved = r.base.parent/'saved'
                path.rename(saved)
                path.write_bytes(saved.read_bytes())
                path.chmod(saved.stat().st_mode)
                with self.assertRaisesRegex(RuntimeError, 'changed retained GC files'):
                    state.check_retry(r, 'sha1', expected, result)
                saved.replace(path)

    def test_interrupted_input_survives_until_the_next_gc(self):
        from overlap import GIT, Repo
        with TemporaryDirectory() as td, ExitStack() as stack:
            base = Path(td).resolve()
            seed = Repo(base/'seed', GIT, {}, True, algorithm='sha1')
            cmd, data = writers.prepare(seed, 'gc-full')
            seed.git('branch keep-tip')
            r = Repo(base/'trial', GIT, {}, True, seed=seed)
            control = Repo(base/'control', GIT, {}, True, seed=seed)
            control.run(cmd, data).check_returncode()
            clean = writers.retry_state(control, 'sha1')
            site = ('close', 1, '.git/gc.pid.lock', errno.EIO)
            state = gc.Expiry(r, stack)
            expected = clean, ('start', gc.BASE), ({}, 0)
            error = io_errors.file_error(b'close', r.root/site[2], errno.EIO)
            failure = SimpleNamespace(returncode=128, stdout=b'', stderr=b'fatal: '+error+b'\n')
            (r.base/'io.log').write_bytes(b'close .git/gc.pid.lock'.ljust(1024, b'\0'))
            state.check(r, 'sha1', expected, failure, site)
            live = r.dot/'reftable/tables.list'
            saved = base/'saved'
            live.rename(saved)
            live.write_bytes(saved.read_bytes())
            live.chmod(saved.stat().st_mode)
            with self.assertRaisesRegex(RuntimeError, 'changed interrupted source'):
                gc.check_source(state.interrupted, r.root)
            saved.replace(live)
            gc.check_source(state.interrupted, r.root)
            state.check_retry(r, 'sha1', expected, r.run(cmd, data))

    def test_writes_stop_on_the_selected_operation_and_draft(self):
        pack = '.git/objects/pack/tmp'
        paths = ['.git/gc.pid.lock']*3
        for n in range(5):
            paths.extend([gc.TMP+f'_fori_42_{n}'] + [gc.LOCK]*3)
        paths.extend(pack+f'_fori_42_{n}' for n in (5, 6, 7, 8, 8))
        paths.extend(['.git/info/tmp_fori_42_9', '.git/objects/info/tmp_fori_42_10', '.git/objects/info/commit-graph.lock'])
        rows = [('write:42' if path.startswith(pack) else 'write', path) for path in paths]
        end = ('write', 31, paths[-1], errno.EIO)
        gc.check_writes(rows, end)
        for i, row in [(1, rows[3]), (5, ('close', gc.LOCK)), (7, rows[3]), (27, rows[25]),
                       (28, ('write', paths[28].replace('42', '43'))), (29, rows[28])]:
            with self.subTest(i=i), self.assertRaises(RuntimeError):
                gc.check_writes(rows[:i]+[row]+rows[i+1:], end)
        cut = ('write', 24, pack, errno.ENOSPC)
        gc.check_writes(rows[:24], cut)
        for tail in ([rows[23]], [rows[24]], [rows[23]]*2, [('write:41', paths[23])]):
            with self.assertRaisesRegex(RuntimeError, 'after GC failure'):
                gc.check_writes(rows[:24]+tail, cut)
        with self.assertRaisesRegex(RuntimeError, 'after GC failure'):
            gc.check_writes(rows[:26], ('write', 25, pack, errno.EIO))
        with self.assertRaisesRegex(RuntimeError, 'wrong GC write cut'):
            gc.check_writes(rows[:-1], end)

    def test_gc_write_diagnostic_matches_the_failed_output(self):
        root = Path('repo')
        cases = [(1, '.git/gc.pid.lock', b'write gc.pid', root/'.git/gc.pid'),
                 (24, '.git/objects/pack/tmp', b'write pack', 'output'),
                 (25, '.git/objects/pack/tmp', b'receive pack', 'pack'),
                 (28, '.git/objects/pack/tmp', b'receive pack', 'pack'),
                 (29, '.git/info/tmp', b'write server info', root/'.git/info/refs'),
                 (30, '.git/objects/info/tmp', b'write server info', root/'.git/objects/info/packs'),
                 (31, '.git/objects/info/commit-graph.lock', b'write graph', root/'.git/objects/info/commit-graph')]
        for nth, target, action, name in cases:
            site = ('write', nth, target, errno.ENOSPC)
            error = b'fatal: '+io_errors.file_error(action, name, errno.ENOSPC)+b'\n'
            phase = 'start' if nth == 1 else 'objects'
            result = SimpleNamespace(returncode=128, stdout=b'', stderr=error)
            gc.check_stop(root, result, site, target, phase, gc.BASE)
            for change in [dict(returncode=1), dict(stdout=b'out'), dict(stderr=error+b'warning\n'),
                           dict(stderr=error.replace(action, b'write')), dict(stderr=error.replace(b'28', b'5'))]:
                with self.subTest(site=site, change=change), self.assertRaisesRegex(RuntimeError, 'wrong GC stop'):
                    gc.check_stop(root, SimpleNamespace(**(vars(result) | change)), site, target, phase, gc.BASE)

    def test_failed_gc_write_names_the_planned_member_not_the_previous_append(self):
        root = Path('repo')
        ranges = gc.BASE+((5, 5), (6, 6))
        site = ('write', 12, gc.TMP, errno.EIO)
        name = gc.table((5, 6)).replace('#', 'abcd0123')
        error = (tables.compaction_notice(root)
                 + b"warning: reflog edit 2 of 3 for 'refs/heads/keep-tip' was published; inspect the logs before retrying\n"
                 + b'error: gc: preflight and pack-refs completed; reflog expiry failed; repack and prune not run\n'
                 + b'fatal: '+io_errors.file_error(b'write reftable', root/name, errno.EIO)+b'\n')
        result = SimpleNamespace(returncode=128, stdout=b'', stderr=error)
        gc.check_stop(root, result, site, gc.TMP, 'compact', ranges)
        for old, new in [(b'005-', b'006-'), (b'006-', b'007-'), (b'abcd0123', b'abcd'), (b'repo/', b'peer/'),
                         (b'was published', b'failed'), (b'keep-tip', b'main')]:
            result.stderr = error.replace(old, new)
            with self.subTest(old=old), self.assertRaises(RuntimeError):
                gc.check_stop(root, result, site, gc.TMP, 'compact', ranges)

    def test_failed_close_names_the_actual_draft_not_an_equivalent_leaf(self):
        root = Path('repo')
        path = '.git/objects/pack/tmp_fori_123_6'
        ranges = gc.BASE+((5, 7),)
        for code in (errno.EIO, errno.ENOSPC):
            site = ('close', 21, '.git/objects/pack/tmp', code)
            fatal = (b"fatal: cannot close 'repo/.git/objects/pack/tmp_fori_123_6': "
                     +os.strerror(code).encode()+f' (os error {code})\n'.encode())
            def check(status=128, out=b'', err=fatal):
                gc.check_stop(root, SimpleNamespace(returncode=status, stdout=out, stderr=err), site, path, 'objects', ranges)
            check()
            for bad in [(0,), (1,), (128, b'output'), (128, b'', b''), (128, b'', fatal+fatal),
                        (128, b'', fatal.replace(b'123_6', b'123_7')), (128, b'', fatal.replace(b'close', b'sync')),
                        (128, b'', fatal.replace(b'os error', b'other error'))]:
                with self.assertRaisesRegex(RuntimeError, 'wrong GC stop'):
                    check(*bad)

    def test_expiry_failure_distinguishes_published_from_next_log(self):
        notice = tables.compaction_notice(Path('repo'))
        first = b"warning: reflog edit 1 of 3 for 'HEAD' was published; inspect the logs before retrying\n"
        second = b"warning: reflog edit 2 of 3 for 'refs/heads/keep-tip' failed; inspect the logs before retrying\n"
        stage = b'error: gc: preflight and pack-refs completed; reflog expiry failed; repack and prune not run\n'
        fatal = (b"fatal: cannot close 'repo/.git/reftable/tables.list.lock': "
                 +os.strerror(errno.EIO).encode()+b' (os error 5)\n')
        for phase, n, prefix in [('idle', 5, notice+first), ('append', 6, second)]:
            site = ('close', n, gc.LOCK, errno.EIO)
            def check(message):
                result = SimpleNamespace(returncode=128, stdout=b'', stderr=message)
                gc.check_stop(Path('repo'), result, site, gc.LOCK, phase, gc.BASE+((5, 5),))
            check(prefix+stage+fatal)
            for other in (b'', prefix+prefix, prefix.replace(b'of 3', b'of 2'), notice+second, first):
                with self.assertRaisesRegex(RuntimeError, 'wrong GC stop'):
                    check(other+stage+fatal)

    def test_stopped_expiry_needs_named_failure_and_all_surviving_entries(self):
        import gc_recovery as recovery
        site = ('write', 8, gc.TMP, errno.EIO)
        phase = 'append', gc.BASE + ((5, 5),)
        message = (b"warning: reflog edit 2 of 3 for 'refs/heads/keep-tip' failed; inspect the logs before retrying\n"
                   b'error: gc: preflight and pack-refs completed; reflog expiry failed; repack and prune not run\n'
                   + os.strerror(errno.EIO).encode())

        def validate(image, status=128, stderr=message):
            recovery.stopped(SimpleNamespace(returncode=status, stderr=stderr), site, phase,
                             self.initial, image, self.clean)

        validate(self.once)
        with self.assertRaisesRegex(AssertionError, 'lost checked write error'):
            validate(self.once, status=0)
        with self.assertRaisesRegex(AssertionError, 'wrong interrupted edit'):
            validate(self.once, stderr=message.replace(b'keep-tip', b'main'))
        with self.assertRaisesRegex(RuntimeError, 'wrong expiry prefix'):
            validate(self.clean)
        base, cut = tables.parts(self.once)
        lost = dict(base)
        del lost['log', b'refs/heads/main', 4]
        with self.assertRaisesRegex(RuntimeError, 'wrong expiry prefix'):
            validate(tables.assemble(self.once, [lost, cut]) | {'references': {}})
        with self.assertRaisesRegex(AssertionError, 'unexpected output'):
            validate(self.once | {'objects': {}})

    def test_buffered_server_trace_requires_both_rows_of_each_output_before_graph(self):
        import gc_recovery as recovery
        refs, packs, graph = '.git/info/refs_#', '.git/objects/info/packs_#', '.git/objects/info/commit-graph.lock'
        expected = [refs, refs, packs, packs, graph, graph]

        def validate(paths):
            recovery.check_server_trace([('write', i, path) for i, path in enumerate(paths, 23)])

        validate(expected)
        for changed in (expected[4:], expected[:3]+expected[4:], expected[:1]+expected[2:],
                        [refs, packs, refs, packs, graph, graph], [refs]+expected,
                        [refs, refs, packs, packs, refs, graph], [refs, refs, packs, packs+'_', graph, graph]):
            with self.subTest(changed=changed), self.assertRaisesRegex(AssertionError, 'server and graph writes'):
                validate(changed)

    def test_server_info_requires_the_exact_output_prefix(self):
        import gc_recovery as recovery
        phase = 'objects', gc.BASE + ((5, 7),)
        site = ('write', 30, '.git/objects/info/tmp', errno.ENOSPC)
        stderr = b"fatal: cannot write server info 'repo/.git/objects/info/packs': " + os.strerror(errno.ENOSPC).encode()
        proc = SimpleNamespace(returncode=128, stderr=stderr)
        actual = self.clean | {'repo/.git/info/refs': (420, b'refs')}
        clean = actual | {'repo/.git/objects/info/packs': (420, b'packs')}
        recovery.stopped(proc, site, phase, self.initial, actual, clean)
        for wrong in (self.clean, clean):
            with self.assertRaisesRegex(AssertionError, 'unexpected output'):
                recovery.stopped(proc, site, phase, self.initial, wrong, clean)
        proc.stderr = stderr.replace(b'objects/info/packs', b'info/refs')
        with self.assertRaisesRegex(AssertionError, 'wrong server information'):
            recovery.stopped(proc, site, phase, self.initial, actual, clean)

    def test_matching_gc_refs_do_not_authorize_other_output_changes(self):
        from dataclasses import replace
        import late_retry as late
        layers = tables.members(self.clean)
        _, retry = tables.gc(self.clean, ((1, 4), (5, 7)))
        reference = late.State({}, layers, b'', {'graph': b'complete'})
        first = replace(reference, outputs={'pack': b'draft'})
        end = replace(reference, layers=tables.assemble(self.clean, retry))
        good = late.Outcome(128, first, first, 0, end)

        def compare(git, native):
            return late.compare('gc-full', self.clean, reference, git, native, ('write', 31, 'graph', errno.ENOSPC))

        self.assertEqual(tables.members(compare(good, good)), end.layers)
        for stage in ('first', 'maintenance', 'retry'):
            for outputs in (None, {}, {'unrelated': b'changed'}):
                changed = replace(getattr(good, stage), outputs=outputs)
                damaged = replace(good, **{stage: changed})
                with self.subTest(stage=stage, outputs=outputs), self.assertRaisesRegex(RuntimeError, stage):
                    compare(damaged, good)
                with self.assertRaisesRegex(RuntimeError, stage):
                    compare(good, damaged)
        # Agreement on a damaged retry or on maintenance changing a non-table
        # file is insufficient even when every reference record matches.
        damaged = replace(good, retry=replace(end, outputs={}))
        with self.assertRaisesRegex(RuntimeError, 'uninterrupted outputs'):
            compare(damaged, damaged)
        damaged = replace(good, maintenance=reference)
        with self.assertRaisesRegex(RuntimeError, 'maintenance did not recover'):
            compare(damaged, damaged)

    def test_only_list_writes_in_the_same_phase_can_share_a_git_injection(self):
        import gc_recovery as recovery
        draft = 'write', 8, gc.TMP
        manifest = [('write', n, gc.LOCK) for n in (9, 10, 11)]
        selected = [draft, *manifest]
        peer = 'write', 7, gc.LOCK
        peers = dict.fromkeys(manifest, peer) | {draft: ('write', 5, 'draft')}
        phases = dict.fromkeys(selected, ('append', gc.BASE + ((5, 5),)))
        recovery.check_pairs(selected, peers, phases)
        changed = phases | {manifest[-1]: ('compact', gc.BASE + ((5, 5), (6, 6)))}
        with self.assertRaisesRegex(AssertionError, 'wrong Git manifest group'):
            recovery.check_pairs(selected, peers, changed)
        with self.assertRaisesRegex(AssertionError, 'wrong Git manifest group'):
            recovery.check_pairs(selected[:-1], peers, phases)
        with self.assertRaisesRegex(AssertionError, 'reused Git write'):
            recovery.check_pairs(selected, peers | {manifest[0]: peers[draft]}, phases)

    def test_git_append_failure_skips_one_name_without_consuming_its_index(self):
        import gc_recovery as recovery
        head, keep, main = tables.LOGS
        for end, failed, survivor in ((5, keep, main), (6, main, keep)):
            with self.subTest(failed=failed):
                phase = 'append', gc.BASE + ((5, end),)
                first, repaired, retry = recovery.git_layers(self.clean, phase)
                self.assertEqual(first, repaired)
                self.assertEqual(first[0], self.old)
                self.assertEqual(first[1]['range'], (5, 6))
                deleted = {k for k in self.old if isinstance(k, tuple) and k[1] != failed}
                self.assertEqual({k for k, v in first[1].items() if v is None}, deleted)
                self.assertEqual({k for k, v in first[1].items() if isinstance(k, tuple) and v},
                                 {('log', head, 5), ('log', survivor, 6)})
                self.assertEqual([row['range'] for row in retry], [(1, 6), (7, 9)])
                old, = [k for k in self.old if isinstance(k, tuple) and k[1] == failed]
                self.assertEqual(retry[0][old], self.old[old])
                self.assertIsNone(retry[1][old])
                for index, name in enumerate(tables.LOGS, 7):
                    self.assertEqual(retry[1]['log', name, index][-1], b'\n')
        # The original native predictor still requires a prefix, not a skipped name.
        wrong, _, _ = recovery.git_layers(self.clean, ('append', gc.BASE + ((5, 5),)))
        with self.assertRaisesRegex(RuntimeError, 'wrong expiry prefix'):
            gc.check_image(self.clean, tables.assemble(self.clean, wrong) | {'references': {}}, gc.BASE + ((5, 6),))
        with self.assertRaisesRegex(RuntimeError, 'unexpected skipped expiry'):
            tables.gc(self.clean, gc.BASE + ((5, 7),), skipped=keep)

    def test_git_compaction_boundary_and_both_recovery_images(self):
        import gc_recovery as recovery
        early = 'compact', gc.BASE + ((5, 5), (6, 6))
        late = 'compact', gc.BASE + ((5, 6), (7, 7))
        clean = tables.parts(self.clean)
        self.assertEqual(recovery.git_layers(self.clean, early)[:2], (clean, clean))
        first, repaired, retry = recovery.git_layers(self.clean, late)
        self.assertEqual([row['range'] for row in first], list(late[1]))
        self.assertEqual(first[-1]['log', tables.LOGS[2], 7][-1], b'')
        self.assertEqual(repaired, clean)
        self.assertEqual([row['range'] for row in retry], [(1, 10)])

        def physical(layers):
            return 420, [(420, layer) for layer in layers]

        for stage, layers in enumerate((first, repaired, retry)):
            recovery.check_layers(self.clean, physical(layers), layers, stage)
            for wrong in (first, repaired, retry):
                if wrong != layers:
                    with self.assertRaisesRegex(AssertionError, 'wrong Git input layers'):
                        recovery.check_layers(self.clean, physical(wrong), layers, stage)
            mode, rows = physical(layers)
            key = next(k for k in layers[-1] if isinstance(k, tuple))
            damaged = layers[-1].copy()
            del damaged[key]
            for wrong in ((mode+1, rows), (mode, rows[:-1]+[(mode+1, layers[-1])]),
                          (mode, rows[:-1]+[(mode, damaged)])):
                with self.assertRaisesRegex(AssertionError, 'wrong Git input layers'):
                    recovery.check_layers(self.clean, wrong, layers, stage)

    def test_git_first_gc_cannot_rely_on_next_gc_to_restore_outputs(self):
        import gc_recovery as recovery
        refs, graph = 'repo/.git/info/refs', 'repo/.git/objects/info/commit-graph'
        files = {refs: (420, b'refs'), graph: (292, b'graph')}
        pack = ([], [[b'object']], ['.pack', '.rev'], [], 2)
        outputs = files, 420, pack
        for n, target in ((7, 'reftable/tables.list.lock'), (23, 'info/refs_#'), (25, 'objects/info/packs_#')):
            site = 'write', n, '.git/'+target, errno.EIO
            message = (b'error: failed to run reflog' if n == 7 else
                       b'error: unable to update .git/'+target[:-2].encode()+b': '+os.strerror(errno.EIO).encode())
            actual = files.copy()
            if n == 23:
                del actual[refs]
            mode = None if n == 25 else 420
            result = SimpleNamespace(returncode=0, stdout=b'', stderr=message+b'\n')
            recovery.git_outputs(result, site, outputs, (actual, mode, pack))
            for bad in (b'', message, message+b'\n'+message, message+b' extra', message+b'\r\n'):
                with self.assertRaisesRegex(AssertionError, 'unexpected Git GC diagnostic'):
                    recovery.git_outputs(SimpleNamespace(returncode=0, stdout=b'', stderr=bad), site, outputs,
                                         (actual, mode, pack))
            result.stdout = b'unexpected'
            with self.assertRaisesRegex(AssertionError, 'unexpected Git GC diagnostic'):
                recovery.git_outputs(result, site, outputs, (actual, mode, pack))
            result.stdout = b''
            for image in (({k: v for k, v in actual.items() if k != graph}, mode, pack),
                          (actual | {refs: (420, b'wrong')}, mode, pack), (actual, 384, pack),
                          (actual, mode, ([], [[]], ['.pack', '.rev'], [], 2))):
                with self.assertRaisesRegex(AssertionError, 'wrong Git GC output'):
                    recovery.git_outputs(result, site, outputs, image)

    def test_advertisement_must_name_the_installed_pack(self):
        import gc_recovery as recovery
        with TemporaryDirectory() as td, patch.object(recovery.upkeep, 'result', return_value='membership'):
            repo = SimpleNamespace(packs=Path(td))
            (repo.packs/'pack-one.pack').touch()
            key = 'repo/.git/objects/info/packs'
            image = {key: (420, b'P pack-one.pack\n\n')}
            self.assertEqual(recovery.completed(repo, image), ({}, 420, 'membership'))
            self.assertEqual(recovery.completed(repo, {}, failed_packs=True), ({}, None, 'membership'))
            with self.assertRaisesRegex(AssertionError, 'published failed pack advertisement'):
                recovery.completed(repo, image, failed_packs=True)
            with self.assertRaisesRegex(AssertionError, 'wrong advertised pack'):
                recovery.completed(repo, {key: (420, b'P pack-other.pack\n\n')})

    def test_recovery_rejects_repaired_input_and_failed_next_gc(self):
        import gc_recovery as recovery
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        source = Path(tmp.name)/'source'
        copy = Path(tmp.name)/'copy'
        for root in (source, copy):
            root.mkdir()
            (root/'object').write_bytes(b'original')
            (root/gc.LIST).parent.mkdir(parents=True)
            (root/gc.LIST).write_bytes(b'base.ref\n')
        repo = SimpleNamespace(root=copy, exe='client', run=Mock(return_value=SimpleNamespace(returncode=128)))
        args = repo, 'gc --quiet', b'', self.once, 'sha1', source, gc.physical(source)
        with patch.object(writers, 'retry_state', return_value=self.clean):
            with self.assertRaisesRegex(AssertionError, 'changed next GC input'):
                recovery.next_gc(*args)
            repo.run.assert_not_called()
        with patch.object(writers, 'retry_state', return_value=self.once):
            with self.assertRaisesRegex(AssertionError, 'next GC failed'):
                recovery.next_gc(*args)
            repo.run.assert_called_once_with('gc --quiet', b'', exe='client')
            for out, err in ((b'ignored', b''), (b'', b'warning: failed to update\n')):
                repo.run.return_value = SimpleNamespace(returncode=0, stdout=out, stderr=err)
                with self.assertRaisesRegex(AssertionError, 'unexpected next GC output'):
                    recovery.next_gc(*args)
            repo.run.reset_mock()
            (copy/'object').write_bytes(b'different encoding')
            with self.assertRaisesRegex(RuntimeError, 'changed or reused GC recovery input'):
                recovery.next_gc(*args)
            repo.run.assert_not_called()
            (copy/'object').write_bytes(b'original')

            def disturb(*a, **kw):
                replacement = source/'peer'
                replacement.write_bytes(b'original')
                replacement.replace(source/'object')
                return SimpleNamespace(returncode=0)

            repo.run.side_effect = disturb
            with self.assertRaisesRegex(RuntimeError, 'changed interrupted source'):
                recovery.next_gc(*args)

    def test_recovery_requires_an_unmodified_retired_manifest(self):
        import gc_recovery as recovery
        with TemporaryDirectory() as td:
            repo = SimpleNamespace(root=Path(td))
            manifest = repo.root/gc.LIST
            manifest.parent.mkdir(parents=True)
            replacement = manifest.with_suffix('.lock')
            for change in ('in-place', 'damaged', 'aliased', 'replaced', 'clean'):
                manifest.write_bytes(b'base.ref\n')
                before = gc.physical(repo.root)
                replacement.write_bytes(b'next.ref\n')
                if change == 'clean':
                    with recovery.prior_manifest(repo, before):
                        replacement.replace(manifest)
                    continue
                if change == 'replaced':
                    replacement.write_bytes(manifest.read_bytes())
                    replacement.replace(manifest)
                with self.subTest(change=change), self.assertRaisesRegex(AssertionError, 'manifest'):
                    with recovery.prior_manifest(repo, before):
                        if change == 'aliased':
                            os.link(manifest, repo.root/'alias')
                        else:
                            manifest.write_bytes(b'next.ref\n')
                        if change != 'in-place':
                            replacement.replace(manifest)
                (repo.root/'alias').unlink(missing_ok=True)

    def test_copy_generation_must_survive_initial_inspection(self):
        import gc_recovery as recovery
        with TemporaryDirectory() as td:
            source, copy = Path(td)/'source', Path(td)/'copy'
            for root in (source, copy):
                root.mkdir()
                (root/'config').write_bytes(b'original')
            repo = SimpleNamespace(root=copy, exe='client', run=Mock())

            def inspect(*args):
                replacement = copy/'other'
                replacement.write_bytes(b'original')
                replacement.replace(copy/'config')
                return self.once

            with patch.object(writers, 'retry_state', side_effect=inspect):
                with self.assertRaisesRegex(AssertionError, 'changed next GC copy before command'):
                    recovery.next_gc(repo, 'gc --quiet', b'', self.once, 'sha1', source, gc.physical(source))
            repo.run.assert_not_called()

    def test_gc_draft_schedule_is_disjoint_from_the_36_earlier_stops(self):
        from collections import Counter
        import gc_recovery as recovery
        import io_delta
        peers = {n: (ordinal, '.git/'+path) for n, _, ordinal, path in io_delta.gc_stops()}
        peers.update({24: (17, '.git/objects/pack/tmp_pack_#'), 25: (21, '.git/objects/pack/tmp_rev_#'),
                      26: (19, '.git/objects/pack/tmp_idx_#')})
        counts = Counter()
        for n in range(1, 32):
            path = gc.TMP if n % 4 == 0 else gc.LOCK
            if n >= 24:
                path = {29: '.git/info/tmp', 30: '.git/objects/info/tmp'}.get(n, '.git/objects/pack/tmp')
            for full, error in [(True, errno.ENOSPC), (False, errno.ENOSPC), (False, errno.EIO)]:
                site = 'write', n, path, error
                case = recovery.classification(site, full)
                if n < 8 or n == 31 or (full and n >= 29):
                    self.assertIsNone(case)
                    continue
                label, peer = case
                counts[label] += 1
                if n in (27, 28):
                    self.assertEqual((label, peer), (recovery.PRIVATE, None))
                else:
                    self.assertEqual(peer, ('write', *peers[n], error))
                with self.assertRaises(AssertionError):
                    recovery.classification(('write', n, 'wrong', error), full)
                self.assertIsNone(recovery.classification(('close', *site[1:]), full))
                self.assertIsNone(recovery.classification((*site[:3], errno.EIO), True))
                self.assertIsNone(recovery.classification((*site[:3], errno.EACCES), full))
        self.assertEqual(counts, {recovery.EARLY: 36, recovery.EXPIRY: 16, recovery.DRAFT: 9, recovery.PRIVATE: 6})

    def test_failed_git_drafts_bind_raw_diagnostic_and_normalized_image(self):
        import gc_recovery as recovery
        pack = Path('tmp_pack_abc123')
        idx = Path('tmp_idx_def456')
        rev = Path('tmp_rev_ghi789')
        site = 'write', 21, '.git/objects/pack/tmp_rev_#', errno.EIO
        drafts = {pack: (1, 2, 0o100444, 1, b'pack'), idx: (1, 3, 0o100444, 1, b'index'),
                  rev: (1, 4, 0o100444, 1, b'')}
        message = (b"fatal: sha1 file '.git/objects/pack/tmp_rev_ghi789' write error: "
                   + os.strerror(errno.EIO).encode()+b'\nerror: failed to run (null)\n')
        proc = SimpleNamespace(returncode=128, stdout=b'', stderr=message)
        fields = recovery.draft_fields(proc, site, drafts)
        self.assertEqual(fields, {'repo/.git/objects/pack/tmp_pack_<random>': [(0o100444, b'pack')],
                                  'repo/.git/objects/pack/tmp_idx_<random>': [(0o100444, b'index')],
                                  'repo/.git/objects/pack/tmp_rev_ghi789': (0o100444, b'')})
        for bad in (drafts | {rev: (*drafts[rev][:4], b'extra')}, drafts | {pack: (*drafts[pack][:3], 2, b'pack')},
                    drafts | {Path('other'): drafts[rev]}, drafts | {idx: (*drafts[idx][:4], b'')}):
            with self.assertRaises(AssertionError):
                recovery.draft_fields(proc, site, bad)
        for error in (message+b'extra', message.replace(b'ghi789', b'abc123'), b'error: failed to run reflog\n'+message):
            proc.stderr = error
            with self.assertRaisesRegex(AssertionError, 'unexpected Git GC draft failure'):
                recovery.draft_fields(proc, site, drafts)

    def test_only_the_36_one_shot_gc_stops_have_a_class(self):
        import gc_recovery as recovery
        import io_delta
        pairs = {}
        for n, name, git_n, git_name in io_delta.gc_stops():
            for error in (errno.ENOSPC, errno.EIO):
                site = 'write', n, '.git/'+name, error
                peer = 'write', git_n, '.git/'+git_name, error
                self.assertEqual(recovery.stop_peer(site, False), peer)
                pairs[site] = peer
                self.assertIsNone(recovery.stop_peer(site, True))
                self.assertIsNone(recovery.stop_peer(('close', *site[1:]), False))
                self.assertIsNone(recovery.stop_peer((*site[:3], errno.EACCES), False))
                with self.assertRaisesRegex(AssertionError, 'wrong GC stop path'):
                    recovery.stop_peer(('write', n, 'other', error), False)
        self.assertEqual(len(pairs), 36)
        self.assertEqual(len(set(pairs.values())), 20)
        for n in [*range(1, 8), *range(24, 29), 31, 32]:
            self.assertIsNone(recovery.stop_peer(('write', n, gc.TMP, errno.ENOSPC), False))

    def test_class_requires_both_clients_exact_states_before_and_after_retry(self):
        from dataclasses import replace
        import gc_recovery as recovery
        from late_retry import Outcome, State
        logs = [name+b'@{0}:original' for name in tables.LOGS]
        files = {'loose objects': [], 'installed pack': ('verified', (b'\xab',)), 'objects': {b'ab': b'blob'}}
        files.update({'repo/.git/'+name: (420, name.encode()) for name in gc.ADS})
        loose = {'objects': files['objects'], 'loose objects': [('ab', 0o100444)]}
        initial = State({}, tables.members(self.initial), b'\n'.join(logs), loose)
        reference = State({}, tables.members(self.clean), b'', files)
        phase = 'append', gc.BASE+((5, 5),)
        site = 'write', 8, gc.TMP, errno.ENOSPC
        peer = recovery.stop_peer(site, False)
        # Git skips keep-tip and expires main. Native stops with both still
        # live; the symbolic HEAD view therefore still follows main.
        first = State({}, tables.members(self.once), initial.logs, loose)
        _, native_end = tables.gc(self.clean, phase[1])
        native = Outcome(128, first, first, 0, replace(reference, layers=tables.assemble(self.clean, native_end)))
        git_start, git_end = tables.gc(self.clean, gc.BASE+((5, 6),), skipped=tables.LOGS[1])
        other = replace(reference, layers=tables.assemble(self.clean, git_start), logs=logs[1])
        git = Outcome(0, other, other, 0, replace(reference, layers=tables.assemble(self.clean, git_end)))

        def verify(left=native, right=git, expected=phase, match=peer, full=False):
            return recovery.check_stop(self.clean, reference, initial, expected, left, right, site, match, full)

        verify()
        for change in ({'objects': {}}, {'loose objects': [('ab', 0o100444)]}, {'installed pack': ('verified', ())}):
            lost = replace(reference, outputs=files | change)
            with self.assertRaisesRegex(AssertionError, 'object inventory'):
                recovery.check_stop(self.clean, lost, initial, phase, native, git, site, peer, False)
        with self.assertRaisesRegex(AssertionError, 'statuses'):
            verify(full=True)
        for wrong in (None, (*peer[:3], errno.EIO), ('write', 6, *peer[2:])):
            with self.assertRaisesRegex(AssertionError, 'counterpart'):
                verify(match=wrong)
        with self.assertRaisesRegex(AssertionError, 'phase'):
            verify(expected=('append', gc.BASE+((5, 6),)))
        for client in ('left', 'right'):
            outcome = native if client == 'left' else git
            for field in ('status', 'retry_status'):
                with self.assertRaisesRegex(AssertionError, 'statuses'):
                    verify(**{client: replace(outcome, **{field: 1})})
            for stage in ('first', 'maintenance', 'retry'):
                current = getattr(outcome, stage)
                for field, value in [('layers', {}), ('refs', {b'other': b'ref'}), ('logs', b'changed'),
                                     ('outputs', current.outputs | {'objects': {}})]:
                    damaged = replace(current, **{field: value})
                    with self.subTest(client=client, stage=stage, field=field), self.assertRaisesRegex(
                            AssertionError, 'wrong GC stop state'):
                        verify(**{client: replace(outcome, **{stage: damaged})})

        draft = {'repo/.git/objects/pack/tmp_pack_<random>': [(0o100444, b'')]}
        before = replace(first, outputs=loose | draft)
        after = replace(native.retry, outputs=files | draft)
        blocked = Outcome(128, before, before, 0, after, drafts=draft)
        self.assertEqual(verify(right=blocked, full=True), (recovery.EXPIRY, peer))
        for bad in (replace(blocked, first=first), replace(blocked, maintenance=first),
                    replace(blocked, retry=native.retry), replace(blocked, status=0),
                    replace(blocked, drafts=None), replace(blocked, drafts=loose),
                    replace(blocked, first=replace(before, logs=b''))):
            with self.assertRaises(AssertionError):
                verify(right=bad, full=True)
        phase = 'objects', gc.BASE+((5, 7),)
        _, complete = tables.gc(self.clean, phase[1])
        end = replace(reference, layers=tables.assemble(self.clean, complete))
        prefix = replace(reference, outputs=loose)
        pin = Outcome(128, prefix, prefix, 0, end)
        site = 'write', 27, '.git/objects/pack/tmp', errno.ENOSPC
        self.assertEqual(recovery.check_stop(self.clean, reference, initial, phase, pin, None, site, None, True),
                         (recovery.PRIVATE, None))
        for bad in (replace(pin, first=reference), replace(pin, maintenance=reference),
                    replace(pin, retry_status=1), replace(pin, retry=prefix), replace(pin, status=0)):
            with self.assertRaises(AssertionError):
                recovery.check_stop(self.clean, reference, initial, phase, bad, None, site, None, True)
        with self.assertRaisesRegex(AssertionError, 'counterpart'):
            recovery.check_stop(self.clean, reference, initial, phase, pin, blocked, site, peer, True)

        for n, target in ((29, '.git/info/tmp'), (30, '.git/objects/info/tmp')):
            cut = 'write', n, target, errno.EIO
            expected = 'objects', gc.BASE+((5, 7),)
            _, layers = tables.gc(self.clean, expected[1])
            end = replace(reference, layers=tables.assemble(self.clean, layers))
            git_files = files.copy()
            del git_files['repo/.git/'+recovery.SERVER[n]]
            partial = files.copy()
            for name in gc.ADS[n-29:]:
                del partial['repo/.git/'+name]
            one = replace(reference, outputs=partial)
            two = replace(reference, outputs=git_files)
            left = Outcome(128, one, one, 0, end)
            right = Outcome(0, two, two, 0, end)
            args = cut, recovery.stop_peer(cut, False), False
            recovery.check_stop(self.clean, reference, initial, expected, left, right, *args)
            with self.assertRaisesRegex(AssertionError, 'wrong GC stop state'):
                recovery.check_stop(self.clean, reference, initial, expected, left,
                                    replace(right, first=reference), *args)

    def test_supplement_never_replaces_ordinary_verdicts(self):
        import faults
        opts = SimpleNamespace(upstream='git', fori='candidate', effects=['gc-full'], io_errors=True,
                               kind='sha1-reftable')
        with patch.dict(os.environ), patch.object(faults.subprocess, 'run') as supplement, \
                patch.object(io_errors, 'effects') as ordinary:
            for separate, regular in ((0, 0), (0, 1), (1, 0), (1, 1)):
                supplement.return_value.returncode = separate
                ordinary.return_value = regular
                self.assertEqual(faults.effects(opts), separate or regular)
            self.assertEqual(supplement.call_count, 4)
            self.assertEqual(ordinary.call_count, 4)
            for kind, tool in (('sha1-files', 'candidate'), ('sha256-reftable', 'git')):
                opts.kind, opts.fori = kind, tool
                faults.effects(opts)
            self.assertEqual(supplement.call_count, 4)
            self.assertEqual(ordinary.call_count, 6)

    def test_same_end_different_compaction(self):
        split = gc.BASE + ((5, 5), (6, 6))
        merged = gc.BASE + ((5, 6),)
        for actual, expected in ((split, merged), (merged, split)):
            layers, _ = tables.gc(self.clean, actual)
            image = tables.assemble(self.clean, layers) | {'references': {}}
            tables.expected(self.clean, image, 'gc-full', {})
            with self.assertRaisesRegex(RuntimeError, 'wrong expiry prefix'):
                gc.check_image(self.clean, image, expected)

    @staticmethod
    def expiry_trace():
        # Generate syscall ordinals with the actual tracer decoder.
        pid = '.git/gc.pid.lock'
        events = [('write', pid)]*3 + [('close', pid), ('rename', '.git/gc.pid'), ('close', gc.LOCK)]
        for low, high in ((5, 5), (6, 6), (5, 6), (7, 7), (5, 7)):
            if low != high:
                events.extend([('close', gc.table((high, high))+'.lock'),
                               ('close', gc.table((5, high-1))+'.lock'), ('close', gc.LOCK)])
            events += [('write', gc.TMP)] + [('write', gc.LOCK)]*3
            events += [('close', gc.LOCK), ('close', gc.TMP), ('link', gc.table((low, high))), ('rename', gc.LIST)]
            if high == 5:
                events.append(('close', gc.LOCK))
        events.append(('write', '.git/objects/pack/tmp'))
        with patch.object(io_errors, 'records', return_value=events):
            return list(io_errors.sites(None, None, 'gc-full'))

    def test_only_successful_list_moves_advance_the_prefix(self):
        trace = self.expiry_trace()
        plan = gc.phases(trace)
        self.assertEqual(plan['rename', 2, gc.LIST], ('append', gc.BASE))
        self.assertEqual(plan['close', 5, gc.LOCK], ('idle', gc.BASE+((5, 5),)))
        self.assertEqual(plan['rename', 4, gc.LIST], ('compact', gc.BASE+((5, 5), (6, 6))))
        self.assertEqual(plan['write', 16, gc.TMP], ('append', gc.BASE+((5, 6),)))
        self.assertEqual(plan[trace[-1]], ('objects', gc.BASE+((5, 7),)))
        for i, (op, n, path) in enumerate(trace):
            for damage in ([], [(op, n+1, path)], [trace[i]]*2, [(op, n, path+'.wrong')]):
                with self.assertRaisesRegex(RuntimeError, 'unexpected GC expiry'):
                    gc.phases(trace[:i]+damage+trace[i+1:])

    def test_equal_bytes_do_not_prove_ownership(self):
        with TemporaryDirectory() as td, ExitStack() as stack:
            root = Path(td).resolve()
            r = SimpleNamespace(base=root, root=root/'repo', dot=root/'repo/.git', packs=root/'repo/.git/objects/pack')
            r.packs.mkdir(parents=True)
            loose = r.dot/'objects/ab/cd'
            loose.parent.mkdir()
            loose.write_bytes(b'input')
            folder = r.dot/'reftable'
            folder.mkdir()
            name = self.initial[tables.LIST][1].decode().strip().replace('SALT', '01234567')
            (folder/'tables.list').write_text(name+'\n')
            (folder/name).write_bytes(b'original')
            clean = self.clean | {'repo/.git/'+path: (420, b'published') for path in gc.ADS}
            (r.base/'io.log').write_bytes(b'write .git/gc.pid.lock'.ljust(1024, b'\0'))
            error = io_errors.file_error(b'write gc.pid', r.dot/'gc.pid', errno.EIO)
            result = SimpleNamespace(returncode=128, stdout=b'', stderr=b'fatal: '+error+b'\n')
            args = (r, 'sha1', (clean, ('start', gc.BASE), ({}, 0)), result,
                    ('write', 1, '.git/gc.pid.lock', errno.EIO))
            for path in (folder/name, folder/'tables.list'):
                state = gc.Expiry(r, stack)
                with patch.object(writers, 'retry_state', return_value=self.initial):
                    state.check(*args)
                    replacement = folder/'replacement'
                    replacement.write_bytes(path.read_bytes())
                    replacement.replace(path)
                    with self.assertRaisesRegex(RuntimeError, 'wrong manifest generation'):
                        state.check(*args)
