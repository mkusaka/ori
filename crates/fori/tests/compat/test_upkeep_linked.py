"""Controls for the downloaded upkeep tools and cross-client object checks."""
import hashlib
import os
from pathlib import Path
import re
import subprocess
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock

from upkeep_linked import verify


class ToolPrefix(unittest.TestCase):
    def test_linked_round_trip_uses_consumer_git_on_darwin_even_with_matching_home(self):
        script = Path(__file__).resolve().with_name('upkeep_install.sh')
        for system in ('Darwin', 'Linux'):
            with self.subTest(system=system), TemporaryDirectory(prefix='linked tools ') as tmp:
                root = Path(tmp).resolve()
                home = root / 'home'
                marker = home / 'fori-work/upstream-install/marker'
                marker.parent.mkdir(parents=True)
                marker.write_text('producer')
                binary = root / 'native'
                binary.write_text('release')
                binary.chmod(0o755)
                cli = root / 'fori'
                cli.symlink_to(binary)
                output, exports = root / 'output', root / 'env'
                output.touch()
                env = dict(os.environ, HOME=str(home), RUNNER_TEMP=str(root), FORI=str(cli),
                           UPKEEP_SYSTEM=system, GITHUB_OUTPUT=str(output), GITHUB_ENV=str(exports))
                subprocess.run(['bash', script, '--pack-linked'], cwd=root, env=env, check=True)
                members = subprocess.check_output(['tar', '-tzf', 'linked-tools.tgz'], cwd=root,
                                                  text=True).splitlines()
                if system == 'Darwin':
                    self.assertEqual(members, ['linked-fori'])
                else:
                    self.assertIn('upstream-install/marker', members)
                    self.assertIn('git-prefix', members)
                marker.unlink()
                marker.parent.rmdir()
                cli.unlink()
                binary.unlink()
                subprocess.run(['bash', script], cwd=root, env=env, check=True)
                installed = Path(exports.read_text().strip().removeprefix('FORI='))
                self.assertFalse(installed.is_symlink())
                self.assertTrue(os.access(installed, os.X_OK))
                self.assertEqual(installed.read_text(), 'release')
                if system == 'Darwin':
                    self.assertEqual(output.read_text(), 'local_git=true\n')
                    self.assertFalse(marker.parent.exists())
                else:
                    self.assertEqual(output.read_text(), '')
                    self.assertEqual(marker.read_text(), 'producer')

    def test_darwin_rejects_an_archived_symlink_before_exporting_the_client(self):
        script = Path(__file__).resolve().with_name('upkeep_install.sh')
        with TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            home = root / 'home'
            home.mkdir()
            binary = root / 'linked-fori'
            binary.symlink_to(script)
            env = dict(os.environ, HOME=str(home), RUNNER_TEMP=str(root), UPKEEP_SYSTEM='Darwin',
                       GITHUB_OUTPUT=str(root / 'output'), GITHUB_ENV=str(root / 'env'))
            subprocess.run(['tar', '-czf', 'linked-tools.tgz', 'linked-fori'], cwd=root, check=True)
            result = subprocess.run(['bash', script], cwd=root, env=env)
            self.assertNotEqual(result.returncode, 0)
            self.assertFalse((root / 'env').exists())
            self.assertFalse((root / 'output').exists())

    def test_shared_release_pack_is_private_and_preserves_the_timing_bundle(self):
        script = Path(__file__).resolve().with_name('upkeep_install.sh')
        with TemporaryDirectory(prefix='shared release ') as tmp:
            root = Path(tmp).resolve()
            home = root / 'home'
            marker = home / 'fori-work/upstream-install/marker'
            marker.parent.mkdir(parents=True)
            marker.write_text('pinned')
            binary = root / 'native'
            binary.write_bytes(b'hosted executable')
            binary.chmod(0o755)
            link = root / 'release-link'
            link.symlink_to(binary)
            for name in ('fori', 'git-prefix', 'bench-client.tar'):
                (root / name).write_text('untouched')
            env = dict(os.environ, HOME=str(home), RUNNER_TEMP=str(root), FORI=str(link),
                       GITHUB_ENV=str(root / 'environment'), GITHUB_OUTPUT=str(root / 'outputs'))
            pack = ['bash', script, '--pack-release']
            subprocess.run(pack, cwd=root, env=env, check=True)
            archive = root / 'release-tools.tgz'
            expected = archive.read_bytes()
            self.assertNotEqual(subprocess.run(pack, cwd=root, env=env).returncode, 0)
            self.assertEqual(archive.read_bytes(), expected)
            for name in ('fori', 'git-prefix', 'bench-client.tar'):
                self.assertEqual((root / name).read_text(), 'untouched')
            self.assertTrue(link.is_symlink())
            marker.unlink()
            marker.parent.rmdir()
            subprocess.run(['bash', script, '--release'], cwd=root, env=env, check=True)
            installed = Path((root / 'environment').read_text().strip().removeprefix('FORI='))
            self.assertFalse(installed.is_symlink())
            self.assertEqual(installed.read_bytes(), binary.read_bytes())
            self.assertEqual(marker.read_text(), 'pinned')
            archive.unlink()
            archive.symlink_to(root / 'missing')
            self.assertNotEqual(subprocess.run(pack, cwd=root, env=env).returncode, 0)
            self.assertFalse((root / 'missing').exists())

    def test_release_requires_its_own_executable_before_installing_git(self):
        with TemporaryDirectory() as tmp:
            base = Path(tmp).resolve()
            home = base / 'home'
            home.mkdir()
            prefix = subprocess.check_output(['git', 'hash-object', '--stdin'], input=os.fsencode(home), cwd=base)
            (base / 'git-prefix').write_bytes(prefix)
            (base / 'upstream-install').mkdir()
            (base / 'linked-fori').touch(mode=0o755)
            binary = base / 'fori'
            installed = home / 'fori-work/upstream-install'
            env_file = base / 'env'
            env = dict(os.environ, HOME=str(home), RUNNER_TEMP=str(base),
                       GITHUB_ENV=str(env_file), GITHUB_OUTPUT=str(base / 'output'))
            script = Path(__file__).resolve().with_name('upkeep_install.sh')
            for client in ('symlink', 'non-executable', 'release'):
                with self.subTest(client=client):
                    if client == 'symlink':
                        binary.symlink_to(base / 'linked-fori')
                    else:
                        binary.write_bytes(b'release')
                        binary.chmod(0o755 if client == 'release' else 0o644)
                    subprocess.run(['tar', '-czf', 'release-tools.tgz', 'git-prefix', 'fori', 'linked-fori',
                                    'upstream-install'], cwd=base, check=True)
                    result = subprocess.run(['bash', script, '--release'], cwd=base, env=env)
                    self.assertEqual(result.returncode == 0, client == 'release')
                    self.assertEqual(installed.exists(), client == 'release')
                    if client == 'release':
                        path = Path(env_file.read_text().strip().removeprefix('FORI='))
                        self.assertEqual(path.read_bytes(), b'release')
                    else:
                        self.assertFalse(env_file.exists())
                    binary.unlink()

    def test_only_matching_empty_prefix_receives_git(self):
        with TemporaryDirectory() as tmp:
            base = Path(tmp).resolve()
            home = base / 'producer home'
            home.mkdir()
            marker = base / 'upstream-install' / 'marker'
            marker.parent.mkdir()
            marker.write_bytes(b'artifact')
            binary = base / 'linked-fori'
            binary.touch(mode=0o755)
            prefix = subprocess.check_output(['git', 'hash-object', '--stdin'], input=os.fsencode(home), cwd=base)
            (base / 'git-prefix').write_bytes(prefix)
            subprocess.run(['tar', '-czf', 'linked-tools.tgz', 'git-prefix', 'linked-fori', 'upstream-install'],
                           cwd=base, check=True)
            script = Path(__file__).resolve().with_name('upkeep_install.sh')
            for target in (base / 'other', home, home):
                target.mkdir(exist_ok=True)
                installed = target / 'fori-work/upstream-install/marker'
                local = target != home or installed.exists()
                env_file, output = base / 'env', base / 'output'
                env_file.write_text('')
                output.write_text('')
                env = dict(os.environ, HOME=str(target), RUNNER_TEMP=str(base), UPKEEP_SYSTEM='Linux',
                           GITHUB_ENV=str(env_file), GITHUB_OUTPUT=str(output))
                subprocess.run(['bash', script], cwd=base, env=env, check=True)
                self.assertEqual(output.read_text(), 'local_git=true\n' if local else '')
                self.assertTrue(os.access(env_file.read_text().strip().removeprefix('FORI='), os.X_OK))
                if target != home:
                    self.assertFalse(installed.parent.exists())
                elif local:
                    self.assertEqual(installed.read_bytes(), b'peer')
                else:
                    self.assertEqual(installed.read_bytes(), b'artifact')
                    installed.write_bytes(b'peer')


