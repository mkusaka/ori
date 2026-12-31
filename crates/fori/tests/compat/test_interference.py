"""Controls for the interference search. No client is started."""
import json
import unittest

from interference import SETUP, STATES, judge, judge_refs, plan, shared, shrink


class Interference(unittest.TestCase):
    def test_plan_depends_only_on_the_seed(self):
        self.assertEqual(json.dumps(plan(7)), json.dumps(plan(7)))
        self.assertNotEqual(plan(7), plan(8))
        marks = [t['mark'] for seed in range(40) for c in plan(seed)['commands'] for t in c['trials']]
        self.assertEqual(len(marks), len(set(marks)))
        self.assertLessEqual({s for seed in range(40) for s in plan(seed)['steps']}, {*SETUP, *STATES.values()})

    def test_only_discarded_content_may_disappear(self):
        before = {b'old': 'worktree', b'kept': 'object'}
        self.assertEqual(judge(before, {b'old'}, (), [b'peer'], {b'kept': 'object', b'peer': 'state'}, b'', False), [])
        self.assertEqual(judge(before, {b'old'}, (), [b'peer'], {b'kept': 'object'}, b'', False), ['lost peer'])
        self.assertEqual(judge(before, (), (), (), {b'kept': 'object'}, b'', False), ['lost old'])
        self.assertEqual(judge(before, (), {b'old'}, (), {b'kept': 'object'}, b'', False), [])
        # Asking to discard the old content never covers what the peer wrote.
        self.assertEqual(judge(before, set(before) | {b'peer'}, (), [b'peer'], {}, b'', False), ['lost peer'])

    def test_private_copy_must_be_named(self):
        where = {b'a': 'repo/.git/.fori-stage-1-0/0'}
        self.assertEqual(judge({b'a': 'worktree'}, (), (), (), where, b'exit', False),
                         ['unnamed a in repo/.git/.fori-stage-1-0/0'])
        self.assertEqual(judge({b'a': 'worktree'}, (), (), (), where, b'see .git/.fori-stage-1-0', False), [])
        self.assertEqual(judge({b'a': 'worktree'}, (), (), (), where, b'', True), [])
        self.assertEqual(judge(where, (), (), (), where, b'', False), [])

    def test_references(self):
        old = {'refs/heads/a': '1', 'refs/heads/b': '1'}
        moved = {'refs/heads/a': '2'}
        def result(after, moved, success=True, built_on=False):
            return judge_refs(old, old, after, moved, lambda a, b: built_on, success)
        self.assertEqual(result({**old, 'refs/heads/a': '2'}, moved), [])
        self.assertEqual(result({**old, 'refs/heads/a': '3'}, moved, built_on=True), [])
        self.assertEqual(result({**old, 'refs/heads/a': '3'}, moved), ["peer's refs/heads/a replaced"])
        self.assertEqual(result(old, moved, success=False), [])
        self.assertEqual(result(old, {'refs/heads/a': None}), ["peer's refs/heads/a replaced"])
        self.assertEqual(result({'refs/heads/a': '1'}, {}), ['reference refs/heads/b changed'])

    def test_only_findings_which_git_shows_in_full_are_shared(self):
        self.assertTrue(shared(['lost a'], ['lost a', 'lost b']))
        self.assertTrue(shared(['fsck missing blob 0123456789'], ['fsck missing blob abcdef0123']))
        self.assertFalse(shared(['lost a', 'lost b'], ['lost a']))
        self.assertFalse(shared(['lost a'], None))

    def test_shrinking_keeps_only_what_the_finding_needs(self):
        spec = dict(steps=['side', 'tag', 'stash'], commands=[1, 2, 3])
        small = shrink(spec, lambda s: 2 in s['commands'] and 'stash' in s['steps'])
        self.assertEqual(small, dict(steps=['stash'], commands=[2]))


if __name__ == '__main__':
    unittest.main()
