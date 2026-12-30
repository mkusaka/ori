"""Correlate a recursive fetch's discarded child lock with the actual injected close."""
from pathlib import Path
import re
import subprocess
import tempfile

LOCK = '.git/modules/sub/refs/remotes/origin/HEAD.lock'
TARGET = b'refs/remotes/origin/main'
# Git's child gitdir ends in '/.'. The kernel descriptor path does not.
CHILD_LOCK = '.git/modules/sub/./refs/remotes/origin/HEAD.lock'


def selected(writer, op, path):
    return writer == 'module-fetch' and op == 'close' and path.removesuffix(' (deleted)') == LOCK


def counterpart(candidate, upstream):
    # Both traces must describe one attempt, not a failed update followed by another reservation.
    def attempt(events, path):
        sites = [s for s in events if s[2].removesuffix(' (deleted)') == LOCK]
        if len(sites) != 1 or sites[0][::2] != ('close', path):
            raise RuntimeError(('ambiguous child guard sites', sites))
        return sites[0]
    attempt(candidate, LOCK + ' (deleted)')
    return attempt(upstream, LOCK)


def symref(r):
    target = r.git('-C sub symbolic-ref --no-recurse refs/remotes/origin/HEAD')
    if target != TARGET:
        raise RuntimeError(('unexpected child origin/HEAD', target))
    return target


def receipts(r, original, phase, result):
    if symref(r) != original:
        raise RuntimeError('changed child symbolic target')
    if result.returncode:
        print('module-fetch guard', phase, original.decode(), 'status', result.returncode, flush=True)
        return
    if r.git('-C sub rev-parse FETCH_HEAD') != r.fetched:
        raise RuntimeError('missing child fetch receipt')
    print('module-fetch guard', phase, original.decode(), 'FETCH_HEAD', r.fetched.decode(), flush=True)


# Use the kernel trace independently of the interposer. A filtered close trace
# contains neither the original open flags nor writes on that descriptor.
def run(args, data, root, env, hit, *, live):
    with tempfile.TemporaryDirectory() as td:
        prefix = Path(td)/'fd'
        calls = ('open,openat,openat2,creat,write,writev,pwrite64,pwritev,pwritev2,close,close_range,'
                 'unlink,unlinkat,mkdir,mkdirat,dup,dup2,dup3,fcntl,ftruncate,copy_file_range,sendfile,splice,mmap')
        # Do not inject into strace itself. The marker is made by the wrapper
        # immediately before it calls the real close and returns the delayed error.
        child = env.copy()
        command = ['strace', '-ff', '-y', '-s', '512', '-o', str(prefix), '-e', 'trace=' + calls,
                   '-E', 'LD_PRELOAD=' + child.pop('LD_PRELOAD'), '--', *args]
        result = subprocess.run(command, input=data, cwd=root, env=child, capture_output=True, timeout=60)
        def lines(path):
            with path.open(errors='replace') as stream:
                for line in stream:
                    yield line.rstrip('\n')

        streams = {path.suffix: lines(path) for path in prefix.parent.glob('fd.*')}
        try:
            evidence(streams, str(root/LOCK), str(hit), live=live, report=True)
        except RuntimeError as exc:
            raise RuntimeError(('child lock trace', str(exc), result.returncode, result.stderr[:160])) from exc
        return result


