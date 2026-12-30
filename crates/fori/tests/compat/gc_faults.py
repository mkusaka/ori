"""Bind each GC fault to the last successful expiry manifest replacement."""
import hashlib
import os
import re
import stat
from pathlib import Path
from types import SimpleNamespace

import mixed_packs
import retry_tables as tables
import writers


ROOT = '.git/reftable/'
LIST = ROOT + 'tables.list'
LOCK = LIST + '.lock'
TMP = ROOT + 'tmp'
BASE = ((1, 4),)


def table(bounds):
    low, high = bounds
    return f'{ROOT}0x{low:012x}-0x{high:012x}-#.ref'


def phases(events):
    # Count all closes, even when the tracer selects a particular leaf by name.
    expected = []
    ranges = BASE
    counts = {}

    def site(op, path, phase):
        counts[op] = counts.get(op, 0) + 1
        if op == 'close' and path != LOCK and path.startswith(ROOT):
            counts[path] = counts.get(path, 0) + 1
            nth = counts[path]
        else:
            nth = counts[op]
        expected.append(((op, nth, path), (phase, ranges)))

    for _ in range(3):
        site('write', '.git/gc.pid.lock', 'start')
    site('close', '.git/gc.pid.lock', 'start')
    site('rename', '.git/gc.pid', 'start')
    site('close', LOCK, 'pack-refs')
    for bounds in ((5, 5), (6, 6), (5, 6), (7, 7), (5, 7)):
        compact = bounds[0] != bounds[1]
        phase = 'compact' if compact else 'append'
        if compact:
            for source in reversed(ranges[1:]):
                site('close', table(source)+'.lock', phase)
            site('close', LOCK, phase)
        site('write', TMP, phase)
        for _ in range(3):
            site('write', LOCK, phase)
        site('close', LOCK, phase)
        site('close', TMP, phase)
        site('link', table(bounds), phase)
        site('rename', LIST, phase)
        ranges = (BASE if compact else ranges) + (bounds,)
        if bounds == (5, 5):
            site('close', LOCK, 'idle')

    rest = events[len(expected):]
    if (events[:len(expected)] != [e for e, _ in expected] or not rest
            or rest[0] != ('write', 24, '.git/objects/pack/tmp')
            or any(path.startswith(ROOT) for _, _, path in rest) or len(set(events)) != len(events)):
        raise RuntimeError(('unexpected GC expiry publication trace', events))
    return dict(expected) | dict.fromkeys(rest, ('objects', ranges))


def check_image(clean, actual, ranges):
    if ranges == BASE:
        layers = tables.parts(clean)[:1]
    else:
        layers, _ = tables.gc(clean, ranges)
    if tables.members(actual) != tables.assemble(clean, layers) or actual['references'] != clean['references']:
        raise RuntimeError(('wrong expiry prefix', ranges, [t['range'] for t in tables.parts(actual)]))


def outputs(repo, root, algorithm, image):
    # GC can change storage without changing the set of readable objects.
    # Keep drafts and unrelated files from the original snapshot. Compare
    # complete packs by verified contents, not compression-dependent names.
    if 'error' in image['objects']:
        raise RuntimeError('unreadable GC object inventory')
    layers = tables.members(image)
    fields = {k: v for k, v in image.items() if k != 'references' and k not in layers}
    objects = root/'.git/objects'
    loose = sorted((p.parent.name + p.name, p.lstat().st_mode) for p in objects.glob('??/*'))
    fields['loose objects'] = loose
    directory = objects/'pack'
    packs = list(directory.glob('pack-*.pack'))
    listing = 'repo/.git/objects/info/packs'
    if not packs:
        if listing in fields:
            raise RuntimeError('GC advertised a missing pack')
        return fields
    if len(packs) != 1:
        raise RuntimeError(('unexpected GC pack count', len(packs)))
    pack = packs[0]
    idx, rev = pack.with_suffix('.idx'), pack.with_suffix('.rev')
    modes = tuple(p.lstat().st_mode for p in (pack, idx, rev))
    if not all(stat.S_ISREG(mode) for mode in modes):
        raise RuntimeError('non-regular GC pack component')

    def setup(*args, data=b''):
        # verify-pack delegates to index-pack --verify, including the reverse index.
        return repo.git(['-c', 'pack.writeReverseIndex=true', *args], data, cwd=root)

    peer = SimpleNamespace(base=root.parent, algo=algorithm, setup=setup)
    _, rows = mixed_packs.member(peer, idx.name)
    fields['installed pack'] = modes, tuple(oid for oid, _ in rows)
    if listing in fields:
        mode, raw = fields[listing]
        if raw != f'P {pack.name}\n\n'.encode():
            raise RuntimeError('GC advertised the wrong pack')
        fields[listing] = mode, fields['installed pack']
    return fields


