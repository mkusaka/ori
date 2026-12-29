"""Controls for the downloaded upkeep tools and cross-client object checks."""
import hashlib
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock

from upkeep_linked import verify


class ToolPrefix(unittest.TestCase):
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
                env = dict(os.environ, HOME=str(target), RUNNER_TEMP=str(base),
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
