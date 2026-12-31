"""Check recovery from each full-disk driver interruption, separately from equality."""
import argparse
import errno
import hashlib
import os
import re
import shlex
import shutil
import stat
import struct
import sys
from contextlib import contextmanager
from copy import copy
from pathlib import Path
from tempfile import TemporaryDirectory

import io_errors
import late_retry
import retry_tables as tables
import state
import writers
from overlap import FORI, GIT, Repo, argv, build_trace, check, require_dynamic

WRITER = 'merge-driver'
INDEX = 'repo/.git/index'
OUTPUT = 'repo/two'
REFUSAL = (b'error: Your local changes to the following files would be overwritten by merge:\n\ttwo\n'
           b'Please commit your changes or stash them before you merge.\nAborting\nMerge with strategy ort failed.\n')


def schedule(native, git):
    phase = tables.final_compaction(WRITER, native)
    plan = late_retry.plan(WRITER, native, git, phase)
    pairs = [(site, plan[site]) for site, _, full in io_errors.replays(WRITER, native) if full and site in phase]
    lock = '.git/reftable/tables.list.lock'
    check(pairs == [(('write', 17, '.git/reftable/tmp'),
                     ('write', 16, '.git/reftable/0x000000000001-0x00000000000b-#.temp')),
                    (('write', 18, lock), ('write', 19, lock)),
                    (('write', 19, lock), ('write', 19, lock))], ('unexpected driver schedule', pairs))
    return [(site + (errno.ENOSPC,), peer + (errno.ENOSPC,)) for site, peer in pairs]


def ordinary_plan(native, git, trials, late, baseline, reference):
    pairs = dict(schedule(native, git))
    selected = [site for site, _, full in trials if full and site in late]
    check(selected == [s[:3] for s in pairs] and all(late[s[:3]] == peer[:3] for s, peer in pairs.items()),
          ('different ordinary driver schedule', selected, late))
    check((baseline['references'], tables.members(baseline)) == (reference.refs, reference.layers),
          'different uninterrupted driver transaction')
    return pairs


def ordinary(opts, trial, site, peer, baseline, native, git):
    # Use the ordinary seed and both ordinary clean traces. The standalone
    # recovery controls cannot supply a result for either of these injections.
    results = []
    for oracle, target, events in ((False, site, native), (True, peer, git)):
        diagnostics = []
        first = trial(opts, WRITER, io_site=target, full=True, oracle=oracle, diagnostics=diagnostics,
                      baseline=baseline, compacting=True, driver_trace=events)
        expected = [] if oracle else [('lost clean merge preimage', site, 'changed')]
        check(isinstance(first, late_retry.State) and diagnostics == expected,
              ('missing driver evidence', target, diagnostics))
        results.append(first)
    check(results[0] == results[1], 'different interrupted driver refs, ordered logs or layers')


def check_writes(clean, events, site, git):
    # Git's three merge inputs have independently randomized basenames. Only
    # ignore the suffixes in those slots, not another file at the same hit.
    def prefix(rows):
        result = []
        for op, n, path in rows:
            if op != 'write':
                continue
            check(n == len(result)+1, ('wrong driver write ordinal', n))
            if git and 6 <= n <= 8:
                check(re.fullmatch(r'\.merge_file_(?:[a-zA-Z0-9]{6}|#)', path), ('wrong driver input', n, path))
                path = '.merge_file_#'
            result.append((op, n, path))
        return result

    n = site[1]
    expected = prefix(clean)[:n]
    check(n in ((16, 19) if git else (17, 18, 19)) and len(expected) == n
          and expected[-1] == site[:3] and site[3] == errno.ENOSPC
          and expected[8 if git else 3][2] == 'driver-output' and expected[11][2] == 'two',
          ('wrong full-disk driver cut', site))
    # Git tries a streamed checkout, then the buffered fallback. The native
    # command fails while preparing the index and leaves the resolution alone.
    tail = ['two', 'two'] if git else ['.git/index.lock']
    expected.extend(('write', i, path) for i, path in enumerate(tail, n+1))
    check(all(e[0] == 'write' for e in events), 'unexpected driver operation')
    check(prefix(events) == expected, ('shifted driver writes', site, events))


