"""Fast checks for harness logic, without a runner or release builds."""

import contextlib
import copy
import io
import json
import os
from pathlib import Path
import shutil
import subprocess as sp
import sys
import tempfile
import unittest
from unittest.mock import patch
import bench
import count
import shards


class LoopbackHTTP(unittest.TestCase):
    def setUp(self):
        # Fail at the lookup itself, rather than relying on a slow resolver
        # or a bind timeout to expose it on a particular host.
        for name in ('getfqdn', 'gethostbyaddr'):
            lookup = patch('socket.' + name, side_effect=AssertionError(name))
            lookup.start()
            self.addCleanup(lookup.stop)

    def check_address(self, server):
        self.assertEqual(server.server_address, server.socket.getsockname())
        self.assertEqual(server.server_name, '127.0.0.1')
        self.assertGreater(server.server_port, 0)
        self.assertEqual(server.server_address, (server.server_name, server.server_port))

    def test_profile_entry_points_bind_before_starting_work(self):
        import http_profile
        import net
        import socketserver

        class Bound(Exception):
            pass

        # Exercise both script entry points but stop before any builds,
        # certificate creation, repository setup or measured requests.
        for module, args, handler, threaded in [
            (net, [], net.Body, False),
            (net, ['--tls', '1.3', '--client', 'probe=unused'], net.Body, False),
            (http_profile, ['--a', 'unused', '--b', 'unused', '--smoke'], http_profile.Backend, True),
        ]:
            def activated(server):
                self.check_address(server)
                self.assertIs(server.RequestHandlerClass, handler)
                self.assertEqual(isinstance(server, socketserver.ThreadingMixIn), threaded)
                raise Bound

            with self.subTest(args=args), patch.object(sys, 'argv', [module.__file__, *args]), \
                    patch.object(bench, 'A', create=True), patch.object(bench, 'TINY', create=True), \
                    patch.object(socketserver.TCPServer, 'server_activate', activated), self.assertRaises(Bound):
                module.main()

    def download(self, server, context=None):
        import http.client
        import net
        import threading

        self.check_address(server)
        server.length = len(net.BLOCK)
        server.timeout = 5
        listener = threading.Thread(target=server.handle_request, daemon=True)
        listener.start()
        try:
            if context is None:
                client = http.client.HTTPConnection(*server.server_address, timeout=5)
            else:
                client = http.client.HTTPSConnection(*server.server_address, timeout=5, context=context)
            with contextlib.closing(client):
                client.connect()
                if context is not None:
                    self.assertEqual(client.sock.selected_alpn_protocol(), 'http/1.1')
                client.request('GET', '/body')
                with client.getresponse() as response:
                    self.assertEqual(response.status, 200)
                    self.assertEqual(response.getheader('Connection'), 'close')
                    self.assertEqual(response.read(), net.BLOCK)
        finally:
            listener.join(5)
        self.assertFalse(listener.is_alive())
        return listener

    def test_download_remains_serial_and_serves_the_complete_body(self):
        import net
        import threading

        handlers = []

        class Body(net.Body):
            def do_GET(self):
                handlers.append(threading.current_thread())
                super().do_GET()

        with net.HTTPServer(('127.0.0.1', 0), Body) as server:
            listener = self.download(server)
            self.assertEqual(handlers, [listener])

    def test_smart_http_accepts_another_client_during_keep_alive(self):
        import http.client
        import http_profile
        import threading

        requests = []

        def backend(cmd, *, input, env, timeout):
            requests.append((threading.current_thread(), env['REQUEST_METHOD'], input))
            return b'Content-Type: application/octet-stream\r\n\r\nreply'

        with http_profile.ThreadingHTTPServer(('127.0.0.1', 0), http_profile.Backend) as server, \
                patch.object(bench, 'A', create=True), patch.object(http_profile.sp, 'check_output', backend):
            self.check_address(server)
            server.events = []
            server.repo = Path('unused')
            listener = threading.Thread(target=server.serve_forever, args=(0.01,), daemon=True)
            listener.start()
            try:
                with contextlib.closing(http.client.HTTPConnection(*server.server_address, timeout=5)) as first, \
                        contextlib.closing(http.client.HTTPConnection(*server.server_address, timeout=5)) as second:
                    for client, method, path, body in [
                        (first, 'GET', '/info/refs', None),
                        (second, 'GET', '/info/refs', None),
                        (first, 'POST', '/git-upload-pack', b'payload'),
                    ]:
                        client.request(method, path, body)
                        with client.getresponse() as response:
                            self.assertEqual(response.status, 200)
                            self.assertEqual(response.read(), b'reply')
            finally:
                server.shutdown()
                listener.join(5)
            self.assertFalse(listener.is_alive())
            self.assertEqual([(m, b) for _, m, b in requests], [('GET', b''), ('GET', b''), ('POST', b'payload')])
            a, b, c = (thread for thread, _, _ in requests)
            self.assertIs(a, c)
            self.assertIsNot(a, b)
            self.assertTrue(a.daemon and b.daemon)
            one, two, three = server.events
            self.assertEqual(one['port'], three['port'])
            self.assertNotEqual(one['port'], two['port'])
            self.assertEqual([e['sent'] for e in server.events], [0, 0, 7])

    @unittest.skipUnless(shutil.which('openssl'), 'TLS fixture requires openssl')
    def test_body_certificate_verifies_for_numeric_loopback(self):
        import net
        import ssl

        help_text = sp.run(['openssl', 'req', '-help'], stdout=sp.PIPE, stderr=sp.STDOUT).stdout
        if b'-addext' not in help_text:
            self.skipTest('TLS fixture requires openssl req -addext')
        with tempfile.TemporaryDirectory() as tmp, net.HTTPServer(('127.0.0.1', 0), net.Body) as server:
            root = Path(tmp)
            net.tls_setup(root, '1.2', server)
            context = ssl.create_default_context(cafile=str(root / 'ca.pem'))
            context.verify_flags |= ssl.VERIFY_X509_STRICT
            context.set_alpn_protocols(['http/1.1'])
            self.download(server, context)

    def test_https_clone_listener_keeps_bound_address_after_tls_wrap(self):
        import http_profile
        import runpy
        import ssl

        # clone_cost imports the server from http_profile and adds its own
        # import paths. Don't leak its compatibility modules into other tests.
        script = Path(__file__).resolve().parents[1] / 'net/tls/clone_cost.py'
        with patch.object(sys, 'path', sys.path.copy()), patch.dict(sys.modules):
            clone = runpy.run_path(str(script))
        self.assertIs(clone['ThreadingHTTPServer'], http_profile.ThreadingHTTPServer)
        self.assertTrue(issubclass(clone['Timed'], http_profile.Backend))
        with clone['ThreadingHTTPServer'](('127.0.0.1', 0), clone['Timed']) as server:
            self.check_address(server)
            address = server.server_address
            context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            server.socket = context.wrap_socket(server.socket, server_side=True)
            self.check_address(server)
            self.assertEqual(server.server_address, address)

    def test_failed_bind_cannot_report_an_unbound_port(self):
        import http_profile
        import net

        with net.HTTPServer(('127.0.0.1', 0), net.Body) as owner:
            for cls in (net.HTTPServer, http_profile.ThreadingHTTPServer):
                with self.subTest(server=cls), self.assertRaises(OSError):
                    with cls(owner.server_address, net.Body):
                        self.fail('second server acquired the listening port')


