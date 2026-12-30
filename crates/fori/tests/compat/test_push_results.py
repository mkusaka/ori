"""Offline checks for rejected pushes, retained receiver files and tracking retries."""
from collections import Counter
from contextlib import redirect_stdout
from io import StringIO
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from zipfile import ZipFile

import io_delta
import io_errors
import push_results


ARM = 'ubuntu-24.04-arm'
REF = '../source/.git/refs/heads/published'
LOG = '../source/.git/logs/refs/heads/published'
LOCK = '.git/reftable/tables.list.lock'
TMP = '.git/reftable/tmp'
TABLE = '.git/reftable/0x000000000001-0x000000000006-#.ref'


def log(kind='sha1-files', *, maintenance=True):
    events = []
    counts = Counter()
    leaves = Counter()

    def add(phase, op, path):
        counts[op] += 1
        leaves[op, path] += 1
        n = leaves[op, path] if io_errors.unordered_leaf(op, path) else counts[op]
        events.append((phase, (op, n, path)))

    for op in ('write', 'write', 'close'):
        add(None, op, REF + '.lock')
    add(None, 'write', LOG)
    add('reject', 'close', LOG)
    add(None, 'rename', REF)
    if maintenance:
        add('maintenance', 'close', '../source/.git/objects/maintenance.lock')
    if kind.endswith('-files'):
        track = '.git/refs/remotes/origin/published'
        history = '.git/logs/refs/remotes/origin/published'
        for op in ('write', 'write', 'close'):
            add('ref', op, track + '.lock')
        add('log', 'close', history + '.lock')
        add('log', 'write', history)
        add('log', 'close', history)
        add('log', 'rename', track)
    else:
        latest = '.git/reftable/0x000000000006-0x000000000006-#.ref'
        for path in (TMP, LOCK, LOCK, LOCK):
            add('append', 'write', path)
        for path in (LOCK, TMP):
            add('append', 'close', path)
        add('append', 'link', latest)
        add('append', 'rename', '.git/reftable/tables.list')
        if kind == 'sha256-reftable':
            add('guard', 'close', LOCK)
        else:
            for path in (latest + '.lock', TABLE.replace('006-#', '005-#') + '.lock', LOCK):
                add('compact', 'close', path)
            for path in (TMP, LOCK, LOCK):
                add('compact', 'write', path)
            for path in (LOCK, TMP):
                add('compact', 'close', path)
            add('compact', 'link', TABLE)
            add('compact', 'rename', '.git/reftable/tables.list')
    count = 2 * len(events) + counts['write']
    lines = [f'push {kind} baseline {dict(counts)}', 'site targets push ' + json.dumps([e for _, e in events]),
             f'site trials push {count}']
    for full in (True, False):
        for phase, (op, n, path) in events:
            if full and op != 'write':
                continue
            for mode, error in ([('full disk', 28)] if full else [('ENOSPC', 28), ('EIO', 5)]):
                site = (op, n, path, error)
                state = f'PASS retry state push {site}'
                if phase == 'reject':
                    peer = ('close', 5, LOG, error)
                    lines.extend([f'push receiver counterpart {site} Git {peer}', state,
                                  f'verified push receiver retry {site}'])
                elif phase == 'maintenance':
                    lines.extend([f'successful fault fori push {site}', state, f'successful fault Git push {site}',
                                  f'optional in both push {site} {site}'])
                elif phase:
                    pin = f'verified push receiver unchanged through tracking retry {phase} {site}'
                    if full:
                        status = 0 if phase == 'compact' else 128
                        lines.append(f"full disk push fori {site} before status {status} {{'HEAD': '0123456789'}}")
                    if phase == 'compact':
                        target = TABLE.replace('.ref', '.temp') if path == TMP else path
                        peer = ('rename' if op == 'link' else op, n+3, target, error)
                        pair = f'push {site} Git {peer} full {full}'
                        if op == 'close':
                            lines.append(f'successful fault fori push {site}')
                        lines.extend(['verified Git and native maintenance only push [(1, 6)]',
                                      f'verified exact published transaction and pending compaction push {site}', pin])
                        if op == 'close':
                            lines.append(f'successful fault Git push {peer}')
                        lines.extend(['late counterpart ' + pair, state, 'verified late Git retry ' + pair])
                    else:
                        lines.extend([pin, state])
                    if full:
                        lines.append(f"full disk push fori {site} after status 0 {{'HEAD': '0123456789'}}")
                lines.append(f'verified site push {mode} {site}')
    if kind == 'sha1-reftable':
        lines.append("push late retry counts {'verified': 23}")
    return lines + [f'I/O writers 1 planned {count} passed {count} failures 0']


