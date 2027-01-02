from contextlib import redirect_stdout
from io import BytesIO, StringIO
from itertools import combinations
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
from textwrap import dedent
import unittest

from unittest.mock import patch
from zipfile import ZipFile

from io_assignments import VOLUME_CHECKS, assignments
from mixed_jobs import KINDS, MAC_IO_SECONDS, SEQUENCE_COST, mac_io_pairs, native_shards, plan, series, series_order
from replay_effects import replay as replay_effects, trials as effect_trials
from replay_arm_io import replay as replay_arm_io
from replay_io import replay as replay_io
from test_durability_results import sample as durability_sample
from replay_series import replay, timings


def workflow_outputs(event, part, ref, x64, *, kinds='', systems=''):
    with tempfile.TemporaryDirectory() as tmp:
        output = Path(tmp) / 'outputs'
        env = dict(os.environ, GITHUB_OUTPUT=str(output), GITHUB_EVENT_NAME=event, GITHUB_REF_NAME=ref,
                   FORI_LINUX_X64='configured' if x64 else '', PART=part, KINDS=kinds, SYSTEMS=systems, SEEDS='170')
        subprocess.run([sys.executable, '-B', Path(__file__).with_name('mixed_jobs.py')],
                       env=env, check=True, stdout=subprocess.DEVNULL)
        matrices = {}
        for line in output.read_text().splitlines():
            name, matrix = line.split('=', 1)
            matrices[name] = json.loads(matrix)
        return matrices


class EffectsReplay(unittest.TestCase):
    @staticmethod
    def log(names):
        lines = ['  WRITERS: ' + ' '.join(names)]
        total = 0
        for name in names:
            labels = [name + ' ' + kind for kind in KINDS] if name == 'refs-migrate' else [name]
            for label in labels:
                lines.extend([f'{label} baseline ok 2 sites', f'{label}: 2/2 recovered in 0.1s'])
                total += 2
        lines.append(f'writers {len(names)} planned {total} recovered {total} failures 0')
        return ''.join(f'2026-01-01T00:00:00Z {line}\n' for line in lines)

    def test_migration_requires_all_formats_baselines_and_matching_totals(self):
        names = ['refs-migrate']
        log = self.log(names)
        self.assertEqual(set(effect_trials(log, names)), {'refs-migrate ' + kind for kind in KINDS})
        for old, new in [('sha1-files', 'sha256-files'), ('baseline ok 2', 'baseline ok 0'),
                         ('2/2', '2/3'), ('2/2', '3/2'), ('2/2', '1/2'), ('planned 8', 'planned 7'),
                         ('WRITERS:', 'WRITERS: extra'), ('recovered in', 'fixture only in')]:
            with self.subTest(old=old, new=new), self.assertRaises(ValueError):
                effect_trials(log.replace(old, new, 1), names)
        with self.assertRaises(ValueError):
            effect_trials(log + log, names)

    def test_replay_both_layouts_and_keep_misses_red(self):
        from writers import WRITERS

        with tempfile.TemporaryDirectory() as tmp, redirect_stdout(StringIO()) as output:
            root = Path(tmp)
            for count in (8, 2):
                jobs = []
                for i in range(count):
                    job = dict(id=i, run_id=1, run_attempt=1, runner_id=10+i, name=f'writer sites {i}',
                               conclusion='success', started_at='2026-01-01T01:00:00Z',
                               completed_at='2026-01-01T01:01:00Z')
                    jobs.append(job)
                    names = WRITERS[i::8]
                    if count == 2:
                        names = ['refs-migrate'] if i else [w for w in WRITERS if w != 'refs-migrate']
                    (root / f'{i}.log').write_text(self.log(names))
                snapshot = root / 'jobs.json'
                snapshot.write_text(json.dumps(dict(total_count=count, jobs=jobs)))
                self.assertEqual(replay_effects(root), 0)
                self.assertIn(f'observed consumers: {count} jobs', output.getvalue())
                self.assertIn('modeled consumers: 2 jobs', output.getvalue())
            for change, error in [({'id': 0}, 'duplicate'), ({'completed_at': None}, 'incomplete'),
                                  ({'started_at': '2026-01-01T01:02:00Z'}, 'durations'),
                                  ({'run_attempt': 2}, 'one attempt')]:
                snapshot.write_text(json.dumps(dict(total_count=2, jobs=[jobs[0], dict(jobs[1], **change)])))
                with self.assertRaisesRegex(ValueError, error):
                    replay_effects(root)
            snapshot.write_text(json.dumps(dict(total_count=2, jobs=jobs)))
            log = root / '1.log'
            miss = log.read_text().replace('2/2', '1/2', 1)
            log.write_text(miss.replace('recovered 8 failures 0', 'recovered 7 failures 1'))
            self.assertEqual(replay_effects(root), 1)
            self.assertIn('review: refs-migrate', output.getvalue())


class SeriesScheduling(unittest.TestCase):
    def test_priority_does_not_change_seed_membership(self):
        for start in (0, 60, 120, 180, 53):
            for count in range(1, 61):
                self.assertEqual(sorted(series_order(start, count)), list(range(start, start + count)))
        costs = dict.fromkeys(range(60), 1)
        costs[54] = 20
        self.assertEqual(replay(costs), (34, 20))

    def test_failure_does_not_skip_later_seeds_or_interleave_logs(self):
        command = [sys.executable, '-c', '''
import sys
seed = int(sys.argv[2])
assert sys.argv[1:] == ['--seed', str(seed), '--count', '1', '--steps', '100']
print(f'result {seed}')
print(f'detail {seed}', file=sys.stderr)
raise SystemExit(3 if seed == 54 else 0)
''']
        with tempfile.TemporaryDirectory() as tmp, patch('mixed_jobs.LANES', 2):
            previous = Path.cwd()
            try:
                os.chdir(tmp)
                out = StringIO()
                with redirect_stdout(out):
                    self.assertEqual(series(command, 52, 5), 1)
                    self.assertEqual(series(command, 120, 1), 0)
                results = [line for line in out.getvalue().splitlines() if line.startswith('result ')]
                self.assertEqual(results, [f'result {n}' for n in (52, 53, 54, 55, 56, 120)])
                for n in (52, 53, 54, 55, 56, 120):
                    self.assertIn(f'detail {n}', Path(f'series-{n}.log').read_text())
                self.assertIn('series-54.log: exit 3,', out.getvalue())
            finally:
                os.chdir(previous)

    def test_replay_requires_unique_results_and_complete_failure_evidence(self):
        log = ('sha1-files 8 refused {} equal\n'
               'series sha1-files seed 8: 100 steps in 2.50s\n'
               'sha1-files 9 refused {} (4, "state", "changed")\n'
               'series sha1-files seed 9: 4 steps in 0.50s\n'
               'reducing gc step 4 (state); checkpoint: mixed-failures/sha1-files-9.json\n'
               'reduced 4 to 2 steps in 8.00s; replay with --replay mixed-failures/sha1-files-9.json\n')
        members = ['8.full.refs.jsonl.gz', '9.full.refs.jsonl.gz', '9.json', '9.full.json', '9.refs.jsonl.gz']

        def audit(text, files):
            with ZipFile(BytesIO(), 'w') as archive:
                archive.writestr('run.log', text)
                for name in files:
                    archive.writestr('mixed-failures/sha1-files-' + name, 'fixture')
                return timings(archive, 'sha1-files', 8, 2)

        self.assertEqual(audit(log, members), ({8: 2.5, 9: 8.5}, 1))
        for item in members:
            with self.subTest(missing=item), self.assertRaises(ValueError):
                audit(log, [m for m in members if m != item])
        for broken in (log + log, log.replace('seed 9', 'seed 8'), log.split('reduced')[0],
                       log.replace('equal', '(100, "state", "changed")'),
                       log.replace('sha1-files', 'sha256-files'), log.replace('100 steps', '99 steps')):
            with self.assertRaises(ValueError):
                audit(broken, members)


