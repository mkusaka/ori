"""Check the compatibility job handoff without building native binaries."""
import os
from pathlib import Path
import re
import shutil
import subprocess
from textwrap import dedent
from tempfile import TemporaryDirectory
import unittest


SCRIPT = Path(__file__).resolve().parents[2] / 'ci/compat_clients.sh'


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

    def transfer(self, *args, home=None, success=True):
        result = subprocess.run(['bash', SCRIPT.with_name('transfer.sh'), *args], cwd=self.root,
                                env=dict(os.environ, HOME=str(home or self.home), RUNNER_TEMP=str(self.root)),
                                capture_output=True)
        self.assertEqual(result.returncode == 0, success, result.stderr)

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
            self.transfer('restore-sequence', 'clients.tar', success=False)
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
        self.transfer('restore', 'writers.tar', success=False)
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

    def transfer(self, mode, host='native', success=True, *, system='macOS', cli=None, arch='X64'):
        env = dict(os.environ, PATH=str(self.root) + os.pathsep + os.environ['PATH'],
                   HOST_TRIPLE=host, RUNNER_OS=system, RUNNER_ARCH=arch, FORI=str(cli or self.cli),
                   GITHUB_ENV=str(self.root / 'exports'))
        result = subprocess.run(['bash', SCRIPT, mode], env=env, cwd=self.root, capture_output=True)
        self.assertEqual(result.returncode == 0, success, result.stderr)
        return result.stdout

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
                env = dict(os.environ, PATH=str(self.root) + os.pathsep + os.environ['PATH'],
                           HOST_TRIPLE=host, RUNNER_OS='macOS', FORI=str(self.cli),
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