def check_failure(p, root, site, git):
    check(p.returncode == 128 and not p.stdout, ('driver interruption status or stdout', site, p.returncode))
    if git:
        check(p.stderr == (b"error: update_ref failed for ref 'AUTO_MERGE': reftable: transaction failure: I/O error\n"
                           b'error: unable to write file two\nfatal: read-tree failed\n'),
              ('unexpected driver restore error', site, p.stderr[:240]))
        return
    tables.compaction_diagnostic(p, WRITER, site)
    stack = os.fsencode(root/'.git/reftable')
    hint = (b"hint: after correcting the error, run 'pack-refs --auto' for stack \""+stack
            +b'"; verify other command outputs separately')
    full = b"': "+os.strerror(errno.ENOSPC).encode()+b' (os error 28)'
    fatal = b"fatal: cannot write index '"+os.fsencode(root/'.git/index.lock')+full
    if site[1] == 17:
        error = (re.escape(b"error: cannot write reftable '"+stack)
                 +rb'/0x000000000001-0x00000000000b-[0-9a-f]{8}\.ref'+re.escape(full))
    else:
        error = re.escape(b"error: cannot write tables.list '"+stack+b'/tables.list.lock'+full)
    lines = p.stderr.split(b'\n')
    check(len(lines) == 5 and lines[1] == hint and re.fullmatch(error, lines[2]) and lines[3:] == [fatal, b''],
          ('unexpected driver compaction or index error', site, p.stderr[:480]))


@contextmanager
def peer_lock(root, existing=False):
    lock = root/'.git/info/exclude.lock'
    with lock.open('rb' if existing else 'xb') as held:
        if not existing:
            held.write(b'held')
            held.flush()
        yield
        current = lock.lstat()
        check(os.path.samestat(os.fstat(held.fileno()), current) and current.st_nlink == 1 and lock.read_bytes() == b'held',
              'driver foreign lock changed')
    if not existing:
        lock.unlink()


@contextmanager
def driver_inputs(root, inputs, *, retry=None, existing=False):
    # A path comparison cannot detect a write to the old inode followed by
    # replacement. Keep the two original files open until the command exits.
    index = Path('.git/index')
    output = Path('two')
    with (root/index).open('rb') as old_index, (root/output).open('rb') as old_output:
        held = ((index, old_index), (output, old_output))
        for path, stream in held:
            info = os.fstat(stream.fileno())
            check(info.st_nlink == 1 and stat.S_ISREG(info.st_mode)
                  and inputs[path] == (info.st_dev, info.st_ino, info.st_mode, 1, stream.read()),
                  ('wrong driver input generation', path))
        exact(io_errors.physical_tree(root), inputs, 'changed driver files before command')
        with peer_lock(root, existing):
            yield
        for path, stream in held:
            stream.seek(0)
            info = os.fstat(stream.fileno())
            live = (root/path).lstat()
            check(info.st_mode == inputs[path][2] and stream.read() == inputs[path][-1],
                  ('modified prior driver file', path))
            check(live.st_mode == info.st_mode and live.st_nlink == 1, ('wrong installed driver file', path))
            same = os.path.samestat(info, live)
            check(info.st_nlink == int(same), ('aliased prior driver file', path))
            if path == output:
                # Git restores its saved worktree. The native refusal never
                # checks out this dirty file, even when the resolution is empty.
                check(same == (retry is not None and retry != GIT), 'wrong driver output generation')
            elif retry is not None:
                check(not same, 'driver retry rewrote the index in place')


def index(r, root):
    return (root/'.git/index').read_bytes(), r.git('ls-files --stage --debug', cwd=root)


def blob(r, name):
    p = r.run('cat-file blob ' + name)
    p.check_returncode()
    return p.stdout


def exact(actual, expected, label):
    if actual != expected:
        raise RuntimeError((label, sorted(k for k in actual.keys() | expected.keys()
                                          if k not in actual or k not in expected or actual[k] != expected[k])))


def loose_bytes(kind, data):
    return kind+b' '+str(len(data)).encode()+b'\0'+data


