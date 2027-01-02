"""Physical retry expectations for interrupted reftable writers."""
from contextlib import ExitStack, contextmanager
import os
import re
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


def gc(clean, ranges, *, skipped=None):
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
    # A failed Git append does not consume an index. Later logs can still
    # expire, leaving a hole in the names, not in the update numbers.
    first_pass = LOGS
    if skipped is not None:
        if skipped not in LOGS[1:] or ranges != ((1, 4), (5, 6)):
            raise RuntimeError('unexpected skipped expiry')
        first_pass = tuple(name for name in LOGS if name != skipped)
    before = [base]
    bottom = base | {'range': (1, end)}
    for start, last in ranges[1:]:
        part = header | {'range': (start, last)}
        for n in range(start, last + 1):
            name = first_pass[n - 5]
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


FINAL = {'commit-amend': b'refs/heads/main', 'push': b'refs/remotes/origin/published',
         'import-checkpoint': b'refs/heads/imported', 'revert': b'REVERT_HEAD'}


def publication_site(writer, op, path):
    return (writer in FINAL and op in ('write', 'close', 'rename', 'link')
            and path.startswith('.git/reftable/'))


def split_publication(initial, clean, writer, old, new):
    # Derive both images from the untouched stack, not from the failed run.
    base, = parts(initial)
    start, last = base['range']
    if start != 1 or base['ref', b'refs/heads/main'][2] != (old,):
        raise RuntimeError('unexpected initial main transaction')
    name = FINAL[writer]
    ref = 'ref', name
    header = {key: base[key] for key in ('version', 'width')}
    n = last + 1
    if writer == 'revert':
        auto = 'ref', b'AUTO_MERGE'
        tree = (0, 1, (new,))
        first = header | {'range': (n, n), auto: tree}
        second = header | {'range': (n + 1, n + 1), ref: (0, 1, (old,))}
        combined = [base, header | {'range': (n, n + 1), auto: tree, ref: (1, 1, (old,))}]
        split = [base, first, second]
    else:
        table = parts(clean)[-1]
        amend = writer == 'commit-amend'
        previous = old if amend else '0' * len(old)
        message = {'commit-amend': b'commit (amend): amended\n', 'push': b'update by push\n',
                   'import-checkpoint': b'fast-import\n'}[writer]
        entry = table.get(('log', name, n))
        if not entry or entry[:2] != (previous, new) or entry[-1] != message:
            raise RuntimeError('wrong published reflog receipt')
        logs = {('log', name, n): entry}
        if amend:
            logs['log', b'HEAD', n] = entry
        combined = [base | {'range': (1, n), ref: (last, 1, (new,))} | logs]
        split = [base, header | {'range': (n, n), ref: (0, 1, (new,))} | logs]
        # A larger base can leave the new tracking table separate even on success.
        if writer == 'push' and len(parts(clean)) == 2:
            combined = split
    if assemble(initial, combined) != members(clean):
        raise RuntimeError('unexpected uninterrupted transaction or compaction')
    return assemble(initial, split)