def physical(root):
    # The tiny GC fixture has no shared files or symlinks. An alias can
    # let maintenance on a copy change the next trial's input.
    from io_errors import physical_tree
    if not stat.S_ISDIR(root.lstat().st_mode):
        raise RuntimeError('invalid GC recovery root')
    image = physical_tree(root)
    if not image or any(entry[3] not in (None, 1) for entry in image.values()):
        raise RuntimeError('missing or shared GC recovery input')
    return image


def check_copy(original, root):
    # Across copies only device and inode may differ. Object membership
    # alone hides changes to compressed bytes and even entire repacks.
    from io_errors import check_recovery_copy
    copied = physical(root)
    check_recovery_copy(original, copied, 'GC')
    return copied


def check_source(original, root):
    if physical(root) != original:
        raise RuntimeError('GC recovery changed interrupted source')


def check_maintenance(before, root):
    # Only reftable members and the manifest may move during pack-refs.
    from state import TABLE

    def unchanged(image):
        return {path: entry for path, entry in image.items()
                if str(path.parent) != '.git/reftable'
                or (path.name != 'tables.list' and not TABLE.fullmatch(os.fsencode(path.name)))}

    if unchanged(physical(root)) != unchanged(before):
        raise RuntimeError('GC maintenance replaced non-table input')


def pack_image(repo):
    # Same native fixture and deterministic pack names, including before the
    # index is linked. An unindexed pack is invisible to cat-file and fsck.
    result = {}
    for path in repo.packs.iterdir():
        info = path.lstat()
        if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
            raise RuntimeError(('unexpected GC pack entry', path.name))
        result[path.name] = info.st_mode, path.read_bytes()
    return result


ADS = ('info/refs', 'objects/info/packs', 'objects/info/commit-graph')


def draft_unwind(site):
    return site is not None and site[0] == 'close' and site[1] in (20, 21) and site[2] == '.git/objects/pack/tmp'


def check_drafts(repo, events, pack, site):
    # A failed pack or reverse-index close leaves the remaining drafts open.
    # They must be unlinked before close, not published or silently dropped.
    from io_errors import records
    after_pack = site and site[0] == 'write' and site[1] > 28
    if site and not after_pack and site[2] != '.git/objects/pack/tmp':
        return
    sizes = {name.rsplit('.', 1)[1]: len(data) for name, (_, data) in pack.items()}
    roles = ('pack', 'rev', 'idx')
    if len(pack) != 3 or set(sizes) != set(roles) or len(set(sizes.values())) != 3:
        raise RuntimeError('ambiguous GC draft lengths')
    expected = [('write', 24+i, role) for i, role in enumerate(roles)]
    for i, role in enumerate(roles):
        expected.extend([('fsync', 1+i, role), ('close', 20+i, role)])
    expected.extend([('write', 27, 'keep'), ('write', 28, 'keep'), ('close', 23, 'keep')])
    unwind = draft_unwind(site)
    if site:
        last = 22 if unwind else site[1]
        if after_pack:
            last = 28
        expected = [row for row in expected if row[0] == site[0] and row[1] <= last]
    names = {}
    pid = None
    seen = 0
    raw = records(repo.base/'io.log', repo.root)
    for (op, nth, target), (tag, path) in zip(events, raw, strict=True):
        if target != '.git/objects/pack/tmp':
            continue
        if seen >= len(expected) or (op, nth) != expected[seen][:2]:
            raise RuntimeError(('shifted GC draft operation', op, nth))
        role = expected[seen][2]
        match = re.fullmatch(r'\.git/objects/pack/tmp_fori_([1-9][0-9]*)_[0-9]+', path)
        if not match or (pid and pid != match[1]):
            raise RuntimeError(('unexpected GC draft path', path))
        pid = match[1]
        if names.setdefault(role, path) != path or len(set(names.values())) != len(names):
            raise RuntimeError(('changed GC draft identity', role, path))
        if role == 'keep':
            message = len('fori repack in progress pid ' + pid)
            size = {27: message, 28: 1, 23: message + 1}[nth]
        else:
            size = sizes[role]
        action = 'close:unlinked' if unwind and nth > site[1] else op
        if tag != f'{action}:{size}':
            raise RuntimeError(('wrong GC draft length', role, op, nth, size, tag))
        seen += 1
        if site and not unwind and (op, nth, target) == site[:3]:
            break
    if seen != len(expected) or (site and (not seen or expected[-1][:2] != (site[0], last))):
        raise RuntimeError(('incomplete GC draft trace', site, seen))


