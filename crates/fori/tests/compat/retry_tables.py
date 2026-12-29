"""Physical retry expectations for interrupted reftable writers."""
import shutil
import tempfile
from pathlib import Path
from types import SimpleNamespace

import writers

ROOT = 'repo/.git/reftable/'
LIST = ROOT + 'tables.list'
LOGS = (b'HEAD', b'refs/heads/keep-tip', b'refs/heads/main')


def members(image):
    return {k: v for k, v in image.items() if k == LIST or (k.startswith(ROOT) and k.endswith('.ref'))}


def parts(image):
    names = image[LIST][1].decode().splitlines()
    return [image[ROOT + name][1] for name in names]


def assemble(clean, tables):
    mode, names = clean[LIST]
    permissions = clean[ROOT + names.decode().splitlines()[0]][0]
    stack = {}
    for table in tables:
        start, end = table['range']
        name = f'0x{start:012x}-0x{end:012x}-SALT.ref'
        stack[ROOT + name] = permissions, table
    stack[LIST] = mode, b''.join(k[len(ROOT):].encode() + b'\n' for k in stack)
    return stack


def bisect(clean, ranges, split):
    # First transaction sets BISECT_HEAD to HEAD. Reset consumes one more
    # update before replaying all five transactions, including the final HEAD.
    table = parts(clean)[0]
    refs = clean['references']
    good, = (name for name in refs if name.startswith(b'refs/bisect/good-'))
    head, bad = b'BISECT_HEAD', b'refs/bisect/bad'
    updates = (head, bad, good, b'BISECT_EXPECTED_REV', head)
    if (ranges[0][0] != 1 or not 6 <= ranges[-1][1] <= 10 or refs[bad][1] != refs[b'HEAD'][1]
            or good != b'refs/bisect/good-' + refs[good][1] or refs[head] != refs[b'BISECT_EXPECTED_REV']):
        raise RuntimeError('unexpected bisect transaction sequence')
    header = {k: table[k] for k in ('version', 'width')}
    base = {key: value for key, value in table.items() if isinstance(key, tuple) and key[1] not in updates}
    for key, value in base.items():
        if key[0] == 'log' and (not value or not int(value[0] + value[1], 16)):
            raise RuntimeError('unexpected bisect tombstone or empty log')
        if key[0] == 'ref' and (not value[1] or value[0] >= 5):
            raise RuntimeError('unexpected bisect base ref')

    def layer(start, end, shift=0):
        part = header | {'range': (start, end)}
        if start == 1:
            part.update(base)
        for n, name in enumerate(updates, 6 + shift):
            if start <= n <= end:
                oid = refs[bad if n == 6 + shift else name][1]
                part['ref', name] = n - start, 1, (oid.decode(),)
        return part

    def complete(shift, separate):
        # Depending on pre-reset compaction, Git may keep the final pair separate.
        if separate:
            return [layer(1, 8 + shift, shift), layer(9 + shift, 10 + shift, shift)]
        return [layer(1, 10 + shift, shift)]

    if assemble(clean, complete(0, len(parts(clean)) == 2)) != members(clean):
        raise RuntimeError('unexpected clean bisect stack')
    return [layer(*bounds) for bounds in ranges], complete(ranges[-1][1] - 5 + 1, split)


def gc(clean, ranges):
    # Expiry skips zero/zero existence markers and writes a new one for each
    # empty log. Only actual log entries get deletion records. Compaction
    # terminates marker messages with LF and removes bottom-level deletions.
    base, expiry = parts(clean)
    end = ranges[-1][1]
    if base['range'] != (1, 4) or expiry['range'] != (5, 7) or ranges[0] != (1, 4) or not 5 <= end <= 7:
        raise RuntimeError('unexpected GC transaction sequence')
    header = {k: base[k] for k in ('version', 'width')}
    zero = '0' * (2 * header['width'])
    marker = (zero, zero, b'', b'', 0, 0, b'\n')
    live = {k: v for k, v in base.items() if isinstance(k, tuple) and k[0] == 'log'}
    if set(k[1] for k in live) != set(LOGS) or any(not v or v[:2] == (zero, zero) for v in live.values()):
        raise RuntimeError('unexpected pre-expiry log records')
    tombstones = dict.fromkeys(live)
    markers = {('log', name, n): marker for n, name in enumerate(LOGS, 5)}
    if expiry != header | {'range': (5, 7)} | tombstones | markers:
        raise RuntimeError('incorrect GC markers or tombstones')
    before = [base]
    bottom = base | {'range': (1, end)}
    for start, last in ranges[1:]:
        part = header | {'range': (start, last)}
        for n in range(start, last + 1):
            name = LOGS[n - 5]
            for key in live:
                if key[1] == name:
                    part[key] = None
                    del bottom[key]
                    del tombstones[key]
            key = 'log', name, n
            part[key] = marker if start != last else (*marker[:-1], b'')
            bottom[key] = marker
        before.append(part)
    next_markers = {('log', name, n): marker for n, name in enumerate(LOGS, end + 1)}
    if end == 7:
        return before, [bottom | next_markers | {'range': (1, 10)}]
    return before, [bottom, header | {'range': (end + 1, end + 3)} | tombstones | next_markers]