def check_publication(r, writer, initial, clean, algorithm, result, site, events, full, tip, compacting, *, cleanup=False):
    writers.check_listed_tables(r)
    before = writers.retry_state(r, algorithm)
    name = FINAL[writer]
    target = before['references'].get(name)
    warnings = [line for line in result.stderr.splitlines() if line.startswith(b'warning: HEAD was updated to ')]
    committed = target != initial['references'].get(name)
    expected = []
    if cleanup and (writer != 'commit-amend' or not committed or compacting or before != clean or result.returncode):
        raise RuntimeError('expected completed amend before cleanup')
    if writer == 'commit-amend' and committed and not cleanup:
        expected = [f'warning: HEAD was updated to {r.published} (previously {tip}); do not retry'.encode()]
    tracking = writer == 'push' and compacting
    if (result.returncode == 0) != (tracking or cleanup) or warnings != expected:
        raise RuntimeError(('incorrect publication result', writer, result.returncode, result.stderr[:200]))
    if compacting and (not committed or before == clean):
        raise RuntimeError(('expected a published, uncompacted transaction', writer, site))
    if not committed:
        if writer == 'revert' and b'AUTO_MERGE' in before['references']:
            split = split_publication(initial, clean, writer, tip, r.oid('HEAD~^{tree}'))
            initial = assemble(initial, parts(split)[:-1])
        if members(before) != members(initial):
            raise RuntimeError('failed update changed the initial stack')
        return
    missing_marks = writer == 'import-checkpoint' and full
    status = 1 if writer == 'import-checkpoint' else 128
    if tracking or cleanup:
        status = 0
    if missing_marks:
        errors = [line for line in result.stderr.splitlines() if line.startswith(b'error: ')]
        writes = [e for e in events if e[0::2] == ('write', '../marks.lock')]
        if (len(errors) != 2 or not errors[1].startswith(b'error: cannot write marks ')
                or len(writes) != 1 or writes[0][1] <= site[1]):
            raise RuntimeError(('wrong transaction and marks failure', site, errors, writes))
    if result.returncode != status:
        raise RuntimeError(('unexpected late transaction error', result.returncode, result.stderr[:200]))
    if writer == 'import-checkpoint':
        new = clean['references'][name][1].decode()
        if clean['marks'][1] != f':1 {new}\n'.encode():
            raise RuntimeError('mark does not identify the imported commit')
    elif writer == 'revert':
        new = r.oid('HEAD~^{tree}')
        if r.git('ls-files -s -- two') or (r.root/'two').exists():
            raise RuntimeError('incomplete no-commit revert')
    elif writer == 'push':
        new = tip
        writers.check_peer(r, writer, tip, False)
    else:
        new = r.published
    split = split_publication(initial, clean, writer, tip, new)
    if writer in ('commit-amend', 'import-checkpoint'):
        names = (name, b'HEAD') if writer == 'commit-amend' else (name,)
        for ref in names:
            log = r.git(['reflog', '-2', '--format=%H', ref.decode()]).splitlines()
            if log != ([new.encode(), tip.encode()] if writer == 'commit-amend' else [new.encode()]):
                raise RuntimeError(('wrong first publication history', ref, log))
        print('first publication', writer, site, 'tip', new, 'previous', tip if writer == 'commit-amend' else 'absent',
              'ranges', [t['range'] for t in parts(before)], 'missing marks', missing_marks, flush=True)
    if before == clean:
        # fast-import runs another checkpoint at done, even if the explicit one failed.
        if writer == 'import-checkpoint' and any(path == site[2] for _, _, path in events[site[1]:]):
            print('verified final checkpoint after failed publication', site, flush=True)
            return
        if site[0] == 'close' and site[2] == '.git/reftable/tables.list.lock':
            print('verified complete publication at list guard failure', writer, site, flush=True)
            return
        raise RuntimeError(('unexpected complete image after publication failure', writer, site))
    if not compacting:
        raise RuntimeError(('unexpected pending compaction outside maintenance', writer, site))
    compaction_diagnostic(result, writer, site, status=status)
    required = clean.copy()
    if missing_marks:
        del required['marks']
    check_maintenance(r, writer, required, algorithm, before, split)
    print('verified exact published transaction and pending compaction', writer, site, flush=True)


def filter_schedule():
    # The first list publishes both generations. Only the rewrite is compacted.
    root = '.git/reftable/'
    manifest = root+'tables.list'
    lock = manifest+'.lock'
    tmp = root+'tmp'
    def table(low, high):
        return f'{root}0x{low:012x}-0x{high:012x}-#.ref'
    pair = ([('write', tmp)]*2 + [('write', lock)]*5 + [('close', lock), ('close', tmp),
            ('link', table(6, 6)), ('close', tmp), ('link', table(7, 7)), ('rename', manifest)])
    compact = ([('close', table(a, b)+'.lock') for a, b in ((6, 6), (5, 5), (1, 4))]
               + [('close', lock), ('write', tmp)] + [('write', lock)]*4
               + [('close', lock), ('close', tmp), ('link', table(1, 6)), ('rename', manifest)])
    counts = {}
    schedule = {}
    for phase, calls in (('rewrite', pair), ('compact', compact), ('guard', [('close', lock)])):
        for op, path in calls:
            counts[op] = counts.get(op, 0) + 1
            if op == 'close' and path != lock:
                counts[path] = counts.get(path, 0) + 1
                nth = counts[path]
            else:
                nth = counts[op]
            schedule[op, nth, path] = phase
    return schedule


def filter_phases(events):
    phases = filter_schedule()
    if events != list(phases):
        raise RuntimeError(('wrong paired filter publication', events))
    return phases


def filter_peer(site, full, phase):
    import errno
    import sys
    op, n, path, error = site
    if (phase not in ('compact', 'guard') or filter_schedule().get(site[:3]) != phase
            or error not in (errno.EIO, errno.ENOSPC) or (full and (op != 'write' or error != errno.ENOSPC))):
        raise RuntimeError(('unexpected published filter cut', site, full, phase))
    # The comparison command writes the manifest once, not in fragments.
    # Its rewrite precedes the separate backup, shifting the rename ordinal.
    # Linux also traces shell activity; Darwin reinjects only Git children.
    write, close = {'darwin': (13, 7), 'linux': (17, 23)}[sys.platform]
    if op == 'write' and 9 <= n <= 12:
        return op, write, path, error
    if op == 'close' and n in (1, 7, 8):
        return op, {1: 1, 7: close, 8: close+2}[n], path, error
    if op == 'rename' and n == 2:
        return op, 5, path, error
    if (op, n) not in (('write', 8), ('close', 3), ('link', 3), ('close', 10)):
        raise RuntimeError(('unrecognized filter operation', site))
    return None


