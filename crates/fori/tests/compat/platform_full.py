#!/usr/bin/env python3
"""Linux: replay each repository write with one syscall error, then read with Git."""
import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import re
import sys
import tempfile

from run import Repo, binary
from scenarios import incoming, seed


WRITES = 'write,writev,pwrite64,pwritev,pwritev2,fsync,fdatasync'
TRACE = WRITES + ',rename,renameat,renameat2,link,linkat'
COMMANDS = {
    'index': ('update-index', '--chmod=+x', 'a'),
    'config': ('config', 'test.setting', 'new'),
    'add': ('add', 'a'),
    'commit': ('commit', '-qm', 'second'),
    'refs': ('update-ref', 'refs/heads/next', 'HEAD'),
    'index-pack': ('index-pack', '--stdin'),
    'repack': ('repack', '-adn'),
}
# Exit successfully without publishing config after a failed write. The
# control must be rejected by the same postcondition as the real writers.
IGNORE = '''import os
fd = os.open('.git/config.lock', os.O_EXCL | os.O_WRONLY | os.O_CREAT, 0o600)
try:
    os.write(fd, open('.git/config', 'rb').read() + b'[test]\\nsetting = new\\n')
except OSError:
    os.unlink('.git/config.lock')
else:
    os.replace('.git/config.lock', '.git/config')
os.close(fd)
'''


class FalseSuccess(Exception):
    pass


def sites(trace, root):
    # strace counts *all* invocations of each syscall, even failed attempts
    # and writes to stdout. Only target file descriptors inside the fixture.
    counts = Counter()
    for line in trace.splitlines():
        match = re.match(r'(\w+)\(', line)
        if not match:
            continue
        name = match[1]
        counts[name] += 1
        if name in WRITES.split(',') and not re.match(r'\w+\(\d+<' + re.escape(str(root)) + '/', line):
            continue
        yield name, counts[name], line


def snapshot(r):
    git = r.root/'.git'
    locks = list(git.rglob('*.lock'))
    if locks:
        raise RuntimeError(('stale lock', locks))
    return dict(config=(git/'config').read_bytes(),
                refs=r.setup('for-each-ref', '--format=%(refname) %(objectname)'),
                head=r.setup('symbolic-ref', 'HEAD'),
                logs=r.setup('reflog', 'show', '--all', '--format=%gD %H %gs'),
                index=r.setup('ls-files', '--stage', '-z'),
                files=tuple((r.root/name).read_bytes() for name in ('a', 'keep')))


def verify(r, op, old, expected, code, ids):
    new = snapshot(r)
    r.setup('fsck', '--strict', '--full')
    for key, value in new.items():
        if value not in (old[key], expected[key]):
            raise RuntimeError(('unexpected state', key, value, old[key], expected[key]))
    if code < 0 or code >= 129:
        raise RuntimeError(('crash or usage error', code))
    if code:
        return
    if new != expected:
        raise FalseSuccess(('incomplete success', [k for k in new if new[k] != expected[k]]))
    if op in ('index-pack', 'repack'):
        indexes = list((r.root/'.git/objects/pack').glob('*.idx'))
        if not indexes:
            raise FalseSuccess('missing pack index')
        packed = {line.split()[0] for idx in indexes for line in
                  r.setup('verify-pack', '-v', str(idx)).splitlines() if line}
        if not set(ids) <= packed:
            raise FalseSuccess(('unpacked objects', set(ids) - packed))
        if op == 'repack' and any((r.root/'.git/objects'/oid[:2].decode()/oid[2:].decode()).exists()
                                  for oid in ids):
            raise FalseSuccess('repack left reachable loose objects')


def trial(git, fori, kind, op, expected=None, site=None, error=None, control=False, reference=False):
    with tempfile.TemporaryDirectory() as temp:
        base = Path(temp).resolve()
        r = Repo(base, git, kind)
        seed(r)
        r.setup('config', 'core.fsync', 'all')
        r.setup('branch', 'anchor')
        r.write('keep', b'already staged\n')
        r.setup('add', 'keep')
        r.write('a', b'modified\n' * 1000)
        data, ids = b'', []
        if op == 'index-pack':
            data, incoming_ids = incoming(r)
            ids = [s.encode() for s in incoming_ids]
        elif op == 'repack':
            ids = r.setup('rev-list', '--objects', '--no-object-names', '--all').splitlines()
        old = snapshot(r)
        if reference:
            r.setup(*COMMANDS[op], data=data)
            return snapshot(r)
        trace = base/'calls'
        args = ['-y', '-o', str(trace), '-e', 'trace='+TRACE]
        if site:
            args += ['-e', f'inject={site[0]}:error={error}:when={site[1]}']
        cmd = [sys.executable, '-S', '-c', IGNORE] if control else [fori, *COMMANDS[op]]
        code, out, err = r.call('strace', args + cmd, data)
        if (not site and code) or b'not supported by fori yet' in err:
            raise RuntimeError((kind, op, code, out, err))
        calls = list(sites(trace.read_text(errors='replace'), r.root))
        if not site:
            if not calls:
                raise RuntimeError(('no writes', kind, op))
            if control:
                expected = snapshot(r)
            if old == expected and op not in ('index-pack', 'repack'):
                raise RuntimeError(('no state change', kind, op))
        elif not any((name, nth) == site and '(INJECTED)' in line and error in line
                     for name, nth, line in calls):
            raise RuntimeError(('missed injection', kind, op, site, error, calls))
        verify(r, op, old, expected, code, ids)
        if site:
            print(kind, op, site, error, 'exit', code, out, err, flush=True)
        return expected, [(name, nth) for name, nth, _ in calls]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--upstream', required=True, type=binary)
    parser.add_argument('--fori', required=True, type=binary)
    parser.add_argument('--jobs', type=int, default=4)
    args = parser.parse_args()
    tools = args.upstream, args.fori
    control = (*tools, 'sha1-files', 'config')
    expected, (write,) = trial(*control, control=True)
    try:
        trial(*control, expected, write, 'ENOSPC', control=True)
    except FalseSuccess as exc:
        print('caught ignored ENOSPC:', exc, flush=True)
    else:
        raise RuntimeError('accepted an ignored write error')
    jobs = []
    for kind in ('sha1-files', 'sha256-reftable'):
        for op in COMMANDS:
            expected = trial(*tools, kind, op, reference=True)
            _, points = trial(*tools, kind, op, expected)
            print(kind, op, 'sites', points, flush=True)
            for site in points:
                for error in ('ENOSPC', 'EDQUOT', 'EIO', 'EINTR'):
                    jobs.append((*tools, kind, op, expected, site, error))
    failed = 0
    with ThreadPoolExecutor(args.jobs) as pool:
        trials = [(job, pool.submit(trial, *job)) for job in jobs]
        for job, future in trials:
            try:
                future.result()
            except Exception as exc:
                print('FAIL', *job[2:4], *job[-2:], repr(exc), flush=True)
                failed += 1
    print(len(jobs), 'injections;', failed, 'failed')
    return int(bool(failed))


if __name__ == '__main__':
    sys.exit(main())