class RaceSeeds(unittest.TestCase):
    workflow = (Path(__file__).resolve().parents[4] / '.github/workflows/fori-mixed.yml').read_text()
    steps = workflow.split('steps: &race-steps\n', 1)[1].split('\n  races-arm:', 1)[0]

    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix='race seeds ')
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.output = self.root / 'outputs'
        self.env = dict(os.environ, FORI_GIT='pinned Git', FORI='release client', SUITE=str(self.root),
                        GITHUB_OUTPUT=str(self.output))
        (self.root / 'concurrent_mixed.py').write_text('''from pathlib import Path
import os
import sys

args = sys.argv[1:]
assert args[:6] == ['--upstream', 'pinned Git', '--fori', 'release client', '--kind', 'sha256-reftable']
if '--controls' in args:
    assert args[6:] == ['--log', 'receipts.jsonl', '--controls']
    sys.exit(int(os.environ['FAIL'] == 'controls'))
seed = args[7]
assert seed in ('2001', '2002')
assert args[6:] == (['--seed', seed] + (['--pack-race'] if seed == '2002' else []) +
                    ['--log', seed + '/receipts.jsonl', '--seconds', '600'])
with Path(seed, 'receipts.jsonl').open('x') as out:
    print(seed, file=out)
print('trial', seed)
sys.exit(int(os.environ['FAIL'] == seed))
''')
        (self.root / 'test_mixed_receipts.py').write_text('')
        (self.root / 'mixed_receipts.py').write_text('''from pathlib import Path
import os
import sys

seed, kind, number = sys.argv[1:]
assert seed == number and kind == 'sha256-reftable'
assert Path(seed, 'receipts.jsonl').read_text().strip() == number
sys.exit(int(os.environ['FAIL'] == 'check-' + seed))
''')

    def step(self, title, fail='', success=True):
        block = self.steps.split('name: ' + title + '\n', 1)[1].split('\n      - ', 1)[0]
        script = dedent(block.split('run: |\n', 1)[1])
        self.assertNotIn('${{', script)
        result = subprocess.run(['bash', '-eo', 'pipefail', '-c', script], cwd=self.root,
                                env=dict(self.env, KIND='sha256-reftable', FAIL=fail), capture_output=True)
        self.assertEqual(result.returncode == 0, success, result.stderr)

    def test_plan_values_are_step_inputs_not_shell_source(self):
        self.assertIn('env: &trial-kind\n          KIND: ${{ matrix.kind }}', self.steps)
        self.assertEqual(self.steps.count('env: *trial-kind'), 2)
        self.assertIn('env: *trial-kind\n        run: bash crates/fori/ci/mixed_trial.sh kills "$KIND"', self.workflow)
        series = self.workflow.split('name: Trial series-', 1)[1].split('      - ', 1)[0]
        for field in ('kind', 'seed', 'count'):
            self.assertIn(field.upper() + ': ${{ matrix.' + field + ' }}', series)
        self.assertIn('run: bash crates/fori/ci/mixed_trial.sh series "$KIND" "$SEED" "$COUNT"', series)

    def test_setup_precedes_optional_stash_and_controls_gate_both_seeds(self):
        order = ['&restore-writers', '&trace', 'id: prepared', 'name: stopped-tools-', '--stopped-stash',
                 'id: race_controls', '--controls', 'Trial concurrent seed 2002', 'Publish concurrent seed 2002',
                 'Trial concurrent seed 2001', 'Publish concurrent seed 2001']
        positions = [self.steps.index(text) for text in order]
        self.assertEqual(positions, sorted(positions))
        controls, rest = self.steps.split('id: race_controls', 1)[1].split('Trial concurrent seed 2002', 1)
        self.assertIn("if: ${{ !cancelled() && steps.prepared.outcome == 'success' }}", controls)
        packed, ordinary = rest.split('Trial concurrent seed 2001', 1)
        self.assertNotIn('if:', packed.split('shell: bash', 1)[0])
        self.assertIn("- if: ${{ !cancelled() }}\n        name: Publish concurrent seed 2002", packed)
        self.assertIn("- if: ${{ !cancelled() && hashFiles('2001/run.log') != '' }}\n"
                      "        name: Publish concurrent seed 2001", ordinary)
        self.assertIn("if: ${{ !cancelled() && steps.race_controls.outcome == 'success' }}", ordinary)
        self.assertNotIn('continue-on-error', self.steps)
        self.assertEqual(self.steps.count('timeout-minutes: 25'), 2)
        self.assertEqual(self.workflow.count('steps: *race-steps'), 2)
        for section, output, seed in [(packed, 'packed', 2002), (ordinary, 'ordinary', 2001)]:
            self.assertIn('path: ${{ steps.prepared.outputs.' + output + ' }}', section)
            self.assertIn('if-no-files-found: error', section)
            self.assertIn('name: concurrent-${{ matrix.os }}-${{ matrix.kind }}-seed-' + str(seed), section)

    def test_packed_failure_is_red_and_ordinary_uses_its_own_receipts(self):
        self.step('Reserve fresh race evidence directories')
        self.assertEqual(self.output.read_text(), 'packed=2002/\nordinary=2001/\n')
        self.step('Check shared race controls')
        self.step('Trial concurrent seed 2002', '2002', success=False)
        self.step('Trial concurrent seed 2001')
        for seed in ('2002', '2001'):
            self.assertEqual((self.root / seed / 'run.log').read_text(), f'trial {seed}\n')
            self.assertEqual((self.root / seed / 'receipts.jsonl').read_text(), f'{seed}\n')

    def test_receipt_failure_stays_with_its_seed(self):
        for seed in ('2002', '2001'):
            self.assertIn(f'"$SUITE/mixed_receipts.py" {seed} "$KIND" {seed}', self.steps)
        self.step('Reserve fresh race evidence directories')
        self.step('Check shared race controls')
        self.step('Trial concurrent seed 2002', 'check-2002', success=False)
        self.step('Trial concurrent seed 2001', 'check-2002')
        self.assertEqual((self.root / '2001/run.log').read_text(), 'trial 2001\n')

    def test_failed_controls_and_failed_second_trial_are_not_masked(self):
        self.step('Reserve fresh race evidence directories')
        self.step('Check shared race controls', 'controls', success=False)
        self.assertFalse((self.root / '2001/run.log').exists())
        self.step('Check shared race controls')
        self.step('Trial concurrent seed 2002')
        self.step('Trial concurrent seed 2001', '2001', success=False)
        self.assertEqual((self.root / '2001/run.log').read_text(), 'trial 2001\n')

    def test_stale_evidence_and_directory_links_never_supply_upload_paths(self):
        outside = self.root / 'other'
        outside.mkdir()
        marker = outside / 'run.log'
        marker.write_text('old')
        for seed in ('2001', '2002'):
            for link in (True, False):
                with self.subTest(seed=seed, link=link):
                    path = self.root / seed
                    if link:
                        path.symlink_to(outside, target_is_directory=True)
                    else:
                        path.mkdir()
                    self.step('Reserve fresh race evidence directories', success=False)
                    self.assertFalse(self.output.exists())
                    self.assertEqual(marker.read_text(), 'old')
                    for folder in (self.root / '2001', self.root / '2002'):
                        if folder.is_symlink():
                            folder.unlink()
                        elif folder.exists():
                            folder.rmdir()


