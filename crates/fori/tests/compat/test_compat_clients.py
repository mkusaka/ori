"""Check the compatibility job handoff without building native binaries."""
import hashlib
import os
from pathlib import Path
import re
import shutil
import subprocess
from textwrap import dedent
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch


SCRIPT = Path(__file__).resolve().parents[2] / 'ci/compat_clients.sh'


class LoopbackBind(unittest.TestCase):
    def test_http_listeners_bind_without_reverse_dns(self):
        import http_failures
        import https
        from scenarios import smart_http

        with patch('socket.gethostbyaddr', side_effect=AssertionError('reverse lookup')):
            for server, handler in [(smart_http.LoopbackServer, smart_http.Handler),
                                    (https.Listener, https.Local), (http_failures.LoopbackServer, http_failures.Peer)]:
                with self.subTest(handler=handler), server(('127.0.0.1', 0), handler) as listener:
                    self.assertEqual(listener.server_name, '127.0.0.1')
                    self.assertGreater(listener.server_port, 0)
                    self.assertEqual(listener.server_port, listener.socket.getsockname()[1])
                    self.assertTrue(listener.daemon_threads)


class RunnerTransfer(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory(prefix='transfer ')
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.home = self.root / 'producer home'
        self.work = self.home / 'fori-work'
        self.git = self.work / 'upstream-install/bin/git'
        self.git.parent.mkdir(parents=True)
        self.executable(self.git)
        self.client = self.root / 'release'
        self.client.mkdir()
        for binary in ('fori', 'fori-http', 'fori-tls'):
            self.executable(self.client / binary)
        self.executable(self.work / 'fori')
        (self.work / 'stopped').mkdir()
        self.executable(self.work / 'stopped/fori')
        self.calls = self.root / 'calls'
        self.digests = {}
        setup = self.root / 'crates/fori/ci/upstream.sh'
        setup.parent.mkdir(parents=True)
        setup.write_text('''set -eu
install=$HOME/fori-work/upstream-install
if [[ ${1:-} == --verify ]]; then
  test -x "$install/bin/git"
  echo verify >> calls
elif [[ -e $install ]]; then
  test -x "$install/bin/git"
  echo reuse >> calls
else
  echo build >> calls
  mkdir -p "$install/bin"
  echo local > "$install/bin/git"
  chmod +x "$install/bin/git"
fi
''')

    @staticmethod
    def executable(path):
        path.write_text(path.name)
        path.chmod(0o755)

    def transfer(self, *args, home=None, success=True, expected=None, **extra):
        mode, name = args[:2]
        output = self.root / 'outputs'
        output.write_text('')
        if expected is None and mode != 'pack':
            expected = self.digests[name]
        env = dict(os.environ, HOME=str(home or self.home), RUNNER_TEMP=str(self.root),
                   GITHUB_OUTPUT=str(output), FORI_TRANSFER_SHA256=expected or '')
        result = subprocess.run(['bash', SCRIPT.with_name('transfer.sh'), *args], cwd=self.root,
                                env={**env, **extra}, capture_output=True, text=True, timeout=10)
        self.assertEqual(result.returncode == 0, success, result.stderr)
        if mode == 'pack' and success:
            digest = hashlib.sha256((self.root / name).read_bytes()).hexdigest()
            self.assertEqual(output.read_text(), 'transfer=' + digest + '\n')
            self.digests[name] = digest
            expected = digest
        else:
            self.assertEqual(output.read_text(), '')
        if success:
            self.assertIn(f'Transfer SHA-256: {expected}  {Path(name).name}\n', result.stdout)
        return result.stderr

    def test_transfer_steps_publish_and_consume_direct_job_outputs(self):
        workflows = SCRIPT.parents[3] / '.github/workflows'
        for filename, producers, consumers in [('fori-mixed.yml', 4, 4), ('fori.yml', 1, 1)]:
            workflow = (workflows / filename).read_text()
            steps = workflow.split('\n      - ')
            packs = [s for s in steps if 'ci/transfer.sh pack ' in s]
            restores = [s for s in steps if 'ci/transfer.sh restore' in s]
            self.assertEqual(len(packs), producers)
            self.assertEqual(len(restores), consumers)
            for step in packs:
                self.assertIn('id: package\n', step)
            self.assertIn('transfer: ${{ steps.package.outputs.transfer }}', workflow)
            self.assertIn("FORI_TRANSFER_SHA256: ${{ join(needs.*.outputs.transfer, '') }}", workflow)
            for step in restores:
                self.assertRegex(step, r'env: (?:[&*]transfer-input|&upstream-transfer)\n')
            if filename == 'fori.yml':
                self.assertIn('run: *restore-static\n        env: *upstream-transfer', workflow)
            else:
                self.assertIn('id: package\n        run: *pack-release', workflow)
                self.assertEqual(workflow.count('outputs: *transfer-output'), 7)

    def test_replaced_archive_with_same_platform_and_prefix_stops_before_tar(self):
        for name in ('io.tar', 'replacement.tar'):
            self.transfer('pack', name, '-C', self.client, 'fori', 'fori-http')
            (self.client / 'fori-http').write_text('different helper')
        (self.root / 'replacement.tar').replace(self.root / 'io.tar')
        self.work.rename(self.root / 'old')
        tar = self.root / 'tar'
        tar.write_text('#!/bin/sh\ntouch ran-tar\nexit 42\n')
        tar.chmod(0o755)
        path = str(self.root) + os.pathsep + os.environ['PATH']
        for home in (self.home, self.root / 'foreign'):
            error = self.transfer('restore', 'io.tar', home=home, success=False, PATH=path)
            self.assertIn('does not match the producer', error)
            self.assertFalse((home / 'fori-work').exists())
        self.assertFalse((self.root / 'ran-tar').exists())
        self.assertFalse(self.calls.exists())

    def test_missing_malformed_or_multiple_outputs_never_restore(self):
        self.transfer('pack', 'clients.tar', 'fori')
        self.work.rename(self.root / 'old')
        digest = self.digests['clients.tar']
        for value in ('', digest[:8], digest + '\n', digest + digest, '*'):
            with self.subTest(value=value):
                self.transfer('restore-sequence', 'clients.tar', expected=value, success=False)
                self.assertFalse(self.work.exists())
        self.assertFalse(self.calls.exists())

    def test_sequence_producer_uses_absolute_path_but_consumer_uses_basename(self):
        archive = self.root / 'clients.tar'
        self.transfer('pack', archive, 'fori')
        self.work.rename(self.root / 'old')
        self.transfer('restore-sequence', archive.name, expected=self.digests[archive])
        self.assertEqual(self.calls.read_text(), 'verify\n')

    def test_failed_pack_or_hash_cannot_publish_a_transfer(self):
        self.transfer('pack', 'missing.tar', 'absent', success=False)
        hasher = self.root / 'shasum'
        hasher.write_text('#!/bin/sh\necho "' + 'a' * 64 + '  -"\nexit 42\n')
        hasher.chmod(0o755)
        path = str(self.root) + os.pathsep + os.environ['PATH']
        self.transfer('pack', 'bad.tar', 'fori', success=False, PATH=path)
        self.work.rename(self.root / 'old')
        self.transfer('restore', 'bad.tar', expected='a' * 64, success=False, PATH=path)
        self.assertFalse(self.work.exists())

    def test_existing_archive_and_link_are_not_replaced_or_restored(self):
        self.transfer('pack', 'writers.tar', 'fori')
        archive = self.root / 'writers.tar'
        saved = archive.read_bytes()
        link = self.root / 'link.tar'
        link.symlink_to(archive)
        os.mkfifo(self.root / 'pipe.tar')
        (self.root / 'dangling.tar').symlink_to('missing')
        for name in (archive.name, link.name, 'dangling.tar', 'pipe.tar'):
            self.transfer('pack', name, success=False)
            self.assertEqual(archive.read_bytes(), saved)
        self.work.rename(self.root / 'old')
        self.transfer('restore', link.name, expected=self.digests[archive.name], success=False)
        self.assertFalse(self.work.exists())

    def test_all_consumers_restore_only_local_prefix_git(self):
        layouts = {'upstream.tar': (), 'clients.tar': ('fori',), 'writers.tar': ('fori',),
                   'legacy-writers.tar': ('fori', 'stopped/fori'), 'io.tar': ('fori', 'fori-http'),
                   'release.tar': ('fori', 'fori-http', 'fori-tls')}
        for name, files in layouts.items():
            source = ('-C', self.client) if 'fori-http' in files else ()
            self.transfer('pack', name, *source, *files)
        self.work.rename(self.root / 'old')
        for name, files in layouts.items():
            sequence = name == 'clients.tar'
            mode = 'restore-sequence' if sequence else 'restore'
            for home in (self.home, self.root / ('consumer ' + name)):
                with self.subTest(archive=name, home=home):
                    home.mkdir(exist_ok=True)
                    work = home / 'fori-work'
                    self.calls.write_text('')
                    self.transfer(mode, name, home=home)
                    if name == 'writers.tar':
                        self.assertFalse((work / 'stopped').exists())
                    self.assertEqual((work / 'upstream-install/bin/git').read_text().strip(),
                                     'git' if home == self.home else 'local')
                    calls = [] if home == self.home else ['build']
                    if sequence:
                        calls.append('verify')
                    self.assertEqual(self.calls.read_text().splitlines(), calls or ['reuse'])
                    for binary in files:
                        self.assertTrue(os.access(work / binary, os.X_OK))
                        self.assertEqual((work / binary).read_text(), Path(binary).name)
                    if home == self.home:
                        work.rename(self.root / ('restored ' + name))

    def test_restore_does_not_overlay_an_existing_installation(self):
        self.transfer('pack', 'clients.tar', 'fori')
        self.git.write_text('existing')
        self.transfer('restore-sequence', 'clients.tar', success=False)
        self.assertEqual(self.git.read_text(), 'existing')
        self.assertFalse(self.calls.exists())

    def test_incomplete_producer_is_not_a_cache_miss(self):
        self.git.unlink()
        self.transfer('pack', 'clients.tar', 'fori', success=False)
        self.assertFalse((self.root / 'clients.tar').exists())
        old = self.root / 'old'
        self.work.rename(old)
        platform = subprocess.check_output(['uname', '-sm'], text=True)
        for marker in (None, platform + 'invalid', 'other platform\n' + '0' * 40):
            files = ['fori']
            if marker is not None:
                (old / 'client-origin').write_text(marker)
                files.append('client-origin')
            subprocess.run(['tar', '-cf', 'clients.tar', '-C', 'old', *files], cwd=self.root, check=True)
            # Match the altered bytes so this still exercises origin validation.
            digest = hashlib.sha256((self.root / 'clients.tar').read_bytes()).hexdigest()
            self.transfer('restore-sequence', 'clients.tar', expected=digest, success=False)
            self.assertFalse(self.work.exists())
        self.assertFalse(self.calls.exists())

    def test_foreign_prefix_must_not_leave_a_git_install_before_setup(self):
        self.transfer('pack', 'clients.tar', 'fori')
        home = self.root / 'consumer'
        home.mkdir()
        work = home / 'fori-work'
        # Simulate a tar that returns success but leaves a dangling install link.
        tar = self.root / 'tar'
        tar.write_text('''#!/bin/sh
set -eu
"$REAL_TAR" "$@"
if [ "$1" = --exclude=upstream-install ]; then
  ln -s absent "$HOME/fori-work/upstream-install"
fi
''')
        tar.chmod(0o755)
        env = dict(os.environ, HOME=str(home), REAL_TAR=shutil.which('tar'),
                   FORI_TRANSFER_SHA256=self.digests['clients.tar'],
                   PATH=str(self.root) + os.pathsep + os.environ['PATH'])
        result = subprocess.run(['/bin/bash', SCRIPT.with_name('transfer.sh'), 'restore', 'clients.tar'],
                                cwd=self.root, env=env, capture_output=True)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertTrue((work / 'upstream-install').is_symlink())
        self.assertFalse(self.calls.exists())

    def test_matching_origin_with_missing_git_fails_instead_of_rebuilding(self):
        self.transfer('pack', 'writers.tar', 'fori')
        self.work.rename(self.root / 'old')
        subprocess.run(['tar', '-xf', 'writers.tar', '-C', 'old', 'client-origin'], cwd=self.root, check=True)
        subprocess.run(['tar', '-cf', 'writers.tar', '-C', 'old', 'client-origin', 'fori'],
                       cwd=self.root, check=True)
        digest = hashlib.sha256((self.root / 'writers.tar').read_bytes()).hexdigest()
        self.transfer('restore', 'writers.tar', expected=digest, success=False)
        self.assertTrue(self.work.is_dir())
        self.assertFalse(self.calls.exists())


class ProfileClients(unittest.TestCase):
    def setUp(self):
        self.workflow = (SCRIPT.parents[3] / '.github/workflows/fori-profile.yml').read_text()

    def job(self, name):
        body = self.workflow.split(f'\n  {name}:\n', 1)[1]
        return re.split(r'^  [a-z][-a-z]+:', body, maxsplit=1, flags=re.M)[0]

    def test_release_producer_covers_exactly_the_native_arm_matrices(self):
        build = self.job('profile-tools')
        triggers = re.findall(r"startsWith\(github.ref_name, '([^']+)'\)", build.split('runs-on:')[0])
        consumers = dict.fromkeys(['history-graph', 'sequence', 'http'], 5)
        consumers.update({'checkout': 2, 'repack-phases': 2, 'transfer': 3})
        self.assertEqual(self.workflow.count('needs: profile-tools\n'), len(consumers))
        self.assertIn('runs-on: ubuntu-24.04-arm', build)
        self.assertIn("'fori-ci/profile-http-') && 'bench-http' || 'bench'", build)
        self.assertEqual(build.count('--features plain-http --bin fori-http'), 1)
        for name, replicas in consumers.items():
            body = self.job(name)
            triggers.remove(re.search(r"if: startsWith\(github.ref_name, '([^']+)'\)", body)[1])
            self.assertIn('needs: profile-tools', body)
            self.assertIn('runs-on: ubuntu-24.04-arm', body)
            self.assertIn('fail-fast: false', body)
            self.assertEqual(len(re.search(r'(?:repeat|size|replica): \[([^]]+)\]', body)[1].split(',')), replicas)
            positions = [body.index('profile-' + step) for step in ('checkout', 'controls', 'download', 'restore')]
            self.assertEqual(positions, sorted(positions))
            self.assertNotIn('cargo build', body)
        self.assertEqual(triggers, [])

    def test_samples_take_the_digest_from_their_own_producer(self):
        workflows = SCRIPT.parents[3] / '.github/workflows'
        bench = (workflows / 'fori-bench.yml').read_text()
        upkeep = (workflows / 'fori-upkeep.yml').read_text()
        for workflow in (bench, upkeep, self.workflow):
            self.assertEqual(workflow.count('digest: ${{ steps.package.outputs.digest }}'), 1)
            self.assertEqual(workflow.count('id: package'), 1)
            self.assertLess(workflow.index('id: package'), workflow.index('path: bench-client.tar'))
            _, *uses = workflow.split('FORI_CLIENT_DIGEST:')
            self.assertEqual(len(uses), 2 if workflow is bench else 1)
            for use in uses:
                restore = use.split('\n      - ', 1)[0]
                self.assertIn('compat_clients.sh ', restore)
                self.assertIn('restore-', restore)
        self.assertIn('needs.bench-tools.outputs.digest', upkeep)
        self.assertIn('needs.profile-tools.outputs.digest', self.workflow)
        self.assertIn('outputs: &client-outputs', bench)
        self.assertIn('outputs: *client-outputs', bench)
        self.assertIn('needs: [plan, linux-tools]', bench)
        self.assertIn('needs: [plan, macos-tools]', bench)
        for name in ('X64', 'ARM64'):
            self.assertIn('needs.sweep-' + name.lower() + '-tools.outputs.digest', bench)
        self.assertIn("join(needs.*.outputs.digest, '')", bench)
        self.assertNotIn('digest:', bench.split('\n  plan:\n')[1].split('\n  linux-tools:\n')[0])

    def test_http_trials_run_both_checks_after_a_valid_restore_and_keep_failures(self):
        body = self.job('http').split('Validate truncated responses and bundle downloads', 1)[1]
        self.assertIn("!cancelled() && steps.client.outcome == 'success' && matrix.replica != 5", body)
        script = dedent(body.split('run: |\n', 1)[1].split('\n      - ', 1)[0])
        stub = '''python3() {
  echo "$*"
  case "$2" in
    */http_failures.py) return "$FAILURES" ;;
    */http_bundles.py) return "$BUNDLES" ;;
    *) exit 2 ;;
  esac
}
'''
        kinds = ['sha1-files', 'sha1-reftable', 'sha256-files', 'sha256-reftable']
        for i, kind in enumerate(kinds, 1):
            for failures, bundles in [('0', '0'), ('1', '0'), ('0', '1'), ('1', '1')]:
                env = dict(os.environ, FORI_GIT='oracle', REPLICA=str(i), FAILURES=failures, BUNDLES=bundles)
                result = subprocess.run(['bash', '-eo', 'pipefail', '-c', stub + script], env=env,
                                        capture_output=True, text=True)
                self.assertEqual(result.returncode, int('1' in (failures, bundles)), result.stderr)
                args = f'--upstream oracle --fori crates/fori/target/release/fori --kind {kind}'
                self.assertEqual(result.stdout.splitlines(), [
                    f'-B crates/fori/tests/compat/http_failures.py {args} --every-byte',
                    f'-B crates/fori/tests/compat/http_bundles.py {args}'])


class CompatibilityClients(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve() / 'work space'
        self.target = self.root / 'crates/fori/target'
        self.folder = self.target / 'native/release'
        self.folder.mkdir(parents=True)
        self.cli = self.target / 'release/fori'
        self.cli.parent.mkdir()
        self.cli.symlink_to('../native/release/fori')
        for name in ('fori', 'fori-http', 'fori-tls'):
            binary = self.folder / name
            binary.write_text(name)
            binary.chmod(0o755)
        rustc = self.root / 'rustc'
        rustc.write_text('#!/bin/sh\necho "host: $HOST_TRIPLE"\n')
        rustc.chmod(0o755)

    def transfer(self, mode, host='native', success=True, *, system='macOS', cli=None, arch='X64', expected=None):
        env = dict(os.environ, PATH=str(self.root) + os.pathsep + os.environ['PATH'],
                   HOST_TRIPLE=host, RUNNER_OS=system, RUNNER_ARCH=arch, FORI=str(cli or self.cli),
                   GITHUB_ENV=str(self.root / 'exports'), GITHUB_OUTPUT=str(self.root / 'outputs'))
        output = self.root / 'outputs'
        env.pop('FORI_CLIENT_DIGEST', None)
        if mode.startswith('pack-bench'):
            output.unlink(missing_ok=True)
        elif mode.startswith('restore-bench') and output.exists():
            env['FORI_CLIENT_DIGEST'] = output.read_text().removeprefix('digest=').rstrip('\n')
        if 'bench' not in mode:
            output = self.root / ('producer' + mode.partition('-')[2])
            env['GITHUB_OUTPUT'] = str(output)
            if mode.startswith('pack'):
                output.unlink(missing_ok=True)
            elif expected is None and output.exists():
                expected = output.read_text().removeprefix('client=').rstrip('\n')
            env['FORI_CLIENT_SHA256'] = expected or ''
        result = subprocess.run(['bash', SCRIPT, mode], env=env, cwd=self.root, capture_output=True)
        self.assertEqual(result.returncode == 0, success, result.stderr)
        if mode.startswith('pack') and 'bench' not in mode:
            if success:
                name = {'pack': 'compat-clients.tar', 'pack-dynamic': 'overlap-clients.tar',
                        'pack-static': 'fori.tar'}[mode]
                digest = hashlib.sha256((self.root / name).read_bytes()).hexdigest()
                self.assertEqual(output.read_text(), f'client={digest}\n')
            else:
                self.assertFalse(output.exists())
        return result.stdout

    def test_missing_or_invalid_output_stops_before_extraction(self):
        self.transfer('pack-bench')
        shutil.rmtree(self.target)
        output = self.root / 'outputs'
        output.unlink()
        self.transfer('restore-bench', success=False)
        self.assertFalse(self.target.exists())
        for value in ('', '*', 'a' * 63, 'x' * 64, 'b' * 65):
            output.write_text('digest=' + value + '\n')
            self.transfer('restore-bench', success=False)
            self.assertFalse(self.target.exists())

    def test_bench_rejects_changed_cli_or_helper_even_in_a_valid_archive(self):
        output = self.root / 'outputs'
        for variant, changed in [('bench', 'fori'), ('bench-http', 'fori-http')]:
            with self.subTest(variant=variant):
                original = self.transfer('pack-' + variant)
                self.assertEqual(output.read_text(), 'digest=' + hashlib.sha256(original).hexdigest() + '\n')
                # Simulate a different producer with the same layout and executable modes.
                (self.folder / changed).write_text('other build')
                saved = output.read_text()
                replacement = self.transfer('pack-' + variant)
                self.assertNotEqual(original, replacement)
                output.write_text(saved)
                shutil.rmtree(self.target)
                self.transfer('restore-' + variant, success=False)
                self.assertEqual((self.folder / changed).read_text(), 'other build')
                if variant == 'bench':
                    helper = self.folder / 'fori-http'
                    helper.write_text('fori-http')
                    helper.chmod(0o755)

    def test_bench_same_executable_bytes_under_another_host_do_not_match(self):
        self.transfer('pack-bench')
        original = (self.root / 'outputs').read_text()
        self.folder.parent.rename(self.target / 'other')
        self.cli.unlink()
        self.cli.symlink_to('../other/release/fori')
        self.transfer('pack-bench', 'other')
        (self.root / 'outputs').write_text(original)
        shutil.rmtree(self.target)
        self.transfer('restore-bench', 'other', success=False)
        self.assertEqual(self.cli.read_bytes(), b'fori')

    def test_http_archive_cannot_silently_be_used_as_a_cli_only_sample(self):
        self.transfer('pack-bench-http')
        shutil.rmtree(self.target)
        self.transfer('restore-bench', success=False)
        self.assertFalse((self.folder / 'fori-http').exists())

    def test_failed_hash_or_pack_does_not_publish_a_digest(self):
        for tool in ('shasum', 'tar'):
            with self.subTest(tool=tool):
                stub = self.root / tool
                stub.write_text('#!/bin/sh\nexit 31\n')
                stub.chmod(0o755)
                self.transfer('pack-bench', success=False)
                self.assertFalse((self.root / 'outputs').exists())
                stub.unlink()

    def test_digest_failure_stops_before_linux_measurement_checks(self):
        host = self.static_fixture('aarch64-unknown-linux-gnu')
        (self.root / 'rustc').write_text('#!/bin/sh\necho "host: $HOST_TRIPLE"\n')
        self.transfer('pack-bench', host, system='Linux', arch='ARM64')
        shutil.rmtree(self.target)
        (self.root / 'outputs').write_text('digest=' + '0' * 64 + '\n')
        (self.root / 'readelf').write_text('#!/bin/sh\ntouch inspected\nexit 1\n')
        self.transfer('restore-bench', host, system='Linux', arch='ARM64', success=False)
        self.assertTrue(self.cli.is_file())
        self.assertFalse((self.root / 'inspected').exists())

    def test_bench_preserves_only_the_native_release_and_its_relative_link(self):
        host = 'aarch64-apple-darwin'
        self.folder.parent.rename(self.target / host)
        self.cli.unlink()
        self.cli.symlink_to(f'../{host}/release/fori')
        digest = self.transfer('pack-bench', host, arch='ARM64')
        self.assertRegex(digest, rb'^[a-f0-9]{64}  ')
        members = subprocess.check_output(['tar', '-tf', 'bench-client.tar'], cwd=self.root, text=True)
        self.assertEqual(members.splitlines(), ['target/release/fori', f'target/{host}/release/fori'])
        shutil.rmtree(self.target)
        self.assertEqual(self.transfer('restore-bench', host, arch='ARM64'), digest)
        self.assertEqual(self.cli.readlink(), Path(f'../{host}/release/fori'))
        self.assertTrue(os.access(self.cli, os.X_OK))
        self.assertEqual(self.cli.read_bytes(), b'fori')
        self.assertFalse((self.root / 'exports').exists())
        self.cli.write_text('preserve')
        self.transfer('restore-bench', host, arch='ARM64', success=False)
        self.assertEqual(self.cli.read_text(), 'preserve')
        shutil.rmtree(self.target)
        self.transfer('restore-bench', 'aarch64-unknown-linux-gnu', system='Linux', arch='ARM64', success=False)

    def test_http_profile_restores_only_the_plain_helper_with_the_measured_cli(self):
        host = self.static_fixture('aarch64-unknown-linux-gnu')
        (self.root / 'rustc').write_text('#!/bin/sh\necho "host: $HOST_TRIPLE"\n')
        folder = self.cli.resolve().parent
        helper = folder / 'fori-http'
        helper.unlink()
        self.transfer('pack-bench-http', host, success=False, arch='ARM64', system='Linux')
        helper.symlink_to(folder / 'fori-tls')
        self.transfer('pack-bench-http', host, success=False, arch='ARM64', system='Linux')
        self.assertFalse((self.root / 'bench-client.tar').exists())
        helper.unlink()
        helper.write_text('plain-http')
        helper.chmod(0o755)
        digests = self.transfer('pack-bench-http', host, arch='ARM64', system='Linux').splitlines()
        self.assertEqual(len(digests), 2)
        self.assertTrue(digests[0].endswith(b'/fori'))
        self.assertTrue(digests[1].endswith(b'/fori-http'))
        shutil.rmtree(self.target)
        restored = self.transfer('restore-bench-http', host, arch='ARM64', system='Linux')
        self.assertEqual(restored.splitlines()[:2], digests)
        self.assertEqual(helper.read_text(), 'plain-http')
        self.assertTrue(os.access(helper, os.X_OK))
        self.assertFalse((folder / 'fori-tls').exists())
        self.assertEqual(self.cli.resolve(), folder / 'fori')

    def test_http_profile_rejects_the_cli_only_archive(self):
        self.transfer('pack-bench')
        shutil.rmtree(self.target)
        self.transfer('restore-bench-http', success=False)
        self.assertFalse((self.root / 'exports').exists())

    def test_bench_rejects_unexpected_symlink_and_empty_host(self):
        self.cli.unlink()
        self.cli.symlink_to(self.folder / 'fori')
        self.transfer('pack-bench', success=False)
        self.transfer('pack-bench', '', success=False)
        self.assertFalse((self.root / 'bench-client.tar').exists())

    def test_upkeep_arm_build_supplies_independent_timing_and_functional_bundles(self):
        host = self.static_fixture('aarch64-unknown-linux-gnu')
        (self.root / 'rustc').write_text('#!/bin/sh\necho "host: $HOST_TRIPLE"\n')
        self.cli.write_text('shared release')
        manifest = self.transfer('pack-bench', host, system='Linux', arch='ARM64')
        digest = (self.root / 'outputs').read_bytes()
        home = self.root / 'home'
        git = home / 'fori-work/upstream-install/bin/git'
        git.parent.mkdir(parents=True)
        git.write_text('pinned')
        script = Path(__file__).with_name('upkeep_install.sh').resolve()
        env = dict(os.environ, HOME=str(home), RUNNER_TEMP=str(self.root), FORI=str(self.cli),
                   GITHUB_ENV=str(self.root / 'exports'), GITHUB_OUTPUT=str(self.root / 'outputs'))
        subprocess.run(['bash', script, '--pack-release'], cwd=self.root, env=env, check=True)
        self.assertEqual((self.root / 'outputs').read_bytes(), digest)
        shutil.rmtree(self.target)
        shutil.rmtree(home)
        restored = self.transfer('restore-bench', host, system='Linux', arch='ARM64')
        self.assertEqual(restored.splitlines()[0], manifest.strip())
        self.assertFalse(git.exists())
        subprocess.run(['bash', script, '--release'], cwd=self.root, env=env, check=True)
        functional = Path((self.root / 'exports').read_text().strip().removeprefix('FORI='))
        self.assertEqual(git.read_text(), 'pinned')
        self.assertEqual(functional.read_bytes(), self.cli.read_bytes())
        self.assertFalse(functional.samefile(self.cli))

    def test_bench_linux_arm_keeps_the_static_guard_without_helper_binaries(self):
        host = self.static_fixture('aarch64-unknown-linux-gnu')
        (self.root / 'rustc').write_text('#!/bin/sh\necho "host: $HOST_TRIPLE"\n')
        for helper in ('fori-http', 'fori-tls'):
            self.cli.resolve().with_name(helper).unlink()
        for data, success in [('release', True), ('interposable', False)]:
            self.cli.write_text(data)
            self.transfer('pack-bench', host, system='Linux', arch='ARM64')
            shutil.rmtree(self.target)
            self.transfer('restore-bench', host, system='Linux', arch='ARM64', success=success)
            self.assertEqual(self.cli.read_text(), data)

    def static_fixture(self, host='x86_64-unknown-linux-gnu'):
        self.folder.parent.rename(self.target / host)
        self.cli.unlink()
        self.cli.symlink_to(f'../{host}/release/fori')
        ci = self.target.parent / 'ci'
        ci.mkdir()
        shutil.copy(SCRIPT.with_name('static.sh'), ci)
        readelf = self.root / 'readelf'
        readelf.write_text('''#!/bin/sh
set -eu
test "$1" = -Whld
if grep -q interposable "$2"; then echo INTERP; fi
echo 'Type: DYN'
echo GNU_RELRO
echo BIND_NOW
''')
        readelf.chmod(0o755)
        size = self.root / 'size'
        size.write_text('#!/bin/sh\ntest -x "$1"\n')
        size.chmod(0o755)
        # Work-count consumers have no toolchain setup step.
        (self.root / 'rustc').write_text('#!/bin/sh\nexit 1\n')
        return host

    def test_static_round_trip_needs_no_rust_and_only_packs_the_release_cli(self):
        host = self.static_fixture()
        self.transfer('pack-static', system='Linux')
        members = subprocess.check_output(['tar', '-tf', 'fori.tar'], cwd=self.root, text=True)
        self.assertEqual(members.splitlines(), ['target/release/fori', f'target/{host}/release/fori'])
        shutil.rmtree(self.target)
        self.transfer('restore-static', system='Linux')
        self.assertEqual(self.cli.resolve(), self.target / host / 'release/fori')
        self.assertEqual(self.cli.read_text(), 'fori')
        self.assertFalse((self.root / 'exports').exists())
        self.cli.write_text('existing')
        self.transfer('restore-static', system='Linux', success=False)
        self.assertEqual(self.cli.read_text(), 'existing')

    def test_static_client_cannot_be_dynamic_or_come_from_another_platform(self):
        self.static_fixture()
        self.transfer('pack-static', success=False)
        self.transfer('pack-static', system='Linux', arch='ARM64', success=False)
        self.assertFalse((self.root / 'fori.tar').exists())
        self.cli.write_text('interposable')
        self.transfer('pack-static', system='Linux')
        shutil.rmtree(self.target)
        self.transfer('restore-static', system='Linux', arch='ARM64', success=False)
        self.assertFalse(self.target.exists())
        self.transfer('restore-static', system='Linux', success=False)
        self.assertFalse((self.root / 'exports').exists())

    def test_hosted_overlap_restores_dynamic_siblings_beside_an_untouched_static_cli(self):
        host = self.static_fixture()
        self.transfer('pack-static', system='Linux')
        dynamic = self.target.with_name('target-dynamic')
        folder = dynamic / host / 'release'
        shutil.copytree(self.target / host / 'release', folder)
        (folder / 'fori').write_text('interposable')
        (self.root / 'rustc').write_text('#!/bin/sh\necho "host: $HOST_TRIPLE"\n')
        self.transfer('pack-dynamic', host, system='Linux', cli=folder / 'fori')
        shutil.rmtree(self.target)
        shutil.rmtree(dynamic)
        self.transfer('restore-static', system='Linux')
        self.transfer('restore-dynamic', host, system='Linux')
        self.assertEqual(self.cli.read_text(), 'fori')
        self.assertTrue(self.cli.is_symlink())
        self.assertEqual((folder / 'fori').read_text(), 'interposable')
        self.assertEqual((self.root / 'exports').read_text(), f'FORI={folder}/fori\n')
        for helper in ('fori-http', 'fori-tls'):
            self.assertTrue(os.access(folder / helper, os.X_OK))
            self.assertFalse(self.cli.resolve().with_name(helper).exists())

    def test_client_outputs_are_selected_by_role_not_dependency_order(self):
        workflows = SCRIPT.parents[3] / '.github/workflows'
        checks = (workflows / 'fori.yml').read_text()
        mixed = (workflows / 'fori-mixed.yml').read_text()
        for workflow, key, count in ((checks, 'release', 2), (checks, 'dynamic', 1), (mixed, 'stopped', 1)):
            self.assertEqual(workflow.count(key + ': ${{ steps.package.outputs.client }}'), count)
            source = "FORI_CLIENT_SHA256: ${{ join(needs.*.outputs." + key + ", '') }}"
            self.assertEqual(workflow.count(source), count)
        self.assertIn('outputs: *stopped-output', mixed)
        self.assertIn('outputs: *release-output', checks)
        self.assertIn('outputs: *dynamic-output', checks)
        static = checks.split('env: &upstream-transfer', 1)[1].split('\n      - ', 1)[0]
        self.assertIn('needs.*.outputs.release', static)
        self.assertIn('needs.*.outputs.transfer', static)
        self.assertIn('restore-dynamic\n        env:\n          FORI_CLIENT_SHA256: '
                      "${{ join(needs.*.outputs.dynamic, '') }}", checks)
        self.assertIn('restore\n        env: *release-input', checks)

    def test_same_host_replacement_is_rejected_before_restore(self):
        for suffix, system, name in [('', 'macOS', 'compat-clients.tar'),
                                     ('-dynamic', 'Linux', 'overlap-clients.tar')]:
            with self.subTest(suffix=suffix):
                target = self.target.with_name('target-dynamic') if suffix else self.target
                folder = target / 'native/release'
                if suffix:
                    shutil.copytree(self.target, target, symlinks=True)
                cli = folder / 'fori' if suffix else self.cli
                self.transfer('pack' + suffix, system=system, cli=cli)
                archive = self.root / name
                original = hashlib.sha256(archive.read_bytes()).hexdigest()
                archive.unlink()
                (folder / 'fori-http').write_text('different executable')
                self.transfer('pack' + suffix, system=system, cli=cli)
                saved = self.root / 'saved'
                target.rename(saved)
                for value in ('', original, original + original):
                    self.transfer('restore' + suffix, system=system, expected=value, success=False)
                    self.assertFalse(target.exists())
                    self.assertFalse((self.root / 'exports').exists())
                (saved / 'native/release/fori-http').write_text('fori-http')
                saved.rename(target)

    def test_overlapping_static_and_dynamic_producers_cannot_swap_outputs(self):
        host = self.static_fixture()
        self.transfer('pack-static', system='Linux')
        dynamic = self.target.with_name('target-dynamic')
        folder = dynamic / host / 'release'
        shutil.copytree(self.target / host / 'release', folder)
        (self.root / 'rustc').write_text('#!/bin/sh\necho "host: $HOST_TRIPLE"\n')
        self.transfer('pack-dynamic', host, system='Linux', cli=folder / 'fori')
        shutil.rmtree(self.target)
        shutil.rmtree(dynamic)
        for mode, sibling in [('restore-static', 'overlap-clients.tar'), ('restore-dynamic', 'fori.tar')]:
            other = hashlib.sha256((self.root / sibling).read_bytes()).hexdigest()
            self.transfer(mode, host, system='Linux', success=False, expected=other)
            self.assertFalse(self.target.exists())
            self.assertFalse(dynamic.exists())
            self.assertFalse((self.root / 'exports').exists())

    def test_failed_repack_does_not_republish_an_old_client(self):
        self.transfer('pack')
        archive = self.root / 'compat-clients.tar'
        original = archive.read_bytes()
        self.cli.write_text('another release')
        self.transfer('pack', success=False)
        self.assertEqual(archive.read_bytes(), original)

    def test_restores_resolved_cli_and_both_executable_helpers(self):
        self.transfer('pack')
        shutil.rmtree(self.target)
        self.transfer('restore')
        self.assertTrue(self.cli.is_symlink())
        self.assertEqual(self.cli.resolve(), self.folder / 'fori')
        for name in ('fori', 'fori-http', 'fori-tls'):
            binary = self.cli.resolve().with_name(name)
            self.assertEqual(binary.read_text(), name)
            self.assertTrue(os.access(binary, os.X_OK))

    def test_wrong_architecture_and_existing_client_are_not_accepted(self):
        self.transfer('pack')
        self.cli.write_text('local client')
        self.transfer('restore', success=False)
        self.assertEqual(self.cli.read_text(), 'local client')
        shutil.rmtree(self.target)
        self.transfer('restore', host='another-target', success=False)
        self.assertFalse(self.cli.exists())

    def test_missing_host_and_wrong_platform_stop_before_creating_targets(self):
        self.transfer('pack')
        dynamic = self.target.with_name('target-dynamic')
        folder = dynamic / 'native/release'
        shutil.copytree(self.folder, folder)
        self.transfer('pack-dynamic', system='Linux', cli=folder / 'fori')
        shutil.rmtree(dynamic)
        shutil.rmtree(self.target)
        for mode, host in [('restore', ''), ('restore-dynamic', 'native')]:
            with self.subTest(mode=mode):
                output = self.root / ('producer' + mode.partition('-')[2])
                env = dict(os.environ, PATH=str(self.root) + os.pathsep + os.environ['PATH'],
                           HOST_TRIPLE=host, RUNNER_OS='macOS', FORI=str(self.cli),
                           FORI_CLIENT_SHA256=output.read_text().removeprefix('client=').strip(),
                           GITHUB_ENV=str(self.root / 'exports'))
                result = subprocess.run(['/bin/bash', SCRIPT, mode], cwd=self.root, env=env, capture_output=True)
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertFalse(self.target.exists())
                self.assertFalse(dynamic.exists())
                self.assertFalse((self.root / 'exports').exists())

    def test_dynamic_clients_never_replace_the_measured_release(self):
        dynamic = self.target.with_name('target-dynamic')
        folder = dynamic / 'native/release'
        shutil.copytree(self.folder, folder)
        exe = folder / 'fori'
        exe.write_text('interposable')
        self.transfer('pack-dynamic', system='Linux', cli=exe)
        shutil.rmtree(dynamic)
        self.transfer('restore-dynamic', system='Linux')
        self.assertEqual((self.root / 'exports').read_text(), f'FORI={exe}\n')
        self.assertEqual(exe.read_text(), 'interposable')
        for helper in ('fori-http', 'fori-tls'):
            self.assertTrue(os.access(folder / helper, os.X_OK))
        self.assertTrue(self.cli.is_symlink())
        self.assertEqual(self.cli.read_text(), 'fori')

    def test_wrong_client_or_platform_cannot_publish_dynamic_tools(self):
        folder = self.target.with_name('target-dynamic') / 'native/release'
        shutil.copytree(self.folder, folder)
        self.transfer('pack-dynamic', system='Linux', success=False)
        self.transfer('pack-dynamic', cli=folder / 'fori', success=False)
        (folder / 'fori-http').unlink()
        self.transfer('pack-dynamic', system='Linux', cli=folder / 'fori', success=False)
        self.assertFalse((self.root / 'overlap-clients.tar').exists())
        self.assertFalse((self.root / 'exports').exists())

    def test_wrong_dynamic_target_does_not_export_a_client(self):
        dynamic = self.target.with_name('target-dynamic')
        folder = dynamic / 'native/release'
        shutil.copytree(self.folder, folder)
        self.transfer('pack-dynamic', system='Linux', cli=folder / 'fori')
        self.transfer('restore-dynamic', system='Linux', success=False)
        shutil.rmtree(dynamic)
        self.transfer('restore-dynamic', host='foreign', system='Linux', success=False)
        self.assertFalse((self.root / 'exports').exists())
        self.assertEqual(self.cli.read_text(), 'fori')

    def test_dynamic_helper_build_uses_the_same_flags_and_directory_as_the_cli(self):
        action = SCRIPT.with_name('action.yml').read_text()
        helper_step = action.split('    - if: inputs.http', 1)[1]
        self.assertIn("inputs.mode == 'interpose'", helper_step)
        self.assertIn("DYNAMIC: ${{ inputs.mode == 'interpose' && 'true' || inputs.dynamic }}", helper_step)
        script = helper_step.split('      run: |\n', 1)[1]
        folder = self.target.with_name('target-dynamic') / 'native/release'
        folder.mkdir(parents=True)
        exe = folder / 'fori'
        exe.write_text('dynamic')
        exe.chmod(0o755)
        cargo = self.root / 'cargo'
        cargo.write_text('''#!/bin/bash
set -eu
[[ $RUSTFLAGS == '-C target-feature=-crt-static --cfg rustix_use_libc' ]] || exit 1
[[ $* == 'build --locked --release --target-dir target-dynamic '* ]] || exit 1
case "$*" in
  *'--features plain-http --bin fori-http') bin=fori-http ;;
  *'--manifest-path net/tls/Cargo.toml -p fori-tls') bin=fori-tls ;;
  *) exit 1 ;;
esac
cp "$FORI" "target-dynamic/native/release/$bin"
''')
        cargo.chmod(0o755)
        env = dict(os.environ, PATH=str(self.root) + os.pathsep + os.environ['PATH'],
                   HOST_TRIPLE='native', RUNNER_OS='Linux', DYNAMIC='true', FORI=str(exe))
        subprocess.run(['bash', '-eo', 'pipefail', '-c', script], cwd=self.target.parent,
                       env=env, check=True)
        self.transfer('pack-dynamic', system='Linux', cli=exe)
        self.assertEqual(self.cli.read_text(), 'fori')

    def test_invalid_helper_prevents_publication(self):
        helper = self.folder / 'fori-tls'
        helper.chmod(0o644)
        self.transfer('pack', success=False)
        helper.unlink()
        helper.symlink_to('fori')
        self.transfer('pack', success=False)
        self.assertFalse((self.root / 'compat-clients.tar').exists())
