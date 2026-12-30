"""Small offline controls for GitHub step logs and recovery archives."""
from contextlib import redirect_stdout
import hashlib
from io import StringIO
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from zipfile import ZipFile

from recovery_results import COMMANDS, KINDS, audit, job_sections, review


SHA = 'a' * 40
KIND = 'sha256-reftable'
READERS = "both clients read every receipt before and after retry {} ('ENOSPC', 'EIO', 'EACCES', 'SIGKILL')"


def rows(kind=KIND, command='gc'):
    args = COMMANDS[command]
    lines = [
        f"baseline git {kind} {args} ['unlink']", 'site git 1 unlink 1 tmp (deleted)',
        READERS.format('git'), f"baseline linked-fori {kind} {args} ['link', 'unlink']",
        'site linked-fori 1 link 1 .git/reftable/draft.ref',
        'site linked-fori 2 unlink 1 .git/reftable/tmp',
        'PASS table rollback before retry 2 ENOSPC',
        'PASS table rollback before retry 2 EIO',
        'PASS table rollback before retry 2 EACCES',
        READERS.format('linked-fori'), f'PASS {kind} {args} paired recovery',
    ]
    if not kind.endswith('reftable') or command not in ('gc', 'pack-refs'):
        lines[4:9] = ['site linked-fori 1 link 1 .git/objects/private',
                      'site linked-fori 2 unlink 1 .git/objects/tmp']
    return lines


