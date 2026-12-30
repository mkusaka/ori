"""Offline controls for mixed-sequence trace coverage and comparisons."""
from contextlib import redirect_stdout
import hashlib
import io
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from zipfile import ZipFile

from sequence_results import TRIALS, archive, changes, review, trace


def rows(case='detach', direction='FG'):
    actions = ['continue', 'abort', 'quit', 'skip']
    if case in ('detach', 'rebase'):
        actions.append('edit-todo')
    output = []
    for phase in (['start'] if case == 'detach' else ['start', 'abort', 'continue']):
        key = [case, direction, phase]
        output.append(dict(case=key, writes=[[1, '.git/index.lock']]))
        for fault, status in [('error', 128), ('kill', -9)]:
            output.append(dict(case=key, site=[1, '.git/index.lock', fault], producer=status,
                               controls={a: [0, 0] for a in actions}, classified={}))
    return output


def read(data, case='detach'):
    return trace(map(json.dumps, data), ('sha1-files', case, 'FG'))


class SequenceResults(unittest.TestCase):
    def test_classifier_damages_live_journal_not_abort_copy(self):
        from sequence_interrupt import INDEX, classifier_controls
        head = b'1' * 40
        entry = dict(path=b'file', stage=0, mode='0o100644', flags=(4, None), oid='2'*40, stat=('match',))
        state = {'references': {b'HEAD': (b'', head, b'')}, 'objects': {head: (b'commit', b'')},
                 INDEX: (0o100644, {'checksum': True, 0: entry})}
        for name in ('sequencer/todo', 'rebase-merge/git-rebase-todo', 'rebase-apply/next'):
            journal = 'repo/.git/' + name
            copy = {'abort/' + journal: (0o100644, b'prior')}
            classifier_controls({**copy, journal: (0o100644, b'live'), **state})
            with self.assertRaises(ValueError):
                classifier_controls({**copy, **state})

    def test_phases_and_actions(self):
        for case, expected in [('detach', 10), ('rebase', 30), ('am', 24)]:
            data = rows(case)
            sites, actions = read(data, case)
            self.assertEqual(sites, 2 if case == 'detach' else 6)
            self.assertEqual(len(actions), expected)
            for i in range(len(data)):
                with self.assertRaises(ValueError):
                    read(data[:i] + data[i+1:], case)
            for action in data[1]['controls'].copy():
                del data[1]['controls'][action]
                with self.assertRaises(ValueError):
                    read(data, case)
                data[1]['controls'][action] = [0, 0]

    def test_wrong_target(self):
        for site in ([1, 'other', 'error'], [2, '.git/index.lock', 'error'],
                     [True, '.git/index.lock', 'error'], [1, '.git/index.lock', 'kill']):
            data = rows()
            data[1]['site'] = site
            with self.assertRaises(ValueError):
                read(data)
        data = rows()
        for wrong in (data + data, rows(direction='GF'), [data[0], data[2], data[1]]):
            with self.assertRaises(ValueError):
                read(wrong)

    def test_diagnostics_and_status(self):
        data = rows()
        data[2]['producer'] = 137
        data[2]['controls']['continue'] = [1, 128, '', '', 'refused']
        data[2]['classified']['continue'] = 'foreign-lock'
        self.assertIn('foreign-lock', read(data)[1].values())
        for bad in ([0, 0], [0, -9], [True, 128], [0, 0, 'delta', '', '']):
            data[2]['controls']['continue'] = bad
            with self.assertRaises(ValueError):
                read(data)
        for status in (-9, 125, False):
            data = rows()
            data[1]['producer'] = status
            with self.assertRaises(ValueError):
                read(data)

    def test_difference_is_not_equality(self):
        data = rows()
        data[1]['controls']['quit'] = [0, 0, 'index', '', '']
        before = read(data)[1]
        for reason in ('unknown', 'AUTO_MERGE+stat/TREE', 'stat/TREE+stat/TREE', ''):
            data[1]['classified']['quit'] = reason
            with self.assertRaises(ValueError):
                read(data)
        data[1]['classified']['quit'] = 'stat/TREE+AUTO_MERGE'
        self.assertEqual(changes(before, read(data)[1]), {'later stat/TREE+AUTO_MERGE': 1})
        self.assertEqual(changes(before, read(rows())[1]), {'later equal': 1})
        data[1] = dict(case=data[1]['case'], site=data[1]['site'], error='AssertionError()')
        after = read(data)[1]
        self.assertIn('exception', after.values())
        self.assertEqual(changes(before, after), {'no later action': 1})

    def test_every_key_field_matters(self):
        key = next(iter(read(rows())[1]))
        self.assertEqual(len(key), 8)
        for n in range(8):
            other = key[:n] + ('other',) + key[n+1:]
            self.assertEqual(changes({key: 'unclassified'}, {other: 'unclassified'}),
                             {'no later action': 1, 'no earlier action': 1})

    def test_guard_and_truncated_trial(self):
        with self.assertRaisesRegex(ValueError, 'missing start baseline'):
            read([])
        with self.assertRaisesRegex(ValueError, 'missing start write 1 kill'):
            read(rows()[:-1])

    def test_duplicate_key(self):
        with self.assertRaisesRegex(ValueError, 'duplicate JSON key'):
            trace(iter(['{"case":[],"case":[]}']), TRIALS[0])

    def test_timestamped_job(self):
        with TemporaryDirectory() as tmp, redirect_stdout(io.StringIO()):
            root = Path(tmp)/'1'
            root.mkdir()
            job = dict(name='sequence (sha1-files, detach, FG)', id=2, run_attempt=1,
                       run_id=1, head_sha='a'*40, conclusion='failure')
            (root/'jobs.json').write_text(json.dumps(dict(jobs=[job], total_count=1)))
            data = rows()
            data[2]['controls']['skip'] = [1, 0, '', '', '']
            (root/'2.log').write_text('setup\n' + ''.join(
                '2026-01-01T00:00:00.0000000Z ' + json.dumps(row) + '\n' for row in data))
            results, complete = review(root)
            self.assertFalse(complete)
            self.assertEqual(results, read(data)[1])
            self.assertEqual(list(results.values()).count('unclassified'), 1)

    def test_archive_reads_only_the_verified_bytes(self):
        with TemporaryDirectory() as tmp:
            path = Path(tmp)/'trial.zip'
            with ZipFile(path, 'w') as z:
                z.writestr('sequence.jsonl', 'checked')
            digest = 'sha256:' + hashlib.sha256(path.read_bytes()).hexdigest()

            class Item(dict):
                def __getitem__(self, key):
                    path.unlink()
                    return super().__getitem__(key)

            self.assertEqual(list(archive(path, Item(digest=digest))), [b'checked'])

    def test_grouped_run(self):
        with TemporaryDirectory() as tmp, redirect_stdout(io.StringIO()):
            root = Path(tmp)/'10'
            root.mkdir()
            sha = 'a'*40
            steps, items = [], []
            for trial in TRIALS:
                steps.append(dict(name=' '.join(trial), conclusion='success'))
                name = 'sequence-' + '-'.join(trial)
                path = root/(name + '.zip')
                with ZipFile(path, 'w') as z:
                    z.writestr('sequence.jsonl', '\n'.join(map(json.dumps, rows(*trial[1:]))))
                    if trial[2] == 'FG':
                        z.writestr('sequence.stderr', 'diagnostic, not JSON')
                items.append(dict(name=name, workflow_run=dict(id=10, head_sha=sha),
                                  digest='sha256:' + hashlib.sha256(path.read_bytes()).hexdigest()))
            jobs = [dict(name=f'sequence shard {i}', id=i+1, steps=steps[i*8:i*8+8], run_attempt=1,
                         run_id=10, head_sha=sha) for i in range(6)]

            def run():
                (root/'jobs.json').write_text(json.dumps(dict(jobs=jobs, total_count=6)))
                (root/'artifacts.json').write_text(json.dumps(dict(artifacts=items, total_count=len(items))))
                return review(root)

            original, full = run()
            self.assertTrue(full)
            self.assertEqual(len(original), 8 * (10 + 30 + 4*24))
            steps[0]['conclusion'] = 'failure'
            items[1]['digest'] = 'bad'
            path.unlink()
            partial, full = run()
            self.assertFalse(full)
            self.assertEqual(len(original) - len(partial), 10 + 10 + 24)
            items.append(items[0])
            with self.assertRaises(ValueError):
                run()
            items.pop()
            jobs[0]['run_attempt'] = 2
            with self.assertRaises(ValueError):
                run()


if __name__ == '__main__':
    unittest.main()