def resolution(initial, algo):
    # The two-file fixture keeps one and resolves only two. Do not learn
    # unexpected objects or a changed sibling from a successful merge.
    objects = initial['objects'].copy()

    def add(kind, data):
        oid = hashlib.new(algo, loose_bytes(kind, data)).hexdigest()
        objects[oid.encode()] = kind, data
        return oid

    index = initial[INDEX][1]
    check([index[i]['path'] for i in (0, 1)] == [b'one', b'two'], 'wrong driver seed paths')
    blob = add(b'blob', b'resolved\n')
    tree = add(b'tree', b'100644 one\0'+bytes.fromhex(index[0]['oid'])+b'100644 two\0'+bytes.fromhex(blob))
    return objects, tree


def check_publications(receipts, root, exe, action, site=None):
    # ORIG_HEAD and AUTO_MERGE are separate appends. A retry on the empty
    # checkout publishes one more tree before compacting the whole stack.
    ranges = {'append': [(10, 10), (11, 11)], 'rewrite': [(10, 10), (11, 11), (1, 11)],
              'compact-all': [(12, 12), (1, 12)], 'unchanged': []}[action]
    expected = []
    if ranges:
        manifest = Path('.git/reftable/tables.list')
        image = io_errors.physical_tree(root)
        names = image[manifest][-1].splitlines()
        split = action == 'append'
        check(len(names) == (4 if split else 1), 'wrong driver publication stack')
        for i, (low, high) in enumerate(ranges):
            last = i == len(ranges)-1
            stem = f'0x{low:012x}-0x{high:012x}-'
            name = stem+'#.ref'
            member = None
            if split or last:
                name = os.fsdecode(names[i+2] if split else names[0])
                check(name.startswith(stem) and state.TABLE.fullmatch(os.fsencode(name)),
                      ('wrong driver publication range', name))
                member = image[manifest.with_name(name)]
            expected.append(('rename' if exe == GIT else 'link', str(manifest.with_name(name)), member))
            expected.append(('rename', str(manifest), image[manifest] if last else None))
    # Git renames the compacted member before writing the list. At write
    # 19 that member was installed and then removed, not made live.
    if exe == GIT and site and site[1] == 19:
        expected.append(('rename', '.git/reftable/0x000000000001-0x00000000000b-#.ref', None))
    io_errors.check_publications(receipts, root, expected, 'driver')


@contextmanager
def publication(root, inputs, exe, trace, action, site=None):
    with TemporaryDirectory() as td:
        receipts = Path(td).resolve()
        with tables.table_inputs(root, inputs, action, 'driver'):
            yield dict(trace, OV_TABLE_PUBLICATIONS=str(receipts))
        check_publications(receipts, root, exe, action, site)


def interrupted(r, algo, initial, clean, tip, original, inputs, trace, native=FORI):
    objects, tree = resolution(initial, algo)
    exact(clean['objects'], objects, 'wrong clean driver objects')
    source = driver_files(r.root, algo, inputs, initial, objects, stopped=True)
    check(index(r, r.root) == original and r.oid() == tip and r.oid('ORIG_HEAD') == tip
          and r.oid('keep-tip') == tip and r.git('symbolic-ref HEAD') == b'refs/heads/main', 'driver input changed')
    check(blob(r, ':two') == blob(r, 'HEAD:two') == b'main\n' and blob(r, 'AUTO_MERGE:two') == b'resolved\n'
          and r.git('diff-files --name-only') == b'two', 'unexpected driver resolution')
    check(r.oid('AUTO_MERGE') == tree, 'wrong interrupted driver tree')
    split = tables.merge_stack(r, initial, clean, tip, tree, True)
    required = tables.failed_merge_files(initial, clean)
    required[INDEX] = initial[INDEX][0], state.index(original[0], r.root, algo)
    if r.exe == GIT:
        required[OUTPUT] = initial[OUTPUT][0], b''
    check_output(r.root)
    first, before = late_retry.snapshot(r, algo)
    if r.exe == native:
        check(before[OUTPUT][1] == b'resolved\n', 'driver output not preserved')
    compacted = tables.members(required)
    exact(before, {k: v for k, v in required.items() if k not in compacted} | split, 'driver interruption')
    exact(io_errors.physical_tree(r.root), source, 'changed driver interruption during inspection')
    for exe in (GIT, native):
        tables.maintenance_copy(r, algo, before, split, compacted, exe, source=source, trace=trace)
    return first, before, source


def check_output(root):
    info = (root/'two').lstat()
    check(stat.S_ISREG(info.st_mode) and info.st_nlink == 1, 'non-private driver output')