class StoppedClients(unittest.TestCase):
    workflow = (Path(__file__).resolve().parents[4] / '.github/workflows/fori-mixed.yml').read_text()

    def test_kills_never_wait_for_the_optional_linux_build(self):
        regular = self.workflow.split('steps: &writer-build', 1)[1].split('  writer-arm-tools:', 1)[0]
        self.assertNotIn('dynamic:', regular)
        self.assertIn('transfer.sh pack writers.tar fori', regular)
        for arch in ('arm', 'x64'):
            tools = self.workflow.split(f'\n  stopped-{arch}-tools:', 1)[1].split('    timeout-minutes:', 1)[0]
            self.assertIn(f"if: contains(needs.plan.outputs.races_{arch}, 'sha256-reftable')", tools)
            self.assertIn(f'runs-on: *{arch}', tools)
            name = 'races' if arch == 'x64' else 'races-arm'
            race = self.workflow.split(f'\n  {name}:', 1)[1].split('    name:', 1)[0]
            self.assertIn(f'needs: [plan, writer-{arch}-tools, stopped-{arch}-tools]', race)
            self.assertIn(f"!cancelled() && needs.plan.result == 'success' && needs.writer-{arch}-tools.result "
                          f"== 'success' && needs.plan.outputs.races_{arch} != ''", race)
            name = 'kills' if arch == 'x64' else 'kills-arm'
            kill = self.workflow.split(f'\n  {name}:', 1)[1].split('    name:', 1)[0]
            self.assertIn(f'needs: [plan, writer-{arch}-tools]\n', kill)
        self.assertNotIn('stopped-macos-tools', self.workflow)
        self.assertIn("if: runner.os == 'Linux' && matrix.kind == 'sha256-reftable'", self.workflow)
        self.assertEqual(self.workflow.count('name: stopped-tools-${{ runner.os }}-${{ runner.arch }}'), 2)
        self.assertIn('mode: interpose', self.workflow.split('steps: &stopped-build', 1)[1].split('  races:', 1)[0])

    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix='race clients ')
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.release = self.root / 'fori-work/fori'
        self.dynamic = self.root / 'crates/fori/target-dynamic/native/release/fori'
        helper = self.root / 'crates/fori/ci/archive.sh'
        helper.parent.mkdir(parents=True)
        shutil.copy(Path(__file__).resolve().parents[2] / 'ci/archive.sh', helper)
        self.output = self.root / 'producer-output'
        for path, content in ((self.release, 'release'), (self.dynamic, 'dynamic'),
                              (self.root / 'rustc', '#!/bin/sh\necho host: native\n')):
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(content)
            path.chmod(0o755)
        (self.root / 'concurrent_mixed.py').write_text('''from pathlib import Path
import os
import sys

args = sys.argv[1:]
assert args[:5] == ['--stopped-stash', '--kind', 'sha256-reftable', '--upstream', 'pinned Git']
assert args[5] == '--fori' and args[7:] == ['--log', '2002/stopped.jsonl']
assert Path(os.environ['FORI']).read_text() == 'release'
Path(args[-1]).write_text(Path(args[6]).read_text())
''')
        build = self.workflow.split('steps: &stopped-build', 1)[1].split('      - uses: actions/upload', 1)[0]
        self.pack = build.split('        run: |\n', 1)[1]
        race = self.workflow.split("      - if: matrix.kind == 'sha256-reftable'\n", 1)[1]
        self.probe = race.split('        run: |\n', 1)[1].split('      - id: race_controls', 1)[0]
        self.log = self.root / '2002/stopped.jsonl'
        self.log.parent.mkdir()

    def step(self, script, client, *, system='Linux', success=True):
        digest = self.output.read_text().removeprefix('client=').strip() if self.output.exists() else ''
        env = dict(os.environ, HOME=str(self.root), FORI=str(client), FORI_GIT='pinned Git',
                   GITHUB_OUTPUT=str(self.output), FORI_CLIENT_SHA256=digest,
                   PATH=str(self.root) + os.pathsep + os.environ['PATH'], RUNNER_OS=system, SUITE=str(self.root))
        result = subprocess.run(['bash', '-eo', 'pipefail', '-c', script], cwd=self.root, env=env,
                                capture_output=True)
        self.assertEqual(result.returncode == 0, success, result.stderr)

    def test_linux_probe_uses_only_the_dynamic_archive_and_never_exports_it(self):
        self.step(self.pack, self.dynamic)
        members = subprocess.check_output(['tar', '-tf', 'stopped.tar'], cwd=self.root, text=True)
        self.assertEqual(members.splitlines(), ['fori'])
        self.dynamic.unlink()
        self.step(self.probe, self.release)
        self.assertEqual(self.log.read_text(), 'dynamic')
        self.assertEqual(self.release.read_text(), 'release')
        self.assertNotIn('GITHUB_ENV', self.probe)
        self.log.unlink()
        self.step(self.probe, self.release, success=False)
        self.assertFalse(self.log.exists())

    def test_no_archive_is_required_on_mac_but_linux_never_falls_back(self):
        self.step(self.probe, self.release, success=False)
        self.assertFalse(self.log.exists())
        self.step(self.probe, self.release, system='macOS')
        self.assertEqual(self.log.read_text(), 'release')

    def test_wrong_producer_or_invalid_executable_cannot_publish(self):
        self.step(self.pack, self.release, success=False)
        self.step(self.pack, self.dynamic, system='macOS', success=False)
        self.dynamic.chmod(0o644)
        self.step(self.pack, self.dynamic, success=False)
        self.dynamic.unlink()
        self.dynamic.symlink_to(self.release)
        self.step(self.pack, self.dynamic, success=False)
        self.assertFalse((self.root / 'stopped.tar').exists())

    def test_stopped_requires_its_own_producer_before_creating_the_restore_directory(self):
        self.step(self.pack, self.dynamic)
        digest = hashlib.sha256((self.root / 'stopped.tar').read_bytes()).hexdigest()
        self.assertEqual(self.output.read_text(), 'client=' + digest + '\n')
        self.output.unlink()
        self.step(self.probe, self.release, success=False)
        self.output.write_text('client=' + digest + '\n')
        fake = self.root / 'fori'
        fake.write_text('other dynamic client')
        fake.chmod(0o755)
        subprocess.run(['tar', '-cf', 'stopped.tar', 'fori'], cwd=self.root, check=True)
        self.step(self.probe, self.release, success=False)
        self.assertFalse((self.root / 'fori-work/stopped').exists())
        self.assertFalse(self.log.exists())
        self.assertEqual(self.release.read_text(), 'release')

    def test_archive_with_symlink_or_non_executable_is_not_used(self):
        fake = self.root / 'fori'
        for link in (True, False):
            if link:
                fake.symlink_to(self.release)
            else:
                fake.write_text('bad')
            subprocess.run(['tar', '-cf', 'stopped.tar', 'fori'], cwd=self.root, check=True)
            # Keep testing the executable guard after a successful hash check.
            digest = hashlib.sha256((self.root / 'stopped.tar').read_bytes()).hexdigest()
            self.output.write_text('client=' + digest + '\n')
            self.step(self.probe, self.release, success=False)
            self.assertFalse(self.log.exists())
            shutil.rmtree(self.root / 'fori-work/stopped')
            fake.unlink()


def io_rows(matrix):
    for row in matrix['include']:
        first = row.copy()
        peer = first.pop('peer', None)
        yield first
        if peer is not None:
            yield peer


