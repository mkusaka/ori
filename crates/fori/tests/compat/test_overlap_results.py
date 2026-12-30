"""Controls for incomplete and contradictory overlap evidence."""
from pathlib import Path
from subprocess import CompletedProcess
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch
import zipfile

from overlap import Repo, compare
from overlap_results import CASES, audit, interruptions, pairs, paths
from path_overlap import replay_stops


def transport():
    rows = []
    for scheme in ('http', 'https', 'ssh', 'git'):
        rows.append(f'Transport: {scheme}')
        for op in ('clone', 'fetch', 'push'):
            if op == 'push':
                cuts = 'commands,input-pack,before-status,unpack,report,flush'
            else:
                extra = 'negotiation,' if op == 'fetch' else 'bundle-uri,' if scheme == 'git' else ''
                cuts = f'ls-refs,{extra}section,pack-header,body,trailer,flush'
                if scheme in ('http', 'https'):
                    cuts += ',uri-list,uri-first,uri-second'
            rows.append(f'{scheme} {op} clean refusals: greeting,capabilities,{cuts} control passed')
        rows.append(f'Transport: {scheme} exit 0')
    return rows


def controls():
    rows = '''PASS descriptor limit 256, 1500 refs, update-ref and fetch files
PASS descriptor limit 256, 1500 refs, update-ref and fetch reftable
PASS descriptor limit 256, nested move 1500
PASS skipped move retained peer paths and index, retry succeeded
PASS dirty move preserved edits and path notice without hints
PASS tracking config kept conflicting and independent peer edits
PASS sparse refresh preserved the peer index
PASS archive list retained existing output and symbolic link
PASS nonregular ignore and attribute sources stopped before clean or add
PASS post-save cleanup failure named the saved stash and retained the peer lock
PASS stash cleanup peer dirty
PASS stash cleanup peer clean
PASS stash cleanup peer scoped
PASS stash cleanup peer missing
PASS stash cleanup peer recreated
PASS stash cleanup peer blocker
PASS stash cleanup peer staged
PASS stash cleanup peer staged-delete
PASS stash cleanup peer extra
PASS stash cleanup peer index
PASS stash cleanup peer same-index
PASS stash cleanup peer head
PASS stash cleanup peer outside
PASS stash cleanup retained post-publication peers and respected path scope
PASS stash reservation close EIO before ('close', 6, '.git/index.lock')
PASS stash reservation close EIO after ('close', 10, '.git/index.lock')
PASS hunk reader accepted regular save and refused symlink and pipe
PASS failed directory tool preserved worktree and named edits
PASS nested move retained in-place gitfile edit
PASS prune preserved concurrent index updates and reserved retirement
PASS submodule registration preserved concurrent pin change
PASS fetched sibling rechecked before publication
'''.splitlines()
    for store in ('files', 'reftable'):
        for event in ('''worktree prune --expire 2.days.ago after-create worktrees/linked/gitdir.lock commit --allow-empty -qm peer live
worktree prune --expire 2.days.ago after-create worktrees/linked/gitdir.lock update-ref refs/worktree/peer HEAD^ live
worktree remove ../linked after-create worktrees/linked/gitdir.lock update-ref HEAD HEAD^ live
worktree add --force --detach ../linked HEAD after-create worktrees/linked/gitdir.lock update-ref HEAD HEAD^ live
worktree move --force ../source ../linked after-create worktrees/linked/gitdir.lock update-ref HEAD HEAD^ live
worktree remove --force ../linked after-create worktrees/linked/gitdir.lock update-ref refs/worktree/peer HEAD^ live
worktree prune --expire 2.days.ago rename retired update-ref HEAD HEAD^ blocked''').splitlines():
            rows.append(f'PASS retirement peer {store} {event}')
        late = 'retained' if store == 'files' else 'blocked'
        rows.append(f'PASS retirement peer {store} worktree prune --expire 2.days.ago rename retired '
                    f'update-ref refs/worktree/peer HEAD^ {late}')
        rows.append(f'PASS worktree retirement preserved private refs and logs {store}')
        count = 9 if store == 'files' else 6
        for case in 'stage pinned config parent directory unchanged commit attach current'.split()[:count]:
            rows.append(f'PASS fetched checkout peer {store} {case}')
        rows.append(f'PASS fetched submodule preserved peer checkout {store} {count}')
        for case in 'stage attach config index manifest policy unchanged'.split():
            rows.append(f'PASS local sibling peer {store} {case}')
        rows.append(f'PASS local submodule siblings preserved peer and parent changes {store} 7')
    return rows


