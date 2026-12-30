"""Check fast-main routing and Cargo evidence without compiling the workspace."""
from contextlib import redirect_stdout
from io import StringIO
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from compare_test_jobs import COMMANDS, compare, inventory


ROOT = Path(__file__).resolve().parents[3]


def log():
    lines = []
    for command in COMMANDS:
        lines.extend([f'##[group]Run {command}',
                      '    Finished `test` profile [optimized + debuginfo] target(s) in 1m 02s',
                      '     Running unittests src/lib.rs (target/host/debug/build/fori-core/abc/out/bin)',
                      'running 2 tests', 'running 1 test', 'test nested ... ok',
                      'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.1s',
                      'test nested ... ok', 'test platform ... ignored, requires fixture',
                      'test result: ok. 1 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.2s'])
    lines.append('Post job cleanup.')
    return ''.join('2026-01-01T00:00:00.0000000Z ' + row + '\n' for row in lines)


class TestJobs(unittest.TestCase):
    def test_only_main_push_uses_fast_mode_and_separate_cache(self):
        workflow = (ROOT / '.github/workflows/fori.yml').read_text()
        tests = workflow.split('\n  tests:\n')[1].split('\n  compat-linux-tools:')[0]
        self.assertEqual(workflow.count('fast-tests'), 1)
        self.assertIn("mode: ${{ github.event_name == 'push' && github.ref == 'refs/heads/main' && 'fast-tests' || 'tests' }}", tests)
        for command in COMMANDS:
            self.assertIn('run: ' + command, [line.strip() for line in tests.splitlines()])
        action = (ROOT / 'crates/fori/ci/action.yml').read_text()
        self.assertIn("- if: inputs.mode == 'fast-tests'\n      shell: bash\n      run: echo 'CARGO_PROFILE_TEST_OPT_LEVEL=0'", action)
        self.assertIn('${{ env.RUSTUP_TOOLCHAIN }}-${{ inputs.mode }}-', action)

    def test_nested_tests_are_not_deduplicated_or_moved_between_commands(self):
        rows, builds = inventory(StringIO(log()))
        for suite in ('workspace', 'http'):
            self.assertEqual(builds[suite], ('optimized + debuginfo', 62))
            self.assertEqual(rows[suite, 'ok', 'nested'], 2)
            self.assertEqual(rows[suite, 'ignored', 'platform'], 1)
            self.assertEqual(rows[suite, 'target', 'fori-core Running unittests src/lib.rs'], 1)

    def test_incomplete_or_failed_evidence_is_not_a_match(self):
        for old, new in [('Post job cleanup.', ''), ('running 2 tests', 'running 3 tests'),
                         ('test nested ... ok', ''), ('0 filtered', '1 filtered'), ('0 failed', '1 failed'),
                         ('Finished `test`', 'missing'), ('##[group]Run cargo', 'missing')]:
            with self.subTest(old=old), self.assertRaises(ValueError):
                inventory(StringIO(log().replace(old, new, 1)))

    def test_compare_checks_identity_and_reports_replaced_cases(self):
        with TemporaryDirectory() as tmp, redirect_stdout(StringIO()) as out:
            folder = Path(tmp)
            a, b = folder / '1.log', folder / '2.log'
            a.write_text(log())
            fast = log().replace('[optimized', '[unoptimized').replace('1m 02s', '12.45s')
            b.write_text(fast)
            job = dict(id=1, runner_id=3, head_sha='a' * 40, labels=['linux'], status='completed',
                       conclusion='success', created_at='2026-01-01T00:00:00Z',
                       started_at='2026-01-01T00:01:00Z', completed_at='2026-01-01T00:05:00Z')

            def snapshot(**changes):
                jobs = [job, dict(job, id=2, **changes)]
                (folder / 'jobs.json').write_text(json.dumps(dict(total_count=2, jobs=jobs)))

            snapshot()
            self.assertEqual(compare(a, b), 0)
            self.assertIn('12.45', out.getvalue())
            b.write_text(fast.replace('test nested', 'test other', 1))
            self.assertEqual(compare(a, b), 1)
            self.assertIn('lost 1 workspace ok nested', out.getvalue())
            self.assertIn('added 1 workspace ok other', out.getvalue())
            for bad in (dict(head_sha='b' * 40), dict(labels=['mac']), dict(conclusion='failure'), dict(runner_id=0)):
                snapshot(**bad)
                with self.assertRaises(ValueError):
                    compare(a, b)