def filter_prefix(site, phase, events):
    from io_errors import unordered_leaf
    schedule = filter_schedule()
    op, nth, target, _ = site
    local = unordered_leaf(op, target)
    prefix = [e for e in schedule if e[0] == op and (not local or e[2] == target)][:nth]
    if schedule.get(site[:3]) != phase or events[:nth] != prefix or (op == 'write' and len(events) != nth):
        raise RuntimeError(('shifted filter fault', site, phase, events))


def filter_publications(receipts, root, installed, site=None, *, refused=False):
    from io_errors import check_publications
    from state import TABLE
    schedule = filter_schedule()
    phase = schedule[site[:3]] if site else 'guard'
    expected = []
    if not refused:
        for event in schedule:
            if site and event == site[:3]:
                break
            op, _, name = event
            if op in ('link', 'rename'):
                expected.append((op, name, None))
    if expected and phase != 'rewrite':
        # A failed second rename leaves the first list live, not the last
        # member linked. Completed compaction retains the original backup.
        manifest = Path('.git/reftable/tables.list')
        entry = installed[manifest]
        names = entry[-1].splitlines()
        pending = phase == 'compact'
        if len(names) != (4 if pending else 2):
            raise RuntimeError('wrong filter publication count')
        for i, leaf in ((0 if pending else 3, names[-2]), (1, names[-1])):
            op, planned, _ = expected[i]
            match = TABLE.fullmatch(leaf)
            if not match or os.fsdecode(match[1])+'#.ref' != Path(planned).name:
                raise RuntimeError(('wrong installed filter member', leaf))
            path = manifest.with_name(os.fsdecode(leaf))
            expected[i] = op, str(path), installed[path]
        expected[2 if pending else 4] = 'rename', str(manifest), entry
    check_publications(receipts, root, expected, 'filter')


def table_changes(original, actual):
    # Only members entering or leaving the manifest can change identity.
    manifest = Path('.git/reftable/tables.list')
    old, new = original[manifest][-1], actual[manifest][-1]
    for data in (old, new):
        if not data.endswith(b'\n') or b'\r' in data or b'/' in data:
            raise RuntimeError('invalid physical table list')
    if old == new:
        return set()
    names = set(old.splitlines()) ^ set(new.splitlines())
    return {manifest} | {manifest.parent/os.fsdecode(name) for name in names}


@contextmanager
def table_inputs(root, original, action, label='filter'):
    # Final publication receipts cannot show damage to files that disappeared.
    # This fixture has two input members, or four before deferred compaction.
    from state import TABLE
    manifest = Path('.git/reftable/tables.list')
    names = original[manifest][-1].splitlines()
    if (len(names) not in (2, 4) or len(set(names)) != len(names)
            or not all(TABLE.fullmatch(name) for name in names)):
        raise RuntimeError(f'unexpected {label} input manifest')
    paths = [manifest, *(manifest.with_name(os.fsdecode(name)) for name in names)]
    retired = {'unchanged': 0, 'append': 1, 'rewrite': 3, 'maintenance': 4, 'compact-all': 5}[action]
    if retired and len(names) != (4 if retired >= 4 else 2):
        raise RuntimeError((f'wrong {label} input for action', action))
    with ExitStack() as stack:
        held = []
        for path in paths:
            file = stack.enter_context((root/path).open('rb'))
            info = os.fstat(file.fileno())
            if (info.st_nlink != 1 or not os.path.samestat(info, (root/path).lstat())
                    or (info.st_dev, info.st_ino, info.st_mode, info.st_nlink, file.read()) != original[path]):
                raise RuntimeError((f'changed {label} input before command', path))
            held.append(file)
        yield
        for i, (path, file) in enumerate(zip(paths, held, strict=True)):
            file.seek(0)
            info = os.fstat(file.fileno())
            keep = i >= retired
            if (info.st_nlink != int(keep) or info.st_mode != original[path][2] or file.read() != original[path][-1]
                    or (keep and not os.path.samestat(info, (root/path).lstat()))):
                raise RuntimeError((f'wrong {label} input retirement', action, path))


def filter_preserved(original, actual, phase):
    # Compaction consumes the old inputs, never the separate generation 7.
    manifest = Path('.git/reftable/tables.list')
    if phase == 'rewrite':
        if actual != original:
            raise RuntimeError('changed filter input before publication')
        return
    old = original[manifest][-1].decode().splitlines()
    new = actual[manifest][-1].decode().splitlines()
    if phase == 'compact' and new[:len(old)] != old:
        raise RuntimeError('replaced filter inputs before compaction')
    if phase == 'maintenance' and (old[-1] != new[-1] or (old == new and original != actual)):
        raise RuntimeError('maintenance replaced the filter backup or a completed stack')
    if any(entry[3] != 1 for path, entry in actual.items() if path.parent == manifest.parent):
        raise RuntimeError('shared filter manifest or member')
    changed = table_changes(original, actual)
    for path in original.keys() | actual.keys():
        if path not in changed and original.get(path) != actual.get(path):
            raise RuntimeError(('changed retained filter file', path))


