"""Offline controls for mixed-sequence trace coverage and comparisons."""
from contextlib import redirect_stderr, redirect_stdout
from copy import deepcopy
import hashlib
import io
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch
from zipfile import BadZipFile, ZipFile

from sequence_results import (REBASE, counted_total, RESTORE, TRIALS, archive, changes, main, recovery_statuses, report_changes,
                              review, trace, transitions)


def rows(case='detach', direction='FG', *, start_paths=None):
    actions = ['continue', 'abort', 'quit', 'skip']
    if case in ('detach', 'rebase'):
        actions.append('edit-todo')
    output = []
    for phase in (['start'] if case == 'detach' else ['start', 'abort', 'continue']):
        key = [case, direction, phase]
        paths = start_paths if phase == 'start' and start_paths else ['.git/index.lock']
        writes = [[i, path] for i, path in enumerate(paths, 1)]
        output.append(dict(case=key, writes=writes))
        for event in writes:
            for fault, status in [('error', 128), ('kill', -9)]:
                output.append(dict(case=key, site=event+[fault], producer=status,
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
        data[2]['controls']['continue'] = [1, 128, '', '', 'hint: Before retrying, check for active writers']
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

    def test_clipped_lock_diagnostic_identifies_the_exact_recovery(self):
        data = rows()
        message = "error: '" + 'directory/' * 10 + "repo/.git/index.lock' exists: another process\nBefore retrying"
        self.assertNotIn('Before retrying', message[:140])
        data[2]['classified']['continue'] = 'foreign-lock'
        control = [1, 128, '', '', message[:140]]
        data[2]['controls']['continue'] = control
        with self.assertRaisesRegex(ValueError, 'start write 1 kill continue: missing native diagnostic '
                                               'for foreign-lock .*140 saved characters'):
            read(data)
        control[-1] = message
        self.assertIn('foreign-lock', read(data)[1].values())

    def test_refusal_needs_its_own_native_diagnostic(self):
        for reason, message in [('foreign-lock', 'Before retrying'),
                                ('unverified-progress', 'cannot verify the pending pick'),
                                ('unverified-progress', 'index matches the'),
                                ('unverified-progress', 'unfinished pick'),
                                ('unverified-progress', 'incomplete rebase todo'),
                                ('missing-head-name', 'invalid rebase head-name'),
                                ('attached-branch', 'branch changed during rebase'),
                                ('moved-branch', 'am after moving HEAD'),
                                ('incomplete-abort-safety', 'malformed object name'),
                                ('incomplete-mail-count', 'Needed a single revision')]:
            action = 'abort' if reason == 'incomplete-mail-count' else 'continue'
            data = rows()
            data[1]['classified'][action] = reason
            values = [1, 128, 'delta', message, 'error: ' + message]
            data[1]['controls'][action] = values
            with self.subTest(reason=reason, message=message):
                self.assertIn(reason, read(data)[1].values())
                for unrelated in ('', 'error: permission denied', 'fatal: not supported by fori yet'):
                    values[-1] = unrelated
                    with self.assertRaisesRegex(ValueError, 'missing native diagnostic'):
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

    def test_counted_total_allows_only_the_total(self):
        state = {REBASE+'done': (0o644, b'pick a\n'), REBASE+'git-rebase-todo': (0o644, b'pick b\nexec x\n\n# help\n')}
        git, fori = state | {REBASE+'end': (0o644, b'2\n')}, state | {REBASE+'end': (0o644, b'3\n')}
        self.assertTrue(counted_total(git, git, fori))
        self.assertTrue(counted_total(state, state, fori))
        self.assertFalse(counted_total(git, fori, fori))
        self.assertFalse(counted_total(git, git, git))
        self.assertFalse(counted_total(git, git, fori | {REBASE+'done': (0o644, b'pick c\n')}))

    def test_retained_total_is_a_distinct_first_write_refusal(self):
        reason = 'keeps the original total'
        path = '.git/rebase-merge/done.lock'
        delta = r"/'repo/.git/rebase-merge/end'[1] byte 0: b'2\n' != b'3\n'"
        err = 'error: you have staged changes in your working tree'
        for kind in ('sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable'):
            n = 19 if kind.endswith('-reftable') else 18
            earlier = ['.git/index.lock'] * (n-1)
            data = rows('rebase', start_paths=earlier+[path])

            def parse(lines, direction='FG'):
                return trace(map(json.dumps, lines), (kind, 'rebase', direction))[1]

            trial = data[2*n-1]
            trial['controls']['continue'] = [1, 1, delta, err, err]
            old = parse(data)
            trial['classified']['continue'] = reason
            result = parse(data)
            key = (kind, 'rebase', 'FG', 'start', n, path, 'error', 'continue')
            self.assertEqual(old[key], 'unclassified')
            self.assertEqual(result, {**old, key: reason})
            self.assertEqual(changes(old, result), {'later '+reason: 1})
            for bad in ([0, 0], [1, 1], [1, 128, delta, err, err], [1, 1, 'other', err, err],
                        [1, 1, delta.replace('3', '4'), err, err], [1, 1, delta, err, 'not supported by fori']):
                damaged = deepcopy(data)
                damaged[2*n-1]['controls']['continue'] = bad
                with self.assertRaises(ValueError):
                    parse(damaged)
            for target in (1, 2*n, 2*n+2):
                damaged = deepcopy(data)
                damaged[target].update(controls=trial['controls'], classified=trial['classified'], producer=128)
                with self.assertRaises(ValueError):
                    parse(damaged)
            for paths, direction in [(earlier+[path], 'GF'), (earlier+['.git/other.lock'], 'FG'),
                                     (earlier[:-1]+[path, path], 'FG'), (earlier[:-1]+[path], 'FG')]:
                damaged = rows('rebase', direction, start_paths=paths)
                damaged[2*len(paths)-1].update(controls=trial['controls'], classified=trial['classified'])
                with self.assertRaises(ValueError):
                    parse(damaged, direction)
            controls = trial['controls']
            for patch in (dict(producer=1), dict(controls={**controls, 'abort': [1, 1]}),
                          dict(classified={'skip': reason}, controls={**controls, 'skip': controls['continue']})):
                damaged = deepcopy(data)
                damaged[2*n-1].update(patch)
                with self.assertRaises(ValueError):
                    parse(damaged)

    def test_retained_total_requires_complete_snapshots(self):
        from sequence_interrupt import INDEX, check_restored, check_retained
        journal = 'repo/.git/rebase-merge/'
        end = journal+'end'
        todo = journal+'git-rebase-todo'
        picks = [b'pick first\n', b'pick second\n', b'pick third\n']
        start = {'references': {b'HEAD': (b'refs/heads/topic', b'tip', b'')},
                 'objects': {b'tip': (b'commit', b'body')}, INDEX: (33188, {'checksum': True}),
                 'repo/file': (33188, b'file'), 'repo/.git/logs/HEAD': (33188, b'log')}
        right = {**start, end: (33188, b'3\n'), todo: (33188, b''.join(picks[1:])),
                 todo+'.backup': (33188, b''.join(picks)+b'\n# Rebase topic\n')}
        before = {**right, 'log': b'trace', 'hit': 16832}
        left = {**right, end: (33188, b'2\n')}
        check_retained(before, left, right, picks)
        check_restored(start, start)
        for key in right.keys() | {journal+'done', 'repo/.git/extra', 'repo/.git/index.lock'}:
            with self.assertRaises(ValueError):
                check_retained(before, {**left, key: None}, right, picks)
            with self.assertRaises(ValueError):
                check_retained(before, left, {**right, key: None}, picks)
        for patch in ({end: (33188, b'4\n')}, {todo: (33188, picks[1])}, {journal+'done': (33188, b'')},
                      {todo+'.backup': (33188, b''.join(reversed(picks)))}, {INDEX: (33188, {'checksum': False})}):
            with self.assertRaises(ValueError):
                check_retained({**before, **patch}, {**left, **patch}, {**right, **patch}, picks)
        for patch in ({'references': {}}, {'objects': {}}, {INDEX: ()}, {'repo/file': ()}, {journal[:-1]: 16832}):
            with self.assertRaises(ValueError):
                check_restored(start, {**start, **patch})

    def test_every_key_field_matters(self):
        key = next(iter(read(rows())[1]))
        self.assertEqual(len(key), 8)
        for n in range(8):
            other = key[:n] + ('other',) + key[n+1:]
            self.assertEqual(changes({key: 'unclassified'}, {other: 'unclassified'}),
                             {'no later action': 1, 'no earlier action': 1})

    def test_recovered_success_and_matching_refusal_are_distinct(self):
        trial = ('sha1-reftable', 'rebase', 'FG')
        before, after = rows(*trial[1:]), rows(*trial[1:])
        for row in before[-2:]:
            row['controls']['abort'] = [0, 1, 'AUTO_MERGE', '', 'branch changed']
        after[-1]['controls']['abort'] = [1, 1]
        old, new = {}, {}
        _, left = trace(map(json.dumps, before), trial, statuses=old)
        _, right = trace(map(json.dumps, after), trial, statuses=new)
        self.assertEqual(changes(left, right), {'later equal': 2})
        with redirect_stdout(io.StringIO()) as output:
            self.assertTrue(report_changes(left, right, old, new, details=True))
        text = output.getvalue()
        self.assertIn("('unclassified', 0, 1) -> ('equal', 0, 0) 1", text)
        self.assertIn("('unclassified', 0, 1) -> ('equal', 1, 1) 1", text)
        records = [json.loads(line[7:]) for line in text.splitlines() if line.startswith('action ')]
        self.assertEqual(len(records), 2)
        for record, fault, rc, result in zip(records, ('error', 'kill'), (128, -9), (0, 1)):
            self.assertEqual(record, dict(key=[*trial, 'continue', 1, '.git/index.lock', fault, 'abort'],
                                          before='unclassified', after='equal', old=[rc, 0, 1], new=[rc, result, result]))

    def test_classification_is_not_a_matching_refusal(self):
        data = rows()
        data[1]['controls']['skip'] = [1, 128, 'TREE', '', 'hint: Before retrying, check for active writers']
        trial = ('sha256-files', 'detach', 'FG')
        old, new = {}, {}
        _, left = trace(map(json.dumps, data), trial, statuses=old)
        data[1]['classified']['skip'] = 'foreign-lock'
        _, right = trace(map(json.dumps, data), trial, statuses=new)
        change, = transitions(left, right, old, new)
        self.assertEqual(change[1:], ('unclassified', (128, 1, 128), 'foreign-lock', (128, 1, 128)))

    def test_missing_previous_failure_is_not_a_clean_comparison(self):
        key = ('sha256-reftable', 'revert', 'GF', 'continue', 12, 'file', 'kill', 'continue')
        shifted = (*key[:4], 13, *key[5:])
        for prior in ({key: 'unclassified'}, {(*key[:-1], 'exception'): 'exception'}):
            with patch('sys.argv', ['sequence_results', '2', '--before', '1']), redirect_stdout(io.StringIO()), \
                    patch('sequence_results.review', side_effect=[({shifted: 'equal'}, True), (prior, True)]):
                self.assertEqual(main(), 1)

    def test_shifted_actions_never_replace_lost_successes_or_refusals(self):
        key = (*TRIALS[0], 'start', 1, 'index.lock', 'error', 'skip')
        shifted = (*key[:4], 2, *key[5:])
        for reason, result in [('equal', (128, 0, 0)), ('foreign-lock', (128, 0, 1))]:
            with self.subTest(reason=reason), redirect_stdout(io.StringIO()) as output:
                self.assertFalse(report_changes({key: reason}, {shifted: reason}, {key: result},
                                                {shifted: result}, details=True))
                text = output.getvalue()
                self.assertIn('coverage shared 0 lost 1 new 1', text)
                lost, gained = [json.loads(line[7:]) for line in text.splitlines() if line.startswith('action ')]
                self.assertEqual(lost, dict(key=list(key), before=reason, old=list(result), after=None, new=None))
                self.assertEqual(gained, dict(key=list(shifted), before=None, old=None, after=reason, new=list(result)))

    def test_only_new_controls_do_not_invalidate_retained_coverage(self):
        key = (*TRIALS[0], 'start', 1, 'index.lock', 'error', 'abort')
        other = (*key[:-1], 'skip')
        old = {key: (128, 0, 0)}
        new = {**old, other: (128, 1, 1)}
        before, after = {key: 'equal'}, {key: 'equal', other: 'equal'}
        with redirect_stdout(io.StringIO()) as output:
            self.assertTrue(report_changes(before, after, old, new, details=True))
        self.assertIn('coverage shared 1 lost 0 new 1', output.getvalue())
        self.assertEqual(list(transitions(before, after, old, new)), [(other, None, None, 'equal', new[other])])

    def test_classified_or_equal_action_changes_are_visible(self):
        key = (*TRIALS[0], 'start', 1, 'index.lock', 'error', 'continue')
        for left, right, old, new in [
                ('equal', 'equal', (128, 0, 0), (128, 1, 1)),
                ('equal', 'equal', (128, 1, 1), (1, 1, 1)),
                ('stat/TREE', 'stat/TREE+AUTO_MERGE', (128, 0, 0), (128, 0, 0)),
                ('attached-branch', 'equal', (128, 1, 1), (128, 1, 1)),
                ('equal', 'unverified-progress', (128, 0, 0), (128, 0, 1))]:
            with self.subTest(left=left, right=right):
                self.assertEqual(list(transitions({key: left}, {key: right}, {key: old}, {key: new})),
                                 [(key, left, old, right, new)])

    def test_new_refusals_after_shared_success_are_not_matching_rejections(self):
        before, after, old, new = {}, {}, {}, {}
        for i, (prior, later) in enumerate([((0, 0), (0, 128)), ((1, 1), (1, 128)),
                                            ((0, 0), (1, 1)), ((0, 0), (0, 128))]):
            key = ('sha1-files', 'revert', 'FG', 'start', i + 1, 'index.lock', 'error', 'continue')
            before[key], after[key] = 'equal', 'unverified-progress' if later[1] == 128 else 'equal'
            old[key], new[key] = (128, *prior), (128, *later)
        with redirect_stdout(io.StringIO()) as output:
            self.assertTrue(report_changes(before, after, old, new))
        self.assertIn('previously successful, now only Git succeeds: revert continue unverified-progress 2',
                      output.getvalue().splitlines())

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

    def test_native_guard_receipt_follows_success_only(self):
        import sequence_interrupt as producer
        with patch.object(producer.signal, 'alarm'), patch.object(producer.overlap, 'build_trace'), \
                patch.object(producer.overlap, 'require_dynamic'), patch.object(producer, 'Repo'), \
                patch.object(producer, 'phases', return_value=[]), patch.object(producer, 'check_retry') as guard:
            for case, direction, tools, expected in [('detach', 'FG', ('git', 'fori'), True),
                                                      ('detach', 'GF', ('git', 'fori'), False),
                                                      ('detach', 'FG', ('git', 'git'), False),
                                                      ('rebase', 'FG', ('git', 'fori'), False)]:
                args = ['sequence_interrupt', 'sha1-files', '--case', case, '--producer', direction]
                with patch('sys.argv', args), patch.object(producer, 'TOOLS', tools), \
                        redirect_stderr(io.StringIO()) as err, redirect_stdout(io.StringIO()) as out:
                    guard.reset_mock()
                    self.assertEqual(producer.main(), 0)
                    self.assertEqual(guard.call_count, int(expected))
                    self.assertEqual(out.getvalue(), '')
                    self.assertEqual(err.getvalue(), 'PASS native sequence guards sha1-files detach FG\n' if expected else '')
                    if expected:
                        guard.side_effect = AssertionError('peer edit lost')
                        with redirect_stderr(io.StringIO()) as failed, self.assertRaises(AssertionError):
                            producer.main()
                        self.assertFalse(failed.getvalue())
                        guard.side_effect = None

    def test_guard_receipts_bind_kind_case_and_producer(self):
        with TemporaryDirectory() as tmp:
            path = Path(tmp)/'trial.zip'
            trial = ('sha1-files', 'detach', 'FG')
            marker = 'PASS native sequence guards sha1-files detach FG\n'

            def read_guard(text, identity=trial, *, replay=False):
                with ZipFile(path, 'w') as z:
                    z.writestr('sequence.jsonl', 'trace')
                    z.writestr('sequence.stderr', text)
                item = dict(digest='sha256:' + hashlib.sha256(path.read_bytes()).hexdigest())
                return list(archive(path, item, trial=identity, require_guards=not replay, require_replay=replay))

            self.assertEqual(read_guard('warning\n' + marker), [b'trace'])
            evidence = 'PASS replay evidence sha1-files reset draft manual modify-delete GF FG\n'
            self.assertEqual(read_guard(evidence + 'warning\n' + marker, replay='progress'), [b'trace'])
            ambiguous = 'PASS ambiguous replay refusals sha1-files cherry-pick revert GF FG\n'
            for pair in (evidence + ambiguous, ambiguous + evidence):
                self.assertEqual(read_guard(pair + marker, replay='ambiguous'), [b'trace'])
            for text in (evidence + marker, ambiguous + marker, evidence + marker + ambiguous,
                         evidence + ambiguous * 2 + marker, evidence + ambiguous.replace('revert ', '') + marker,
                         evidence + ambiguous.replace('sha1-files', 'sha256-files') + marker):
                with self.assertRaisesRegex(ValueError, 'guard receipt'):
                    read_guard(text, replay='ambiguous')
            for text in (marker, evidence, marker + evidence, evidence * 2 + marker,
                         evidence.replace('sha1', 'sha256') + marker, evidence.replace('manual ', '') + marker,
                         evidence.replace('GF FG', 'FG GF') + marker):
                with self.assertRaisesRegex(ValueError, 'guard receipt'):
                    read_guard(text, replay='progress')
            for identity in [('sha1-files', 'detach', 'GF'), ('sha1-files', 'rebase', 'FG')]:
                with self.assertRaisesRegex(ValueError, 'guard receipt'):
                    read_guard(evidence, identity)
            for text in ('', marker * 2, marker.replace('sha1', 'sha256'), marker.replace('FG', 'GF')):
                with self.assertRaisesRegex(ValueError, 'guard receipt'):
                    read_guard(text)
            for identity in [('sha1-files', 'detach', 'GF'), ('sha1-files', 'rebase', 'FG')]:
                with self.assertRaisesRegex(ValueError, 'guard receipt'):
                    read_guard(marker, identity)

    def test_require_stderr_distinguishes_missing_empty_and_corrupt(self):
        with TemporaryDirectory() as tmp:
            path = Path(tmp)/'trial.zip'

            def item():
                return dict(digest='sha256:' + hashlib.sha256(path.read_bytes()).hexdigest())

            with ZipFile(path, 'w') as z:
                z.writestr('sequence.jsonl', 'trace')
            self.assertEqual(list(archive(path, item())), [b'trace'])
            with self.assertRaisesRegex(ValueError, 'missing stderr'):
                list(archive(path, item(), trial=TRIALS[0], require_guards=True))
            with ZipFile(path, 'a') as z:
                z.writestr('sequence.stderr', '')
            self.assertEqual(list(archive(path, item(), trial=TRIALS[0], require_guards=True)), [b'trace'])
            with ZipFile(path, 'w') as z:
                z.writestr('sequence.jsonl', 'trace')
                z.writestr('sequence.stderr', 'producer diagnostic')
            path.write_bytes(path.read_bytes().replace(b'producer diagnostic', b'producer Xiagnostic'))
            with self.assertRaises(BadZipFile):
                list(archive(path, item()))

    def test_recovery_exit_counts_keep_producers_and_directions_separate(self):
        statuses = {}
        for n, pair in enumerate([(0, 0), (0, 128), (128, 0), (1, 128), (0, 1)], 1):
            key = ('sha1-files', 'revert', 'GF', 'start', n, 'file', 'kill', 'continue')
            statuses[key] = (-9, *pair)
        statuses[(*key[:2], 'FG', *key[3:])] = (-9, 1, 0)
        statuses[(*key[:-1], 'quit')] = (-9, 0, 0)
        statuses[(*key[:1], 'apply', *key[2:])] = (-9, 0, 0)
        with redirect_stdout(io.StringIO()) as output:
            recovery_statuses(statuses)
        self.assertEqual(output.getvalue().splitlines(), [
            'recovery exits revert continue FG both zero 0 Git only 0 native only 1 both nonzero 0',
            'recovery exits revert continue GF both zero 1 Git only 2 native only 1 both nonzero 1'])

    def test_mac_subset_requires_assigned_runners_and_all_guards(self):
        with TemporaryDirectory() as tmp, redirect_stdout(io.StringIO()):
            root = Path(tmp)/'10'
            root.mkdir()
            sha = 'a'*40
            jobs, items = [], []
            for name in ('plan', 'sequence-tools', *(f'sequence shard {i}' for i in range(4))):
                jobs.append(dict(name=name, id=len(jobs)+1, steps=[], run_attempt=1, status='completed',
                                 conclusion='success', run_id=10, head_sha=sha, runner_id=10+len(jobs),
                                 labels=['ubuntu-24.04-arm' if name == 'plan' else 'macos-26']))
            for job, kind in zip(jobs[2:], ('sha1-reftable', 'sha256-reftable', 'sha256-files', 'sha1-files')):
                job['steps'].append(dict(name=RESTORE, conclusion='success'))
                for case in ('detach', 'rebase', 'cherry-pick', 'revert'):
                    for direction in ('GF', 'FG'):
                        job['steps'].append(dict(name=f'{kind} {case} {direction}', conclusion='success'))
                        name = f'sequence-{kind}-{case}-{direction}'
                        path = root/(name + '.zip')
                        stderr = ''
                        if case == 'detach' and direction == 'FG':
                            stderr = (f'PASS ambiguous replay refusals {kind} cherry-pick revert GF FG\n'
                                      f'PASS replay evidence {kind} reset draft manual modify-delete GF FG\n'
                                      f'PASS native sequence guards {kind} detach FG\n')
                        with ZipFile(path, 'w') as z:
                            z.writestr('sequence.jsonl', '\n'.join(map(json.dumps, rows(case, direction))))
                            z.writestr('sequence.stderr', stderr)
                        items.append(dict(id=len(items)+1, name=name, workflow_run=dict(id=10, head_sha=sha),
                                          digest='sha256:' + hashlib.sha256(path.read_bytes()).hexdigest()))

            def run(mac=True):
                (root/'jobs.json').write_text(json.dumps(dict(jobs=jobs, total_count=len(jobs))))
                (root/'artifacts.json').write_text(json.dumps(dict(artifacts=items, total_count=len(items))))
                return review(root, mac_replay=mac)[1]

            self.assertTrue(run())
            with self.assertRaises(ValueError):
                run(False)
            first, second = jobs[2]['steps'], jobs[3]['steps']
            first[1:3], second[1:3] = second[1:3], first[1:3]
            with self.assertRaisesRegex(ValueError, 'wrong Mac replay assignment'):
                run()
            first[1:3], second[1:3] = second[1:3], first[1:3]
            for job in jobs[1:]:
                with patch.dict(job, labels=['ubuntu-24.04-arm']), self.assertRaisesRegex(ValueError, 'macos-26'):
                    run()
            with patch.dict(jobs[2]['steps'][2], conclusion='skipped'), self.assertRaises(ValueError):
                run()
            for i in (1, 9, 17, 25):
                path = root/(items[i]['name'] + '.zip')
                saved = path.read_bytes()
                with ZipFile(path) as z:
                    data = z.read('sequence.jsonl')
                with ZipFile(path, 'w') as z:
                    z.writestr('sequence.jsonl', data)
                    z.writestr('sequence.stderr', '')
                with patch.dict(items[i], digest='sha256:' + hashlib.sha256(path.read_bytes()).hexdigest()):
                    self.assertFalse(run())
                path.write_bytes(saved)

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
                items.append(dict(id=len(items)+1, name=name, workflow_run=dict(id=10, head_sha=sha),
                                  digest='sha256:' + hashlib.sha256(path.read_bytes()).hexdigest()))
            jobs = [dict(name=name, id=i+1, steps=[], run_attempt=1, status='completed', conclusion='success',
                         run_id=10, head_sha=sha) for i, name in enumerate(
                             [*(f'sequence shard {j}' for j in range(6)), 'plan', 'sequence-tools'])]
            for i, job in enumerate(jobs[:6]):
                job['steps'] = [dict(name=RESTORE, conclusion='success'), *steps[i*8:i*8+8]]

            def run(**options):
                (root/'jobs.json').write_text(json.dumps(dict(jobs=jobs, total_count=len(jobs))))
                (root/'artifacts.json').write_text(json.dumps(dict(artifacts=items, total_count=len(items))))
                return review(root, **options)

            original, full = run()
            self.assertTrue(full)
            self.assertEqual(len(original), 8 * (10 + 30 + 4*24))
            strict, complete = run(require_guards=True)
            self.assertFalse(complete)
            self.assertEqual(strict, {k: v for k, v in original.items() if k[2] == 'FG' and k[1] != 'detach'})
            for obj, change in [(jobs[-1], dict(conclusion='failure')),
                                (jobs[-2], dict(steps=[dict(conclusion='failure')])),
                                (jobs[0], dict(name='sequence shard 6')),
                                (jobs[1], dict(name=jobs[0]['name'])),
                                (jobs[0], dict(status='in_progress')),
                                (jobs[0], dict(conclusion='failure')),
                                (jobs[0]['steps'][0], dict(conclusion='failure')),
                                (jobs[0]['steps'][0], dict(name='missing restore')),
                                (jobs[0], dict(steps=jobs[0]['steps'] + [dict(name='cleanup', conclusion='failure')])),
                                (items[-1], dict(id=items[0]['id']))]:
                with self.subTest(change=change), patch.dict(obj, change), self.assertRaises(ValueError):
                    run()
            for a, b in [(1, 2), (2, 4), (2, 9)]:
                first, second = steps[a]['name'], steps[b]['name']
                with patch.dict(steps[a], name=second), patch.dict(steps[b], name=first), self.assertRaises(ValueError):
                    run()
            steps[0]['conclusion'] = jobs[0]['conclusion'] = 'failure'
            items[1]['digest'] = 'bad'
            path.unlink()
            statuses = {}
            partial, full = run(statuses=statuses)
            self.assertEqual(statuses.keys(), partial.keys())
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
