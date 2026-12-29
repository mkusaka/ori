"""Untimed t1092 work counters. Use --smoke for a tiny fixture, full size in CI."""
import argparse
import json
import os
from pathlib import Path
import re
import subprocess as sp
import sys
import tempfile

import count


def fixture(git, repo, dirs, files):
    def setup(*args, data=b''):
        return sp.check_output([git, '-C', repo, *args], input=data)

    repo.mkdir()
    setup('init', '-qb', 'main')
    setup('config', 'gc.auto', '0')
    author = b'committer Test <test@example.org> 1700000000 +0000\n'
    stream = bytearray(b'blob\nmark :1\ndata 5\nbase\n\ncommit refs/heads/main\nmark :2\n' + author + b'data 5\nbase\n')
    for d in range(dirs):
        for i in range(files):
            stream.extend(b'M 100644 :1 d%03d/f%04d\n' % (d, i))
    stream.extend(b'\ncommit refs/heads/topic\n' + author + b'data 6\ntopic\nfrom :2\n')
    for d in (0, 1):
        stream.extend(b'M 100644 inline d%03d/f0000\ndata 4\nnew\n' % d)
    setup('fast-import', '--quiet', data=stream + b'\ndone\n')
    # Never populate excluded files, even during setup.
    setup('sparse-checkout', 'set', '--sparse-index', 'd000')
    setup('reset', '--hard', '-q')
    assert len(setup('ls-tree', '-r', '--name-only', 'HEAD').splitlines()) == dirs * files
    return setup


def probe(cmd, root, mode):
    data = Path(os.devnull)
    if mode == 'darwin':
        row = count.darwin(cmd, data, lambda: None, root, calls_only=True)
        assert row['allocations'] > 0
    elif mode == 'allocations':
        if count.static_image(cmd[0]):
            return dict(allocations=count.static_allocations(cmd, data, lambda: None, root))
        result = sp.run(['valgrind', '--trace-children=yes', '--leak-check=no', '--undef-value-errors=no', *cmd],
                        check=True, stdout=sp.DEVNULL, stderr=sp.PIPE)
        totals = re.findall(rb'total heap usage:\s+([\d,]+) allocs', result.stderr)
        assert totals, result.stderr[-500:]
        return dict(allocations=sum(int(n.replace(b',', b'')) for n in totals))
    else:
        log = root / 'trace'
        sp.run(['strace', '-f', '-qq', '-s', '0', '-o', log, *cmd], check=True, stdout=sp.DEVNULL)
        lines = log.read_text().splitlines()
        row = count.trace(lines)
        row['nofollow_at'] = sum('AT_SYMLINK_NOFOLLOW' in line and
                                 any(name in line for name in ('newfstatat(', 'fstatat64(', 'statx(')) for line in lines)
    calls = row.pop('syscalls')
    row.pop('instructions', None)
    row['reads'] = sum(calls.get(k, 0) for k in ('read', 'readv', 'pread', 'pread64', 'preadv', 'preadv2'))
    row['lstat'] = calls.get('lstat', 0) + calls.get('lstat64', 0)
    if mode == 'darwin':
        row['fstatat'] = calls.get('fstatat', 0)
    assert row['reads'] > 0 and row['bytes_read'] > 0
    return row


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--a', type=Path, required=True)
    parser.add_argument('--b', type=Path, required=True)
    parser.add_argument('--smoke', action='store_true')
    args = parser.parse_args()
    git, fori = args.a.resolve(), args.b.resolve()
    dirs, files = (3, 4) if args.smoke else (100, 1000)
    if not args.smoke and not os.getenv('CI'):
        parser.error('full sparse counts require CI')
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        for key in list(os.environ):
            if key.startswith('GIT_'):
                del os.environ[key]
        count.bench.A = git
        count.bench.environment(root)
        modes = ['syscalls', 'allocations']
        if sys.platform == 'darwin':
            sp.run(['cc', '-O2', '-dynamiclib', count.bench.HERE / 'darwin.c', '-o', root / 'count.dylib'], check=True)
            modes = ['darwin']
        results = {}
        for mode in modes:
            expected = {}
            for name, exe in [('git', git), ('fori', fori)]:
                repo = root / (mode + name)
                setup = fixture(git, repo, dirs, files)
                for op in ('status --porcelain', 'ls-files --sparse', 'checkout -q topic', 'switch -q main',
                           'checkout topic -- d000', 'reset --hard -q', 'restore -s topic -- d000',
                           'add -A', 'commit -qm inside', 'stash push -q', 'stash apply -q',
                           'reset --hard -q HEAD', 'stash pop -q', 'reset --mixed -q HEAD'):
                    if op == 'stash push -q':
                        (repo / 'd000/f0001').write_bytes(b'changed\n')
                    row = probe([exe, '-C', repo, *op.split()], root, mode)
                    physical = setup('ls-files', '--sparse', '-s').splitlines()
                    assert len(physical) == files + dirs - 1 and sum(x.startswith(b'040000 ') for x in physical) == dirs - 1
                    assert {x.name for x in repo.iterdir()} == {'.git', 'd000'}
                    state = (physical, setup('rev-parse', 'HEAD'), setup('--no-optional-locks', 'status', '--porcelain'))
                    if name == 'git':
                        expected[op] = state
                    elif state != expected[op]:
                        raise RuntimeError(f'{op}: index, HEAD or status mismatch')
                    results.setdefault((op, name), {}).update(row)
                setup('fsck', '--strict')
        for (op, name), row in results.items():
            print(json.dumps(dict(command=op, client=name, tracked=dirs * files, inside=files, **row)))


if __name__ == '__main__':
    main()