def git_pack_cut(events, site, result):
    # A persistent write fault can reach the pack writer after expiry. Its
    # first body write is then earlier than in the uninterrupted Git trace.
    _, nth, _, code = site
    tail = []
    if nth in (5, 7, 8, 10):
        index = 6 if nth in (5, 7) else 7
        tail.append(table((index, index)).removesuffix('.ref')+'.temp')
    elif nth not in (11, 13, 14, 16):
        raise RuntimeError(('unexpected Git expiry cut', site))
    tail.append('.git/objects/pack/tmp_pack_#')
    expected = [('write', n, path) for n, path in enumerate(tail, nth+1)]
    if (events[nth-1:] != [site[:3], *expected] or result.returncode != 128 or result.stdout
            or not result.stderr.startswith(b'error: failed to run reflog\n')):
        raise RuntimeError(('wrong Git post-expiry write sequence', site, events[nth-1:], result.returncode))
    return (*expected[-1], code)


def git_drafts(repo, algorithm, events, pack, site, *, expiry_failure=None):
    # Each Git component has two writes to the same path. The checksum is
    # a separate cut, not another chance to inject the first body write.
    from io_errors import records
    directory = '.git/objects/pack/'
    first = 17
    if expiry_failure is not None:
        site = git_pack_cut(events, site, expiry_failure)
        first = site[1]
    elif site and not site[2].startswith(directory+'tmp_'):
        return None
    width = hashlib.new(algorithm).digest_size
    stem = next((name[:-5] for name in pack if name.endswith('.pack')), '')
    if not stem or set(pack) != {stem+ext for ext in ('.pack', '.idx', '.rev')}:
        raise RuntimeError('incomplete Git GC pack baseline')
    expected = []
    for i, role in enumerate(('pack', 'idx', 'rev')):
        mode, data = pack[stem+'.'+role]
        body = data[:-width]
        if not body or hashlib.new(algorithm, body).digest() != data[-width:]:
            raise RuntimeError(('wrong Git GC checksum', role))
        target = directory+'tmp_'+role+'_#'
        for op, nth, length, before in [('write', first+2*i, len(body), b''), ('write', first+1+2*i, width, body),
                                        ('fsync', 1+i, len(data), data), ('close', 19+i, len(data), data)]:
            if not site or op == site[0]:
                expected.append(((op, nth, target), f'{op}:{length}', mode, before, data))
    paths = {}
    prefix = {}
    raw = records(repo.base/'io.log', repo.root)
    seen = 0
    for event, (tag, path) in zip(events, raw, strict=True):
        if not event[2].startswith(directory+'tmp_'):
            continue
        if seen >= len(expected) or (event, tag) != expected[seen][:2]:
            raise RuntimeError(('shifted Git GC draft', event, tag))
        _, _, mode, before, data = expected[seen]
        seen += 1
        if paths.setdefault(event[2], path) != path or path[:-6]+'#' != event[2]:
            raise RuntimeError(('changed Git GC draft name', event, path))
        leaf = Path(path).relative_to(directory)
        if site and event == site[:3]:
            if event[0] != 'write':
                return None
            if expiry_failure is not None:
                fatal = b"fatal: sha1 file '"+os.fsencode(path)+b"' write error. Out of diskspace"
                if expiry_failure.stderr.splitlines()[1:2] != [fatal]:
                    raise RuntimeError(('wrong Git post-expiry pack error', site, path))
            prefix[leaf] = mode, 1, before
            actual = physical(repo.packs)
            if {k: v[2:] for k, v in actual.items()} != prefix:
                raise RuntimeError(('wrong interrupted Git GC drafts', site, sorted(actual)))
            return actual
        prefix[leaf] = mode, 1, data
    if site or seen != len(expected):
        raise RuntimeError(('incomplete Git GC draft trace', site, seen))