def evidence(streams, lock, hit, *, live=False, report=False):
    opened = re.compile(r'open(?:at2?)?\(.*?\b(O_\w+(?:\|O_\w+)*)[,}].*\)\s+= (\d+)<' + re.escape(lock) + '>')
    # Never normalize arbitrary paths or infer unlink from a successful close.
    dotted = lock.removesuffix(LOCK) + CHILD_LOCK
    at = r'AT_FDCWD(?:<[^>]+>)?, '
    source = re.compile(r'(?:open\(|openat2?\(' + at + r')"([^"]+)", ')
    unlinked = re.compile(r'(?:unlink\("([^"]+)"|unlinkat\(' + at + r'"([^"]+)", 0)\)\s+= (.*)$')
    parent, name = lock.rsplit('/', 1)
    relative = re.compile(r'unlinkat\(\d+<' + re.escape(parent) + '>, "' + re.escape(name) + r'", 0\)\s+= 0$')
    marker = re.compile(r'(?:mkdir\(|mkdirat\(' + at + r')"' + re.escape(hit) + r'", 0700\)\s+= 0$')
    target = re.compile(r'(\d+)<' + re.escape(lock) + r'(?: \(deleted\))?>')
    # strace 6.8 prints the deletion flag after the closing angle bracket.
    suffix = '>' if live else r'(?: \(deleted\)>|>\(deleted\))'
    closed = re.compile(r'close\(\d+<' + re.escape(lock) + suffix + r'\)\s+= 0')
    owner = fd = flags = None
    spelling = lock
    order = []
    writes = total = 0
    for tid, lines in streams.items():
        for line in lines:
            if match := opened.fullmatch(line):
                if owner is not None:
                    raise RuntimeError('reopened child lock')
                flags, fd = match.groups()
                if live:
                    raw = source.match(line)
                    if not raw or raw[1] not in (lock, dotted):
                        raise RuntimeError(('unexpected child lock open path', line))
                    spelling = raw[1]
                owner = tid
                order.append('open')
            elif (remove := unlinked.fullmatch(line)) and (remove[1] or remove[2]) in (lock, dotted):
                if (remove[1] or remove[2]) != spelling or remove[3] != '0':
                    raise RuntimeError(('unexpected child lock unlink', line))
                order.append('unlink')
            elif relative.fullmatch(line):
                if live:
                    raise RuntimeError(('unexpected relative child lock unlink', line))
                order.append('unlink')
            elif marker.fullmatch(line):
                order.append('hit')
            elif tid == owner and 'close' not in order and (line.startswith('close_range(') or re.match(
                    r'(?:close|p?write\w*|dup\w*|fcntl|ftruncate)\(' + fd + r'[,)]', line)):
                raise RuntimeError('lost descriptor identity while tracking child lock')
            elif match := target.search(line):
                op = line.partition('(')[0]
                if report and op == 'close':
                    print('module-fetch kernel close', 'tid', tid, line, flush=True)
                if tid != owner or match[1] != fd or 'close' in order:
                    raise RuntimeError('different or reused child lock descriptor')
                if op == 'close':
                    if not closed.fullmatch(line):
                        raise RuntimeError(('unexpected child lock close', line))
                    order.append('close')
                elif op in ('write', 'writev', 'pwrite64', 'pwritev', 'pwritev2'):
                    length = re.search(r'\)\s+= (\d+)$', line)
                    if not length:
                        raise RuntimeError('incomplete child lock write')
                    writes += 1
                    total += int(length[1])
                elif op != 'fcntl' or 'F_DUPFD' in line:
                    raise RuntimeError(('unexpected child lock operation', op))
            else:
                continue
            if tid != owner:
                raise RuntimeError('child lock events crossed trace streams')
    if report:
        if live:
            print('module-fetch kernel open spelling', 'child-dot' if spelling == dotted else 'canonical', flush=True)
        print('module-fetch kernel guard', 'tid', owner, 'fd', fd, 'flags', flags,
              'writes', writes, 'bytes', total, 'order', order, flush=True)
    # Git's delete_tempfile closes first; native Drop unlinks before closing the empty guard.
    expected = ['open', 'hit', 'close', 'unlink'] if live else ['open', 'unlink', 'hit', 'close']
    if order != expected or writes:
        raise RuntimeError(('not an unwritten discarded child lock', order, expected))
    bits = set(flags.split('|'))
    if not {'O_CREAT', 'O_EXCL'} <= bits or not bits.intersection(('O_WRONLY', 'O_RDWR')):
        raise RuntimeError('not an exclusive writable child lock')