def filter_error(root, result, site, phase, path):
    from io_errors import file_error
    from state import TABLE
    op, nth, target, code = site
    notice = b'' if phase == 'rewrite' else compaction_notice(root)
    action = {'close': b'close', 'link': b'link', 'rename': b'rename to', 'write': b'write tables.list'}[op]
    if op == 'write' and target == '.git/reftable/tmp':
        # A draft write reports the intended installed member, not its temporary name.
        action = b'write reftable'
        low, high = {1: (6, 6), 2: (7, 7), 8: (1, 6)}[nth]
        name = result.stderr.rpartition(b'/reftable/')[2].partition(b"'")[0]
        match = TABLE.fullmatch(name)
        if not match or match[1] != f'0x{low:012x}-0x{high:012x}-'.encode():
            raise RuntimeError(('wrong filter draft range', site, name))
        path = Path(path).with_name(os.fsdecode(name))
    expected = notice+b'fatal: '+file_error(action, root/path, code)+b'\n'
    if result.returncode != 128 or result.stdout or result.stderr != expected:
        raise RuntimeError(('wrong filter diagnostic', site, phase, result.stderr[:320]))


def filter_images(initial):
    # Derive both legal publication states from the input. The clean run is
    # itself under test, including the records that compaction must retain.
    base, keep = parts(initial)
    refs = initial['references']
    topic, peer = b'refs/heads/topic', b'refs/heads/keep-tip'
    backup = b'refs/original/'+topic
    old, new = refs[topic][1], refs[b'HEAD'][1]
    if (base['range'] != (1, 4) or keep['range'] != (5, 5) or old == new or backup in refs
            or refs[peer][1] != new or keep['ref', peer] != (0, 1, (new.decode(),))):
        raise RuntimeError('unexpected filter input')
    header = {k: base[k] for k in ('version', 'width')}
    actor = keep['log', peer, 5][2:-1]
    log = (old.decode(), new.decode(), *actor, b'filter-branch: rewrite\n')
    split = header | {'range': (6, 6), ('ref', topic): (0, 1, (new.decode(),)), ('log', topic, 6): log}
    saved = header | {'range': (7, 7), ('ref', backup): (0, 1, (old.decode(),))}
    # Ref update offsets are relative to the lower bound of each table.
    merged = base | keep | split | {'range': (1, 6), ('ref', peer): (4, 1, (new.decode(),)),
                                    ('ref', topic): (5, 1, (new.decode(),))}
    layers = members(initial)
    files = {k: v for k, v in initial.items() if k not in layers}
    files['references'] = refs | {topic: (b'', new, b''), backup: (b'', old, b'')}
    return files | assemble(initial, [base, keep, split, saved]), files | assemble(initial, [merged, saved])


def git_filter_image(initial, clean):
    # Predict the rewrite from the seed, not from a failed command's refs.
    pending, complete = filter_images(initial)
    if (members(complete) != members(clean) or complete['references'] != clean['references']
            or initial['objects'] != clean['objects']):
        raise RuntimeError('different filter fixtures')
    layers = members(pending)
    fields = {k: v for k, v in pending.items() if k not in layers}
    del fields['references'][b'refs/original/refs/heads/topic']
    # The script refreshes the two index entries before it starts rewriting.
    mode, index = initial['repo/.git/index']
    refreshed = {i: index[i] | {'stat': ('match',)*8} for i in (0, 1)}
    fields['repo/.git/index'] = mode, index | refreshed
    return fields | assemble(initial, parts(pending)[:-1])


def check_git_filter(r, algorithm, expected, result, *, retry):
    writers.check_locks(r)
    writers.check_listed_tables(r)
    actual = writers.retry_state(r, algorithm)
    if actual != expected:
        changed = sorted(k for k in expected.keys() | actual.keys() if expected.get(k) != actual.get(k))
        raise RuntimeError(('wrong Git filter image', retry, changed))
    status, message = ((0, b"WARNING: Ref 'refs/heads/topic' is unchanged\n") if retry else
                       (1, b'Could not rewrite refs/heads/topic\n'))
    if (result.returncode, result.stderr) != (status, message):
        raise RuntimeError(('wrong Git filter result', retry, result.returncode, result.stderr[:200]))