def check_git_retry(repo, pack, drafts):
    actual = physical(repo.packs)
    for name, (mode, data) in pack.items():
        current = actual.pop(Path(name), None)
        if not current or current[2:] != (mode, 1, data):
            raise RuntimeError(('wrong Git GC retry component', name))
    if actual != drafts:
        raise RuntimeError('changed Git GC draft across retry')


def storage_plan(events, clean, pack):
    name, = [key for key in pack if key.endswith('.pack')]
    stem = name.removesuffix('.pack')
    if (set(pack) != {name, stem+'.rev', stem+'.idx'}
            or clean['repo/.git/objects/info/packs'][1] != f'P {name}\n\n'.encode()):
        raise RuntimeError('incomplete GC pack baseline')
    # Bind later stages to the successful publications *before* each cut.
    # The transient keep is released on failure, even after its link.
    expected = [('link', '.git/objects/pack/'+stem+ext) for ext in ('.pack', '.keep', '.rev', '.idx')]
    expected += [('rename', '.git/'+p) for p in ADS]
    plan = {}
    installed = {}
    published = 0
    for event in events:
        plan[event] = installed, published
        op, _, path = event
        if op not in ('link', 'rename') or path.startswith(ROOT) or path == '.git/gc.pid':
            continue
        if not expected or (op, path) != expected.pop(0):
            raise RuntimeError(('out of order GC publication', event))
        if op == 'rename':
            published += 1
        elif not path.endswith('.keep'):
            leaf = path.removeprefix('.git/objects/pack/')
            installed = installed | {leaf: pack[leaf]}
    if expected:
        raise RuntimeError(('incomplete GC publication trace', expected))
    return plan


def check_storage(repo, clean, image, loose, expected, site):
    from upkeep_late_gc import loose_inputs
    installed, published = expected
    if pack_image(repo) != installed:
        raise RuntimeError(('wrong interrupted pack inventory', site))
    indexed = any(name.endswith('.idx') for name in installed)
    if not loose or loose_inputs(repo) != ({} if indexed else loose):
        raise RuntimeError(('wrong loose object generations', site))
    # Pack components are checked above even when the snapshot groups them
    # as object storage. Only the published server files may be present.
    def unrelated(state):
        layers = tables.members(state)
        return {k: v for k, v in state.items() if k not in layers and not k.startswith(mixed_packs.PREFIX)}

    fields = unrelated(clean)
    for path in ADS[published:]:
        del fields['repo/.git/'+path]
    actual = unrelated(image)
    if fields != actual:
        changed = sorted(k for k in fields.keys() | actual.keys() if fields.get(k) != actual.get(k))
        raise RuntimeError(('wrong GC publication prefix', site, changed))


def check_retried(repo, clean, pack):
    from upkeep_late_gc import loose_inputs
    if pack_image(repo) != pack or loose_inputs(repo):
        raise RuntimeError('incomplete GC storage after retry')
    for name in ADS:
        path = repo.dot/name
        try:
            info = path.lstat()
        except FileNotFoundError as exc:
            raise RuntimeError(('missing GC output after retry', name)) from exc
        if (not stat.S_ISREG(info.st_mode) or info.st_nlink != 1
                or (info.st_mode, path.read_bytes()) != clean['repo/.git/'+name]):
            raise RuntimeError(('wrong GC output after retry', name))