def schedules():
    rows = controls()
    for client in ('fori', 'git'):
        for writer in ('mv-batch', 'module-rm-populated', 'module-rm-embedded'):
            for order in ('path first', 'peer first', 'dirty commit first'):
                if order == 'dirty commit first':
                    if writer == 'mv-batch':
                        continue
                    if (client, writer) == ('fori', 'module-rm-embedded'):
                        order = 'external admin move'
                label = repr((client, writer, order))
                rows.extend([f'Planned stops {label} 2', f"{label} 1 ('before', 'index.lock')",
                             f"{label} 2 ('after', 'index.lock')", f'PASS {label}'])
    rows.append('PASS path overlap cleanup')
    return rows


def registry():
    return ['PASS negative: detected missing ref + log with clean fsck',
            *(f'PASS {name}  ' for name in CASES), f'{len(CASES)} pairs, 0 failures, 1.0s']


class Evidence(unittest.TestCase):
    def test_trace_requires_both_apple_arm_slices(self):
        from overlap import TRACE, build_trace

        def compile_trace(args, check):
            self.assertTrue(check)
            self.assertEqual([args[i+1] for i, arg in enumerate(args) if arg == '-arch'], ['arm64', 'arm64e'])
            source, = (Path(arg) for arg in args if str(arg).endswith('.c'))
            self.assertEqual(source.read_bytes(), TRACE.encode())

        with TemporaryDirectory() as tmp, patch('overlap.sys.platform', 'darwin'), patch('overlap.os.uname') as host, \
                patch('overlap.sp.run', side_effect=compile_trace), patch('overlap.sp.check_output') as arches:
            host.return_value.machine = 'arm64'
            arches.return_value = b'arm64\n'
            with self.assertRaisesRegex(RuntimeError, 'missing trace architecture'):
                build_trace(Path(tmp), io_errors=True)
            arches.return_value = b'arm64 arm64e\n'
            self.assertIn('DYLD_INSERT_LIBRARIES', build_trace(Path(tmp), io_errors=True))
            self.assertFalse(list(Path(tmp).glob('*.c')))

    def test_observer(self):
        repo = Repo.__new__(Repo)
        for status, output, valid in [(0, b'refs/heads/main\n', True), (1, b'', True),
                                      (-9, b'', False), (128, b'', False), (0, b'', False), (1, b'x', False)]:
            def run(cmd, cwd=None):
                if cmd == 'symbolic-ref -q HEAD':
                    return CompletedProcess(cmd, status, output, b'')
                return CompletedProcess(cmd, 0, b'', b'')
            repo.run = run
            repo.errors = []
            self.assertEqual(repo.snapshot()['sym'], output)
            self.assertEqual(not repo.errors, valid, status)

    def test_missing_receipt(self):
        self.assertEqual(compare({'peer': None}, {}), ['peer'])
        self.assertEqual(compare({}, {'peer': None}), ['peer'])
        self.assertEqual(compare({'peer': None}, {'peer': None}), [])

    def test_registry(self):
        rows = registry()
        pairs(rows)
        for bad in (rows[1:], rows[:-1], [*rows[:2], *rows[1:2], *rows[3:]],
                    [*rows[:-1], rows[-1].replace('0 failures', '1 failures')]):
            with self.assertRaises(AssertionError):
                pairs(bad)

    def test_path_coverage(self):
        rows = schedules()
        self.assertEqual(paths(rows), '16 path schedules, 32 checkpoints')
        for i, row in enumerate(rows):
            with self.subTest(missing=row), self.assertRaises(AssertionError):
                paths(rows[:i] + rows[i+1:])
            with self.subTest(duplicate=row), self.assertRaises(AssertionError):
                paths(rows[:i] + rows[i:i+1] + rows[i:])

    @patch('path_overlap.print')
    def test_live_stop_requires_the_rename_destination(self, output):
        label = ('fori', 'mv-batch', 'path first')
        baseline = [('before', 'tmp_fori_123_0'), ('rename-after', 'two')]
        for actual in [('rename-before', 'two'), ('rename-after', 'three'), ('rename-after', 'two')]:
            def run(n):
                if n is None:
                    return baseline
                return ('before', 'tmp_fori_456_0') if n == 1 else actual

            output.reset_mock()
            if actual == baseline[-1]:
                replay_stops(label, run)
                output.assert_called_with('PASS', label, flush=True)
            else:
                with self.assertRaisesRegex(AssertionError, 'different stop'):
                    replay_stops(label, run)
                output.assert_called_with(label, 2, baseline[-1], flush=True)
            output.assert_any_call('Planned stops', label, 2, flush=True)

    def test_path_baseline_is_independent_of_pass(self):
        rows = schedules()
        first = len(controls())
        for i, old, new in [(0, ' 2', ' 0'), (0, ' 2', ' 3'), (0, 'fori', 'git'), (1, ' 1 ', ' 2 '),
                            (2, 'after', 'not-a-gate'), (2, 'index.lock', ''), (3, 'path first', 'peer first')]:
            bad = rows.copy()
            bad[first+i] = bad[first+i].replace(old, new)
            with self.subTest(new=new), self.assertRaises(AssertionError):
                paths(bad)
        # A shorter valid baseline is not the same as a lost final checkpoint.
        rows[first] = rows[first].removesuffix(' 2') + ' 1'
        del rows[first+2]
        self.assertEqual(paths(rows), '16 path schedules, 31 checkpoints')

    def test_rule_sources_precede_stash_cleanup(self):
        rows = schedules()
        i = rows.index('PASS nonregular ignore and attribute sources stopped before clean or add')
        pair = rows[i:i+2]
        for replacement in (pair[1:], [rows[i]] + pair, pair[::-1]):
            with self.assertRaises(AssertionError):
                paths(rows[:i] + replacement + rows[i+2:])

    def test_stash_reservations(self):
        rows = schedules()
        for old, new in [('after (', 'before ('), ('10,', '6,'), ('10,', '5,'), ('6,', '0,'),
                         ('EIO', 'ENOSPC'), ("'close'", "'unlink'"), ('.git/index.lock', '.git/index'),
                         ('peer staged-delete', 'peer staged'), ('peer outside', 'peer dirty')]:
            with self.subTest(new=new), self.assertRaises(AssertionError):
                paths([row.replace(old, new) for row in rows])
        paths([row.replace('10,', '11,').replace('6, ', '7, ') if 'reservation' in row else row for row in rows])

    def test_peer_outcomes_are_not_interchangeable(self):
        rows = schedules()
        for old, new in [('HEAD^ retained', 'HEAD^ blocked'), ('HEAD^ blocked', 'HEAD^ live'),
                         ('rename retired', 'after-create worktrees/linked/gitdir.lock'),
                         ('files attach', 'files current'), ('reftable manifest', 'reftable policy')]:
            bad = [line.replace(old, new) for line in rows]
            self.assertNotEqual(bad, rows)
            with self.assertRaises(AssertionError):
                paths(bad)

    def test_path_diagnostics_and_cleanup(self):
        rows = schedules()
        paths(rows[:40] + ['module-rm-populated baseline fori :sub ...'] + rows[40:])
        for bad in (rows + ['late error'], ['FAIL lost peer'] + rows, ['Traceback (most recent call last):'] + rows,
                    [s.replace('256, nested move 1500', '32, nested move 24') for s in rows],
                    [s.replace('checkout reftable 6', 'checkout reftable 5') for s in rows]):
            with self.assertRaises(AssertionError):
                paths(bad)

    def test_transport(self):
        rows = transport()
        self.assertEqual(interruptions(rows), '12 transport groups, 113 interruptions')
        for missing in range(len(rows)):
            with self.assertRaises(AssertionError):
                interruptions(rows[:missing] + rows[missing+1:])
        for drop in ('before-status,', 'unpack,', 'uri-second', 'negotiation,', 'bundle-uri,', 'exit 0'):
            with self.assertRaises(AssertionError):
                interruptions([row.replace(drop, '') for row in rows])

    @patch('overlap_results.print')
    def test_archive(self, _print):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            data = {'overlap.txt': registry(), 'path-overlap.txt': schedules(), 'interrupt.txt': transport()}
            with zipfile.ZipFile(root/'results.zip', 'w') as archive:
                for name, rows in data.items():
                    (root/name).write_text('\n'.join(rows))
                    archive.write(root/name, name)
            audit(root)
            audit(root/'results.zip')
            (root/'interrupt.txt').unlink()
            (root/'overlap.txt').write_text('')
            with self.assertRaisesRegex(AssertionError, 'overlap.txt: .*interrupt.txt:'):
                audit(root)
            with patch.object(zipfile.ZipFile, 'namelist', return_value=[*data, 'interrupt.txt']):
                with self.assertRaisesRegex(AssertionError, 'expected one interrupt.txt'):
                    audit(root/'results.zip')


    @patch('overlap_results.print')
    def test_broken_member_does_not_hide_other_failures(self, output):
        with TemporaryDirectory() as tmp:
            path = Path(tmp)/'results.zip'
            with zipfile.ZipFile(path, 'w', compression=zipfile.ZIP_DEFLATED) as archive:
                archive.writestr('overlap.txt', '\n'.join(registry()))
                archive.writestr('path-overlap.txt', '\n'.join(schedules()))
            data = bytearray(path.read_bytes())
            offset = data.index(b'overlap.txt') + len(b'overlap.txt')
            data[offset] |= 6  # Reserved DEFLATE block type.
            path.write_bytes(data)
            with self.assertRaisesRegex(AssertionError, 'overlap.txt: .*interrupt.txt:'):
                audit(path)
            output.assert_called_once_with('path-overlap.txt', '16 path schedules, 32 checkpoints')


if __name__ == '__main__':
    unittest.main()