def expected(clean, interrupted, writer, oracle):
    ranges = [t['range'] for t in parts(interrupted)]
    if any(start > end or (i and ranges[i-1][1] + 1 != start) for i, (start, end) in enumerate(ranges)):
        raise RuntimeError('noncontiguous interrupted stack')
    if writer == 'bisect-start':
        before, retry = bisect(clean, ranges, len(parts(oracle)) == 2)
    elif writer == 'gc-full':
        before, retry = gc(clean, ranges)
    else:
        raise RuntimeError('unexpected retry fixture')
    if assemble(clean, before) != members(interrupted):
        raise RuntimeError('unexpected interrupted table records')
    return assemble(clean, retry)


def before_compaction(clean, writer, old, new):
    # The last two transactions set ORIG_HEAD and advance main. Compaction
    # folds both into the existing stack and shadows the original main ref.
    table, = parts(clean)
    end = 7 if writer == 'pull' else 10
    message = b'pull --ff-only origin main: Fast-forward\n' if writer == 'pull' else b'reset: moving to topic\n'
    main, orig = ('ref', b'refs/heads/main'), ('ref', b'ORIG_HEAD')
    if (table['range'] != (1, end) or table[main] != (end - 1, 1, (new,))
            or table[orig] != (end - 2, 1, (old,)) or table['log', main[1], 3][1] != old):
        raise RuntimeError('unexpected compacted HEAD transaction')
    base = table | {'range': (1, end - 2), main: (2, 1, (old,))}
    head = {key: table[key] for key in ('version', 'width')}
    previous = head | {'range': (end - 1, end - 1), orig: (0, *base.pop(orig)[1:])}
    moved = head | {'range': (end, end), main: (0, 1, (new,))}
    for name in (b'HEAD', main[1]):
        key = 'log', name, end
        entry = base.pop(key)
        if entry[:2] != (old, new) or entry[-1] != message:
            raise RuntimeError('incorrect committed HEAD log')
        moved[key] = entry
    return assemble(clean, [base, previous, moved])


def maintenance(r, writer, clean, algorithm, old, new):
    writers.check_listed_tables(r)
    before = writers.retry_state(r, algorithm)
    expected = before_compaction(clean, writer, old, new)
    compacted = members(clean)
    if before != {k: v for k, v in clean.items() if k not in compacted} | expected:
        raise RuntimeError('late HEAD error changed more than pending compaction')
    # Test maintenance on a copy, retaining the independent command retry check.
    with tempfile.TemporaryDirectory() as td:
        base = Path(td).resolve()
        copy = shutil.copytree(r.root, base/'repo', symlinks=True)
        peer = SimpleNamespace(base=base, dot=copy/'.git')
        writers.check_listed_tables(peer)
        initial = writers.retry_state(r, algorithm, base)
        if members(initial) != expected or initial['references'] != before['references']:
            raise RuntimeError('changed HEAD stack in maintenance copy')
        r.git('pack-refs --auto', cwd=copy)
        writers.check_locks(peer)
        writers.check_listed_tables(peer)
        r.git('fsck --full --strict', cwd=copy)
        after = writers.retry_state(r, algorithm, base)
        if after != {k: v for k, v in initial.items() if k not in expected} | compacted:
            raise RuntimeError('maintenance did not restore just the compacted stack')
    print('verified committed HEAD and maintenance-only recovery', writer, old, new, flush=True)


def paired(r, writer, cmd, clean, algorithm):
    writers.check_listed_tables(r)
    interrupted = writers.retry_state(r, algorithm)
    end = parts(interrupted)[-1]['range'][1]
    if end <= (5 if writer == 'bisect-start' else 4):
        return None
    if writer == 'bisect-start':
        for key in interrupted.keys() | clean.keys():
            if key != 'references' and not key.startswith((ROOT, 'repo/.git/BISECT_')) and interrupted.get(key) != clean.get(key):
                raise RuntimeError(('bisect changed unrelated state before retry', key))
    with tempfile.TemporaryDirectory() as td:
        base = Path(td).resolve()
        copy = shutil.copytree(r.root, base/'repo', symlinks=True)
        peer = SimpleNamespace(base=base, dot=copy/'.git')
        writers.check_listed_tables(peer)
        for path in (r.dot/'reftable').iterdir():
            other = peer.dot/'reftable'/path.name
            if path.is_file() and (path.read_bytes() != other.read_bytes() or path.stat().st_mode != other.stat().st_mode):
                raise RuntimeError('copied interrupted stack changed')
        r.git(cmd, cwd=copy)
        writers.check_locks(peer)
        writers.check_listed_tables(peer)
        r.git('fsck --full --strict', cwd=copy)
        oracle = writers.retry_state(r, algorithm, base)
        retry = expected(clean, interrupted, writer, oracle)
        if members(oracle) != retry or oracle['references'] != clean['references']:
            raise RuntimeError('Git retry did not publish the predicted stack')
        logs = r.git('reflog show --all --format=%gD:%H:%gs', cwd=copy)
        if writer == 'gc-full' and logs:
            raise RuntimeError('expired Git logs still visible')
    return retry, logs


def verify(r, writer, clean, actual, pair):
    retry, logs = pair
    if members(actual) != retry or r.git('reflog show --all --format=%gD:%H:%gs') != logs:
        raise RuntimeError('retry differs from the same-state Git stack or visible logs')
    # Keep every non-table field from the uninterrupted native run, including
    # the original index stat image, not the one from the copied checkout.
    original = members(clean)
    predicted = {k: v for k, v in clean.items() if k not in original} | retry
    if actual != predicted:
        raise RuntimeError(('retry changed unrelated state', sorted(k for k in predicted.keys() | actual.keys()
                                                                  if predicted.get(k) != actual.get(k))))
    print('verified same-state Git retry and clean non-table image', writer, parts(actual)[-1]['range'], flush=True)
