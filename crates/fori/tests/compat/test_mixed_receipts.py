"""Small controls for mixed writer archives; no repository or timed run needed."""
from collections import Counter
import json
from pathlib import Path
import subprocess
import tempfile
from textwrap import dedent
import unittest
import zipfile

from mixed_receipts import audit, check_kills, check_stopped, review


class InterruptLog(unittest.TestCase):
    def test_reference_pair_failure_keeps_stderr_and_status(self):
        self.check_reference_log('Exercise all cross-client reference pairs', 'pairs')

    def test_stopped_branch_failure_keeps_stderr_and_status(self):
        self.check_reference_log('Stop branch writers', 'stopped')

    def test_trace_gate_failure_keeps_stderr_and_status(self):
        self.check_reference_log('Check path and collector stops', 'gates', prefix='trace')

    def test_storage_failure_keeps_stderr_and_status(self):
        self.check_reference_log('Check delayed closes', 'closes', prefix='storage')

    def test_recursive_clone_keeps_stderr_and_status(self):
        self.check_reference_log('Check recursive clone destinations', 'recursive', prefix='clone', folder='net/tls')

    def test_folded_steps_keep_stderr_and_fail_on_script_error(self):
        self.check_reference_log('Stop checkouts during', 'stopped', prefix='switch')
        self.check_reference_log('Verify checkout publication', 'publication', prefix='checkout')

    def test_audit_follows_all_checkpoint_logs(self):
        workflow = (Path(__file__).resolve().parents[4] / '.github/workflows/fori.yml').read_text()
        steps = workflow.split('steps: &overlap-steps')[1].split('\n  overlap-macos:')[0]
        before, after = steps.split('python3 -B crates/fori/tests/compat/overlap_results.py .')
        inventory = before.split('FILES: &overlap-files |')[1].split('run:')[0].split()
        for name in ('overlap', 'path-overlap', 'interrupt', 'trace-gates', 'names-pairs', 'names-stopped',
                     'storage-closes', 'clone-recursive', 'switch-stopped', 'checkout-publication',
                     'import-format', 'helper-export', 'helper-archive', 'push-signing'):
            self.assertIn(f'tee {name}.txt', before)
            self.assertEqual(inventory.count(f'{name}.txt'), 1)
        for name in ('push-capabilities.txt', 'push-groups.txt', 'push-leases.txt', 'push-includes.txt',
                     'push-dry.txt', 'push-exit.txt', 'push-atomic.txt'):
            self.assertIn(f'tee -a {name}', before)
            self.assertEqual(inventory.count(name), 1)
        self.assertIn('if: *checkpoints', before.rsplit('- name:', 1)[1])
        for name in ('helper-options', 'helper-ref-bytes', 'export-branches', 'import-selected',
                     'import-default', 'import-branches', 'import-duplex', 'import-tags', 'import-private', 'import-namespaces',
                     'import-tag-checkout', 'import-bare', 'import-unknown', 'import-revision',
                     'import-local-revision', 'import-direct-head', 'import-unresolved-head', 'import-guess',
                     'import-exact', 'import-exact-set', 'import-exact-default', 'import-mixed', 'import-exact-guess',
                     'export-shared', 'helper-push-options', 'export-options', 'ssh-push', 'receive-close'):
            self.assertEqual(inventory.count(f'{name}.txt'), 1)
        self.assertTrue(after.startswith(' --runner-os "$RUNNER_OS"'))
        self.assertIn('path: *overlap-files', after)

    def check_reference_log(self, title, suite, prefix='names', folder='tests/compat'):
        workflow = (Path(__file__).resolve().parents[4] / '.github/workflows/fori.yml').read_text()
        step = workflow.split('- name: ' + title)[1].split('- name:')[0]
        self.assertIn('shell: bash', step)
        name = f'{prefix}-{suite}.txt'
        self.assertIn(name, [line.strip() for line in workflow.splitlines()])
        script = step.split('run: ')[1]
        stub = 'python3() { echo "$2"; echo "failed pair" >&2; return 128; }\n'
        with tempfile.TemporaryDirectory() as tmp:
            result = subprocess.run(['bash', '-eo', 'pipefail', '-c', stub + script], cwd=tmp,
                                    capture_output=True, timeout=10)
            self.assertEqual(result.returncode, 128)
            self.assertEqual(result.stdout, f'crates/fori/{folder}/{prefix}_{suite}.py\nfailed pair\n'.encode())
            self.assertEqual((Path(tmp)/name).read_bytes(), result.stdout)

    def test_push_signing_is_linux_only_and_keeps_failure_status(self):
        workflow = (Path(__file__).resolve().parents[4] / '.github/workflows/fori.yml').read_text()
        step = workflow.split('- name: Verify recursive push signatures')[1].split('- name:')[0]
        self.assertIn('if: *checkpoints', step)
        self.assertIn('shell: bash', step)
        script = dedent(step.split('run: |')[1])
        stub = '''FORI_GIT='oracle client'
FORI='native client'
python3() { printf '%s\\n' "$@"; echo 'signing failed' >&2; return 128; }
'''
        with tempfile.TemporaryDirectory() as tmp:
            log = Path(tmp)/'push-signing.txt'
            for os_name, code in [('macOS', 0), ('Linux', 128)]:
                result = subprocess.run(['bash', '-eo', 'pipefail', '-c', stub + f'RUNNER_OS={os_name}\n' + script],
                                        cwd=tmp, capture_output=True, timeout=10)
                self.assertEqual(result.returncode, code)
                self.assertEqual(log.exists(), os_name == 'Linux')
            self.assertEqual(log.read_text().splitlines(), ['-Bu', 'crates/fori/tests/compat/push_signing.py',
                             '--upstream', 'oracle client', '--fori', 'native client', '--kind', 'sha1-files',
                             'signing failed'])

    def test_failed_preview_keeps_both_formats_and_refuses_partial_success(self):
        self.check_push_step('Check failed recursive push previews', 'push_signing',
                             [('push-capabilities.txt', '--capability-refusals'), ('push-groups.txt', '--groups')])

    def test_later_lease_controls_keep_both_modes_after_a_failed_producer_or_tee(self):
        self.check_push_step('Check later push leases', 'push_leases',
                             [('push-leases.txt', ''), ('push-leases.txt', '--sources')])

    def test_revoked_integration_runs_both_formats_after_a_failed_producer_or_tee(self):
        self.check_push_step('Check revoked push integration', 'push_includes',
                             [('push-includes.txt', ''), ('push-includes.txt', '--discovery')])

    def test_recursive_push_previews_keep_live_boundaries_after_failure(self):
        self.check_push_step('Check recursive push previews', 'push_dry',
                             [('push-dry.txt', ''), ('push-dry.txt', '--atomic-boundary')])

    def test_receiver_report_failure_does_not_skip_the_second_format(self):
        self.check_push_step('Check tracking edits and receiver reports', 'push_exit',
                             [('push-exit.txt', ''), ('push-exit.txt', '--tracking-config')])

    def test_atomic_refusals_run_both_positions_after_producer_or_log_failure(self):
        self.check_push_step('Check atomic refusals', 'push_atomic',
                             [('push-atomic.txt', ''), ('push-atomic.txt', '--intermediate')])

    def check_push_step(self, title, producer, modes):
        workflow = (Path(__file__).resolve().parents[4] / '.github/workflows/fori.yml').read_text()
        step = workflow.split('- name: ' + title)[1].split('- name:')[0]
        self.assertIn('if: *checkpoints', step)
        self.assertIn('shell: bash', step)
        script = dedent(step.split('run: |')[1])
        stub = '''FORI_GIT='oracle client'
FORI='native client'
python3() { printf '%s\\n' "$@" >&2; [[ $8:$9 != "$fail" ]]; }
tee() { command tee "$@" && [[ $2 != "$fail" ]]; }
'''
        kinds = ('sha1-files', 'sha256-reftable')
        logs = {name for name, _ in modes}
        failures = [f'{kind}:{flag}' for kind in kinds for _, flag in modes]
        for os_name, fail, code in [('macOS', '', 0), ('Linux', '', 0),
                                    *(('Linux', fault, 1) for fault in [*failures, *logs])]:
            with tempfile.TemporaryDirectory() as tmp:
                command = stub + f'RUNNER_OS={os_name}\nfail={fail}\n' + script
                result = subprocess.run(['bash', '-eo', 'pipefail', '-c', command], cwd=tmp,
                                        capture_output=True, timeout=10)
                self.assertEqual(result.returncode, code)
                if os_name == 'macOS':
                    self.assertFalse(list(Path(tmp).iterdir()))
                    continue
                args = ['-Bu', f'crates/fori/tests/compat/{producer}.py', '--upstream', 'oracle client',
                        '--fori', 'native client', '--kind']
                calls = [(name, [*args, kind] + ([flag] if flag else [])) for kind in kinds for name, flag in modes]
                for log in logs:
                    self.assertEqual((Path(tmp)/log).read_text().splitlines(),
                                     [arg for name, call in calls if name == log for arg in call])
                self.assertEqual(result.stdout.decode().splitlines(), [arg for _, call in calls for arg in call])

    def test_archive_helper_runs_both_clients_independently(self):
        workflow = (Path(__file__).resolve().parents[4] / '.github/workflows/fori.yml').read_text()
        steps = [step for step in workflow.split('- name: ') if 'net/tls/helper_archive.py' in step]
        self.assertEqual(len(steps), 2)
        stub = 'python3() { echo "$2 $3"; echo "failed $3" >&2; return 128; }\n'
        with tempfile.TemporaryDirectory() as tmp:
            expected = b''
            for step, client in zip(steps, ('FORI_GIT', 'FORI')):
                self.assertRegex(step, r'if: (?:\$\{\{ !cancelled\(\) \}\}|\*checkpoints)\n')
                self.assertIn('shell: bash', step)
                script = step.split('run: ')[1].splitlines()[0]
                self.assertIn(f'python3 -Bu crates/fori/net/tls/helper_archive.py "${client}"', script)
                result = subprocess.run(['bash', '-eo', 'pipefail', '-c', stub + f'{client}=tool-{client}\n' + script],
                                        cwd=tmp, capture_output=True, timeout=10)
                self.assertEqual(result.returncode, 128)
                expected += f'crates/fori/net/tls/helper_archive.py tool-{client}\nfailed tool-{client}\n'.encode()
                self.assertEqual((Path(tmp)/'helper-archive.txt').read_bytes(), expected)

    def test_failure_keeps_later_schemes_and_stderr(self):
        workflow = Path(__file__).resolve().parents[4] / '.github/workflows/fori.yml'
        step = workflow.read_text().split('- name: Interrupt clone, fetch and push before publication')[1]
        script = dedent(step.split('- name:')[0].split('run: |')[1])
        stub = 'python3() { echo "run $4" >&2; [[ $4 != "$fail" ]] || return 128; }\n'
        for failed in ('', 'http', 'https', 'ssh', 'git'):
            with self.subTest(failed=failed), tempfile.TemporaryDirectory() as tmp:
                result = subprocess.run(['bash', '-e', '-c', stub + script], cwd=tmp, capture_output=True,
                                        env={'RUNNER_OS': 'Linux', 'fail': failed}, timeout=10)
                self.assertEqual(result.returncode, int(bool(failed)), result.stderr)
                self.assertEqual((Path(tmp)/'interrupt.txt').read_bytes(), result.stdout)
                expected = []
                for scheme in ('http', 'https', 'ssh', 'git'):
                    expected.extend([f'Transport: {scheme}', f'run {scheme}',
                                     f'Transport: {scheme} exit {128 if scheme == failed else 0}'])
                self.assertEqual(result.stdout.decode().splitlines(), expected)