def filter_success(retry, initial):
    base, _ = parts(initial)
    ids = (*base['log', b'HEAD', 3][:2], initial['references'][b'refs/heads/topic'][1].decode())
    # Timing samples can repeat when a rewrite crosses a clock tick.
    progress, _, summary = retry.stdout.partition(b'\n')
    rows = progress.split(b'\r')
    if (retry.returncode or retry.stderr or summary != b"Ref 'refs/heads/topic' was rewritten\n"
            or len(rows) != len(ids)+1 or rows[0]):
        raise RuntimeError(('unexpected successful filter retry', retry.returncode, retry.stdout[:360], retry.stderr[:200]))
    previous = None
    for n, (row, oid) in enumerate(zip(rows[1:], ids, strict=True), 1):
        prefix = b'Rewrite '+oid.encode()+b' '
        sample = row[len(prefix):]
        pattern = rb'\('+str(n).encode()+rb'/3\) \([0-9]+ seconds passed, remaining [0-9]+ predicted\)    '
        if not row.startswith(prefix) or (sample != previous and not re.fullmatch(pattern, sample)):
            raise RuntimeError(('unexpected successful filter progress', n, row[:160]))
        previous = sample


def check_filter(r, initial, clean, algorithm, result, site, phase, events, original, *, receipts):
    import io_errors
    filter_prefix(site, phase, events)
    source = io_errors.physical_tree(r.root)
    filter_publications(receipts, r.root, source, site)
    filter_preserved(original, source, phase)
    writers.check_listed_tables(r)
    before = writers.retry_state(r, algorithm)
    _, path = list(io_errors.records(r.base/'io.log', r.root))[site[1]-1]
    if site[2].endswith('.ref.lock') and Path(path).with_suffix('') not in source:
        raise RuntimeError(('filter lock did not protect a live member', path))
    filter_error(r.root, result, site, phase, path)
    pending, completed = filter_images(initial)
    if clean != completed:
        raise RuntimeError('wrong uninterrupted filter rewrite')
    if phase == 'rewrite':
        if before != initial:
            raise RuntimeError('failed filter preparation changed the original image')
        print('verified filter unchanged before retry', site, flush=True)
        return before, source
    compaction_diagnostic(result, 'filter-branch', site)
    if before != (pending if phase == 'compact' else completed):
        raise RuntimeError(('wrong paired filter image', phase, site))
    refs = initial['references']
    print('verified filter pair before retry', phase, site, refs[b'HEAD'][1].decode(),
          refs[b'refs/heads/topic'][1].decode(), flush=True)
    return before, source


def check_filter_refusal(r, before, clean, algorithm, retry, source):
    # A backup refusal is not a successful retry, even if Git also refuses.
    import io_errors
    if io_errors.physical_tree(r.root) != source:
        raise RuntimeError('refused filter retry replaced files')
    writers.check_listed_tables(r)
    after = writers.retry_state(r, algorithm)
    if before != after:
        raise RuntimeError('refused filter retry changed the interrupted image')
    message = (b'Cannot create a new backup.\nA previous backup already exists in refs/original/\n'
               b'Force overwriting the backup with -f\n')
    if (retry.returncode != 1 or retry.stdout or retry.stderr != message
            or b'refs/original/refs/heads/topic' not in after['references']):
        raise RuntimeError(('unexpected filter refusal', retry.returncode, retry.stderr[:200]))
    changed = sorted(k for k in clean.keys() | after.keys() if clean.get(k) != after.get(k))
    return ('filter refusal', retry.returncode, changed)


def recover_filter(r, before, clean, algorithm, retry, source, trace):
    # Never force another rewrite over the backup. Repair only the stack, on
    # independent copies of the unchanged checkout after its plain refusal.
    refusal = check_filter_refusal(r, before, clean, algorithm, retry, source)
    for exe in (r.upstream, r.exe):
        maintenance_copy(r, algorithm, before, members(before), members(clean), exe, source=source,
                         label='filter', trace=trace)
    return 'filter recovered', 'compact' if refusal[2] else 'guard'


def push_append():
    root = '.git/reftable/'
    lock, tmp = root+'tables.list.lock', root+'tmp'
    return [('write', tmp)] + [('write', lock)]*3 + [('close', lock), ('close', tmp),
            ('link', root+'0x000000000006-0x000000000006-#.ref'), ('rename', root+'tables.list')]


def check_split_push(events, clean):
    # A larger base can already satisfy the geometric policy without compaction.
    local = [e[::2] for e in events if e[2].startswith('.git/reftable/')]
    expected = push_append() + [('close', '.git/reftable/tables.list.lock')]
    if [t['range'] for t in parts(clean)] != [(1, 5), (6, 6)] or local != expected:
        raise RuntimeError('unexpected split tracking update')


