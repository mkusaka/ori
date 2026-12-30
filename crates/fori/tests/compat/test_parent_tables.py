"""Keep recursive update evidence separate from the state used for verdicts."""
from contextlib import redirect_stdout
from copy import deepcopy
from io import StringIO
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import results
import run
import state


SCENARIO = 'submodule.recursive-names'
ROOT = 'outer/.git/modules/parent/reftable/'
FIRST = '0x000000000001-0x000000000005-SALT.ref'
NEXT = '0x000000000006-0x000000000006-SALT.ref'


def parent(split):
    listing = FIRST + '\n' + (NEXT + '\n' if split else '')
    image = {ROOT+'tables.list': (0, listing.encode()),
             ROOT+FIRST: (0, {'version': 1, 'range': (1, 5),
                             ('ref', b'HEAD'): (2, 3, b'refs/heads/main'),
                             ('log', b'HEAD', 4): (b'clone: from <ROOT>/repo\n',),
                             ('log', b'HEAD', 2): None})}
    if split:
        image[ROOT+NEXT] = (0, {'version': 1, 'range': (6, 6), ('ref', b'HEAD'): (0, 1, ()),
                                ('log', b'HEAD', 6): (b'checkout: moving from main\n',)})
    return image


class Client:
    def __init__(self, size):
        self.size = size
        self.image = parent(False)

    def state(self, *, table_sizes=None):
        if table_sizes is not None:
            table_sizes.update({ROOT+FIRST: self.size, ROOT+NEXT: 297})
        return self.image


class ParentTables(unittest.TestCase):
    def setUp(self):
        self.clients = Client(501), Client(503)
        check = dict(exit=0, stdout='', stderr='')
        self.row = dict(scenario=SCENARIO, kind='sha1-reftable', result='equal', steps=1,
                        fsck=dict(upstream=check, candidate=check))

    def review(self, row, status):
        with redirect_stdout(StringIO()) as out:
            self.assertEqual(results.review([json.loads(json.dumps(row))], row['kind'],
                                            r'^submodule\.recursive-names$'), status)
        return out.getvalue()

    def test_sizes_are_diagnostic_but_a_split_is_still_different(self):
        initial = run.paired_states(self.clients, self.row, 1, 'before')
        self.assertFalse(run.difference(*initial))
        self.clients[1].image = parent(True)
        final = run.paired_states(self.clients, self.row, 1, 'after')
        self.assertTrue(run.difference(*final))
        self.row['result'] = 'different'
        output = self.review(self.row, 1)
        self.assertIn('501 bytes, weight 410', output)
        self.assertIn('503 bytes, weight 412; 6-6: 297 bytes, weight 206', output)
        stack = self.row['parent_tables']['after']['candidate']
        self.assertEqual(stack[0]['logs'], [[4, 'HEAD', 'clone: from <ROOT>/repo\n'], [2, 'HEAD', None]])
        self.assertEqual(stack[0]['refs'], [[3, 'HEAD', 3]])
        self.assertEqual(stack[1]['refs'], [[6, 'HEAD', 1]])
        self.clients[1].image = parent(False)
        run.paired_states(self.clients, self.row, 2, 'before')
        self.assertEqual(len(stack), 2)

    def test_missing_or_malformed_receipts_do_not_certify_an_equal_row(self):
        run.paired_states(self.clients, self.row, 1, 'before')
        for client in self.clients:
            client.image = parent(True)
        run.paired_states(self.clients, self.row, 1, 'after')
        self.review(self.row, 0)
        stale = deepcopy(self.row)
        stale['parent_tables']['after'] = stale['parent_tables']['before']
        with self.assertRaisesRegex(ValueError, 'parent diagnostics'):
            self.review(stale, 0)
        for change in (dict(weight=409), dict(range=[5, 1]), dict(logs=[[6, 'HEAD', 'outside']]),
                       dict(refs=[[3, 'HEAD', 'bad']]), dict(logs=[]), dict(logs=[[4, 'HEAD', 'wrong']]),
                       dict(bytes=True)):
            row = deepcopy(self.row)
            row['parent_tables']['after']['upstream'][0].update(change)
            with self.subTest(change=change), self.assertRaisesRegex(ValueError, 'parent diagnostics'):
                self.review(row, 0)
        del self.row['parent_tables']['before']['candidate']
        with self.assertRaisesRegex(ValueError, 'parent diagnostics'):
            self.review(self.row, 0)
        self.row['result'] = 'failed'
        self.assertIn('incomplete', self.review(self.row, 1))

    def test_unlisted_and_malformed_tables_still_reach_the_comparator(self):
        self.clients[1].image[ROOT+NEXT] = (0, b'invalid')
        states = run.paired_states(self.clients, self.row, 1, 'before')
        self.assertIn('unexpected', run.difference(*states))
        self.clients[1].image[ROOT+FIRST] = (0, b'invalid')
        states = run.paired_states(self.clients, self.row, 1, 'after')
        self.assertTrue(run.difference(*states))
        self.assertIn('error', self.row['parent_tables']['after']['candidate'])

    def test_duplicate_manifest_entry_does_not_repeat_records(self):
        self.clients[1].image[ROOT+'tables.list'] = (0, ((FIRST+'\n')*2).encode())
        states = run.paired_states(self.clients, self.row, 1, 'before')
        self.assertTrue(run.difference(*states))
        self.assertEqual(self.row['parent_tables']['before']['candidate'],
                         {'error': 'duplicate parent table', 'position': 1})

    def test_snapshot_uses_original_byte_length_and_normalizes_the_clone_source(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp)
            folder = base/ROOT
            folder.mkdir(parents=True)
            name = FIRST.replace('SALT', '12345678')
            (folder/name).write_bytes(b'x'*501)
            (folder/'tables.list').write_text(name+'\n')
            data = parent(False)[ROOT+FIRST][1]
            data['log', b'HEAD', 4] = (f'clone: from {base}/repo\n'.encode(),)
            sizes = {}
            with patch.object(state, 'objects', return_value={}), patch.object(state, 'references', return_value={}), \
                    patch.object(state, 'table', return_value=data):
                image = state.snapshot(None, base, {}, 'sha1', table_sizes=sizes)
            self.assertEqual(sizes, {ROOT+FIRST: 501})
            self.assertEqual(image[ROOT+FIRST][1], parent(False)[ROOT+FIRST][1])
            self.assertNotIn(tmp, repr(run.parent_stack(image, sizes)))

    def test_version_two_header_and_footer(self):
        self.row['kind'] = 'sha256-reftable'
        for phase in ('before', 'after'):
            for client in self.clients:
                client.image = parent(phase == 'after')
                for key in (FIRST, NEXT):
                    if ROOT+key in client.image:
                        client.image[ROOT+key][1]['version'] = 2
            run.paired_states(self.clients, self.row, 1, phase)
        self.assertIn('501 bytes, weight 402', self.review(self.row, 0))

    def test_files_and_other_scenarios_do_not_collect_table_sizes(self):
        for row in (dict(self.row, kind='sha1-files'), dict(self.row, scenario='other')):
            run.paired_states(self.clients, row, 1, 'before')
            self.assertNotIn('parent_tables', row)


if __name__ == '__main__':
    unittest.main()