class Recovery(unittest.TestCase):
    def test_rollback_does_not_clear_crash(self):
        lines = rows()
        lines.pop()
        lines.insert(-1, f"WORSE {KIND} gc 2 SIGKILL prepare-table [('orphan', 'draft.ref')]")
        sites, observations = review(lines, KIND, 'gc', 'failure')
        self.assertEqual(sites, {'git': 1, 'linked-fori': 2})
        self.assertEqual(observations, {'PASS table rollback before retry': 3, 'WORSE': 1})
        lines.insert(2, "FAILED CONTROL 1 EIO ('unlink', 1, 'tmp (deleted)') 254 b''")
        lines.insert(-1, 'UNPAIRED 2 EIO prepare-table []')
        lines.insert(-1, f'BOTH INCOMPLETE {KIND} gc 2 ENOSPC prepare-table []')
        _, findings = review(lines, KIND, 'gc', 'failure')
        for label in ('UNPAIRED', 'FAILED CONTROL', 'BOTH INCOMPLETE', 'WORSE'):
            self.assertEqual(findings[label], 1)
        lines.insert(-1, 'UNPAIRED 2 SIGKILL prepare-table []')
        with self.assertRaisesRegex(ValueError, 'conflicting finding'):
            review(lines, KIND, 'gc', 'failure')

    def test_control_status_without_raw_stderr(self):
        lines = rows()[:-1]
        lines.insert(2, "FAILED CONTROL 1 EACCES ('unlink', 1, 'tmp (deleted)') -6 stderr-sha256 " + 'a' * 64)
        _, counts = review(lines, KIND, 'gc', 'failure')
        self.assertEqual(counts['control exit -6'], 1)
        for old, new in (('unlink', 'open'), ('-6', 'missing'), ('-6', '128'), ('a' * 64, 'a' * 63)):
            changed = lines.copy()
            changed[2] = lines[2].replace(old, new)
            with self.assertRaises(ValueError):
                review(changed, KIND, 'gc', 'failure')

    def test_pin_checks_cannot_clear_a_failure(self):
        lines = rows()[:-1]
        lines.insert(-1, "effects linked-fori 2 SIGKILL [('pin', '.keep')]")
        lines.insert(-1, "WORSE sha256-reftable gc 2 SIGKILL publish-pack [('pin', '.keep')]")
        with self.assertRaisesRegex(ValueError, 'missing retained pin'):
            review(lines, KIND, 'gc', 'failure')
        lines.insert(-2, 'PASS retained pin diagnostics and GC receipts 2')
        _, counts = review(lines, KIND, 'gc', 'failure')
        self.assertEqual(counts['WORSE'], 1)
        self.assertEqual(counts['PASS retained pin diagnostics and GC receipts'], 1)

    def test_exact_rollback_boundary(self):
        for i in (6, 7, 8):
            lines = rows()
            lines.pop(i)
            _, counts = review(lines, KIND, 'gc', 'success')
            self.assertEqual(counts['missing rollback evidence'], 1)
        for replacement in ('PASS table rollback before retry 1 EIO', 'PASS table rollback before retry 2 SIGKILL',
                            'PASS table rollback before retry 2 ENOSPC', 'FAILED TABLE ROLLBACK 2 EIO residue'):
            lines = rows()
            lines[7] = replacement
            with self.assertRaises(ValueError):
                review(lines, KIND, 'gc', 'success')

    def test_wrong_or_missing_evidence(self):
        for i in (0, 1, 2, 3, 4, 5, 9, 10):
            lines = rows()
            lines.pop(i)
            with self.subTest(i=i), self.assertRaises(ValueError):
                review(lines, KIND, 'gc', 'success')
        for old, new in (('SIGKILL', 'EIO'), ('linked-fori', 'git'), ('gc ', 'prune '),
                         ('sha256', 'sha1'), ('2 unlink', '3 unlink'), ('draft.ref', 'draft.tmp'),
                         ('--no-detach', '--detach'), ("['unlink']", "['write', 'unlink']")):
            with self.assertRaises(ValueError):
                review([l.replace(old, new) for l in rows()], KIND, 'gc', 'success')
        for status in ('failure', 'cancelled', None):
            with self.assertRaises(ValueError):
                review(rows(), KIND, 'gc', status)
        with self.assertRaises(ValueError):
            review(rows() + ['##[error]Process completed with exit code 1.'], KIND, 'gc', 'success')

    def test_job_sections(self):
        header = f'''##[group]Run python3 "$SUITE/upkeep_faults.py" --kind '{KIND}' --command gc'''
        lines = [header, *rows(), '##[group]Run other', '##[error]unrelated']
        raw = ['2026-12-30T01:00:00.0000000Z ' + line + '\r\n' for line in lines]
        self.assertEqual(job_sections(raw, KIND), {'gc': rows()})
        with self.assertRaises(ValueError):
            job_sections([header + ' --site 1'], KIND)
        with self.assertRaises(ValueError):
            job_sections(raw + raw, KIND)
        with self.assertRaises(ValueError):
            job_sections(raw, 'sha1-files')

    def test_old_single_command_jobs(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)/'42'
            root.mkdir()
            title = f'''Run python3 "$SUITE/upkeep_faults.py" --kind '{KIND}' --command 'gc' '''.strip()
            job = dict(id=7, run_id=42, run_attempt=1, head_sha=SHA, name=f'recovery ({KIND}, gc)',
                       steps=[dict(name=title, conclusion='success')])
            (root/'jobs.json').write_text(json.dumps(dict(total_count=1, jobs=[job])))
            (root/'7.log').write_text('\n'.join(['##[group]' + title, *rows()]))
            with redirect_stdout(StringIO()) as out:
                self.assertFalse(audit(root, SHA))
            self.assertIn('1/20 paired recovery steps verified', out.getvalue())
            other = dict(job, id=8, name=f'recovery ({KIND})')
            (root/'jobs.json').write_text(json.dumps(dict(total_count=2, jobs=[job, other])))
            with redirect_stdout(StringIO()), self.assertRaisesRegex(ValueError, 'duplicate recovery selection'):
                audit(root, SHA)

    def test_snapshot_and_archive_binding(self):
        with TemporaryDirectory() as tmp, redirect_stdout(StringIO()):
            root = Path(tmp)/'42'
            root.mkdir()
            jobs, artifacts = [], []
            for n, kind in enumerate(KINDS):
                steps = [{'name': cmd, 'conclusion': 'success'} for cmd in COMMANDS]
                jobs.append(dict(id=n, run_id=42, run_attempt=1, head_sha=SHA, name=f'recovery ({kind})', steps=steps))
                path = root/f'recovery-{kind}.zip'
                with ZipFile(path, 'w') as z:
                    for cmd in COMMANDS:
                        z.writestr(cmd + '.log', '\n'.join(rows(kind, cmd)))
                artifacts.append(dict(name=path.stem, workflow_run=dict(id=42, head_sha=SHA),
                                      digest='sha256:' + hashlib.sha256(path.read_bytes()).hexdigest()))
            (root/'jobs.json').write_text(json.dumps(dict(total_count=4, jobs=jobs)))
            (root/'artifacts.json').write_text(json.dumps(dict(total_count=4, artifacts=artifacts)))
            self.assertTrue(audit(root, SHA))
            with self.assertRaises(ValueError):
                audit(root, 'b' * 40)
            path.write_bytes(path.read_bytes() + b'changed')
            self.assertFalse(audit(root, SHA))
            path.unlink()
            # Do not silently use a raw log instead of an advertised but missing archive.
            raw = []
            for cmd in COMMANDS:
                raw.append(f'##[group]Run python3 upkeep_faults.py --kind {kind} --command {cmd}')
                raw.extend(rows(kind, cmd))
            (root/f'{n}.log').write_text('\n'.join(raw))
            self.assertFalse(audit(root, SHA))
            (root/'artifacts.json').write_text(json.dumps(dict(total_count=3, artifacts=artifacts[:-1])))
            self.assertTrue(audit(root, SHA))
            jobs[0]['run_attempt'] = 2
            (root/'jobs.json').write_text(json.dumps(dict(total_count=4, jobs=jobs)))
            with self.assertRaises(ValueError):
                audit(root, SHA)


if __name__ == '__main__':
    unittest.main()