def controls():
    lock = 'repo/' + LOCK
    start = f'openat(AT_FDCWD, "{lock}", O_WRONLY|O_CREAT|O_EXCL|O_CLOEXEC, 0666) = 7<{lock}>'
    remove = f'unlink("{lock}") = 0'
    mark = 'mkdir("hit", 0700) = 0'
    end = f'close(7<{lock} (deleted)>) = 0'
    live = f'close(7<{lock}>) = 0'
    evidence({1: [start, mark, live, remove]}, lock, 'hit', live=True)
    dotted = 'repo/' + CHILD_LOCK
    child = start.replace(lock, dotted, 1)
    discard = f'unlink("{dotted}") = 0'
    evidence({1: [child, mark, live, discard]}, lock, 'hit', live=True)
    evidence({1: [child.replace('openat(AT_FDCWD, ', 'open('), mark, live,
                  f'unlinkat(AT_FDCWD<repo>, "{dotted}", 0) = 0']}, lock, 'hit', live=True)
    try:
        evidence({1: [child, mark, live], 2: [discard]}, lock, 'hit', live=True)
    except RuntimeError:
        print('PASS child lock spelling controls: matching dotted paths, foreign unlink rejected')
    else:
        raise RuntimeError('accepted foreign child unlink')
    for bad in ([child, mark, live, remove], [start, mark, live, discard], [child, mark, live, discard, discard],
                [child, mark, live, discard.replace(' = 0', ' = -1 EIO')], [child, discard, mark, live],
                [child, mark, live, discard.replace(' = 0', ' = -1 EIO'), discard],
                [child, mark, live, f'unlinkat(9<{lock.rsplit("/", 1)[0]}>, "HEAD.lock", 0) = 0'],
                [child, mark, live.replace('7<', '8<'), discard], [child, mark, live, child, discard],
                [child.replace('/./', '/../sub/'), mark, live, discard.replace('/./', '/../sub/')],
                [child.replace('repo/', 'other/', 1), mark, live, discard],
                [start, mark, live], [start, mark, end, remove], [start, remove, mark, live],
                [start, f'write(7<{lock}>, "x", 1) = 1', mark, live, remove], [start, live, mark, remove]):
        try:
            evidence({1: bad}, lock, 'hit', live=True)
        except RuntimeError:
            continue
        raise RuntimeError('accepted ambiguous close-before-unlink history')
    native = ('close', 28, LOCK+' (deleted)')
    peer = ('close', 14, LOCK)
    assert counterpart([native], [peer]) == peer
    for bad in ([], [native], [peer, peer], [('write', 3, LOCK), peer]):
        try:
            counterpart([native], bad)
        except RuntimeError:
            continue
        raise RuntimeError('accepted ambiguous guard counterpart')
    valid = [start, remove, mark, end]
    evidence({1: valid}, lock, 'hit')
    pinned = f'unlinkat(9<{lock.rsplit("/", 1)[0]}>, "HEAD.lock", 0) = 0'
    evidence({1: [start, pinned, mark, end]}, lock, 'hit')
    outside = f'close(7<{lock}>(deleted)) = 0'
    evidence({1: [start, pinned, mark, outside, 'fcntl(7, F_GETFD) = -1 EBADF']}, lock, 'hit')
    for bad in ([start, remove, mark, outside.replace(' = 0', ' = -1 EIO')],
                [start, remove, mark, outside.replace('7<', '8<')],
                [start, remove, mark, outside.replace('>(deleted)', '> (deleted)')],
                [start, remove, mark, outside.replace('>(deleted)', ' (deleted)>(deleted)')],
                [start, remove, mark, outside, outside],
                [start, remove, f'write(7<{lock}>(deleted), "x", 1) = 1', mark, outside],
                [start, mark, remove, outside],
                [start, pinned.replace('origin>', 'other>'), mark, end],
                [start, f'write(7<{lock}>, "a", 1) = 1', *valid[1:]],
                [start, f'close(7<{lock}>) = 0', *valid], [start, *valid],
                [start, 'close(7) = 0', *valid[1:]], [start, 'write(7, "a", 1) = 1', *valid[1:]],
                [start.replace('|O_EXCL', ''), *valid[1:]], [start, mark, remove, end],
                [start, remove, end], [*valid[:-1], end.replace('7<', '8<')],
                [*valid[:-1], end.replace(' (deleted)', '')]):
        try:
            evidence({1: bad}, lock, 'hit')
        except RuntimeError:
            continue
        raise RuntimeError('accepted ambiguous child descriptor history')
    try:
        evidence({1: valid[:-1], 2: [end]}, lock, 'hit')
    except RuntimeError:
        print('PASS child lock trace controls: both deleted forms; writes, reuse, wrong process and shifted close rejected')
    else:
        raise RuntimeError('accepted another process closing the child lock')
