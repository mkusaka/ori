"""Offline checks for runner interruption triage."""
from contextlib import redirect_stdout
from io import StringIO
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from runner_status import classify, delay_for, inspect, job_times, native_times, peak, queue_report, stage, timing_report


START = '2026-01-01T01:00:00Z'
END = '2026-01-01T01:03:00Z'
OPEN = dict(started_at=START, completed_at=None, conclusion=None)
JOB = dict(id=1, run_id=2, run_attempt=1, name='trial', labels=['linux'], runner_id=3,
           status='completed', conclusion='failure', created_at=START,
           started_at=START, completed_at=END, steps=[OPEN])


class Transfers(unittest.TestCase):
    def test_pack_and_restore_include_digest_time_but_not_trials(self):
        for clients in ('static clients', 'interposable clients', 'the release client', 'native clients'):
            self.assertEqual(stage(f'Restore {clients} and install runtime dependencies'), 'setup')
        for first in ('compat_clients.sh restore-static', 'transfer.sh restore upstream.tar'):
            self.assertEqual(stage('Run bash crates/fori/ci/' + first), 'setup')
        for name in ('Pack the regular release for timed races and interruptions',
                     'Pack the interposable client and its HTTP sibling',
                     'Preserve the resolved executable path used by work counts',
                     'Run cli=$(realpath "$FORI")'):
            self.assertEqual(stage(name), 'artifacts')
        self.assertEqual(stage('Restore a repository'), 'other')

    def test_compat_transfers_do_not_reclassify_benchmarks_or_stopped_probes(self):
        command = 'Run bash crates/fori/ci/compat_clients.sh '
        for suffix in ('', '-dynamic'):
            self.assertEqual(stage(command + 'pack' + suffix), 'artifacts')
            self.assertEqual(stage(command + 'restore' + suffix), 'setup')
        self.assertEqual(stage(command + 'restore-bench'), 'other')
        self.assertEqual(stage('Pack only the interposable executable'), 'artifacts')
        self.assertEqual(stage('Verify stopped stash for seed 2002'), 'checks')

    def test_io_compile_and_volume_checks_are_not_restore_time(self):
        self.assertEqual(stage('Run # Direct Linux syscalls and static binaries bypass LD_PRELOAD.'), 'build')
        self.assertEqual(stage('Check both loaders before publishing the I/O clients'), 'checks')
        self.assertEqual(stage('Recover from kernel ENOSPC on a private filesystem'), 'checks')
        for op in ('add', 'commit', 'stash'):
            self.assertEqual(stage(f'Interrupt {op} blob workers and publication'), 'checks')


