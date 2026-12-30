"""Separate clean status work by index age, without changing tracked files."""

import argparse
import contextlib
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess as sp
import tempfile


INDEX = Path('.git/index')
# Git 2.98.0 ls-files --stage --debug -z terminates only the name with NUL.
ENTRY = re.compile(
    rb'([0-7]{6}) ([0-9a-f]{40}|[0-9a-f]{64}) 0\t([^\0]+)\0'
    rb'  ctime: \d+:\d+\n  mtime: (\d+):\d+\n  dev: \d+\tino: \d+\n'
    rb'  uid: \d+\tgid: \d+\n  size: (\d+)\tflags: [0-9a-f]+\n'
)


def entries(git):
    raw = git('ls-files', '--stage', '--debug', '-z')
    files = {}
    pos = 0
    while pos < len(raw):
        match = ENTRY.match(raw, pos)
        if not match:
            raise ValueError(f'unexpected index debug record at byte {pos}')
        pos = match.end()
        mode, oid, path, second, size = match.groups()
        if mode in (b'100644', b'100755'):
            name = os.fsdecode(path)
            if name in files:
                raise ValueError('duplicate regular index entry')
            files[name] = int(second), int(size), mode + b' ' + oid
    if not files:
        raise ValueError('no regular tracked files')
    return files


def observe(files):
    # Both clients default to whole seconds. Count eligibility, not actual reads.
    second = INDEX.stat().st_mtime_ns // 1_000_000_000
    if not second:
        raise ValueError('zero index timestamp disables racy checks')
    # Use Git's index order and raw path bytes. Equal count and size do not
    # imply the same files, even when both checkouts have the same tree.
    tracked = hashlib.sha256()
    eligible = hashlib.sha256()
    count = total = 0
    for path, (mtime, size, identity) in files.items():
        record = identity + b' ' + str(size).encode() + b'\t' + os.fsencode(path) + b'\0'
        tracked.update(record)
        if mtime >= second:
            eligible.update(record)
            count += 1
            total += size
    return dict(files=len(files), racy=count, racy_bytes=total,
                tracked_sha256=tracked.hexdigest(), eligible_sha256=eligible.hexdigest())


def tracked_opens(command, trace, files):
    import file_trace

    output = sp.check_output(['strace', '-qq', '-f', '-r', '-y', '-e', 'trace=open,openat,openat2',
                              '-o', trace, *command])
    if output:
        raise ValueError('traced status was not clean')
    with trace.open(errors='replace') as lines:
        calls = file_trace.accesses((line.lstrip() for line in lines), Path.cwd())
        opened = {path for path, name, _, _ in calls
                  if name in ('open', 'openat', 'openat2') and path in files}
    return len(opened)


def collect(args, root):
    import bench

    repo = bench.fixture(args.size, root, args.cache)
    host = bench.machine()
    rows = []
    for _, _, _, data, command, save in bench.workloads(repo, root, ['status-clean']):
        commands = [command(exe) for exe in (bench.A, args.b)]
        files = entries(bench.git)
        seconds = [mtime for mtime, _, _ in files.values()]
        stamps = {'original': INDEX.stat().st_mtime_ns, 'settled': (max(seconds) + 1) * 10**9,
                  'racy': min(seconds) * 10**9}
        plain = save('plain')

        def restore(mode):
            plain()
            stamp = stamps[mode]
            if mode != 'original':
                os.utime(INDEX, ns=(INDEX.stat().st_atime_ns, stamp))
            if INDEX.stat().st_mtime_ns != stamp:
                raise ValueError('index timestamp did not survive restore')

        order = list(stamps)
        start = (args.replica - 1) % len(order)
        for mode in order[start:] + order[:start]:
            restore(mode)
            age = observe(files)
            if mode != 'original' and age['racy'] != (len(files) if mode == 'racy' else 0):
                raise ValueError('index age control failed')
            if bench.git('--no-optional-locks', 'status', '--porcelain=v2', '-z'):
                raise ValueError('expected a clean checkout')
            row = dict(name=f'{args.size}/status-clean/{mode}', reference=mode, host=host, group='Index age',
                       cold=False, starts=1, state='ok', index_age=age)
            bench.run(row, commands, data, (lambda: restore(mode),) * 2, args)
            if row['state'] != 'ok':
                raise ValueError(row)
            rows.append(row)
        # Never trace a pair or a preflight. Count distinct regular tracked paths only.
        if bench.LINUX:
            for row in rows:
                counts = row['tracked_opens'] = {}
                for side, cmd in zip('ab', commands):
                    restore(row['reference'])
                    counts[side] = tracked_opens(cmd, root / 'opens', files)
            controls = {row['reference']: row['tracked_opens']['a'] for row in rows}
            if controls['racy'] <= controls['settled']:
                raise ValueError(f'Git open control did not distinguish index ages: {controls}')
    return rows


def main():
    import bench

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--a', type=Path, required=True)
    parser.add_argument('--b', type=Path, required=True)
    parser.add_argument('--size', choices=['small', 'go'], required=True)
    parser.add_argument('--replica', type=int, choices=range(1, 6), required=True)
    args = parser.parse_args()
    args.cache = Path.home() / '.cache/fori-packs'
    args.pairs = 20
    bench.A, args.b = args.a.absolute(), args.b.absolute()
    with tempfile.TemporaryDirectory() as tmp, contextlib.chdir(tmp):
        root = Path.cwd()
        os.environ.pop('GIT_OPTIONAL_LOCKS', None)
        bench.environment(root)
        args.exe = bench.launcher(root)
        rows = collect(args, root)
    Path('samples.json').write_text(json.dumps(rows))


if __name__ == '__main__':
    main()