def final_compaction(writer, events):
    # An injected trace contains only one syscall class. Bound the phase on the clean trace instead.
    # Input locks run newest first. A retained prefix adds one list write.
    inputs = {'merge-pending': [(11, 11), (10, 10)],
              'merge-driver': [(11, 11), (10, 10), (9, 9), (1, 8)],
              'pull': [(7, 7), (6, 6), (1, 5)], 'revert': [(6, 6), (5, 5)],
              'commit-amend': [(5, 5), (1, 4)], 'import-checkpoint': [(5, 5), (1, 4)],
              'push': [(6, 6), (1, 5)], 'update-ref': [(4, 4), (1, 3)]}[writer]
    root = '.git/reftable/'
    tmp, lock, manifest = root+'tmp', root+'tables.list.lock', root+'tables.list'
    def table(low, high):
        return f'{root}0x{low:012x}-0x{high:012x}-#.ref'
    first, last = inputs[-1][0], inputs[0][1]
    moves = [i for i, (op, _, path) in enumerate(events) if (op, path) == ('rename', manifest)]
    links = [path for op, _, path in events if op == 'link' and path.startswith(root)]
    if len(moves) < 2 or len(links) != len(moves):
        raise RuntimeError(('missing final transaction or compaction', writer, links, moves))
    start = moves[-2] - 1
    expected = [('link', table(last, last)), ('rename', manifest)]
    expected += [('close', table(*pair)+'.lock') for pair in inputs]
    expected += [('close', lock), ('write', tmp)] + [('write', lock)] * (2 if first == 1 else 3)
    expected += [('close', lock), ('close', tmp), ('link', table(first, last)), ('rename', manifest)]
    phase = events[start:moves[-1]+1]
    if [e[::2] for e in phase] != expected:
        raise RuntimeError(('incomplete compaction sequence', writer, phase))
    for i, (op, nth, path) in enumerate(phase, start):
        # Only input lock and temporary closes are numbered per path.
        local = op == 'close' and path != lock
        if nth != 1 + sum(o == op and (not local or p == path) for o, _, p in events[:i]):
            raise RuntimeError(('shifted compaction site', writer, op, nth, path))
    return set(phase[2:])


PUBLISHED = b'warning: reference transaction was published; automatic reftable compaction failed; do not repeat the update'


def compaction_notice(root):
    return (PUBLISHED+b"\nhint: after correcting the error, run 'pack-refs --auto' for stack \""
            +os.fsencode(root/'.git/reftable')+b'"; verify other command outputs separately\n')


def compaction_diagnostic(result, writer, site, *, status=128):
    lines = result.stderr.splitlines()
    hints = [line for line in lines if line.startswith(b"hint: after correcting the error, run 'pack-refs --auto'")]
    prefix = b'error: ' if status in (0, 1, 2) else b'fatal: '
    if (result.returncode != status or lines.count(PUBLISHED) != 1 or len(hints) != 1
            or not hints[0].endswith(b'; verify other command outputs separately')
            or not any(line.startswith(prefix) for line in lines)):
        raise RuntimeError(('missing published transaction diagnostic', writer, site, result.returncode, lines[:5]))


def check_final(r, writer, initial, clean, algorithm, result, site, tip, index, *, full=False):
    status = 128 if full or writer == 'pull' else 2
    compaction_diagnostic(result, writer, site, status=status)
    if writer == 'pull':
        if not writers.check_head_commit(r, writer, result, tip, r.published):
            raise RuntimeError('fast-forward did not publish before compaction')
        maintenance(r, writer, clean, algorithm, tip, r.published)
        return
    writers.check_listed_tables(r)
    before = writers.retry_state(r, algorithm)
    driver = writer == 'merge-driver'
    tree = r.oid('AUTO_MERGE')
    if (r.oid() != tip or r.oid('ORIG_HEAD') != tip or r.oid('keep-tip') != tip
            or r.git('symbolic-ref HEAD') != b'refs/heads/main' or (r.dot/'index').read_bytes() != index
            or any(line.startswith(b'warning: HEAD was updated') for line in result.stderr.splitlines())):
        raise RuntimeError('unexpected pending merge publication')
    split = merge_stack(r, initial, clean, tip, tree, driver)
    required = failed_merge_files(initial, clean)
    if driver:
        import state
        # Moving the same preimage back can change ctime. Interpret the exact original index against it.
        required['repo/two'] = initial['repo/two']
        required['repo/.git/index'] = initial['repo/.git/index'][0], state.index(index, r.root, algorithm)
    else:
        if 'repo/three' in initial:
            raise RuntimeError('unexpected preexisting merge output')
        if clean['repo/three'][1] != b'three\n' or r.git('ls-files --stage -- three'):
            raise RuntimeError('expected the side addition outside the original index')
        required['repo/.git/index'] = initial['repo/.git/index']
        # The rollback removes the file it created, which Git leaves in the way of
        # a retry. A disk that stays full stops the rollback before that.
        if not full:
            del required['repo/three']
    check_maintenance(r, writer, required, algorithm, before, split)
    detail = 'original index and two; no merge markers' if driver else 'original index; no merge markers'
    print('verified failed merge publication', site, tree, detail, flush=True)
    return before


