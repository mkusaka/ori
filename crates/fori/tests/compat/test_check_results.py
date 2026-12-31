"""Saved branch checks need an assigned job as well as a readable ZIP."""
from contextlib import redirect_stdout
from copy import deepcopy
from hashlib import sha256
from io import StringIO
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock, patch
from zipfile import ZipFile

import check_results as checks
import run


HEAD = 'a' * 40
KIND = 'sha1-files'
ARM = 'ubuntu-24.04-arm'
HG = 'patches.am-hg-dates'
UPLOAD = 'Run actions/upload-artifact@' + 'b' * 40


class SavedCheck(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.directory = Path(tmp.name) / '76'
        self.directory.mkdir()
        self.job = dict(id=12, run_id=76, run_attempt=1, head_sha=HEAD, runner_id=1,
                        workflow_name='fori branch', head_branch='fori-ci/check-integrated-1',
                        name='ci / compat (ubuntu-24.04-arm, sha1-files, false)',
                        status='completed', conclusion='success')
        self.steps = ['Run bash crates/fori/ci/compat_clients.sh restore',
                      "Run bash crates/fori/ci/compare.sh run 'sha1-files'", UPLOAD]
        self.artifact = dict(id=34, name='compat-ubuntu-24.04-arm-sha1-files',
                             workflow_run=dict(id=76, head_sha=HEAD, head_branch=self.job['head_branch']))
        errors = [dict(step=i, upstream='error: invalid Date line', candidate='error: invalid Date line',
                       candidate_unchanged=True, exits=[128, 128]) for i in range(1, 6)]
        self.row = dict(scenario=HG, kind=KIND, steps=6, result='equal', hg_date_errors=errors,
                        timing=dict(workers=1, start_ns=0, elapsed_ns=1),
                        fsck={side: dict(exit=0, stdout='', stderr='') for side in ('upstream', 'candidate')})
        self.enterContext(patch.object(checks.results, 'cases', {HG: None}))
        self.output = self.enterContext(redirect_stdout(StringIO()))

    def save(self, *, duplicate=None, skipped=None, extra=()):
        self.job['steps'] = [dict(name=s, conclusion='skipped' if s == skipped else 'success') for s in self.steps]
        path = self.directory / (self.artifact['name'] + '.zip')
        with ZipFile(path, 'w') as archive:
            archive.writestr('run.json', json.dumps([self.row, *extra]))
        self.artifact.update(size_in_bytes=path.stat().st_size, digest='sha256:' + sha256(path.read_bytes()).hexdigest())
        for key, row in [('jobs', self.job), ('artifacts', self.artifact)]:
            rows = [row, row | dict(id=90)] if duplicate == key else [row]
            (self.directory / (key + '.json')).write_text(json.dumps({'total_count': len(rows), key: rows}))
        return path

    def audit(self, **kw):
        checks.audit(self.directory, HEAD, ARM, KIND, **kw)

    def save_pair(self, native=(), control=(), *, edit_job=None, edit_artifact=None, hg=None):
        self.save(extra=native)
        name, owner, steps = checks.assignment('self', KIND)
        oracle = self.job | dict(id=13, name=owner, steps=[dict(name=s, conclusion='success') for s in (*steps, UPLOAD)])
        path = self.directory / (name + '.zip')
        with ZipFile(path, 'w') as archive:
            archive.writestr('run.json', json.dumps([hg or self.row, *control]))
        artifact = self.artifact | dict(id=35, name=name, size_in_bytes=path.stat().st_size,
                                        digest='sha256:' + sha256(path.read_bytes()).hexdigest())
        for key, first, second in [('jobs', self.job, oracle | (edit_job or {})),
                                   ('artifacts', self.artifact, artifact | (edit_artifact or {}))]:
            (self.directory / (key + '.json')).write_text(json.dumps({'total_count': 2, key: [second, first]}))
        return path

    def save_matrix(self, *, change=None):
        jobs, artifacts = [], []
        for kind in checks.results.KINDS:
            for platform in (ARM, 'self'):
                name, owner, steps = checks.assignment(platform, kind)
                job = self.job | dict(id=100 + len(jobs), name=owner,
                                      steps=[dict(name=s, conclusion='success') for s in (*steps, UPLOAD)])
                row = deepcopy(self.row) | dict(kind=kind)
                extra = change(platform, kind, job, row) if change else None
                jobs.append(job)
                path = self.directory / (name + '.zip')
                with ZipFile(path, 'w') as archive:
                    archive.writestr('run.json', json.dumps([row, extra] if extra else [row]))
                artifacts.append(self.artifact | dict(id=200 + len(artifacts), name=name,
                                                      size_in_bytes=path.stat().st_size,
                                                      digest='sha256:' + sha256(path.read_bytes()).hexdigest()))
        for key, rows in [('jobs', jobs), ('artifacts', artifacts)]:
            (self.directory / (key + '.json')).write_text(json.dumps({'total_count': len(rows), key: rows}))

    def split_snapshot(self, platform, *, main=False, change=None):
        name, owner, phases = checks.assignment(platform, KIND)
        if main:
            owner = owner.removeprefix('ci / ')
        client = 'Git' if platform == 'self' else 'native'
        parts = 3 if platform == 'macos-26' else 2
        if platform != 'self':
            phases.insert(1, 'Refuse compatibility-format writers before touching state or stdin')
        if parts == 3:
            checks.results.cases['switch.delay-alias'] = None
        jobs, artifacts = [], []
        checks.results.cases.update(dict.fromkeys(['patches.algorithms', 'names.config-edits']))
        rows = [self.row | dict(scenario=n, part=run.comparison_part(KIND, n, parts),
                                steps=(4000 if platform == ARM else 8) if n == 'names.config-edits' else 6,
                                timing=dict(workers=1, start_ns=i, elapsed_ns=1))
                for i, n in enumerate(checks.results.cases)]
        rows.sort(key=lambda row: row['part'])
        downloads = [f'Download comparison part {i}' for i in range(1, parts + 1)]
        for part in (*range(1, parts + 1), 0):
            steps = (['Run ./crates/fori/ci', *phases] if part else
                     [*downloads, f'Join {client} comparison parts'])
            job = self.job | dict(id=12+part, name=owner + (f' part {part}' if part else ''),
                                  steps=[dict(name=s, conclusion='success') for s in (*steps, UPLOAD)])
            if main:
                job.update(workflow_name='fori', head_branch='main')
            label = name + (f'-part-{part}' if part else '')
            batch = deepcopy([row for row in rows if not part or row['part'] == part])
            if change:
                change(part, job, batch)
            jobs.append(job)
            path = self.directory / (label + '.zip')
            with ZipFile(path, 'w') as archive:
                archive.writestr('run.json', json.dumps(batch))
            source = self.artifact['workflow_run'] | dict(head_branch=job['head_branch'])
            artifacts.append(self.artifact | dict(id=34+part, name=label, workflow_run=source,
                                                  size_in_bytes=path.stat().st_size,
                                                  digest='sha256:' + sha256(path.read_bytes()).hexdigest()))
        return jobs, artifacts, rows

    def save_split(self, jobs, artifacts):
        for key, items in [('jobs', jobs), ('artifacts', artifacts)]:
            (self.directory / (key + '.json')).write_text(json.dumps({'total_count': len(items), key: items}))

    def test_mac_requires_all_three_restored_parts_and_their_join(self):
        jobs, artifacts, _ = self.split_snapshot('macos-26')
        self.save_split(jobs, artifacts)
        checks.audit(self.directory, HEAD, 'macos-26', KIND)
        self.assertIn('Part 3 timings:', self.output.getvalue())
        for i in range(4):
            self.save_split(jobs[:i] + jobs[i+1:], artifacts)
            with self.assertRaisesRegex(ValueError, 'expected one job'):
                checks.audit(self.directory, HEAD, 'macos-26', KIND)
            self.save_split(jobs, artifacts[:i] + artifacts[i+1:])
            with self.assertRaisesRegex(ValueError, 'expected one artifact'):
                checks.audit(self.directory, HEAD, 'macos-26', KIND)
        self.assertIn('part 3/3 (partial)', self.output.getvalue())
        for job, index in ((jobs[2], 1), (jobs[3], 2)):
            with patch.dict(job['steps'][index], conclusion='skipped'):
                self.save_split(jobs, artifacts)
                with self.assertRaisesRegex(ValueError, 'need setup'):
                    checks.audit(self.directory, HEAD, 'macos-26', KIND)

    def test_missing_join_keeps_independent_diagnostics_without_partial_success(self):
        for platform, main in (('self', False), (ARM, False), (ARM, True)):
            with self.subTest(platform=platform, main=main), redirect_stdout(StringIO()) as out:
                jobs, artifacts, _ = self.split_snapshot(platform, main=main)
                self.save_split(jobs[:2], artifacts[:2])
                with self.assertRaisesRegex(ValueError, 'expected one job'):
                    checks.audit(self.directory, HEAD, platform, KIND, main=main)
                self.assertEqual(out.getvalue().count('(partial)'), 2)
                self.assertEqual(out.getvalue().count('Worker pool:'), 2)
                self.assertNotIn('checked against Git control', out.getvalue())

    def test_cancelled_part_does_not_hide_failed_sibling(self):
        def change(part, job, batch):
            if part == 1:
                job.update(conclusion='cancelled', steps=[])
            if part == 2:
                job['conclusion'] = job['steps'][-2]['conclusion'] = 'failure'
                batch[-1].update(result='different', detail='changed\nstate')

        jobs, artifacts, _ = self.split_snapshot('self', change=change)
        self.save_split(jobs[:2], artifacts[1:2])
        with self.assertRaisesRegex(ValueError, 'expected one job'):
            checks.audit(self.directory, HEAD, 'self', KIND)
        text = self.output.getvalue()
        self.assertIn('unavailable job=13 status=cancelled', text)
        self.assertIn('partial job=14 artifact=36 conclusion=failure', text)
        self.assertIn(r"different: 'changed\nstate'", text)
        self.assertEqual(text.count('Worker pool:'), 1)

    def test_bad_digest_never_supplies_diagnostics(self):
        jobs, artifacts, _ = self.split_snapshot(ARM)
        artifacts[0]['digest'] = 'sha256:' + '0' * 64
        self.save_split(jobs, artifacts)
        with self.assertRaisesRegex(ValueError, 'digest mismatch'):
            self.audit()
        text = self.output.getvalue()
        self.assertNotIn('partial job=13', text)
        self.assertIn('partial job=14', text)

    def test_unassigned_or_extra_parts_cannot_pass_as_an_ordinary_comparison(self):
        self.row['part'] = run.comparison_part(KIND, HG)
        self.save()
        with self.assertRaisesRegex(ValueError, 'without assigned parts'):
            self.audit()
        jobs, artifacts, _ = self.split_snapshot(ARM)
        for items in (jobs, artifacts):
            items.append(items[0] | dict(id=100, name=items[0]['name'][:-1] + '3'))
            self.save_split(jobs, artifacts)
            with self.assertRaisesRegex(ValueError, 'unexpected comparison part'):
                self.audit()
            items.pop()

    def test_join_cannot_change_types_inside_source_receipts(self):
        for field, value in [('part', True), ('part', 1.0), ('exit', False), ('exit', 0.0)]:
            def change(part, job, batch):
                if part == 1:
                    if field == 'exit':
                        batch[0]['fsck']['candidate']['exit'] = value
                    else:
                        batch[0]['part'] = value

            jobs, artifacts, _ = self.split_snapshot('self', change=change)
            self.save_split(jobs, artifacts)
            with self.assertRaisesRegex(ValueError, 'invalid part inventory|joined report differs'):
                checks.audit(self.directory, HEAD, 'self', KIND)

    def test_arm_join_requires_both_assigned_archives_and_independent_clocks(self):
        jobs, artifacts, rows = self.split_snapshot(ARM)
        self.save_split(jobs, artifacts)
        self.audit()
        self.assertEqual(self.output.getvalue().count('Worker pool:'), 2)
        for part in (1, 2):
            item = artifacts[part-1]
            path = self.directory / (item['name'] + '.zip')
            data = path.read_bytes()
            path.unlink()
            with self.assertRaises(FileNotFoundError):
                self.audit()
            path.write_bytes(data)
        with self.assertRaisesRegex(ValueError, 'joined report differs'):
            checks.check_parts(self.directory, jobs, artifacts, self.artifact['name'], self.job['name'],
                               KIND, rows[::-1], successful=True)
        for index in (0, 1):
            with patch.dict(jobs[index]['steps'][1], conclusion='skipped'):
                with self.assertRaisesRegex(ValueError, 'need setup'):
                    checks.check_parts(self.directory, jobs, artifacts, self.artifact['name'], self.job['name'],
                                       KIND, rows, successful=True)
        jobs[1]['conclusion'] = jobs[1]['steps'][-2]['conclusion'] = 'failure'
        with self.assertRaisesRegex(ValueError, 'failed part'):
            checks.check_parts(self.directory, jobs, artifacts, self.artifact['name'], self.job['name'],
                               KIND, rows, successful=True)

    def test_git_parts_bind_original_self_jobs_and_keep_one_configuration_seed(self):
        jobs, artifacts, rows = self.split_snapshot('self')

        def audit():
            self.save_split(jobs, artifacts)
            checks.audit(self.directory, HEAD, 'self', KIND)

        audit()
        self.assertEqual(self.output.getvalue().count('Worker pool:'), 2)
        for index in (0, 1):
            with patch.dict(jobs[index]['steps'][1], name=self.steps[1]), self.assertRaisesRegex(ValueError, 'setup'):
                audit()
            with patch.dict(artifacts[index], name='wrong-part'), self.assertRaisesRegex(ValueError, 'one artifact'):
                audit()
        with patch.dict(jobs[-1]['steps'][2], name='Join native comparison parts'), self.assertRaises(ValueError):
            audit()
        config = next(row for row in rows if row['scenario'] == 'names.config-edits')
        with patch.dict(config, steps=4000), self.assertRaisesRegex(ValueError, 'wrong configuration stress count'):
            checks.results.review(rows, KIND, self_test=True)
        with patch.dict(config, result='not supported'), self.assertRaisesRegex(ValueError, 'unexpected refusal'):
            checks.results.review(rows, KIND, self_test=True)

    def test_only_secondary_arm_sample_builds_without_restoring_clients(self):
        kind = 'sha256-reftable'
        name, owner, steps = checks.assignment(ARM, kind)
        x64 = checks.assignment('ubuntu-24.04', kind)[1]
        jobs = [self.job | dict(name=x64)]
        artifacts, rows = [], []
        for part in (1, 2):
            labels = ['Run ./crates/fori/ci', 'Refuse compatibility-format writers before touching state or stdin',
                      steps[1], UPLOAD]
            jobs.append(self.job | dict(id=12+part, name=f'{owner} part {part}',
                                        steps=[dict(name=s, conclusion='success') for s in labels]))
            shard = f'{name}-part-{part}'
            path = self.directory / (shard + '.zip')
            rows.append(dict(part=part))
            with ZipFile(path, 'w') as archive:
                archive.writestr('run.json', json.dumps(rows[-1:]))
            artifacts.append(self.artifact | dict(id=34+part, name=shard, size_in_bytes=path.stat().st_size,
                                                  digest='sha256:' + sha256(path.read_bytes()).hexdigest()))
        checks.check_parts(self.directory, jobs, artifacts, name, owner, kind, rows, successful=True)
        with self.assertRaisesRegex(ValueError, 'need setup'):
            checks.check_parts(self.directory, jobs[1:], artifacts, name, owner, kind, rows, successful=True)
        jobs[-1]['steps'].insert(1, dict(name=steps[0], conclusion='success'))
        with self.assertRaisesRegex(ValueError, 'unexpected restoration'):
            checks.check_parts(self.directory, jobs, artifacts, name, owner, kind, rows, successful=True)

    def test_review_every_assignment_from_one_snapshot(self):
        self.save_matrix()
        with patch.object(checks, 'snapshots', wraps=checks.snapshots) as load:
            checks.audit(self.directory, HEAD, ARM, 'all', require_hg=True, against_self=True)
        load.assert_called_once_with(self.directory, HEAD, main=False)
        text = self.output.getvalue()
        self.assertEqual(text.count('job conclusion=success'), 8)
        self.assertEqual(text.count('checked against Git control'), 4)
        for kind in checks.results.KINDS:
            for platform in (ARM, 'self'):
                self.assertIn(checks.assignment(platform, kind)[0], text)

    def test_failures_do_not_hide_later_panels_or_certify_a_partial_pair(self):
        def change(platform, kind, job, row):
            if (platform, kind) == ('self', 'sha1-reftable'):
                job['conclusion'] = job['steps'][-2]['conclusion'] = 'failure'
                row.update(result='different', detail='state changed\n\x1b[31m' + 'x'*600 + 'tail')
            if (platform, kind) == (ARM, 'sha256-files'):
                row['steps'] = 5

        self.save_matrix(change=change)
        (self.directory / 'compat-ubuntu-24.04-arm-sha1-files.zip').unlink()
        with self.assertRaisesRegex(ValueError, 'incomplete or failed panel review') as error:
            checks.audit(self.directory, HEAD, ARM, 'all', against_self=True)
        for panel in ('ubuntu-24.04-arm sha1-files', 'self sha1-reftable', 'ubuntu-24.04-arm sha256-files'):
            self.assertIn(panel, str(error.exception))
        text = self.output.getvalue()
        self.assertIn('job=103 artifact=203 upstream-self-sha1-reftable job conclusion=failure', text)
        self.assertIn(r"patches.am-hg-dates step 6 different: 'state changed\n\x1b", text)
        self.assertNotIn('tail', text)
        self.assertEqual(text.count('checked against Git control'), 1)
        self.assertIn('sha256-reftable: 1 scenarios checked', text)
        self.assertIn('upstream-self-sha1-files', text)
        self.assertIn('upstream-self-sha256-files', text)

    def test_complete_panels_still_need_matching_control_schedules(self):
        def change(platform, kind, job, row):
            steps = 2 if kind == KIND and platform == ARM else 3
            return row | dict(scenario='demo', steps=steps, timing=dict(workers=1, start_ns=1, elapsed_ns=1))

        self.save_matrix(change=change)
        with patch.dict(checks.results.cases, {'demo': None}):
            with self.assertRaisesRegex(ValueError, 'sha1-files against Git: demo: expected 3 native steps'):
                checks.audit(self.directory, HEAD, ARM, 'all', against_self=True)
        self.assertEqual(self.output.getvalue().count('checked against Git control'), 3)

    def test_corrupt_member_does_not_hide_remaining_formats(self):
        self.save_matrix()
        original = checks.results.load_zip

        def read(stream):
            if stream.name.endswith('upstream-self-sha1-files.zip'):
                raise checks.zlib.error('invalid compressed data')
            return original(stream)

        with patch.object(checks.results, 'load_zip', side_effect=read):
            with self.assertRaisesRegex(ValueError, 'self sha1-files: invalid compressed data'):
                checks.audit(self.directory, HEAD, 'self', 'all')
        self.assertEqual(self.output.getvalue().count('### '), 3)

    def test_comparison_failure_cannot_pass_with_clean_bytes(self):
        def change(platform, kind, job, row):
            if platform == ARM and kind == KIND:
                job['conclusion'] = job['steps'][-2]['conclusion'] = 'failure'

        self.save_matrix(change=change)
        with self.assertRaisesRegex(ValueError, 'failed job despite clean archive'):
            self.audit()
        self.assertIn('job conclusion=failure', self.output.getvalue())

    def test_failed_setup_or_upload_cannot_supply_diagnostics(self):
        for phase in (0, 2):
            def change(platform, kind, job, row):
                if platform == ARM and kind == KIND:
                    job['conclusion'] = job['steps'][phase]['conclusion'] = 'failure'

            self.save_matrix(change=change)
            with patch.object(checks.results, 'load_zip') as read:
                with self.assertRaisesRegex(ValueError, 'successful publication'):
                    self.audit()
                read.assert_not_called()

    def test_invalid_evidence_ids(self):
        for key in ('jobs', 'artifacts'):
            for invalid in (True, 12.0, 0, -1, '12'):
                self.save()
                path = self.directory / (key + '.json')
                data = json.loads(path.read_bytes())
                data[key][0]['id'] = invalid
                path.write_text(json.dumps(data))
                with self.assertRaisesRegex(ValueError, 'invalid job or artifact ID'):
                    self.audit()
        with patch.dict(self.artifact['workflow_run'], id=76.0):
            self.save()
            with self.assertRaisesRegex(ValueError, 'wrong artifact run'):
                self.audit()

    def test_independent_control_is_bound_to_the_same_run_format_and_upload(self):
        self.save()
        with self.assertRaisesRegex(ValueError, 'expected one job'):
            self.audit(against_self=True)
        for platform, kind in [('self', KIND), ('macos-26', KIND), (ARM, None)]:
            with self.assertRaisesRegex(ValueError, 'Linux native'):
                checks.audit(self.directory, HEAD, platform, kind, against_self=True)
        for change in (dict(run_attempt=2), dict(run_attempt=True), dict(run_id=76.0), dict(runner_id=-1),
                       dict(runner_id=True), dict(run_id=77), dict(head_sha='b'*40), dict(id=12),
                       dict(name='ci / self-comparison (sha256-files)'), dict(steps=[]), dict(conclusion='failure')):
            self.save_pair(edit_job=change)
            with self.subTest(change=change), self.assertRaises(ValueError):
                self.audit(against_self=True)
        for change in (dict(id=34), dict(digest='sha256:' + 'd'*64), dict(size_in_bytes=1),
                       dict(workflow_run=self.artifact['workflow_run'] | dict(id=77))):
            self.save_pair(edit_artifact=change)
            with self.subTest(change=change), self.assertRaises(ValueError):
                self.audit(against_self=True)

    def test_control_cannot_switch_snapshots_during_native_review(self):
        self.save_pair()
        original = checks.results.load_zip

        def replace(stream):
            for key in ('jobs', 'artifacts'):
                (self.directory / (key + '.json')).write_text('{}')
            return original(stream)

        with patch.object(checks.results, 'load_zip', side_effect=replace):
            self.audit(against_self=True)

    def test_self_hg_checks_diagnostics_and_exits_not_native_state(self):
        control = deepcopy(self.row)
        first = control['hg_date_errors'][0]
        first['candidate_unchanged'] = False
        self.save_pair(hg=control)
        self.audit(against_self=True, require_hg=True)
        self.assertIn('job=13 artifact=35', self.output.getvalue())
        for change in (dict(exits=[128, 0]), dict(candidate='error: invalid timestamp')):
            with patch.dict(first, change):
                self.save_pair(hg=control)
                self.audit(against_self=True)
                with self.assertRaises(ValueError):
                    self.audit(against_self=True, require_hg=True)

    def test_equal_but_shortened_commands_and_changed_damage_status(self):
        row = self.row | dict(scenario='demo', steps=3, timing=dict(workers=1, start_ns=1, elapsed_ns=1))
        row['fsck'] = {side: dict(exit=2, stdout='', stderr='broken') for side in row['fsck']}
        with patch.dict(checks.results.cases, {'demo': None}):
            self.save_pair([row], [row])
            self.audit(against_self=True)
            for change in (dict(steps=2), dict(steps=4), dict(result='not supported'), dict(fsck=self.row['fsck'])):
                self.save_pair([row | change], [row])
                self.audit()
                with self.subTest(change=change), self.assertRaisesRegex(ValueError, 'demo'):
                    self.audit(against_self=True)
            self.save_pair([row], [])
            with self.assertRaisesRegex(ValueError, 'missing scenarios'):
                self.audit(against_self=True)

    def test_stress_seed_count_and_known_refusal_positions(self):
        seed = self.row | dict(scenario='names.config-edits', steps=8)
        linked = self.row | dict(scenario='update-ref.linked', steps=11)
        refused = linked | dict(steps=5, result='not supported')
        mapping = self.row | dict(scenario='nested.partial-mapping', steps=1)
        checks.compare_self([seed | dict(steps=4000)], [seed], KIND, require_usage=False)
        checks.compare_self([refused, seed], [seed, linked], 'sha1-reftable', require_usage=False)
        self.assertIn('update-ref.linked at 5/11', self.output.getvalue())
        checks.compare_self([linked], [linked], 'sha1-reftable', require_usage=False)
        damaged = deepcopy(refused)
        damaged['fsck']['candidate']['exit'] = 2
        with self.assertRaisesRegex(ValueError, 'candidate fsck exit'):
            checks.compare_self([damaged], [linked], 'sha1-reftable', require_usage=False)
        for a, b, kind in [(seed, seed, KIND), (seed, seed | dict(steps=1), KIND),
                           (seed | dict(steps=4000), seed, 'sha256-files'), (refused, linked, KIND),
                           (mapping | dict(result='not supported'), mapping, KIND),
                           (refused | dict(steps=4), linked, 'sha1-reftable'),
                           (refused, linked | dict(steps=10), 'sha1-reftable')]:
            with self.subTest(kind=kind), self.assertRaises(ValueError):
                checks.compare_self([a], [b], kind, require_usage=False)

    def test_same_length_substitution_on_both_sides_needs_independent_git(self):
        rows = self.usage_rows()
        control = deepcopy(rows)
        with patch.dict(checks.results.cases, dict.fromkeys(checks.USAGE_PLAN)):
            self.save_pair(rows, control[::-1])
            self.audit(against_self=True, require_usage=True)
            for row in rows:
                receipt = next(e for e in row['diff_usage'] if e['upstream']['exit'] == 129)
                for side in ('upstream', 'candidate'):
                    receipt[side]['stderr_sha256'] = 'c'*64
                self.save_pair(rows, control)
                self.audit(require_usage=True)
                with self.assertRaisesRegex(ValueError, row['scenario'] + ' step .*raw usage differs'):
                    self.audit(against_self=True, require_usage=True)
                for side in ('upstream', 'candidate'):
                    receipt[side]['stderr_sha256'] = 'b'*64

    def test_full_comparison_and_optional_hg_requirement(self):
        self.save()
        self.audit(require_hg=True)
        self.assertIn('job=12 artifact=34', self.output.getvalue())
        for change in (dict(candidate_unchanged=1), dict(exits=[128, 0]), dict(exits=[128.0, 128]),
                       dict(candidate='error: invalid timestamp')):
            row = self.row['hg_date_errors'][0]
            with patch.dict(row, change):
                self.save()
                self.audit()  # Wording and raw observations do not drive the ordinary comparison.
                with self.assertRaises(ValueError):
                    self.audit(require_hg=True)
        self.row['hg_date_errors'][0].pop('candidate_unchanged')
        self.save()
        with self.assertRaises(ValueError):
            self.audit(require_hg=True)

    def test_not_enough_to_match_wording(self):
        for change in (dict(steps=5), dict(result='different'), dict(timing={}), dict(kind='sha256-files'),
                       dict(hg_date_errors=self.row['hg_date_errors'][::-1]),
                       dict(hg_date_errors=self.row['hg_date_errors'][1:])):
            with patch.dict(self.row, change):
                self.save()
                with self.assertRaises(ValueError):
                    self.audit()
        for side in self.row['fsck'].values():
            side['exit'] = 1
        self.save()
        with self.assertRaises(ValueError):
            self.audit(require_hg=True)

    def child_rows(self):
        names = [name for name in run.cases if name.startswith(('push.child-sign-', 'push.child-cap-'))]
        self.assertEqual(sum(name.startswith('push.child-sign-') for name in names), 18)
        self.assertEqual(len(names), 41)
        rows = []
        for i, name in enumerate(names, 1):
            if name.endswith('-veto') and not name.endswith('-child-veto'):
                status = 1
            elif name.endswith(('-fallback', '-reset', '-covered')) or name in ('push.child-sign-dry',
                                                                               'push.child-sign-only-dry'):
                status = 0
            else:
                status = 128
            rows.append(self.row | dict(scenario=name, steps=1, child_push_exits=[status, status],
                                        timing=dict(workers=1, start_ns=i, elapsed_ns=1)))
        return rows

    def test_recursive_push_panel_requires_exact_veto_and_signing_exits(self):
        rows = self.child_rows()
        checks.child_push(rows)
        self.assertEqual([sum(row['child_push_exits'][0] == n for row in rows) for n in (0, 1, 128)], [6, 4, 31])
        for i, row in enumerate(rows):
            status = row['child_push_exits'][0]
            wrong = 1 if status == 128 else 128
            for exits in (None, [status], [wrong, status], [status, wrong], [wrong, wrong], [status, float(status)]):
                with self.subTest(name=row['scenario'], exits=exits), self.assertRaisesRegex(ValueError, 'paired exit'):
                    checks.child_push(rows[:i] + [row | dict(child_push_exits=exits)] + rows[i+1:])
            with self.assertRaisesRegex(ValueError, row['scenario']):
                checks.child_push(rows[:i] + rows[i+1:])

    def test_recursive_push_panel_is_opt_in_and_checks_both_assignments(self):
        rows = self.child_rows()
        with patch.dict(checks.results.cases, {r['scenario']: None for r in rows}):
            rows[0]['result'] = 'equal, other wording'
            self.save_pair(rows, rows)
            self.audit(require_child_push=True, against_self=True)
            self.assertEqual(self.output.getvalue().count('Recursive child pushes:'), 2)
            old = deepcopy(rows)
            del old[-1]['child_push_exits']
            for native, control in ((old, rows), (rows, old)):
                self.save_pair(native, control)
                self.audit(against_self=True)
                with self.assertRaisesRegex(ValueError, 'expected paired exit'):
                    self.audit(require_child_push=True, against_self=True)
            for change in (dict(steps=2), dict(result='not supported'),
                           dict(fsck={side: dict(exit=2) for side in ('upstream', 'candidate')})):
                with self.assertRaisesRegex(ValueError, 'matching command'):
                    checks.child_push([rows[0] | change] + rows[1:])
        with self.assertRaisesRegex(ValueError, 'require a comparison job'):
            checks.audit(self.directory, HEAD, ARM, require_child_push=True)

    def test_includes_exits_require_initial_rejections_and_eventual_success_in_both_archives(self):
        names = [name for name in run.cases if name.startswith('push.includes-')]
        discovery = any(name.startswith('push.includes-discovery-') for name in names)
        self.assertEqual(len(names), 66 if discovery else 50)
        rejected = set('discovery-missing discovery-stale refresh-veto partial atomic blob diag-tree diag-tag-blob diag-tag-tree diag-no-log '
                       'diag-stale diag-missing diag-multi diag-group diag-urls diag-dry diag-quiet diag-veto '
                       'diag-local-cutoff diag-local-expired'.split())
        rows = []
        for i, name in enumerate(names, 1):
            case = name.removeprefix('push.includes-')
            attempts = {'missing': 3, 'delete': 1, 'policy': 1, 'window': 1}.get(case, 0)
            code = int(case in rejected)
            pairs = [[1, 1]] * attempts + [[code, code]]
            rows.append(self.row | dict(scenario=name, steps=len(pairs), includes_exits=pairs,
                                        timing=dict(workers=1, start_ns=i, elapsed_ns=1)))
        self.assertEqual(sum(row['steps'] for row in rows), 72 if discovery else 56)
        with self.assertRaisesRegex(ValueError, 'unexpected force-if-includes'):
            checks.includes_exits(rows + [self.row | dict(scenario='push.includes-unknown')])
        for i, row in enumerate(rows):
            pairs = row['includes_exits']
            for j, (code, _) in enumerate(pairs):
                for change in ([], [[1-code, 1-code]], [[code, 1-code]], [[1-code, code]], [[code, bool(code)]]):
                    changed = row | dict(includes_exits=pairs[:j] + change + pairs[j+1:])
                    with self.subTest(name=row['scenario'], step=j), self.assertRaisesRegex(ValueError, row['scenario']):
                        checks.includes_exits(rows[:i] + [changed] + rows[i+1:])
            with self.assertRaisesRegex(ValueError, row['scenario']):
                checks.includes_exits(rows[:i] + rows[i+1:])
        with patch.dict(checks.results.cases, {name: None for name in names}):
            self.save_pair(rows, rows)
            self.audit(require_includes=True, against_self=True)
            self.assertEqual(self.output.getvalue().count('Force-if-includes:'), 2)
            old = deepcopy(rows)
            del old[0]['includes_exits']
            for native, control in ((old, rows), (rows, old)):
                self.save_pair(native, control)
                self.audit(against_self=True)
                with self.assertRaisesRegex(ValueError, 'expected paired exits'):
                    self.audit(require_includes=True, against_self=True)
        with self.assertRaisesRegex(ValueError, 'require a comparison job'):
            checks.audit(self.directory, HEAD, ARM, require_includes=True)

    def reader_rows(self, denied=126):
        exits = {
            'paths': [0, 0, 0, 0], 'status': [1, 17, 127], 'unavailable': [1, denied],
            'reader-lookup': [1, 1, denied, denied, 126, 126, 1, 1, 127, 127, 17, 17],
            'reader-search': [1, 1, 17, 17], 'reader-later': [17, 17],
        }
        return [self.row | dict(scenario='tools.web-' + suffix, steps=len(codes),
                                reader_exits=[[n, n] for n in codes],
                                timing=dict(workers=1, start_ns=i, elapsed_ns=1))
                for i, (suffix, codes) in enumerate(exits.items(), 1)]

    def test_web_readers_check_each_exit_not_just_the_final_result(self):
        rows = self.reader_rows()
        self.assertEqual(set(checks.READER_PLAN), {row['scenario'] for row in rows})
        self.assertTrue(set(checks.READER_PLAN) <= set(run.cases))
        checks.reader_exits(rows)
        self.assertIn('27 paired commands, denied path exit 126', self.output.getvalue())
        for i, row in enumerate(rows):
            with self.assertRaisesRegex(ValueError, row['scenario']):
                checks.reader_exits(rows[:i] + rows[i+1:])
            for j, pair in enumerate(row['reader_exits']):
                for replacement in ([17, 1], [128, 128], [False, False], [pair[0]], None):
                    bad = deepcopy(rows)
                    bad[i]['reader_exits'][j] = replacement
                    with self.subTest(scenario=row['scenario'], step=j+1, replacement=replacement), \
                            self.assertRaisesRegex(ValueError, row['scenario']):
                        checks.reader_exits(bad)
        rows[2]['reader_exits'][1] = [1, 1]
        with self.assertRaisesRegex(ValueError, 'inconsistent denied'):
            checks.reader_exits(rows)

    def test_shell_lookup_variants_must_match_their_help_and_git_controls(self):
        rows = self.reader_rows(1)
        checks.reader_exits(rows)
        lookup = rows[3]['reader_exits']
        for step, alternate in ((3, 126), (5, 1), (9, 126)):
            old = lookup[step]
            lookup[step] = [alternate, alternate]
            with self.assertRaisesRegex(ValueError, f'step {step+1}'):
                checks.reader_exits(rows)
            lookup[step] = old
        with patch.dict(checks.results.cases, dict.fromkeys(checks.READER_PLAN)):
            self.save_pair(rows, rows)
            self.audit(require_readers=True, against_self=True)
            self.save_pair(rows, self.reader_rows(126))
            self.audit(against_self=True)
            with self.assertRaisesRegex(ValueError, 'reader exits differ from Git control'):
                self.audit(require_readers=True, against_self=True)
            old = deepcopy(rows)
            del old[0]['reader_exits']
            for native, control in ((old, rows), (rows, old)):
                self.save_pair(native, control)
                with self.assertRaisesRegex(ValueError, 'expected 4 reader receipts'):
                    self.audit(require_readers=True, against_self=True)
        with self.assertRaisesRegex(ValueError, 'require a comparison job'):
            checks.audit(self.directory, HEAD, ARM, require_readers=True)

    def test_denied_reader_difference_keeps_both_raw_steps(self):
        repos = [Mock(git='git'), Mock(git='git')]
        for repo, status in zip(repos, (126, 1)):
            repo.call.side_effect = [(1, b'', b''), (status, b'', b'')]
            repo.normalize.side_effect = tuple
        row = dict(scenario='tools.web-unavailable')
        steps = [(('-c', 'browser.lynx.path=' + path, 'web--browse', '-t', 'lynx', 'a'), b'')
                 for path in ('./missing', './denied')]
        with patch.object(run, 'paired_states', return_value=({}, {})):
            result, detail = run.run_steps(self.directory.parent, repos, 'fori', lambda r: steps, row)
        self.assertEqual(result, 'different')
        self.assertIn('126 != 1', detail)
        self.assertEqual(row['reader_exits'], [[1, 1], [126, 1]])

    def destination_rows(self):
        prefixes = ('push.atomic-last-', 'push.atomic-urls-', 'push.tracking-hook-', 'send-pack.tracking-hook-')
        names = [name for name in run.cases if name.startswith(prefixes)]
        self.assertEqual([sum(name.startswith(p) for name in names) for p in prefixes], [23, 6, 13, 6])
        rows = []
        for i, name in enumerate(names, 1):
            if name.startswith('push.atomic-'):
                # An earlier hook veto still leaves the incapable final receiver to visit.
                code = 128
                if name.endswith('-veto') and not name.endswith('-first-veto'):
                    code = 1
                elif name.endswith('-reset'):
                    code = 0
            else:
                code = int(name.endswith('-stale'))
            rows.append(self.row | dict(scenario=name, steps=1, destination_exits=[code, code],
                                        timing=dict(workers=1, start_ns=i, elapsed_ns=1)))
        return rows

    def test_destination_exits_reject_equal_wrong_status_and_missing_cases(self):
        rows = self.destination_rows()
        for i, row in enumerate(rows):
            code = row['destination_exits'][0]
            wrong = 1 if code != 1 else 128
            for pair in ([wrong, wrong], [code, wrong], [wrong, code], [code], [float(code), code]):
                with self.subTest(row=i, pair=pair), self.assertRaisesRegex(ValueError, row['scenario']):
                    checks.destination_exits(rows[:i] + [row | dict(destination_exits=pair)] + rows[i+1:])
            with self.assertRaisesRegex(ValueError, row['scenario']):
                checks.destination_exits(rows[:i] + rows[i+1:])
        with self.assertRaisesRegex(ValueError, 'unexpected push destination'):
            checks.destination_exits(rows + [self.row | dict(scenario='push.atomic-last-unknown')])

    def test_destination_receipts_are_required_in_each_assignment_only_when_requested(self):
        rows = self.destination_rows()
        with patch.dict(checks.results.cases, {row['scenario']: None for row in rows}):
            self.save_pair(rows, rows)
            self.audit(require_destinations=True, against_self=True)
            self.assertEqual(self.output.getvalue().count('Push destinations:'), 2)
            old = deepcopy(rows)
            del old[-1]['destination_exits']
            for native, control in ((old, rows), (rows, old)):
                self.save_pair(native, control)
                self.audit(against_self=True)
                with self.assertRaisesRegex(ValueError, 'expected paired exit'):
                    self.audit(require_destinations=True, against_self=True)
        with self.assertRaisesRegex(ValueError, 'push destination exits require a comparison job'):
            checks.audit(self.directory, HEAD, ARM, require_destinations=True)

    def test_atomic_push_requires_fatal_exits_in_both_assigned_archives(self):
        names = [name for name in run.cases if name.startswith(('push.atomic-demand-', 'push.atomic-skip-'))]
        self.assertEqual(len(names), 24)
        rows = [self.row | dict(scenario=name, steps=1, atomic_push_exits=[128, 128],
                                timing=dict(workers=1, start_ns=i, elapsed_ns=1))
                for i, name in enumerate(names, 1)]
        for i, row in enumerate(rows):
            for pair in ([0, 0], [1, 1], [128, 1], [1, 128], [128], [128.0, 128]):
                with self.subTest(row=i, pair=pair), self.assertRaisesRegex(ValueError, row['scenario']):
                    checks.atomic_push(rows[:i] + [row | dict(atomic_push_exits=pair)] + rows[i+1:])
            with self.assertRaisesRegex(ValueError, row['scenario']):
                checks.atomic_push(rows[:i] + rows[i+1:])
        with patch.dict(checks.results.cases, {name: None for name in names}):
            self.save_pair(rows, rows)
            self.audit(require_atomic=True, against_self=True)
            self.assertEqual(self.output.getvalue().count('Atomic push:'), 2)
            old = deepcopy(rows)
            del old[-1]['atomic_push_exits']
            for native, control in ((old, rows), (rows, old)):
                self.save_pair(native, control)
                self.audit(against_self=True)
                with self.assertRaisesRegex(ValueError, 'expected paired exit'):
                    self.audit(require_atomic=True, against_self=True)
        with self.assertRaisesRegex(ValueError, 'atomic push exits require a comparison job'):
            checks.audit(self.directory, HEAD, ARM, require_atomic=True)

    def test_later_lease_exits_are_checked_in_each_assigned_comparison(self):
        names = [name for name in run.cases if name.startswith(('push.lease-series-', 'push.lease-source-'))]
        self.assertEqual(len(names), 32)
        self.assertEqual(sum(name.startswith('push.lease-source-') for name in names), 14)
        rejected = {'revoke', 'stale', 'stale-delete', 'stale-mixed', 'custom-revoke', 'custom-stale',
                    'urls-atomic', 'urls'}
        rows = []
        for i, name in enumerate(names, 1):
            code = int(name.removeprefix('push.lease-series-') in rejected)
            rows.append(self.row | dict(scenario=name, steps=1, lease_exits=[code, code],
                                        timing=dict(workers=1, start_ns=i, elapsed_ns=1)))
        for i, row in enumerate(rows):
            code = row['lease_exits'][0]
            for pair in ([1-code]*2, [code, 1-code], [1-code, code], [code], [bool(code), code], [128, 128]):
                with self.subTest(row=i, pair=pair), self.assertRaisesRegex(ValueError, row['scenario']):
                    checks.lease_exits(rows[:i] + [row | dict(lease_exits=pair)] + rows[i+1:])
            with self.assertRaisesRegex(ValueError, row['scenario']):
                checks.lease_exits(rows[:i] + rows[i+1:])
        with patch.dict(checks.results.cases, {name: None for name in names}):
            self.save_pair(rows, rows)
            self.audit(require_lease_exits=True, against_self=True)
            self.assertEqual(self.output.getvalue().count('Later leases:'), 2)
            old = deepcopy(rows)
            del old[-1]['lease_exits']
            for native, control in ((old, rows), (rows, old)):
                self.save_pair(native, control)
                self.audit(against_self=True)
                with self.assertRaisesRegex(ValueError, 'expected paired exit'):
                    self.audit(require_lease_exits=True, against_self=True)
        with self.assertRaisesRegex(ValueError, 'lease exits require a comparison job'):
            checks.audit(self.directory, HEAD, ARM, require_lease_exits=True)

    def test_group_policy_requires_the_actual_exit_for_each_lease_and_signing_case(self):
        names = [name for name in run.cases if name.startswith(('push.group-includes-', 'push.group-sign-'))]
        self.assertEqual(len(names), 29)
        self.assertEqual(sum(name.startswith('push.group-includes-') for name in names), 15)
        success = {'includes-integrated', 'includes-integrated-delete', 'includes-off', 'includes-exact',
                   'includes-one', 'includes-single', 'sign-optional', 'sign-positive', 'sign-only',
                   'sign-off', 'sign-one', 'sign-single'}
        rows = []
        for i, name in enumerate(names, 1):
            status = int(name.removeprefix('push.group-') not in success)
            rows.append(self.row | dict(scenario=name, steps=1, group_push_exits=[status, status],
                                        timing=dict(workers=1, start_ns=i, elapsed_ns=1)))
        for i, row in enumerate(rows):
            status = row['group_push_exits'][0]
            wrong = 1 - status
            for exits in (None, [status], [status, wrong], [wrong, status], [wrong, wrong], [128, 128],
                          [bool(status), bool(status)]):
                with self.subTest(name=row['scenario'], exits=exits), self.assertRaisesRegex(ValueError, 'paired exit'):
                    checks.group_push(rows[:i] + [row | dict(group_push_exits=exits)] + rows[i+1:])
            with self.assertRaisesRegex(ValueError, row['scenario']):
                checks.group_push(rows[:i] + rows[i+1:])
        with patch.dict(checks.results.cases, {name: None for name in names}):
            rows[0]['result'] = 'equal, other wording'
            self.save_pair(rows, rows)
            self.audit(require_group_push=True, against_self=True)
            self.assertEqual(self.output.getvalue().count('Remote groups:'), 2)
            old = deepcopy(rows)
            del old[0]['group_push_exits']
            for native, control in ((rows, old), (old, rows)):
                self.save_pair(native, control)
                self.audit(against_self=True)
                with self.assertRaisesRegex(ValueError, 'expected paired exit'):
                    self.audit(require_group_push=True, against_self=True)
        with self.assertRaisesRegex(ValueError, 'require a comparison job'):
            checks.audit(self.directory, HEAD, ARM, require_group_push=True)

    def test_flush_panel_separates_unused_parent_and_plumbing_on_both_clients(self):
        names = [name for name in run.cases if name.startswith(('push.flush-', 'send-pack.flush-'))]
        self.assertEqual(len(names), 13)
        rows = []
        for i, name in enumerate(names, 1):
            status = {'push.flush-only': 0, 'send-pack.flush-exit': 17}.get(name, 1)
            rows.append(self.row | dict(scenario=name, steps=1, flush_exits=[status, status],
                                        timing=dict(workers=1, start_ns=i, elapsed_ns=1)))
        checks.flush_exits(rows)
        for i, row in enumerate(rows):
            status = row['flush_exits'][0]
            wrong = 1 if status != 1 else 17
            for exits in (None, [status], [wrong, status], [status, wrong], [wrong, wrong], [status, float(status)]):
                with self.subTest(name=row['scenario'], exits=exits), self.assertRaisesRegex(ValueError, 'paired exit'):
                    checks.flush_exits(rows[:i] + [row | dict(flush_exits=exits)] + rows[i+1:])
            with self.assertRaisesRegex(ValueError, row['scenario']):
                checks.flush_exits(rows[:i] + rows[i+1:])
        with patch.dict(checks.results.cases, {name: None for name in names}):
            self.save_pair(rows, rows)
            self.audit(require_flush_exits=True, against_self=True)
            old = deepcopy(rows)
            del old[-1]['flush_exits']
            for native, control in ((old, rows), (rows, old)):
                self.save_pair(native, control)
                self.audit(against_self=True)
                with self.assertRaisesRegex(ValueError, 'expected paired exit'):
                    self.audit(require_flush_exits=True, against_self=True)
        with self.assertRaisesRegex(ValueError, 'require a comparison job'):
            checks.audit(self.directory, HEAD, ARM, require_flush_exits=True)

    def test_disconnect_requires_fatal_push_on_both_sides(self):
        steps = [(('fetch',), b'')]*4 + [(('push',), b'')]
        for exits, expected in (([128, 128], 'equal'), ([-13, 128], 'failed'), ([128, -13], 'failed'),
                                ([1, 1], 'different'), ([128, 0], 'different'), ([0, 0], 'different')):
            repos = [Mock(git='git'), Mock(git='git')]
            for repo, status in zip(repos, exits):
                repo.call.side_effect = [(1, b'', b'')]*4 + [(status, b'', b'')]
                repo.normalize.side_effect = tuple
            row = dict(scenario='transfer.disconnect')
            with patch.object(run, 'paired_states', return_value=({}, {})):
                result, _ = run.run_steps(self.directory.parent, repos, 'fori', lambda r: steps, row)
            self.assertEqual(row['disconnect_exits'], exits)
            self.assertEqual(result, expected)

    def test_push_exits_recorded_even_when_statuses_differ(self):
        for name in ('push.child-sign-only', 'push.child-cap-sign-veto', 'push.child-track-move',
                     'push.flush-ssh', 'send-pack.flush-exit', 'push.group-includes-mixed', 'push.group-sign-only',
                     'push.group-unrelated', 'push.lease-source-tag', 'push.lease-series-revoke', 'push.lease-other',
                     'push.includes-missing', 'push.atomic-demand-live', 'push.atomic-skip-required', 'push.atomic-new',
                     'push.atomic-last-reset', 'push.atomic-urls-middle', 'push.tracking-hook-dry',
                     'send-pack.tracking-hook-stale', 'push.tracking-other'):
            repos = [Mock(git='git'), Mock(git='git')]
            for repo, status in zip(repos, (1, 128)):
                repo.call.return_value = (status, b'', b'')
                repo.normalize.side_effect = tuple
            row = dict(scenario=name)
            with patch.object(run, 'paired_states', return_value=({}, {})):
                result, _ = run.run_steps(self.directory.parent, repos, 'fori', lambda r: [(('push',), b'')], row)
            self.assertEqual(result, 'different')
            self.assertEqual(row.get('includes_exits'), [[1, 128]] if name == 'push.includes-missing' else None)
            destination = name in ('push.atomic-last-reset', 'push.atomic-urls-middle', 'push.tracking-hook-dry',
                                   'send-pack.tracking-hook-stale')
            self.assertEqual(row.get('destination_exits'), [1, 128] if destination else None)
            atomic = name in ('push.atomic-demand-live', 'push.atomic-skip-required')
            self.assertEqual(row.get('atomic_push_exits'), [1, 128] if atomic else None)
            child = name in ('push.child-sign-only', 'push.child-cap-sign-veto')
            self.assertEqual(row.get('child_push_exits'), [1, 128] if child else None)
            self.assertEqual(row.get('flush_exits'), [1, 128] if '.flush-' in name else None)
            lease = name in ('push.lease-source-tag', 'push.lease-series-revoke')
            self.assertEqual(row.get('lease_exits'), [1, 128] if lease else None)
            grouped = name in ('push.group-includes-mixed', 'push.group-sign-only')
            self.assertEqual(row.get('group_push_exits'), [1, 128] if grouped else None)

    def usage_rows(self):
        rows = []
        for i, (name, (sizes, fatal)) in enumerate(checks.USAGE_PLAN.items(), 1):
            entries = []
            for number, size in enumerate(sizes, 1):
                if size:
                    output = dict(exit=129, stdout_bytes=0, stderr_bytes=size, stderr_sha256='b'*64)
                else:
                    output = dict(exit=128 if number in fatal else 0)
                entries.append(dict(step=number, upstream=output, candidate=output.copy()))
            rows.append(dict(scenario=name, kind=KIND, steps=len(sizes), result='equal', diff_usage=entries,
                             timing=dict(workers=1, start_ns=i, elapsed_ns=1), fsck=deepcopy(self.row['fsck'])))
        return rows

    def test_strict_usage_is_independent_of_hg_and_ordinary_wording(self):
        rows = self.usage_rows()
        with patch.dict(checks.results.cases, dict.fromkeys(checks.USAGE_PLAN)):
            self.save(extra=rows)
            self.audit(require_usage=True, require_hg=True)
            self.assertIn('patches.stream-binary: 7 exact steps', self.output.getvalue())
            rows[0]['result'] = 'equal, other wording'
            self.save(extra=rows)
            self.audit()
            with self.assertRaisesRegex(ValueError, 'exact steps'):
                self.audit(require_usage=True)
            rows[0]['diff_usage'][0]['candidate']['stderr_bytes'] = 231
            self.save(extra=rows)
            with self.assertRaisesRegex(ValueError, 'step 1: .*1755 stderr bytes; got 0 and 231 bytes'):
                self.audit(require_usage=True)
            rows[0]['result'] = 'equal'
            del rows[0]['diff_usage']
            self.save(extra=rows)
            with self.assertRaisesRegex(ValueError, 'diff receipts'):
                self.audit(require_usage=True)
        with self.assertRaisesRegex(ValueError, 'comparison job'):
            checks.audit(self.directory, HEAD, ARM, require_usage=True)

    def test_require_every_diff_usage_receipt_in_its_assigned_slot(self):
        rows = self.usage_rows()
        for i, row in enumerate(rows):
            with self.assertRaises(ValueError):
                checks.diff_usage(rows[:i] + rows[i+1:])
            for change in (dict(steps=row['steps']-1), dict(result='not supported'),
                           dict(fsck={side: dict(exit=1) for side in ('upstream', 'candidate')})):
                with self.assertRaises(ValueError):
                    checks.diff_usage(rows[:i] + [row | change] + rows[i+1:])
            entries = row['diff_usage']
            for j, entry in enumerate(entries):
                wrong = entry | dict(candidate=entry['candidate'] | dict(exit=1))
                for replacement in ([], [entry, entry], [entry | dict(step=True)], [wrong], [entries[j-1]]):
                    bad = row | dict(diff_usage=entries[:j] + replacement + entries[j+1:])
                    with self.assertRaises(ValueError):
                        checks.diff_usage(rows[:i] + [bad] + rows[i+1:])

    def test_usage_rejects_matching_truncations_and_one_sided_changes(self):
        for sides in [('candidate',), ('upstream',), ('upstream', 'candidate')]:
            for change in (dict(stderr_bytes=231), dict(stderr_sha256='bad'), dict(stdout_bytes=1),
                           dict(exit=128), dict(exit=129.0), dict(stdout_bytes=False)):
                rows = self.usage_rows()
                for side in sides:
                    rows[0]['diff_usage'][0][side].update(change)
                with self.subTest(sides=sides, change=change), self.assertRaisesRegex(ValueError, 'step 1'):
                    checks.diff_usage(rows)

    def test_usage_is_measured_before_normalization_even_on_one_sided_exit(self):
        for git, native in [(129, 129), (129, 128), (128, 129), (128, 128)]:
            repos = [Mock(git='git'), Mock(git='git')]
            for repo, status, err in zip(repos, (git, native), (b'usage: full\n', b'usage: full')):
                repo.call.return_value = (status, b'', err)
                repo.normalize.side_effect = lambda out: (*out[:2], out[2].strip())
            row = dict(scenario='patches.stream-binary')
            with patch.object(run, 'paired_states', return_value=({}, {})):
                result, _ = run.run_steps(self.directory.parent, repos, 'fori',
                                          lambda r: [(('diff-tree', '--stdin'), b'')], row)
            self.assertEqual(result, 'equal' if git == native else 'different')
            entry, = row['diff_usage']
            self.assertEqual(entry['step'], 1)
            for side, status, data in [('upstream', git, b'usage: full\n'), ('candidate', native, b'usage: full')]:
                if status == 129:
                    self.assertEqual(entry[side], dict(exit=status, stdout_bytes=0, stderr_bytes=len(data),
                                                       stderr_sha256=sha256(data).hexdigest()))
                else:
                    self.assertEqual(entry[side], dict(exit=status))

    def test_usage_plan_distinguishes_errors_from_successes_and_fatal_exits(self):
        expected = {
            'patches.stream-render-errors': (12, [], []),
            'patches.stream-binary': (7, [1, 3, 4, 5, 6, 7], []),
            'patches.pair-arguments': (12, [11], [10]),
            'patches.plumbing-usage': (26, [6, 18, 26], []),
            'patches.plumbing-revisions': (25, [7, 8, 9, 13, 14, 15, 23, 24, 25], [11, 12, 21, 22]),
        }
        for row in self.usage_rows():
            steps, success, fatal = expected[row['scenario']]
            self.assertEqual(len(row['diff_usage']), steps)
            for status, numbers in ((0, success), (128, fatal)):
                self.assertEqual([e['step'] for e in row['diff_usage'] if e['upstream']['exit'] == status], numbers)

    def test_same_length_is_not_byte_equality(self):
        rows = self.usage_rows()
        self.assertEqual(set(run.DIFF_USAGE_CASES), set(checks.USAGE_PLAN))
        self.assertEqual(sum(r['steps'] for r in rows), 82)
        count = 0
        for row in rows:
            for entry in row['diff_usage']:
                if entry['candidate']['exit'] == 129:
                    count += 1
                    with patch.dict(entry['candidate'], stderr_sha256='a'*64), self.assertRaisesRegex(
                            ValueError, 'stderr bytes differ'):
                        checks.diff_usage(rows)
        self.assertEqual(count, 58)

    def test_wrong_revision_attempt_assignment_or_digest(self):
        for change in (dict(head_sha='c' * 40), dict(run_attempt=2), dict(run_id=75), dict(runner_id=0),
                       dict(head_branch='main'), dict(workflow_name='other'), dict(conclusion='cancelled'),
                       dict(name='ci / self-comparison (sha1-files)')):
            with patch.dict(self.job, change):
                self.save()
                with self.assertRaises(ValueError):
                    self.audit()
        for change in (dict(id=77), dict(head_sha='d' * 40), dict(head_branch='fori-ci/check-other')):
            with patch.dict(self.artifact['workflow_run'], change):
                self.save()
                with self.assertRaises(ValueError):
                    self.audit()
        for key in ('jobs', 'artifacts'):
            self.save(duplicate=key)
            with self.assertRaises(ValueError):
                self.audit()
        path = self.save()
        path.write_bytes(path.read_bytes() + b'changed')
        with self.assertRaisesRegex(ValueError, 'digest mismatch'):
            self.audit()

    def test_read_the_verified_file_even_if_the_cache_is_replaced(self):
        path = self.save()
        read = checks.results.load_zip

        def replace(stream):
            fresh = path.with_suffix('.tmp')
            fresh.write_bytes(b'unverified replacement')
            fresh.replace(path)
            return read(stream)

        with patch.object(checks.results, 'load_zip', side_effect=replace):
            self.audit()
        with self.assertRaisesRegex(ValueError, 'digest mismatch'):
            self.audit()

    def test_every_phase_must_run_in_order(self):
        for name in self.steps:
            self.save(skipped=name)
            with self.assertRaises(ValueError):
                self.audit()
        self.steps.reverse()
        self.save()
        with self.assertRaises(ValueError):
            self.audit()

    def test_self_must_use_the_oracle(self):
        self.job['name'] = 'ci / self-comparison (sha1-files)'
        self.artifact['name'] = 'upstream-self-sha1-files'
        self.save()
        with self.assertRaises(ValueError):
            checks.audit(self.directory, HEAD, 'self', KIND)
        self.steps = ["Run FORI=\"$FORI_GIT\" bash crates/fori/ci/compare.sh run 'sha1-files'", UPLOAD]
        self.save()
        checks.audit(self.directory, HEAD, 'self', KIND)
        self.row['result'] = 'not supported'
        self.save()
        with self.assertRaisesRegex(ValueError, 'Git self-comparison'):
            checks.audit(self.directory, HEAD, 'self', KIND)

    def main_job(self, kind):
        name, owner, steps = checks.assignment(ARM, kind)
        self.job.update(workflow_name='fori', head_branch='main', name=owner.removeprefix('ci / '))
        self.artifact['name'] = name
        self.artifact['workflow_run']['head_branch'] = 'main'
        self.steps = [*steps, UPLOAD]
        self.save()

    def test_direct_main_requires_explicit_workflow_branch_and_job(self):
        self.main_job(KIND)
        self.audit(main=True)
        with self.assertRaisesRegex(ValueError, 'wrong workflow'):
            self.audit()
        for changes in (dict(workflow_name='fori branch'), dict(head_branch='fori-ci/check'),
                        dict(run_attempt=2), dict(name='ci / ' + self.job['name'])):
            with patch.dict(self.job, changes):
                self.save()
                with self.assertRaises(ValueError):
                    self.audit(main=True)
        self.artifact['workflow_run']['head_branch'] = 'fori-ci/check'
        self.save()
        with self.assertRaisesRegex(ValueError, 'wrong artifact run'):
            self.audit(main=True)
        for platform, paired in [(ARM, True), ('self', False)]:
            with self.assertRaisesRegex(ValueError, 'no Git self-comparison'):
                checks.audit(self.directory, HEAD, platform, KIND, main=True, against_self=paired)

    def test_main_overlap_failure_keeps_damage_review_independent(self):
        self.main_job(None)
        self.job['steps'][-2]['conclusion'] = self.job['conclusion'] = 'failure'
        (self.directory / 'jobs.json').write_text(json.dumps(dict(total_count=1, jobs=[self.job])))
        with patch.object(checks.overlap_results, 'audit', side_effect=AssertionError('writer failed')) as writer, \
                patch.object(checks.damage_results, 'audit') as damage:
            with self.assertRaisesRegex(AssertionError, 'writer failed'):
                checks.audit(self.directory, HEAD, ARM, main=True)
            damage.assert_called_once_with(writer.call_args.args[0])
            damage.side_effect = ValueError('missing seed')
            with self.assertRaisesRegex(AssertionError, 'writer failed; damage: missing seed'):
                checks.audit(self.directory, HEAD, ARM, main=True)
            writer.side_effect = damage.side_effect = None
            with self.assertRaisesRegex(ValueError, 'failed job despite clean archive'):
                checks.audit(self.directory, HEAD, ARM, main=True)
        self.assertIn('overlap-ubuntu-24.04-arm job conclusion=failure', self.output.getvalue())

    def test_helper_times_require_two_completed_linux_steps_and_verified_archive(self):
        self.main_job(None)
        self.job.update(started_at='2026-12-30T23:45:00Z', completed_at='2026-12-31T00:30:00Z')
        first = dict(name='Check helper options, reference bytes and branch selection', conclusion='success',
                     started_at='2026-12-30T23:59:59Z', completed_at='2026-12-31T00:03:10Z')
        second = dict(name='Check helper HEAD selection and export options', conclusion='success',
                      started_at='2026-12-31T00:03:10Z', completed_at='2026-12-31T00:11:12Z')
        def review(steps):
            job = self.job | dict(steps=self.job['steps'][:1] + steps + self.job['steps'][1:])
            (self.directory / 'jobs.json').write_text(json.dumps(dict(total_count=1, jobs=[job])))
            checks.audit(self.directory, HEAD, ARM, main=True, require_helper_times=True)

        with patch.object(checks.overlap_results, 'audit'), patch.object(checks.damage_results, 'audit'):
            review([first, second])
            self.assertIn('191/600s, HEAD through export 482/600s', self.output.getvalue())
            for steps in ([first], [second], [second, first], [first, first, second],
                          [first | dict(conclusion='skipped'), second], [first, second | dict(conclusion='failure')],
                          [first | dict(started_at='2026-12-30T23:44:59Z'), second],
                          [first, second | dict(started_at='2026-12-31T00:03:09Z')],
                          [first, second | dict(completed_at='2026-12-31T00:30:01Z')],
                          [first, second | dict(completed_at=second['started_at'])]):
                with self.assertRaises(ValueError):
                    review(steps)
            (self.directory / (self.artifact['name'] + '.zip')).write_bytes(b'not the archive')
            with self.assertRaisesRegex(ValueError, 'digest mismatch'):
                review([first, second])
        self.assertEqual(self.output.getvalue().count('Linux helper steps:'), 1)
        for platform, kind in [('macos-26', None), ('self', KIND), (ARM, KIND)]:
            with self.assertRaisesRegex(ValueError, 'Linux overlap'):
                checks.audit(self.directory, HEAD, platform, kind, require_helper_times=True)

    def test_failed_overlap_is_diagnosed_but_cannot_pass(self):
        name, owner, steps = checks.assignment(ARM, None)
        self.job.update(name=owner, conclusion='failure')
        self.artifact['name'] = name
        self.steps = [*steps, UPLOAD]
        self.save()
        self.job['steps'][-2]['conclusion'] = 'failure'
        (self.directory / 'jobs.json').write_text(json.dumps(dict(total_count=1, jobs=[self.job])))
        with self.assertRaisesRegex(AssertionError, 'names-pairs.txt'):
            checks.audit(self.directory, HEAD, ARM)
        self.assertIn('job=12 artifact=34 overlap-ubuntu-24.04-arm job conclusion=failure', self.output.getvalue())
        with patch.object(checks.overlap_results, 'audit'), patch.object(checks.damage_results, 'audit'):
            with self.assertRaisesRegex(ValueError, 'failed job despite clean archive'):
                checks.audit(self.directory, HEAD, ARM)

    def test_overlap_runner_is_bound_to_the_job(self):
        self.job['name'] = 'ci / overlap (macos-26)'
        self.artifact['name'] = 'overlap-macos-26'
        self.steps = ['Check release clients and overlap output paths',
                      'Verify overlap schedules and transport checkpoints', UPLOAD]
        self.save()
        with patch.object(checks.overlap_results, 'audit'):
            with self.assertRaisesRegex(AssertionError, 'damaged.txt'):
                checks.audit(self.directory, HEAD, 'macos-26')
        with patch.object(checks.overlap_results, 'audit') as review, patch.object(checks.damage_results, 'audit') as damage:
            checks.audit(self.directory, HEAD, 'macos-26')
            damage.assert_called_once_with(review.call_args.args[0])
            self.assertEqual(review.call_args.args[1], 'macOS')
            with self.assertRaises(ValueError):
                checks.audit(self.directory, HEAD, ARM)
            review.assert_called_once()
            self.assertEqual(review.call_args.kwargs, {'require_folded': False, 'require_publication': None,
                                                       'require_replacement': False})
            for level in ('recovery', 'locks'):
                checks.audit(self.directory, HEAD, 'macos-26', require_folded=True, require_publication=level,
                             require_replacement=True)
                self.assertEqual(review.call_args.kwargs, {'require_folded': True, 'require_publication': level,
                                                           'require_replacement': True})
            with self.assertRaisesRegex(ValueError, 'requires an overlap job'):
                checks.audit(self.directory, HEAD, 'macos-26', 'sha1-files', require_replacement=True)
            with self.assertRaisesRegex(ValueError, 'requires an overlap job'):
                checks.audit(self.directory, HEAD, 'macos-26', 'sha1-files', require_publication='locks')
            with self.assertRaisesRegex(ValueError, 'requires an overlap job'):
                checks.audit(self.directory, HEAD, 'macos-26', 'sha1-files', require_folded=True)
        with self.assertRaisesRegex(AssertionError, 'overlap.txt'):
            checks.audit(self.directory, HEAD, 'macos-26')
