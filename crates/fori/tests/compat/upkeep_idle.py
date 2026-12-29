"""Darwin syscall deltas for successful commands with no maintenance due."""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory

from overlap import Repo, argv, check
from upkeep_retention import binary, count


COMMANDS = (
    'commit --allow-empty -qm next',
    'merge -q --no-edit topic',
    'pull -q --no-rebase --no-edit . topic',
    'rebase -q topic',
    'fetch -q ../source main:refs/remotes/source/main',
    'am -q ../topic.patch',
)


def measure(base, git, tools):
    r = Repo(base, git, {}, False, algorithm='sha1')
    r.git('switch -qc topic')
    r.commit('topic')
    (base / 'topic.patch').write_bytes(r.run('format-patch -1 --stdout').stdout)
    r.git('switch -q main')
    r.commit('local')
    r.git('clone -q --no-local . ../source')
    r.git('-C ../source commit --allow-empty -qm remote')
    hook = r.dot / 'hooks/pre-auto-gc'
    hook.parent.mkdir(exist_ok=True)
    hook.write_text('#!/bin/sh\necho unexpected >.git/started\n')
    hook.chmod(0o755)
    r.env['GIT_CONFIG_COUNT'] = '0'
    os.environ.update(r.env)
    subprocess.run(['cc', '-O2', '-dynamiclib', count.bench.HERE / 'darwin.c', '-o', base / 'count.dylib'], check=True)
    saved = base / 'saved'
    shutil.copytree(r.root, saved)

    def reset():
        shutil.rmtree(r.root)
        shutil.copytree(saved, r.root)

    for command in COMMANDS:
        for name, exe in tools.items():
            rows = []
            processes = []
            for enabled in ('false', 'true'):
                cmd = argv(exe, f'-C {r.root} -c maintenance.auto={enabled} ' + command)
                print(name, command, 'maintenance.auto=' + enabled, file=sys.stderr, flush=True)
                try:
                    calls = count.darwin(cmd, Path(os.devnull), reset, base, calls_only=True)['syscalls']
                except subprocess.CalledProcessError as error:
                    print('counter command failed:', error.returncode, (error.stderr or b'')[:1024], file=sys.stderr)
                    raise
                processes.append(len((base / 'calls').read_text().splitlines()))
                check(calls['unix'] and not (r.dot / 'started').exists(), (command, 'not idle'))
                check(not list(r.dot.rglob('*.lock')), (command, 'left lock'))
                rows.append([calls['unix'], calls['mach'], calls['open'] + calls['openat']])
                state = (r.git('show-ref'), r.git('cat-file --batch-all-objects --batch-check=%(objectname)'))
                if enabled == 'false':
                    before = state
                else:
                    check(state == before, (command, 'changed receipts'))
            if name == 'fori':
                check(processes[0] == processes[1], (command, 'spawned idle worker', processes))
            print(json.dumps(dict(command=command.split()[0], client=name, off=rows[0], on=rows[1],
                                  delta=[b-a for a, b in zip(*rows)])), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--upstream', required=True, type=binary)
    parser.add_argument('--fori', required=True, type=binary)
    parser.add_argument('--before', type=binary)
    args = parser.parse_args()
    tools = {'git': args.upstream, 'fori': args.fori}
    if args.before:
        tools['before'] = args.before
    with TemporaryDirectory() as tmp:
        measure(Path(tmp).resolve(), args.upstream, tools)
