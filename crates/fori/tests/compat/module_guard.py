"""Correlate a recursive fetch's deleted child lock with the actual injected close."""
from pathlib import Path
import re
import subprocess
import tempfile

LOCK = '.git/modules/sub/refs/remotes/origin/HEAD.lock'
TARGET = b'refs/remotes/origin/main'


def selected(writer, op, path):
    return writer == 'module-fetch' and op == 'close' and path.removesuffix(' (deleted)') == LOCK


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
def run(args, data, root, env, hit):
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
            evidence(streams, str(root/LOCK), str(hit), report=True)
        except RuntimeError as exc:
            raise RuntimeError(('child lock trace', str(exc), result.returncode, result.stderr[:160])) from exc
        return result


def evidence(streams, lock, hit, *, report=False):
    opened = re.compile(r'open(?:at2?)?\(.*?\b(O_\w+(?:\|O_\w+)*)[,}].*\)\s+= (\d+)<' + re.escape(lock) + '>')
    cwd = r'(?:AT_FDCWD(?:<[^>]+>)?, )?'
    unlinked = re.compile(r'unlink(?:at)?\(' + cwd + '"' + re.escape(lock) + r'"(?:, 0)?\)\s+= 0$')
    parent, name = lock.rsplit('/', 1)
    relative = re.compile(r'unlinkat\(\d+<' + re.escape(parent) + '>, "' + re.escape(name) + r'", 0\)\s+= 0$')
    marker = re.compile(r'mkdir(?:at)?\(' + cwd + '"' + re.escape(hit) + r'", 0700\)\s+= 0$')
    target = re.compile(r'(\d+)<' + re.escape(lock) + r'(?: \(deleted\))?>')
    # strace 6.8 prints the deletion flag after the closing angle bracket.
    closed = re.compile(r'close\(\d+<' + re.escape(lock) + r'(?: \(deleted\)>|>\(deleted\))\)\s+= 0')
    owner = fd = flags = None
    order = []
    writes = total = 0
    for tid, lines in streams.items():
        for line in lines:
            if match := opened.fullmatch(line):
                if owner is not None:
                    raise RuntimeError('reopened child lock')
                flags, fd = match.groups()
                owner = tid
                order.append('open')
            elif unlinked.fullmatch(line) or relative.fullmatch(line):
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
                        raise RuntimeError(('expected successful close of deleted child lock', line))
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
        print('module-fetch kernel guard', 'tid', owner, 'fd', fd, 'flags', flags,
              'writes', writes, 'bytes', total, 'order', order, flush=True)
    if order != ['open', 'unlink', 'hit', 'close'] or writes:
        raise RuntimeError('not an unwritten child lock discarded before close')
    bits = set(flags.split('|'))
    if not {'O_CREAT', 'O_EXCL'} <= bits or not bits.intersection(('O_WRONLY', 'O_RDWR')):
        raise RuntimeError('not an exclusive writable child lock')


def controls():
    lock = 'repo/' + LOCK
    start = f'openat(AT_FDCWD, "{lock}", O_WRONLY|O_CREAT|O_EXCL|O_CLOEXEC, 0666) = 7<{lock}>'
    remove = f'unlink("{lock}") = 0'
    mark = 'mkdir("hit", 0700) = 0'
    end = f'close(7<{lock} (deleted)>) = 0'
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