def merge_stack(r, initial, clean, tip, tree, driver):
    bases = parts(initial)
    header = {key: bases[0][key] for key in ('version', 'width')}
    orig, auto = ('ref', b'ORIG_HEAD'), ('ref', b'AUTO_MERGE')
    if driver:
        base, keep = bases
        ref = 'ref', b'refs/heads/keep-tip'
        log = 'log', ref[1], 9
        if (base['range'] != (1, 8) or keep != header | {'range': (9, 9), ref: (0, 1, (tip,)), log: keep[log]}
                or r.run('show AUTO_MERGE:two').stdout != b'resolved\n'):
            raise RuntimeError('unexpected driver merge inputs or resolved tree')
        combined = [base | {'range': (1, 11), ref: (8, 1, (tip,)), log: keep[log],
                            orig: (9, 1, (tip,)), auto: (10, 1, (tree,))}]
    else:
        base, = bases
        if base['range'] != (1, 9) or r.oid('AUTO_MERGE:three') != r.oid('side:three'):
            raise RuntimeError('unexpected pending merge inputs or tree')
        combined = [base, header | {'range': (10, 11), orig: (0, 1, (tip,)), auto: (1, 1, (tree,))}]
    if assemble(initial, combined) != members(clean):
        raise RuntimeError('unexpected uninterrupted merge stack')
    return assemble(initial, [*bases, header | {'range': (10, 10), orig: (0, 1, (tip,))},
                              header | {'range': (11, 11), auto: (0, 1, (tree,))}])


def failed_merge_files(initial, clean):
    required = clean.copy()
    for name in ('repo/.git/MERGE_HEAD', 'repo/.git/MERGE_MODE', 'repo/.git/MERGE_MSG'):
        if name in initial:
            raise RuntimeError(('unexpected preexisting merge output', name))
        del required[name]
    return required


def maintenance(r, writer, clean, algorithm, old, new):
    writers.check_listed_tables(r)
    before = writers.retry_state(r, algorithm)
    expected = before_compaction(clean, writer, old, new)
    check_maintenance(r, writer, clean, algorithm, before, expected)
    print('verified committed HEAD and maintenance-only recovery', writer, old, new, flush=True)


def check_maintenance(r, writer, clean, algorithm, before, expected):
    compacted = members(clean)
    if before != {k: v for k, v in clean.items() if k not in compacted} | expected:
        raise RuntimeError(('late error changed more than pending compaction', writer))
    # Each maintenance client starts with the same unpublished compaction. Keep the fresh retry independent.
    maintenance_copy(r, algorithm, before, expected, compacted, r.upstream)
    if writer in ('commit-amend', 'import-checkpoint', 'merge-pending', 'merge-driver', 'pull', 'push', 'revert'):
        maintenance_copy(r, algorithm, before, expected, compacted, r.exe)
        print('verified Git and native maintenance only', writer, [t['range'] for t in parts(clean)], flush=True)


def compact_copy(r, root, exe):
    # A copied checkout can already have stale index stats. Compare raw bytes
    # because a different stale inode can have the same normalized image.
    index = root/'.git/index'
    raw = index.read_bytes() if index.is_file() else None
    result = r.run('pack-refs --auto', exe=exe, cwd=root)
    if result.returncode or result.stdout or result.stderr:
        raise RuntimeError(('maintenance failed', result.returncode, result.stdout[:200], result.stderr[:200]))
    if (index.read_bytes() if index.is_file() else None) != raw:
        raise RuntimeError('maintenance changed the raw index')


def traced_maintenance(r, root, exe, trace, pending, label='filter'):
    from copy import copy
    import io_errors
    # Keep the loader environment local to the maintenance child, and its
    # receipts outside both repositories and their snapshot roots.
    with tempfile.TemporaryDirectory() as td:
        receipts = Path(td).resolve()
        child = copy(r)
        child.env = dict(r.env, **trace, OV_LINKED_PUBLICATIONS=str(receipts))
        compact_copy(child, root, exe)
        installed = io_errors.physical_tree(root)
        expected = []
        if pending:
            manifest = Path('.git/reftable/tables.list')
            entry = installed[manifest]
            names = entry[-1].splitlines()
            if len(names) != (2 if label == 'filter' else 1):
                raise RuntimeError(f'wrong {label} maintenance member count')
            path = manifest.with_name(os.fsdecode(names[0]))
            op = 'rename' if exe == r.upstream else 'link'
            expected = [(op, str(path), installed[path]), ('rename', str(manifest), entry)]
        io_errors.check_publications(receipts, root, expected, label+' maintenance')
        return installed


