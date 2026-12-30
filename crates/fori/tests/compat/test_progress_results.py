"""Only a proved, unchanged replay refusal is distinct from a comparison failure."""
from contextlib import redirect_stdout
from io import StringIO
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock, patch

import results
import run
from scenarios import sequence


class Progress(unittest.TestCase):
    def trial(self, name='sequence.range-nil-reset', *, args=('cherry-pick', '--continue'),
              git=(0, b'second', b''), native=(128, b'', run.PROGRESS_ERROR + b'abc\n'),
              changed=False, verified=True, candidate='fori'):
        repos = [Mock(git='git'), Mock(git='git')]
        for repo, output in zip(repos, (git, native)):
            repo.call.return_value = output
            repo.normalize.side_effect = lambda value: value
            repo.state.return_value = {'index': b'original'}
        if changed:
            repos[1].state.side_effect = [{'index': b'original'}, {'index': b'changed'}]
        row = dict(scenario=name, kind='sha1-files')
        with TemporaryDirectory() as tmp, patch.object(run, 'paired_states', return_value=({}, {})), \
                patch.object(sequence, 'unverified_progress', create=True, return_value=verified) as verify:
            result, detail = run.run_steps(Path(tmp), repos, candidate, lambda r: [(args, b'')], row)
        row.update(result=result, detail=detail, fsck={s: dict(exit=0, stdout='', stderr='')
                                                       for s in ('upstream', 'candidate')})
        return row, verify

    def test_only_the_expected_command_may_reach_the_validator(self):
        for options in [dict(name='sequence.todo-lock'), dict(name='other'), dict(candidate='git'),
                        dict(args=('cherry-pick', '--skip')), dict(git=(1, b'', b'')),
                        dict(native=(128, b'', b'other')), dict(native=(128, b'output', run.PROGRESS_ERROR))]:
            with self.subTest(options=options):
                row, verify = self.trial(**options)
                verify.assert_not_called()
                self.assertEqual(row['result'], 'different')
        for options in [dict(changed=True), dict(verified=False), dict(verified=None)]:
            row, verify = self.trial(**options)
            verify.assert_called_once()
            self.assertEqual(row['result'], 'different')

    def test_verified_refusal_is_not_equality_or_a_git_self_result(self):
        row, verify = self.trial()
        self.assertEqual(verify.call_args.args[-2:], ({'index': b'original'}, 'fori'))
        self.assertEqual(row['result'], 'unverified-progress')
        with redirect_stdout(StringIO()) as out:
            self.assertEqual(results.review([row], row['kind'], row['scenario']), 0)
        self.assertIn("{'unverified-progress': 1}", out.getvalue())
        with self.assertRaises(ValueError):
            results.review([row], row['kind'], row['scenario'], self_test=True)
        for change in [dict(steps=2), dict(progress={}), dict(scenario='sequence.todo-lock'),
                       dict(result='equal'), dict(result='equal, other wording'),
                       dict(progress=row['progress'] | dict(candidate=0)),
                       dict(progress=row['progress'] | dict(error='generic refusal'))]:
            bad = row | change
            with self.assertRaises(ValueError):
                results.review([bad], row['kind'], bad['scenario'])

    def test_hg_date_lines_do_not_define_the_verdict(self):
        options = dict(args=('am', 'one', 'two'), git=(1, b'', b'first\nmore'), native=(1, b'', b'x'*300))
        row, _ = self.trial('patches.am-hg-dates', **options)
        self.assertEqual(row['hg_date_errors'], [dict(step=1, upstream='first', candidate='x'*256,
                                                      exits=[1, 1], candidate_unchanged=True)])
        changed, _ = self.trial('patches.am-hg-dates', changed=True, **options)
        self.assertIs(changed['hg_date_errors'][0]['candidate_unchanged'], False)
        other, _ = self.trial('other', **options)
        self.assertNotIn('hg_date_errors', other)
        self.assertEqual(row['result'], other['result'])