def clean_stat(root):
    info = (root/'one').lstat()
    fields = (*divmod(info.st_ctime_ns, 10**9), *divmod(info.st_mtime_ns, 10**9),
              info.st_dev, info.st_ino, info.st_mode, info.st_uid, info.st_gid, info.st_size)
    return struct.pack('>10I', *(value & 0xffffffff for value in fields))


def saved_objects(r, source, before, algo):
    # merge.c:save_state creates an unreferenced stash even if the strategy
    # refuses. Derive the exact objects without touching either retry input.
    with TemporaryDirectory() as td:
        root = shutil.copytree(r.root, Path(td).resolve()/'repo', symlinks=True)
        copied = io_errors.physical_tree(root)
        io_errors.check_recovery_copy(source, copied, 'driver')
        exact(io_errors.physical_tree(r.root), source, 'changed save-state source')
        stash = r.git('stash create', cwd=root)
        objects = state.objects(GIT, root, r.env)
        check(stash and stash in objects and objects[stash][0] == b'commit'
              and before['objects'].items() <= objects.items(), 'invalid driver save-state control')
        tree = r.git('rev-parse '+stash.decode()+'^{tree}', cwd=root)
        output = r.run('cat-file blob '+tree.decode()+':two', cwd=root)
        check(not output.returncode and output.stdout == before[OUTPUT][1]
              and r.git('diff-tree --name-only -r HEAD '+tree.decode(), cwd=root) == b'two',
              'wrong saved driver tree')
        # stash create refreshes the clean entry on the copy, not the dirty
        # entry or the cache tree. The later refused merge invalidates both.
        index = Path('.git/index')
        width = hashlib.new(algo).digest_size
        raw = copied[index][-1]
        body = raw[:12] + clean_stat(root) + raw[52:-width]
        installed = io_errors.physical_tree(root)
        check(installed[index][2:] == (copied[index][2], 1, body + hashlib.new(algo, body).digest()),
              'wrong driver save-state index')
        added = new_objects(algo, copied, installed, before, objects)
        expected = copied | {index: installed[index]} | {path: installed[path] for path in added}
        exact(installed, expected, 'changed driver save-state files')
        exact(io_errors.physical_tree(r.root), source, 'changed save-state source')
        return objects, tree


def check_retry_index(root, start, algo, actual):
    # The normalized snapshot intentionally omits v2 entry padding. Predict
    # the complete two-entry file independently, including its invalid TREE.
    old = start[INDEX][1]
    check(old['version'] == 2 and old['checksum'], 'wrong driver index format')
    result = bytearray(struct.pack('>4sII', b'DIRC', 2, 2))
    for i, name in enumerate((b'one', b'two')):
        entry = old[i]
        check(entry['path'] == name and entry['stage'] == 0 and entry['flags'] == (len(name), None)
              and entry['mode'] == '0o100644', 'wrong driver index entry')
        stats = clean_stat(root) if i == 0 else struct.pack('>24xI12x', 0o100644)
        raw = stats + bytes.fromhex(entry['oid'])
        raw += struct.pack('>H', len(name)) + name + b'\0'
        result.extend(raw + bytes(-len(raw) % 8))
    result.extend(b'TREE\0\0\0\x06\0-1 0\n')
    check(actual == result + hashlib.new(algo, result).digest(), 'wrong raw driver retry index')


def refreshed_index(start, after):
    # The clean entry is refreshed, the dirty one loses its stat data and
    # the cache tree is invalidated. No stage, flags or extension may drift.
    old = start[INDEX][1]
    current = after[INDEX][1]
    tree, = [key for key in old if isinstance(key, tuple) and key[2] == b'TREE']
    check(old['checksum'] and old[0]['path'] == b'one' and old[1]['path'] == b'two', 'wrong driver index input')
    expected = old.copy()
    expected[0] = old[0] | {'stat': ('match',)*8}
    # Zero owner and size can match the real values on disk.
    expected[1] = old[1] | {'metadata': (0, 0, 0), 'stat': ('zero',)*4 + ('match',) + current[1]['stat'][5:]}
    expected[tree] = (((b'', -1, 0, ''),), b'\0-1 0\n')
    check(current == expected, 'wrong driver retry index')