class Receipts(unittest.TestCase):
    def setUp(self):
        self.rows = []
        counts = Counter()
        for epoch in range(1, 5):
            def job(op, action=None, name=None, value=None, client='git'):
                item = dict(epoch=epoch, command=[client, *op.split()], start=(epoch-1)*150_000_000_000,
                            end=epoch*150_000_000_000, code=0, out='', receipt=None)
                if action:
                    if op == 'add':
                        item['command'].extend(['--', name])
                    item['expected'] = [action, name, value or str(epoch)*40]
                    item['receipt'] = item['expected'].copy()
                self.rows.append(item)
                counts[client, op, 0] += 1
                return item

            job('add', 'stage', f'entry-{epoch}-0')
            job('add', 'stage', f'entry-{epoch}-1', client='fori')
            job('status')
            job('pack-refs')
            job('reflog expire')
            job('gc')
            job('repack')
            job('commit', 'ref', 'refs/heads/record')
            job('branch', 'ref', f'refs/heads/b{epoch}')
            job('push', 'ref', f'refs/heads/in{epoch}')
            job('fetch', 'fetch', f'refs/heads/out{epoch}', str(epoch-1)*40)
            job('update-ref', 'append', 'refs/heads/cuts')
            job('reflog delete', 'delete', 'refs/heads/cuts', '@{1}')
            if epoch in (2, 3):
                # The cut finishes logging before the new push it consumed.
                action = 'drop' if epoch == 2 else 'pop'
                cut = job('stash '+action, action, 'refs/stash', '1'*40)
                cut['receipt'][2] = str(epoch)*40
                cut['out'] = f"Dropped stash@{{0}} ({cut['receipt'][2]})\n"
            job('stash push', 'stash', 'refs/stash')
        self.depth = [dict(shallow=option, tip='d'*40, fetch=dict(command='fetch', code=0),
                           commit=dict(command='commit', code=0))
                      for option in ('--depth=1', '--deepen=1', '--unshallow')]
        self.log = ('PASS depth, deepen, unshallow with concurrent commits and strict fsck\n'
                    f'epochs 4 seconds 600.0 delays reached 0 results {sorted(counts.items())}\n'
                    'verified sha1-files seed 2001 pack-race False\n')

    def check(self, rows, log):
        review(map(json.dumps, self.depth + rows), log, 'sha1-files', 2001)

    def test_terminal_and_payload(self):
        self.check(self.rows, self.log)
        for bad in (self.log.splitlines()[0], self.log.replace('2001', '2002'),
                    self.log.replace('600.0', '599.0'), self.log.replace('reached 0', 'reached 1')):
            with self.assertRaises(ValueError):
                self.check(self.rows, bad)
        for bad in (self.rows[1:], self.rows + self.rows[-1:],
                    [dict(self.rows[0], receipt=None), *self.rows[1:]],
                    [dict(self.rows[0], command=['fori', 'add', '--', 'entry-1-0']), *self.rows[1:]],
                    [dict(self.rows[1], command=['git', 'add', '--', 'entry-1-1']), *self.rows[1:]]):
            with self.assertRaises(ValueError):
                self.check(bad, self.log)
        cut = next(r for r in self.rows if 'drop' in r['command'])
        cut['out'] = cut['out'].replace('2'*40, '3'*40)
        with self.assertRaisesRegex(ValueError, 'wrong receipt'):
            self.check(self.rows, self.log)

    def test_stale_fetch_and_unreached_delay(self):
        fetch = next(r for r in self.rows if r.get('expected', [])[:2] == ['fetch', 'refs/heads/out2'])
        fetch['expected'][2] = fetch['receipt'][2] = '2'*40
        with self.assertRaisesRegex(ValueError, 'previous commit'):
            self.check(self.rows, self.log)
        fetch['expected'][2] = fetch['receipt'][2] = '1'*40
        fetch['command'][:0] = ['strace', '-e', 'inject=write:delay_enter=20000:when=1']
        with self.assertRaisesRegex(ValueError, 'delay count'):
            self.check(self.rows, self.log)
        fetch['delay_reached'] = True
        self.check(self.rows, self.log.replace('reached 0', 'reached 1'))

    def test_stash_published_before_reset_failure(self):
        push = next(r for r in self.rows if 'push' in r['command'] and 'stash' in r['command'])
        push.update(code=128, out='Saved working directory and index state On shelf: 1\n', receipt=None)
        log = self.log.replace("(('git', 'stash push', 0), 4)",
                               "(('git', 'stash push', 0), 3), (('git', 'stash push', 128), 1)")
        self.check(self.rows, 'epoch 1 stash acknowledged before failure ' + '1'*40 + '\n' + log)
        with self.assertRaisesRegex(ValueError, 'failed stash acknowledgments'):
            self.check(self.rows, log)
        push.update(out='', err='fatal: stash reflog no longer records saved commit ' + '1'*40 + '\n')
        self.check(self.rows, 'epoch 1 stash acknowledged before failure ' + '1'*40 + '\n' + log)
        push['err'] = push['err'].replace('1'*40, '2'*40)
        with self.assertRaisesRegex(ValueError, 'wrong prior stash tip'):
            self.check(self.rows, 'epoch 1 stash acknowledged before failure ' + '1'*40 + '\n' + log)

    def test_disjoint_calls(self):
        for row in self.rows:
            if row['command'][1] == 'add':
                middle = (row['start'] + row['end']) // 2
                row['end' if row['command'][0] == 'git' else 'start'] = middle
        with self.assertRaisesRegex(ValueError, 'no overlapping add'):
            self.check(self.rows, self.log)

    def test_depth(self):
        with self.assertRaisesRegex(ValueError, 'depth prelude'):
            review(map(json.dumps, self.rows), self.log.split('\n', 1)[1], 'sha1-files', 2001)
        self.depth.pop()
        with self.assertRaisesRegex(ValueError, 'depth prelude'):
            self.check(self.rows, self.log)
        self.depth[1]['fetch']['code'] = 128
        with self.assertRaisesRegex(ValueError, 'failed depth fetch'):
            self.check(self.rows, self.log)

    def test_kill_retry(self):
        log = """fault target: fori mixed sha1-files seed: 3001
interposed file calls
kill 0 checkout -- a
inject ('open', 12)
not injected ('open', 12) exit 0
inject ('after-write', 1)
parked ('after-write', 1)
killed ('after-write', 1) stale locks: []
kill count 1 checkout -- a ('after-write', 1)
not injected: 1
recovered 1 kills
"""
        check_kills(log, 'sha1-files', samples=1)
        for before, after in [('kill 0', 'kill 1'), ('parked', 'missing'), ('killed', 'missing'),
                              ('not injected: 1', 'not injected: 0'), ('kill count 1', 'kill count 2'),
                              ('recovered 1', 'recovered 0'), ('killed (', 'killed (wrong')]:
            with self.assertRaises(ValueError):
                check_kills(log.replace(before, after), 'sha1-files', samples=1)

    def test_zip(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp)/'results.zip'
            with zipfile.ZipFile(path, 'w') as archive:
                archive.writestr('run.log', self.log)
            with self.assertRaisesRegex(ValueError, 'receipts.jsonl'):
                audit(path, 'sha1-files', 2001)
            with zipfile.ZipFile(path, 'a') as archive:
                archive.writestr('receipts.jsonl', '\n'.join(map(json.dumps, self.depth + self.rows)))
            audit(path, 'sha1-files', 2001)

    def test_stopped(self):
        stages = ['parent-linked', 'pruned-before-retirement', 'retired', 'verified']
        rows = [dict(stage=s, parent='1'*64, tip='2'*64) for s in stages]
        rows[1].update(size=400, pack='loose-abc.pack')
        check_stopped(map(json.dumps, rows))
        with self.assertRaises(ValueError):
            check_stopped(map(json.dumps, rows[:-1]))
        rows[-1]['tip'] = '3'*64
        with self.assertRaises(ValueError):
            check_stopped(map(json.dumps, rows))


if __name__ == '__main__':
    unittest.main()