class RecoveryPlatform(unittest.TestCase):
    def test_mac_push_skips_both_linux_producers_and_their_dependents(self):
        root = Path(__file__).resolve().parents[4]
        workflow = (root / '.github/workflows/fori-upkeep.yml').read_text()
        ordinary = "!startsWith(github.ref_name, 'fori-ci/upkeep-mac-')"
        conditions = {
            'release': ordinary + ' && (vars.FORI_LINUX_X64 || vars.FORI_LINUX_ARM)',
            'random-macos': ordinary,
            'hosted-release': ordinary + ' && !vars.FORI_LINUX_X64',
        }
        for name, condition in conditions.items():
            job = self.job(workflow, name)
            self.assertIn('\n    if: ${{ ' + condition + ' }}\n', job)
        self.assertNotIn('\n  random:', workflow)
        self.assertNotIn('\n  random-hosted:', workflow)
        for name in ('storage', 'stress', 'hosted-stress'):
            producer = 'hosted-release' if name == 'hosted-stress' else 'release'
            self.assertIn(f'\n    needs: {producer}\n', self.job(workflow, name))

    def job(self, workflow, name):
        start = workflow.split(f'\n  {name}:', 1)[1]
        job = re.split(r'\n  \S', start, maxsplit=1)[0]
        self.assertRegex(job, r'\n    permissions:\n      contents: read\n(?=    \S)')
        return job

    def test_build_and_trials_route_together_and_verify_the_kernel(self):
        root = Path(__file__).resolve().parents[4]
        workflow = (root / '.github/workflows/fori-upkeep.yml').read_text()
        self.assertIn("startsWith(github.ref_name, 'fori-ci/upkeep-mac-') && 'Darwin' || 'Linux'", workflow)
        producer = self.job(workflow, 'interpose')
        self.assertIn('runs-on: &recovery-runner', producer)
        self.assertIn("startsWith(github.ref_name, 'fori-ci/upkeep-mac-') && (vars.FORI_MACOS || 'macos-26')", producer)
        self.assertIn("runner.os == 'macOS' && 'release' || 'interpose'", producer)
        self.assertLess(producer.index('require_dynamic(tool, trace, root)'), producer.index('--pack-linked'))
        guard = 'test "$(uname -s)" = "$UPKEEP_SYSTEM"'
        self.assertIn(guard, producer)
        oracle = workflow.split('- &verify-tools', 1)[1].split('      - if: matrix.kind', 1)[0]
        self.assertIn(guard, oracle)
        for name in ('linked', 'recovery', 'random-macos-shared'):
            job = self.job(workflow, name)
            self.assertIn('- *verify-tools', job)
            self.assertIn('needs: interpose', job)
            self.assertIn('runs-on: *recovery-runner', job)
            self.assertIn('- *local-git', job)


class Receipts(unittest.TestCase):
    def test_both_readers_must_return_the_complete_object(self):
        repo = Mock(algorithm='sha256')
        body = b'one\n\0two'
        oid = hashlib.sha256(b'blob 8\0' + body).hexdigest().encode()
        batch = oid + b' blob 8\n' + body + b'\n'
        good = subprocess.CompletedProcess([], 0, batch, b'')
        changed = subprocess.CompletedProcess([], 0, batch.replace(b'two', b'bad'), b'')
        repo.run.side_effect = [good, changed]
        with self.assertRaisesRegex(AssertionError, 'unreadable native receipts'):
            verify(repo, {oid})
        repo.run.side_effect = [changed, changed]
        with self.assertRaisesRegex(AssertionError, 'bad receipt'):
            verify(repo, {oid})