def maintenance_copy(r, algorithm, before, expected, compacted, exe, *, source=None, label='driver', trace=None):
    with tempfile.TemporaryDirectory() as td:
        base = Path(td).resolve()
        if source is not None:
            import io_errors
            if io_errors.physical_tree(r.root) != source:
                raise RuntimeError(f'changed or reused {label} recovery input before copy')
        copy = shutil.copytree(r.root, base/'repo', symlinks=True)
        peer = SimpleNamespace(base=base, dot=copy/'.git')
        if source is not None:
            copied = io_errors.physical_tree(copy)
            io_errors.check_recovery_copy(source, copied, label)
        writers.check_listed_tables(peer)
        initial = writers.retry_state(r, algorithm, base)
        if members(initial) != expected or initial['references'] != before['references']:
            raise RuntimeError('changed publication stack in maintenance copy')
        if source is not None:
            if io_errors.physical_tree(copy) != copied:
                raise RuntimeError(f'changed {label} copy before maintenance')
            if io_errors.physical_tree(r.root) != source:
                raise RuntimeError(f'changed {label} source before maintenance')
        if trace is not None:
            if source is None:
                raise RuntimeError(f'missing {label} maintenance source')
            pending = expected != compacted
            action = 'maintenance' if label == 'filter' else 'compact-all'
            with table_inputs(copy, copied, action if pending else 'unchanged', label):
                published = traced_maintenance(r, copy, exe, trace, pending, label)
        else:
            compact_copy(r, copy, exe)
        writers.check_locks(peer)
        writers.check_listed_tables(peer)
        if source is not None:
            if trace is None:
                published = io_errors.physical_tree(copy)
            if label == 'filter':
                filter_preserved(copied, published, 'maintenance')
            else:
                changed = table_changes(copied, published)
                if any(entry[3] not in (None, 1) for entry in published.values()) or any(
                        copied.get(path) != published.get(path) for path in (copied.keys() | published.keys()) - changed):
                    raise RuntimeError('driver maintenance replaced retained files')
        r.git('fsck --full --strict', cwd=copy)
        after = writers.retry_state(r, algorithm, base)
        if after != {k: v for k, v in initial.items() if k not in expected} | compacted:
            raise RuntimeError('maintenance did not restore just the compacted stack')
        if source is not None:
            if io_errors.physical_tree(copy) != published:
                raise RuntimeError(f'changed {label} maintenance result during inspection')
            if io_errors.physical_tree(r.root) != source:
                raise RuntimeError(f'maintenance changed {label} source')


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
    if writer == 'gc-full':
        import gc_faults
        original = gc_faults.physical(r.root)
    with tempfile.TemporaryDirectory() as td:
        base = Path(td).resolve()
        copy = shutil.copytree(r.root, base/'repo', symlinks=True)
        peer = SimpleNamespace(base=base, dot=copy/'.git')
        writers.check_listed_tables(peer)
        for path in (r.dot/'reftable').iterdir():
            other = peer.dot/'reftable'/path.name
            if path.is_file() and (path.read_bytes() != other.read_bytes() or path.stat().st_mode != other.stat().st_mode):
                raise RuntimeError('copied interrupted stack changed')
        if writer == 'gc-full':
            gc_faults.check_copy(original, copy)
            gc_faults.check_source(original, r.root)
        r.git(cmd, cwd=copy)
        writers.check_locks(peer)
        writers.check_listed_tables(peer)
        r.git('fsck --full --strict', cwd=copy)
        oracle = writers.retry_state(r, algorithm, base)
        retry = expected(clean, interrupted, writer, oracle)
        if members(oracle) != retry or oracle['references'] != clean['references']:
            raise RuntimeError('Git retry did not publish the predicted stack')
        logs = r.git('reflog show --all --format=%gD:%H:%gs', cwd=copy)
        if writer == 'gc-full':
            gc_faults.check_source(original, r.root)
            if logs:
                raise RuntimeError('expired Git logs still visible')
    return retry, logs


def verify_image(clean, actual, retry):
    # Keep every non-table field from the uninterrupted native run, including
    # the original index stat image, not the one from the copied checkout.
    original = members(clean)
    predicted = {k: v for k, v in clean.items() if k not in original} | retry
    if actual != predicted:
        raise RuntimeError(('retry changed unrelated state', sorted(k for k in predicted.keys() | actual.keys()
                                                                  if predicted.get(k) != actual.get(k))))


def verify(r, writer, clean, actual, pair):
    retry, logs = pair
    if members(actual) != retry or r.git('reflog show --all --format=%gD:%H:%gs') != logs:
        raise RuntimeError('retry differs from the same-state Git stack or visible logs')
    verify_image(clean, actual, retry)
    print('verified same-state Git retry and clean non-table image', writer, parts(actual)[-1]['range'], flush=True)
