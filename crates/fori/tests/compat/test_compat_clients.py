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

    def transfer(self, mode, host='native', success=True, *, system='macOS', cli=None):
        env = dict(os.environ, PATH=str(self.root) + os.pathsep + os.environ['PATH'],
                   HOST_TRIPLE=host, RUNNER_OS=system, FORI=str(cli or self.cli),
                   GITHUB_ENV=str(self.root / 'exports'))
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
[[ $RUSTFLAGS == '-C target-feature=-crt-static --cfg rustix_use_libc' ]]
[[ $* == 'build --locked --release --target-dir target-dynamic '* ]]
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
