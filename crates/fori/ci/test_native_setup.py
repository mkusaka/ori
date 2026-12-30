"""Exercise dependency selection without installing packages or building Git."""
import os
from pathlib import Path
import re
import subprocess
from tempfile import TemporaryDirectory
import unittest


ROOT = Path(__file__).resolve().parents[3]
BASE = 'libcurl4-openssl-dev libexpat1-dev libpcre2-dev libssl-dev gettext strace'
METRICS = 'valgrind linux-tools-common linux-tools-generic'


class NativeSetup(unittest.TestCase):
    def setup_git(self, functional='', *, failure='', platform='linux-gnu', verify=False):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            prefix = root / 'fori-work/upstream-install'
            for name in ['bin/git', 'libexec/git-core/git-submodule',
                         'libexec/git-core/git-http-backend', 'share/git-core/templates/info/exclude']:
                path = prefix / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.touch(mode=0o755)
            (prefix / 'bin/git').write_text('''#!/bin/bash
. compat/upstream/BASE
case $1 in
  version) echo "git version ${tag#v}" ;;
  --exec-path) echo "$HOME/fori-work/upstream-install/libexec/git-core" ;;
  *) exit 99 ;;
esac
''')
            # No external package manager, Git, or network command on the search path.
            env = dict(HOME=tmp, RUNNER_TEMP=tmp, GITHUB_ENV=str(root / 'env'),
                       FORI_FUNCTIONAL_ONLY=functional, FAIL=failure, PLATFORM=platform)
            script = '''
PATH=$HOME
OSTYPE=$PLATFORM
sudo() { echo "$*"; if [[ $2 == "$FAIL" ]]; then return 42; fi; }
brew() { echo "brew $*"; }
. crates/fori/ci/upstream.sh
'''
            command = ['bash', '-c', script, 'setup']
            if verify:
                command.append('--verify')
            result = subprocess.run(command, cwd=ROOT, env=dict(env, PATH=os.environ['PATH']),
                                    text=True, capture_output=True)
            exported = (root / 'env').is_file()
            self.assertEqual(exported, not failure and not verify, result.stderr)
            self.assertEqual(result.returncode, 42 if failure else 0, result.stderr)
            return result.stdout.splitlines()

    def test_only_functional_linux_jobs_omit_measurement_packages(self):
        for flag in ('', 'false', 'true'):
            out = self.setup_git(flag)
            expected = BASE if flag == 'true' else BASE + ' ' + METRICS
            self.assertEqual(out[:4], ['apt-get update -qq', 'Installing Linux dependencies: ' + expected,
                                       'apt-get install -y ' + expected, 'Linux dependencies installed'])

    def test_failed_package_setup_never_exports_git_or_claims_completion(self):
        for failure in ('update', 'install'):
            out = self.setup_git('true', failure=failure)
            self.assertNotIn('Linux dependencies installed', out)
            self.assertTrue(out[-1].startswith('apt-get ' + failure))

    def test_macos_and_verify_do_not_run_linux_setup(self):
        for flag in ('', 'true'):
            self.assertEqual(self.setup_git(flag, platform='darwin')[:4],
                             ['brew list --versions ' + dep for dep in ('gettext', 'libiconv', 'pcre2', 'openssl@3')])
            out = self.setup_git(flag, verify=True)
            self.assertTrue(out[0].startswith('git version '))
            self.assertFalse(any('apt-get' in line or 'brew' in line for line in out))

    def test_oracle_mode_keeps_pinned_git_without_a_second_rust_install_or_cache(self):
        action = (ROOT / 'crates/fori/ci/action.yml').read_text()
        steps = action.split('\n    - ')[1:]
        rust, prefix, cache, install, cargo_cache = steps[:5]
        self.assertTrue(rust.startswith("if: inputs.mode != 'oracle'\n"))
        self.assertIn('rustup toolchain install', rust)
        for step in (prefix, cache, install):
            self.assertTrue(step.startswith("if: inputs.mode != 'lint'\n"))
        self.assertIn('git hash-object --stdin', prefix)
        self.assertIn('runner.arch', cache)
        self.assertIn('steps.git-prefix.outputs.key', cache)
        self.assertIn('run: bash crates/fori/ci/upstream.sh', install)
        self.assertTrue(cargo_cache.startswith("if: inputs.mode != 'controls' && inputs.mode != 'oracle'\n"))
        self.assertIn('~/.cargo/registry', cargo_cache)
        self.assertEqual(action.count("inputs.mode != 'oracle'"), 2)

    def test_measurement_jobs_keep_full_setup(self):
        workflows = ROOT / '.github/workflows'
        for family in ('bench', 'profile', 'search', 'upkeep'):
            self.assertNotIn('FORI_FUNCTIONAL_ONLY', (workflows / f'fori-{family}.yml').read_text())
        workflow = (workflows / 'fori.yml').read_text()
        self.assertNotIn('FORI_FUNCTIONAL_ONLY', workflow.split('\njobs:')[0])
        parts = re.split(r'^  ([a-z-]+):$', workflow.split('\njobs:')[1], flags=re.MULTILINE)
        jobs = dict(zip(parts[1::2], parts[2::2]))
        for job in ('overlap', 'overlap-hosted', 'static-tools', 'counts', 'faults'):
            self.assertNotIn('*functional', jobs[job], job)
            self.assertNotIn('FORI_FUNCTIONAL_ONLY', jobs[job], job)
        self.assertIn("env: &functional\n          FORI_FUNCTIONAL_ONLY: 'true'", jobs['lint'])
        for job in ('tests', 'compat-linux-tools', 'compat', 'controls', 'self-comparison', 'overlap-tools'):
            self.assertIn('env: *functional', jobs[job], job)
        for family in ('mixed', 'watch'):
            self.assertIn("FORI_FUNCTIONAL_ONLY: 'true'", (workflows / f'fori-{family}.yml').read_text())
        action = (ROOT / 'crates/fori/ci/action.yml').read_text()
        self.assertIn("--profile minimal ${{ inputs.mode == 'lint' && '--component rustfmt,clippy' || '' }}", action)
