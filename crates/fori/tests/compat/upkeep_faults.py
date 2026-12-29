"""Replay each observed upkeep mutation in a fresh store, then retry without repairs."""
import argparse
from collections import Counter
import errno
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess
from tempfile import TemporaryDirectory
import time
import zlib

from io_errors import sites
from overlap import FORI, GIT, Repo, argv, build_trace, check, require_dynamic


COMMANDS = {
    'gc': 'gc --no-detach',
    'repack': 'repack -ad',
    'prune': 'prune --expire=2.weeks.ago',
    'maintenance': 'maintenance run --task=loose-objects --task=incremental-repack --no-detach',
    'pack-refs': 'pack-refs --all',
}
ERRORS = ('ENOSPC', 'EIO', 'EACCES', 'SIGKILL')


def receipts(repo, tool, names):
    def read(command, data=b''):
        p = repo.run(command, data, exe=tool)
        check(not p.returncode, (tool.name, command, p.returncode, p.stderr[:240]))
        return p.stdout
    return (read('symbolic-ref HEAD'), read('for-each-ref --format=%(refname):%(objectname):%(symref)'),
            read('reflog show --all --date=raw --format=%gD:%H:%gn:%ge:%gs'), read('cat-file --batch', names))


def verify(repo, names, expected):
    for tool in GIT, FORI:
        actual = receipts(repo, tool, names)
        for label, a, b in zip(('HEAD', 'refs', 'logs', 'objects'), expected, actual):
            check(a == b, (tool.name, label, 'changed or unreadable', a[:120], b[:120]))


def result(repo):
    # Compare completed work, not nondeterministic pack hashes or table names.
    loose = sorted(p.parent.name + p.name for p in (repo.dot / 'objects').glob('??/*'))
    indexes = sorted(sorted(row.split()[1] for row in repo.git('show-index', idx.read_bytes()).splitlines())
                     for idx in repo.packs.glob('*.idx'))
    refs = sorted(str(p.relative_to(repo.dot)) for p in (repo.dot / 'refs').rglob('*') if p.is_file())
    tables = repo.dot / 'reftable/tables.list'
    files = sorted(p.name for p in repo.packs.glob('*') if p.suffix in ('.idx', '.pack', '.rev', '.keep'))
    table_count = len(tables.read_bytes().splitlines()) if tables.exists() else 0
    return (loose, indexes, files, refs, table_count, len(list(tables.parent.glob('*.ref'))),
            [(repo.dot / path).exists() for path in ('gc.pid', 'packed-refs', 'info/refs', 'objects/info/packs',
                                                    'objects/info/commit-graph', 'objects/pack/multi-pack-index')])


def execute(repo, trace, command, target=None, error=None):
    log, hit = repo.base / 'io.log', repo.base / 'hit'
    log.write_bytes(b'')
    env = dict(repo.env, **trace, OV_IO_LOG=str(log), OV_IO_UNLINK='1', OV_IO_CREATE='1')
    if target:
        op, nth, path, pattern = target
        env.update(OV_IO_OP=op, OV_IO_NTH=str(nth), OV_IO_LEAF=pattern, OV_IO_HIT=str(hit))
        if error == 'SIGKILL':
            env['OV_IO_KILL'] = '1'
        else:
            env['OV_IO_ERR'] = str(getattr(errno, error))
    p = subprocess.run(argv(FORI, command), env=env, cwd=repo.root, capture_output=True, timeout=20)
    events = list(sites(log, repo.root))
    if target:
        check(hit.is_dir() and len(events) >= nth and events[nth-1] == (op, nth, path),
              ('missed or shifted injection', op, nth, path, events[nth-1:nth]))
        hit.rmdir()
        check(p.returncode == -signal.SIGKILL if error == 'SIGKILL' else p.returncode in (0, 1, 128, 255),
              (target, error, p.returncode, p.stderr[:200]))
        return
    check(not p.returncode, ('baseline', command, p.returncode, p.stderr[:240]))
    raw = log.read_bytes()
    counts = Counter()
    targets = []
    for i, (op, _, path) in enumerate(events):
        # Count repeated operations per destination, not in readdir order.
        name = os.fsdecode(raw[i*1024:(i+1)*1024].rstrip(b'\0')).split(' ', 1)[1]
        pattern = re.sub(r'tmp_fori_\d+_\d+', 'tmp_fori_*', name)
        pattern = re.sub(r'(0x[0-9a-f]+-0x[0-9a-f]+-)[0-9a-f]{8}(?=\.ref)', r'\1????????', pattern)
        counts[op, pattern] += 1
        targets.append((op, counts[op, pattern], path, pattern))
    return targets