class Measurement(unittest.TestCase):
    def test_git_instruction_limits_use_child_inclusive_counts(self):
        arm = dict(instructions=100, allocations=0, bytes_read=0, syscalls={})
        current = dict(platform='Darwin arm64', limits='fixture',
                       rows={'fetch': {'git': arm, 'fori': dict(arm, instructions=150)}})
        limits = {'git_instructions_percent': {'default': 103}}
        with contextlib.redirect_stdout(io.StringIO()) as output:
            count.report(current, {}, limits)
            current['platform'] = 'Linux aarch64'
            with self.assertRaisesRegex(SystemExit, '150% of Git'):
                count.report(current, {}, limits)
        self.assertIn('exclude child processes', output.getvalue())

    def test_count_template(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp)
            sp.run([os.getenv('FORI_GIT', 'git'), 'init', '-q', repo], check=True)
            count.check_template(repo)
            exclude = repo / '.git/info/exclude'
            exclude.write_bytes(b'#' * exclude.stat().st_size)
            with self.assertRaisesRegex(RuntimeError, 'info/exclude'):
                count.check_template(repo)
            exclude.unlink()
            with self.assertRaisesRegex(RuntimeError, 'info/exclude'):
                count.check_template(repo)

    def test_untracked_snapshot_reuse(self):
        with tempfile.TemporaryDirectory() as tmp, contextlib.chdir(tmp):
            root = Path.cwd()
            Path('.git').mkdir()
            Path('.git/index').write_bytes(b'UNTR')
            opened = iter([4, 4, 4, 1])

            def status(cmd, env):
                event = dict(category='read_directory', key='opendir', value=next(opened))
                with open(env['GIT_TRACE2_EVENT'], 'a') as trace:
                    print(json.dumps(event), file=trace)
                return b''

            def save(ref):
                return lambda: restored.append(ref)

            restored = []
            with patch('time.sleep'), patch.object(bench.sp, 'check_output', side_effect=status):
                with self.assertRaisesRegex(RuntimeError, 'no reuse'):
                    bench.prime_cache(root, 'git', ['status'], b'', save)
                rows, _ = bench.prime_cache(root, 'git', ['status'], b'', save)
            self.assertEqual(restored, ['untrackedCache', 'untrackedCache'])
            self.assertEqual(rows['reuse']['opendir'], 1)

    def test_status_index_entries(self):
        import status_age

        def entry(mode, path, second, width):
            return (mode + b' ' + b'a' * width + b' 0\t' + path + b'\0  ctime: 1:3\n  mtime: '
                    + str(second).encode() + b':2\n  dev: 1\tino: 2\n  uid: 3\tgid: 4\n  size: 7\tflags: 0\n')

        for width in (40, 64):
            raw = (entry(b'100644', b'a\n\tb', 8, width) + entry(b'100755', b'x', 10, width)
                   + entry(b'120000', b'link', 11, width) + entry(b'160000', b'sub', 12, width))
            files = status_age.entries(lambda *args: raw)
            self.assertEqual(files, {'a\n\tb': (8, 7, b'100644 ' + b'a' * width),
                                     'x': (10, 7, b'100755 ' + b'a' * width)})
            with self.assertRaisesRegex(ValueError, 'duplicate regular'):
                status_age.entries(lambda *args: raw + raw)
            with self.assertRaisesRegex(ValueError, 'unexpected index'):
                status_age.entries(lambda *args: raw[:-1])
            with tempfile.TemporaryDirectory() as tmp, patch.object(status_age, 'INDEX', Path(tmp) / 'index'):
                status_age.INDEX.touch()
                os.utime(status_age.INDEX, (10, 10.5))
                import hashlib
                first = b'100644 ' + b'a' * width + b' 7\ta\n\tb\0'
                last = b'100755 ' + b'a' * width + b' 7\tx\0'
                self.assertEqual(status_age.observe(files), dict(files=2, racy=1, racy_bytes=7,
                                 tracked_sha256=hashlib.sha256(first + last).hexdigest(),
                                 eligible_sha256=hashlib.sha256(last).hexdigest()))

    def test_status_eligibility_identity(self):
        import status_age

        with tempfile.TemporaryDirectory() as tmp, patch.object(status_age, 'INDEX', Path(tmp) / 'index'):
            status_age.INDEX.touch()
            os.utime(status_age.INDEX, (10, 10.999))
            path = os.fsdecode(b'a\xff\t\n')
            identity = b'100644 ' + b'a' * 40
            files = {path: (9, 7, identity), 'b': (10, 7, identity)}
            original = status_age.observe(files)
            # Same totals and same tree, different path crosses the boundary.
            swapped = status_age.observe({path: (10, 7, identity), 'b': (9, 7, identity)})
            self.assertEqual(original['tracked_sha256'], swapped['tracked_sha256'])
            self.assertNotEqual(original['eligible_sha256'], swapped['eligible_sha256'])
            self.assertEqual(original, status_age.observe({path: (8, 7, identity), 'b': (11, 7, identity)}))
            for changed in [(10, 8, identity), (10, 7, b'100755 ' + b'a' * 40), (10, 7, b'100644 ' + b'b' * 40)]:
                other = status_age.observe(dict(files, b=changed))
                for key in ('eligible_sha256', 'tracked_sha256'):
                    self.assertNotEqual(original[key], other[key])

    def test_status_age_controls(self):
        import join
        import status_age
        from types import SimpleNamespace

        git = Path(os.getenv('FORI_GIT', 'git'))
        with tempfile.TemporaryDirectory() as tmp, contextlib.chdir(tmp), patch.dict(os.environ), \
                patch.object(bench, 'A', git, create=True), patch.object(bench, 'TINY', True), \
                patch.object(bench, 'LINUX', True), patch.object(bench, 'machine', return_value={'cpu': 'test'}):
            root = Path.cwd()
            bench.environment(root)
            args = SimpleNamespace(size='small', cache=root, b=git, replica=2, pairs=2, exe=None)
            observations = []

            def measure(*args, **kwargs):
                observations.append((status_age.INDEX.stat().st_mtime_ns, status_age.INDEX.read_bytes()))
                return dict(wall_ns=1, cpu_s=1, rss_bytes=1)

            def opens(cmd, trace, files):
                self.assertEqual(len(observations), 12)
                return status_age.observe(files)['racy']

            with patch.object(bench, 'measure', side_effect=measure), \
                    patch.object(status_age, 'tracked_opens', side_effect=opens):
                rows = status_age.collect(args, root)
            self.assertEqual([r['reference'] for r in rows], ['settled', 'racy', 'original'])
            self.assertEqual(len({data for _, data in observations}), 1)
            self.assertGreater(min(t for t, _ in observations[:4]), max(t for t, _ in observations[4:8]))
            self.assertEqual(rows[0]['index_age']['racy'], 0)
            self.assertEqual(rows[1]['tracked_opens'], dict(a=110, b=110))
            self.assertEqual(len({r['index_age']['tracked_sha256'] for r in rows}), 1)
            self.assertEqual(rows[1]['index_age']['eligible_sha256'], rows[1]['index_age']['tracked_sha256'])
            self.assertNotEqual(rows[0]['index_age']['eligible_sha256'], rows[1]['index_age']['eligible_sha256'])
            with contextlib.redirect_stdout(io.StringIO()) as out:
                join.age_report([{r['name']: r for r in rows}])
            self.assertIn('|110/110|330|110/110|', out.getvalue())

    def test_tracked_opens(self):
        import status_age

        with tempfile.TemporaryDirectory() as tmp, contextlib.chdir(tmp):
            trace = Path('opens')
            trace.write_text(''.join(f'  7 0.001 openat(AT_FDCWD, "x", O_RDONLY) = 3<{Path.cwd()}/{path}>\n'
                                     for path in ['x', 'x', '.git/index', 'y']))
            with patch.object(status_age.sp, 'check_output', return_value=b''):
                self.assertEqual(status_age.tracked_opens(['git'], trace, {'x', 'z'}), 1)

    def test_status_age_panel(self):
        import join

        ref = 'fori-ci/bench-age-1'
        output = sp.check_output([sys.executable, bench.HERE / 'shards.py', 'bench', '--runners'],
                                 env=dict(os.environ, GITHUB_REF_NAME=ref, OPS='show'), text=True)
        plan = {k: json.loads(v) for k, v in (line.split('=', 1) for line in output.splitlines())}
        self.assertEqual(plan['runners'], shards.runners('main'))
        self.assertEqual([(s['size'], s['ops']) for s in plan['shards']],
                         [('small', 'status-clean'), ('go', 'status-clean')])
        runs = [dict(head_sha='x', head_branch=ref, path='fori-bench.yml')]
        with patch.object(join.sp, 'check_output', return_value=json.dumps([dict(workflow_runs=runs)])) as api:
            self.assertEqual(list(join.artifacts('x')), [])
            self.assertEqual(api.call_count, 1)

    def test_status_cache_does_not_replace_fixture_cache(self):
        import hour_compare

        git = shutil.which(os.getenv('FORI_GIT', 'git'))
        with tempfile.TemporaryDirectory() as tmp, contextlib.chdir(tmp), patch.dict(os.environ), \
                patch.object(bench, 'A', Path(git), create=True), patch.object(bench, 'TINY', True), \
                patch.object(bench, 'launcher'), patch.object(bench, 'machine', return_value={'cpu': 'test'}), \
                patch.object(bench, 'fixture', wraps=bench.fixture) as fixture, \
                patch.object(bench, 'measure', return_value=dict(wall_ns=1)), \
                patch.object(bench, 'prime_cache', side_effect=lambda root, a, cmd, out, save, name='uc': ({}, save(name))), \
                patch.object(sys, 'argv', ['bench', '--a', git, '--b', git, '--json', 'samples.json',
                                           '--ops', 'status-clean', '--sizes', 'small', 'go', '--cache', 'packs']):
            bench.main()
            self.assertEqual([call.args[2] for call in fixture.call_args_list], [Path.cwd() / 'packs'] * 2)
            rows = json.loads(Path('samples.json').read_bytes())
            self.assertEqual([row.get('index_age', {}).get('files') for row in rows], [110, None, 110, None])
            for row in rows[::2]:
                self.assertIn('eligible_sha256', row['index_age'])
                self.assertIn('tracked_sha256', row['index_age'])
            hour_compare.check_status_age([{row['name']: row for row in rows}])

    def test_linked_indexes(self):
        with tempfile.TemporaryDirectory() as tmp, contextlib.chdir(tmp):
            tracked = Path("tracked")
            tracked.touch()
            original = tracked.stat().st_mtime_ns
            main = Path(".git/index")
            linked = [Path(".git/worktrees") / str(i) / "index" for i in range(20)]
            for index in [main, *linked]:
                index.parent.mkdir(parents=True, exist_ok=True)
                index.touch()
                os.utime(index, (1, 1))
            count.stabilize_indexes("status-clean")
            self.assertTrue(all(index.stat().st_mtime == 1 for index in linked))
            count.stabilize_indexes("status-20")
            self.assertTrue(
                all(index.stat().st_mtime_ns > original for index in [main, *linked])
            )
            self.assertEqual(tracked.stat().st_mtime_ns, original)
            linked.pop().unlink()
            with self.assertRaisesRegex(RuntimeError, "found 19"):
                count.stabilize_indexes("status-20")
            for index in linked[1:]:
                index.unlink()
            count.reset_remove_index(racy=True)
            self.assertLess(linked[0].stat().st_mtime_ns, original)
            count.reset_remove_index(racy=False)
            self.assertGreater(linked[0].stat().st_mtime_ns, original)

    def test_candidate_identity(self):
        import hashlib
        import hour_compare as hc

        with tempfile.TemporaryDirectory() as tmp:
            binary = Path(tmp) / 'candidate'
            binary.write_bytes(b'first')
            link = binary.with_name('release')
            link.symlink_to(binary.name)
            first = dict(host=bench.machine(link))
            binary.write_bytes(b'second')
            second = dict(host=bench.machine(link))
        self.assertEqual(hc.candidate([first, first]), hashlib.sha256(b'first').hexdigest())
        self.assertEqual(hc.candidate([second]), hashlib.sha256(b'second').hexdigest())
        self.assertEqual(hc.candidate([{}, dict(host={})]), 'not recorded')
        for other in [second, {}, dict(host={})]:
            with self.assertRaisesRegex(ValueError, 'mixed or incomplete'):
                hc.candidate([first, other])
        for digest in [None, 1, 'a' * 63, 'x' * 64, 'a' * 64 + '\n']:
            with self.assertRaisesRegex(ValueError, 'invalid candidate'):
                hc.candidate([dict(host=dict(candidate_sha256=digest))])

    def test_hosted_schedule(self):
        import hour_compare as hc

        run = 10, 'b' * 40

        def stamp(second):
            return f'2026-01-01T00:00:{second:02}Z'

        def job(n, name):
            steps = [dict(name='Run ./crates/fori/ci', started_at=stamp(11), completed_at=stamp(16)),
                     dict(name='Run bash crates/fori/ci/compat_clients.sh restore-bench'),
                     dict(name='Run actions/upload-artifact@version', completed_at=stamp(20 + n))]
            return dict(id=n, run_id=run[0], head_sha=run[1], name=name, labels=['ubuntu-24.04-arm'],
                        runner_group_id=0, status='completed', conclusion='success',
                        created_at=stamp(5), started_at=stamp(5 + n), completed_at=stamp(25),
                        steps=[dict(s, conclusion='success') for s in steps])

        jobs = [dict(job(0, 'profile-tools'), created_at=stamp(1), completed_at=stamp(5), steps=[])]
        jobs.extend(job(i, f'transfer ({size})') for i, size in enumerate(('small', 'go', 'go-200'), 1))
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)

            def check(snapshot, panel='transfer', missing=0):
                inventory = dict(jobs=snapshot, total_count=len(snapshot) + missing)
                (root / 'jobs.json').write_text(json.dumps(inventory))
                with contextlib.redirect_stdout(io.StringIO()) as out:
                    hc.schedule(root, panel, run)
                return out.getvalue()

            result = check(jobs[::-1])
            self.assertIn('profile-tools 0: wait 4s', result)
            self.assertIn('wait median/max 2/3s, CI action median 5s, first job creation to last upload 22s', result)
            with self.assertRaisesRegex(ValueError, 'incomplete job snapshot'):
                check(jobs, missing=1)
            for snapshot in (jobs[1:], jobs[:-1], jobs + jobs[:1], jobs + jobs[1:2]):
                with self.assertRaises(ValueError):
                    check(snapshot)
            for change in [dict(run_id=11), dict(head_sha='c' * 40), dict(id=2), dict(labels=['other']),
                           dict(runner_group_id=1), dict(status='in_progress'), dict(conclusion='cancelled'),
                           dict(started_at=stamp(4)), dict(completed_at=stamp(19)), dict(steps=[])]:
                with self.assertRaises(ValueError):
                    check([*jobs[:-1], dict(jobs[-1], **change)])

            for system, matrix, build in [('ubuntu-24.04-arm', 'sample', 'linux-tools'),
                                          ('macos-26', 'sample-macos', 'macos-tools')]:
                samples = [dict(jobs[0], name=build, labels=[system])]
                for i in range(1, 6):
                    for shard in shards.hour():
                        name = f"{matrix} ({system}, {i}, 20, {shard['id']}, {shard['size']}, ...)"
                        samples.append(dict(job(1, name), id=len(samples), labels=[system]))
                self.assertIn(f'10 hosted {system} jobs', check(samples, system))
                with self.assertRaisesRegex(ValueError, 'duplicate job'):
                    check([*samples[:-1], samples[1]], system)
                legacy = [dict(s, name=s['name'].replace('sample-macos', 'sample'), steps=s['steps'][::2])
                          for s in samples[1:]]
                self.assertIn(f'10 hosted {system} jobs', check(legacy, system))

    def test_pilot_placement(self):
        import hour_compare as hc
        system = 'ubuntu-24.04-arm'
        run = 42, 'c' * 40
        def job(name, number, pool):
            def stamp(s):
                return f'2026-01-01T00:00:{s:02}Z'
            steps = ['Run ./crates/fori/ci', 'Run bash crates/fori/ci/compat_clients.sh restore-bench',
                     'Bind returned samples to the restored client', 'Run actions/upload-artifact@version']
            return dict(id=number, run_id=run[0], head_sha=run[1], name=name, runner_id=number + 100,
                        head_branch='fori-ci/bench-hour-pilot-pool-1', run_attempt=1,
                        labels=['configured' if pool else system], runner_group_id=int(pool),
                        status='completed', conclusion='success', created_at=stamp(0), started_at=stamp(1),
                        completed_at=stamp(30), steps=[dict(name=step, conclusion='success', number=i + 1,
                                                           started_at=stamp(i * 3 + 3), completed_at=stamp(i * 3 + 4))
                                                       for i, step in enumerate(steps)])
        jobs = [job('linux-tools', 1, False), job('hour-linux', 2, True)]
        for shard in shards.hour():
            for i in range(1, 6):
                name = f"sample ({system}, {i}, 20, {shard['id']}, {shard['size']}, ...)"
                jobs.append(job(name, len(jobs) + 1, True))
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            def check(items, source='pool', label='configured'):
                (root / 'jobs.json').write_text(json.dumps(dict(jobs=items, total_count=len(items))))
                with contextlib.redirect_stdout(io.StringIO()) as out:
                    hc.schedule(root, system, run, source=source, pool_label=label)
                return out.getvalue()
            self.assertIn('10 configured ARM pool jobs, group 1', check(jobs[::-1]))
            hosted = [dict(j, head_branch='fori-ci/bench-hour-pilot-hosted-1', labels=[system], runner_group_id=0)
                      for j in jobs]
            self.assertIn('10 hosted ubuntu-24.04-arm jobs', check(hosted, 'hosted'))
            with self.assertRaises(ValueError):
                check(hosted)
            with self.assertRaises(ValueError):
                check(jobs, label='different')
            skipped = dict(jobs[0], name='sample-macos', id=99, runner_id=None, conclusion='skipped')
            self.assertIn('10 configured ARM pool jobs', check([*jobs, skipped]))
            for broken in (jobs[1:], [jobs[0], *jobs[2:]], jobs[:-1], jobs + jobs[1:2],
                           [*jobs, dict(skipped, status='queued', conclusion=None)]):
                with self.assertRaises(ValueError):
                    check(broken)
            for step, change in [(1, dict(conclusion='failure')), (1, dict(number=3)),
                                 (1, dict(name='Run bash crates/fori/ci/compat_clients.sh restore-profile')),
                                 (2, dict(started_at='2026-01-01T00:00:05Z')), (2, dict(conclusion='failure')),
                                 (3, dict(started_at='2026-01-01T00:00:08Z'))]:
                broken = copy.deepcopy(jobs)
                broken[-1]['steps'][step].update(change)
                with self.assertRaises(ValueError, msg=change):
                    check(broken)
            for index, change in [(0, dict(labels=['configured'], runner_group_id=1)),
                                  (1, dict(conclusion='failure')), (1, dict(id=1)),
                                  (2, dict(head_branch='fori-ci/bench-hour-pilot-hosted-1')),
                                  (2, dict(runner_group_id=0)), (2, dict(runner_group_id=2)),
                                  (2, dict(labels=[system])), (2, dict(run_attempt=2)),
                                  (2, dict(runner_id=0)), (2, dict(status='queued')),
                                  (2, dict(steps=jobs[2]['steps'][:2] + jobs[2]['steps'][3:]))]:
                broken = jobs.copy()
                broken[index] = dict(jobs[index], **change)
                with self.assertRaises(ValueError, msg=change):
                    check(broken)

    def test_status_age_panel_validation(self):
        import hashlib
        import hour_compare as hc

        key = 'go/status-clean/plain'
        empty = hashlib.sha256(b'').hexdigest()
        counts = dict(files=2, racy=1, racy_bytes=0)
        age = dict(counts, tracked_sha256='a' * 64, eligible_sha256='b' * 64)

        def job(value):
            return {key: dict(index_age=value)}

        hc.check_status_age([{key: {}}])
        hc.check_status_age([job(counts)])
        hc.check_status_age([job(age), job(dict(age, racy=0, eligible_sha256=empty)),
                             job(dict(age, racy=2, eligible_sha256='a' * 64))])
        for change in [dict(files=0), dict(racy=3), dict(files=True), dict(racy_bytes=-1),
                       dict(racy_bytes=2**32), dict(racy=0, racy_bytes=1, eligible_sha256=empty),
                       dict(tracked_sha256=empty), dict(eligible_sha256=empty), dict(eligible_sha256=None),
                       dict(eligible_sha256='a' * 64), dict(tracked_sha256='g' * 64), dict(eligible_sha256='ab')]:
            with self.assertRaisesRegex(ValueError, 'index age', msg=change):
                hc.check_status_age([job(dict(age, **change))])
        for other in [{key: {}}, job(None), job(counts), job(dict(counts, tracked_sha256='a' * 64)),
                      job(dict(age, racy_bytes=7)), job(dict(age, files=3)), {'go/show/plain': dict(index_age=age)}]:
            with self.assertRaisesRegex(ValueError, 'index age'):
                hc.check_status_age([job(age), other])

    def test_hour_status_age_comparison(self):
        import hour_compare as hc

        name = 'go/status-clean/plain'
        counts = dict(files=2, racy=1, racy_bytes=7)
        age = dict(counts, tracked_sha256='a' * 64, eligible_sha256='b' * 64)

        def job(cpu, value):
            arm = dict(wall_ns=1000000, cpu_s=.001, rss_bytes=1024)
            row = dict(host=dict(cpu=cpu), pairs=[dict(a=dict(arm, wall_ns=2000000), b=arm)])
            if value is not None:
                row['index_age'] = value
            return {name: row}

        def report(before, after):
            with contextlib.redirect_stdout(io.StringIO()) as out:
                hc.status_report(before, after)
            return out.getvalue()

        first = job('A', age)
        swapped = job('A', dict(age, eligible_sha256='c' * 64))
        for other in [swapped, job('B', age), job('A', dict(age, tracked_sha256='c' * 64)),
                      job('A', counts), job('A', None), job(None, age)]:
            output = report([first], [other])
            self.assertIn('No confirmed common eligibility set', output)
            self.assertIn('|old|1|go/status-clean/plain|A|1/2|7|1|2.000|1.000|', output)
        output = report([first, first], [swapped, first])
        self.assertIn('1 (2/1)', output)
        self.assertIn('|new|1|go/status-clean/plain|A|1/2|7|2|', output)
        self.assertNotIn('a' * 64, output)

        with contextlib.redirect_stdout(io.StringIO()) as out:
            hc.by_cpu([first], [job('B', age)], False)
        self.assertIn('|old|1|go/status-clean/plain|A|1/2|7|', out.getvalue())
        self.assertIn('|new|1|go/status-clean/plain|B|1/2|7|', out.getvalue())
        self.assertNotIn('Git ms', out.getvalue())
        self.assertNotIn('2.000', out.getvalue())

    def test_hour_comparison_inputs(self):
        import hashlib
        import hour_compare
        import zipfile

        platform = 'ubuntu-24.04-arm'
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            manifest = root / 'artifacts.json'
            items = []
            ops = {label: (group, starts) for group, label, _, _, starts in bench.OPS}
            for shard in shards.hour():
                for i in range(1, 6):
                    name = f"raw-{platform}-{i}-{shard['id']}"
                    rows = []
                    for op in shard['ops'].split():
                        group, starts = ops[op]
                        arm = dict(wall_ns=100, server_ns=20, server_calls=1)
                        rows.append(dict(name=f"{shard['size']}/{op}/plain", group=group, starts=starts,
                                         state='ok', cold=False, reference='plain', pairs=[dict(a=arm, b=arm)] * 20))
                    path = root / (name + '.zip')
                    with zipfile.ZipFile(path, 'w') as archive:
                        archive.writestr('samples.json', json.dumps(rows))
                    items.append(dict(name=name, id=len(items) + 1, workflow_run=dict(id=123, head_sha='a' * 40),
                                      digest='sha256:' + hashlib.sha256(path.read_bytes()).hexdigest()))

            def load(artifacts):
                manifest.write_text(json.dumps(dict(artifacts=artifacts)))
                return hour_compare.load(root, platform)

            run, jobs = load(items[::-1])
            self.assertEqual(run, (123, 'a' * 40))
            self.assertEqual(len(jobs), 10)
            fetch = 'go/fetch-ssh-little/plain'
            self.assertEqual(jobs[-1][fetch]['_archive'], path.name)
            count = 'linux/rev-list-count/plain'
            next(j[count] for j in jobs if count in j)['count_first'] = list('ab' * 10)
            with patch.object(hour_compare.join, 'load_jobs', return_value=jobs):
                with self.assertRaisesRegex(ValueError, 'two count starts'):
                    load(items)
            for broken in [items[:-1], items + items[:1], [dict(items[0], digest=''), *items[1:]],
                           [dict(items[0], id=2), *items[1:]],
                           [dict(items[0], id=0), *items[1:]],
                           [dict(items[0], workflow_run=dict(id=123, head_sha='b' * 40)), *items[1:]]]:
                with self.assertRaises(ValueError):
                    load(broken)

            def reject(pattern):
                with zipfile.ZipFile(path, 'w') as archive:
                    archive.writestr('samples.json', json.dumps(rows))
                items[-1]['digest'] = 'sha256:' + hashlib.sha256(path.read_bytes()).hexdigest()
                with self.assertRaisesRegex(ValueError, pattern):
                    load(items)

            partial = next(r for r in rows if r['name'] == fetch)
            partial['fetch_first'] = list('ab' * 10)
            reject('single-start fetch')
            del partial['fetch_first']
            rows[0]['pairs'].pop()
            reject('invalid row')

    def test_pilot_requires_independent_placements_before_comparing(self):
        import hour_compare as hc
        args = ['hour_compare.py', '--arm-pilot', '--pool-label', 'configured', 'ubuntu-24.04-arm', 'old', 'new']
        runs = [((10, 'a' * 40), ['old']), ((11, 'a' * 40), ['new'])]
        with patch.object(sys, 'argv', args), patch.object(hc, 'load') as load, \
                patch.object(hc, 'schedule') as schedule, patch.object(hc, 'pilot') as pilot, \
                contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            load.side_effect = runs
            hc.main()
            self.assertEqual([c.kwargs for c in load.call_args_list], [{'pilot': True}] * 2)
            self.assertEqual([c.kwargs for c in schedule.call_args_list],
                             [dict(source='hosted'), dict(source='pool', pool_label='configured')])
            pilot.assert_called_once_with(['old'], ['new'])
            pilot.reset_mock()
            load.side_effect = runs
            schedule.side_effect = [None, ValueError('wrong runner')]
            with self.assertRaisesRegex(ValueError, 'wrong runner'):
                hc.main()
            for other in [runs[0], ((11, 'b' * 40), ['new'])]:
                load.side_effect = [runs[0], other]
                with self.assertRaises(SystemExit):
                    hc.main()
            with patch.object(sys, 'argv', args[:2] + args[4:]), self.assertRaises(SystemExit):
                hc.main()
            pilot.assert_not_called()

    def test_pilot_archive_binding(self):
        import hashlib
        import hour_compare as hc
        import zipfile
        run = (42, 'b' * 40)
        digest = 'c' * 64
        row = dict(name='operation', host=dict(candidate_sha256=digest))
        raw = json.dumps([row]).encode()
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / 'raw-ubuntu-24.04-arm-1-hour-go.zip'
            receipt = dict(artifact=path.stem, run='42', commit=run[1], samples_sha256=hashlib.sha256(raw).hexdigest(),
                           client='target/aarch64-unknown-linux-gnu/release/fori', candidate_sha256=digest)
            def check(changes, data=raw, job=row):
                with zipfile.ZipFile(path, 'w') as archive:
                    archive.writestr('samples.json', data)
                    if changes is not None:
                        archive.writestr('client.json', json.dumps({**receipt, **changes}))
                hc.pilot_receipt(path, run, {'operation': job})
            check({})
            for change in [None, dict(artifact='other'), dict(run='43'), dict(commit='a' * 40),
                           dict(client='target/aarch64-apple-darwin/release/fori'), dict(candidate_sha256='d' * 64)]:
                with self.assertRaises(ValueError, msg=change):
                    check(change)
            with self.assertRaises(ValueError):
                check({}, raw + b' ')
            with self.assertRaises(ValueError):
                check({}, job={})
            for data in [b'[{"host":{}}]', b'[{"host":{},"host":{}}]']:
                with self.assertRaises(ValueError):
                    check(dict(samples_sha256=hashlib.sha256(data).hexdigest()), data, {})

    def test_transfer_comparison(self):
        import hour_compare
        import transfer_profile

        sizes = ('small', 'go', 'go-200')
        data = {size: [dict(size=size, op=op, client=side, calls={'pread64': 7},
                            full=[dict(wall_ns=1_000_000)] * 5)
                       for op in transfer_profile.operations(size) for side in ('fori', 'git')]
                for size in sizes}

        def archive(size, member):
            self.assertEqual(member, f'transfer-{size}.json')
            return json.dumps(data[size])

        with (
            patch.object(hour_compare, 'archives', return_value=((1, 'a' * 40), sizes)),
            patch.object(hour_compare.join, 'read_archive', side_effect=archive),
        ):
            _, old = hour_compare.load(None, 'transfer')
            # The loader checks the reference and candidate before CPU filtering.
            git = next(r for r in data['go'] if r['op'] == 'fetch-ssh-little' and r['client'] == 'git')
            git['receiver_pread'] = {'.pack': dict(calls=6, bytes=100), '.idx': dict(calls=2, bytes=40)}
            with self.assertRaisesRegex(ValueError, 'exceed process preads'):
                hour_compare.load(None, 'transfer')
            git['receiver_pread']['.pack']['calls'] = 5
            with self.assertRaisesRegex(ValueError, 'inconsistent receiver evidence'):
                hour_compare.load(None, 'transfer')
            del git['receiver_pread']
            sample = next(r for r in data['go'] if r['op'] == 'fetch-ssh-little' and r['client'] == 'fori')
            probe = dict(closure_objects=[2], boundary_blob_edges=[1], boundary_headers=[1],
                         boundary_scan_reads=[1], boundary_scan_bytes=[4], pack_overlap=dict(
                             streams=dict(walk=dict(calls=0, bytes=0), ordered=dict(calls=1, bytes=4),
                                          base=dict(calls=0, bytes=0)), coverage={'ordered': 4}))
            for target, reason in [(sample, 'inconsistent receiver evidence'), (git, 'unexpected pack overlap')]:
                target.update(probe)
                with self.assertRaisesRegex(ValueError, reason):
                    hour_compare.load(None, 'transfer')
                for key in probe:
                    del target[key]
            work = dict(walk_us=50, walk_header_ns=1001, walk_body_ns=12345, walk_links_ns=710,
                        buffered=1, buffered_bytes=29, below_260=1, walk_trees=1, walk_tree_bytes=29)
            sample.update(probe, walk_work=work)
            other = next(r for r in data['small'] if r['op'] == 'fetch-ssh-little' and r['client'] == 'fori')
            other.update(probe)
            with self.assertRaisesRegex(ValueError, 'inconsistent receiver evidence'):
                hour_compare.load(None, 'transfer')
            other['walk_work'] = work
            hour_compare.load(None, 'transfer')  # Legacy walks have no nested clocks.
            nested = dict(work, tree_count=1, tree_bytes=29, tree_compressed=25,
                          tree_decode_ns=6011, tree_hash_ns=2101, tree_output_ns=205)
            sample['walk_work'] = nested
            with self.assertRaisesRegex(ValueError, 'inconsistent receiver evidence'):
                hour_compare.load(None, 'transfer')
            other['walk_work'] = nested
            hour_compare.load(None, 'transfer')  # Nested clocks predate witness counters.
            sample['walk_work'] = dict(nested, walk_seed_trees=2, walk_negative_edges=0, walk_inherited_trees=0)
            with self.assertRaisesRegex(ValueError, 'inconsistent receiver evidence'):
                hour_compare.load(None, 'transfer')
            other['walk_work'] = sample['walk_work']
            hour_compare.load(None, 'transfer')
            sample['pack_overlap'] = dict(probe['pack_overlap'], walk_repeats=dict(immediate=0, alternating=0))
            with self.assertRaisesRegex(ValueError, 'inconsistent receiver evidence'):
                hour_compare.load(None, 'transfer')
            other['pack_overlap'] = sample['pack_overlap']
            hour_compare.load(None, 'transfer')  # Complete pre-stream walk evidence.
            streams = dict.fromkeys(bench.STREAM_FIELDS, 0)
            streams.update(tree_fixed_count=1, tree_fixed_bytes=29, tree_fixed_compressed=25, tree_fixed_decode_ns=6011)
            sample['walk_work'] = dict(sample['walk_work'], **streams)
            with self.assertRaisesRegex(ValueError, 'inconsistent receiver evidence'):
                hour_compare.load(None, 'transfer')
            other['walk_work'] = sample['walk_work']
            legacy = dict.fromkeys(bench.SCAN_FIELDS, 0)
            legacy['targets'] = 1
            other['pack_overlap']['sources'] = legacy
            hour_compare.load(None, 'transfer')
            sample['pack_overlap'] = dict(other['pack_overlap'], sources=dict(legacy, **dict.fromkeys(bench.OFS_FIELDS, 0)))
            with self.assertRaisesRegex(ValueError, 'inconsistent receiver evidence'):
                hour_compare.load(None, 'transfer')
            other['pack_overlap'] = sample['pack_overlap']
            hour_compare.load(None, 'transfer')  # Before boundary parse clocks.
            sample['fetch_phases_us'] = other['fetch_phases_us'] = [['boundary_parse', 12]]
            sample['parse_work'] = dict(parse_us=10, ordered_read_ns=7531, prefix_ns=0, prefix_read_ns=0,
                                        prefix_count=0, prefix_compressed=0)
            with self.assertRaisesRegex(ValueError, 'inconsistent receiver evidence'):
                hour_compare.load(None, 'transfer')
            other['parse_work'] = sample['parse_work']
            hour_compare.load(None, 'transfer')
            sample['walk_work'] = dict(sample['walk_work'], **dict.fromkeys(bench.REFILL_FIELDS, 0))
            with self.assertRaisesRegex(ValueError, 'inconsistent receiver evidence'):
                hour_compare.load(None, 'transfer')
            other['walk_work'] = sample['walk_work']
            hour_compare.load(None, 'transfer')  # Legacy single-scanner clocks.
            other.update(boundary_workers=[1], boundary_direct_rows=[0], boundary_direct_hits=[0],
                         parse_work=dict(other['parse_work'], range_sum_ns=0, range_max_ns=0))
            with self.assertRaisesRegex(ValueError, 'inconsistent receiver evidence'):
                hour_compare.load(None, 'transfer')
            sample.update(boundary_workers=[4], boundary_direct_rows=[0], boundary_direct_hits=[0],
                          boundary_headers=[8192], boundary_blob_edges=[8192], boundary_scan_reads=[4], boundary_scan_bytes=[131072],
                          walk_work=dict(sample['walk_work'], walk_trees=2, walk_tree_bytes=300000),
                          parse_work=dict(sample['parse_work'], range_sum_ns=12600, range_max_ns=4100))
            sample['pack_overlap'] = copy.deepcopy(sample['pack_overlap'])
            sample['pack_overlap']['sources']['targets'] = 8192
            sample['pack_overlap']['streams']['ordered'] = dict(calls=4, bytes=131072)
            sample['pack_overlap']['coverage']['ordered'] = 131072
            _, measured = hour_compare.load(None, 'transfer')
            for counts_only in (False, True):
                with contextlib.redirect_stdout(io.StringIO()) as out:
                    hour_compare.compare_transfer(old, measured, counts_only=counts_only)
                self.assertIn('verified trees/B 1/29', out.getvalue())
                self.assertIn('requested prefixes/compressed B 0/0', out.getvalue())
                self.assertEqual('ordered reads 7531 ns' in out.getvalue(), not counts_only)
                self.assertIn('scan workers: 4', out.getvalue())
                self.assertEqual('range sum/max 12600/4100 ns' in out.getvalue(), not counts_only)
                self.assertIn('requested OFS rows 1/2–8/9+/unrequested 0/0/0/0', out.getvalue())
                self.assertIn('buffered tree compressed B 25', out.getvalue())
                self.assertIn('fixed 1/29/25', out.getvalue())
                self.assertIn('split trees without/with reads 0/0, refill calls/B 0/0', out.getvalue())
                self.assertEqual('refill/remaining split ns' in out.getvalue(), not counts_only)
                self.assertEqual('fixed 1/29/25/6011' in out.getvalue(), not counts_only)
                self.assertIn('witness seeds/child edges/inherited trees 2/0/0', out.getvalue())
                self.assertIn('walk repeats B immediate/alternating/older 0/0/0', out.getvalue())
                self.assertEqual('6011/2101/205, other 4028' in out.getvalue(), not counts_only)
                self.assertEqual('1001/12345/710' in out.getvalue(), not counts_only)
                self.assertEqual('unattributed 35.9, body 12.3, header 1.0, links 0.7' in out.getvalue(), not counts_only)
            with contextlib.redirect_stdout(io.StringIO()) as out:
                hour_compare.range_report(sample['parse_work'], False)
            self.assertIn('bounded by 1600–8500 ns', out.getvalue())
            other['parse_work'].update(range_scope_ns=0, range_resolve_ns=0)
            with self.assertRaisesRegex(ValueError, 'inconsistent receiver evidence'):
                hour_compare.load(None, 'transfer')
            sample['parse_work'].update(range_scope_ns=10000, range_resolve_ns=610, range_start_ns=[0, 1000, 5000, 8000],
                                        range_stop_ns=[4100, 4500, 8000, 10000], range_bytes=[32768] * 4,
                                        range_prefixes=[0] * 4)
            _, intervals = hour_compare.load(None, 'transfer')
            with contextlib.redirect_stdout(io.StringIO()) as out:
                hour_compare.compare_transfer(old, intervals)
            self.assertIn('500/6400/3100/0/0', out.getvalue())
            new = copy.deepcopy(old)
            name = 'go/fetch-ssh-little'
            new[name]['fori'] = (2, dict(calls={'pread64': 6}, closure_objects=[0, 5], receiver_pread={
                '.pack': dict(calls=2, bytes=100), '.idx': dict(calls=1, bytes=10),
            }))
            with contextlib.redirect_stdout(io.StringIO()) as out:
                hour_compare.compare_transfer(old, new)
            self.assertIn('|go/fetch-ssh-little|1.0000|0.5000|1.000 → 1.000|1.000 → 2.000|7 → 6|— → 0 + 5|— → 2/100|— → 1/10|— → —/—|',
                          out.getvalue())
            reads = new[name]['fori'][1]['receiver_pread']
            old[name]['fori'][1].update(receiver_pread=copy.deepcopy(reads), closure_objects=[])
            reads['.pack']['repeated_bytes'] = 30
            reads['.idx']['repeated_bytes'] = 0
            with contextlib.redirect_stdout(io.StringIO()) as out:
                hour_compare.compare_transfer(old, new)
            self.assertIn('|no event → 0 + 5|2/100 → 2/100|1/10 → 1/10|—/— → 30/0|', out.getvalue())
            reads['.pack']['repeated_bytes'] = 101
            with self.assertRaisesRegex(ValueError, 'repeated bytes'), contextlib.redirect_stdout(io.StringIO()):
                hour_compare.compare_transfer(old, new)
            reads['.pack'].update(bytes=10000, over_4k=dict(calls=2, bytes=9000, repeated_bytes=101))
            # Two calls in the large class leave no call to supply the remaining 1000 bytes.
            with self.assertRaisesRegex(ValueError, 'invalid large pack reads'):
                hour_compare.receiver(new[name]['fori'][1])
            reads['.pack']['calls'] = 3
            self.assertEqual(hour_compare.receiver(new[name]['fori'][1])[-2:], ('2/9000/101', '—'))
            reads['.pack']['over_4k']['repeated_bytes'] = 102
            with self.assertRaisesRegex(ValueError, 'invalid large pack reads'):
                hour_compare.receiver(new[name]['fori'][1])
            for rows in data.values():
                for row in rows:
                    row['host'] = dict(cpu=row['size'], candidate_sha256='a' * 64)
            with contextlib.redirect_stdout(io.StringIO()) as out:
                hour_compare.load(None, 'transfer')
            self.assertIn('candidate SHA-256: ' + 'a' * 64, out.getvalue())
            for row in data['small']:
                row['host']['candidate_sha256'] = 'b' * 64
            with self.assertRaisesRegex(ValueError, 'mixed or incomplete'):
                hour_compare.load(None, 'transfer')
            for row in data['go'][:2]:
                row['host']['cpu'] = 'another model'
            with self.assertRaisesRegex(ValueError, 'inconsistent CPU'):
                hour_compare.load(None, 'transfer')
            data['go'].pop()
            with self.assertRaisesRegex(ValueError, 'missing transfer rows'):
                hour_compare.load(None, 'transfer')

    def test_arm_control(self):
        import join
        import platform
        with tempfile.TemporaryDirectory() as tmp:
            git = Path(tmp) / 'git'
            git.write_bytes(b'reference')
            host = dict(cpu='model')
            with patch.dict(os.environ, FORI_ARM_SAMPLE='pool'), patch.object(bench, 'LINUX', True), \
                    patch.object(bench, 'A', git, create=True), patch.object(platform, 'machine', return_value='aarch64'), \
                    patch.object(os, 'sched_getaffinity', return_value={0, 1}, create=True), \
                    patch.object(bench, 'measure', side_effect=[dict(wall_ns=t) for t in range(100, 141)]) as measure:
                bench.arm_control(host, 'run')
                self.assertEqual(measure.call_count, 41)
                for call in measure.call_args_list:
                    self.assertEqual(call.args, ('run', [git, '--version'], Path(os.devnull), 1, False))
            sample = host['arm_sample']
            self.assertEqual(sample['version_ns'][:2], [[101, 102], [104, 103]])
            row = dict(host=host)
            self.assertEqual(join.machine([row, copy.deepcopy(row)]), ('model', 2, 'pool'))
            for key, value in [('cores', True), ('cores', 0), ('source', 'other'), ('git_sha256', 'a'),
                               ('version_ns', [[1, 1]] * 19), ('version_ns', [[1, False]] * 20),
                               ('version_ns', [[1, 0]] * 20), ('version_ns', [[float('nan'), 1]] * 20)]:
                with self.assertRaises(ValueError):
                    join.machine([dict(host=dict(host, arm_sample={**sample, key: value}))])
            for other in [dict(cpu='model'), dict(host, arm_sample=dict(sample, cores=2.0)),
                          dict(host, arm_sample=dict(sample, cores=3)),
                          dict(host, arm_sample=dict(sample, version_ns=[[1, 1]] * 20))]:
                with self.assertRaises(ValueError):
                    join.machine([row, dict(host=other)])

    def test_arm_pilot(self):
        import hour_compare as hc
        import join
        def job(source, cores, high):
            sample = dict(source=source, cores=cores, git_sha256='a' * 64,
                          version_ns=[[100, 100]] * 18 + [[100, high], [high, 100]])
            return {'op': dict(host=dict(cpu='ARM', arm_sample=sample))}
        hosted, pool = job('hosted', 4, 110), job('pool', 4, 110)
        bigger = job('pool', 8, 111)
        self.assertEqual(len({hc.model(j.values()) for j in (hosted, pool, bigger)}), 3)
        with self.assertRaises(ValueError):
            join.gate(['op'], [pool, bigger])
        with contextlib.redirect_stdout(io.StringIO()) as out:
            hc.pilot([hosted], [pool])
            self.assertIn('no noisier', out.getvalue())
            hc.pilot([hosted], [bigger])
            self.assertIn('Keep hosted', out.getvalue())
            with self.assertRaises(ValueError):
                hc.pilot([pool], [hosted])
            bigger['op']['host']['arm_sample']['git_sha256'] = 'b' * 64
            with self.assertRaises(ValueError):
                hc.pilot([hosted], [bigger])

    def test_comparison_by_cpu(self):
        import hour_compare as hc

        def job(cpu, size):
            return {f'{size}/op/plain': dict(host=dict(cpu=cpu))}

        common, other = job('A', 'go'), job('B', 'go')
        with patch.object(hc, 'compare') as compare, patch.object(hc.join, 'service_report'), \
                contextlib.redirect_stdout(io.StringIO()) as out:
            hc.by_cpu([common, other, job('A', 'linux')], [common, common, job('B', 'linux')], False)
        compare.assert_called_once_with([common], [common, common])
        self.assertIn('go jobs: 1 → 2', out.getvalue())
        self.assertIn('No CPU match', out.getvalue())
        with self.assertRaisesRegex(ValueError, 'inconsistent CPU'):
            hc.by_cpu([{**common, **job('B', 'linux')}], [], False)
        unknown = {'git': (1, {}), 'fori': (1, {})}
        with patch.object(hc, 'compare_transfer') as compare, contextlib.redirect_stdout(io.StringIO()) as out:
            hc.by_cpu({'go/op': unknown}, {'go/op': unknown}, True)
        compare.assert_not_called()
        self.assertIn('No CPU match: go/op', out.getvalue())

        def transfer(cpu, calls):
            return {side: (None, dict(host=dict(cpu=cpu), calls=dict(pread64=calls))) for side in ('git', 'fori')}

        name = 'go/fetch-ssh-little'
        for model in ('B', None):
            with contextlib.redirect_stdout(io.StringIO()) as out:
                hc.by_cpu({name: transfer('A', 7)}, {name: transfer(model, 4)}, True)
            self.assertIn(f'|{name}|7 → 4|', out.getvalue())
            self.assertNotIn('Git ms', out.getvalue())
            self.assertNotIn('Old ×', out.getvalue())

    def test_looking_needs_both_fixtures_on_the_same_cpu(self):
        import hour_compare as hc

        def job(cpu, size, value):
            ops = ['status-clean'] if size == 'go' else ['log', 'log-path', 'staged', 'show']
            arm = dict(wall_ns=100, cpu_s=.001, rss_bytes=1024)
            pair = dict(a=dict(arm, wall_ns=value * 100), b=arm)
            return {f'{size}/{op}/plain': dict(host=dict(cpu=cpu), group='Looking', state='ok', pairs=[pair] * 2)
                    for op in ops}

        go = job('A', 'go', 32)
        kernel = job('A', 'linux', 1)
        other = job('B', 'linux', 32)
        with contextlib.redirect_stdout(io.StringIO()) as out:
            hc.by_cpu([kernel, go, other, go], [go, kernel, kernel, other], False)
        text = out.getvalue()
        self.assertIn('go jobs: 2 → 1', text)
        self.assertIn('linux jobs: 1 → 2', text)
        self.assertEqual(text.count('Hour subset Looking'), 1)
        self.assertIn('Looking (5 rows): 2.0000 [2.000–2.000] → 2.0000 [2.000–2.000]', text)
        self.assertNotIn('Hour subset Looking', text.split('## CPU: B')[1])
        with contextlib.redirect_stdout(io.StringIO()) as out:
            hc.by_cpu([kernel, go], [go, other], False)
        self.assertNotIn('Hour subset Looking', out.getvalue())

    def test_hour_group_draws_stay_aligned(self):
        import hour_compare as hc

        fetch = 'go/fetch-ssh-little/plain'
        clone = 'go/clone-ssh/plain'
        count = 'linux/rev-list-count/plain'
        # Inverse fluctuations on shared jobs cancel only within each draw.
        old = {fetch: (1, [1, 4]), clone: (1, [1, .25]), count: (1, [1, 1])}
        new = {fetch: (.8, [.5, 2]), clone: (2.45, [4, 1]), count: (1.1, [1, 1.2])}
        with contextlib.redirect_stdout(io.StringIO()) as out:
            hc.hour_groups(old, new)
        self.assertIn('Network (2 rows): 1.0000 [1.000–1.000] → 1.4000 [1.414–1.414]', out.getvalue())
        self.assertIn('change 1.4000 [1.414–1.414]; new below 0.95: ' + fetch, out.getvalue())
        self.assertNotIn('Asked by tools', out.getvalue())
        with contextlib.redirect_stdout(io.StringIO()) as out:
            hc.hour_groups({count: old[count]}, {count: new[count]})
        self.assertEqual(out.getvalue(), '')
        with contextlib.redirect_stdout(io.StringIO()) as out:
            hc.hour_groups(old, {fetch: new[fetch], 'linux/log/plain': new[count]})
        self.assertEqual(out.getvalue(), '')
        with self.assertRaises(ValueError):
            hc.hour_groups(old, {clone: (1, [1]), fetch: new[fetch]})

    def test_hour_comparison_deltas(self):
        import hour_compare

        def jobs(wall):
            pair = dict(a=dict(wall_ns=1_000_000, cpu_s=.001, rss_bytes=1 << 20),
                        b=dict(wall_ns=wall, cpu_s=wall / 1e9, rss_bytes=2 << 20))
            return [{'example': dict(pairs=[pair] * 20)} for _ in range(5)]

        with contextlib.redirect_stdout(io.StringIO()) as out:
            hour_compare.compare(jobs(1_000_000), jobs(2_000_000))
        self.assertIn('|example|1.0000|0.5000|0.500–0.500|0.5000|0.500–0.500|', out.getvalue())
        self.assertIn('|0.95 and 1.2|1.000–1.000|', out.getvalue())
        self.assertIn('|1.000 → 1.000|1.000 → 2.000|0.95 and 1.2|', out.getvalue())
        self.assertIn('|example|1.000 → 1.000|1.000 → 2.000|1.000 → 1.000|2.000 → 2.000|', out.getvalue())

        count = 'linux/rev-list-count/plain'
        panels = [[{count: r['example']} for r in jobs(ns)] for ns in (1_000_000, 2_000_000)]
        with patch.object(hour_compare, 'count_report'), contextlib.redirect_stdout(io.StringIO()) as out:
            hour_compare.compare(*panels)
        self.assertEqual(out.getvalue().count(f'|{count} (diagnostic)|'), 2)
        self.assertIn('|1.0000|0.5000|0.500–0.500|0.5000|0.500–0.500|', out.getvalue())
        self.assertNotIn('Asked by tools', out.getvalue())

    def test_floor_order(self):
        import floor

        for n in (2, 3, 4, 5):
            sides = list(range(n))
            orders = list(floor.orders(sides, False))
            self.assertEqual(len(orders), 24 if n in (3, 4) else 20)
            for first, second in zip(orders[::2], orders[1::2]):
                self.assertEqual(sorted(first), sides)
                self.assertEqual(first[::-1], second)
            for side in sides:
                positions = [sum(o[i] == side for o in orders) for i in sides]
                self.assertEqual(positions, [len(orders) // n] * n)
        self.assertEqual(list(floor.orders(['a', 'b'], True)), [['a', 'b']])

    def test_floor_paired_comparison(self):
        import floor

        def arm(times):
            return dict(samples=[dict(wall_ns=t * 1000, cpu_s=t / 1e6, minor_faults=t, major_faults=0)
                                 for t in times])

        arms = dict(git=arm([20, 200, 90]), fori=arm([10, 100, 80]), variant=arm([5, 50, 100]))
        row = floor.comparison(arms)
        self.assertEqual(row['rounds'], 3)
        self.assertEqual(row['git_over_fori'], 2)
        self.assertEqual(row['git_over_variant'], 4)
        self.assertEqual(row['fori_over_variant'], 2)
        self.assertEqual(row['wall_us'], -5)
        self.assertAlmostEqual(row['cpu_us'], -5)
        self.assertEqual(row['minor_faults'], -5)
        self.assertEqual(row['major_faults'], 0)
        with tempfile.TemporaryDirectory() as tmp, contextlib.redirect_stdout(io.StringIO()) as out:
            floor.report_variant({'log': arms}, Path(tmp))
            self.assertEqual(json.loads((Path(tmp) / 'paired.json').read_bytes()), {'log': row})
            self.assertIn('|log|3|2.000|4.000|2.000|-5.0|-5.0|', out.getvalue())
        for bad in (arm([]), arm([1]), arm([5, 0, 1]), arm([1, float('nan'), 1])):
            with self.assertRaises(ValueError):
                floor.comparison(dict(arms, variant=bad))

    def test_revision_counts(self):
        import revision_count as rc

        self.assertEqual(rc.LENGTH % 3, 1)
        with tempfile.TemporaryDirectory() as tmp, contextlib.chdir(tmp), patch.dict(os.environ), \
                patch.object(bench, 'A', Path(os.getenv('FORI_GIT', 'git')), create=True):
            root = Path.cwd()
            bench.environment(root)
            rc.diamond(25)
            self.assertEqual(bench.git('rev-list', '--count', '--merges', 'HEAD'), b'8\n')
            for _, argv, n in rc.operations('diamonds', 25):
                out = bench.git(*argv)
                self.assertEqual(len(out.splitlines()) if '--count' not in argv else int(out), n)

    def test_revision_collector(self):
        import revision_count as rc
        from types import SimpleNamespace

        git = Path(os.getenv('FORI_GIT', 'git'))
        args = SimpleNamespace(check=False, fori=git, replica=2)
        with tempfile.TemporaryDirectory() as tmp, contextlib.chdir(tmp), patch.dict(os.environ), \
                patch.object(bench, 'A', git, create=True), patch.object(rc, 'LENGTH', 25), \
                patch.object(bench, 'launcher', return_value=None), \
                patch.object(bench, 'measure', return_value=dict(wall_ns=1)) as measure:
            root = Path.cwd()
            bench.environment(root)
            rows = list(rc.collect(args, root))
            self.assertEqual(len(rows), 20)
            self.assertEqual(rows[0]['name'], 'linear-pack/limit/plain')
            self.assertTrue(all(r['ratio'] == 1 and len(r['pairs']) == 20 for r in rows))
            self.assertEqual(measure.call_count, 800)

    def test_revision_summary(self):
        import revision_count as rc

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for replica in range(1, 6):
                folder = root / str(replica)
                folder.mkdir()
                pair = {s: dict(wall_ns=v, cpu_s=.001, rss_bytes=1024) for s, v in zip('ab', (200, 100))}
                rows = [dict(name=f'{shape}-{graph}/{label}/plain', argv=argv, commits=n, cold=False,
                             state='ok', replica=replica, starts=1, pairs=[pair] * 20)
                        for shape in ('linear', 'diamonds') for graph in ('pack', 'graph')
                        for label, argv, n in rc.operations(shape, rc.LENGTH)]
                path = folder / 'samples.json'
                path.write_text(json.dumps(rows))
            with contextlib.redirect_stdout(io.StringIO()) as out:
                rc.summary(root)
            self.assertEqual(out.getvalue().count('|2.000|2.000–2.000|'), 20)
            for bad in (rows[1:], [dict(r, replica=1) for r in rows],
                        [dict(rows[0], pairs=rows[0]['pairs'][:-1]), *rows[1:]],
                        [dict(rows[0], argv=rows[1]['argv']), *rows[1:]]):
                path.write_text(json.dumps(bad))
                with self.assertRaises(ValueError):
                    rc.summary(root)

    def test_count_depth_fixture(self):
        import count_depth as depth

        git = Path(shutil.which(os.getenv('FORI_GIT', 'git'))).resolve()
        calls = []

        def measure(exe, cmd, data, starts, cold, *, keep_starts):
            self.assertEqual((starts, cold, keep_starts), (2, False, True))
            calls.append((cmd[1:], Path('.git/shallow').read_text().strip()))
            return {}

        with tempfile.TemporaryDirectory() as tmp, contextlib.chdir(tmp), patch.dict(os.environ), \
                patch.object(bench, 'A', git, create=True), patch.object(bench, 'TINY', True), \
                patch.object(bench, 'launcher', return_value=None), patch.object(bench, 'measure', measure), \
                patch.object(depth, 'PAIRS', 2):
            root = Path.cwd()
            job = depth.collect(root, None, git, 1)
            self.assertEqual(job['depths'], dict(one=1, middle=13, full=25))
            self.assertEqual(len(job['ids']), 25)
            first, second = job['blocks']
            self.assertEqual(first['order'], second['order'][::-1])
            self.assertNotEqual(first['first'], second['first'])
            expected = []
            for block in job['blocks']:
                for label in block['order']:
                    boundary = job['ids'][job['depths'].get(label, 25) - 1]
                    argv = depth.COMMANDS.get(label, ['rev-list', '--count', 'HEAD'])
                    expected.extend([(argv, boundary)] * 2)
            self.assertEqual(calls, expected)

    def test_cached_depth_identity(self):
        import count_depth as depth
        import hashlib
        import zipfile

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            items = []
            manifest = root / 'artifacts.json'

            def store(i, raw):
                item = items[i - 1]
                path = root / (item['name'] + '.zip')
                with zipfile.ZipFile(path, 'w') as archive:
                    archive.writestr('depth.json', raw)
                item['digest'] = 'sha256:' + hashlib.sha256(path.read_bytes()).hexdigest()
                manifest.write_text(json.dumps(dict(artifacts=items[::-1])))

            for i in range(1, 6):
                items.append(dict(id=i, name=f'revision-depth-{i}', workflow_run=dict(id=123, head_sha='a' * 40)))
                store(i, json.dumps(dict(replica=i)))
            run, jobs = depth.cached(root)
            self.assertEqual(run, (123, 'a' * 40))
            self.assertEqual([j['replica'] for j in jobs], list(range(1, 6)))
            with self.assertRaisesRegex(ValueError, 'missing candidate'):
                depth.report(jobs, run)
            for field, value in [('id', True), ('id', -1), ('head_sha', 'bad')]:
                with patch.dict(items[1]['workflow_run'], {field: value}):
                    store(1, '{"replica":1}')
                    with self.assertRaisesRegex(ValueError, 'invalid artifact'):
                        depth.cached(root)
            store(1, '{"replica":1,"replica":1}')
            with self.assertRaisesRegex(ValueError, 'duplicate JSON'):
                depth.cached(root)
            # Swapping two complete jobs passes a plain set-of-replicas check.
            store(1, '{"replica":2}')
            store(2, '{"replica":1}')
            with self.assertRaisesRegex(ValueError, 'differs from artifact'):
                depth.cached(root)
            (root / 'revision-depth-2.zip').write_bytes(b'wrong bytes')
            with self.assertRaisesRegex(ValueError, 'digest mismatch'):
                depth.cached(root)

    def test_count_depth_report(self):
        import count_depth as depth
        import join

        def arm(us):
            start = dict.fromkeys(join.COLD_METRICS, 0)
            start.update(wall_ns=us * 1000, cpu_s=us / 2e6, rss_bytes=1024)
            return dict(wall_ns=start['wall_ns'], cpu_s=start['cpu_s'], rss_bytes=1024, count_starts=[start, start])

        def job(i):
            blocks = []
            for order, first in depth.schedule(i):
                pairs = {key: dict(a=arm(1200), b=arm(us)) for key, us in
                         zip(depth.LABELS, [800, 850, 1010, 1100, 1235])}
                blocks.append(dict(order=order, first=first, pairs=pairs))
            return dict(host=dict(cpu='A' if i < 5 else 'B', candidate_sha256='a' * 64),
                        ids=[f'{n:040x}' for n in range(128)] + [bench.SOURCES['linux'][1]],
                        depths=dict(one=1, middle=65, full=129), replica=i, blocks=blocks)

        jobs = [job(i) for i in range(1, 6)]
        with contextlib.redirect_stdout(io.StringIO()) as output:
            depth.report(jobs)
        text = output.getvalue()
        self.assertIn('A — jobs: 4, blocks: 80', text)
        self.assertIn('B — jobs: 1, blocks: 20', text)
        self.assertIn('Full count: 0.9717× Git/fori; median wall 1.200/1.235 ms', text)
        self.assertIn('|fori 129 − 1|+225.00 [+225.00, +225.00]|+112.50', text)
        self.assertIn('|fori 1 − Git 129 / 1.2|+10.00', text)
        self.assertIn('|fori 129 − Git 129 / 1.2|+235.00', text)
        self.assertIn('|residual if 129 − 1 halved|+122.50', text)
        controls = copy.deepcopy(jobs[0]['blocks'][0]['pairs'])
        for label, us in zip(depth.LABELS, [600, 720, 1080, 1140, 1200]):
            controls[label]['a'] = arm(us)
        for metric, scale in [('wall_ns', 1), ('cpu_s', .5)]:
            values = depth.contrasts(controls, metric)
            gaps = [v for k, v in values.items() if k.startswith('budget gap:')]
            for actual, expected in zip(gaps, [300, -50, -140, 125], strict=True):
                self.assertAlmostEqual(actual, expected * scale)
            self.assertAlmostEqual(sum(gaps), values['fori 129 − Git 129 / 1.2'])
        # Contrasts must be calculated inside blocks, not by subtracting
        # independent medians. The middle block changes both endpoints.
        for block, one, full in zip(jobs[-1]['blocks'], [800, 950, 1300] * 7, [1300, 1000, 1350] * 7):
            block['pairs']['one']['b'] = arm(one)
            block['pairs']['full']['b'] = arm(full)
        with contextlib.redirect_stdout(io.StringIO()) as output:
            depth.report(jobs)
        self.assertIn('|fori 129 − 1|+50.00', output.getvalue())
        with self.assertRaises(ValueError):
            depth.validate(jobs[:-1])
        for change in (dict(replica=1), dict(replica=True), dict(blocks=[]), dict(ids=jobs[0]['ids'][::-1]),
                       dict(depths=dict(one=1, middle=64, full=129)), dict(depths=dict(one=True, middle=65, full=129)),
                       dict(host=dict(cpu='A', candidate_sha256='b' * 64))):
            with self.assertRaises(ValueError):
                depth.validate([*jobs[:-1], dict(jobs[-1], **change)])
        for change in (dict(order=[]), dict(first='?'), dict(pairs={})):
            bad = copy.deepcopy(jobs)
            bad[0]['blocks'][0].update(change)
            with self.assertRaises(ValueError):
                depth.validate(bad)
        jobs[0]['blocks'][0]['pairs']['full']['b']['wall_ns'] += 1
        with self.assertRaisesRegex(ValueError, 'count starts disagree'):
            depth.validate(jobs)

    def test_revision_inflation_control(self):
        import log_walk

        for args in (['rev-list', '--count', 'HEAD'], ['rev-list', '--count', '--max-count=100002', 'HEAD']):
            with patch.object(count, 'inflated', side_effect=[{}, {'bytes_inflated': 72}]):
                self.assertEqual(log_walk.inflation('graph-count-git', args, 'git', Path('.'), 'git'),
                                 dict(bytes_inflated=0, control_bytes_inflated=72))
        for label, control in [('none-count-git', {'bytes_inflated': 72}), ('graph-count-git', {})]:
            with patch.object(count, 'inflated', side_effect=[{}, control]), self.assertRaises(RuntimeError):
                log_walk.inflation(label, ['rev-list', '--count', 'HEAD'], 'git', Path('.'), 'git')

    def test_history_floor_commands(self):
        import startup
        import symbol_order

        for name in ['rev-list-count', 'log', 'log-path', 'show']:
            self.assertNotIn(name, symbol_order.TRAIN)
            self.assertEqual(startup.COMMANDS[name], next(op[2] for op in bench.OPS if op[1] == name))

    def test_version_deltas(self):
        import floor

        base = dict(minor_faults=4, major_faults=1, counts=[10, 0, 9, 4, 3])
        arm = dict(minor_faults=7, major_faults=0, counts=[15, 0, 8, 6, 4])
        rows = {"version": {"git": base}, "show": {"git": arm}}
        summary = lambda row: row["counts"]
        self.assertEqual(
            list(floor.version_deltas(rows, summary)),
            [["show", "git", 5, 3, -1, -1, 2, 1]],
        )
        arm["counts"][0] = None
        self.assertEqual(next(floor.version_deltas(rows, summary))[2], "—")
        self.assertFalse(list(floor.version_deltas({"show": rows["show"]}, summary)))

    def test_static_comparison(self):
        import floor
        import startup

        images = {
            k: dict(pie=k == "fori", interpreter=False, needed=[])
            for k in ("fori", "static")
        }
        self.assertIsNone(floor.static_comparison(images, {}))
        for ns in (102, 104):
            rows = {
                k: dict(fori=dict(wall_ns=ns), static=dict(wall_ns=100))
                for k in startup.COMMANDS
            }
            rows["version"]["fori"]["wall_ns"] = 2000
            result = floor.static_comparison(images, rows)
            self.assertAlmostEqual(result["pie_over_nonpie"], ns / 100)
            self.assertEqual(result["reaches_three_percent"], ns > 103)
        images["static"]["pie"] = True
        with self.assertRaises(RuntimeError):
            floor.static_comparison(images, {})

    def test_static_allocator_edges(self):
        lines = [
            "cfn=malloc",
            "calls=17 0",
            "cfn=_int_malloc",
            "calls=3 42",
            "cfn=__libc_calloc",
            "calls=2 0",
            "cfn=realloc",
            "calls=1 4",
            "cfn=free",
            "calls=8 1",
        ]
        self.assertEqual(count.allocation_calls(lines), 20)
        with patch.object(sp, "check_output", return_value=b"LOAD\nINTERP"):
            self.assertFalse(count.static_image("dynamic"))
        with patch.object(sp, "check_output", return_value=b"LOAD\nGNU_RELRO"):
            self.assertTrue(count.static_image("static"))

    def test_selection(self):
        for mode in ("bench", "profile", "counts"):
            all_rows = shards.plan(mode, "")
            keys = [
                (row["size"], name) for row in all_rows for name in row["ops"].split()
            ]
            self.assertEqual(len(keys), len(set(keys)))
            self.assertEqual(set(bench.LABELS), {name for _, name in keys})
            subset = shards.plan(mode, "grep, log\ngrep")
            self.assertEqual(
                {"grep", "log"}, {name for row in subset for name in row["ops"].split()}
            )
            with self.assertRaises(ValueError):
                shards.plan(mode, "bad")

    def test_count_queue_moves_whole_panels_without_changing_explicit_selections(self):
        scheduled = shards.plan("counts", "")
        explicit = shards.plan("counts", " ".join(bench.LABELS))
        self.assertCountEqual(scheduled, explicit)
        self.assertEqual([r["id"] for r in scheduled[:4]],
                         ["fetch-both", "clone-both", "edits-both", "parallel-both"])
        self.assertEqual(shards.plan("counts", "grep status-clean")[0]["id"], "contents-both")

    def test_count_batches_retain_parent_keys_and_exact_operation_lists(self):
        for selection in ('', 'grep status-clean', ' '.join(bench.LABELS)):
            output = sp.check_output(
                [sys.executable, bench.HERE / 'shards.py', 'counts', '--count-batches'],
                env=dict(os.environ, OPS=selection, GITHUB_REF_NAME='main'), text=True,
            )
            plan = dict(line.split('=', 1) for line in output.splitlines())
            rows = json.loads(plan['shards'])
            self.assertEqual(rows, shards.plan('counts', selection))
            groups = [entry['panels'] for entry in json.loads(plan['batches'])['include']]
            self.assertCountEqual([panel for group in groups for panel in group], rows)
            if selection:
                self.assertEqual(groups, [[row] for row in rows])
            else:
                self.assertEqual([[row['id'] for row in group] for group in groups], [
                    ['fetch-both'], ['parallel-both'],
                    ['clone-both', 'read-both', 'linked-both'],
                    ['edits-both', 'original-both', 'contents-both'],
                ])
                self.assertCountEqual([op for row in rows for op in row['ops'].split()], bench.LABELS)

    def test_changed_count_inventory_never_drops_a_panel(self):
        rows = shards.plan('counts', '')
        extra = dict(id='new-both', size='both', ops='new')
        for changed in (rows[1:], rows + [extra], rows + [rows[0]], rows[1:] + [extra]):
            self.assertEqual(shards.count_batches(changed, ''), [[row] for row in changed])

    def test_edit_panels(self):
        for row in shards.format_panels():
            self.assertTrue(set(row["ops"].split()) <= set(bench.LABELS))
        self.assertEqual(
            {row["id"] for row in shards.format_panels()},
            {
                f"{a}-{r}-small"
                for a in ("sha1", "sha256")
                for r in ("files", "reftable")
            },
        )
        for label in ("cherry-pick-packed", "revert", "reset", "add-sparse"):
            with self.subTest(label=label):
                row = dict(name=f"small/{label}/plain")
                with patch.object(bench.cases, "check_edit", side_effect=[b"a", b"b"]):
                    bench.run(
                        row, [["true"]] * 2, Path(os.devnull), [lambda: None] * 2, None
                    )
                self.assertEqual(row["state"], "invalid")
                self.assertIn("different resulting objects", row["error"])

    def test_reject_unchanged_edits(self):
        def unchanged(*args):
            return {
                "write-tree": b"staged",
                "ls-files": b"outside/\0bench-bulk/0\0",
                "hash-object": b"changed",
            }.get(args[0], b"parent" if "HEAD^" in args else b"old")

        for label in ("reset", "add-sparse", "cherry-pick-packed", "revert"):
            with self.subTest(label=label), self.assertRaises(ValueError):
                bench.cases.check_edit(unchanged, label, [])

    @contextlib.contextmanager
    def linked_fixture(self):
        git = Path(os.getenv('FORI_GIT', 'git'))
        with tempfile.TemporaryDirectory() as tmp, contextlib.chdir(tmp), patch.dict(os.environ), \
                patch.object(bench, 'A', git, create=True):
            root = Path.cwd()
            bench.environment(root)
            bench.git('init', '-q', '-b', 'main', 'repo')
            os.chdir('repo')
            Path('tracked').write_text('base\n')
            bench.git('add', 'tracked')
            bench.git('commit', '-qm', 'base')
            yield root / 'linked checkout'

    def test_worktree_output_alone_never_starts_measurement(self):
        from types import SimpleNamespace

        for action in ('add', 'remove'):
            with self.subTest(action=action), self.linked_fixture() as linked:
                def reset():
                    if linked.exists():
                        bench.git('worktree', 'remove', linked)
                    if action == 'remove':
                        bench.git('worktree', 'add', '-q', '--detach', linked)

                reset()
                args = ['worktree', action]
                if action == 'add':
                    args.append('--detach')
                args.append(linked)
                output = bench.git(*args)
                real = [bench.A, *args]
                noop = [sys.executable, '-c', 'import sys; sys.stdout.buffer.write(sys.argv[1].encode())',
                        output.decode(), linked]
                row = dict(name=f'small/worktree-{action}/plain', group='Worktrees',
                           starts=1, state='ok', cold=False)
                with patch.object(bench, 'measure', return_value=dict(wall_ns=1)) as measure:
                    for other in (real, noop):
                        sample = row.copy()
                        bench.run(sample, [real, other], Path(os.devnull), [reset, reset],
                                  SimpleNamespace(pairs=1, exe=None))
                        if other is real:
                            self.assertEqual(sample['state'], 'ok', sample)
                            self.assertEqual(measure.call_count, 2)
                            measure.reset_mock()
                        else:
                            self.assertEqual(sample['state'], 'invalid')
                            self.assertIn('incorrect edit', sample['error'])
                            measure.assert_not_called()

    def test_worktree_add_requires_detached_clean_checkout_at_the_requested_path(self):
        with self.linked_fixture() as linked:
            cmd = [bench.A, 'worktree', 'add', '--detach', linked]
            bench.git('worktree', 'add', '-q', '-b', 'other', linked)
            with self.assertRaisesRegex(ValueError, 'detached'):
                bench.cases.check_edit(bench.git, 'worktree-add', cmd)
            bench.git('-C', linked, 'switch', '-q', '--detach')
            bench.cases.check_edit(bench.git, 'worktree-add', cmd)
            (linked / 'tracked').unlink()
            with self.assertRaisesRegex(ValueError, 'dirty'):
                bench.cases.check_edit(bench.git, 'worktree-add', cmd)
            bench.git('-C', linked, 'reset', '--hard', '-q')
            (linked / '.git').unlink()
            with self.assertRaises(ValueError):
                bench.cases.check_edit(bench.git, 'worktree-add', cmd)

    def test_worktree_remove_requires_both_halves_gone(self):
        with self.linked_fixture() as linked:
            cmd = [bench.A, 'worktree', 'remove', linked]
            bench.git('worktree', 'add', '-q', '--detach', linked)
            shutil.rmtree(linked)
            with self.assertRaisesRegex(ValueError, 'registration'):
                bench.cases.check_edit(bench.git, 'worktree-remove', cmd)
            bench.git('worktree', 'prune', '--expire=now')
            linked.symlink_to('missing')
            with self.assertRaisesRegex(ValueError, 'checkout'):
                bench.cases.check_edit(bench.git, 'worktree-remove', cmd)
            linked.unlink()
            bench.cases.check_edit(bench.git, 'worktree-remove', cmd)

    def test_parallel_results(self):
        def git(*args):
            if args[0] != "-C":
                return b"base\n"
            i = int(args[1].name)
            if args[2] == "show":
                return f"edit {i if i != 19 else 0}\n".encode()
            if args[2] == "diff":
                return b"bench-input\n" if b"base" in args else b""
            return b"base\n"

        for label in ("add-20", "commit-20"):
            self.assertEqual(shards.plan("bench", label)[0]["id"], "parallel-small")
            with self.assertRaisesRegex(ValueError, "worktree 19"):
                bench.cases.check_parallel(git, label, Path("linked"))

    def test_limited_clones(self):
        def full(*args):
            if "status" in args:
                return b""
            if "config" in args:
                return b"true" if "--bool" in args else b"blob:none"
            return b"tip\n"

        for label in ("clone-ssh-depth", "clone-ssh-filter"):
            rows = shards.plan("bench", label)
            self.assertEqual([r["size"] for r in rows], ["small", "go-200"])
            with patch.dict(os.environ, FORI_SOURCE="source"), patch.object(
                Path, "read_bytes", return_value=b"wrong boundary\n"
            ), self.assertRaises(ValueError):
                bench.cases.check_clone(full, label)

    def test_symbol_order(self):
        import symbol_order

        symbols = symbol_order.addresses(
            ["   U undefined", "0a t a", "02 T b", "09 d data", "12 t c"]
        )
        profiles = [["fn=a", "fn=c", "fn=b", "fn=a", "fn=data"], ["fn=c", "fn=??"]]
        self.assertEqual(symbol_order.ordering(symbols, profiles), ["c", "b", "a"])

    def test_stale_order(self):
        import symbol_order

        symbols = {str(i): i for i in range(100)}
        with contextlib.redirect_stdout(io.StringIO()):
            symbol_order.check_order(symbols, list(symbols), True)
            for names in (list(reversed(symbols)), list(symbols) + ["0"], [str(i) for i in range(120)]):
                with self.assertRaises(RuntimeError):
                    symbol_order.check_order(symbols, names, True)

    def test_hour(self):
        plans = []
        for ref, ops in [('fori-ci/bench-hour-1', ''), ('main', 'hour')]:
            output = sp.check_output([sys.executable, bench.HERE / 'shards.py', 'bench', '--runners'],
                                     env=dict(os.environ, GITHUB_REF_NAME=ref, OPS=ops), text=True)
            plans.append({k: json.loads(v) for k, v in (line.split('=', 1) for line in output.splitlines())})
        self.assertEqual(*plans)
        rows = plans[0]['shards']
        self.assertEqual(len(rows), 2)
        self.assertEqual(plans[0]['runners'], shards.runners('main'))
        labels = {op for r in rows for op in r['ops'].split()}
        self.assertEqual(len(labels), 10)
        self.assertTrue(labels <= set(bench.LABELS))
        self.assertTrue(all(r['hour'] and (r['algo'], r['refs']) == ('sha1', 'files') for r in rows))

    def test_hour_groups(self):
        ref = 'fori-ci/bench-hour-perf13-1'
        output = sp.check_output([sys.executable, bench.HERE / 'shards.py', 'bench', '--runners'],
                                 env=dict(os.environ, GITHUB_REF_NAME=ref, OPS=''), text=True)
        plan = {k: json.loads(v) for k, v in (line.split('=', 1) for line in output.splitlines())}
        rows = plan['shards']
        self.assertLessEqual(4 + len(rows) * len(plan['runners']), 20)  # Plan, two builds and join.
        self.assertEqual({r['pairs'] for r in plan['runners']}, {20})
        labels = {(r['size'], op) for r in rows for op in r['ops'].split()}
        self.assertTrue(all(r['hour'] for r in rows))
        self.assertTrue({op for _, op in labels} <= set(bench.LABELS) | {'upkeep'})
        for r in shards.hour():
            self.assertTrue(all((r['size'], op) in labels for op in r['ops'].split()))
        for size, ops in [('go', 'head status-untracked staged add-all stash worktree-list fetch-ssh-much'),
                          ('linux', 'head branch tag show-ref config-get for-each-ref log-20'), ('small', 'upkeep')]:
            self.assertTrue(all((size, op) in labels for op in ops.split()))

    def test_design_local_covers_the_six_tool_commands_on_each_fixture(self):
        import join

        tools = {'head', 'branch', 'for-each-ref', 'ls-files', 'batch', 'merge-base'}
        self.assertEqual(join.design_operations()['Asked by tools'], tools)
        for shard in shards.hour() + shards.hour_groups():
            self.assertTrue(tools.isdisjoint(shard['ops'].split()))
        rows = shards.design('local', 'sha1', 'files')
        for size in ('small', 'go', 'linux'):
            self.assertCountEqual([op for row in rows if row['size'] == size
                                   for op in row['ops'].split() if op in tools], tools)

    def test_design_batches(self):
        import join

        expected = set().union(*join.required().values())
        paced = {name for name in expected if '-ssh' in name}
        for algo in ('sha1', 'sha256'):
            for refs in ('files', 'reftable'):
                found = {False: set(), True: set()}
                for batch in ('local', 'net', 'upkeep'):
                    rows = shards.design(batch, algo, refs)
                    self.assertLessEqual(len(rows) * len(shards.runners('main')), 256)
                    self.assertEqual(len(rows), len({r['id'] for r in rows}))
                    for r in rows:
                        self.assertEqual((r['algo'], r['refs']), (algo, refs))
                        names = r['ops'].split() if batch != 'upkeep' else ['gc', 'repack', 'commit-graph']
                        seen = found[r.get('paced', False)]
                        for op in names:
                            key = r['size'] + '/' + op
                            self.assertNotIn(key, seen)
                            seen.add(key)
                self.assertFalse(expected - found[False])
                self.assertFalse(paced - found[True])
                self.assertIn('many/many', found[False])

    def test_cache_evidence_required(self):
        import join

        name = 'go/status-clean'
        pair = dict(a=dict(wall_ns=200), b=dict(wall_ns=100))
        row = dict(state='ok', pairs=[pair] * 20)
        for ref in ('untrackedCache', 'sha256-reftable-untrackedCache'):
            row.update(reference=ref, cache_probe=dict(prime={'opendir': '10'}, reuse={'opendir': '2'}))
            jobs = [{name: copy.deepcopy(row)} for _ in range(5)]
            self.assertEqual(join.gate([name], jobs)[2], 'PASS')
            bad = jobs[-1][name]
            del bad['cache_probe']
            self.assertEqual(join.gate([name], jobs)[2], 'INCOMPLETE')
            for value in ('10', '11', '-1', None, 'unknown', 0.5):
                bad['cache_probe'] = dict(prime={'opendir': '10'}, reuse={'opendir': value})
                self.assertEqual(join.gate([name], jobs)[2], 'INCOMPLETE')

    def test_duplicate_sample_rows(self):
        import join

        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / 'samples.json'
            row = dict(name='go/head/plain')
            path.write_text(json.dumps([row, row]))
            with self.assertRaisesRegex(ValueError, 'duplicate.*go/head/plain'):
                join.load_jobs([path])
            path.write_text(json.dumps([row]))
            with self.assertRaisesRegex(ValueError, 'duplicate.*job'):
                join.load_jobs([path, path])

    def test_cached_job_archive(self):
        import join, zipfile

        name = 'go/head/plain'
        row = dict(name=name, group='Asked by tools', reference='plain', cold=False)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / 'job.zip'
            plain = path.with_suffix('.json')
            with zipfile.ZipFile(path, 'w') as archive:
                archive.writestr('samples.json', json.dumps([row]))
                archive.writestr('summary.md', 'ignored')
            self.assertEqual(join.load_jobs([path]), [{name: row}])
            plain.write_text(json.dumps([dict(row, reference='watcher')]))
            with self.assertRaisesRegex(ValueError, 'inconsistent'):
                join.load_jobs([path, plain])
            with zipfile.ZipFile(path, 'w') as archive:
                archive.writestr('other/samples.json', '[]')
            with self.assertRaisesRegex(ValueError, 'samples.json'):
                join.load_jobs([path])

    def test_shared_delta_headers(self):
        import delta_headers

        self.assertEqual(delta_headers.distance(127), b'\x7f')
        self.assertEqual(delta_headers.distance(128), b'\x80\x00')
        self.assertEqual(delta_headers.distance(16512), b'\x80\x80\x00')
        with tempfile.TemporaryDirectory() as tmp, contextlib.chdir(tmp), patch.dict(os.environ), \
                patch.object(bench, 'A', Path(os.getenv('FORI_GIT', 'git')), create=True):
            root = Path.cwd()
            bench.environment(root)
            with contextlib.redirect_stdout(io.StringIO()) as out:
                delta_headers.check_batches(root, None, bench.A, True)
            self.assertEqual(out.getvalue().count('36 shared delta requests equal'), 2)
            index, = Path('.git/objects/pack').glob('*.idx')
            listing = bench.git('verify-pack', '-v', index).splitlines()
            self.assertEqual(sum(len(row.split()) == 7 and row.split()[5] == b'7' for row in listing), 24)

    def test_ref_delta_directions(self):
        import delta_headers

        with tempfile.TemporaryDirectory() as tmp, contextlib.chdir(tmp), patch.dict(os.environ), \
                patch.object(bench, 'A', Path(os.getenv('FORI_GIT', 'git')), create=True):
            root = Path.cwd()
            bench.environment(root)
            with contextlib.redirect_stdout(io.StringIO()) as out:
                delta_headers.check_directions(root, None, bench.A, True)
            self.assertEqual(out.getvalue().count('12 ref-'), 6)
            targets = []
            for order, forward in [('backward', 0), ('forward', 9), ('turn', 3)]:
                index, = (root / ('ref-' + order) / '.git/objects/pack').glob('*.idx')
                entries = [line.split() for line in bench.git('verify-pack', '-v', index).splitlines()
                           if b' blob ' in line]
                offsets = {row[0]: int(row[4]) for row in entries}
                bases = {row[0]: row[6] for row in entries if len(row) == 7}
                tips = {row[0] for row in entries if len(row) == 7 and row[5] == b'9'}
                self.assertEqual(len(tips), 12)
                targets.append(tips)
                for tip in tips:
                    chain = [tip]
                    for _ in range(9):
                        chain.append(bases[chain[-1]])
                    self.assertNotIn(chain[-1], bases)
                    self.assertEqual(sum(offsets[a] < offsets[b] for a, b in zip(chain, chain[1:])), forward)
            self.assertEqual(targets[0], targets[1])
            self.assertEqual(targets[0], targets[2])

    def test_packed_index_layouts(self):
        import delta_headers

        with tempfile.TemporaryDirectory() as tmp, contextlib.chdir(tmp), patch.dict(os.environ), \
                patch.object(bench, 'A', Path(os.getenv('FORI_GIT', 'git')), create=True):
            root = Path.cwd()
            bench.environment(root)
            with patch.object(delta_headers, 'batches', wraps=delta_headers.batches) as run, \
                    contextlib.redirect_stdout(io.StringIO()) as out:
                delta_headers.check_indexes(root, None, bench.A, True)
            self.assertEqual(out.getvalue().count('256 index-'), 3)
            self.assertEqual([call.args[-2] for call in run.call_args_list],
                             ['index-sha1-v1', 'index-sha1-v2', 'index-sha256-v2'])
            first, second, wide = [call.args[-1] for call in run.call_args_list]
            self.assertEqual(first, second)
            self.assertEqual([body for _, body in first], [body for _, body in wide])
            self.assertEqual(len(set(first)), 256)
            self.assertTrue(all(len(oid) == 32 for oid, _ in wide))
            packs = []
            for call in run.call_args_list:
                self.assertEqual(call.kwargs['modes'], ('--batch-check',))
                pack, = (root / call.args[-2] / '.git/objects/pack').glob('*.pack')
                packs.append(pack.read_bytes())
            self.assertEqual(packs[0], packs[1])
            self.assertEqual(packs[0][:-20], packs[2][:-32])

    def test_index_misses_must_compare_the_suffix(self):
        import delta_headers

        requests = [(bytes(20), b'')]
        with patch.object(bench, 'A', Path('git'), create=True), \
                patch.object(sp, 'check_output', side_effect=[b'0' * 39 + b'1 missing\n', b'false hit\n']) as call:
            with self.assertRaisesRegex(ValueError, 'last-byte misses differ'):
                delta_headers.check_misses(Path('fori'), 'test', requests)
            self.assertEqual(call.call_count, 2)
            self.assertEqual(call.call_args.kwargs['input'], b'0' * 39 + b'1\n')
            with self.assertRaisesRegex(ValueError, 'existing object'):
                delta_headers.check_misses(Path('fori'), 'test', requests + [(bytes(19) + b'\x01', b'')])

    def test_index_hit_profile(self):
        import delta_headers

        requests = [(bytes(20), b'01234567')]
        expected = b'0' * 40 + b' blob 8\n'
        with tempfile.TemporaryDirectory() as tmp, patch.object(bench, 'A', Path('git'), create=True), \
                patch.object(sp, 'check_output', return_value=expected), patch.object(sp, 'run'), \
                patch.object(count, 'static_image', return_value=False), \
                patch.object(count, 'linux', return_value=dict(instructions=100, allocations=5)) as work, \
                contextlib.redirect_stdout(io.StringIO()):
            root = Path(tmp)
            (root / 'delta-trace').write_text(
                f'7 0.01 pread64(3<{Path.cwd()}/.git/objects/pack/a.pack>, "...", 128, 12) = 12\n')
            delta_headers.batches(root, root, Path('fori'), False, 'index-sha1-v1', requests,
                                  modes=('--batch-check',))
            self.assertEqual((root / 'delta-ids').read_bytes(), b'0' * 40 + b'\n')
            self.assertEqual(work.call_count, 2)
            for client in ('git', 'fori'):
                row = json.loads((root / f'index-sha1-v1-batch-check-{client}.json').read_bytes())
                self.assertEqual((row['requests'], row['instructions'], row['allocations']), (1, 100, 5))
                self.assertEqual(row['.pack']['bytes'], 12)
            (root / 'delta-trace').write_text('')
            with self.assertRaisesRegex(RuntimeError, 'missing packed read'):
                delta_headers.batches(root, root, Path('fori'), False, 'index-sha1-v1', requests,
                                      modes=('--batch-check',))

    def test_pack_stream_controls(self):
        import delta_headers

        with tempfile.TemporaryDirectory() as tmp, contextlib.chdir(tmp), patch.dict(os.environ), \
                patch.object(bench, 'A', Path(os.getenv('FORI_GIT', 'git')), create=True):
            root = Path.cwd()
            bench.environment(root)
            with patch.object(delta_headers, 'batches', wraps=delta_headers.batches) as run, \
                    contextlib.redirect_stdout(io.StringIO()) as out:
                delta_headers.check_streams(root, None, bench.A, True)
            self.assertEqual(out.getvalue().count('requests equal'), 26)
            ordered, reverse, mixed, shuffled, linear, alternating, *gaps = [call.args[-1] for call in run.call_args_list]
            self.assertEqual(len(set(linear)), 15)
            self.assertEqual(alternating[:1] + alternating[1::2] + alternating[2::2], linear)
            self.assertEqual(len(set(ordered)), 64)
            self.assertEqual(reverse, ordered[::-1])
            self.assertEqual(mixed[::2] + mixed[1::2], ordered)
            self.assertCountEqual(shuffled, ordered)
            self.assertNotEqual(shuffled, mixed)
            index, = Path('.git/objects/pack').glob('*.idx')
            listing = bench.git('verify-pack', '-v', index).splitlines()
            offsets = {bytes.fromhex(row.split()[0].decode()): int(row.split()[4])
                       for row in listing if b' blob ' in row}
            self.assertEqual(offsets[linear[1][0]] - offsets[linear[0][0]], 4124)
            for left, right in zip(alternating[1::2], alternating[2::2], strict=True):
                self.assertEqual(offsets[right[0]] - offsets[left[0]], 98976)
            for left, right in zip(mixed[::2], mixed[1::2]):
                self.assertGreater(offsets[right[0]] - offsets[left[0]], 2 * 65536)
            self.assertEqual([call.args[-2] for call in run.call_args_list[6:]],
                             ['gap-narrow', 'overrun-narrow', 'gap-middle', 'overrun-middle',
                              'gap-wide', 'overrun-wide', 'gap-cross'])
            for requests, overrun, gap in zip(gaps[:-1:2], gaps[1::2], (4124, 32992, 63922), strict=True):
                positions = [offsets[oid] for oid, _ in requests]
                _, left, right, back, advance, last, again, high, *repeat = positions
                self.assertTrue(left < back < left + 65536 <= advance < left + 65536 + 4096)
                self.assertEqual(right - advance, gap)
                self.assertTrue(advance < again < right <= high < last)
                self.assertLessEqual(last + 2062, right + 65536)
                self.assertGreater(last + 2062, advance + 65536)
                self.assertEqual(repeat, [advance, last])
                expected = [pos + 2062 if pos == last else pos for pos in positions]
                self.assertEqual([offsets[oid] for oid, _ in overrun], expected)
                self.assertEqual(expected[-1] + 2062 - (right + 65536), 448)
            _, left, right, *linear = [offsets[oid] for oid, _ in gaps[-1]]
            self.assertEqual(linear, list(range(left + 2062, right + 32 * 2062, 2062)))
            self.assertTrue(linear[-1] < right + 65536 < linear[-1] + 2062)

    def test_fetch_walk_work(self):
        import transfer_profile as tp

        root = dict(sid='root', thread='main')
        start = dict(root, event='cmd_name', name='fetch')
        enter = dict(root, event='region_enter', category='fetch', label='walk_objects')
        leave = dict(enter, event='region_leave', t_rel=.000020)
        done = dict(root, event='exit', code=0)
        tree = dict(root, event='data', category='odb', key='buffered_tree_bytes', value='259')
        row = dict(closure_objects=[4], closure_reused_lookups=[3], boundary_headers=[5],
                   boundary_blob_edges=[5], boundary_scan_reads=[1], boundary_scan_bytes=[100], boundary_workers=[1],
                   boundary_direct_hits=[0], boundary_direct_rows=[0])
        ranges = row.copy()
        events = [start, tree, enter, tree, dict(tree, value=260), dict(tree, sid='root/server'),
                  dict(tree, thread='worker'), leave, tree, done]
        bench.fetch_visits(map(json.dumps, events), ranges, [])
        self.assertEqual(ranges['buffered_tree_bytes'], [259, 260])
        timed = row.copy()
        clocks = [dict(root, event='data', category='fetch', key=k, value=str(v))
                  for k, v in zip(bench.WALK_FIELDS, [0, 18000, 1600, 3, 550])]
        nested = [dict(root, event='data', category='fetch', key=k, value=str(v))
                  for k, v in zip(bench.TREE_FIELDS, [2, 519, 399, 9000, 8000, 1000])]
        witness = [dict(root, event='data', category='fetch', key=k, value=str(v))
                   for k, v in zip(bench.WITNESS_FIELDS, [2, 3, 2])]
        streams = dict.fromkeys(bench.STREAM_FIELDS, 0)
        streams.update(tree_stored_count=1, tree_stored_bytes=259, tree_stored_compressed=270,
                       tree_stored_decode_ns=1000, tree_split_count=1, tree_split_bytes=260,
                       tree_split_compressed=129, tree_split_decode_ns=8000)
        stream_events = [dict(root, event='data', category='fetch', key=k, value=str(v)) for k, v in streams.items()]
        refills = [dict(root, event='data', category='fetch', key=k, value=str(v))
                   for k, v in zip(bench.REFILL_FIELDS, [1, 2, 65537, 2010])]
        events = [start, enter, leave, *clocks, *nested, *witness, *stream_events, *refills,
                  dict(stream_events[0], thread='worker'), dict(stream_events[1], sid='root/server'),
                  dict(clocks[0], thread='worker'),
                  dict(witness[0], thread='worker'), dict(witness[1], sid='root/server'),
                  dict(nested[0], thread='worker'), dict(nested[1], sid='root/server'), done]
        bench.fetch_visits(map(json.dumps, events), timed)
        work = tp.walk_summary(row, ranges, timed)
        self.assertEqual((work['buffered_bytes'], work['below_260'], work['walk_header_ns']), (519, 1, 0))
        self.assertEqual((work['tree_count'], work['tree_bytes'], work['tree_compressed']), (2, 519, 399))
        self.assertEqual(tuple(work[k] for k in bench.WITNESS_FIELDS), (2, 3, 2))
        for blobs in ([25], [False], [1, 1], [-1]):
            with self.assertRaisesRegex(ValueError, 'tree witness'):
                tp.check_walk(work, [4], blobs)
        self.assertEqual({key: work[key] for key in bench.STREAM_FIELDS}, streams)
        for metric in bench.STREAM_METRICS:
            key = f'tree_split_{metric}'
            with self.assertRaisesRegex(ValueError, 'inconsistent tree stream'):
                tp.check_walk(dict(work, **{key: work[key] + 1}), [4])
        # Preserve totals but move a byte or a clock tick to an impossible group.
        for wrong in [dict(tree_stored_compressed=269, tree_split_compressed=130),
                      dict(tree_fixed_decode_ns=1, tree_split_decode_ns=7999),
                      dict(tree_dynamic_compressed=1, tree_split_compressed=128),
                      dict(tree_multi_bytes=1, tree_split_bytes=259)]:
            with self.assertRaisesRegex(ValueError, 'impossible'):
                tp.check_walk(dict(work, **wrong), [4])
        self.assertEqual(tuple(work[k] for k in bench.REFILL_FIELDS), (1, 2, 65537, 2010))
        tp.check_walk(dict(work, **dict.fromkeys(bench.REFILL_FIELDS, 0)), [4])  # Resident split.
        for wrong in (dict(tree_refilled=2), dict(tree_refilled=0), dict(tree_refill_calls=0),
                      dict(tree_refill_bytes=1), dict(tree_refill_bytes=131073), dict(tree_refill_ns=8001),
                      dict(tree_refilled=0, tree_refill_calls=0, tree_refill_bytes=0)):
            with self.assertRaisesRegex(ValueError, 'refill work'):
                tp.check_walk(dict(work, **wrong), [4])
        for field in (*bench.TREE_FIELDS, *bench.WITNESS_FIELDS, *bench.STREAM_FIELDS, *bench.REFILL_FIELDS):
            partial = work.copy()
            del partial[field]
            with self.assertRaises(ValueError):
                tp.check_walk(partial, [4])
            for bad in ([], [0, 0]):
                with self.assertRaises(ValueError):
                    tp.walk_summary(row, ranges, dict(timed, **{field: bad}))
        for key, bad in [('tree_count', 3), ('tree_bytes', 518), ('tree_compressed', 1),
                         ('tree_decode_ns', 9001), ('tree_hash_ns', -1), ('tree_output_ns', True),
                         ('walk_trees', 5), ('walk_trees', 2), ('buffered', 4), ('buffered_bytes', 259),
                         ('walk_tree_bytes', 518), ('below_260', 2), ('walk_body_ns', 21000),
                         ('walk_links_ns', True), ('walk_header_ns', -1), ('walk_seed_trees', 0),
                         ('walk_negative_edges', 1), ('walk_negative_edges', 28), ('walk_inherited_trees', 3),
                         ('walk_seed_trees', False), ('walk_inherited_trees', -1)]:
            with self.assertRaises(ValueError, msg=key):
                tp.check_walk(dict(work, **{key: bad}), [4])
        for key in row:
            with self.assertRaisesRegex(ValueError, key):
                tp.walk_summary(row, ranges, dict(timed, **{key: [999]}))
        for bad in ([], [0, 0]):
            with self.assertRaises(ValueError):
                tp.walk_summary(row, ranges, dict(timed, walk_header_ns=bad))

    def test_walk_without_buffered_trees(self):
        import transfer_profile as tp

        work = dict.fromkeys((*bench.WALK_FIELDS, *bench.TREE_FIELDS), 0)
        work.update(walk_us=4, walk_body_ns=2000, buffered=0, buffered_bytes=0, below_260=0,
                    walk_trees=1, walk_tree_bytes=25)
        tp.check_walk(work, [2])
        work.update(dict.fromkeys(bench.WITNESS_FIELDS, 0))
        tp.check_walk(work, [2])
        work.update(dict.fromkeys(bench.STREAM_FIELDS, 0))
        tp.check_walk(work, [2])
        with self.assertRaisesRegex(ValueError, 'tree witness'):
            tp.check_walk(work, [2], [1])  # No seed could have supplied this blob.
        for key in bench.TREE_FIELDS:
            with self.assertRaises(ValueError, msg=key):
                tp.check_walk(dict(work, **{key: 1}), [2])

    def test_pack_probe_regions(self):
        import transfer_profile as tp
        import hour_compare as hc

        pack = 'a' * 40
        root = dict(sid='root', thread='main')
        walk = dict(root, event='region_enter', category='fetch', label='walk_objects')
        parse = dict(walk, label='boundary_parse')
        window = dict(root, event='data', category='odb', key='pack_window', value=f'{pack} 10 8')
        events = [dict(root, event='cmd_name', name='fetch'), window, walk, window,
                  dict(window, thread='worker'), dict(window, sid='root/server'),
                  dict(walk, event='region_leave', t_rel=.01), parse,
                  dict(window, key='boundary_pack', value=pack),
                  dict(window, key='pack_ordered', value='14 8'), dict(window, value=f'{pack} 16 8'),
                  dict(parse, event='region_leave', t_rel=.02), dict(root, event='exit', code=0)]
        probe = dict(boundary_scan_reads=[1], boundary_scan_bytes=[8])
        ranges = []
        bench.fetch_visits(map(json.dumps, events), probe, ranges)
        self.assertEqual(len(ranges), 4)
        detail = tp.pack_overlap(ranges, probe)
        self.assertEqual(detail['coverage'], {'walk': 4, 'walk+ordered': 2, 'walk+ordered+base': 2,
                                              'ordered+base': 4, 'base': 2})
        row = dict(probe, pack_overlap=detail, closure_objects=[1], boundary_headers=[1], boundary_blob_edges=[1])
        self.assertIn('walk+ordered+base 2', hc.overlap_report(row))
        for coverage in ({'walk': 8}, {'ordered': 9}, {'other': 1}, {'walk': True}, None):
            with self.assertRaisesRegex(ValueError, 'pack'):
                hc.receiver(dict(row, pack_overlap=dict(detail, coverage=coverage)))
        with self.assertRaisesRegex(ValueError, 'disagrees'):
            hc.receiver(dict(row, boundary_scan_bytes=[7]))
        for change in ({'boundary_scan_reads': [2]}, {'boundary_scan_bytes': [9]},
                       {'fetch_phases_us': probe['fetch_phases_us'] + [['boundary_retry', 0]]}):
            with self.assertRaises(ValueError):
                tp.pack_overlap(ranges, dict(probe, **change))
        for bad in (ranges[2:], ranges + ranges[1:2], ranges[:-1] + [('boundary_parse', 'pack_window', 'b' * 40 + ' 1 2')]):
            with self.assertRaises(ValueError):
                tp.pack_overlap(bad, probe)
        for value in ('-1 1', '0 0', '2 65537', '3 2 1', f'{1 << 64} 4'):
            with self.assertRaisesRegex(ValueError, 'pack range'):
                tp.pack_overlap(ranges + [('boundary_parse', 'pack_ordered', value)], probe)

    def test_boundary_scan_sources(self):
        import transfer_profile as tp
        import hour_compare as hc

        root = dict(sid='root', thread='main')
        parse = dict(root, event='region_enter', category='fetch', label='boundary_parse')
        data = dict(root, event='data', category='odb')
        counters = dict(targets=6, bases=4, backward=1, forward=1, split=1, ofs=3, ref=2, prefixes=4,
                        ofs_adjacent=1, ofs_near=1, ofs_far=0, ofs_missing=1)
        records = [dict(data, key='scan_' + k, value=str(v)) for k, v in counters.items()]
        events = [dict(root, event='cmd_name', name='fetch'), *records, parse,
                  dict(records[0], thread='worker'), dict(records[1], sid='root/server'), *records,
                  dict(parse, event='region_leave', t_rel=.005), dict(root, event='exit', code=0)]
        probe = dict(boundary_headers=[9], boundary_blob_edges=[7], boundary_scan_reads=[1], boundary_scan_bytes=[70])
        bench.fetch_visits(map(json.dumps, events), probe, [])
        self.assertEqual(probe['scan_sources'], counters)
        probe['fetch_phases_us'].insert(0, ['walk_objects', 100])
        pack = 'b' * 40
        ranges = [('boundary_parse', 'boundary_pack', pack), ('boundary_parse', 'pack_ordered', '12 70'),
                  ('boundary_parse', 'pack_window', pack + ' 82 5')]
        result = tp.pack_overlap(ranges, probe)
        row = dict(probe, pack_overlap=result)
        self.assertIn('base parses backward/forward/split/window 1/1/1/1', hc.overlap_report(row))
        self.assertIn('requested OFS rows 1/2–8/9+/unrequested 1/1/0/1', hc.overlap_report(row))
        for k in bench.OFS_FIELDS:
            partial = counters.copy()
            del partial[k]
            with self.assertRaises(ValueError):
                tp.check_sources(partial, probe, 1)
        for key, value in [('targets', 8), ('targets', 4), ('bases', 6), ('ofs', 0), ('ref', 6),
                           ('split', 3), ('prefixes', 1), ('prefixes', 6), ('backward', True), ('forward', -1)]:
            with self.assertRaises(ValueError, msg=key):
                hc.overlap_report(dict(row, pack_overlap=dict(result, sources=dict(counters, **{key: value}))))
        with self.assertRaises(ValueError):
            tp.pack_overlap(ranges[:-1], probe)
        with self.assertRaises(ValueError):
            tp.pack_overlap(ranges, dict(probe, scan_sources={}))
        with self.assertRaises(ValueError):
            bench.fetch_visits(map(json.dumps, events[:-2] + records + events[-2:]), {}, [])
        complete = dict(counters, backward=3, split=0)
        tp.check_sources(complete, probe, 0)
        with self.assertRaises(ValueError):
            tp.check_sources(complete, probe, 1)

    def test_requested_ofs_distances(self):
        import transfer_profile as tp

        row = dict(boundary_headers=[13], boundary_blob_edges=[13])
        dense = dict(targets=13, bases=2, forward=2, backward=0, split=0, ofs=4, ref=1, prefixes=5,
                     ofs_adjacent=2, ofs_near=1, ofs_far=1, ofs_missing=0)
        tp.check_sources(dense, row, 0)
        # Multiple requested deltas may share a base outside the requested set.
        gaps = dict(dense, targets=11, bases=3, ofs_adjacent=0, ofs_near=0, ofs_far=0, ofs_missing=4)
        tp.check_sources(gaps, row, 1)
        tp.check_sources(dict(dense, targets=12, prefixes=4, ofs_adjacent=1), row, 0)
        for changes in (dict(ofs_adjacent=True), dict(ofs_near=-1), dict(ofs_far=2), dict(ofs_far=0),
                        dict(ofs_near=0, ofs_missing=1), dict(ofs=3, ref=2)):
            with self.assertRaises(ValueError):
                tp.check_sources(dict(dense, **changes), row, 0)
        # A nine-row jump needs at least ten distinct requested positions.
        for n in (9, 10):
            small = dict(row, boundary_headers=[n])
            if n == 9:
                with self.assertRaisesRegex(ValueError, 'OFS distances'):
                    tp.check_sources(dict(dense, targets=n), small, 0)
            else:
                tp.check_sources(dict(dense, targets=n), small, 0)

    def test_pack_overlap_matches_byte_sets(self):
        import collections
        import random
        import transfer_profile as tp
        import hour_compare as hc

        rng = random.Random(41)
        for width in (40, 64):
            pack = 'a' * width
            for _ in range(32):
                events = []
                covered = collections.defaultdict(set)
                previous = collections.defaultdict(list)
                expected_repeats = dict(immediate=0, alternating=0)
                ordered = []
                for name in ('walk', 'ordered', 'base'):
                    phase = 'walk_objects' if name == 'walk' else 'boundary_parse'
                    if name == 'ordered':
                        events.append((phase, 'boundary_pack', pack))
                    for _ in range(rng.randrange(int(name == 'ordered'), 8)):
                        start, size = rng.randrange(32), rng.randrange(1, 16)
                        source = 'b' * width if name == 'walk' and rng.randrange(2) else pack
                        if name == 'walk':
                            history = previous[source]
                            current = set(range(start, start + size))
                            if history:
                                expected_repeats['immediate'] += len(current & history[-1])
                            if len(history) >= 2:
                                expected_repeats['alternating'] += len((current & history[-2]) - history[-1])
                            history.append(current)
                        for pos in range(start, start + size):
                            covered[source, pos].add(name)
                        if name == 'ordered':
                            ordered.append(size)
                            events.append((phase, 'pack_ordered', f'{start} {size}'))
                        else:
                            events.append((phase, 'pack_window', f'{source} {start} {size}'))
                probe = dict(fetch_phases_us=[['walk_objects', 0], ['boundary_parse', 0]],
                             boundary_scan_reads=[len(ordered)], boundary_scan_bytes=[sum(ordered)])
                expected = collections.Counter('+'.join(k for k in ('walk', 'ordered', 'base') if k in names)
                                               for names in covered.values())
                detail = tp.pack_overlap(events, probe)
                self.assertEqual(detail['coverage'], dict(expected))
                self.assertEqual(detail['walk_repeats'], expected_repeats)
                hc.overlap_report(dict(probe, pack_overlap=detail))

    def test_walk_repeat_distances(self):
        import transfer_profile as tp
        import hour_compare as hc

        pack = 'a' * 40
        probe = dict(fetch_phases_us=[['walk_objects', 0], ['boundary_parse', 0]],
                     boundary_scan_reads=[1], boundary_scan_bytes=[10])
        reads = [('walk_objects', 'pack_window', f'{pack} {start} 10') for start in (0, 5, 0, 20, 40, 0)]
        scan = [('boundary_parse', 'boundary_pack', pack), ('boundary_parse', 'pack_ordered', '0 10')]
        detail = tp.pack_overlap(reads + scan, probe)
        self.assertEqual(detail['walk_repeats'], dict(immediate=10, alternating=5))
        row = dict(probe, pack_overlap=detail)
        self.assertIn('immediate/alternating/older 10/5/10', hc.overlap_report(row))
        for bad in (None, {}, dict(immediate=0), dict(immediate=1, alternating=False),
                    dict(immediate=-1, alternating=0), dict(immediate=20, alternating=6)):
            with self.assertRaisesRegex(ValueError, 'walk repeats'):
                hc.overlap_report(dict(row, pack_overlap=dict(detail, walk_repeats=bad)))
        for count in (2, 3):
            detail = tp.pack_overlap(reads[:count] + scan, probe)
            detail['walk_repeats'] = dict(immediate=0, alternating=0)
            with self.assertRaisesRegex(ValueError, 'inconsistent walk repeats'):
                hc.overlap_report(dict(row, pack_overlap=detail))
        # Three identical reads repeat 20 bytes, but only the last call
        # could contribute alternating bytes and it cannot exceed 10.
        detail = tp.pack_overlap(reads[:1] * 3 + scan, probe)
        self.assertEqual(detail['walk_repeats'], dict(immediate=20, alternating=0))
        detail['walk_repeats'] = dict(immediate=9, alternating=11)
        with self.assertRaisesRegex(ValueError, 'inconsistent walk repeats'):
            hc.overlap_report(dict(row, pack_overlap=detail))

    def test_fetch_receiver_reads(self):
        import transfer_profile

        lines = [
            '  7  0.000000 pread64(3</client/.git/objects/pack/a.pack>,  <unfinished ...>',
            '8 0.000001 pread64(4</source/.git/objects/pack/a.pack>, "abc", 3, 0) = 3 <0.000002>',
            '7 0.000002 <... pread64 resumed>"bc", 3, 1) = 2 <0.000003>',
            '7 0.000003 pread64(5</client/.git/objects/pack/a.idx>, "c", 1, 3) = 1 <0.000001>',
            '7 0.000004 pread64(3</client/.git/objects/pack/a.pack>, "", 4, 2) = -1 EIO',
            '7 0.000005 read(3</client/.git/objects/pack/a.pack>, "x", 1) = 1',
        ]
        self.assertEqual(transfer_profile.fetch_reads(lines, Path('/client')), {
            '.pack': dict(calls=1, bytes=2, repeated_bytes=0, other_repeated_bytes=0,
                          over_4k=dict(calls=0, bytes=0, repeated_bytes=0)),
            '.idx': dict(calls=1, bytes=1, repeated_bytes=0, other_repeated_bytes=0,
                         prefix_over_64k=dict(calls=0, bytes=0, repeated_bytes=0)),
        })

    def test_fetch_receiver_overlap(self):
        import transfer_profile

        def pread(name, offset, returned, text='...'):
            return (f'7 0.01 pread64(3</client/.git/objects/pack/{name}>, "{text}", 4096, {offset}) '
                    f'= {returned} <0.001>')

        # Returned spans, not requested lengths. Reordered, nested and repeated reads
        # count once per extra byte; equal offsets in other files are independent.
        lines = [pread('a.pack', 5, 10), pread('a.pack', 0, 10), pread('a.pack', 1, 2),
                 pread('a.pack', 5, 10, ') = 999'), pread('a.pack', 15, 4), pread('a.pack', 19, 0),
                 pread('b.pack', 0, 8), pread('a.idx', 0, 5), pread('a.idx', 4, 3)]
        self.assertEqual(transfer_profile.fetch_reads(lines, Path('/client')), {
            '.pack': dict(calls=7, bytes=44, repeated_bytes=17, other_repeated_bytes=17,
                          over_4k=dict(calls=0, bytes=0, repeated_bytes=0)),
            '.idx': dict(calls=2, bytes=8, repeated_bytes=1, other_repeated_bytes=1,
                         prefix_over_64k=dict(calls=0, bytes=0, repeated_bytes=0)),
        })
        with self.assertRaises(ValueError):
            transfer_profile.fetch_reads([pread('a.pack', '?', 1)], Path('/client'))

    def test_large_index_prefix_overlap(self):
        import hour_compare
        import transfer_profile

        # Count only the returned prefix, not a short read, a large bucket or
        # a same-size prefix in another file as a repeated promotion.
        reads = [('a', 0, 65536), ('a', 0, 80000), ('a', 1032, 90000),
                 ('b', 0, 70000), ('a', 0, 65537), ('a', 0, 80000)]
        lines = [f'7 0.01 pread64(3</client/.git/objects/pack/{name}.idx>, "...", 100000, {start}) = {size}'
                 for name, start, size in reads]
        totals = transfer_profile.fetch_reads(lines, Path('/client'))
        index = totals['.idx']
        self.assertEqual(index['calls'], 6)
        self.assertEqual(index['prefix_over_64k'], dict(calls=4, bytes=295537, repeated_bytes=145537))
        row = dict(receiver_pread=totals)
        self.assertEqual(hour_compare.receiver(row)[-1], '4/295537/145537')
        for change in [dict(calls=7), dict(bytes=4 * 65536), dict(repeated_bytes=index['repeated_bytes'] + 1)]:
            broken = copy.deepcopy(row)
            broken['receiver_pread']['.idx']['prefix_over_64k'].update(change)
            with self.assertRaisesRegex(ValueError, 'invalid large index reads'):
                hour_compare.receiver(broken)

    def test_large_pack_overlap(self):
        import transfer_profile

        reads = [('a', 0, 4096), ('a', 1024, 8192), ('a', 4096, 8192), ('b', 0, 4097)]
        lines = [f'7 0.01 pread64(3</client/.git/objects/pack/{name}.pack>, "...", 65536, {start}) = {size}'
                 for name, start, size in reads]
        pack = transfer_profile.fetch_reads(lines, Path('/client'))['.pack']
        self.assertEqual(pack['repeated_bytes'], 8192)
        self.assertEqual(pack['over_4k'], dict(calls=3, bytes=20481, repeated_bytes=5120))

    def test_receiver_repeat_partition(self):
        import hour_compare as hc
        import transfer_profile

        # Same file offsets can be copied repeatedly by both classes. Bytes in
        # both unions count once in cross, independent of process and order.
        reads = [('a.pack', 0, 8192), ('a.pack', 4096, 8192), ('a.pack', 6144, 4096),
                 ('a.pack', 6144, 4096), ('b.pack', 6144, 4096), ('a.pack', 0, 0),
                 ('a.idx', 0, 70000), ('a.idx', 0, 66000), ('a.idx', 1, 80000),
                 ('a.idx', 0, 65536), ('a.idx', 2, 8)]
        lines = [f'{i+1} 0.01 pread64(3</client/.git/objects/pack/{name}>, "...", 80000, {start}) = {size}'
                 for i, (name, start, size) in enumerate(reads)]
        totals = transfer_profile.fetch_reads(lines, Path('/client'))
        self.assertEqual(totals, transfer_profile.fetch_reads(reversed(lines), Path('/client')))
        row = dict(receiver_pread=totals)
        self.assertEqual(hc.receiver(row)[3:], (
            '12288/201543', '16384/80001', '4096/4096', '65543/70000',
            '2/16384/4096', '2/136000/66000'))
        old = copy.deepcopy(row)
        del old['receiver_pread']['.pack']['other_repeated_bytes']
        with self.assertRaisesRegex(ValueError, 'incomplete receiver overlap'):
            hc.receiver(old)
        del old['receiver_pread']['.idx']['other_repeated_bytes']
        self.assertEqual(hc.receiver(old)[4:7], ('16384/80001', '—', '—'))
        for arm in (old, row):
            arm['calls'] = dict(pread64=11)
        name = 'go/fetch-ssh-little'
        with contextlib.redirect_stdout(io.StringIO()) as out:
            hc.compare_transfer({name: {'fori': (0, old)}}, {name: {'fori': (0, row)}}, counts_only=True)
        table = [line for line in out.getvalue().splitlines() if line.startswith('|')]
        self.assertEqual(len(table), 3)
        self.assertEqual(len({line.count('|') for line in table}), 1)
        self.assertIn('|— → 4096/4096|— → 65543/70000|', table[-1])

    def test_receiver_impossible_coverage(self):
        import hour_compare as hc

        empty = dict(calls=0, bytes=0, repeated_bytes=0)
        self.assertEqual(hc.receiver(dict(receiver_pread={'.pack': empty, '.idx': empty}))[4], '0/0')
        for parts in (None, {}, {'.pack': empty}, {'.pack': empty, '.idx': dict(calls=0, bytes=0)}):
            with self.assertRaisesRegex(ValueError, 'incomplete receiver'):
                hc.receiver(dict(receiver_pread=parts))
        for change in (dict(calls=0, bytes=1), dict(calls=-1), dict(calls=True), dict(bytes=1.0),
                       dict(calls=1, bytes=400, repeated_bytes=400), dict(calls=3, bytes=10, repeated_bytes=7)):
            with self.subTest(change=change), self.assertRaisesRegex(ValueError, 'totals'):
                hc.receiver(dict(receiver_pread={'.pack': dict(empty, **change), '.idx': empty}))
        scan = dict(calls=1, bytes=9000, repeated_bytes=0)
        pack = dict(calls=2, bytes=10000, repeated_bytes=4000, over_4k=scan)
        for change in ({}, dict(bytes=14000, repeated_bytes=0), dict(over_4k=None),
                       dict(over_4k={}), dict(over_4k=dict(scan, repeated_bytes=1))):
            with self.subTest(change=change), self.assertRaisesRegex(ValueError, 'large pack'):
                hc.receiver(dict(receiver_pread={'.pack': dict(pack, **change), '.idx': empty}))
        index = dict(empty, prefix_over_64k=empty, other_repeated_bytes=0)
        for within in (True, None, -1, 1, 1001):
            bad = dict(pack, repeated_bytes=1000, other_repeated_bytes=within)
            with self.subTest(within=within), self.assertRaisesRegex(ValueError, 'pack overlap split'):
                hc.receiver(dict(receiver_pread={'.pack': bad, '.idx': index}))
        # A single 4097-byte scan cannot share 5000 distinct bytes with other reads.
        bad = dict(calls=3, bytes=10000, repeated_bytes=5000, other_repeated_bytes=0,
                   over_4k=dict(scan, bytes=4097))
        with self.assertRaisesRegex(ValueError, 'pack overlap split'):
            hc.receiver(dict(receiver_pread={'.pack': bad, '.idx': index}))

    def test_fetch_process_intersections(self):
        import fetch_structure

        def event(sid, kind, us, **extra):
            return dict(sid=sid, thread='main', event=kind, time=f'2026-01-01T00:00:00.{us:06}Z', **extra)

        events = []
        for name, start, stop in [('fetch', 1, 100), ('upload-pack', 2, 45), ('pack-objects', 6, 40),
                                  ('unpack-objects', 42, 64), ('rev-list', 70, 90)]:
            sid = 'root' if name == 'fetch' else 'root/' + name
            events.extend([event(sid, 'start', start), event(sid, 'cmd_name', start, name=name),
                           event(sid, 'exit', stop, code=0)])
        events.extend([event('root', 'child_exit', 68, child_id=0),
                       event('root', 'region_enter', 69, label='consume_refs'),
                       event('root', 'region_leave', 99, label='consume_refs')])
        result = fetch_structure.timeline(events, False)
        self.assertEqual(result['server_install_us'], 3)  # not 22 from the delayed reap
        self.assertEqual(result['server_check_us'], 0)
        self.assertEqual(result['spans_us']['rev-list'], [69, 89])
        for bad in (events[:-1], events + events[:1], [*events[:2], dict(events[2], code=1), *events[3:]]):
            with self.assertRaises(ValueError):
                fetch_structure.timeline(bad, False)

        # The native client can flush after the server; both installation
        # intervals and both checking intervals contribute, not their gaps.
        native = events[3:9] + events[:3]
        for label, start, end in [('verify_received', 20, 25), ('install_loose', 26, 28),
                                  ('walk_objects', 30, 38), ('boundary_parse', 42, 60)]:
            native.extend([event('root', 'region_enter', start, label=label),
                           event('root', 'region_leave', end, label=label)])
        result = fetch_structure.timeline(native, True)
        self.assertEqual(result['server_install_us'], 7)
        self.assertEqual(result['server_check_us'], 11)
        self.assertEqual(result['install_check_us'], 0)
        with self.assertRaises(ValueError):
            fetch_structure.timeline(native[:-1], True)

    def test_transfer_receiver_evidence(self):
        import fetch_structure as fs
        import hour_compare as hc
        import transfer_profile as tp

        sizes = ('small', 'go', 'go-200')
        data = {size: [dict(size=size, op=op, client=side, calls={}, host=dict(cpu='A'),
                            full=[dict(wall_ns=1000)] * 5)
                       for op in tp.operations(size) for side in ('git', 'fori')] for size in sizes}
        little = {(size, row['client']): row for size in sizes for row in data[size] if row['op'] == 'fetch-ssh-little'}
        git = little['go', 'git']
        native = little['go', 'fori']
        server = {'fetch': [0, 100], 'upload-pack': [5, 45], 'pack-objects': [15, 40]}
        oracle = dict(server, **{'consume_refs': [68, 99], 'unpack-objects': [42, 60], 'rev-list': [70, 90]})
        candidate = dict(server, verify_received=[36, 39], install_loose=[41, 43],
                         walk_objects=[44, 77], boundary_parse=[80, 96])
        objects = {name: {} for name in fs.PACKED}
        objects['rev-list'] = dict(tree_requests=3, tree_unique=2, tree_bytes=11, tree_unique_bytes=8)
        objects['loose-fetch'] = dict(blob_requests=1, blob_unique=1, blob_bytes=0, blob_unique_bytes=0)
        replay = dict(emitted=3, pack_accesses=27, distinct_offsets=26)
        with (patch.object(hc, 'archives', return_value=((1, 'a' * 40), sizes)),
              patch.object(hc.join, 'read_archive', side_effect=lambda s, m: json.dumps(data[s])),
              contextlib.redirect_stdout(io.StringIO())):
            _, old = hc.transfer(None)
            git['receiver'] = dict(pid_checked=False, objects={})
            with self.assertRaisesRegex(ValueError, 'per-process'):
                hc.transfer(None)
            del git['receiver']
            for size in ('go', 'small'):
                little[size, 'git']['connectivity'] = replay
            hc.transfer(None)  # Replay predates receiver attribution.
            for size in ('go', 'small'):
                little[size, 'git'].update(receiver=dict(pid_checked=True, objects=objects),
                                           timeline=fs.intersections(oracle, False))
                little[size, 'fori']['timeline'] = fs.intersections(candidate, True)
                if size == 'go':
                    with self.assertRaisesRegex(ValueError, 'inconsistent receiver evidence'):
                        hc.transfer(None)
            _, current = hc.transfer(None)
            for counts_only in (True, False):
                with contextlib.redirect_stdout(io.StringIO()) as out:
                    hc.compare_transfer(old, current, counts_only=counts_only)
                text = out.getvalue()
                self.assertIn('Git replay emitted/packed requests/distinct offsets: 3/27/26', text)
                self.assertIn('rev-list: tree 3/2/11/8', text)
                self.assertIn('loose-fetch: blob 1/1/0/0', text)
                self.assertEqual('install/check: 3/0/0' in text, not counts_only)
                self.assertEqual('install/check: 5/1/0' in text, not counts_only)
                self.assertEqual('boundary_parse 16' in text, not counts_only)
            for target, change in [(git, dict(timeline=None)), (native, dict(receiver={})),
                                   (data['go-200'][0], dict(connectivity=replay)),
                                   (native['timeline'], dict(server_check_us=True)),
                                   (git['timeline'], dict(server_install_us=22)),
                                   (oracle, {'fetch': [1, 100]}), (oracle, {'rev-list': [80, 101]}),
                                   (oracle, {'pack-objects': [2, 40]}), (oracle, {'consume_refs': [68, 99.0]}),
                                   (candidate, dict(walk_objects=[42, 77])), (candidate, dict(install_loose=[1, 2])),
                                   (replay, dict(emitted=4)), (replay, dict(distinct_offsets=28)),
                                   (replay, dict(pack_accesses=True)), (git['receiver'], dict(pid_checked=1)),
                                   (objects, {'rev-list': {}}), (objects, {'loose-fetch': {}}),
                                   (objects, {'made-up': {}}), (objects['rev-list'], dict(tree_bytes=17)),
                                   (objects['rev-list'], dict(tree_unique=4)), (objects['rev-list'], dict(tag_bytes=0)),
                                   (objects['rev-list'], dict(tree_unique=1)), (objects['rev-list'], dict(tree_bytes=-1)),
                                   (objects['rev-list'], dict(tree_unique_bytes=True))]:
                with self.subTest(change=change), patch.dict(target, change), self.assertRaises(ValueError):
                    hc.transfer(None)
            with patch.dict(objects):
                del objects['before']
                with self.assertRaisesRegex(ValueError, 'incomplete receiver phases'):
                    hc.transfer(None)

    def test_fetch_process_accesses(self):
        import fetch_structure

        with tempfile.TemporaryDirectory() as tmp, contextlib.chdir(tmp):
            directory = Path.cwd()
            log = directory / 'access'
            pack = 'pack-' + 'a' * 40 + '.pack'
            processes = {'fetch': 10, 'rev-list': 11, 'unpack-objects': 12}
            packed = dict.fromkeys(('before', 'after', 'update', 'unpack-objects'), [])
            packed['rev-list'] = [(pack, 14)]
            (directory / 'calls.10').write_text('')
            (directory / 'calls.12').write_text('')
            trace = directory / 'calls.11'
            for width in (40, 64):
                suffix = 'c' * (width - 2)
                line = f'write(4<{log}>, ".git/objects/pack/{pack} 14\\n", 71) = 71\n'
                opening = f'openat(AT_FDCWD, "x", O_RDONLY) = 5<{directory}/.git/objects/aa/{suffix}>\n'
                trace.write_text(opening + line + line.replace(str(log), str(log) + '.other'))
                loose = fetch_structure.process_accesses(directory, log, processes, packed)
                self.assertEqual(loose, {'rev-list': ['aa' + suffix]})
                for bad in ('', line * 2, line.replace('= 71', '= 7'), line.replace('14', '15')):
                    trace.write_text(bad)
                    with self.assertRaises(ValueError):
                        fetch_structure.process_accesses(directory, log, processes, packed)

    def test_git_fetch_boundary_replay(self):
        import fetch_structure
        import transfer_profile

        with tempfile.TemporaryDirectory() as tmp, contextlib.chdir(tmp), patch.dict(os.environ), \
                patch.object(bench, 'A', Path(os.getenv('FORI_GIT', 'git')), create=True), \
                patch.object(bench, 'TINY', True):
            root = Path.cwd()
            bench.environment(root)
            repo = bench.fixture('small', root)
            for _, _, _, data, cmd, save in bench.workloads(repo, root, ['fetch-ssh-little']):
                restore = save('base')
                old = bench.git('rev-parse', 'origin/main')
                access = fetch_structure.inspect_git(cmd(bench.A), data, root)
                self.assertFalse(access['pid_checked'])
                objects = access['objects']
                self.assertEqual(objects['rev-list']['tree_unique'], 3)
                self.assertGreater(objects['rev-list']['tree_unique_bytes'], 0)
                self.assertNotIn('blob_requests', objects['rev-list'])
                self.assertGreater(objects['update']['commit_requests'], 0)
                restore()
                sp.run(cmd(bench.A), capture_output=True, check=True)
                tip = bench.git('rev-parse', 'origin/main')
                result = transfer_profile.connectivity(root, old, tip)
                self.assertEqual(result['emitted'], 3)
                self.assertGreater(result['distinct_offsets'], result['emitted'])
                self.assertGreaterEqual(result['pack_accesses'], result['distinct_offsets'])
                self.assertEqual(result['pack_accesses'], sum(v for k, v in objects['rev-list'].items()
                                                             if k.endswith('_requests')))
                self.assertEqual(bench.git('rev-parse', 'origin/main'), old)
                restore()
                self.assertNotEqual(sp.run([bench.A, 'cat-file', '-e', tip.strip()]).returncode, 0)

    def test_fetch_closure_trace(self):
        client = dict(sid='client', event='cmd_name', name='fetch')
        count = dict(sid='client', event='data', category='fetch', key='closure_objects', value='21')
        exit_ok = dict(sid='client', event='exit', code=0)

        def visits(*events):
            return bench.fetch_visits(map(json.dumps, events))

        # Upload-pack children can flush first. Keep separate successful walks, including zero.
        self.assertEqual(visits(dict(client, sid='client/sub'), dict(count, sid='client/sub'), client,
                                dict(count, category='other'), count, dict(count, value=0), exit_ok), [21, 0])
        self.assertEqual(visits(client, exit_ok), [])
        import join
        edge = dict(count, key='boundary_blob_edges', value='31')
        boundary = {}
        headers = dict(count, key='boundary_headers', value='34')
        events = [client, dict(edge, sid='client/sub'), dict(headers, sid='client/sub'), headers, edge, count, exit_ok]
        counts = bench.fetch_visits(map(json.dumps, events), boundary)
        self.assertEqual(join.closure_visits(dict(closure_objects=counts, **boundary)),
                         '21 (batched blob edges: 31) (headers parsed: 34)')
        scan = dict(closure_objects=counts, **boundary, boundary_scan_reads=[2], boundary_scan_bytes=[8192])
        self.assertIn('ordered reads/B: 2/8192', join.closure_visits(scan))
        for key in scan.keys() - {'closure_objects'}:
            with self.assertRaisesRegex(ValueError, 'without closure counts'):
                join.closure_visits({key: scan[key]})
        for key in ('boundary_scan_reads', 'boundary_scan_bytes', 'boundary_headers'):
            incomplete = scan.copy()
            del incomplete[key]
            with self.assertRaisesRegex(ValueError, 'boundary scan'):
                join.closure_visits(incomplete)
        for invalid in ([], [0], [1], [3, 4], ['8192'], [True], [131073]):
            with self.assertRaisesRegex(ValueError, 'boundary scan'):
                join.closure_visits(dict(scan, boundary_scan_bytes=invalid))
        for invalid in ([], [0], [-1], [3, 4], ['34']):
            with self.assertRaises(ValueError):
                join.closure_visits(dict(closure_objects=counts, boundary_blob_edges=[31], boundary_headers=invalid))
        for invalid in ([], [0], [-1], [3, 4], ['31']):
            with self.assertRaises(ValueError):
                join.closure_visits(dict(closure_objects=counts, boundary_blob_edges=invalid))
        for bad in ([client, count], [client, dict(exit_ok, sid='client/sub')],
                    [client, dict(exit_ok, code=1)], [client, client, exit_ok],
                    [client, dict(count, value='-1'), exit_ok]):
            with self.assertRaises(ValueError):
                visits(*bad)

    def test_boundary_direct_searches(self):
        import hour_compare as hc

        start = dict(sid='client', event='cmd_name', name='fetch')
        events = [start]
        for rows, hits, edges in [(0, 0, 12), (4096, 1850, 2049), (4096, 5000, 5001)]:
            for key, n in [('boundary_direct_rows', rows), ('boundary_direct_hits', hits),
                           ('boundary_blob_edges', edges), ('boundary_headers', min(edges, 4000)),
                           ('closure_objects', 7)]:
                event = dict(sid='client', event='data', category='fetch', key=key, value=str(n))
                events.extend([dict(event, sid='client/helper'), event])
        events.append(dict(sid='client', event='exit', code=0))
        row = {}
        row['closure_objects'] = bench.fetch_visits(map(json.dumps, events), row)
        self.assertEqual(row['boundary_direct_rows'], [0, 4096, 4096])
        self.assertEqual(row['boundary_direct_hits'], [0, 1850, 5000])
        counts = '0/0/12 + 4096/1850/199 + 4096/5000/1'
        self.assertIn(counts, hc.receiver(row)[0])
        with contextlib.redirect_stdout(io.StringIO()) as out:
            hc.phase_report([('probe', dict(row, fetch_phases_us=[['boundary_lookup', 15]]))])
        self.assertIn(counts, out.getvalue())
        for key in ('boundary_direct_rows', 'boundary_direct_hits', 'boundary_headers'):
            missing = row.copy()
            del missing[key]
            with self.assertRaisesRegex(ValueError, 'incomplete boundary searches'):
                hc.receiver(missing)
        for bad in ([], None, [0], [0, 4095, 4096], [0, 4097, 4096], [0, 65536, 4096], [False, 4096, 4096]):
            with self.assertRaisesRegex(ValueError, 'boundary searches'):
                hc.receiver(dict(row, boundary_direct_rows=bad))
        for bad in ([1, 0, 0], [0, -1, 0], [0, 2049, 0], [0, '1', 0], [0, True, 0]):
            with self.assertRaisesRegex(ValueError, 'boundary searches'):
                hc.receiver(dict(row, boundary_direct_hits=bad))
        with self.assertRaisesRegex(ValueError, 'invalid boundary searches'):
            hc.receiver(dict(row, boundary_headers=[12, 2049, 4097]))
        del row['boundary_direct_rows'], row['boundary_direct_hits']
        self.assertNotIn('direct hits', hc.receiver(row)[0])

    def test_fetch_verified_lookup_reuse(self):
        import hour_compare as hc

        start = dict(sid='client', event='cmd_name', name='fetch')
        done = dict(sid='client', event='exit', code=0)
        reused = dict(sid='client', event='data', category='fetch', key='closure_reused_lookups', value='3')
        visits = dict(reused, key='closure_objects', value='5')
        events = [start, dict(reused, sid='client/server'), reused, visits,
                  dict(reused, value=0), dict(visits, value=0), done]
        row = {}
        row['closure_objects'] = bench.fetch_visits(map(json.dumps, events), row)
        self.assertEqual(row, dict(closure_objects=[5, 0], closure_reused_lookups=[3, 0]))
        self.assertIn('reused lookups: 3 + 0', hc.receiver(row)[0])
        self.assertNotIn('reused lookups', hc.receiver(dict(closure_objects=[5, 0]))[0])
        for counts in ([], [1], [6, 0], [0, 1], [-1, 0], [True, 0], ['1', 0], None):
            with self.assertRaisesRegex(ValueError, 'lookup reuse'):
                hc.receiver(dict(row, closure_reused_lookups=counts))
        with self.assertRaisesRegex(ValueError, 'lookup reuse'):
            hc.receiver(dict(closure_reused_lookups=[1]))
        with self.assertRaisesRegex(ValueError, 'closure_reused_lookups'):
            bench.fetch_visits(map(json.dumps, [start, dict(reused, value=-1), done]), {})

    def test_fetch_phase_ranking_requires_matched_paths(self):
        import hour_compare as hc

        name = 'go/fetch-ssh-little/plain'
        labels = ('verify_received', 'install_loose', 'negative_trees', 'walk_objects',
                  'boundary_lookup', 'boundary_sort', 'boundary_parse')
        jobs = [{name: dict(host=dict(cpu='N2'), fetch_phases_us=list(zip(labels, [0, 1, 3, n, 20, 5, 8])))}
                for n in (6, 10, 800)]

        def output():
            with contextlib.redirect_stdout(io.StringIO()) as out:
                hc.rank_fetch_phases(jobs)
            return out.getvalue()

        self.assertIn('boundary_lookup 20, walk_objects 10, boundary_parse 8', output())
        self.assertIn('verify_received 0', output())
        jobs[0][name]['fetch_phases_us'].append(('boundary_retry', 100))
        self.assertIn('no phase ranking', output())
        del jobs[0][name]['fetch_phases_us']
        self.assertIn('no phase ranking', output())
        for job in jobs:
            job[name].pop('fetch_phases_us', None)
        self.assertEqual(output(), '')

    def test_boundary_parse_work(self):
        import transfer_profile as tp

        start = dict(sid='client', event='cmd_name', name='fetch')
        enter = dict(sid='client', thread='main', event='region_enter', category='fetch', label='boundary_parse')
        leave = dict(enter, event='region_leave', t_rel=.000010)
        done = dict(sid='client', event='exit', code=0)
        # 7000 + 6000 exceeds the enclosing clock unless the refill is counted once.
        values = dict(ordered_read_ns=7000, prefix_ns=6000, prefix_read_ns=3000, prefix_count=2, prefix_compressed=53,
                      range_sum_ns=0, range_max_ns=0, range_scope_ns=0, range_resolve_ns=0)
        events = [dict(enter, event='data', key=k, value=str(v)) for k, v in values.items()]
        timed = {}
        workers = dict(enter, event='data', key='boundary_workers', value='1')
        bench.fetch_visits(map(json.dumps, [start, enter, *events, workers, dict(events[0], thread='worker'),
                                            dict(events[1], sid='client/server'), leave, done]), timed)
        row = dict(pack_overlap=dict(sources=dict(prefixes=2)), fetch_phases_us=[['boundary_parse', 91]], boundary_workers=[1])
        work = tp.parse_summary(row, timed)
        self.assertEqual(work, dict(values, parse_us=10))
        for field in bench.PARSE_FIELDS:
            for invalid in ([], [0, 1], [True], [-1]):
                with self.assertRaises(ValueError):
                    tp.parse_summary(row, dict(timed, **{field: invalid}))
            with self.assertRaises(ValueError):
                tp.check_parse({k: v for k, v in work.items() if k != field}, row)
        for change in (dict(range_scope_ns=1), dict(range_bytes=[]), dict(prefix_count=3), dict(prefix_compressed=1), dict(prefix_read_ns=6001),
                       dict(ordered_read_ns=2999), dict(prefix_read_ns=1999), dict(parse_us=8)):
            with self.assertRaises(ValueError):
                tp.check_parse(dict(work, **change), row)
        for path in ([], [['boundary_parse', 1]] * 2, [['boundary_parse', 1], ['boundary_retry', 1]]):
            with self.assertRaises(ValueError):
                tp.parse_summary(row, dict(timed, fetch_phases_us=path))
            with self.assertRaises(ValueError):
                tp.check_parse(work, dict(row, fetch_phases_us=path))
        with self.assertRaisesRegex(ValueError, 'outside boundary parse'):
            bench.fetch_visits(map(json.dumps, [start, *events, done]), {})
        empty = dict(row, pack_overlap=dict(sources=dict(prefixes=0)))
        zero = dict.fromkeys(work, 0)
        tp.check_parse(zero, empty)
        for key in ('prefix_ns', 'prefix_read_ns', 'prefix_compressed'):
            with self.assertRaises(ValueError):
                tp.check_parse(dict(zero, **{key: 1}), empty)

    def test_range_event_order(self):
        start = dict(sid='client', event='cmd_name', name='fetch')
        enter = dict(sid='client', thread='main', event='region_enter', category='fetch', label='boundary_parse')
        leave = dict(enter, event='region_leave', t_rel=.000010)
        done = dict(sid='client', event='exit', code=0)
        events = [dict(enter, event='data', key=k, value=str(v))
                  for values in [(300, 1200, 500, 1), (100, 800, 200, 0)]
                  for k, v in zip(bench.INTERVAL_FIELDS, values, strict=True)]
        row = {}
        bench.fetch_visits(map(json.dumps, [start, enter, dict(events[2], thread='worker'), *events, leave, done]), row)
        self.assertEqual(row['range_start_ns'], [300, 100])
        self.assertEqual(row['range_bytes'], [500, 200])
        for broken in (events[:-1], events[1:], [events[0], events[4], *events[1:4], *events[5:]]):
            with self.assertRaises(ValueError):
                bench.fetch_visits(map(json.dumps, [start, enter, *broken, leave, done]), {})
        with self.assertRaisesRegex(ValueError, 'outside boundary parse'):
            bench.fetch_visits(map(json.dumps, [start, *events, done]), {})

    def test_parallel_boundary_ranges(self):
        import hour_compare as hc
        import transfer_profile as tp

        row = dict(pack_overlap=dict(sources=dict(prefixes=2, targets=8192)), boundary_workers=[4],
                   fetch_phases_us=[['boundary_parse', 20]], boundary_blob_edges=[8200], boundary_headers=[8192],
                   boundary_direct_hits=[0], boundary_direct_rows=[0], boundary_scan_reads=[8], boundary_scan_bytes=[100])
        self.assertIn('scan workers: 4', hc.boundary_searches(row))
        for workers in ([0], [5], [True], [1, 2], None):
            with self.assertRaises(ValueError):
                hc.boundary_searches(dict(row, boundary_workers=workers))
        for change in (dict(boundary_headers=[8191]), dict(boundary_scan_reads=[3])):
            with self.assertRaises(ValueError):
                hc.boundary_searches(dict(row, **change))
        # 25 us combined worker activity can fit inside 10 us of wall time.
        values = dict(ordered_read_ns=20000, prefix_ns=7000, prefix_read_ns=2000, prefix_count=2, prefix_compressed=36,
                      range_sum_ns=26000, range_max_ns=9000, range_scope_ns=10500, range_resolve_ns=400)
        intervals = dict(range_start_ns=[1000, 500, 2000, 3500], range_stop_ns=[10000, 7500, 8000, 7500],
                         range_bytes=[25, 15, 20, 40], range_prefixes=[0, 1, 0, 1])
        timed = dict({k: [v] for k, v in values.items()}, boundary_workers=[4], fetch_phases_us=[['boundary_parse', 10]],
                     **intervals)
        work = tp.parse_summary(row, timed)
        self.assertEqual(work, dict(values, parse_us=10, **intervals))
        for key in intervals:
            for bad in (None, [], [0] * 5, [True, 1, 1, 1], [-1, 1, 1, 1]):
                with self.assertRaises(ValueError):
                    tp.parse_summary(row, dict(timed, **{key: bad}))
            with self.assertRaises(ValueError):
                tp.check_parse({k: v for k, v in work.items() if k != key}, row)
        for change in (dict(range_scope_ns=9999), dict(range_resolve_ns=501), dict(range_sum_ns=26001),
                       dict(range_max_ns=8999), dict(range_start_ns=[10001, 500, 2000, 3500]),
                       dict(range_stop_ns=[10000, 7500, 8000, 3500]), dict(range_bytes=[25, 15, 20, 41]),
                       dict(range_bytes=[0, 15, 20, 65]), dict(range_prefixes=[0, 1, 1, 1])):
            with self.assertRaises(ValueError):
                tp.check_parse(dict(work, **change), row)
        with contextlib.redirect_stdout(io.StringIO()) as out:
            hc.range_report(work, False)
        self.assertIn('post-join resolution 400 ns', out.getvalue())
        self.assertIn('1000/2500/1500/1500/4000', out.getvalue())
        self.assertIn('extra live range time 16500 ns, union beyond longest 500 ns', out.getvalue())
        with contextlib.redirect_stdout(io.StringIO()) as out:
            hc.range_report(work, True)
        self.assertIn('25/0, 15/1, 20/0, 40/1', out.getvalue())
        self.assertNotIn(' ns', out.getvalue())
        for change in (dict(range_sum_ns=24999), dict(range_sum_ns=36001), dict(range_max_ns=11001),
                       dict(range_max_ns=0), dict(range_sum_ns=True), dict(prefix_read_ns=999)):
            with self.assertRaises(ValueError):
                tp.check_parse(dict(work, **change), row)
        for n in (None, [], [True], [1], [2], [5]):
            with self.assertRaises(ValueError):
                tp.parse_summary(row, dict(timed, boundary_workers=n))
            with self.assertRaises(ValueError):
                tp.check_parse(work, dict(row, boundary_workers=n))
        legacy = {k: v for k, v in work.items() if k not in (*bench.RANGE_FIELDS, *bench.INTERVAL_FIELDS)}
        with self.assertRaises(ValueError):
            tp.check_parse(legacy, row)
        del row['boundary_workers']
        with self.assertRaises(ValueError):
            tp.check_parse(work, row)
        with self.assertRaises(ValueError):
            tp.check_parse(legacy, row)
        tp.check_parse(dict(legacy, parse_us=25), row)

    def test_fetch_phase_trace(self):
        import hour_compare as hc

        start = dict(sid='client', event='cmd_name', name='fetch')
        done = dict(sid='client', event='exit', code=0)
        enter = dict(sid='client', thread='main', event='region_enter', category='odb', label='verify_received')
        leave = dict(enter, event='region_leave', t_rel=.001234)
        index = dict(start, event='data', category='odb', key='collision_index_bytes', value='412924')

        def collect(*events):
            row = {}
            row['closure_objects'] = bench.fetch_visits(map(json.dumps, [start, *events, done]), row)
            return row

        self.assertEqual(collect(), {'closure_objects': []})
        row = collect(dict(enter, sid='client/server'), dict(leave, thread='worker'), enter,
                      dict(index, sid='client/server'), index, leave, enter, dict(leave, t_rel=0))
        self.assertEqual(row['fetch_phases_us'], [['verify_received', 1234], ['verify_received', 0]])
        self.assertEqual(row['collision_index_bytes'], [412924])
        self.assertIn('collision index B: 412924', hc.receiver(row)[0])
        for events in ((enter,), (leave,), (enter, enter), (enter, dict(leave, label='install_pack')),
                       (enter, dict(leave, t_rel=-1)), (enter, dict(leave, t_rel=True)),
                       (enter, dict(leave, t_rel=float('inf'))), (enter, dict(leave, t_rel=None))):
            with self.assertRaisesRegex(ValueError, 'fetch phase'):
                collect(*events)
        for n in (0, 65536, 1048577, 'bad', True):
            with self.assertRaisesRegex(ValueError, 'collision index'):
                collect(dict(index, value=n))
            with self.assertRaisesRegex(ValueError, 'collision index'):
                hc.receiver(dict(row, collision_index_bytes=[n]))
        for invalid in ([], [['walk_objects', True]], [['bad', 1]], [['install_pack', -1]], [None]):
            with self.assertRaisesRegex(ValueError, 'fetch phase'):
                hc.receiver(dict(row, fetch_phases_us=invalid))

        def panel(cpu):
            sample = dict(row, host=dict(cpu=cpu), calls={'pread64': 1})
            return {'go/fetch-ssh-much': {'git': (1, sample), 'fori': (1, sample)}}

        for cpu in ('A', 'B'):
            with contextlib.redirect_stdout(io.StringIO()) as out:
                hc.by_cpu(panel('A'), panel(cpu), True)
            self.assertIn('collision index B: 412924', out.getvalue())
            self.assertEqual(out.getvalue().count('verify_received=1234, verify_received=0'), 2 if cpu == 'A' else 0)

    def test_fetch_probe_is_untimed(self):
        from types import SimpleNamespace

        with tempfile.TemporaryDirectory() as tmp:
            args = SimpleNamespace(exe=Path(tmp) / 'launcher', pairs=1)
            commands = [[side, 'fetch', 'origin'] for side in ('git', 'candidate')]
            row = dict(name='go/fetch-ssh-little/plain', group='Network', cold=False, starts=1, state='ok')
            observed = []

            def launch(cmd, **kwargs):
                trace = (kwargs.get('env') or {}).get('GIT_TRACE2_EVENT')
                observed.append((cmd[0], bool(trace)))
                if trace:
                    events = [dict(event='cmd_name', name='fetch'),
                              dict(event='region_enter', category='fetch', label='walk_objects', thread='main'),
                              dict(event='region_leave', category='fetch', label='walk_objects', thread='main', t_rel=.00012),
                              dict(event='data', category='fetch', key='boundary_scan_reads', value='2'),
                              dict(event='data', category='fetch', key='boundary_scan_bytes', value='8000'),
                              dict(event='data', category='fetch', key='boundary_headers', value='29'),
                              dict(event='data', category='fetch', key='boundary_blob_edges', value='34'),
                              dict(event='data', category='fetch', key='closure_objects', value='5'),
                              dict(event='exit', code=0)]
                    Path(trace).write_text(''.join(json.dumps(dict(e, sid='root')) + '\n' for e in events))
                return sp.CompletedProcess(cmd, 0, b'', b'')

            def measure(*cmd, **kwargs):
                self.assertNotIn('GIT_TRACE2_EVENT', os.environ)
                return dict(wall_ns=100, server_calls=1, server_ns=20)

            with patch.dict(os.environ, FORI_SERVER_LOG=str(Path(tmp) / 'log')):
                os.environ.pop('GIT_TRACE2_EVENT', None)
                with (
                    patch.object(bench.sp, 'run', side_effect=launch),
                    patch.object(bench.cases, 'check_edit', return_value=b'tip') as check,
                    patch.object(bench, 'measure', side_effect=measure) as timed,
                ):
                    bench.run(row, commands, Path(os.devnull), [lambda: None] * 2, args)
            self.assertEqual(observed, [('git', False), ('candidate', False), ('candidate', True)])
            self.assertEqual(check.call_count, 3)
            self.assertEqual(timed.call_count, 2)
            self.assertTrue(all(call.kwargs['faults'] for call in timed.call_args_list))
            self.assertEqual(row['fetch_first'], ['a' if timed.call_args_list[0].args[1][0] == 'git' else 'b'])
            self.assertEqual(row['closure_objects'], [5])
            self.assertEqual(row['boundary_blob_edges'], [34])
            self.assertEqual(row['boundary_headers'], [29])
            self.assertEqual(row['boundary_scan_reads'], [2])
            self.assertEqual(row['boundary_scan_bytes'], [8000])
            self.assertEqual(row['fetch_phases_us'], [['walk_objects', 120]])
            self.assertEqual(list(Path(tmp).iterdir()), [])

    def test_count_starts(self):
        import random
        import hour_compare as hc
        from types import SimpleNamespace

        name = 'linux/rev-list-count/plain'
        row = dict(name=name, cold=False, starts=2)
        ok = sp.CompletedProcess([], 0, b'129\n', b'')
        samples = []
        order = 'abba'
        times = [(1100, 900), (900, 1100), (1100, 1100), (1000, 1000)]
        for first, both in zip(order, times):
            for side in ('ab' if first == 'a' else 'ba'):
                for i, wall in enumerate(both if side == 'b' else (1200, 1200)):
                    data = f'0 {wall * 1000} 0.00100{i} {900 - i} 12 3 0.00090{i} 24 5 {len(samples)} 1000'
                    samples.append(sp.CompletedProcess([], 0, data.encode(), b''))
        with (patch.object(bench.random, 'randrange', side_effect=[0, 1]),
              patch.object(bench.cases, 'check_edit', return_value=None),
              patch.object(bench.sp, 'run', side_effect=[ok, ok, *samples]) as run):
            bench.run(row, [['git'], ['fori']], Path(os.devnull), [lambda: None] * 2,
                      SimpleNamespace(exe='launcher', pairs=4))
        self.assertEqual(run.call_count, 18)  # Two controls, no extra timed launches.
        row = json.loads(json.dumps(row, sort_keys=True))
        self.assertEqual(row['count_first'], list(order))
        self.assertNotIn('fetch_first', row)
        self.assertEqual(row['ratio'], 1.2)
        self.assertEqual([p['b']['count_starts'][0]['involuntary_switches'] for p in row['pairs']], [2, 4, 8, 14])
        self.assertEqual(row['pairs'][0]['a']['rss_bytes'], 900)
        hc.check_count_pairs([{name: row}])
        with contextlib.redirect_stdout(io.StringIO()) as out:
            hc.count_report('new', name, [{name: row}])
        self.assertIn('1/4 pairs below 1.2', out.getvalue())
        self.assertIn('wall +0.00 µs, CPU +166.75 µs', out.getvalue())
        self.assertIn('first only/second only/both/neither: 1/1/1/1', out.getvalue())
        self.assertIn('Start 1, Git first (2): median excess +50.00 µs', out.getvalue())
        self.assertIn('Start 2, fori first (2): median excess +100.00 µs', out.getvalue())
        for key in ['wall_ns', 'cpu_s', 'rss_bytes']:
            bad = copy.deepcopy(row)
            bad['pairs'][0]['a'][key] += 1
            with self.assertRaisesRegex(ValueError, 'disagree'):
                hc.check_count_pairs([{name: bad}])
        for key, value in [('wall_ns', 0), ('cpu_s', False), ('system_cpu_s', .002), ('input_blocks', -1),
                           ('minor_faults', .5), ('major_faults', float('nan')), ('rss_bytes', True),
                           ('unexpected', 1), ('voluntary_switches', None)]:
            bad = copy.deepcopy(row)
            start = bad['pairs'][-1]['b']['count_starts'][1]
            if value is None:
                del start[key]
            else:
                start[key] = value
            with self.assertRaises(ValueError, msg=key):
                hc.check_count_pairs([{name: bad}])
        for invalid in [None, [], [None, None], [1], [1, 2, 3]]:
            bad = copy.deepcopy(row)
            bad['pairs'][-1]['a']['count_starts'] = invalid
            with self.assertRaises(ValueError):
                hc.check_count_pairs([{name: bad}])
        for change in (dict(count_first=list('aabb')), dict(count_first=None), dict(cold=True), dict(starts=1)):
            with self.assertRaisesRegex(ValueError, 'order'):
                hc.check_count_pairs([{name: dict(row, **change)}])
        legacy = copy.deepcopy(row)
        del legacy['count_first']
        with self.assertRaisesRegex(ValueError, 'without order'):
            hc.check_count_pairs([{name: legacy}])
        for pair in legacy['pairs']:
            for arm in pair.values():
                del arm['count_starts']
        hc.check_count_pairs([{name: legacy}])
        self.assertEqual(list(hc.estimates([{name: legacy}], random.Random(42))),
                         list(hc.estimates([{name: row}], random.Random(42))))
        with self.assertRaisesRegex(ValueError, 'mixed count'):
            hc.check_count_pairs([{name: legacy}, {name: row}])
        with self.assertRaisesRegex(ValueError, 'two count starts'):
            hc.check_count_pairs([{name: dict(legacy, count_first=list(order))}])
        with self.assertRaisesRegex(ValueError, 'unexpected count'):
            hc.check_count_pairs([{'linux/log/plain': row}])
        with contextlib.redirect_stdout(io.StringIO()) as out:
            hc.count_report('old', name, [{name: legacy}])
        self.assertIn('1/4 pairs below 1.2', out.getvalue())
        self.assertIn('not recorded', out.getvalue())

    def test_fetch_pair_resources(self):
        import hour_compare as hc
        from types import SimpleNamespace

        args = SimpleNamespace(exe='launcher', pairs=4)
        commands = [['git'], ['fori']]
        ok = sp.CompletedProcess([], 0, b'', b'')
        arms = [sp.CompletedProcess([], 0, f'0 500 0.003 4096 12 3 0.002 24 5 {i} 1000'.encode(), b'')
                for i in range(8)]
        for op in ['fetch-ssh-little', 'fetch-ssh-much']:
            name = f'go/{op}/plain'
            row = dict(name=name, cold=False, starts=1)
            with (patch.object(bench.random, 'randrange', side_effect=[1, 0]),
                  patch.object(bench.cases, 'check_edit', return_value=b'tip'),
                  patch.object(bench.sp, 'run', side_effect=[ok, ok, *arms]) as launch):
                bench.run(row, commands, Path(os.devnull), [lambda: None] * 2, args)
            self.assertEqual(launch.call_count, 10)
            if op == 'fetch-ssh-much':
                self.assertNotIn('fetch_first', row)
                self.assertEqual(set(row['pairs'][0]['b']), {'wall_ns', 'cpu_s', 'rss_bytes'})
                continue
            self.assertEqual(row['fetch_first'], list('baab'))
            self.assertEqual([p['a']['involuntary_switches'] for p in row['pairs']], [1, 2, 4, 7])
            hc.check_fetch_pairs([{name: row}])
            for order in [None, 'baab', [], list('ba'), list('aabb'), list('baax'), ['a', 'b', 'b', 1]]:
                with self.assertRaisesRegex(ValueError, 'order'):
                    hc.check_fetch_pairs([{name: dict(row, fetch_first=order)}])
            legacy = copy.deepcopy(row)
            del legacy['fetch_first']
            with self.assertRaisesRegex(ValueError, 'without order'):
                hc.check_fetch_pairs([{name: legacy}])
            for pair in legacy['pairs']:
                for arm in pair.values():
                    for key in hc.join.COLD_METRICS.keys() - {'wall_ns', 'cpu_s'}:
                        del arm[key]
            hc.check_fetch_pairs([{name: legacy}])
            with self.assertRaisesRegex(ValueError, 'mixed fetch'):
                hc.check_fetch_pairs([{name: row}, {name: legacy}])
            for key, value in [('input_blocks', -1), ('major_faults', True), ('minor_faults', .5),
                               ('involuntary_switches', float('inf')), ('cpu_s', float('nan')),
                               ('system_cpu_s', .004), ('voluntary_switches', None)]:
                bad = copy.deepcopy(row)
                arm = bad['pairs'][-1]['b']
                if value is not None:
                    arm[key] = value
                else:
                    del arm[key]
                with self.assertRaisesRegex(ValueError, 'fetch'):
                    hc.check_fetch_pairs([{name: bad}])

    def test_fetch_pair_extremes(self):
        import hour_compare as hc

        def arm(ms, cpu):
            return dict(wall_ns=(ms + 5) * 1000000, cpu_s=cpu / 1000, after_server_ns=ms * 1000000,
                        server_calls=1, server_ns=4000000, before_server_ns=1000000)

        name = 'go/fetch-ssh-little/plain'
        pairs = [dict(a=arm(30, 33), b=arm(10, 12)), dict(a=arm(9, 14), b=arm(109, 22)),
                 dict(a=arm(8, 11), b=arm(10, 13)), dict(a=arm(8, 12), b=arm(13, 15))]
        jobs = [{name: dict(pairs=pairs[:2], _archive='old.zip')}, {},
                {name: dict(pairs=pairs[2:], _archive='next.zip')}]
        initial = hc.fetch_tail(name, jobs)
        with contextlib.redirect_stdout(io.StringIO()) as out:
            hc.fetch_extremes(name, jobs)
        self.assertIn('Below 0.95 in 3/4 individual pairs; 3 of those', out.getvalue())
        self.assertIn('min after gap -20.000 ms: old.zip, pair 1, first unknown', out.getvalue())
        self.assertIn('max after gap +100.000 ms: old.zip, pair 2, first unknown', out.getvalue())
        self.assertIn('fori wall/service/after 114.000/4.000/109.000 ms, CPU 22.000 ms', out.getvalue())
        self.assertNotIn('switches', out.getvalue())
        for pair in pairs:
            for sample in pair.values():
                sample.update(minor_faults=30, major_faults=0, system_cpu_s=.003, input_blocks=0,
                              voluntary_switches=5, involuntary_switches=3)
        for job in (jobs[0], jobs[-1]):
            job[name]['fetch_first'] = ['b', 'a']  # Deliberately not JSON key order.
        hc.check_fetch_pairs(jobs)
        with contextlib.redirect_stdout(io.StringIO()) as out:
            hc.fetch_extremes(name, jobs)
        self.assertIn('Git first (2 pairs): median paired wall/after gap +52.500/+52.500 ms', out.getvalue())
        self.assertIn('fori first (2 pairs): median paired wall/after gap -9.000/-9.000 ms', out.getvalue())
        self.assertIn('switches voluntary/involuntary 5/3', out.getvalue())
        self.assertEqual(hc.fetch_tail(name, jobs), initial)
        # 19/20 is on the floor. Only the second pair misses, without extra CPU.
        jobs = [{name: dict(pairs=[dict(a=arm(14, 10), b=arm(15, 11)),
                                   dict(a=arm(14, 10), b=arm(16, 9))])}]
        with contextlib.redirect_stdout(io.StringIO()) as out:
            hc.fetch_extremes(name, jobs)
        self.assertIn('Below 0.95 in 1/2 individual pairs; 0 of those', out.getvalue())

    def test_fetch_tail_budget(self):
        import hour_compare as hc

        def arm(before, service, after):
            return dict(before_server_ns=before * 1000000, server_ns=service * 1000000,
                        after_server_ns=after * 1000000, server_calls=1,
                        wall_ns=(before + service + after) * 1000000)

        name = 'go/fetch-ssh-little/plain'
        pairs = [dict(a=arm(2, 5, 12), b=arm(1, 6, 17)),
                 dict(a=arm(2, 5, 12), b=arm(2, 6, 13)),
                 dict(a=arm(2, 5, 31), b=arm(3, 6, 33))]
        jobs = [{name: dict(pairs=pairs[:2])}, {}, {name: dict(pairs=pairs[2:])}]
        count, gaps, excess, typical, largest = hc.fetch_tail(name, jobs)
        self.assertEqual((typical, largest), (2, 5))
        stalled = copy.deepcopy(jobs)
        stalled[0][name]['pairs'][0]['b'] = arm(1, 6, 117)
        self.assertEqual(hc.fetch_tail(name, stalled)[3:], (2, 105))
        self.assertEqual(hc.fetch_tail(name, stalled)[1][2], 36)
        self.assertEqual(count, 3)
        self.assertEqual(gaps, [0, 1, 8 / 3, 11 / 3])
        self.assertEqual(excess, 2)  # paired excesses are 4, 1 and 2, not a difference of medians
        for change in [dict(server_calls=2), dict(after_server_ns=1)]:
            broken = copy.deepcopy(jobs)
            broken[-1][name]['pairs'][0]['b'].update(change)
            self.assertIsNone(hc.fetch_tail(name, broken))
        del pairs[0]['a']['after_server_ns'], pairs[0]['a']['before_server_ns']
        self.assertIsNone(hc.fetch_tail(name, jobs))

    def test_service_gaps(self):
        import join

        def arm(ms, service):
            return dict(wall_ns=ms * 1_000_000, server_ns=service * 1_000_000, server_calls=1)

        # Subtract within pairs before taking medians: wall and service gaps are not additive.
        pairs = [dict(a=arm(20, 4), b=arm(wall, service))
                 for wall, service in [(40, 5), (60, 44), (30, 6)]]
        name = 'go/fetch-ssh-little/plain'
        row = dict(group='Network', state='ok', pairs=pairs, closure_objects=[0, 15])
        with contextlib.redirect_stdout(io.StringIO()) as out:
            join.service_report([{name: row}, {name: dict(row, closure_objects=[])}])
        self.assertIn('|3|20.000|2.000|8.000|', out.getvalue())
        self.assertIn('|0 + 15|', out.getvalue())
        self.assertIn('|no event|', out.getvalue())
        for update in [dict(server_calls=2), dict(server_calls=0), dict(server_ns=41_000_000)]:
            broken = copy.deepcopy(row)
            broken['pairs'][0]['b'].update(update)
            with contextlib.redirect_stdout(io.StringIO()) as out:
                join.service_report([{name: broken}])
            self.assertIn('requires one nested service', out.getvalue())

        for pair in pairs:
            for side in 'ab':
                item = pair[side]
                item['before_server_ns'] = 1_000_000 if side == 'a' else 3_000_000
                item['after_server_ns'] = item['wall_ns'] - item['server_ns'] - item['before_server_ns']
        with contextlib.redirect_stdout(io.StringIO()) as out:
            join.service_report([{name: row}])
        self.assertIn('|2.000|6.000|', out.getvalue())
        pairs[0]['a']['after_server_ns'] += 1
        with contextlib.redirect_stdout(io.StringIO()), self.assertRaisesRegex(ValueError, 'intervals'):
            join.service_report([{name: row}])

    def test_nested_service_clock(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            exe = bench.launcher(root)
            log = root / 'service'
            with patch.dict(os.environ, FORI_SERVER_LOG=str(log)):
                sample = bench.measure(exe, [exe, '--server', '/usr/bin/true'],
                                       Path(os.devnull), 1, False, server=log)
            self.assertEqual(sample['server_calls'], 1)
            self.assertGreater(sample['server_ns'], 0)
            self.assertGreaterEqual(min(sample['before_server_ns'], sample['after_server_ns']), 0)
            self.assertEqual(sample['wall_ns'], sample['before_server_ns'] + sample['server_ns']
                             + sample['after_server_ns'])
            self.assertNotIn('start', sample)

            launch = sp.CompletedProcess([], 0, b'0 500 0.003 4096 12 3 0.002 24 5 2 1000', b'')
            with patch.object(bench.sp, 'run', return_value=launch):
                for start in (999, 1401):
                    log.write_text(f'100 3 {start}\n')
                    with self.assertRaisesRegex(bench.Failed, 'outside'):
                        bench.measure(exe, [], Path(os.devnull), 1, False, server=log)
                log.write_text('100 3 1100\n200 4 1150\n')
                multi = bench.measure(exe, [], Path(os.devnull), 1, False, server=log)
                self.assertEqual((multi['server_calls'], multi['server_ns'], multi['server_rss_bytes']), (2, 300, 4))
                self.assertNotIn('before_server_ns', multi)
                self.assertNotIn('after_server_ns', multi)

    def test_cold_deltas(self):
        import join

        def sample(ms, blocks):
            return dict(wall_ns=ms * 1_000_000, cpu_s=ms / 1000, system_cpu_s=ms / 2000,
                        input_blocks=blocks, minor_faults=3, major_faults=0,
                        voluntary_switches=2, involuntary_switches=0)

        def row(cold, pairs):
            return dict(reference='plain', group='Looking', state='ok', cold=cold,
                        pairs=[dict(a=sample(a, a), b=sample(b, b)) for a, b in pairs])

        # The paired difference is not the difference of the two clients' medians.
        warm = row(False, [(1, 2), (8, 3), (10, 11)])
        cold = row(True, [(5, 9), (10, 14), (40, 44)])
        name = 'go/status-clean/plain'
        jobs = [{name: warm, name + '/cold': cold}, {name: warm}, {name + '/cold': cold}]
        with contextlib.redirect_stdout(io.StringIO()) as out:
            join.cold_report(jobs)
        table = out.getvalue()
        self.assertIn('|1|go/status-clean/plain|3|3.000|', table)
        self.assertIn('|2.000 / 11.000|1.000 / 5.500|2.000 / 11.000|', table)
        self.assertIn('job 2: missing cold', table)
        self.assertIn('job 3: missing warm', table)
        self.assertNotIn('|2|go/status-clean/plain|', table)

        for key, value in [('input_blocks', -1), ('system_cpu_s', 99), ('minor_faults', None),
                           ('voluntary_switches', float('nan'))]:
            broken = copy.deepcopy(cold)
            broken['pairs'][0]['b'][key] = value
            with self.assertRaisesRegex(ValueError, key):
                join.cold_deltas(warm, broken)
        for row in (warm, cold):
            for pair in row['pairs']:
                for arm in pair.values():
                    for key in list(arm):
                        if key not in ('wall_ns', 'cpu_s'):
                            del arm[key]
        # Legacy samples can show wall and CPU deltas, never invented zero faults.
        self.assertEqual(join.cold_deltas(warm, cold)[2], [2, 11, 2, 11])
        cold['pairs'].pop()
        with self.assertRaisesRegex(ValueError, 'pair count'):
            join.cold_deltas(warm, cold)

    def test_server_required(self):
        import join

        pair = dict(a=dict(wall_ns=200, server_ns=10), b=dict(wall_ns=100))
        row = dict(group='Network', state='ok', pairs=[pair] * 20)
        def result(name):
            return join.gate([name], [{name: row}] * 5)[2]
        self.assertEqual(result('small/clone-local'), 'INCOMPLETE')
        pair['b'].update(server_ns=0, server_calls=0)
        self.assertEqual(result('small/clone-local'), 'PASS')
        self.assertEqual(result('small/clone-ssh'), 'INCOMPLETE')
        pair['b'].update(server_ns=10, server_calls=1)
        self.assertEqual(result('small/clone-ssh'), 'PASS')
        pair['b'].update(before_server_ns=30, after_server_ns=60)
        self.assertEqual(result('small/clone-ssh'), 'PASS')
        for changes in [dict(after_server_ns=59), dict(after_server_ns=None), dict(server_calls=2),
                        dict(before_server_ns=-1, after_server_ns=91)]:
            pair['b'] = dict(pair['b'], before_server_ns=30, after_server_ns=60, server_calls=1)
            pair['b'].update(changes)
            self.assertEqual(result('small/clone-ssh'), 'INCOMPLETE')

    def test_design_gate(self):
        import join

        def row(speed):
            return dict(state="ok", pairs=[dict(a=dict(wall_ns=speed), b=dict(wall_ns=100))] * 20)

        jobs = [{"fast": row(200), "slow": row(94)} for _ in range(5)]
        self.assertEqual(join.gate(["fast"], jobs)[2], "PASS")
        self.assertEqual(join.gate(["fast", "slow"], jobs)[2], "FAIL")
        self.assertEqual(join.gate(["fast"], jobs[:4])[2], "INCOMPLETE")
        self.assertEqual(join.gate(["fast", "absent"], jobs)[3], ["absent"])
        self.assertEqual(join.gate(["fast"], jobs, upkeep=True)[2], "INCOMPLETE")
        jobs[0]["fast"]["pairs"].pop()
        self.assertEqual(join.gate(["fast"], jobs)[2], "INCOMPLETE")
        self.assertIn("linux/commit-graph", join.required()["Upkeep"])

    def test_design_overlap(self):
        import join

        def sample(name, ref="plain"):
            return dict(name=name, reference=ref, cold=False, state="ok",
                        pairs=[dict(a=dict(wall_ns=94), b=dict(wall_ns=100))] * 20)

        runs = [("ubuntu", 1, [sample("go/head"), sample("go/branch")]),
                ("macos", 2, [sample("go/head"), sample("go/branch", "sha256-files-plain")])]
        out = io.StringIO()
        with patch.object(join, "artifacts", return_value=runs), contextlib.redirect_stdout(out):
            join.design("test")
        total = len(join.required()["Asked by tools"])
        self.assertIn(f"|sha1-files-plain|Asked by tools|1/{total}|go/head|", out.getvalue())
        self.assertIn("(below 1.2)|INCOMPLETE|", out.getvalue())
        self.assertIn("go/head 0.9400", out.getvalue())

    def test_status_replicas(self):
        self.assertEqual(len(shards.runners("main")), 10)
        self.assertEqual(len(shards.runners("fori-ci/bench-apfs-1")), 1)
        replicas = shards.runners("fori-ci/ops-compact-status-1")
        self.assertEqual(len(replicas), 5)
        for platform, count in [("ubuntu-24.04-arm", 3), ("macos-26", 2)]:
            jobs = [r for r in replicas if r["os"] == platform]
            self.assertEqual(len({r["job"] for r in jobs}), count)
            self.assertEqual(sum(r["pairs"] for r in jobs), 100)
            self.assertTrue(all(r["pairs"] >= 20 and not r["pairs"] % 2 for r in jobs))

    def test_compact_queue(self):
        def coverage(rows):
            return sorted(
                (row["size"], op) for row in rows for op in row["ops"].split()
            )

        for selection in (
            "",
            "head log-20 show show-ref for-each-ref status-clean",
            "clone-ssh pack",
        ):
            rows = shards.plan("bench", selection)
            compact = shards.compact(rows)
            self.assertEqual(coverage(rows), coverage(compact))
            self.assertEqual(len(compact), len({row["id"] for row in compact}))
            self.assertLessEqual(len(compact), 14)
        full = shards.compact(shards.plan("bench", ""))
        self.assertEqual(len(full), 14)
        for group in ("switch-linux", "edits-linux", "stash-linux", "pack-linux"):
            self.assertIn(group, {row["id"] for row in full})

    def test_apfs_queue(self):
        rows = shards.plan("bench", "")
        self.assertLessEqual(len(rows) * 2 * 5, 256)
        raw = sp.check_output(
            [sys.executable, shards.__file__, "bench"],
            env={
                **os.environ,
                "GITHUB_REF_NAME": "fori-ci/bench-apfs-check",
                "OPS": " ".join(bench.LABELS),
            },
            text=True,
        )
        panels = json.loads(raw.removeprefix("shards="))
        self.assertEqual(panels, [row for row in rows if row["size"] == "linux"])
        by_id = {row["id"]: set(row["ops"].split()) for row in panels}
        self.assertEqual(
            by_id["edits-linux"],
            {"commit-a", "restore", "reset", "merge", "rebase", "cherry-pick"},
        )
        self.assertEqual(by_id["switch-linux"], {"switch-near", "switch-far"})
        self.assertEqual(by_id["stash-linux"], {"stash"})

    def test_requested_operations(self):
        requested = set(
            "diff diff-commits log-20 log log-path show rev-list-count branch "
            "for-each-ref ls-files merge-base commit-a restore reset stash "
            "switch-near switch-far merge rebase cherry-pick cherry-pick-packed revert add-sparse "
            "worktree-add worktree-list worktree-remove "
            "status-20 add-20 commit-20 clone-ssh-depth clone-ssh-filter "
            "fetch-local-none fetch-local-little fetch-local-much "
            "fetch-ssh-none fetch-ssh-little fetch-ssh-much clone-local clone-ssh "
            "pack-objects grep blame".split()
        )
        for mode in ("bench", "counts", "profile"):
            for name in requested:
                with self.subTest(mode=mode, operation=name):
                    rows = shards.plan(mode, name)
                    self.assertTrue(rows)
                    self.assertTrue(all(row["ops"] == name for row in rows))

    def test_startup_calls(self):
        import startup

        lines = [
            '123 1.2 openat(AT_FDCWD</r>, ".git/config", O_RDONLY) = 3</r/.git/config>',
            '123 1.3 open("/home/test/.gitconfig", O_RDONLY) = -1 ENOENT',
            '123 1.4 openat(4</r/.git>, "config.worktree", O_RDONLY) = -1 ENOENT',
            '123 1.5 access(".git/config", R_OK) = 0',
            '123 1.6 openat(AT_FDCWD, "otherconfig", O_RDONLY) = 3',
        ]
        self.assertEqual(startup.config_opens(lines), 3)

    def test_entry_pages(self):
        import entry
        lines = [b'I 1000,4', b'I 4100,4', b' L 5fff,2', b'I 4200,4', b'I 6300,4', b'I 7100,4']
        row = entry.inventory(io.BytesIO(b'\n'.join(lines)), [(0, 0x4000)], [0x100, 0x200, 0x2300], 4096)
        self.assertEqual(row, dict(instructions=[0], data=[1, 2], page_size=4096))
        with self.assertRaises(RuntimeError):
            entry.inventory(io.BytesIO(b'\n'.join(lines[:4])), [(0, 0x4000)], [0x100, 0x200, 0x2300], 4096)
        script = entry.DEBUG.format(handler='cmd_tag', args=['rdi', 'rsi', 'rdx'])
        compile(script.split('python\n')[1].split('\nend\n')[0], 'debugger', 'exec')

    def test_guest_pages(self):
        import cold

        lines = [b"I  0004,4", b"I  0fff,4", b" L 1000,8", b" M 2fff,2", b" S 3000,1"]
        self.assertEqual(cold.pages(lines, 4096), dict(page_size=4096, instruction=2, data=3, distinct=4))
        with self.assertRaises(RuntimeError):
            cold.pages([], 4096)

    def test_file_trace(self):
        import file_trace

        rows = shards.plan("strace", "")
        self.assertEqual([r["size"] for r in rows], ["small", "linux"])
        self.assertEqual(rows[0]["ops"].split(), list(file_trace.SHORT))
        with self.assertRaises(ValueError):
            shards.plan("strace", "commit")
        trace = [
            '37 123.456 openat(AT_FDCWD</repo>, ".git/index", O_RDONLY) = 3</repo/.git/index> <0.0001>',
            '37 123.457 pread64(3</repo/.git/index>, "abcd", 4, 1024) = 4 <0.0001>',
            "37 123.458 mmap(NULL, 8192, PROT_READ, MAP_PRIVATE, 3</repo/.git/index>, 0) = 0xabc <0.0001>",
            "37 123.459 read(3</repo/.git/index>,  <unfinished ...>",
            '37 123.460 <... read resumed>"def", 3) = 3 <0.0001>',
            "37 123.461 close(3</repo/.git/index>) = 0 <0.0001>",
        ]
        self.assertEqual(
            file_trace.files(trace, Path("/repo")), {".git/index": [5, 7, 8192]}
        )

    def test_inflate_control(self):
        cmd = ["fori", "grep", "-F", "needle"]
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)

            def probe(argv, data, reset, **env):
                if argv == [*cmd, "HEAD", "--", "bench-history"]:
                    Path(env["FORI_INFLATE_LOG"]).write_text("8\n4\n")
                return sp.CompletedProcess(argv, 0)

            with patch.object(count, "invoke", side_effect=probe):
                self.assertEqual(
                    count.inflated(cmd, None, None, root, "fori"),
                    {"bytes_inflated": 0, "control_bytes_inflated": 12},
                )
            with patch.object(
                count, "invoke", return_value=sp.CompletedProcess(cmd, 0)
            ):
                self.assertEqual(count.inflated(cmd, None, None, root, "fori"), {})

    def test_kernel_panels(self):
        rows = shards.plan("bench", "")
        self.assertLessEqual(len(rows) * 2 * 5, 256)
        self.assertEqual(len({r["id"] for r in rows}), len(rows))
        groups = {r["id"]: r["ops"] for r in rows}
        self.assertEqual(groups["stash-linux"], "stash")
        self.assertEqual(groups["switch-linux"], "switch-near switch-far")
        self.assertEqual(groups["pack-linux"], "pack")

    def test_push_panel(self):
        import join

        ref = 'fori-ci/bench-push-1'
        output = sp.check_output([sys.executable, bench.HERE / 'shards.py', 'bench', '--runners'],
                                 env=dict(os.environ, GITHUB_REF_NAME=ref, OPS='log'), text=True)
        plan = {k: json.loads(v) for k, v in (line.split('=', 1) for line in output.splitlines())}
        self.assertEqual(plan['runners'], shards.runners('main'))
        self.assertEqual([s['size'] for s in plan['shards']], ['small', 'go'])
        for shard in plan['shards']:
            self.assertEqual(set(shard['ops'].split()), {f'{op}-{t}-{v}' for t in ['local', 'ssh']
                             for op, v in [('push', 'uptodate'), ('push', 'one'), ('fetch', 'none')]})
        runs = [dict(head_sha='x', head_branch=ref, path='fori-bench.yml')]
        with patch.object(join.sp, 'check_output', return_value=json.dumps([dict(workflow_runs=runs)])) as api:
            self.assertEqual(list(join.artifacts('x')), [])
            self.assertEqual(api.call_count, 1)

    def test_service_controls_are_run_local(self):
        keys = ('FORI_SERVER_LOG', 'FORI_LAUNCHER', 'FORI_PACE', 'FORI_PYTHON')
        with patch.dict(os.environ, dict.fromkeys(keys, 'stale')), patch.object(bench, 'A', Path('git'), create=True):
            bench.environment(Path.cwd())
            self.assertTrue(set(keys).isdisjoint(os.environ))

    def test_loopback_request(self):
        with tempfile.TemporaryDirectory() as tmp, patch.dict(os.environ, GIT_SSH_COMMAND='unused-command',
                                                             FORI_SERVER='/usr/bin/true'):
            os.environ.pop('FORI_SERVER_LOG', None)
            folder = Path(tmp)
            source = folder / "a'b! c"
            bench.cases.transport('push-ssh-one', folder, source, 'receive-pack')
            self.assertNotIn('GIT_SSH_COMMAND', os.environ)
            request = f"git-receive-pack '{folder}/a'\\''b'\\!' c'"
            cmd = [folder / 'ssh', '-o', 'SendEnv=GIT_PROTOCOL', 'loopback']
            sp.run([*cmd, request], check=True)
            for args in ([request.replace('receive', 'upload')], [request + 'x'], [request, 'extra'], []):
                self.assertEqual(sp.run([*cmd, *args]).returncode, 2)

    def test_push_wire(self):
        import hashlib
        import push_wire

        old, tip = b'a' * 40, b'b' * 40
        flush = b'0000'
        self.assertEqual(push_wire.describe(flush, 'push-local-uptodate', old, old),
                         dict(commands=0, objects=0, wire_bytes=4, pack_bytes=0))
        for bad in (b'', b'0', b'00040000', b'0000PACK' + bytes(28)):
            with self.assertRaises(ValueError):
                push_wire.describe(bad, 'push-ssh-uptodate', old, old)
        with self.assertRaises(ValueError):
            push_wire.describe(flush, 'push-local-uptodate', old, tip)
        for algorithm in ('sha1', 'sha256'):
            width = hashlib.new(algorithm).digest_size * 2
            old, tip = b'a' * width, b'b' * width
            command = b' '.join([old, tip, b'refs/heads/main\0report-status'])
            packet = f'{len(command) + 4:04x}'.encode() + command
            pack = b'PACK\0\0\0\2\0\0\0\1payload'
            pack += hashlib.new(algorithm, pack).digest()
            wire = packet + flush + pack
            self.assertEqual(push_wire.describe(wire, 'push-ssh-one', old, tip)['pack_bytes'], len(pack))
            for bad in (wire[:-1], packet + wire, wire.replace(tip, old), packet + flush, wire + b'junk'):
                with self.assertRaises(ValueError):
                    push_wire.describe(bad, 'push-ssh-one', old, tip)

    def test_push_short_write(self):
        import push_wire

        with patch.object(os, 'write', side_effect=[1, 2]) as write:
            push_wire.write_all(3, b'abc')
            self.assertEqual(bytes(write.call_args.args[1]), b'bc')
        with patch.object(os, 'write', return_value=0), self.assertRaises(OSError):
            push_wire.write_all(3, b'abc')

    def test_push_probe_is_after_pairs(self):
        from types import SimpleNamespace
        import push_wire

        with tempfile.TemporaryDirectory() as tmp, patch.dict(os.environ, FORI_SERVER_LOG=str(Path(tmp) / 'log')):
            args = SimpleNamespace(exe=Path(tmp) / 'launcher', pairs=2)
            commands = [[side, 'push', '-q'] for side in ['git', 'candidate']]
            row = dict(name='go/push-ssh-uptodate/plain', group='Network', state='ok', starts=1, cold=False)
            events = []

            def capture(cmd, *args):
                events.append(cmd[0])
                if cmd[0] == 'candidate':
                    raise ValueError('missing flush')
                return None, dict(wire_bytes=4)

            def measure(*args, **kwargs):
                events.append('native')
                return dict(wall_ns=10, server_ns=5, server_calls=1)

            with (patch.object(bench, 'A', 'git', create=True), patch.object(bench, 'measure', side_effect=measure),
                  patch.object(bench.sp, 'run', return_value=sp.CompletedProcess([], 0, b'', b'')),
                  patch.object(bench.cases, 'verify_push'), patch.object(push_wire, 'capture', side_effect=capture)):
                bench.run(row, commands, Path(os.devnull), [lambda: None] * 2, args)
            self.assertEqual(events, ['native'] * 4 + ['git', 'candidate'])
            self.assertEqual(row['state'], 'invalid')
            self.assertIn('missing flush', row['error'])
            self.assertNotIn('ratio', row)

    def test_transport_contrast(self):
        import join

        def arm(before, service, after):
            return dict(wall_ns=(before + service + after) * 10**6, server_calls=1, server_ns=service * 10**6,
                        before_server_ns=before * 10**6, after_server_ns=after * 10**6)

        def row(sample):
            wire = {side: dict(commands=0, objects=0, pack_bytes=0, wire_bytes=4) for side in 'ab'}
            return dict(group='Network', reference='plain', state='ok', starts=1, cold=False, push_wire=wire,
                        pairs=[dict(a=arm(1, 3, 1), b=sample)] * 20)

        jobs = [{'go/push-local-uptodate/plain': row(arm(2, 3, 1)),
                 'go/push-ssh-uptodate/plain': row(arm(5, 2, 3))} for _ in range(5)]
        with contextlib.redirect_stdout(io.StringIO()) as out:
            join.push_report(jobs)
        self.assertIn('|go/push-uptodate|5|3.000|-1.000|2.000|4.000|4.000–4.000|', out.getvalue())
        jobs[0]['go/push-local-uptodate/plain']['pairs'][0]['a']['server_calls'] = 2
        with contextlib.redirect_stdout(io.StringIO()) as out:
            join.push_report(jobs)
        self.assertIn('one nested service', out.getvalue())
        jobs[0]['go/push-ssh-uptodate/plain']['push_wire']['b']['wire_bytes'] = 1
        with contextlib.redirect_stdout(io.StringIO()) as out:
            join.push_report(jobs)
        self.assertIn('flush-only', out.getvalue())
        with contextlib.redirect_stdout(io.StringIO()) as out:
            join.push_report(jobs[1:])
        self.assertIn('need five jobs', out.getvalue())

    def test_push_sources(self):
        labels = [
            f"push-{transport}-{volume}"
            for transport in ("local", "ssh")
            for volume in ("one", "200", "new", "uptodate")
        ]
        rows = shards.plan("bench", " ".join(labels))
        self.assertEqual([row["size"] for row in rows], ["small", "go"])
        for row in rows:
            self.assertEqual(row["ops"].split(), labels)

    def test_clone_sources(self):
        rows = shards.plan("bench", "clone-local clone-ssh")
        self.assertEqual([r["size"] for r in rows], ["small", "go", "go-200"])
        self.assertTrue(all(r["ops"] == "clone-local clone-ssh" for r in rows))
        self.assertNotIn(
            "go-200", [r["size"] for r in shards.plan("bench", "fetch-ssh-much")]
        )

    def test_peak(self):
        with tempfile.TemporaryDirectory() as tmp:
            exe = bench.launcher(Path(tmp))

            def rss(command):
                return bench.measure(exe, command, Path(os.devnull), 1, False)[
                    "rss_bytes"
                ]

            small = rss(["/usr/bin/true"])
            large = rss(
                [sys.executable, "-c", 'x=bytearray(64<<20); x[::4096]=b"x"*16384']
            )
            print("peak bytes:", small, large)
            self.assertGreater(large - small, 48 << 20)

    def test_faults(self):
        with tempfile.TemporaryDirectory() as tmp:
            exe = bench.launcher(Path(tmp))
            command = [sys.executable, "-c", "print('ok')"]
            sample = bench.measure(
                exe, command, Path(os.devnull), 1, False, faults=True
            )
            self.assertGreater(sample["minor_faults"], 0)
            self.assertGreaterEqual(sample["major_faults"], 0)
            self.assertLessEqual(0, sample['system_cpu_s'])
            self.assertLessEqual(sample['system_cpu_s'], sample['cpu_s'])
            for key in ('input_blocks', 'voluntary_switches', 'involuntary_switches'):
                self.assertGreaterEqual(sample[key], 0)
            row = bench.measure(exe, command, Path(os.devnull), 1, False)
            self.assertEqual(set(row), {"wall_ns", "cpu_s", "rss_bytes"})

    def test_cold_pair_resources(self):
        # Simulate both the launcher and the privileged drop; never drop host caches here.
        from types import SimpleNamespace
        args = SimpleNamespace(exe='launcher', pairs=1)
        ok = sp.CompletedProcess([], 0, b'', b'')
        sample = sp.CompletedProcess([], 0, b'0 500 0.003 4096 12 3 0.002 24 5 2 1000', b'')
        for cold, starts in [(False, 2), (True, 1)]:
            row = dict(name='go/head/plain', cold=cold, starts=starts)
            replies = [ok, ok] + ([ok, sample] if cold else [sample, sample]) * 2
            with patch.object(bench.os, 'sync') as sync, patch.object(bench.sp, 'run', side_effect=replies):
                bench.run(row, [['git'], ['fori']], Path(os.devnull), [lambda: None] * 2, args, faults=True)
            self.assertEqual(sync.call_count, 2 if cold else 0)
            for side in 'ab':
                self.assertEqual(row['pairs'][0][side], dict(
                    wall_ns=500, cpu_s=0.003, rss_bytes=4096, minor_faults=12, major_faults=3,
                    system_cpu_s=0.002, input_blocks=24, voluntary_switches=5, involuntary_switches=2))

    def test_diagnostics(self):
        rows = []
        for state, exit_code in [("invalid", 0), ("not supported", 3)]:
            row = dict(group="Looking", name=state, reference="plain", cold=False)
            commands = [
                ["/usr/bin/printf", "aX"],
                [
                    "/bin/sh",
                    "-c",
                    f'printf aY; echo "not supported by fori yet: x | y" >&2; exit {exit_code}',
                ],
            ]
            bench.run(row, commands, Path(os.devnull), [lambda: None] * 2, None)
            self.assertEqual(row["state"], state)
            self.assertEqual(row["statuses"], [0, exit_code])
            rows.append(row)
        with tempfile.TemporaryDirectory() as tmp:
            samples = Path(tmp) / "samples.json"
            samples.write_text(json.dumps(rows))
            table = sp.check_output(
                [sys.executable, bench.HERE / "join.py", samples], text=True
            )
            print(table)
            for part in [
                "1 job",
                "invalid",
                "not supported",
                "exit 0/3",
                "stdout byte 1",
                "b'X' vs b'Y'",
                "x &#124; y",
            ]:
                self.assertIn(part, table)

    def test_diagnostics_never_supply_a_design_group_score(self):
        import join

        def report(*ops):
            rows = {}
            for group, op, ratio in ops:
                name = f'linux/{op}/plain'
                side = dict(wall_ns=100, cpu_s=.001, rss_bytes=1024)
                rows[name] = dict(name=name, state='ok' if ratio else 'invalid', group=group,
                                  reference='plain', cold=False,
                                  pairs=[dict(a=side | dict(wall_ns=100 * ratio), b=side)])
            with contextlib.redirect_stdout(io.StringIO()) as output:
                join.report([rows])
            return output.getvalue()

        tools = 'Asked by tools'
        count = (tools, 'rev-list-count', 8)
        for operations in ([count], [count, (tools, 'branch', 0)], [(tools, 'head', 0)]):
            text = report(*operations)
            self.assertIn('|**Asked by tools / plain**|—|', text)
            self.assertIn('no valid DESIGN operations; no group score', text)
        text = report(count, (tools, 'head', 2), (tools, 'merge-base', 8))
        self.assertIn('|**Asked by tools / plain**|4.000|4.000–4.000|', text)
        self.assertIn('|linux/rev-list-count/plain (diagnostic)|8.000|', text)
        self.assertIn('|**Upkeep / plain**|—|', report(('Upkeep', 'pack', 2)))
        self.assertIn('|**Network / plain**|—|', report(('Network', 'push-ssh-uptodate', 2)))

    def test_independent_shards(self):
        def sample(name, speedup):
            a = dict(wall_ns=speedup * 1_000_000, cpu_s=0.002, rss_bytes=8 << 20)
            b = dict(wall_ns=1_000_000, cpu_s=0.001, rss_bytes=4 << 20)
            return dict(
                name=name,
                state="ok",
                group="Looking",
                reference="plain",
                cold=False,
                pairs=[dict(a=a, b=b)],
            )

        # Unequal numbers of machines must not change the weight of a row.
        jobs = [
            [sample("small/staged", 1)],
            [sample("small/staged", 1)],
            [sample("linux/staged", 4)],
        ]
        with tempfile.TemporaryDirectory() as tmp:
            files = []
            for i, rows in enumerate(jobs):
                f = Path(tmp) / f"{i}.json"
                f.write_text(json.dumps(rows))
                files.append(f)
            table = sp.check_output(
                [sys.executable, bench.HERE / "join.py", *files], text=True
            )
        self.assertIn("3 job(s)", table)
        self.assertIn(
            "|**Looking / plain**|2.000|2.000–2.000|2.000|1.000|2.000|1.000|8.000|4.000|",
            table,
        )
        self.assertLess(table.index("Looking / plain"), table.index("Slowest ten"))
        self.assertLess(
            table.index("small/staged (2 jobs)"), table.index("linux/staged (1 job")
        )

    def test_tree_trace(self):
        repo = Path.cwd()
        lines = [f'42 123.001 read(3<{repo}/.git/index>, <unfinished ...>',
                 '42 123.002 <... read resumed>""..., 500) = 500']
        self.assertEqual(count.trace(lines), dict(bytes_read=500, syscalls=dict(read=1)))
        self.assertEqual(shards.file_trace.files(lines, repo)['.git/index'], [1, 500, 0])

    def test_trace(self):
        data = count.trace(
            [
                '42 read(3, ""..., 120) = 50',
                "42 pread64(3, <unfinished ...>",
                "43 close(4) = 0",
                '42 <... pread64 resumed>"", 50, 0) = 25',
                '42 read(4, "", 80) = -1 EBADF',
            ]
        )
        self.assertEqual(
            data, dict(bytes_read=75, syscalls=dict(read=2, pread64=1, close=1))
        )

    def test_noise_is_reported_not_gated(self):
        limits = json.loads((bench.HERE / "limits.json").read_text())
        noise = "futex munmap madvise brk sched_yield".split()
        stable = "openat read pread64 write newfstatat clone execve".split()
        row = dict(
            instructions=100,
            allocations=100,
            bytes_read=100,
            syscalls=dict(dict.fromkeys(noise + stable, 100), close=2_000),
        )
        old = dict(
            limits="same",
            platform="test",
            rows={"small/head": dict(fori=row, git=copy.deepcopy(row))},
        )
        new = copy.deepcopy(old)
        arms = new["rows"]["small/head"]
        arms["git"]["instructions"] = 200
        arms["git"]["syscalls"]["openat"] = 9
        arms["fori"]["syscalls"].update(dict.fromkeys(noise, 115))
        arms["fori"]["syscalls"].update(writev=11, getrandom=11, read=172, readlink=39)
        row["syscalls"].update(writev=11, getrandom=11, read=172, readlink=39)
        arms["fori"]["syscalls"].update(writev=12, getrandom=12, read=181, readlink=44)
        with contextlib.redirect_stdout(io.StringIO()) as table:
            count.report(new, old, limits)
            for name in noise:
                self.assertIn(name + ": 115 (+15)", table.getvalue())
            self.assertIn("200 (+100)", table.getvalue())
            for name in stable:
                with self.subTest(name=name):
                    before = row["syscalls"][name]
                    arms["fori"]["syscalls"][name] = before + 10
                    count.report(new, old, limits)
                    arms["fori"]["syscalls"][name] = before + 11
                    with self.assertRaisesRegex(SystemExit, "syscalls." + name):
                        count.report(new, old, limits)
                    arms["fori"]["syscalls"][name] = before

    def test_limit(self):
        limits = json.loads((bench.HERE / "limits.json").read_text())
        row = dict(
            instructions=100, allocations=100, bytes_read=100, syscalls=dict(open=100)
        )
        old = dict(limits="same", platform="test", rows={"small/head": dict(fori=row)})
        for key in limits["metrics"]:
            new = copy.deepcopy(old)
            values = new["rows"]["small/head"]["fori"]
            if key == "syscalls":
                values, key = values[key], "open"
            with contextlib.redirect_stdout(io.StringIO()):
                values[key] = 105
                count.report(new, old, limits)
                values[key] = 106
                with self.assertRaises(SystemExit) as error:
                    count.report(new, old, limits)
                if key == "open":
                    self.assertIn("syscalls: 100", str(error.exception))
                    self.assertNotIn("syscalls.open", str(error.exception))
                new["limits"] = "changed"
                count.report(new, old, limits)

    def test_git_ceiling_needs_no_baseline(self):
        limits = {
            "max_growth_percent": 5,
            "metrics": ["instructions"],
            "git_instructions_percent": {"default": 105, "slow": 150},
        }
        row = lambda n: dict(instructions=n, allocations=1, bytes_read=1, syscalls={})
        for name, ours, fails in (("x", 105, 0), ("x", 106, 1), ("slow", 150, 0), ("slow", 151, 1)):
            new = dict(limits="new", platform="Linux x86_64", rows={name: dict(fori=row(ours), git=row(100))})
            with self.subTest(name=name, ours=ours), contextlib.redirect_stdout(io.StringIO()):
                if fails:
                    self.assertRaisesRegex(SystemExit, f"{ours}% of Git", count.report, new, {}, limits)
                else:
                    count.report(new, {}, limits)

    def test_platform_git_ceiling_only_tightens(self):
        limits = {
            "git_instructions_percent": {"default": 105},
            "git_instructions_percent_by_platform": {"Linux aarch64": {"fetch": 99, "push": 120}},
        }
        row = lambda n: dict(instructions=n, allocations=1, bytes_read=1, syscalls={})
        for platform, name, ours, cap in (
            ("Linux aarch64", "fetch", 100, 99),
            ("Linux aarch64", "push", 106, 105),
            ("Linux x86_64", "fetch", 100, None),
        ):
            current = dict(limits="new", platform=platform, rows={name: dict(fori=row(ours), git=row(100))})
            with self.subTest(platform=platform, name=name), contextlib.redirect_stdout(io.StringIO()):
                if cap is None:
                    count.report(current, {}, limits)
                else:
                    self.assertRaisesRegex(SystemExit, f"limit {cap}%", count.report, current, {}, limits)


def repeat(first, second):
    a, b = [json.loads(Path(path).read_text())["rows"] for path in (first, second)]
    if not a or a.keys() != b.keys():
        raise SystemExit("workloads differ or empty")
    print("### Instructions on two identical tiny runs\n")
    print("|operation|binary|first|second|change|\n|---|---|---:|---:|---:|")
    worst = 0
    for name in a:
        for side in ("git", "fori"):
            items = [rows[name][side] for rows in (a, b)]
            if all(
                "not supported by fori yet" in item.get("error", "") for item in items
            ):
                print(f"|{name}|{side}|unsupported|unsupported|—|")
                continue
            x, y = [item["instructions"] for item in items]
            change = 100 * (y - x) / x
            print(f"|{name}|{side}|{x}|{y}|{change:+.3f}%|")
            worst = max(worst, abs(change))
    if worst >= 1:
        raise SystemExit(f"largest instruction change: {worst:.3f}%")


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1].endswith(".json"):
        repeat(*sys.argv[1:])
    else:
        unittest.main()