class PushResults(unittest.TestCase):
    def test_distinct_phases_and_independently_numbered_receiver(self):
        for kind, phases in [('sha1-files', dict(ref=8, log=9)), ('sha256-files', dict(ref=8, log=9)),
                             ('sha1-reftable', dict(append=20, compact=23)),
                             ('sha256-reftable', dict(append=20, guard=2))]:
            with self.subTest(kind=kind):
                self.assertEqual(push_results.review(log(kind), kind), dict(rejection=2, maintenance=2, **phases))

    def test_missing_or_displaced_evidence_with_all_ordinary_passes(self):
        lines = log()
        for prefix in ('push receiver counterpart ', 'verified push receiver retry ', 'optional in both push ',
                       'verified push receiver unchanged through tracking retry ref ',
                       'verified push receiver unchanged through tracking retry log '):
            i = next(i for i, line in enumerate(lines) if line.startswith(prefix))
            for bad in (lines[:i] + lines[i+1:], lines[:i+1] + lines[i:],
                        lines[:i] + lines[i+1:-1] + [lines[i], lines[-1]]):
                io_delta.read_log(bad, 'sha1-files', require_targets=True)
                with self.subTest(prefix=prefix), self.assertRaises(ValueError):
                    push_results.review(bad, 'sha1-files')

    def test_full_disk_status_and_head_cannot_come_from_a_one_shot_trial(self):
        kind = 'sha1-reftable'
        lines = log(kind)
        for stage, replacement in [('before status 128', 'before status 0'), ('before status 0', 'before status 128'),
                                   ('after status 0', 'after status 1'), ('0123456789', 'a123456789')]:
            i = next(i for i, line in enumerate(lines) if stage in line)
            for changed in ([], [lines[i].replace(stage, replacement)]):
                with self.subTest(stage=stage), self.assertRaises(ValueError):
                    push_results.review(lines[:i] + changed + lines[i+1:], kind)

    def test_receiver_close_must_match_both_faults_and_the_following_pass(self):
        lines = log()
        i = next(i for i, line in enumerate(lines) if line.startswith('push receiver counterpart '))
        for bad in (lines[i].replace("Git ('close', 5", "Git ('close', 6"),
                    lines[i].replace('28)', '5)'), lines[i].replace(LOG, REF), lines[i+1]):
            with self.assertRaises(ValueError):
                push_results.review(lines[:i] + [bad] + lines[i+1:], 'sha1-files')
        for n in (i+1, i+2, i+3):
            with self.assertRaises(ValueError):
                push_results.review(lines[:n] + lines[n+1:], 'sha1-files')
        with self.assertRaisesRegex((ValueError, RuntimeError), 'receiver maintenance'):
            push_results.review(log(maintenance=False), 'sha1-files')

    def test_foreground_close_must_precede_tracking(self):
        events = [tuple(event) for event in json.loads(log()[1].removeprefix('site targets push '))]
        maintenance = events.pop(6)
        for misplaced in ([maintenance, *events], [*events, maintenance], events[:6] + [maintenance]*2 + events[6:]):
            with self.assertRaisesRegex((ValueError, RuntimeError), 'receiver maintenance'):
                push_results.schedule(misplaced, 'sha1-files')

    def test_verified_retry_with_later_failure_is_not_an_ordinary_pass(self):
        lines = log()
        i = next(i for i, line in enumerate(lines) if line.startswith('verified push receiver retry ')) + 1
        lines[i] = lines[i].replace('verified site ', 'FAIL ') + ' RuntimeError()'
        count = int(lines[-1].split()[4])
        lines[-1] = f'I/O writers 1 planned {count} passed {count-1} failures 1'
        _, sites, _ = io_delta.read_log(lines, 'sha1-files', require_targets=True)
        self.assertEqual(sum(v != 'passed' for v in sites.values()), 1)
        with self.assertRaisesRegex(ValueError, 'without a matching pass'):
            push_results.review(lines, 'sha1-files')

    def test_compaction_needs_the_correct_published_range_and_peer(self):
        kind = 'sha1-reftable'
        lines = log(kind)
        for old, new in [('only push [(1, 6)]', 'only push [(1, 5)]'), ('retry compact', 'retry append'),
                         ('.temp', '.ref'), ("Git ('rename'", "Git ('link'"),
                         ('successful fault Git push', 'successful fault fori push')]:
            bad = [line.replace(old, new) for line in lines]
            self.assertNotEqual(bad, lines)
            io_delta.read_log(bad, kind, require_targets=True)
            with self.assertRaises(ValueError):
                push_results.review(bad, kind)

    def test_assignments_and_siblings(self):
        with TemporaryDirectory() as tmp, redirect_stdout(StringIO()) as output:
            root = Path(tmp)
            assigned = [(name, kind) for (name, kind), writers in io_delta.writer_plan(ARM).items() if 'push' in writers]
            for name, kind in assigned:
                with ZipFile(root/name, 'a') as z:
                    z.writestr(kind + '.log', '\n'.join(log(kind)))
            self.assertTrue(push_results.audit(root, ARM))
            self.assertFalse(push_results.audit(root, 'macos-26'))
            name, kind = assigned[0]
            broken = [line for line in log(kind) if not line.startswith('push receiver counterpart ')]
            with ZipFile(root/name, 'w') as z:
                z.writestr(kind + '.log', '\n'.join(broken))
            with redirect_stdout(StringIO()) as partial:
                self.assertFalse(push_results.audit(root, ARM))
            self.assertEqual(partial.getvalue().count("'rejection': 2"), 3)
            with ZipFile(root/name, 'w') as z:
                z.writestr(kind + '.log', '\n'.join(log(kind)))
            (root/name).rename(root/f'writer-errors-{ARM}-99.zip')
            self.assertFalse(push_results.audit(root, ARM))
            self.assertIn('unassigned push writer', output.getvalue())
            self.assertIn(f'{name} {kind} missing verified push writer', output.getvalue())


if __name__ == '__main__':
    unittest.main()