class Queue(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.listing = Path(tmp.name) / 'runs.json'
        self.run_info = dict(databaseId=2, workflowName='checks', headBranch='main',
                             headSha='a' * 40, status='queued', conclusion='')
        self.job = dict(JOB, head_sha=self.run_info['headSha'], runner_id=0, status='queued',
                        started_at=END, completed_at=None, conclusion=None, steps=[])
        self.source = self.listing.parent / '2/jobs.json'
        self.source.parent.mkdir()

    def report(self, jobs, *runs, count=None):
        self.listing.write_text(json.dumps(runs or [self.run_info]))
        if jobs is not None:
            self.source.write_text(json.dumps(dict(jobs=jobs, total_count=len(jobs) if count is None else count)))
        with redirect_stdout(StringIO()) as output:
            status = queue_report(self.listing)
        return status, output.getvalue()

    def test_pool_counts_do_not_treat_synthetic_starts_as_pickups(self):
        live = dict(self.job, runner_id=5, status='in_progress')
        jobs = [dict(self.job, id=6, created_at=END), self.job, dict(live, id=3),
                dict(live, id=4, steps=[dict(conclusion='success')]),
                dict(self.job, id=5, labels=['mac'], status='waiting')]
        code, text = self.report(jobs)
        self.assertEqual(code, 1)
        self.assertIn("pool linux {'waiting': 2, 'assigned': 1, 'progress': 1}", text)
        self.assertIn(f'oldest-created={START} run=2 job=1', text)
        self.assertIn("pool mac {'unassigned': 1}", text)

    def test_terminal_runs_do_not_consume_slots_even_if_jobs_look_live(self):
        for verdict in ('cancelled', 'failure', 'success'):
            run = dict(self.run_info, status='completed', conclusion=verdict)
            code, text = self.report([self.job, dict(self.job, id=7, runner_id=4)], run)
            self.assertEqual(code, 1)
            self.assertIn('reconcile open=2', text)
            self.assertNotIn('pool ', text)
            closed = dict(self.job, status='completed', conclusion=verdict)
            self.assertEqual(self.report([closed], run)[0], 0)

    def test_missing_or_empty_job_list_is_not_proof_of_idle_capacity(self):
        self.assertIn('no open jobs observed', self.report(None)[1])
        self.assertEqual(self.report([])[0], 1)
        cancelled = dict(self.run_info, status='completed', conclusion='cancelled')
        self.assertEqual(self.report([], cancelled)[0], 0)
        self.assertEqual(self.report([], dict(cancelled, conclusion='success'))[0], 1)

    def test_artifacts_without_any_assigned_jobs_need_reconciliation(self):
        manifest = self.source.with_name('artifacts.json')
        for number in (2, 3):
            artifact = dict(workflow_run=dict(id=number, head_sha=self.job['head_sha']))
            manifest.write_text(json.dumps(dict(artifacts=[artifact])))
            if number == 2:
                code, text = self.report([self.job])
                self.assertEqual(code, 1)
                self.assertIn('artifacts without assignments', text)
                self.assertNotIn('pool ', text)
            else:
                with self.assertRaisesRegex(ValueError, 'artifact run'):
                    self.report([self.job])

    def writer_manifest(self, *names):
        self.run_info.update(workflowName='fori mixed', headBranch='fori-ci/mixed-io-1', attempt=1)
        artifacts = [dict(name='writer-errors-' + name, id=i, digest='sha256:' + 'c'*64,
                          workflow_run=dict(id=2, head_sha=self.run_info['headSha']))
                     for i, name in enumerate(names, 100)]
        path = self.source.with_name('artifacts.json')
        path.write_text(json.dumps(dict(total_count=len(artifacts), artifacts=artifacts)))
        return path

    def test_writer_publications_do_not_erase_unrelated_waits_or_imply_passes(self):
        self.writer_manifest('ubuntu-24.04-arm-5', 'ubuntu-24.04-arm-1', 'ubuntu-24.04-arm-4')

        def writer(i, **fields):
            return dict(self.job, id=i, name=f'writer errors ubuntu-24.04-arm {i}', **fields)
        running = dict(runner_id=42, status='in_progress', steps=[dict(name='Set up job', conclusion='success')])
        jobs = [writer(5), writer(3, created_at=END), writer(1, **running), writer(4, **running),
                dict(self.job, id=9, name='io-macos-tools', labels=['mac'])]
        code, text = self.report(jobs)
        self.assertEqual(code, 1)
        self.assertIn('job=5 open with 1/1 writer artifacts [100]', text)
        self.assertIn('job=1 open with 1/1 writer artifacts [101]', text)
        self.assertIn('job=4 open with 1/1 writer artifacts [102]', text)
        self.assertIn("pool linux {'waiting': 1, 'published-open': 2}", text)
        self.assertIn(f'oldest-created={END} run=2 job=3', text)
        self.assertIn("pool mac {'waiting': 1}", text)
        self.assertIn("'reconcile': 1, 'excluded-open': 1", text)
        for job in jobs[:4]:
            job.update(status='completed', conclusion='failure', runner_id=3)
        _, refreshed = self.report(jobs)
        self.assertNotIn('pool linux', refreshed)
        self.assertNotIn('reconcile', refreshed)
        self.assertIn("pool mac {'waiting': 1}", refreshed)

    def test_partial_mac_publication_is_not_the_end_of_the_second_trial(self):
        job = dict(self.job, name='writer errors macos-26 12 and 23', labels=['mac'],
                   runner_id=42, status='in_progress', steps=[
                       dict(name='Publish writer-errors-macos-26-12', conclusion='success'),
                       dict(name='Trial writer-errors-macos-26-23', conclusion=None)])
        self.writer_manifest('macos-26-12')
        _, text = self.report([job])
        self.assertIn('open with 1/2 writer artifacts [100]', text)
        self.assertIn("pool mac {'progress': 1}", text)
        self.assertNotIn('published-open', text)
        self.writer_manifest('macos-26-23', 'macos-26-12')
        _, text = self.report([job])
        self.assertIn('open with 2/2 writer artifacts [101, 100]', text)
        self.assertIn("pool mac {'published-open': 1}", text)
        self.assertNotIn('excluded-open', text)

    def test_even_one_paired_upload_contradicts_no_pickup(self):
        self.writer_manifest('macos-26-23')
        job = dict(self.job, name='writer errors macos-26 12 and 23', labels=['mac'])
        plan = dict(self.job, id=2, name='plan', status='completed', conclusion='success', runner_id=4)
        _, text = self.report([plan, job])
        self.assertIn('writer artifacts without pickup 1', text)
        self.assertNotIn('pool mac', text)
        self.assertNotIn('oldest-created', text)

    def test_rerun_unknown_attempt_and_other_workflows_keep_their_queue(self):
        self.writer_manifest('ubuntu-24.04-arm-1')
        job = dict(self.job, name='writer errors ubuntu-24.04-arm 1')
        plan = dict(self.job, id=2, name='plan', status='completed', conclusion='success', runner_id=4)
        for attempt, workflow in ((None, 'fori mixed'), (2, 'fori mixed'), (1, 'other')):
            run = dict(self.run_info, workflowName=workflow)
            if attempt is None:
                del run['attempt']
            else:
                run['attempt'] = attempt
            jobs = [dict(j, run_attempt=attempt or 1) for j in (plan, job)]
            _, text = self.report(jobs, run)
            self.assertIn("pool linux {'waiting': 1}", text)
            self.assertNotIn('writer artifacts', text)
        with self.assertRaisesRegex(ValueError, 'attempt mismatch'):
            self.report([plan, job], dict(self.run_info, attempt=True))
        with self.assertRaisesRegex(ValueError, 'attempt mismatch'):
            self.report([plan, dict(job, run_attempt=True)])

    def test_writer_reconciliation_requires_unambiguous_names_and_owners(self):
        job = dict(self.job, name='writer errors ubuntu-24.04-arm 1')
        plan = dict(self.job, id=2, name='plan', status='completed', conclusion='success', runner_id=4)
        self.writer_manifest('ubuntu-24.04-arm-10')
        self.assertIn("pool linux {'waiting': 1}", self.report([plan, job])[1])
        with self.assertRaisesRegex(ValueError, 'duplicate owner'):
            self.report([plan, job, dict(job, id=3)])
        self.writer_manifest('ubuntu-24.04-arm-1', 'ubuntu-24.04-arm-1')
        with self.assertRaisesRegex(ValueError, 'ambiguous artifact'):
            self.report([plan, job])
        path = self.writer_manifest('ubuntu-24.04-arm-1')
        for field, value in [('workflow_run', dict(id=3, head_sha=job['head_sha'])),
                             ('workflow_run', dict(id=2, head_sha='b'*40)), ('digest', 'bad')]:
            data = json.loads(self.writer_manifest('ubuntu-24.04-arm-1').read_text())
            data['artifacts'][0][field] = value
            path.write_text(json.dumps(data))
            with self.assertRaises(ValueError):
                self.report([plan, job])
        path.write_text(json.dumps(dict(total_count=1, artifacts=[])))
        with self.assertRaisesRegex(ValueError, 'incomplete artifact'):
            self.report([plan, job])

    def test_refuse_wrong_snapshot_or_ambiguous_identity(self):
        with self.assertRaisesRegex(ValueError, 'duplicate run'):
            self.report([self.job], self.run_info, self.run_info)
        with self.assertRaisesRegex(ValueError, 'duplicate job'):
            self.report([self.job, self.job])
        with self.assertRaisesRegex(ValueError, 'incomplete jobs'):
            self.report([self.job], count=2)
        with self.assertRaisesRegex(ValueError, 'attempt mismatch'):
            self.report([self.job], dict(self.run_info, attempt=2))
        for bad in (dict(head_sha='b' * 40), dict(run_id=9), dict(run_attempt=2), dict(created_at='bad')):
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                self.report([self.job, dict(self.job, id=3, **bad)])


class Timings(unittest.TestCase):
    def test_step_times_clip_overlaps_and_never_charge_an_open_trial(self):
        def step(name, start, end):
            return dict(name=name, started_at=f'2026-01-01T01:{start}:00Z',
                        completed_at=f'2026-01-01T01:{end}:00Z', conclusion='success')

        steps = [step('Set up job', '00', '01'), step('Run ./crates/fori/ci', '00', '02'), OPEN]
        totals, longest = job_times(dict(JOB, steps=steps))
        self.assertEqual(totals, {'setup': 60, 'native': 60, 'gap': 60})
        self.assertEqual(longest[0], 60)
        steps[-1] = step('Run actions/upload-artifact@pin', '02', '04')
        totals, _ = job_times(dict(JOB, steps=steps))
        self.assertEqual(totals['artifacts'], 60)
        self.assertEqual(sum(totals.values()), 180)

    def test_compatibility_probe_failure_and_later_comparison_both_cost_time(self):
        def step(name, start, end, result):
            return dict(name=name, started_at=f'2026-01-01T01:0{start}:00Z',
                        completed_at=f'2026-01-01T01:0{end}:00Z', conclusion=result)

        steps = [step('Refuse compatibility-format writers before touching state or stdin', 0, 1, 'success'),
                 step('Test HTTPS with disposable certificates and Git http-backend', 1, 2, 'failure'),
                 step('Verify the public repository with the system trust store', 2, 2, 'skipped'),
                 step("Run bash crates/fori/ci/compare.sh run 'sha1-files'", 2, 3, 'success')]
        times, _ = job_times(dict(JOB, steps=steps))
        self.assertEqual(times['checks'], 180)
        self.assertEqual(times['other'], 0)
        self.assertEqual(stage(steps[2]['name']), 'checks')
        self.assertEqual(classify(dict(JOB, steps=steps)), 'failed-step')

    def test_named_writer_uploads_still_count_as_artifacts(self):
        self.assertEqual(stage('Trial writer-errors-macos-26-7'), 'checks')
        self.assertEqual(stage('Publish writer-errors-macos-26-7'), 'artifacts')

    def test_work_count_stages_before_and_after_batching(self):
        self.assertEqual(stage('Compare with the first parent when available'), 'checks')
        self.assertEqual(stage('Compare work counts original-both'), 'checks')
        self.assertEqual(stage('Publish work counts original-both'), 'artifacts')

    def test_mixed_archive_times_before_and_after_named_steps(self):
        for name in ('interrupted-macos-26-sha1-files-seed-3001', 'writer-sites-1',
                     'series-ubuntu-24.04-arm-sha256-reftable-seed-60'):
            self.assertEqual(stage('Trial ' + name), 'checks')
            self.assertEqual(stage('Publish ' + name), 'artifacts')
        for end in (')', ' --seed 3001)'):
            self.assertEqual(stage('Run args=(--upstream "$FORI_GIT" --fori "$FORI" --kind '
                                   "'sha1-files'" + end), 'checks')
        self.assertEqual(stage('Run read -ra names <<< "$WRITERS"'), 'checks')
        self.assertEqual(stage('Run read -ra names <<< "$OTHER"'), 'other')

    def test_seed_trials_and_publications_are_timed_separately(self):
        self.assertEqual(stage('Reserve fresh race evidence directories'), 'setup')
        self.assertEqual(stage('Check shared race controls'), 'checks')
        self.assertEqual(stage('Verify stopped stash for seed 2002'), 'checks')
        for seed in ('2002', '2001'):
            self.assertEqual(stage('Trial concurrent seed ' + seed), 'checks')
            self.assertEqual(stage('Publish concurrent seed ' + seed), 'artifacts')

    def test_nested_estimates_stop_at_other_steps_or_a_truncated_log(self):
        with TemporaryDirectory() as tmp:
            path = Path(tmp) / '1.log'
            self.assertFalse(native_times(path))
            commands = ['actions/cache@outside', './crates/fori/ci', 'rustup toolchain install stable',
                        'actions/cache@pin', 'bash crates/fori/ci/upstream.sh', 'actions/cache@pin',
                        'host=$(rustc -vV)', 'host=$(rustc -vV)']
            lines = [f'2026-01-01T01:00:{i:02}.0000000Z ##[group]Run {cmd}\n'
                     for i, cmd in enumerate(commands)]
            path.write_text(''.join(lines))
            self.assertEqual(native_times(path), {'wrapper': 1, 'rustup': 1, 'restore': 2, 'git': 1, 'build': 1})
            path.write_text(''.join(lines) + '2026-01-01T01:00:09.0000000Z ##[group]Run tests\n'
                            '2026-01-01T01:00:15.0000000Z ##[group]Run actions/cache@outside\n')
            self.assertEqual(native_times(path)['build'], 3)

    def test_upkeep_trials_and_publications_across_the_pairing_change(self):
        for trial in ('random', 'storage'):
            self.assertEqual(stage(f'Run python3 "$SUITE/upkeep_{trial}.py" --upstream "$FORI_GIT"'), 'checks')
        for name in ('random-ubuntu-24.04-arm-150', 'storage-sha1-files', 'random-macos-26-0'):
            self.assertEqual(stage('Trial ' + name), 'checks')
            self.assertEqual(stage('Publish ' + name), 'artifacts')

    def test_sequence_composites_include_upload_but_not_build_or_restore(self):
        self.assertEqual(stage('Build interposable clients once for all interruption shards'), 'build')
        self.assertEqual(stage('Run bash crates/fori/ci/transfer.sh restore-sequence clients.tar'), 'setup')
        for kind in ('sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable'):
            for producer in ('GF', 'FG'):
                self.assertEqual(stage(f'{kind} cherry-pick {producer}'), 'checks')
        for name in ('sha1-files detach', 'sha1-files detach FG post', 'sha256-reftable apply FF'):
            self.assertEqual(stage(name), 'other')

    def test_main_lint_and_oracle_setup_exclude_intervening_commands(self):
        messages = ['Run ./crates/fori/ci', 'Run rustup toolchain install stable', 'Run actions/cache@rust',
                    'Run python3 ci/check.py', 'Run actions/cache@unrelated', 'Run cargo clippy',
                    'Run ./crates/fori/ci', 'Run echo "key=prefix"', 'Run actions/cache@git',
                    'key: fori-git-key', 'Cache restored from key: fori-git-key',
                    'Run bash crates/fori/ci/upstream.sh', 'Linux dependencies installed',
                    'Run bash crates/fori/ci/compare.sh controls', 'Run actions/cache@outside']
        with TemporaryDirectory() as tmp:
            path = Path(tmp) / '1.log'
            lines = []
            for i, message in enumerate(messages):
                group = '##[group]' if message.startswith('Run ') else ''
                lines.append(f'2026-01-01T01:00:{i:02}Z {group}{message}\n')
            path.write_text(''.join(lines))
            self.assertEqual(native_times(path), {'wrapper': 1, 'rustup': 1, 'restore': 1})
            self.assertEqual(native_times(path, 2), {'wrapper': 2, 'rustup': 1, 'restore': 1, 'prefix': 1,
                                                     'git-hit': 3, 'packages': 1, 'git': 1})
            steps = [dict(name='Run ./crates/fori/ci', conclusion='success',
                          started_at=f'2026-01-01T01:00:{lo:02}Z', completed_at=f'2026-01-01T01:00:{hi:02}Z')
                     for lo, hi in [(0, 3), (6, 13)]]
            with redirect_stdout(StringIO()) as output:
                self.assertTrue(timing_report(path.parent / 'jobs.json', [dict(JOB, created_at=START, steps=steps)]))
            self.assertIn('git-hit=3.0', output.getvalue())
            self.assertIn('native=10', output.getvalue())
            path.write_text(''.join(lines[:13]))
            self.assertNotIn('git', native_times(path, 2))
            self.assertNotIn('packages', native_times(path, 2))

    def test_adjacent_native_actions_and_long_lines_do_not_inflate_estimates(self):
        with TemporaryDirectory() as tmp:
            path = Path(tmp) / '1.log'
            prefix = '2026-01-01T01:00:'
            first = prefix + '00Z ##[group]Run ./crates/fori/ci\n'
            second = prefix + '01Z ##[group]Run ./crates/fori/ci\n'
            stop = prefix + '03Z ##[group]Run tests\n'
            path.write_text(first + second + stop)
            self.assertEqual(native_times(path, 2), {'wrapper': 3})
            path.write_text(first + 'x' * (1 << 20) + '\n' + stop)
            self.assertFalse(native_times(path, 2))

    def test_cache_decisions_and_packages_partition_closed_groups(self):
        with TemporaryDirectory() as tmp:
            path = Path(tmp) / '1.log'
            messages = ['##[group]Run ./crates/fori/ci', '##[group]Run actions/cache@pin',
                        '  key: fori-git-a', 'Cache restored from key: fori-git-a',
                        '##[group]Run bash crates/fori/ci/upstream.sh', 'Linux dependencies installed',
                        '##[group]Run actions/cache@pin', '  key: fori-rust-b',
                        'Cache not found for input keys: fori-rust-b', '##[group]Run tests']

            def replay(lines):
                path.write_text(''.join(f'2026-01-01T01:00:{i:02}Z {line}\n' for i, line in enumerate(lines)))
                return native_times(path)

            self.assertEqual(replay(messages), {'wrapper': 1, 'git-hit': 3, 'packages': 1,
                                                'git': 1, 'rust-miss': 3})
            self.assertEqual(replay(messages[:6]), {'wrapper': 1, 'git-hit': 3})
            messages[3] = 'Cache hit for: fori-git-a'
            messages[8] = 'Cache restored from key: fori-rust-other'
            self.assertEqual(replay(messages), {'wrapper': 1, 'restore': 6, 'packages': 1, 'git': 1})

    def test_partial_snapshot_separates_wait_and_overlapping_pool_minutes(self):
        with TemporaryDirectory() as tmp, redirect_stdout(StringIO()) as output:
            path = Path(tmp) / 'jobs.json'
            first = dict(JOB, created_at='2026-01-01T00:59:30Z')
            other = dict(JOB, id=2, runner_id=4, labels=['mac'], completed_at='2026-01-01T01:01:00Z')
            pending = dict(JOB, id=3, runner_id=0, status='queued', conclusion=None, completed_at=None)
            skipped = dict(JOB, id=4, conclusion='skipped')
            path.write_text(json.dumps(dict(total_count=4, jobs=[first, other, pending, skipped])))
            self.assertEqual(inspect([path], timings=True), 1)
            text = output.getvalue()
            self.assertIn('timing partial jobs=2/3 wait=30s minutes=4.00 span=210s last=1', text)
            self.assertIn('combined closed job intervals: peak 2 at ' + START, text)
            self.assertIn('step seconds: gap=240', text)
            self.assertNotIn('job 3 wait=', text)
            self.assertLess(text.index('job 1 wait='), text.index('job 2 wait='))

    def test_success_without_an_assignment_is_not_timing_evidence(self):
        with TemporaryDirectory() as tmp, redirect_stdout(StringIO()) as output:
            path = Path(tmp) / 'jobs.json'
            job = dict(JOB, runner_id=0, conclusion='success')
            path.write_text(json.dumps(dict(total_count=1, jobs=[job])))
            self.assertEqual(inspect([path]), 0)
            self.assertEqual(inspect([path], timings=True), 1)
            self.assertIn('no closed assigned jobs', output.getvalue())

    def test_mixed_attempts_cannot_be_reported_as_one_elapsed_run(self):
        with TemporaryDirectory() as tmp:
            path = Path(tmp) / 'jobs.json'
            path.write_text(json.dumps(dict(total_count=2, jobs=[JOB, dict(JOB, id=2, run_attempt=2)])))
            with self.assertRaisesRegex(ValueError, 'one run attempt'):
                inspect([path], timings=True)


class Stagger(unittest.TestCase):
    def test_adjacent_runs_fit_and_internal_gaps_are_available(self):
        placed = [(0, 5), (7, 10), (11, 12)]
        self.assertEqual(delay_for(placed, [(5, 7)], 1), 0)
        self.assertEqual(delay_for(placed, [(1, 3)], 1), 4)
        # The first wave alone fits at 5; the second would hit the last run.
        self.assertEqual(delay_for(placed, [(1, 3), (7, 9)], 1), 11)
        self.assertEqual(delay_for(placed, [(1, 3), (7, 9)], 2), 0)

    def test_first_safe_peak_window_matches_small_exhaustive_timeline(self):
        from itertools import combinations_with_replacement, product
        intervals = [(0, 1), (0, 3), (2, 4), (3, 4), (5, 7)]
        pairs = list(combinations_with_replacement(intervals, 2))
        for placed, incoming, limit in product(pairs, pairs, (2, 3, 4)):
            used = [sum(a <= t < b for a, b in placed) for t in range(14)]
            demand = [sum(a <= t < b for a, b in incoming) for t in range(7)]
            expected = 0
            if any(a + b > limit for a, b in zip(used, demand)):
                start = min(a for a, _ in incoming)
                end = max(b for _, b in incoming)
                expected = next(d for d in range(8) if max(used[start+d:end+d]) + max(demand) <= limit)
            self.assertEqual(delay_for(placed, incoming, limit), expected, (placed, incoming, limit))

    def test_fragmented_history_needs_only_one_sweep_after_a_collision(self):
        # A pairwise conflict list here would have over ten million entries.
        jobs = [(i, i + 1) for i in range(0, 10000, 2)]
        self.assertEqual(delay_for(jobs, jobs, 1), 9999)
        self.assertEqual(delay_for(jobs, [(a + 1, b + 1) for a, b in jobs], 1), 0)

    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.job = dict(JOB, head_sha='a' * 40, conclusion='success', steps=[])

    def snapshot(self, *jobs):
        path = self.root / f"{jobs[0]['id']}.json"
        path.write_text(json.dumps(dict(total_count=len(jobs), jobs=jobs)))
        return path

    def test_delay_preserves_jobs_failed_verdict_and_total_minutes(self):
        first = self.snapshot(self.job, dict(self.job, id=3, conclusion='skipped'))
        failed = dict(self.job, id=2, run_id=4, labels=['mac'], conclusion='failure',
                      steps=[dict(OPEN, completed_at=END, conclusion='failure')])
        second = self.snapshot(failed)
        for order, delayed in [([first, second], 4), ([second, first], 2)]:
            with redirect_stdout(StringIO()) as output:
                self.assertEqual(inspect(order, stagger=1), 1)
            text = output.getvalue()
            self.assertIn(f"run {delayed} head={'a' * 40} starts=1 delay=180s finish=180s->360s", text)
            self.assertIn('observed above limit=180s excess machine-minutes=3.00', text)
            self.assertIn('starts=2 minutes=6.00 peak=2->1 span=180s->360s', text)
            self.assertIn('failed-step', text)

    def test_reject_ambiguous_incomplete_and_interrupted_inputs(self):
        for changes in [dict(runner_id=0), dict(status='queued'), dict(completed_at=None),
                        dict(conclusion='cancelled'), dict(conclusion='failure', steps=[OPEN]),
                        dict(started_at=END), dict(created_at=END), dict(conclusion='skipped'),
                        dict(head_sha=None), dict(started_at='2026-01-01T01:00:00+00:00'),
                        dict(created_at='2025-12-45T01:00:00Z'),
                        dict(conclusion='failure', steps=[dict(OPEN, completed_at=END, conclusion='failure'), OPEN])]:
            with self.subTest(changes=changes), redirect_stdout(StringIO()), self.assertRaises(ValueError):
                inspect([self.snapshot(dict(self.job, **changes))], stagger=1)
        with redirect_stdout(StringIO()):
            with self.assertRaisesRegex(ValueError, 'one head SHA'):
                inspect([self.snapshot(self.job, dict(self.job, id=3, head_sha='b' * 40))], stagger=2)
            with self.assertRaisesRegex(ValueError, 'one snapshot'):
                inspect([self.snapshot(self.job), self.snapshot(dict(self.job, id=3))], stagger=2)
            with self.assertRaisesRegex(ValueError, 'one run attempt'):
                inspect([self.snapshot(self.job, dict(self.job, id=3, run_attempt=2))], stagger=2)
            with self.assertRaisesRegex(ValueError, 'positive'):
                inspect([self.snapshot(self.job)], stagger=0)
            with self.assertRaisesRegex(ValueError, 'one run alone'):
                inspect([self.snapshot(self.job, dict(self.job, id=2))], stagger=1)


class RunnerStatus(unittest.TestCase):
    def test_only_assigned_unfinished_steps_suggest_an_interruption(self):
        self.assertEqual(classify(JOB), 'interrupted?')
        for override in (dict(runner_id=0), dict(steps=[]), dict(steps=[dict(OPEN, started_at=None)]),
                         dict(steps=[dict(OPEN, conclusion='cancelled')])):
            self.assertEqual(classify(dict(JOB, **override)), 'unexplained')
        self.assertEqual(classify(dict(JOB, conclusion='cancelled')), 'cancelled')
        self.assertEqual(classify(dict(JOB, status='in_progress', conclusion=None)), 'in_progress')

    def test_failure_wins_even_if_cleanup_loses_contact(self):
        failed = dict(OPEN, completed_at=END, conclusion='failure')
        self.assertEqual(classify(dict(JOB, steps=[failed, OPEN])), 'failed-step')
        self.assertEqual(classify(dict(JOB, steps=[dict(failed, conclusion='success'), OPEN])), 'interrupted?')

    def test_pickup_requires_assignment_and_progress_not_a_queued_timestamp(self):
        step = dict(OPEN, completed_at=END, conclusion='success')
        live = dict(JOB, status='in_progress', conclusion=None, completed_at=None, steps=[step, OPEN])
        queued = dict(live, id=5, started_at=END, runner_id=0, status='queued')
        stalled = dict(live, id=6, started_at=END, steps=[OPEN])
        with TemporaryDirectory() as tmp, redirect_stdout(StringIO()) as output:
            path = Path(tmp) / 'jobs.json'
            path.write_text(json.dumps(dict(total_count=3, jobs=[live, queued, stalled])))
            self.assertEqual(inspect([path]), 1)
            self.assertIn('latest start with a successful step: ' + START + ' job 1', output.getvalue())
            self.assertNotIn('closed job intervals', output.getvalue())

    def test_half_open_intervals_do_not_double_count_runner_handoffs(self):
        self.assertEqual(peak([(1, 2), (2, 3), (2, 2), (3, 1)]), (1, 1))
        self.assertEqual(peak([(1, 3), (2, 3), (3, 4)]), (2, 2))

    def test_queued_timestamp_is_not_a_start_and_missing_evidence_is_not_green(self):
        queued = dict(JOB, id=4, status='queued', conclusion=None, runner_id=0, completed_at=None)
        with TemporaryDirectory() as tmp, redirect_stdout(StringIO()) as output:
            path = Path(tmp) / 'jobs.json'
            path.write_text(json.dumps(dict(total_count=2, jobs=[queued, JOB])))
            self.assertEqual(inspect([path]), 1)
            self.assertIn('unassigned', output.getvalue())
            self.assertIn('peak 1 at ' + START + ' minutes 3.0', output.getvalue())
            with self.assertRaisesRegex(ValueError, 'duplicate job'):
                inspect([path, path])
            path.write_text(json.dumps(dict(total_count=2, jobs=[JOB])))
            with self.assertRaisesRegex(ValueError, 'incomplete'):
                inspect([path])
            for conclusion, expected in [('success', 0), ('skipped', 1), ('failure', 1)]:
                path.write_text(json.dumps(dict(total_count=1, jobs=[dict(JOB, conclusion=conclusion)])))
                self.assertEqual(inspect([path]), expected)
