"""Check the compatibility job handoff without building native binaries."""
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
import unittest


SCRIPT = Path(__file__).resolve().parents[2] / 'ci/compat_clients.sh'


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

    def transfer(self, mode, host='native', success=True):
        env = dict(os.environ, PATH=str(self.root) + os.pathsep + os.environ['PATH'],
                   HOST_TRIPLE=host, RUNNER_OS='macOS', FORI=str(self.cli))
        result = subprocess.run(['bash', SCRIPT, mode], env=env, cwd=self.root, capture_output=True)
        self.assertEqual(result.returncode == 0, success, result.stderr)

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

    def test_invalid_helper_prevents_publication(self):
        helper = self.folder / 'fori-tls'
        helper.chmod(0o644)
        self.transfer('pack', success=False)
        helper.unlink()
        helper.symlink_to('fori')
        self.transfer('pack', success=False)
        self.assertFalse((self.root / 'compat-clients.tar').exists())