def check_auto(repo, trace):
    # Check the probe against an actual read before asserting no index opens.
    hit = repo.base / 'opened'
    env = dict(repo.env, **trace, OV_OP='open', OV_PATH='.idx', OV_HIT=str(hit), OV_GO=str(repo.root))
    for cmd, opened in [('cat-file -e HEAD', True), ('-c gc.auto=6700 -c gc.autoPackLimit=1 gc --auto', False)]:
        p = subprocess.run(argv(FORI, cmd), env=env, cwd=repo.root, capture_output=True, timeout=20)
        check(not p.returncode and hit.exists() == opened, (cmd, 'index open', hit.exists(), p.stderr[:120]))
        if opened:
            hit.rmdir()


def replay(base, trace, args):
    algo, refs = args.kind.split('-')
    r = Repo(base, FORI, trace, refs == 'reftable', algorithm=algo)
    for key, value in [('core.fsync', 'all'), ('pack.threads', '1'), ('gc.reflogExpire', 'never'),
                       ('gc.reflogExpireUnreachable', 'never')]:
        r.git(f'config {key} {value}')
    r.git('repack -ad')
    if args.command == 'gc':
        check_auto(r, trace)
    r.commit('three')
    # Leave a real second table for the explicit compaction under test.
    r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION'] = '0'
    r.git('branch witness HEAD^')
    del r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION']
    oid = r.oid('HEAD:one')
    loose = r.dot / 'objects' / oid[:2] / oid[2:]
    loose.parent.mkdir(exist_ok=True)
    loose.write_bytes(zlib.compress(b'blob 4\0one\n'))
    names = r.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    expected = receipts(r, GIT, names)
    check(expected[1] and expected[2] and b' missing\n' not in expected[3], 'incomplete initial receipts')
    verify(r, names, expected)
    saved = base / 'saved'
    shutil.copytree(r.root, saved)
    command = COMMANDS[args.command]
    targets = execute(r, trace, command)
    verify(r, names, expected)
    done = [result(r)]
    # The second loose-objects pass also cleans duplicates packed by the first.
    if args.command == 'maintenance':
        check(not r.run(command, exe=FORI).returncode, 'clean repeat refused')
        done.append(result(r))
        verify(r, names, expected)
    ops = {op for op, *_ in targets}
    check('unlink' in ops and (args.command == 'prune' or 'write' in ops), ('missing mutation coverage', ops))
    if args.command == 'prune':
        check(not loose.exists(), 'no duplicate pruned')
    print('baseline', args.kind, command, sorted(ops), flush=True)
    deadline = time.monotonic() + 480
    failures = []
    selected = []
    for number, target in enumerate(targets, 1):
        if args.site and number not in args.site:
            continue
        selected.append(number)
        print('site', number, *target[:3], flush=True)
        if args.list:
            continue
        for error in ERRORS:
            check(time.monotonic() < deadline, 'replay budget exceeded')
            shutil.rmtree(r.root)
            shutil.copytree(saved, r.root)
            execute(r, trace, command, target, error)
            verify(r, names, expected)
            retry = r.run(command, exe=FORI)
            verify(r, names, expected)
            locks = [str(p.relative_to(r.dot)) for p in r.dot.rglob('*.lock')]
            actual = result(r)
            if retry.returncode or locks or actual not in done:
                failures.append((number, error))
                labels = ('loose', 'indexes', 'pack files', 'refs', 'stack', 'table files', 'metadata')
                changed = [key for key, a, b in zip(labels, actual, done[0], strict=True) if a != b]
                extra = sorted(set(actual[2]) - set(done[0][2]))
                print('INCOMPLETE', number, error, 'retry', retry.returncode, locks, changed, extra,
                      retry.stderr[:180], flush=True)
            r.git('fsck --full --strict --no-dangling')
    check(selected and (not args.site or set(selected) == set(args.site)), ('missing requested site', args.site))
    if not args.list:
        print('both clients read every receipt before and after retry', ERRORS, selected, flush=True)
        check(not failures, ('identical retry incomplete', failures))
        print('PASS', args.kind, command, 'identical retries', selected)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-files', 'sha1-reftable', 'sha256-files', 'sha256-reftable'])
    parser.add_argument('--command', required=True, choices=COMMANDS)
    parser.add_argument('--site', type=int, action='append')
    parser.add_argument('--list', action='store_true')
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        base = Path(tmp).resolve()
        trace = build_trace(base, io_errors=True)
        require_dynamic(FORI, trace, base)
        replay(base, trace, args)
