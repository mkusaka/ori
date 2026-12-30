"""Offline controls for sequence step attribution and scheduling estimates."""
from contextlib import redirect_stdout
from datetime import datetime, timedelta
import hashlib
from io import StringIO
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch
from zipfile import ZipFile

from mixed_jobs import KINDS, SEQUENCE_COST, sequence_jobs
from replay_sequence_jobs import CASES, milestones, replay
from sequence_results import RESTORE, TRIALS
from test_sequence_results import rows


HEAD = 'a' * 40


def stamp(second):
    return (datetime(2026, 1, 1) + timedelta(seconds=second)).strftime('%Y-%m-%dT%H:%M:%SZ')


def step(name, start, duration):
    return dict(name=name, started_at=stamp(start), completed_at=stamp(start + duration), conclusion='success')


class Placement(unittest.TestCase):
    def test_balance_with_and_without_missing_continue_work(self):
        # ARM step seconds in mixed-sequence-4. Five pairs estimated from adjacent uploads.
        arm = {
            'sha1-reftable': dict(zip(CASES, (71, 52, 112, 137, 195, 80))),
            'sha256-reftable': dict(zip(CASES, (79, 53, 112, 135, 186, 80))),
            'sha256-files': dict(zip(CASES, (51, 43, 38, 75, 111, 38))),
            'sha1-files': dict(zip(CASES, (54, 44, 64, 79, 113, 62))),
        }
        self.assertEqual(CASES, ('detach', 'cherry-pick', 'revert', 'rebase', 'apply', 'am'))
        stopped = {'am', 'cherry-pick', 'rebase'}
        partial, restored = [], []
        for row in sequence_jobs(KINDS):
            pairs = [(p['kind'], p['case']) for p in row['pairs']]
            self.assertEqual(sum(case in stopped for _, case in pairs), 2)
            partial.append(sum(arm[k][c] for k, c in pairs))
            # Scale the full x64 pairs by the observed ARM/x64 ratio on the other cases.
            restored.append(sum(round(1.42 * SEQUENCE_COST[k][c]) if c in stopped else arm[k][c]
                                for k, c in pairs))
        for loads in (partial, restored):
            self.assertLessEqual(max(loads), min(loads) * 1.2)
            self.assertLess(max(loads), 600)

    def test_detach_first_and_repeated_failures_in_first_two_slots(self):
        rows = sequence_jobs(KINDS)
        first = [row['pairs'][0] for row in rows]
        self.assertCountEqual([p['kind'] for p in first if p['case'] == 'detach'], KINDS)
        for row in rows:
            for i, pair in enumerate(row['pairs']):
                self.assertEqual(pair['case'] in ('apply', 'rebase', 'detach'), i < 2)

    def test_complete_arm_samples_balance_without_dropping_late_trials(self):
        # GF + FG composite seconds, including uploads. The fast runner in the
        # first sample is a sensitivity case, not a permanent discount.
        samples = [
            {'sha1-reftable': (81, 131, 111, 232, 123, 117),
             'sha256-reftable': (85, 135, 109, 229, 200, 124),
             'sha256-files': (63, 41, 37, 69, 117, 96),
             'sha1-files': (60, 75, 66, 120, 112, 99)},
            {'sha1-reftable': (76, 119, 107, 238, 193, 112),
             'sha256-reftable': (84, 125, 109, 235, 184, 113),
             'sha256-files': (60, 74, 67, 121, 115, 92),
             'sha1-files': (59, 69, 65, 120, 108, 100)},
        ]
        for sample, previous_max in zip(samples, (491, 482)):
            loads = []
            for row in sequence_jobs(KINDS):
                costs = [sample[p['kind']][CASES.index(p['case'])] for p in row['pairs']]
                self.assertLessEqual(sum(costs[:2]), 320)
                loads.append(sum(costs))
            self.assertEqual(sum(loads), sum(map(sum, sample.values())))
            self.assertLessEqual(max(loads), previous_max)
            self.assertLessEqual(max(loads), 1.2 * min(loads))

    def test_new_cases_bypass_the_recorded_groups_without_losing_trials(self):
        with patch('sequence_interrupt.CASES', (*CASES, 'new')):
            rows = sequence_jobs(KINDS)
        self.assertEqual(len(rows), 7)
        self.assertCountEqual([(p['kind'], p['case']) for row in rows for p in row['pairs']],
                              [(k, c) for k in KINDS for c in (*CASES, 'new')])


