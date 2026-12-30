"""Exercise dependency selection without installing packages or building Git."""
import os
from pathlib import Path
import re
import subprocess
import sys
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
python3() { echo "python3 $*"; if [[ $2 == "$FAIL" ]]; then return 42; fi; }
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
            mac = self.setup_git(flag, platform='darwin')
            self.assertEqual(mac[:4], ['brew list --versions ' + name for name in
                                       ('pcre2', 'gettext', 'libiconv', 'openssl@3')])
            for commands in (mac[4:], self.setup_git(flag, platform='darwin', verify=True)):
                self.assertTrue(commands[0].startswith('python3 -B compat/upstream/mac_libraries.py '))
                self.assertTrue(commands[0].endswith('/upstream-install/bin/git'))
                self.assertTrue(commands[-3].startswith('python3 -B compat/upstream/mac_iconv.py '))
                self.assertTrue(commands[-3].endswith('/upstream-install/bin/git'))
                self.assertTrue(commands[-2].startswith('python3 -B compat/upstream/mac_libraries.py '))
                self.assertTrue(commands[-1].startswith('python3 -B compat/upstream/mac_http.py '))
                self.assertTrue(all(line.endswith('/libexec/git-core/git-remote-http') for line in commands[-2:]))
            out = self.setup_git(flag, verify=True)
            self.assertTrue(out[0].startswith('git version '))
            self.assertFalse(any('apt-get' in line or 'brew' in line for line in out))

    def test_macos_keeps_http_locale_fallback_without_dynamic_gettext(self):
        build = (ROOT / 'compat/upstream/build.sh').read_text()
        self.assertNotRegex(build, r'(?m)^\s*NO_GETTEXT\s*=')
        self.assertIn('"$intl/lib/libintl.a" "$dst/portable-libs/"', build)
        self.assertIn('MSGFMT = $intl/bin/msgfmt', build)
        self.assertIn('-L$dst/portable-libs -framework CoreFoundation', build)
        self.assertNotIn('-L$intl/lib', build)
        self.assertIn('python3 -B "$here/mac_http.py" "$dst/git-remote-http"', build)

    def test_bad_http_helper_blocks_export_and_restore(self):
        for verify in (False, True):
            out = self.setup_git(platform='darwin', verify=verify, failure='compat/upstream/mac_http.py')
            self.assertTrue(out[-1].endswith('/libexec/git-core/git-remote-http'))

    def test_http_oracle_requires_one_exact_header_and_no_replay(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            # Fail immediately if the probe tries reverse DNS before starting the helper.
            (root / 'sitecustomize.py').write_text('''import socket
def refused(address):
    raise AssertionError('unexpected reverse lookup: ' + address)
socket.gethostbyaddr = refused
''')
            helper = root / 'git-remote-http'
            helper.symlink_to('client')
            client = root / 'client'
            for mode in ('ok', 'no-gettext', 'no-override', 'duplicate', 'replay', 'no-list', 'bad-exit'):
                client.write_text(f'#!{sys.executable}\nmode = {mode!r}\n' + r'''
import http.client, os, sys
from urllib.parse import urlparse
assert sys.argv[0].endswith('/git-remote-http') and sys.argv[1] == 'origin'
assert sys.stdin.buffer.read() == b'list\n\n'
assert os.environ['LC_ALL'] == 'de_DE.UTF-8' and 'GIT_CONFIG_GLOBAL' not in os.environ
url = urlparse(sys.argv[2])
assert url.hostname == '127.0.0.1'
for _ in range(2 if mode == 'replay' else 1):
    c = http.client.HTTPConnection(url.hostname, url.port, timeout=5)
    c.putrequest('GET', url.path + '/info/refs?service=git-upload-pack')
    override = os.environ['LANGUAGE'] and mode != 'no-override'
    if override or mode != 'no-gettext':
        c.putheader('Accept-Language', ('fr-CA' if override else 'de-DE') + ', *;q=0.9')
    if mode == 'duplicate':
        c.putheader('Accept-Language', 'de-DE, *;q=0.9')
    c.endheaders()
    assert c.getresponse().read() == b'001e# service=git-upload-pack\n00000000'
    c.close()
if mode != 'no-list':
    print()
sys.exit(1 if mode == 'bad-exit' else 0)
''')
                client.chmod(0o755)
                result = subprocess.run([sys.executable, '-B', ROOT / 'compat/upstream/mac_http.py', helper],
                                        capture_output=True, timeout=15, text=True,
                                        env=dict(os.environ, PYTHONPATH=str(root), GIT_CONFIG_GLOBAL='forbidden'))
                with self.subTest(mode=mode):
                    self.assertEqual(result.returncode == 0, mode == 'ok', result.stderr)
                    self.assertEqual('override verified' in result.stdout, mode == 'ok')
                    if mode not in ('ok', 'bad-exit'):
                        self.assertIn('expected one empty list', result.stderr)

    def test_macos_checks_shift_jis_before_export_and_after_restore(self):
        for verify in (False, True):
            self.setup_git(platform='darwin', failure='compat/upstream/mac_iconv.py', verify=verify)
        build = (ROOT / 'compat/upstream/build.sh').read_text()
        self.assertIn('EXTLIBS += $iconv/lib/libiconv.a', build)
        self.assertIn('-I$iconv/include', build)
        self.assertNotIn('-L$iconv/lib', build)
        self.assertIn('python3 -B "$here/mac_iconv.py" "$dst/git"', build)

    def test_only_fori_selects_gnu_iconv_on_macos(self):
        self.assertIn('bash compat/upstream/build.sh --fori', (ROOT / 'crates/fori/ci/upstream.sh').read_text())
        mac = (ROOT / 'compat/macos/ci.sh').read_text()
        self.assertIn('sh compat/upstream/build.sh\n', mac)
        self.assertIn('mac_iconv.py "$work/upstream/git" --system', mac)
        # Exercise both generated makefiles without building or installing Git.
        script = '''
. compat/upstream/BASE
mkdir -p "$ORI_WORK/upstream"
touch "$ORI_WORK/upstream/.exported-$commit"
git() { echo "$commit"; }
uname() { echo Darwin; }
brew() { echo "$ORI_WORK/$2"; }
cp() { :; }
make() { :; }
python3() { echo "$*"; }
. "$0"
'''
        with TemporaryDirectory() as tmp:
            upstream = Path(tmp) / 'upstream'
            upstream.mkdir()
            git = upstream / 'git'
            git.write_text('#!/bin/sh\nexit 0\n')
            git.chmod(0o755)
            for args in (['--fori'], []):
                output = subprocess.check_output(['bash', '-c', script, 'compat/upstream/build.sh', *args],
                                                 env=dict(os.environ, ORI_WORK=tmp), cwd=ROOT, text=True)
                config = (upstream / 'config.mak').read_text()
                for token in ('HAS_GOOD_LIBICONV', 'libiconv/include', 'libiconv.a'):
                    self.assertEqual(token in config, bool(args), config)
                probe = [line for line in output.splitlines() if 'mac_iconv.py' in line]
                self.assertEqual(len(probe), 1)
                self.assertEqual(probe[0].endswith(' --system'), not args)

    def test_macos_producer_checks_the_oracle_and_every_archived_binary(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            tool = root / 'otool'
            tool.write_text('''#!/bin/bash
set -eu
test "$1" = -L
echo "$2:"
printf '\\t/usr/lib/libSystem.B.dylib (compatibility version 1.0.0)\\n'
printf '\\t/System/Library/Frameworks/CoreFoundation (compatibility version 1.0.0)\\n'
if LC_ALL=C grep -aq bad "$2"; then printf '\\t%s (compatibility version 1.0.0)\\n' "$BAD"; fi
''')
            tool.chmod(0o755)
            env = dict(os.environ, PATH=tmp + os.pathsep + os.environ['PATH'], RUNNER_OS='macOS',
                       GITHUB_OUTPUT=str(root / 'output'))
            git, sibling = root / 'git', root / 'fori-http'
            git.write_bytes(b'\xcf\xfa\xed\xfeok')
            sibling.write_bytes(b'\xca\xfe\xba\xbebad')
            (root / 'script').write_text('#!/bin/sh\nexit 0\n')
            for bad in ('/opt/local/libiconv.dylib', '@rpath/lib.dylib', '/usr/lib/../local/lib.dylib',
                        '/Systematic/lib.dylib'):
                result = subprocess.run(['bash', ROOT / 'crates/fori/ci/archive.sh', 'pack', root / 'test.tar',
                                         'client', '-C', tmp, 'git', 'script', 'fori-http'],
                                        env={**env, 'BAD': bad}, text=True, capture_output=True)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn('fori-http: non-system dependency ' + bad, result.stderr)
                self.assertFalse((root / 'output').exists())
                (root / 'test.tar').unlink()
            subprocess.run(['python3', '-B', ROOT / 'compat/upstream/mac_libraries.py', git], env=env, check=True)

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