class ArmWriterSchedule(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        names = ['io-linux-tools', 'writer errors ubuntu-24.04 volume']
        names.extend(f'writer errors ubuntu-24.04-arm {i}' for i in range(6))
        self.jobs = [dict(id=i, run_id=4, run_attempt=1, head_sha='b' * 40, name=name,
                          status='completed', conclusion='success', runner_id=9, steps=[],
                          started_at=f'2026-01-01T00:{max(0, i-1):02}:00Z',
                          completed_at=f'2026-01-01T00:{max(1, i):02}:00Z')
                     for i, name in enumerate(names)]

    def report(self):
        data = dict(total_count=len(self.jobs), jobs=self.jobs[::-1])
        (self.root / 'jobs.json').write_text(json.dumps(data))
        with redirect_stdout(StringIO()) as output:
            code = replay_arm_io(self.root)
        return code, output.getvalue()

    def test_reuse_only_after_volume_and_preserve_failure(self):
        code, text = self.report()
        self.assertEqual(code, 0)
        self.assertIn('observed Linux tail=360s ARM machine-minutes=6.00', text)
        self.assertIn('direct=180s after-volume=180s serial=360s split=180s', text)
        self.jobs[1].update(completed_at='2026-01-01T00:03:00Z', conclusion='failure',
                            steps=[dict(name='Kernel', conclusion='failure')])
        code, text = self.report()
        self.assertEqual(code, 1)
        self.assertIn('volume-delay=120s', text)
        self.assertIn('serial=360s split=300s', text)
        # A very late volume can make the second queue slower, not faster.
        self.jobs[1]['completed_at'] = '2026-01-01T00:09:00Z'
        self.assertIn('serial=480s split=660s', self.report()[1])

    def test_observed_peak_includes_volume_but_not_touching_endpoints(self):
        self.assertIn('consumer-peak=1', self.report()[1])
        self.jobs[4].update(started_at=self.jobs[2]['started_at'], completed_at=self.jobs[2]['completed_at'])
        self.assertIn('consumer-peak=2', self.report()[1])
        self.jobs[1]['completed_at'] = self.jobs[2]['completed_at']
        with self.assertRaisesRegex(ValueError, 'simultaneous'):
            self.report()

    def test_cannot_time_incomplete_or_interrupted_work(self):
        for change in [dict(runner_id=0), dict(conclusion='failure'), dict(status='queued'),
                       dict(started_at='2026-01-01T00:00:00Z'), dict(run_attempt=2)]:
            with self.subTest(change=change), patch.dict(self.jobs[-1], change), self.assertRaises(ValueError):
                self.report()
        self.jobs.pop()
        with self.assertRaisesRegex(ValueError, 'six ARM'):
            self.report()

    def test_only_second_arm_queue_depends_on_volume_completion_not_success(self):
        workflow = (Path(__file__).resolve().parents[4] / '.github/workflows/fori-mixed.yml').read_text()
        direct, deferred = workflow.split('\n  io:\n', 1)[1].split('\n  io-macos:', 1)[0].split('\n  io-after-volume:')
        self.assertIn('needs: [plan, io-linux-tools]', direct)
        self.assertIn('needs: [plan, io-linux-tools, io-volume]', deferred)
        self.assertIn("!cancelled() && needs.plan.result == 'success' && needs.io-linux-tools.result == 'success' "
                      "&& needs.plan.outputs.io_after_volume != '' }}", deferred)
        self.assertIn('io_after_volume: ${{ steps.plan.outputs.io_after_volume }}', workflow)
        self.assertIn('steps: *io-shard', deferred)
        for block, group in [(direct, 'io_linux'), (deferred, 'io_after_volume')]:
            for line in ('max-parallel: 1', 'fail-fast: false', 'timeout-minutes: 90', 'runs-on: *platform',
                         'matrix: ${{ fromJSON(needs.plan.outputs.' + group + ') }}'):
                self.assertIn(line, block)


class WriterAssignments(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.rows = []
        self.jobs = []
        self.artifacts = []
        for number, os_name, shards in [(400, 'ubuntu-24.04-arm', [4]), (900, 'macos-26', [7, 1]),
                                        (800, 'ubuntu-24.04-arm', [1]), (600, 'ubuntu-24.04', ['volume'])]:
            job = dict(id=number, run_id=2, run_attempt=1, head_sha='a' * 40, runner_id=3,
                       name=f'writer errors {os_name} ' + ' and '.join(map(str, shards)),
                       status='completed', conclusion='success', steps=[])
            self.jobs.append(job)
            for shard in shards:
                self.rows.append(dict(os=os_name, shard=shard))
                name = f'writer-errors-{os_name}-{shard}'
                if shard == 'volume':
                    job['steps'].extend(dict(name=check, conclusion='success') for check in VOLUME_CHECKS)
                else:
                    job['steps'].append(dict(name='Trial ' + name, conclusion='success'))
                job['steps'].append(dict(name='Publish ' + name, conclusion='success'))
                path = self.root / (name + '.zip')
                with ZipFile(path, 'w') as archive:
                    archive.writestr('report.log', name)
                self.artifacts.insert(0, dict(id=100 + len(self.rows), name=name,
                    workflow_run=dict(id=2, head_sha=job['head_sha']),
                    size_in_bytes=path.stat().st_size,
                    digest='sha256:' + hashlib.sha256(path.read_bytes()).hexdigest()))

    def report(self):
        for key, rows in [('jobs', self.jobs), ('artifacts', self.artifacts)]:
            data = {'total_count': len(rows), key: rows}
            (self.root / (key + '.json')).write_text(json.dumps(data))
        with patch('io_assignments.io_jobs', return_value=self.rows), redirect_stdout(StringIO()) as output:
            code = assignments(self.root)
        return code, output.getvalue()

    def test_numbered_shards_are_not_job_or_artifact_positions(self):
        self.jobs[0]['steps'] = []
        self.assertEqual(self.report()[0], 1)  # Missing both steps on one owner.
        for job in self.jobs:  # Older runs did not name any trials or uploads.
            job['steps'] = []
        code, text = self.report()
        self.assertEqual(code, 0)
        self.assertIn('ubuntu-24.04-arm-1 job=800 state=success artifact=104', text)
        self.assertIn('ubuntu-24.04-arm-4 job=400 state=success artifact=101', text)
        self.assertIn('ubuntu-24.04-volume job=600', text)
        self.assertIn('macos-26-1 job=900', text)
        self.assertIn('macos-26-7 job=900', text)
        self.assertIn('5/5 verified ZIPs', text)

    def test_partial_or_stale_evidence_keeps_the_mapping_and_requests_review(self):
        self.jobs[2].update(runner_id=0, conclusion=None, status='queued', steps=[
            dict(name='Trial writer-errors-ubuntu-24.04-arm-', conclusion=None)])
        code, text = self.report()
        self.assertEqual(code, 1)
        self.assertIn('arm-1 job=800 state=queued artifact=104 verified-zip', text)
        self.jobs.pop(2)
        self.assertIn('arm-1 job=- state=missing artifact=104', self.report()[1])
        self.artifacts.pop(0)
        self.assertIn('volume job=600 state=success artifact=- no-manifest', self.report()[1])

    def test_each_half_needs_its_own_named_step_and_upload(self):
        paired = self.jobs[1]
        paired['steps'][0]['conclusion'] = 'failure'
        code, text = self.report()
        self.assertEqual(code, 1)
        self.assertIn("'Trial': 'failure'", text)
        paired['steps'][0]['conclusion'] = 'success'
        del paired['steps'][2:]
        self.assertEqual(self.report()[0], 1)
        paired['steps'][0]['name'] = 'Trial writer-errors-macos-26-9'
        with self.assertRaisesRegex(ValueError, 'unexpected'):
            self.report()

    def test_volume_needs_all_four_successes_before_publication(self):
        steps = self.jobs[-1]['steps']
        self.assertEqual(self.report()[0], 0)
        for step in steps[:-1]:
            for outcome in ('failure', 'skipped', None):
                with patch.dict(step, conclusion=outcome):
                    code, text = self.report()
                    self.assertEqual(code, 1)
                    self.assertIn('incomplete volume steps', text)
        for bad in (steps[1:], steps[::-1], steps + steps[:1], steps[-1:]):
            with patch.dict(self.jobs[-1], steps=bad):
                self.assertEqual(self.report()[0], 1)
        placeholder = dict(name='Trial writer-errors-ubuntu-24.04-volume', conclusion='skipped')
        steps.insert(-1, placeholder)
        self.assertEqual(self.report()[0], 0)
        placeholder['conclusion'] = 'success'
        self.assertEqual(self.report()[0], 1)

    def test_paired_publications_cannot_precede_their_trials_or_switch_owners(self):
        steps = self.jobs[1]['steps']
        for order in ((1, 0, 2, 3), (2, 3, 0, 1), (0, 2, 1, 3), (0, 1, 3, 2)):
            with patch.dict(self.jobs[1], steps=[steps[i] for i in order]), self.assertRaisesRegex(ValueError, 'unexpected'):
                self.report()

    def test_agreeing_abbreviated_heads_do_not_prove_the_checkout(self):
        for row in self.jobs + [a['workflow_run'] for a in self.artifacts]:
            row['head_sha'] = 'a' * 8
        with self.assertRaisesRegex(ValueError, 'exact head'):
            self.report()

    def test_ambiguous_or_wrong_evidence_is_rejected(self):
        for row, key, bad in [(self.jobs[0], 'run_attempt', 2), (self.jobs[0], 'head_sha', 'other'),
                              (self.artifacts[0], 'digest', 'sha256:wrong'),
                              (self.artifacts[0]['workflow_run'], 'id', 9),
                              (self.artifacts[0], 'name', self.artifacts[1]['name'])]:
            with self.subTest(key=key), patch.dict(row, {key: bad}), self.assertRaises(ValueError):
                self.report()
        self.jobs.append(dict(self.jobs[0], id=401))
        with self.assertRaisesRegex(ValueError, 'duplicate owner'):
            self.report()


class PairedWriterJobs(unittest.TestCase):
    def test_pairs_fit_the_recorded_target_and_reject_a_substituted_id(self):
        rows = [dict(shard=i) for i in range(24)]
        pairs = mac_io_pairs(rows)
        self.assertEqual(len(pairs), 12)
        self.assertEqual(mac_io_pairs(rows[::-1]), pairs)
        times = [MAC_IO_SECONDS[p['shard']] + MAC_IO_SECONDS[p['peer']['shard']] for p in pairs]
        self.assertEqual(times, sorted(times, reverse=True))
        self.assertLess(max(times), 600)
        self.assertLess(max(times), min(times) * 1.2)
        for broken in [rows[:-1], rows[:-1] + rows[:1]]:
            with self.assertRaisesRegex(ValueError, 'exactly once'):
                mac_io_pairs(broken)

    def test_archive_replay_distinguishes_missing_evidence_from_failed_trials(self):
        row = dict(os='macos-26', shard=3, writers='sha1-files add commit')
        with tempfile.TemporaryDirectory() as tmp, patch('replay_io.io_jobs', return_value=[row]), \
                redirect_stdout(StringIO()) as output:
            root = Path(tmp)
            with self.assertRaisesRegex(ValueError, 'missing'):
                replay_io(root)

            def write(log, durability=durability_sample(3)):
                with ZipFile(root / 'writer-errors-macos-26-3.zip', 'w') as archive:
                    archive.writestr('sha1-files.log', log)
                    archive.writestr('durability.log', durability)

            good = ('add sha1-files baseline {}\ncommit sha1-files baseline {}\n'
                    'I/O writers 2 planned 4 passed 4 failures 0\n')
            write(good)
            self.assertEqual(replay_io(root), 0)
            write(good.replace('commit sha1-files', 'FAIL commit').replace('failures 0', 'failures 1'))
            self.assertEqual(replay_io(root), 1)
            self.assertIn('1 failed baselines', output.getvalue())
            write(good.replace('passed 4', 'passed 3'))
            self.assertEqual(replay_io(root), 1)
            for bad in (good.replace('commit', 'add'), good.replace('sha1-files', 'sha256-files'),
                        good.replace('passed 4', 'passed 5'), good.split('I/O')[0],
                        good.replace('commit sha1-files', 'FAIL commit')):
                write(bad)
                with self.assertRaises(ValueError):
                    replay_io(root)
            for bad in (b'', b'pass', durability_sample(2), durability_sample(3)[:-1]):
                write(good, bad)
                with self.assertRaisesRegex(ValueError, 'durability'):
                    replay_io(root)

    def test_failed_shard_and_upload_do_not_gate_the_second_on_job_success(self):
        workflow = (Path(__file__).resolve().parents[4] / '.github/workflows/fori-mixed.yml').read_text()
        shared = workflow.split('steps: &io-shard', 1)[1].split('  io-after-volume:', 1)[0]
        self.assertIn("!cancelled() && steps.io-clients.outcome == 'success' && matrix.os == 'macos-26'", shared)
        self.assertIn('id: io-clients', shared)
        self.assertEqual(shared.count('timeout-minutes: 90'), 2)
        self.assertIn("!cancelled() && steps.peer.outputs.dir != ''", shared)
        self.assertIn("!cancelled() && (steps.primary.outputs.dir != '' || steps.volume.outputs.dir != '')", shared)
        self.assertIn('id: primary', shared)
        self.assertIn('id: peer', shared)
        self.assertIn('run: *writer-trials', shared)
        for shard in ('matrix.shard', 'matrix.peer.shard'):
            name = 'writer-errors-${{ matrix.os }}-${{ ' + shard + ' }}'
            for prefix in ('Trial ', 'Publish ', ''):
                self.assertIn('name: ' + prefix + name,
                              shared.replace('&io-publication ', '').replace('&io-artifact ', ''))
        self.assertIn('WRITERS: ${{ matrix.peer.writers }}', shared)
        self.assertIn('SHARD: ${{ matrix.peer.shard }}', shared)
        self.assertIn('name: writer-errors-${{ matrix.os }}-${{ matrix.peer.shard }}', shared)
        self.assertIn('path: ${{ steps.peer.outputs.dir }}/*.log', shared)
        self.assertIn('path: ${{ steps.primary.outputs.dir || steps.volume.outputs.dir }}/*.log', shared)
        self.assertNotIn("path: '*.log'", shared)
        self.assertEqual(shared.count('if-no-files-found: error'), 2)
        self.assertLess(shared.index('&io-publication'), shared.index('run: *writer-trials'))

    def test_separate_shard_processes_keep_only_their_own_logs_and_exit_status(self):
        workflow = (Path(__file__).resolve().parents[4] / '.github/workflows/fori-mixed.yml').read_text()
        script = dedent(workflow.split('run: &writer-trials |\n', 1)[1].split('      - name:', 1)[0])
        stub = '''python3() {
  case "$*" in *silent*) return 0 ;; esac
  printf '%s\\n' "$*"
  case "$*" in
    *durability.py*) return "$DURABILITY" ;;
    *broken*) return 1 ;;
  esac
  return 0
}
'''
        with tempfile.TemporaryDirectory(prefix='io reports ') as tmp:
            root = Path(tmp)

            target = root / 'original'
            target.write_text('untouched')
            (root / 'sha1-files.log').symlink_to(target)
            (root / 'unrelated.log').touch()
            (root / 'paired-logs').mkdir()
            (root / 'paired-logs/old.log').write_text('old')

            def trial(shard, writers, status, durability=0, temp=root):
                output = root / 'output'
                output.write_text('')
                env = dict(os.environ, FORI_GIT='git', FORI='fori', SUITE='trials', RUNNER_TEMP=str(temp),
                           GITHUB_OUTPUT=str(output), DURABILITY=str(durability), SHARD=str(shard), WRITERS=writers)
                proc = subprocess.run(['bash', '-eo', 'pipefail', '-c', stub + script], cwd=root,
                                      env=env, capture_output=True, text=True)
                if status is None:
                    self.assertNotEqual(proc.returncode, 0)
                    self.assertEqual(output.read_text(), '')
                    return
                self.assertEqual(proc.returncode, status, proc.stderr)
                self.assertTrue(output.read_text().startswith('dir='))
                logs = Path(output.read_text().strip()[4:])
                self.assertEqual(logs.parent, root)
                return logs

            first = trial(17, 'sha1-files broken\nsha256-files good', 1)
            self.assertEqual(sorted(p.name for p in first.iterdir()), ['sha1-files.log', 'sha256-files.log'])
            self.assertIn('--effects good', (first / 'sha256-files.log').read_text())
            peer = trial(3, 'sha1-files first second', 0)
            self.assertNotEqual(peer, first)
            self.assertEqual(sorted(p.name for p in peer.iterdir()), ['durability.log', 'sha1-files.log'])
            self.assertIn('--shard 3', (peer / 'durability.log').read_text())
            self.assertEqual((peer / 'sha1-files.log').read_text().strip(),
                             '-u trials/faults.py --upstream git --fori fori --kind sha1-files --io-errors --effects first second')
            self.assertIn('--effects broken', (first / 'sha1-files.log').read_text())
            self.assertEqual(target.read_text(), 'untouched')
            self.assertEqual((root / 'paired-logs/old.log').read_text(), 'old')
            failed = trial(0, 'sha1-files checked', 1, durability=1)
            self.assertIn('--effects checked', (failed / 'sha1-files.log').read_text())
            trial('', '', None)
            trial(1, 'sha1-files stale', None, temp=root / 'missing')
            trial(7, 'sha1-files silent', 1)
            trial(7, '../escape case', 1)
            self.assertFalse((root / 'escape.log').exists())
            duplicate = trial(7, 'sha1-files one\nsha1-files two', 1)
            self.assertIn('--effects one', (duplicate / 'sha1-files.log').read_text())


class VolumeTrials(unittest.TestCase):
    SCRIPT = Path(__file__).resolve().parents[2] / 'ci/volume.sh'

    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix='volume trials ')
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        tools = self.root / 'bin'
        tools.mkdir()
        # A private PATH keeps real privilege and filesystem tools out of reach.
        for name in ('mktemp', 'mkdir', 'id', 'rm', 'rmdir', 'tee', 'wc'):
            (tools / name).symlink_to(shutil.which(name))
        mock = tools / 'mock'
        mock.write_text('''#!/bin/sh
set -eu
name=${0##*/}
if [ "$name" = sudo ]; then name=$1; shift; fi
echo "$name" >> events
case $name in
  truncate) test "$1 $2" = '-s 64M'; : > "$3" ;;
  mkfs.ext4) test "$1 $2 $3 $4 $5" = '-q -m 0 -b 4096'; test -f "$6" ;;
  mount) test "$1 $2" = '-o loop,nodev,nosuid'; test -f "$3"; test -d "$4"; echo "$4" >> mounts ;;
  mountpoint) test "$1" = -q; test -d "$2" ;;
  chown) test -d "$2" ;;
  python3) printf '%s\\n' "$@" >> args; if [ "$FAIL" != silent ]; then echo "$*"; fi ;;
  umount) test -d "$1" ;;
  *) exit 2 ;;
esac
if [ "$name" = "$FAIL" ]; then exit 17; fi
''')
        mock.chmod(0o755)
        for name in ('truncate', 'mkfs.ext4', 'sudo', 'mountpoint', 'python3'):
            (tools / name).symlink_to(mock)
        self.logs = self.root / 'volume logs'
        self.logs.mkdir()
        self.env = dict(PATH=str(tools), RUNNER_TEMP=str(self.root), VOLUME_LOGS=str(self.logs), FORI_GIT='upstream client',
                        FORI='native client', SUITE='test suite')

    def trial(self, mode, fail=''):
        return subprocess.run(['/bin/bash', self.SCRIPT, mode], cwd=self.root,
                              env=dict(self.env, FAIL=fail), capture_output=True)

    def test_all_commands_get_private_mounts_and_kept_logs(self):
        from blob_faults import COMMANDS

        commands = [cmd.split()[0] for cmd in COMMANDS]
        workflow = (self.SCRIPT.parents[3] / '.github/workflows/fori-mixed.yml').read_text()
        shared = workflow.split('steps: &io-shard', 1)[1].split('  io-after-volume:', 1)[0]
        standalone = workflow.split('  io-volume:', 1)[1].split('  series-x64-tools:', 1)[0]
        self.assertIn("if: matrix.shard == 'volume'", shared)
        self.assertIn("!cancelled() && steps.volume.outcome == 'success'", shared)
        self.assertEqual(shared.count('if: *on-volume'), len(commands))
        self.assertIn('      - *volume-setup\n', standalone)
        self.assertIn('VOLUME_LOGS: ${{ steps.volume.outputs.dir }}', shared)
        self.assertEqual(shared.count('env: *volume-logs'), len(commands))
        self.assertIn("!cancelled() && steps.volume.outputs.dir != ''", standalone)
        self.assertIn('path: ${{ steps.volume.outputs.dir }}/*.log', standalone)
        for check in VOLUME_CHECKS:
            self.assertIn('name: ' + check, shared)
        for mode in ['kernel', *commands]:
            self.assertIn(f'      - &volume-{mode}\n', shared)
            self.assertIn(f'run: bash crates/fori/ci/volume.sh {mode}\n', shared)
            self.assertIn(f'      - *volume-{mode}\n', standalone)
            result = self.trial(mode, 'python3' if mode == 'add' else '')
            self.assertEqual(result.returncode, 17 if mode == 'add' else 0, result.stderr)
        mounts = (self.root / 'mounts').read_text().splitlines()
        self.assertEqual(len(set(mounts)), len(commands) + 1)
        for mount in mounts:
            self.assertFalse(Path(mount).parent.exists())
        expected = ['-u', 'test suite/full_volume.py', '--upstream', 'upstream client', '--fori',
                    'native client', '--volume', mounts[0]]
        for mode, mount in zip(commands, mounts[1:]):
            expected.extend(['-u', 'test suite/blob_faults.py', '--only', mode, '--volume', mount])
        self.assertEqual((self.root / 'args').read_text().splitlines(), expected)
        self.assertIn('full_volume.py', (self.logs / 'volume.log').read_text())
        self.assertEqual((self.logs / 'blobs.log').read_text().count('blob_faults.py'), len(commands))

    def test_empty_blob_trial_cannot_reuse_earlier_output(self):
        self.assertEqual(self.trial('add').returncode, 0)
        self.assertNotEqual(self.trial('commit', 'silent').returncode, 0)
        self.assertEqual(self.trial('stash').returncode, 0)
        self.assertEqual((self.logs / 'blobs.log').read_text().count('blob_faults.py'), 2)

    def test_volume_rejects_missing_or_linked_output_before_mount(self):
        original = self.root / 'volume.log'
        original.write_text('untouched')
        (self.logs / 'volume.log').symlink_to(original)
        self.assertNotEqual(self.trial('kernel').returncode, 0)
        del self.env['VOLUME_LOGS']
        self.assertNotEqual(self.trial('add').returncode, 0)
        self.assertFalse((self.root / 'events').exists())
        self.assertEqual(original.read_text(), 'untouched')

    def test_split_commands_request_the_same_blob_sites_as_one_invocation(self):
        import blob_faults

        # Exercise the harness selector, not the workers, mounts or fault injector.
        def sites(*args):
            selected = []

            def record(seed, command, site, trace, volume):
                self.assertEqual(volume, self.root)
                selected.append((command, site))

            with patch.object(sys, 'argv', ['blob_faults.py', '--volume', str(self.root), *args]), \
                    patch.object(blob_faults, 'trial', record), redirect_stdout(StringIO()):
                blob_faults.main()
            return selected

        with patch.object(blob_faults.overlap, 'Repo'), patch.object(blob_faults.overlap, 'build_trace'), \
                patch.object(blob_faults.overlap, 'require_dynamic'):
            for workers in (2, 3, 4):
                with self.subTest(workers=workers), \
                        patch.object(blob_faults, 'worker_slots', return_value=workers), \
                        patch.object(os, 'sched_getaffinity', create=True, return_value=range(workers)):
                    original = sites()
                    split = [trial for mode in ('add', 'commit', 'stash') for trial in sites('--only', mode)]
                    self.assertEqual(split, original)
                    self.assertEqual(len(set(split)), len(split))
                    self.assertEqual([cmd for cmd, site in split if site == 'volume'], list(blob_faults.COMMANDS))

    def test_failed_setup_never_runs_a_trial_on_the_host_filesystem(self):
        self.assertEqual(self.trial('unknown').returncode, 2)
        self.assertFalse((self.root / 'events').exists())
        for stage in ('truncate', 'mkfs.ext4', 'mount', 'mountpoint', 'chown'):
            with self.subTest(stage=stage):
                (self.root / 'events').write_text('')
                result = self.trial('kernel', stage)
                self.assertEqual(result.returncode, 17, result.stderr)
                events = (self.root / 'events').read_text().splitlines()
                self.assertNotIn('python3', events)
                self.assertEqual('umount' in events, stage in ('mountpoint', 'chown'))
                self.assertFalse(list(self.root.glob('volume.*')))

    def test_failed_unmount_fails_the_job_and_preserves_the_backing_file(self):
        result = self.trial('kernel', 'umount')
        self.assertEqual(result.returncode, 1, result.stderr)
        mount = Path((self.root / 'mounts').read_text().strip())
        self.assertTrue(mount.is_dir())
        self.assertTrue((mount.parent / 'image').is_file())


class MixedJobs(unittest.TestCase):
    def test_arm_coverage_selector_is_independent_of_x64(self):
        workflows = Path(__file__).resolve().parents[4] / '.github/workflows'
        for name in ('fori.yml', 'fori-mixed.yml'):
            with self.subTest(workflow=name):
                selector = (workflows / name).read_text().split('runs-on: &platform', 1)[1].split('steps:', 1)[0]
                self.assertIn("matrix.os == 'ubuntu-24.04-arm' && vars.FORI_LINUX_ARM", ' '.join(selector.split()))

    def test_fast_main_does_not_wait_for_full_jobs(self):
        workflow = (Path(__file__).resolve().parents[4] / '.github/workflows/fori.yml').read_text()
        self.assertIn("github.ref == 'refs/heads/main' && 'fast'", workflow)
        self.assertIn("cancel-in-progress: ${{ github.ref != 'refs/heads/main' }}", workflow)
        self.assertIn("if: &full github.event_name != 'workflow_dispatch' && "
                      "(github.event_name != 'push' || github.ref != 'refs/heads/main')", workflow)
        for job in ('compat', 'compat-macos', 'overlap', 'faults'):
            self.assertIn('if: *full', workflow.split(f'\n  {job}:', 1)[1].split('runs-on:', 1)[0])
        self.assertIn("if: &counts github.event_name != 'push' || github.ref != 'refs/heads/main'", workflow)

    def test_proof_headers_use_matching_runners_with_hosted_fallback(self):
        workflow = (Path(__file__).resolve().parents[4] / '.github/workflows/proofs.yml').read_text()
        headers = workflow.split('\n  headers:', 1)[1].split('\n  plan:', 1)[0]
        self.assertIn("runs-on: ${{ matrix.os == 'macos-26' && vars.FORI_MACOS || "
                      "matrix.os == 'ubuntu-24.04-arm' && vars.FORI_LINUX_ARM || matrix.os }}", headers)

    def test_writer_outputs_share_only_matching_platforms(self):
        systems = {'x64': 'ubuntu-24.04', 'arm': 'ubuntu-24.04-arm', 'macos': 'macos-26'}
        for x64 in (False, True):
            with self.subTest(x64=x64):
                outputs = workflow_outputs('push', '', 'fori-ci/mixed-21', x64)
                for platform, system in systems.items():
                    kinds = ('sha256-reftable',) if x64 and platform == 'arm' else KINDS
                    expected = [dict(os=system, kind=kind) for kind in kinds]
                    for part in ('races', 'kills'):
                        key = f'{part}_{platform}'
                        if platform == 'x64' and not x64:
                            self.assertNotIn(key, outputs)
                        else:
                            self.assertEqual(outputs.pop(key)['include'], expected)
                self.assertFalse(outputs)

    def test_manual_writer_filters_do_not_add_another_platform_or_suite(self):
        for part in ('races', 'kills', 'all'):
            with self.subTest(part=part):
                outputs = workflow_outputs('workflow_dispatch', part, 'main', True,
                                           kinds='sha1-files', systems='ubuntu-24.04-arm')
                if part == 'all':
                    series = outputs.pop('series')['include']
                    self.assertEqual([row['seed'] for row in series], [0, 60, 120])
                parts = ('races', 'kills') if part == 'all' else (part,)
                row = dict(os='ubuntu-24.04-arm', kind='sha1-files')
                self.assertEqual(outputs, {f'{name}_arm': {'include': [row]} for name in parts})

    def test_sequence_verifies_download_before_running_trials(self):
        workflow = (Path(__file__).resolve().parents[4] / '.github/workflows/fori-mixed.yml').read_text()
        job = workflow.split('\n  sequence:', 1)[1].split('\n  kills:', 1)[0]
        setup, *steps = job.split('      - name: ')
        self.assertIn('id: clients', setup)
        trial = setup.split('transfer.sh restore-sequence clients.tar', 1)[1]
        self.assertIn('test -x "$HOME/fori-work/fori"', trial)
        transfer = (Path(__file__).resolve().parents[2] / 'ci/transfer.sh').read_text()
        self.assertIn('bash crates/fori/ci/upstream.sh --verify', transfer)
        self.assertEqual(len(steps), 8)
        for index in range(4):
            pair = f'matrix.pairs[{index}]'
            gf, fg = steps[2*index:2*index+2]
            anchor = gf.split('if: &', 1)[1].split()[0]
            self.assertIn(f"!cancelled() && steps.clients.outcome == 'success' && {pair}.case != ''", gf)
            self.assertIn(f'if: *{anchor}', fg)
            for step, producer in ((gf, 'GF'), (fg, 'FG')):
                self.assertIn('uses: ./crates/fori/ci/sequence', step)
                self.assertIn('timeout-minutes: 10', step)
                self.assertIn('kind: ${{ ' + pair + '.kind }}', step)
                self.assertIn('case: ${{ ' + pair + '.case }}', step)
                self.assertIn('producer: ' + producer, step)

    def test_sequence_balances_all_pairs_and_preserves_manual_selections(self):
        from sequence_interrupt import CASES

        for count in range(1, len(KINDS) + 1):
            for kinds in combinations(KINDS, count):
                matrices = plan('workflow_dispatch', 'sequence', ' '.join(kinds), '', 170)
                jobs = matrices['sequence']['include']
                self.assertTrue(all(1 <= len(job['pairs']) <= 4 for job in jobs))
                actual = [(p['kind'], p['case']) for job in jobs for p in job['pairs']]
                self.assertCountEqual(actual, [(kind, case) for kind in kinds for case in CASES])
        pushed = workflow_outputs('push', '', 'fori-ci/mixed-sequence-3', True)
        self.assertEqual(pushed, plan('workflow_dispatch', 'sequence', '', '', 170))
        jobs = pushed['sequence']['include']
        self.assertEqual(len(jobs), 6)
        costs = [sum(SEQUENCE_COST[p['kind']].get(p['case'], 75) for p in j['pairs']) for j in jobs]
        self.assertLessEqual(max(costs), min(costs) * 1.2)

    def test_hosted_mac_replay_keeps_every_format_and_both_producers(self):
        plan = workflow_outputs('push', '', 'fori-ci/mixed-sequence-mac-1', True)
        self.assertEqual(set(plan), {'sequence'})
        jobs = plan['sequence']['include']
        self.assertEqual([j['shard'] for j in jobs], list(range(4)))
        self.assertEqual([[p['case'] for p in j['pairs']] for j in jobs],
                         [['detach', 'rebase', 'cherry-pick', 'revert']] * 4)
        self.assertCountEqual([p['kind'] for j in jobs for p in j['pairs']], list(KINDS) * 4)
        workflow = (Path(__file__).resolve().parents[4] / '.github/workflows/fori-mixed.yml').read_text()
        tools, trials = workflow.split('\n  sequence-tools:', 1)[1].split('\n  sequence:', 1)
        self.assertIn('runs-on: &sequence-runner', tools)
        self.assertIn("startsWith(github.ref_name, 'fori-ci/mixed-sequence-mac-') && 'macos-26'", tools)
        self.assertIn('runs-on: *sequence-runner', trials.split('    steps:', 1)[0])
        self.assertIn('if [[ $RUNNER_OS == Linux ]]; then export RUSTFLAGS=', tools)

    def test_sequence_cpu_diagnostic_is_optional_and_excludes_other_host_details(self):
        workflow = (Path(__file__).resolve().parents[4] / '.github/workflows/fori-mixed.yml').read_text()
        restore = workflow.split('transfer.sh restore-sequence clients.tar\n', 1)[1].split('      - name:', 1)[0]
        with tempfile.TemporaryDirectory() as tmp:
            cli = Path(tmp) / 'fori-work/fori'
            cli.parent.mkdir()
            cli.touch(mode=0o755)
            for status, expected in [(0, 'example CPU'), (1, 'unknown')]:
                env = dict(os.environ, HOME=tmp, GITHUB_ENV=str(Path(tmp) / 'env'))
                stub = 'lscpu() { printf "Model name:  example CPU\\nOther: ignored\\n"; return %d; }\n' % status
                result = subprocess.run(['bash', '-eo', 'pipefail', '-c', stub + restore],
                                        env=env, capture_output=True, text=True, check=True)
                self.assertEqual(result.stdout, f'Sequence CPU: {expected}\n')
                self.assertIn(f'FORI={cli}\n', Path(env['GITHUB_ENV']).read_text())

    def test_sequence_failed_trial_retains_distinct_evidence(self):
        action = (Path(__file__).resolve().parents[2] / 'ci/sequence/action.yml').read_text()
        script, upload = action.split('      run: |\n', 1)[1].split(
            "    - if: ${{ always() && steps.trial.outputs.dir != '' }}", 1)
        for member in ('sequence.jsonl', 'sequence.stderr'):
            self.assertIn('${{ steps.trial.outputs.dir }}/' + member, upload)
        self.assertNotIn('runner.temp', upload)
        self.assertIn('name: sequence-${{ inputs.kind }}-${{ inputs.case }}-${{ inputs.producer }}', upload)
        self.assertIn('if-no-files-found: error', upload)
        with tempfile.TemporaryDirectory(prefix='sequence trials ') as tmp:
            root = Path(tmp)
            (root / 'sequence_interrupt.py').write_text(
                'import sys\nprint(" ".join(sys.argv[1:]))\n'
                'if sys.argv[-1] == "GF":\n    print("trial failed", file=sys.stderr)\n    sys.exit(1)\n')
            stale = root / 'sequence-sha1-files-detach-GF'
            stale.mkdir()
            (stale / 'sequence.jsonl').write_text('previous')
            output = root / 'outputs'
            logs = {}
            for producer, status in [('GF', 1), ('FG', 0)]:
                output.write_text('')
                env = dict(os.environ, KIND='sha1-files', CASE='detach', PRODUCER=producer,
                           SUITE=tmp, RUNNER_TEMP=tmp, GITHUB_OUTPUT=str(output))
                trial = subprocess.run(['bash', '-eo', 'pipefail', '-c', script], env=env,
                                       capture_output=True, text=True)
                self.assertEqual(trial.returncode, status)
                self.assertEqual(trial.stderr, 'trial failed\n' if status else '')
                directory = Path(output.read_text().removeprefix('dir=').strip())
                self.assertEqual(directory.parent, root)
                self.assertEqual((directory / 'sequence.stderr').read_text(), trial.stderr)
                logs[producer] = directory / 'sequence.jsonl'
            self.assertEqual((stale / 'sequence.jsonl').read_text(), 'previous')
            for producer, log in logs.items():
                self.assertEqual(log.read_text(), f'sha1-files --case detach --producer {producer}\n')

    def test_empty_trace_or_failed_reservation_cannot_publish_success(self):
        action = (Path(__file__).resolve().parents[2] / 'ci/sequence/action.yml').read_text()
        script = action.split('      run: |\n', 1)[1].split('    - if:', 1)[0]
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            output = root / 'outputs'
            suite = root / 'sequence_interrupt.py'
            for parent, code, status in [(root / 'absent', 'pass', 1), (root, 'pass', 1),
                                         (root, 'raise SystemExit(17)', 17)]:
                output.write_text('')
                suite.write_text(code)
                env = dict(os.environ, KIND='sha1-files', CASE='detach', PRODUCER='GF',
                           SUITE=tmp, RUNNER_TEMP=str(parent), GITHUB_OUTPUT=str(output))
                trial = subprocess.run(['bash', '-eo', 'pipefail', '-c', script], env=env, capture_output=True)
                if parent == root:
                    self.assertEqual(trial.returncode, status)
                    directory = Path(output.read_text().removeprefix('dir=').strip())
                    self.assertEqual((directory / 'sequence.jsonl').read_bytes(), b'')
                else:
                    self.assertNotEqual(trial.returncode, 0)
                    self.assertEqual(output.read_text(), '')

    def test_overlap_keeps_native_builds_independent_and_metrics_on_release(self):
        workflow = (Path(__file__).resolve().parents[4] / '.github/workflows/fori.yml').read_text()
        jobs = workflow.split('\n  overlap-tools:', 1)[1].split('\n  self-comparison:', 1)[0]
        builds, rest = jobs.split('\n  overlap:', 1)
        producer, fallback = builds.split('\n  overlap-hosted-tools:', 1)
        linux, rest = rest.split('\n  overlap-macos:', 1)
        mac, hosted = rest.split('\n  overlap-hosted:', 1)
        self.assertNotIn('needs:', producer)
        self.assertIn('mode: interpose', producer)
        self.assertIn('http: true', producer)
        self.assertIn('needs: [compat-linux-tools, overlap-tools]', linux)
        self.assertIn('needs: compat-macos-tools', mac)
        self.assertNotIn('needs:', fallback)
        self.assertIn('steps: &overlap-build', producer)
        self.assertIn('steps: *overlap-build', fallback)
        self.assertIn('if: &hosted-overlap', fallback)
        self.assertIn('if: *hosted-overlap', hosted)
        self.assertIn('needs: [static-tools, overlap-hosted-tools]', hosted)
        for job in (fallback, hosted):
            self.assertIn('os: [ubuntu-24.04]', job)
            self.assertIn('runs-on: *platform', job)
        self.assertIn('static: [true]', hosted)
        for job in (linux, mac):
            self.assertIn('static: [false]', job)
        self.assertNotIn('matrix.local', jobs)
        self.assertEqual(jobs.count('steps: *overlap-steps'), 2)
        self.assertIn('timeout-minutes: &overlap-timeout 70', linux)
        for consumer in (mac, hosted):
            self.assertIn('timeout-minutes: *overlap-timeout', consumer)
        self.assertLess(linux.index('compat_clients.sh restore-dynamic'), linux.index('refs/tests/stopped.py'))
        self.assertIn('fetch_interrupted.py "$FORI"', linux)
        self.assertIn('metrics.sh "$PWD/crates/fori/target/release/fori"', linux)
        self.assertIn('--fori "$PWD/crates/fori/target/release/fori"', linux)

    def test_faults_and_counts_use_the_same_static_build(self):
        workflow = (Path(__file__).resolve().parents[4] / '.github/workflows/fori.yml').read_text()
        jobs = workflow.split('\n  static-tools:', 1)[1]
        producer, consumers = jobs.split('\n  faults:', 1)
        self.assertIn('name: static-tools', producer)
        faults, rest = consumers.split('\n  count-plan:', 1)
        counts = rest.split('\n  counts:', 1)[1]
        self.assertIn('needs: static-tools', faults)
        self.assertIn('needs: [count-plan, static-tools]', counts)
        self.assertIn('compat_clients.sh pack-static', producer)
        self.assertIn('run: *restore-static', faults)
        restore = workflow.split('run: &restore-static |', 1)[1].split('      - if:', 1)[0]
        self.assertIn('compat_clients.sh restore-static', restore)
        self.assertIn('transfer.sh restore upstream.tar', restore)
        self.assertIn('- *restore-tools', counts)
        self.assertNotIn('uses: ./crates/fori/ci', faults + counts)

    def test_hosted_overlap_downloads_both_builds_before_any_checkpoint(self):
        workflow = (Path(__file__).resolve().parents[4] / '.github/workflows/fori.yml').read_text()
        setup = workflow.split('steps: &overlap-steps', 1)[1].split('      - name: Stop writers', 1)[0]
        self.assertNotIn('mode: interpose', setup)
        self.assertNotIn('mode: release', setup)
        self.assertIn("matrix.static && 'static-tools' || format('clients-{0}', matrix.os)", setup)
        self.assertIn('name: overlap-clients-${{ matrix.os }}', setup)
        self.assertIn('if: matrix.static\n        run: &restore-static', setup)
        self.assertIn("if: runner.os == 'Linux'\n        run: bash crates/fori/ci/compat_clients.sh restore-dynamic", setup)
        self.assertLess(setup.index('transfer.sh restore upstream.tar'), setup.index('restore-dynamic'))
        self.assertIn('if: ${{ !matrix.static }}\n        uses: ./crates/fori/ci', setup)
        self.assertIn('rustup toolchain install "$RUSTUP_TOOLCHAIN"', setup)

    def test_effects_build_serves_only_the_two_writer_shards(self):
        from writers import WRITERS

        workflow = (Path(__file__).resolve().parents[4] / '.github/workflows/fori-mixed.yml').read_text()
        producer = workflow.split('\n  writer-x64-tools:', 1)[0]
        consumers = workflow.split('\n  effects:', 1)[1].split('\n  io-linux-tools:', 1)[0]
        self.assertIn('name: effects-tools', producer)
        self.assertIn('name: effects-tools', consumers)
        self.assertNotIn('uses: ./crates/fori/ci', consumers)

        pushed = plan('push', '', '', '', 170, 'fori-ci/mixed-effects-1', x64=True)
        self.assertEqual(pushed, plan('workflow_dispatch', 'effects', '', '', 170))
        self.assertEqual(set(pushed), {'effects'})
        rows = pushed['effects']['include']
        self.assertEqual([row['shard'] for row in rows], [0, 1])
        self.assertEqual(rows[1]['writers'], 'refs-migrate')
        self.assertCountEqual([name for row in rows for name in row['writers'].split()], WRITERS)
        self.assertIn('fail-fast: false', consumers)
        self.assertIn('name: writer-sites-${{ matrix.shard }}', consumers)
        for x64 in (False, True):
            for event in ('push', 'workflow_dispatch'):
                matrix = workflow_outputs(event, 'effects', 'fori-ci/mixed-effects-1', x64)
                self.assertEqual(matrix, pushed)
        self.assertNotIn('effects', plan('push', '', '', '', 170, 'fori-ci/mixed-1'))

    def test_io_native_builds_keep_the_volume_on_x64(self):
        for x64 in (False, True):
            with self.subTest(x64=x64):
                ref = 'fori-ci/mixed-io-7'
                pushed = plan('push', '', '', '', 170, ref, x64=x64)
                groups = workflow_outputs('push', '', ref, x64)
                expected = {'io_linux', 'io_macos'}
                if not x64:
                    expected.update(('io_volume', 'io_after_volume'))
                self.assertEqual(set(groups), expected)
                self.assertEqual(len(groups['io_macos']['include']), 12)
                all_rows = [row for matrix in groups.values() for row in io_rows(matrix)]
                self.assertCountEqual(all_rows, pushed['io']['include'])
                self.assertEqual({row['os'] for row in groups['io_linux']['include']},
                                 {'ubuntu-24.04' if x64 else 'ubuntu-24.04-arm'})
                self.assertEqual({row['os'] for row in groups['io_macos']['include']}, {'macos-26'})
                volume = [row for row in all_rows if row['shard'] == 'volume']
                self.assertEqual(volume, [dict(os='ubuntu-24.04', shard='volume', writers='')])
                if x64:
                    self.assertEqual(groups['io_linux']['include'][0], volume[0])
                else:
                    self.assertEqual(groups['io_volume']['include'], volume)
                    self.assertEqual([row['shard'] for row in groups['io_linux']['include']], [0, 1, 3])
                    deferred = groups['io_after_volume']['include']
                    self.assertEqual([row['shard'] for row in deferred], [2, 4, 5])
                    self.assertEqual({row['os'] for row in deferred}, {'ubuntu-24.04-arm'})

    def test_io_writer_and_durability_coverage_after_rebalancing(self):
        from writers import IO_WRITERS

        pushed = plan('push', '', '', '', 170, 'fori-ci/mixed-io-7', x64=True)
        for group, count in [('io_linux', 6), ('io_macos', 24)]:
            rows = [row for row in io_rows(native_shards(pushed)[group]) if row['shard'] != 'volume']
            rows.sort(key=lambda row: row['shard'])
            self.assertEqual([row['shard'] for row in rows], list(range(count)))
            # Shards 0 through 5 also run one durability policy partition each.
            self.assertEqual([row['shard'] for row in rows if row['shard'] < 6], list(range(6)))
            trials = []
            for row in rows:
                self.assertTrue(row['writers'])
                for line in row['writers'].splitlines():
                    kind, *writers = line.split()
                    self.assertTrue(writers)
                    trials.extend((kind, name) for name in writers)
            self.assertCountEqual(trials, [(kind, name) for kind in KINDS for name in IO_WRITERS])

    def test_series_outputs_partition_pushes_but_not_manual_runs(self):
        ref = 'fori-ci/mixed-series-4'
        for event, x64 in [('push', True), ('push', False), ('workflow_dispatch', True)]:
            with self.subTest(event=event, x64=x64):
                expected = plan(event, 'series', '', '', 170, ref, x64=x64)['series']['include']
                rows = []
                for name, matrix in workflow_outputs(event, 'series', ref, x64).items():
                    for row in matrix['include']:
                        group = 'series_arm' if row['os'] == 'ubuntu-24.04-arm' else 'series_x64'
                        self.assertEqual(name, group if event == 'push' else 'series')
                        rows.append(row)
                self.assertCountEqual(rows, expected)

    def test_x64_push_retains_linux_work_and_unique_artifacts(self):
        for suffix in ('', 'series-', 'io-', 'effects-', 'sequence-'):
            args = ('push', '', '', '', 170, f'fori-ci/mixed-{suffix}1')
            original = plan(*args)
            moved = plan(*args, x64=True)
            self.assertEqual(original.keys(), moved.keys())
            for name, matrix in original.items():
                rows = moved[name]['include']
                expected = [dict(row, os='ubuntu-24.04') if row.get('os') == 'ubuntu-24.04-arm'
                            else row for row in matrix['include']]
                arm = [row for row in rows if row.get('os') == 'ubuntu-24.04-arm']
                if name in ('races', 'kills', 'series'):
                    self.assertEqual(arm, [row for row in matrix['include']
                                           if row['os'] == 'ubuntu-24.04-arm' and row['kind'] == 'sha256-reftable'])
                self.assertCountEqual(rows, expected + arm)
                keys = ('os', 'kind', 'seed', 'shard', 'case', 'producer')
                self.assertEqual(len(rows), len({tuple(row.get(k) for k in keys) for row in rows}))