class SequenceJobs(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name) / '42'
        self.root.mkdir()
        self.jobs = []
        # Deliberately different from the planner: old snapshots must still replay.
        for i, name in enumerate(['plan', 'sequence-tools'] + [f'sequence shard {i}' for i in range(6)]):
            start = i * 10
            steps = []
            if i >= 2:
                steps.append(step(RESTORE, start, 1))
                for kind in KINDS:
                    for producer in ('GF', 'FG'):
                        steps.append(step(f'{kind} {CASES[i-2]} {producer}', start + len(steps), 1))
            self.jobs.append(dict(step(name, start, 10), id=100+i, run_id=42, run_attempt=1, head_sha=HEAD,
                                  runner_id=10+i, status='completed', labels=['linux'], steps=steps,
                                  created_at=stamp(min(20, start))))

    def run_snapshot(self, *, workload=False, guards=False, evidence=False):
        (self.root / 'jobs.json').write_text(json.dumps(dict(total_count=len(self.jobs), jobs=self.jobs[::-1])))
        with redirect_stdout(StringIO()) as output:
            result = replay(self.root, HEAD, with_workload=workload, require_guards=guards, require_replay=evidence)
        return result, output.getvalue()

    def archives(self, change=None, *, guards=(), evidence=()):
        items = []
        for trial in TRIALS:
            name = 'sequence-' + '-'.join(trial)
            path = self.root / (name + '.zip')
            data = rows(*trial[1:])
            if change and trial == ('sha1-files', 'detach', 'GF'):
                change(data)
            with ZipFile(path, 'w') as archive:
                archive.writestr('sequence.jsonl', '\n'.join(map(json.dumps, data)))
                marker = f'PASS native sequence guards {trial[0]} detach FG\n'
                if trial[0] in evidence:
                    marker = f'PASS replay evidence {trial[0]} reset draft manual modify-delete GF FG\n' + marker
                archive.writestr('sequence.stderr', marker if trial[0] in guards and trial[1:] == ('detach', 'FG') else '')
            items.append(dict(id=len(items)+1, name=name, workflow_run=dict(id=42, head_sha=HEAD),
                              digest='sha256:' + hashlib.sha256(path.read_bytes()).hexdigest()))
        self.manifest(items)
        return items

    def manifest(self, items):
        (self.root / 'artifacts.json').write_text(json.dumps(dict(total_count=len(items), artifacts=items[::-1])))

    def test_workload_counts_injections_not_actions_and_uses_observed_owners(self):
        def extra_write(data):
            data[0]['writes'].append([2, 'extra'])
            data.extend([dict(row, site=[2, 'extra', row['site'][-1]]) for row in data[1:]])
        self.archives(extra_write)
        status, text = self.run_snapshot(workload=True)
        self.assertEqual(status, 0)
        self.assertEqual(text.count('relative-ms/site='), 24)
        self.assertIn('pair job=102 sha1-files detach seconds=2 sites=6 ms/site=333.3 '
                      'peer-job=102 peer-sites=4 site-key-delta=2 relative-ms/site=0.667', text)
        self.assertIn('pair job=105 sha256-reftable rebase seconds=2 sites=12', text)
        self.assertNotIn('ms/site', self.run_snapshot()[1])

    def test_rates_need_all_four_guards_when_requested(self):
        with self.assertRaisesRegex(ValueError, 'needs --workload'):
            self.run_snapshot(guards=True)
        for kinds in ((), KINDS[:-1]):
            self.archives(guards=kinds)
            with self.assertRaisesRegex(ValueError, '48 verified'):
                self.run_snapshot(workload=True, guards=True)
        self.archives(guards=KINDS)
        status, text = self.run_snapshot(workload=True, guards=True)
        self.assertEqual(status, 0)
        self.assertEqual(text.count('relative-ms/site='), 24)

    def test_replay_evidence_is_required_in_all_four_formats(self):
        with self.assertRaisesRegex(ValueError, 'needs --workload'):
            self.run_snapshot(evidence=True)
        for kinds in ((), KINDS[:-1]):
            self.archives(guards=KINDS, evidence=kinds)
            with self.assertRaisesRegex(ValueError, '48 verified'):
                self.run_snapshot(workload=True, evidence=True)
        self.archives(guards=KINDS, evidence=KINDS)
        self.assertEqual(self.run_snapshot(workload=True, evidence=True)[0], 0)

    def test_equal_counts_do_not_hide_different_targets(self):
        def moved(data):
            data[0]['writes'][0][1] = 'different'
            for row in data[1:]:
                row['site'][1] = 'different'
        self.archives(moved)
        _, text = self.run_snapshot(workload=True)
        self.assertIn('peer-sites=4 site-key-delta=4 relative-ms/site=1.000', text)

    def test_incomplete_or_ambiguous_workload_is_not_a_cost(self):
        items = self.archives()
        for invalid in (items[:-1], [dict(items[0], digest='bad'), *items[1:]],
                        [dict(items[0], id=2), *items[1:]]):
            self.manifest(invalid)
            with self.assertRaises(ValueError):
                self.run_snapshot(workload=True)
        self.archives(lambda data: data.pop())
        with self.assertRaisesRegex(ValueError, '48 verified'):
            self.run_snapshot(workload=True)

    def test_ordinary_difference_remains_red_but_exception_blocks_rates(self):
        self.jobs[2]['conclusion'] = 'failure'
        trial = next(s for s in self.jobs[2]['steps'] if s['name'] == 'sha1-files detach GF')
        trial['conclusion'] = 'failure'
        self.archives(lambda data: data[1]['controls'].update(abort=[0, 1, 'delta', '', '']))
        status, text = self.run_snapshot(workload=True)
        self.assertEqual(status, 1)
        self.assertIn('failed-steps=1/48', text)
        self.assertIn('relative-ms/site=', text)
        def exception(data):
            data[1] = dict(case=data[1]['case'], site=data[1]['site'], error='trial interrupted')
        self.archives(exception)
        with self.assertRaisesRegex(ValueError, 'site exceptions'):
            self.run_snapshot(workload=True)

    def test_order_independent_old_plan_and_wait_preserved(self):
        status, text = self.run_snapshot()
        self.assertEqual(status, 0)
        self.assertIn('sequence shard 5 job=107 wait=50s run=10s trials=8s', text)
        self.assertIn('starts=8 minutes=1.33 failed-steps=0/48', text)
        self.assertEqual(text.count('max/min=1.00 span=80s'), 2)

    def test_modeled_span_retains_assignment_delays_and_non_trial_time(self):
        # Double the last shard's trials. All four am pairs move with their costs.
        job = self.jobs[-1]
        for i, trial in enumerate(job['steps'][1:]):
            trial.update(step(trial['name'], 71 + 2 * i, 2))
        job['completed_at'] = stamp(88)
        status, text = self.run_snapshot()
        self.assertEqual(status, 0)
        self.assertIn('observed trial-seconds=[8, 8, 8, 8, 8, 16] max/min=2.00 span=88s', text)
        proposed = sequence_jobs(KINDS)
        extra = sum(p['case'] == 'am' for p in proposed[-1]['pairs'])
        self.assertIn(f'span={80 + 2 * extra}s', text.split('model')[1])

    def test_milestones_move_verdicts_and_direction_costs_not_slot_delays(self):
        a, b = ('sha1-files', 'detach'), ('sha256-files', 'rebase')
        durations = {(*a, 'GF'): 3, (*a, 'FG'): 7, (*b, 'GF'): 11, (*b, 'FG'): 2}
        failures = {(*a, 'FG'), (*b, 'GF')}
        # Runner starts 30 seconds after the plan. Two seconds before the
        # second direction, then three more before the second pair.
        slots = [[30, 32, 35, 35]]
        before = milestones([[a, b]], slots, durations, failures)
        after = milestones([[b, a]], slots, durations, failures)
        self.assertEqual(before['detach'], [33, 42])
        self.assertEqual(before['rebase'], [56, 58])
        self.assertEqual(before['failed'], [42, 56])
        self.assertEqual(after['detach'], [51, 58])
        self.assertEqual(after['rebase'], [41, 45])
        self.assertEqual(after['failed'], [41, 58])
        with self.assertRaises(ValueError):
            milestones([[a, a]], slots, durations, failures)
        with self.assertRaises(ValueError):
            milestones([[a, b]], [[30, 32]], durations, failures)

    def test_measured_feedback_matches_step_ends_not_job_cleanup(self):
        job = self.jobs[2]
        job['conclusion'] = 'failure'
        for i, trial in enumerate(job['steps'][1:]):
            trial.update(step(trial['name'], 22 + i * 3, 2))
            if i in (1, 2, 7):
                trial['conclusion'] = 'failure'
        job['completed_at'] = stamp(49)
        status, text = self.run_snapshot()
        self.assertEqual(status, 1)
        self.assertIn('observed failed steps=3 first=27s half=30s last=45s', text)
        self.assertIn('observed detach steps=8 first=24s half=33s last=45s', text)
        self.assertIn('model failed steps=3 ', text)
        self.assertEqual(text.count(' steps=8 '), 12)

    def test_no_failure_deadline_in_a_green_sample(self):
        status, text = self.run_snapshot()
        self.assertEqual(status, 0)
        self.assertNotIn(' failed steps=', text)
        self.assertIn('observed am steps=8 first=72s half=75s last=79s', text)

    def test_wrong_shard_ids_cannot_reuse_a_short_queue(self):
        proposed = sequence_jobs(KINDS)
        proposed[1]['shard'] = 0
        with patch('replay_sequence_jobs.sequence_jobs', return_value=proposed):
            with self.assertRaisesRegex(ValueError, 'shard numbers'):
                self.run_snapshot()

    def test_candidate_cannot_gain_time_by_repeating_a_short_pair(self):
        proposed = sequence_jobs(KINDS)
        proposed[0]['pairs'][0] = proposed[1]['pairs'][0]
        with patch('replay_sequence_jobs.sequence_jobs', return_value=proposed):
            with self.assertRaisesRegex(ValueError, 'candidate inventory'):
                self.run_snapshot()

    def test_ordinary_failure_stays_red_but_includes_later_trials(self):
        self.jobs[2]['conclusion'] = self.jobs[2]['steps'][1]['conclusion'] = 'failure'
        status, text = self.run_snapshot()
        self.assertEqual(status, 1)
        self.assertIn('failed-steps=1/48', text)
        self.assertIn("'detach': 2", text)

    def test_wrong_head_attempt_pool_or_interruption_is_not_a_cost(self):
        original = self.jobs[-1]
        for changes in (dict(run_id=43), dict(head_sha='b' * 40), dict(run_attempt=2), dict(runner_id=0),
                        dict(status='in_progress'), dict(labels=['other']), dict(conclusion='failure'),
                        dict(created_at=stamp(19)), dict(name='sequence shard 0'), dict(id=101)):
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                self.jobs[-1] = dict(original, **changes)
                self.run_snapshot()

    def test_invalid_trial_intervals_identity_or_restore(self):
        steps = self.jobs[2]['steps']
        for index, changes in [(0, dict(conclusion='failure')), (1, dict(conclusion='skipped')),
                               (2, dict(name=steps[1]['name'])), (3, dict(started_at=stamp(21))),
                               (4, dict(completed_at=stamp(31))), (5, dict(name='other case GF'))]:
            original = steps[index]
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                steps[index] = dict(original, **changes)
                self.run_snapshot()
            steps[index] = original

    def test_missing_extra_and_duplicate_trials(self):
        steps = self.jobs[2]['steps']
        duplicate = [dict(s, name=t['name']) for s, t in zip(steps, self.jobs[3]['steps'])]
        for bad in (steps[:-1], steps + steps[-1:], duplicate):
            with self.assertRaises(ValueError):
                self.jobs[2]['steps'] = bad
                self.run_snapshot()
