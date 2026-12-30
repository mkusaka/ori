"""A barrier needs the right draft, publication and position in the trace."""
import sys
import unittest

import durability as d


class Durability(unittest.TestCase):
    def test_buffered_packed_refs_need_flush_then_barrier_then_rename(self):
        draft = d.PACKED
        flush = ('flush', draft)
        sync = (d.HARD, draft)
        publish = ('rename', '.git/packed-refs')
        for native in (False, True):
            output = ('write', draft) if native else flush
            for mask, barriers in ((0, []), (32, [sync])):
                self.assertEqual(d.check([output, *barriers, publish], 'pack-refs', mask, 'fsync', native),
                                 {'reference'})
            for damaged in ([publish], [sync, publish], [output, publish], [sync, output, publish],
                            [output, publish, sync], [output, sync, ('rename', '.git/index')],
                            [output, sync, ('link', '.git/packed-refs')]):
                with self.subTest(native=native, events=damaged), self.assertRaises(RuntimeError):
                    d.check(damaged, 'pack-refs', 32, 'fsync', native)
            with self.assertRaisesRegex(RuntimeError, 'disabled component'):
                d.check([output, sync, publish], 'pack-refs', 0, 'fsync', native)
        with self.assertRaisesRegex(RuntimeError, 'missing packed reference write'):
            d.check([flush, sync, publish], 'pack-refs', 32, 'fsync', True)
        with self.assertRaisesRegex(RuntimeError, 'missing packed reference flush'):
            d.check([('write', draft), sync, publish], 'pack-refs', 32, 'fsync', False)

    def test_reftable_append_and_compaction_use_distinct_list_barriers(self):
        manifest = d.LIST+'.lock'

        def transaction(start, native):
            draft = f'.git/reftable/tmp-{start}'
            target = f'.git/reftable/0x{start:012x}-0x000000000004-9876abcd.ref'
            table = [('write', draft), (d.HARD, draft)]
            install = [('link' if native else 'rename', target)]
            listing = [('write', manifest), (d.HARD, manifest)]
            return table + (listing+install if native else install+listing) + [('rename', d.LIST)]

        for native in (False, True):
            append, compact = (transaction(i, native) for i in (4, 1))
            events = append+compact
            self.assertEqual(d.check(events, 'update-ref', 32, 'fsync', native), {'reference'})
            for i in range(len(events)):
                with self.subTest(native=native, dropped=events[i]), self.assertRaises(RuntimeError):
                    d.check(events[:i]+events[i+1:], 'update-ref', 32, 'fsync', native)
            for damaged in (append, compact, compact+append, append+transaction(2, native),
                            append+compact+compact, append[:-1]+compact+[append[-1]]):
                with self.assertRaises(RuntimeError):
                    d.check(damaged, 'update-ref', 32, 'fsync', native)

    def test_loose_ref_and_log_cannot_be_covered_by_another_command(self):
        ref = '.git/refs/heads/new'
        write, sync = ('write', ref+'.lock'), (d.HARD, ref+'.lock')
        log = ('write', '.git/logs/refs/heads/new')
        rename = ('rename', ref)
        self.assertEqual(d.check([write, sync, log, rename], 'update-ref', 32, 'fsync', True),
                         {'reference', 'reflog'})
        for damaged in ([log, rename], [write, sync, rename], [write, sync, rename, log],
                        [write, sync, log, ('rename', ref+'-other')]):
            with self.assertRaises(RuntimeError):
                d.check(damaged, 'update-ref', 32, 'fsync', True)

    def test_batch_needs_its_own_hardware_barrier_and_public_link(self):
        obj = '.git/objects/tmp_objdir-transaction-abcdef/aa/tmp_obj_123456'
        link = ('link', '.git/objects/aa/'+'b'*38)
        for native, name in ((False, 'bulk_fsync_123456'), (True, 'tmp_fori_10_2')):
            soft = d.HARD if native and sys.platform == 'linux' else d.SOFT
            write = [('write', obj), (soft, obj)]
            barrier = (d.HARD, '.git/objects/'+name)
            index = [('write', '.git/index.lock'), ('rename', '.git/index')]
            self.assertEqual(d.check([*write, barrier, link, *index], 'add', 1, 'batch', native),
                             {'loose-object', 'index'})
            for damaged in ([*write, link, barrier], [*write, (d.HARD, '.git/unrelated'), link],
                            [*write, barrier], [*write, barrier, ('link', obj+'-private')]):
                with self.assertRaises(RuntimeError):
                    d.check(damaged+index, 'add', 1, 'batch', native)

    def test_commit_needs_two_distinct_objects_and_both_logs(self):
        events = []
        for n in (1, 2):
            events.extend([('write', f'.git/objects/tmp_{n}'), ('link', str(n)*38)])
            if n == 1:
                events.extend([('write', '.git/index.lock'), ('rename', '.git/index')])
        events.extend([('write', '.git/refs/heads/main.lock'), ('write', '.git/logs/HEAD'),
                       ('write', '.git/logs/refs/heads/main'), ('rename', '.git/refs/heads/main')])
        self.assertEqual(d.check(events, 'commit', 0, None, True), {'loose-object', 'index', 'reference', 'reflog'})
        for i in range(len(events)):
            with self.subTest(dropped=events[i]), self.assertRaises(RuntimeError):
                d.check(events[:i]+events[i+1:], 'commit', 0, None, True)

    def test_graph_publication_needs_its_own_draft_and_destination(self):
        graph = '.git/objects/info/commit-graph'
        draft = graph+'.lock'
        output = [('write', draft), (d.HARD, draft)]
        rename = ('rename', graph)
        self.assertEqual(d.check([*output, rename], 'commit-graph', 8, 'fsync', True), {'commit-graph'})
        for damaged in ([rename], [*output, ('rename', graph+'-other')], [*output, rename, rename]):
            with self.assertRaises(RuntimeError):
                d.check(damaged, 'commit-graph', 8, 'fsync', True)

    def test_pack_components_must_share_the_same_stem_and_publish_index_last(self):
        drafts = [('write', '.git/objects/pack/tmp_'+kind) for kind in ('pack', 'idx', 'rev')]
        stem = '.git/objects/pack/pack-'+'a'*40
        pack, rev, idx = [('link', stem+'.'+kind) for kind in ('pack', 'rev', 'idx')]
        self.assertEqual(d.check([*drafts, pack, rev, idx], 'pack-objects', 0, None, True),
                         {'pack', 'pack-metadata'})
        for damaged in ([pack], [pack, idx, rev], [pack, rev, ('link', stem+'b.idx')], [pack, rev, rev]):
            with self.assertRaises(RuntimeError):
                d.check(drafts+damaged, 'pack-objects', 0, None, True)