def check_writes(rows, site):
    # The injected trace selects writes only. A clean trace also includes
    # barriers and publication calls, so its row numbers are not write ordinals.
    _, nth, target, _ = site
    pack = '.git/objects/pack/tmp'
    plan = (['.git/gc.pid.lock']*3 + [TMP, LOCK, LOCK, LOCK]*5 + [pack]*5
            + ['.git/info/tmp', '.git/objects/info/tmp', '.git/objects/info/commit-graph.lock'])
    if not 1 <= nth <= len(plan) or plan[nth-1] != target or len(rows) < nth:
        raise RuntimeError(('wrong GC write cut', site, len(rows)))
    pid = None
    drafts = set()
    for n, (tag, path) in enumerate(rows[:nth], 1):
        expected = plan[n-1]
        if expected.endswith('/tmp'):
            match = re.fullmatch(re.escape(expected)+r'_fori_([1-9][0-9]*)_([0-9]+)', path)
            if not match or (pid and pid != match[1]):
                raise RuntimeError(('wrong GC write draft', n, path))
            pid = match[1]
            # Only the keep message and its newline share a draft.
            if (match[2] in drafts) != (n == 28) or (n == 28 and rows[n-2][1] != path):
                raise RuntimeError(('reused or split GC write draft', n, path))
            drafts.add(match[2])
        elif path != expected:
            raise RuntimeError(('shifted GC write', n, path))
        valid = re.fullmatch(r'write:[1-9][0-9]*', tag) if expected == pack else tag == 'write'
        if not valid:
            raise RuntimeError(('wrong GC write operation', n, tag))
    # A buffered pack flush can be repeated once on drop, never redirected.
    if rows[nth:]:
        if nth != 24 or rows[nth:] != [rows[nth-1]]:
            raise RuntimeError(('unexpected writes after GC failure', site, rows[nth:nth+2]))
        print('repeated private GC pack write after failure', site, flush=True)


def write_error(root, result, site, phase, ranges):
    from io_errors import file_error
    from state import TABLE
    _, nth, target, code = site
    if phase == 'start':
        action, path = b'write gc.pid', root/'.git/gc.pid'
    elif target == TMP:
        # The failed write names the intended member, not its temporary file.
        high = ranges[-1][1] + (phase == 'append')
        low = 5 if phase == 'compact' else high
        name = result.stderr.rpartition(b'/reftable/')[2].partition(b"'")[0]
        match = TABLE.fullmatch(name)
        if not match or match[1] != f'0x{low:012x}-0x{high:012x}-'.encode():
            raise RuntimeError(('wrong GC write range', site, name))
        action, path = b'write reftable', root/ROOT/os.fsdecode(name)
    elif target == LOCK:
        action, path = b'write tables.list', root/LOCK
    elif nth == 24:
        action, path = b'write pack', 'output'
    elif nth <= 28:
        action, path = b'receive pack', 'pack'
    else:
        action = b'write graph' if nth == 31 else b'write server info'
        path = root/'.git'/ADS[nth-29]
    return file_error(action, path, code)


def check_stop(root, result, site, path, phase, ranges):
    from io_errors import file_error
    op, _, target, code = site
    if op == 'write':
        error = write_error(root, result, site, phase, ranges)
    else:
        action = {'fsync': b'sync', 'close': b'close', 'rename': b'rename to', 'link': b'link'}[op]
        if op == 'fsync' and target == '.git/objects/info/commit-graph.lock':
            action, path = b'sync graph', path.removesuffix('.lock')
        error = file_error(action, root/path, code)
    published = phase in ('compact', 'idle')
    expected = tables.compaction_notice(root) if published else b''
    if published or phase == 'append':
        # A failed append names the next log, a failed compaction the one just published.
        completed = ranges[-1][1]-4
        if completed:
            step = completed if published else completed+1
            name = tables.LOGS[step-1].decode()
            outcome = 'was published' if published else 'failed'
            expected += f"warning: reflog edit {step} of 3 for '{name}' {outcome}; inspect the logs before retrying\n".encode()
        expected += b'error: gc: preflight and pack-refs completed; reflog expiry failed; repack and prune not run\n'
    elif phase == 'pack-refs':
        expected += b'error: gc: preflight completed; pack-refs failed; reflog expiry, repack and prune not run\n'
    expected += b'fatal: '+error+b'\n'
    if result.returncode != 128 or result.stdout or result.stderr != expected:
        raise RuntimeError(('wrong GC stop', site, phase, result.returncode, result.stderr[:500]))


