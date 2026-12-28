#!/usr/bin/env python3
"""Exercise the real shim with a client which deliberately breaks refusal rules."""
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

from run import calls


def main(wrapper, build):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        fixture = root / 'fixture'
        fixture.mkdir()
        dest = root / 'candidate'
        dest.mkdir()
        git = dest / 'git'
        shutil.copy2(wrapper, git)
        (dest / 'git-version').symlink_to('git')
        (dest / 'git-upload-pack').symlink_to('git')
        (root / 'upstream').symlink_to(Path(build).resolve())
        mock = root / 'fori'
        mock.write_text('''#!/bin/sh
case "$MODE" in
    change) echo new >.hidden ;;
    replace) cp .hidden other && mv other .hidden ;;
    output) echo visible ;;
    fail) exit 1 ;;
    server) exit 42 ;;
esac
echo 'fatal: not supported by fori yet: control' >&2
exit 128
''')
        mock.chmod(0o755)
        env = dict(PATH=str(dest)+':'+os.environ['PATH'], HOME=str(fixture),
                   GIT_CONFIG_NOSYSTEM='1', GIT_CONFIG_GLOBAL='/dev/null', GIT_EXEC_PATH=str(dest))
        for mode, argv, reason, code in [
                ('clean', ['git', 'version'], 'unsupported', 0),
                ('change', ['git', 'version'], 'changed', 128),
                ('replace', ['git', 'version'], 'changed', 128),
                ('output', ['git', 'version'], 'changed', 128),
                ('fail', ['git', 'version'], 'fori', 1),
                ('server', ['git-upload-pack', '-h'], 'server', 0),
                ('dashed', ['git-version'], 'unsupported', 0),
                ('alias', ['git', '-c', 'alias.v=version', 'v'], 'unsupported', 0)]:
            p = subprocess.run(argv, cwd=fixture, capture_output=True, env=dict(env, MODE=mode))
            last = list(calls(root / 'calls'))[-1]
            assert last[2] == reason and p.returncode == code, (mode, p, last)
            if code == 0 and mode != 'server':
                assert p.stdout.startswith(b'git version 2.98.0'), p
            print(mode, last[1], reason, p.returncode)


if __name__ == '__main__':
    main(*sys.argv[1:])
