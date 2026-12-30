"""Check upkeep timing inventory without running any measurements."""
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import unittest


FORI = Path(__file__).resolve().parents[2]


class UpkeepSamples(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory(prefix='sample reports ')
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.summary = self.root / 'step summary'
        join = self.root / 'crates/fori/bench/join.py'
        join.parent.mkdir(parents=True)
        join.write_text('''import sys
from pathlib import Path
print(*sys.argv[1:])
if any(Path(path).read_text() == 'invalid' for path in sys.argv[1:]):
    raise SystemExit(1)
''')
        for size in ('go', 'linux'):
            for number in range(1, 6):
                self.sample(size, number, 'valid')

    def sample(self, size, number, text):
        path = self.root / f'sample-{size}-{number}' / 'samples.json'
        path.parent.mkdir(exist_ok=True)
        path.write_text(text)

    def summarize(self, expected):
        result = subprocess.run(['bash', FORI / 'ci/upkeep_samples.sh'], cwd=self.root,
                                env=dict(os.environ, GITHUB_STEP_SUMMARY=str(self.summary)),
                                text=True, capture_output=True)
        self.assertEqual(result.returncode, expected, result.stderr)
        return self.summary.read_text().splitlines(), result.stderr

    def test_all_ten_inputs_reach_the_existing_join_in_sample_order(self):
        lines, errors = self.summarize(0)
        self.assertEqual(errors, '')
        self.assertEqual(lines, [' '.join(f'sample-{size}-{n}/samples.json' for n in range(1, 6))
                                 for size in ('go', 'linux')])

    def test_wrong_fifth_id_is_not_a_complete_panel(self):
        (self.root / 'sample-go-5').rename(self.root / 'sample-go-6')
        lines, errors = self.summarize(1)
        self.assertIn('sample-go-5/samples.json', errors)
        self.assertIn('sample-linux-5/samples.json', lines[-1])

    def test_no_first_panel_still_reports_the_second(self):
        for path in self.root.glob('sample-go-*/samples.json'):
            path.unlink()
        lines, errors = self.summarize(1)
        self.assertIn('got 0', errors)
        self.assertEqual(len(lines), 1)
        self.assertIn('sample-linux-1/samples.json', lines[0])

    def test_bad_join_does_not_suppress_a_peer_or_turn_green(self):
        self.sample('go', 3, 'invalid')
        lines, _ = self.summarize(1)
        self.assertEqual(len(lines), 2)
        self.assertIn('sample-linux-5/samples.json', lines[-1])

    def test_empty_or_extra_input_keeps_summary_red(self):
        self.sample('go', 4, '')
        self.sample('linux', 6, 'valid')
        _, errors = self.summarize(1)
        self.assertIn('sample-go-4/samples.json', errors)
        self.assertIn('got 6', errors)

    def test_hosted_build_is_shared_but_sample_machines_are_not(self):
        workflow = (FORI.parents[1] / '.github/workflows/fori-upkeep.yml').read_text()
        producer, rest = workflow.split('\n  bench-tools:', 1)[1].split('\n  bench:', 1)
        samples, summary = rest.split('\n  summary:', 1)
        self.assertNotIn('vars.', producer + samples)
        self.assertIn("runs-on: &bench-host ${{ startsWith(github.ref_name, 'fori-ci/upkeep-mac-') && "
                      "'macos-26' || 'ubuntu-24.04-arm' }}", producer)
        self.assertIn('compat_clients.sh pack-bench', producer)
        self.assertIn('name: &bench-client upkeep-client-${{ runner.os }}-${{ runner.arch }}', producer)
        self.assertIn('needs: bench-tools\n    runs-on: *bench-host', samples)
        for selector in ('fail-fast: false', 'size: [go, linux]', 'sample: [1, 2, 3, 4, 5]',
                         'name: sample-${{ matrix.size }}-${{ matrix.sample }}',
                         '--pairs 20 --rss-limit 2147483648'):
            self.assertIn(selector, samples)
        order = ['mode: controls', 'name: *bench-client', 'compat_clients.sh restore-bench',
                 'fori-packs-v2-', 'hdiutil create', 'upkeep_bench.py']
        positions = [samples.index(item) for item in order]
        self.assertEqual(positions, sorted(positions))
        self.assertIn('pattern: sample-*', summary)
        self.assertIn('bash crates/fori/ci/upkeep_samples.sh', summary)