def check_retry_image(clean, actual, ranges):
    # A new GC expires all three logs again. It cannot reuse the update
    # numbers of already published edits, even when their logs are empty.
    if ranges == BASE:
        expected = tables.members(clean)
    else:
        _, layers = tables.gc(clean, ranges)
        expected = tables.assemble(clean, layers)
    if tables.members(actual) != expected:
        raise RuntimeError(('wrong GC retry layers', ranges))
    tables.verify_image(clean, actual, expected)


def retained(image):
    # Only storage, the advertisements and reftable members participate in GC.
    return {p: entry for p, entry in image.items()
            if not p.is_relative_to('.git/objects') and p.parent != Path('.git/reftable')
            and p != Path('.git/info/refs')}


class Expiry:
    def __init__(self, r, stack):
        from upkeep_late_gc import loose_inputs
        self.loose = loose_inputs(r)
        self.original = retained(physical(r.root))
        writers.check_listed_tables(r)
        self.manifest = r.dot/'reftable/tables.list'
        name, = self.manifest.read_text().splitlines()
        self.base = self.manifest.parent/name
        self.pins = []
        for path in (self.base, self.manifest):
            held = stack.enter_context(path.open('rb'))
            self.pins.append((path, held, held.read()))

    def check(self, r, algorithm, expectation, result, site):
        clean, (phase, ranges), storage = expectation
        writers.check_listed_tables(r)
        for path, held, data in self.pins:
            replaced = path == self.manifest and ranges != BASE
            same = os.path.samestat(path.stat(), os.fstat(held.fileno()))
            held.seek(0)
            if same == replaced or held.read() != data:
                raise RuntimeError(('changed GC input or wrong manifest generation', site, path.name))
        image = writers.retry_state(r, algorithm)
        check_image(clean, image, ranges)
        check_storage(r, clean, image, self.loose, storage, site)
        if phase in ('compact', 'idle'):
            tables.compaction_diagnostic(result, 'gc-full', site)
        elif b'automatic reftable compaction failed' in result.stderr:
            raise RuntimeError(('spurious compaction warning', phase, site))
        if phase in ('append', 'idle', 'compact', 'pack-refs'):
            stage = (b'preflight completed; pack-refs failed; reflog expiry, repack and prune not run'
                     if phase == 'pack-refs' else b'preflight and pack-refs completed; reflog expiry failed; repack and prune not run')
            if (result.returncode != 128 or result.stderr.splitlines().count(b'error: gc: '+stage) != 1
                    or os.strerror(site[3]).encode() not in result.stderr):
                raise RuntimeError(('wrong GC failure stage', phase, site, result.returncode, result.stderr[:500]))
        from io_errors import records
        rows = list(records(r.base/'io.log', r.root))
        if site[0] == 'write':
            check_writes(rows, site)
        check_stop(r.root, result, site, rows[site[1]-1][1], phase, ranges)
        self.interrupted = physical(r.root)
        if retained(self.interrupted) != self.original:
            raise RuntimeError(('changed retained GC input', site))
        print('verified GC expiry prefix', phase, ranges, site, flush=True)

    def check_retry(self, r, algorithm, expectation, retry):
        clean, (_, ranges), _ = expectation
        if retry.returncode or retry.stdout or retry.stderr:
            raise RuntimeError(('unexpected quiet GC retry', retry.returncode, retry.stderr[:240]))
        writers.check_listed_tables(r)
        check_retry_image(clean, writers.retry_state(r, algorithm), ranges)
        if retained(physical(r.root)) != self.original:
            raise RuntimeError('changed retained GC files after retry')
