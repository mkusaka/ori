"""Small saved count matrices, with and without shared restores."""
from contextlib import redirect_stdout
from hashlib import sha256
from io import StringIO
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock
from zipfile import ZipFile

from count_jobs import inspect, LEGACY, LIMITS, manifest, RESTORE, shards


HEAD = 'a' * 40
CHECKOUT = 'Run actions/checkout@' + 'b' * 40
DOWNLOAD = 'Run actions/download-artifact@' + 'c' * 40
UPLOAD = 'Run actions/upload-artifact@' + 'd' * 40


def stamp(n):
    return f'2026-01-01T00:00:{n:02d}Z'


class CountJobs(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name) / '27'
        self.root.mkdir()
        self.rows = shards.plan('counts', '')
        self.groups = shards.count_batches(self.rows, '')
        self.jobs = [self.job(group) for group in self.groups]
        self.artifacts = []
        self.reports = []
        for i, panel in enumerate(self.rows):
            self.artifacts.append(dict(name=f"counts-{panel['id']}-{HEAD}", id=200+i,
                                       workflow_run=dict(id=27, head_sha=HEAD)))
            rows = {size + '/' + op: {side: dict(instructions=1, allocations=0, bytes_read=0,
                                                 syscalls={'read': 1}) for side in ('git', 'fori')}
                    for op in panel['ops'].split() for size in ('small', 'middle')}
            self.reports.append(dict(platform='Linux x86_64', limits=LIMITS,
                                     allocation_probe='callgrind-static', rows=rows))
            self.pack(i)

    def job(self, group, legacy=False):
        first = group[0]
        identity = first['id']
        commands = [CHECKOUT, DOWNLOAD, RESTORE, DOWNLOAD]
        if legacy:
            name = f"ci / counts ({identity}, both, {first['ops']})"
            if len(name) > 105:
                name = name[:102] + '...'
            commands.extend([LEGACY, UPLOAD])
        else:
            name = f'ci / counts ({identity})'
            for row in group:
                commands.extend([f"Compare work counts {row['id']}", f"Publish work counts {row['id']}"])
        steps = [dict(name=cmd, started_at=stamp(i), completed_at=stamp(i+1), conclusion='success')
                 for i, cmd in enumerate(commands, 5)]
        return dict(id=100+self.rows.index(first), name=name, run_id=27, head_sha=HEAD, run_attempt=1,
                    labels=['linux'], runner_id=42, status='completed', conclusion='success', steps=steps,
                    created_at=stamp(0), started_at=stamp(5), completed_at=stamp(6+len(steps)))

    def path(self, i):
        return self.root / (self.artifacts[i]['name'] + '.zip')

    def pack(self, i, raw=None, member='counts.json'):
        path = self.path(i)
        with ZipFile(path, 'w') as archive:
            archive.writestr(member, raw or json.dumps(self.reports[i]))
        self.artifacts[i]['digest'] = 'sha256:' + sha256(path.read_bytes()).hexdigest()

    def check(self, expected=True, head=HEAD):
        for name, records in [('jobs', self.jobs), ('artifacts', self.artifacts)]:
            data = {name: records[::-1], 'total_count': len(records)}
            (self.root / (name + '.json')).write_text(json.dumps(data))
        with redirect_stdout(StringIO()) as output:
            self.assertEqual(inspect(self.root, head), expected)
        return output.getvalue()

    def test_named_batches_and_truncated_standalone_jobs_match_same_eight_reports(self):
        out = self.check()
        self.assertIn('observed starts=4 minutes=0.60 span=16s', out)
        self.assertIn('closed-success=4/4 reports=8/8 rows=138 errors=0', out)
        self.assertNotIn('model', out)
        self.jobs = [self.job([panel], True) for panel in self.rows]
        out = self.check()
        self.assertIn('observed starts=8 minutes=0.93 span=12s', out)
        self.assertIn('model starts=4 minutes=0.60 span=16s', out)
        self.assertIn('closed-success=8/8 reports=8/8 rows=138 errors=0', out)
        self.jobs[0]['name'] = self.jobs[0]['name'][:-6] + 'bad...'
        with self.assertRaisesRegex(ValueError, 'matrix'):
            self.check()

    def test_manifest_does_not_close_stale_or_failed_jobs(self):
        for status, verdict in [('in_progress', None), ('completed', 'failure')]:
            self.jobs[2].update(status=status, conclusion=verdict)
            out = self.check(False)
            self.assertIn('closed-success=3/4 reports=5/8', out)
            self.assertNotIn('span=', out)

    def test_reject_wrong_head_attempt_group_pool_and_step_order(self):
        with self.assertRaisesRegex(ValueError, 'head'):
            self.check(head='f'*40)
        job = self.jobs[2]
        for field, value in [('run_attempt', 2), ('labels', ['other']), ('name', 'ci / counts (other)'),
                             ('runner_id', None), ('id', -1)]:
            previous = job[field]
            job[field] = value
            with self.assertRaises(ValueError):
                self.check()
            job[field] = previous
        for i, name in [(0, 'checkout'), (1, 'download'), (2, 'missing'),
                        (6, 'Compare work counts contents-both'), (9, 'Publish work counts read-both')]:
            step = job['steps'][i]
            old = step['name']
            step['name'] = name
            with self.assertRaisesRegex(ValueError, 'inventory'):
                self.check()
            step['name'] = old
        job['steps'][4]['completed_at'] = job['steps'][4]['started_at']
        with self.assertRaisesRegex(ValueError, 'interval'):
            self.check()

    def test_oversized_manifest_rejected_before_read(self):
        path = Mock()
        path.stat.return_value.st_size = (8 << 20) + 1
        with self.assertRaisesRegex(ValueError, 'oversized'):
            manifest(path, 27, HEAD)
        path.read_bytes.assert_not_called()

    def test_report_must_match_static_configuration_and_assignment(self):
        for key in ('platform', 'limits', 'allocation_probe'):
            old = self.reports[0][key]
            self.reports[0][key] = 'other'
            self.pack(0)
            with self.assertRaisesRegex(ValueError, 'platform'):
                self.check()
            self.reports[0][key] = old
        self.pack(0, raw=json.dumps(self.reports[1]))
        with self.assertRaisesRegex(ValueError, 'inventory'):
            self.check()
        self.artifacts[0]['name'] = 'manual-' + self.artifacts[0]['name']
        with self.assertRaisesRegex(ValueError, 'unexpected count artifact'):
            self.check()

    def test_missing_report_vs_replaced_zip_and_wrong_member(self):
        self.path(0).unlink()
        self.assertIn('reports=7/8', self.check(False))
        self.path(0).write_bytes(self.path(1).read_bytes())
        with self.assertRaisesRegex(ValueError, 'digest'):
            self.check()
        self.pack(0, member='other/counts.json')
        with self.assertRaisesRegex(ValueError, 'bounded'):
            self.check()
        self.pack(0, raw='{"rows":{},"rows":{}}')
        with self.assertRaisesRegex(ValueError, 'duplicate'):
            self.check()

    def test_wrong_operation_side_and_metrics_cannot_look_complete(self):
        rows = self.reports[0]['rows']
        key, arms = rows.popitem()
        self.pack(0)
        with self.assertRaisesRegex(ValueError, 'inventory'):
            self.check()
        rows[key] = arms
        del arms['git']
        self.pack(0)
        with self.assertRaisesRegex(ValueError, 'clients'):
            self.check()
        arms['git'] = dict(error='exit 1')
        self.pack(0)
        self.assertIn(key + ':git', self.check(False))
        arms['fori']['instructions'] = True
        self.pack(0)
        with self.assertRaisesRegex(ValueError, 'invalid'):
            self.check()