def refused(p, start, after, first, end, compacted, saved):
    check(p.returncode == 2 and not p.stdout and p.stderr == REFUSAL, ('driver refusal', p.returncode, p.stderr[:240]))
    auto = b'AUTO_MERGE'
    check(first.logs == end.logs and end.refs == first.refs | {auto: end.refs[auto]}, 'driver retry moved other refs')
    objects, tree = saved
    check(start['objects'].items() <= after['objects'].items(), 'driver retry lost objects')
    check(end.refs[auto] == (b'', tree, b''), 'wrong driver retry tree')
    refreshed_index(start, after)
    if start[OUTPUT][1] == b'resolved\n':
        check(first == end, 'driver retry changed published resolution')
    else:
        table, = tables.parts(compacted)
        update = {'range': (1, 12), ('ref', auto): (11, 1, (end.refs[auto][1].decode(),))}
        check(end.layers == tables.assemble(compacted, [table | update]), 'unexpected driver retry publication')
    expected = {k: v for k, v in start.items() if k not in first.layers}
    expected.update(end.layers)
    expected.update(objects=objects, references=end.refs)
    expected[INDEX] = start[INDEX][0], after[INDEX][1]
    exact(after, expected, 'unrelated retry change')


def driver_files(root, algo, original, start, objects, *, stopped=False):
    # Index refresh and restoration can replace these two files. Their
    # contents are checked separately against the input and the resolution.
    current = io_errors.physical_tree(root)
    check(all(entry[3] in (None, 1) for entry in current.values()), 'shared driver file')
    changed = {Path('.git/index'), Path('two')}
    if stopped:
        manifest = Path('.git/reftable/tables.list')
        old, new = original[manifest][-1], current[manifest][-1]
        check(new.startswith(old) and len(new.splitlines()) == len(old.splitlines()) + 2,
              'driver interruption replaced original stack')
    if stopped or start[OUTPUT][1] == b'':
        # Only the empty input requires a new AUTO_MERGE generation on retry.
        changed.update(tables.table_changes(original, current))
    changed.update(new_objects(algo, original, current, start, objects))
    exact({k: v for k, v in current.items() if k not in changed},
          {k: v for k, v in original.items() if k not in changed}, 'changed retained driver files')
    return current


def new_objects(algo, original, current, start, objects):
    added = set()
    for oid in objects.keys() - start['objects'].keys():
        name = oid.decode()
        path = Path('.git/objects')/name[:2]/name[2:]
        raw = loose_bytes(*objects[oid])
        check(path not in original and path in current and current[path][3] == 1
              and state.loose_object(current[path][-1], name, algo) == ('loose', raw),
              ('wrong saved driver object', name))
        added.add(path)
        if path.parent not in original:
            added.add(path.parent)
    return added


def recover(r, algo, command, data, original, before, first, compacted, source, trace, native=FORI):
    saved = saved_objects(r, source, before, algo)

    def retry(root, exe):
        inputs = io_errors.physical_tree(root) if root != r.root else source
        if root != r.root:
            io_errors.check_recovery_copy(source, inputs, 'driver')
        check(index(r, root) == original and (root/'two').read_bytes() == before[OUTPUT][1], 'changed retry input')
        stack, start = late_retry.snapshot(r, algo, root.parent)
        check(stack == first, 'changed retry stack')
        expected = before | {INDEX: (before[INDEX][0], state.index(original[0], root, algo))}
        exact(start, expected, 'copied retry input')
        stages = r.git('ls-files --stage', cwd=root)
        exact(io_errors.physical_tree(r.root), source, 'changed driver source')
        action = 'compact-all' if before[OUTPUT][1] == b'' else 'unchanged'
        with publication(root, inputs, exe, trace, action) as observed, driver_inputs(root, inputs, retry=exe):
            child = copy(r)
            child.env = dict(r.env, **observed)
            p = child.run(command, data, exe=exe, cwd=root)
        published = driver_files(root, algo, inputs, start, saved[0])
        check_retry_index(root, start, algo, published[Path('.git/index')][-1])
        check_output(root)
        end, after = late_retry.snapshot(r, algo, root.parent)
        refused(p, start, after, first, end, compacted, saved)
        tree = r.run('cat-file blob AUTO_MERGE:two', cwd=root)
        check(not tree.returncode and tree.stdout == start[OUTPUT][1]
              and r.git('diff-tree --name-only -r HEAD AUTO_MERGE', cwd=root) == b'two'
              and r.git('ls-files --stage', cwd=root) == stages, 'retry tree or stage mismatch')
        exact(io_errors.physical_tree(root), published, 'changed driver retry during inspection')
        return end, after

    outcomes = []
    for exe in (GIT, native):
        with TemporaryDirectory() as td:
            root = shutil.copytree(r.root, Path(td).resolve()/'repo', symlinks=True)
            outcomes.append(retry(root, exe))
            exact(io_errors.physical_tree(r.root), source, 'changed driver source')
    exact(writers.retry_state(r, algo), before, 'original before retry')
    actual = retry(r.root, r.exe)
    check(outcomes[0] == outcomes[1] == actual, 'different same-input driver retries')


def clean_input(r, initial):
    check(initial[OUTPUT][1] == blob(r, 'HEAD:two') == blob(r, ':two') == b'main\n'
          and not r.git('diff-index --name-only HEAD') and not r.git('ls-files --others --exclude-standard'),
          'dirty driver seed')
    return index(r, r.root), io_errors.physical_tree(r.root)


@contextmanager
def observe(r, inputs, trace, site, *, existing=False):
    action = 'append' if site else 'rewrite'
    with publication(r.root, inputs, r.exe, trace, action, site) as observed, \
            driver_inputs(r.root, inputs, existing=existing):
        yield observed


def finish(r, algo, command, data, initial, clean, tip, original, inputs, trace, p, events, site, prefix, native):
    check(r.exe in (GIT, native) and GIT != native, 'unexpected driver clients')
    check_writes(prefix, events, site, r.exe == GIT)
    check_failure(p, r.root, site, r.exe == GIT)
    first, before, source = interrupted(r, algo, initial, clean, tip, original, inputs, trace, native)
    recover(r, algo, command, data, original, before, first, tables.members(clean), source, trace, native)
    return first


def run(base, algo):
    trace = build_trace(base, io_errors=True)
    for exe in (GIT, FORI):
        require_dynamic(exe, trace, base)
    editor = io_errors.build_control(base)
    tool = shlex.join(['env', *(f'{k}={v}' for k, v in trace.items()), str(editor)])
    seed = Repo(base/'seed', GIT, {}, True, algorithm=algo)

    def trial(exe, site=None):
        with TemporaryDirectory() as td:
            r = Repo(Path(td).resolve(), exe, {}, True, seed=seed)
            command, data = writers.prepare(r, WRITER)
            for name in ('one', 'two'):
                os.utime(r.root/name, (1000000000,)*2)
            r.git('update-index --refresh')
            r.git('branch keep-tip')
            r.git(['config', 'merge.mixed.driver', writers.DRIVER_CHECK + tool + ' resolve %A'])
            if sys.platform == 'darwin' and exe != GIT:
                r.env['OV_PARENT_ONLY'] = '1'
            tip = r.oid()
            initial = writers.retry_state(r, algo)
            original, inputs = clean_input(r, initial)
            with observe(r, inputs, trace, site) as observed:
                p, events = io_errors.run(observed, r.base, r.root, argv(exe, command), r.env, data, site, WRITER,
                                         full=bool(site))
            if not site:
                p.check_returncode()
                writers.check_publication(r, WRITER)
                baseline = writers.retry_state(r, algo)
                objects, tree = resolution(initial, algo)
                exact(baseline['objects'], objects, 'wrong clean driver objects')
                check(r.oid('AUTO_MERGE') == tree, 'wrong clean driver tree')
                return events, baseline
            return finish(r, algo, command, data, initial, clean, tip, original, inputs, trace, p, events, site,
                          git if exe == GIT else native, FORI)

    git, clean = trial(GIT)
    if FORI == GIT:
        return
    native, baseline = trial(FORI)
    exact(baseline, clean, 'driver baseline')
    pairs = schedule(native, git)
    for site, peer in pairs:
        check(trial(GIT, peer) == trial(FORI, site), 'driver first refs, ordered logs or layers differ')
        print('Driver recovery preserved output', site, 'Git', peer, 'full True', flush=True)
    print('Driver recovery counts preserved', len(pairs), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('kind', choices=('sha1-reftable', 'sha256-reftable'))
    with TemporaryDirectory() as temp:
        run(Path(temp).resolve(), parser.parse_args().kind.split('-')[0])
