"""Supplemental GC recovery evidence. Never substitutes for an ordinary site result."""
import argparse
from contextlib import ExitStack, contextmanager
import errno
import os
import re
from pathlib import Path
from tempfile import TemporaryDirectory

import gc_faults
import io_errors
import late_retry
from overlap import FORI, GIT, Repo, argv, build_trace, check, require_dynamic
import retry_tables
import upkeep_expiry as expiry
import upkeep_faults as upkeep
import upkeep_late_gc as late
import writers


WRITER = expiry.WRITER
SERVER = {29: 'info/refs', 30: 'objects/info/packs'}


def check_server_trace(git):
    # Two advertised refs and one pack plus its terminating blank line. A
    # missing second call can otherwise leave both first-call matches intact.
    tail = [event for event in git if event[0] == 'write' and event[1] >= 23]
    expected = [('write', n, '.git/'+late_retry.GC_OUTPUTS[output])
                for n, output in enumerate((29, 29, 30, 30, 31, 31), 23)]
    check(tail == expected, ('unexpected Git server and graph writes', tail))


def server_rows(repo, events, mode, site, clean):
    expected = []
    nth = 0
    for number, name in enumerate(clean, 1):
        lines = clean[name].splitlines(keepends=True)
        check(len(lines) == 2, ('wrong server fixture', name))
        for i, line in enumerate(lines):
            nth += 1
            formatted = mode == 'forced' or (mode == 'empty' and i == 1)
            tag = 'write:format' if formatted else f'write:buffer:{len(line)}'
            expected.append((('write', nth, str(name)+'_#'), tag))
            if site and nth == site[1]:
                # Git stops generating this file but still attempts the other.
                break
        if not site and mode != 'existing':
            expected.append((('rename', number, str(name)), 'rename'))
    check(events == [event for event, _ in expected], ('wrong server operations', mode, site, events))
    drafts = {}
    raw = io_errors.records(repo.base/'io.log', repo.root)
    for ((op, _, name), tag), (actual, path) in zip(expected, raw, strict=True):
        check(actual == tag, ('wrong server write method', mode, site, actual, tag))
        if op == 'write':
            check(path[:-6]+'#' == name and drafts.setdefault(name, path) == path,
                  ('changed server draft', name, path))


def server_trial(trace, repo, mode, site, clean):
    if mode in ('empty', 'suffix'):
        for name, data in clean.items():
            (repo.root/name).write_bytes(b'' if mode == 'empty' else data+b'\n')
    before = gc_faults.physical(repo.root)
    command = argv(GIT, 'update-server-info' + (' -f' if mode == 'forced' else ''))
    env = dict(repo.env, OV_IO_SERVER_INFO='rows')
    target = site[2].removesuffix('_#') if site else None
    with ExitStack() as stack:
        # Keep both old inodes live, even when both publications are expected.
        for name in clean:
            stack.enter_context((repo.root/name).open('rb'))
        result, events = io_errors.run(trace, repo.base, repo.root, command, env, b'', site, WRITER)
        message = f'error: unable to update {target}: {os.strerror(site[3])}\n'.encode() if site else b''
        check(result.returncode == int(bool(site)) and not result.stdout and result.stderr == message,
              ('wrong server result', mode, site, result.returncode, result.stdout[:160], result.stderr[:160]))
        server_rows(repo, events, mode, site, clean)
        after = gc_faults.physical(repo.root)
        for name, data in clean.items():
            if mode == 'existing' or str(name) == target:
                continue
            old, new = before.pop(name), after.pop(name, None)
            check(new and new[:2] != old[:2] and new[2:] == (*old[2:4], data),
                  ('wrong server publication', mode, site, name))
        check(before == after, ('changed server input', mode, site))


def server_controls(trace, repo):
    original = gc_faults.physical(repo.root)
    names = [Path('.git')/name for name in SERVER.values()]
    clean = {name: original[name][-1] for name in names}
    check(not any(str(path).startswith(str(name)+'_') for name in names for path in original), 'leaked server draft')
    sites = [('write', n, '.git/'+late_retry.GC_OUTPUTS[output], errno.EIO if n % 2 else errno.ENOSPC)
             for n, output in enumerate((29, 29, 30, 30), 1)]
    for mode in ('existing', 'forced', 'empty', 'suffix'):
        for site in [None, *sites]:
            with TemporaryDirectory(dir=repo.base) as td:
                copy = Repo(Path(td), GIT, {}, True, seed=repo)
                gc_faults.check_copy(original, copy.root)
                server_trial(trace, copy, mode, site, clean)
                gc_faults.check_source(original, repo.root)
    print('PASS Git server writes existing 4 forced 4', flush=True)


def schedule(native, git, pins):
    check_server_trace(git)
    phases = gc_faults.phases(native)
    peers = late_retry.plan(WRITER, native, git, ())
    selected = [e for e in native if e[0] == 'write' and (8 <= e[1] <= 23 or e[1] in SERVER)]
    check(len(selected) == 18 and all(peers[e] for e in selected), 'missing GC counterpart')
    check({e for e, peer in peers.items() if not peer} == set(pins) and len(pins) == 2, 'unverified private writes')
    check_pairs(selected, peers, phases)
    for event in selected + pins:
        other = peers[event]
        faults = [(errno.EIO, False), (errno.ENOSPC, False)]
        if not other:
            faults.append((errno.ENOSPC, True))
        for error, full in faults:
            yield (*event, error), (*other, error) if other else None, full, phases[event]


def check_pairs(selected, peers, phases):
    # Only the three writes of a single native manifest share a Git trial.
    groups = {}
    for event in selected:
        groups.setdefault(peers[event], []).append(event)
    for peer, events in groups.items():
        if peer[2] == gc_faults.LOCK:
            check(len(events) == 3 and all(e[2] == gc_faults.LOCK and phases[e] == phases[events[0]] for e in events),
                  ('wrong Git manifest group', peer, events))
        else:
            check(len(events) == 1 and events[0][2] != gc_faults.LOCK, ('reused Git write', peer, events))


def stopped(proc, site, phase, before, actual, clean):
    action, ranges = phase
    gc_faults.check_image(clean, actual, ranges)
    step, name = 0, ''
    if action in ('append', 'compact'):
        step = ranges[-1][1] - 4 + (action == 'append')
        name = retry_tables.LOGS[step-1].decode()
        check(b'reflog expiry failed; repack and prune not run' in proc.stderr, 'missing GC stage')
    elif site[1] in SERVER:
        check(b'cannot write server info ' in proc.stderr and b'/.git/'+SERVER[site[1]].encode()+b"'" in proc.stderr,
              'wrong server information output')
    late.diagnostic(proc, site, step, name, action == 'compact')
    expected = expiry.non_tables(before)
    if site[1] == 30:
        expected['repo/.git/info/refs'] = clean['repo/.git/info/refs']
    check(expiry.non_tables(actual) == expected, 'unexpected output before recovery')


def completed(repo, image, *, failed_packs=False):
    # Compression is not fixed. Require the exact advertised pack, then compare its membership.
    pack, = repo.packs.glob('*.pack')
    fields = expiry.non_tables(image)
    key = 'repo/.git/objects/info/packs'
    if failed_packs:
        check(key not in fields, 'published failed pack advertisement')
        mode = None
    else:
        mode, data = fields.pop(key)
        check(data == f'P {pack.name}\n\n'.encode(), 'wrong advertised pack')
    return fields, mode, upkeep.result(repo)


def git_layers(clean, phase):
    # A failed append leaves that log live. Compaction failures leave the
    # append installed; a subsequent append can compact the whole suffix.
    action, published = phase
    end = published[-1][1]
    skip = None
    if action == 'append':
        check(end in (5, 6), ('unexpected interrupted append', phase))
        skip = retry_tables.LOGS[end - 4]
        ranges = gc_faults.BASE + ((5, 6),)
    elif action == 'compact' and end == 7:
        ranges = published
    else:
        check((action, end) in (('compact', 6), ('objects', 7)), ('unexpected expiry counterpart', phase))
        ranges = gc_faults.BASE + ((5, 7),)
    first, retry = retry_tables.gc(clean, ranges, skipped=skip)
    repaired = first if skip else retry_tables.parts(clean)
    return first, repaired, retry


def check_layers(clean, physical, expected, stage):
    mode, names = clean[retry_tables.LIST]
    bits = clean[retry_tables.ROOT + names.decode().splitlines()[0]][0]
    check(physical == (mode, [(bits, layer) for layer in expected]),
          ('wrong Git input layers', stage, expiry.ranges(physical), [layer['range'] for layer in expected]))


def git_diagnostic(proc, site):
    if site[1] in (23, 25):
        target = SERVER[29 if site[1] == 23 else 30]
        check(site[2] == '.git/'+target+'_#', ('wrong Git server site', site))
        message = f'error: unable to update .git/{target}: {os.strerror(site[3])}'.encode()
    else:
        message = b'error: failed to run reflog'
    check(proc.returncode == 0 and not proc.stdout and proc.stderr == message+b'\n',
          ('unexpected Git GC diagnostic', site, proc.returncode, proc.stderr[:200]))


def git_outputs(proc, site, outputs, actual):
    git_diagnostic(proc, site)
    fields, mode, result = outputs
    expected = fields.copy()
    if site[1] == 23:
        del expected['repo/.git/info/refs']
    elif site[1] == 25:
        mode = None
    if actual[:2] != (expected, mode) or actual[2][:4] != result[:4]:
        changed = sorted(k for k in expected.keys() | actual[0].keys() if expected.get(k) != actual[0].get(k))
        raise AssertionError(('wrong Git GC output', site, changed, 'pack mode', actual[1], mode,
                              'membership differs', actual[2][:4] != result[:4]))


def stop_peer(site, full):
    # A persistent fault also hits later Git writes. It is never an early stop.
    op, n, path, error = site
    if full or op != 'write' or error not in (errno.EIO, errno.ENOSPC):
        return None
    if 8 <= n <= 23:
        group, offset = divmod(n-8, 4)
        lo, hi = ((6, 6), (5, 6), (7, 7), (5, 7))[group]
        expected = gc_faults.LOCK if offset else gc_faults.TMP
        ordinal = 5 + 3*group + (2 if offset else 0)
        target = gc_faults.LOCK if offset else gc_faults.table((lo, hi)).replace('#.ref', '#.temp')
    elif n in SERVER:
        expected = '.git/info/tmp' if n == 29 else '.git/objects/info/tmp'
        ordinal = 23 if n == 29 else 25
        target = '.git/'+SERVER[n]+'_#'
    else:
        return None
    check(path == expected, ('wrong GC stop path', site))
    return 'write', ordinal, target, error


EARLY = 'GC stopped earlier'
EXPIRY = 'GC stopped before repack'
DRAFT = 'GC draft retired'
PRIVATE = 'GC no Git counterpart, failed before publication'


def classification(site, full):
    op, n, path, error = site
    peer = stop_peer(site, full)
    if peer:
        return EARLY, peer
    if op != 'write' or error not in (errno.EIO, errno.ENOSPC) or (full and error != errno.ENOSPC):
        return None
    if full and 8 <= n <= 23:
        return EXPIRY, stop_peer(site, False)
    if 24 <= n <= 28:
        check(path == '.git/objects/pack/tmp', ('wrong GC draft path', site))
        if n >= 27:
            return PRIVATE, None
        ordinal, role = ((17, 'pack'), (21, 'rev'), (19, 'idx'))[n-24]
        return DRAFT, ('write', ordinal, '.git/objects/pack/tmp_'+role+'_#', error)
    return None


def draft_fields(proc, site, drafts):
    # git_drafts has checked every byte against the uninterrupted Git pack.
    # Bind the diagnostic and all three normalized images to those exact files.
    from state import TEMP
    check(proc.returncode == 128 and not proc.stdout and drafts, ('missing failed Git draft', site))
    expiry_cut = site[1] < 17
    count = 1 if expiry_cut else {17: 1, 19: 2, 21: 3}[site[1]]
    roles = ('pack', 'idx', 'rev')[:count]
    fields = {}
    for role in roles:
        leaf, = [p for p in drafts if re.fullmatch('tmp_'+role+r'_[a-zA-Z0-9]{6}', str(p))]
        _, _, mode, links, data = drafts[leaf]
        check(links == 1 and bool(data) == (role != roles[-1]), ('wrong Git draft prefix', site, role))
        name = 'repo/.git/objects/pack/'+str(leaf)
        if TEMP.search(name):
            name = name[:-6]+'<random>'
            fields[name] = [(mode, data)]
        else:
            fields[name] = mode, data
    error = (b'. Out of diskspace' if site[3] == errno.ENOSPC else b': '+os.strerror(site[3]).encode())
    prefix = b'error: failed to run reflog\n' if expiry_cut else b''
    fatal = b"fatal: sha1 file '.git/objects/pack/"+os.fsencode(leaf)+b"' write error"+error
    check(len(fields) == len(drafts) and proc.stderr == prefix+fatal+b'\nerror: failed to run (null)\n',
          ('unexpected Git GC draft failure', site, proc.stderr[:200]))
    return fields


def check_stop(clean, reference, initial, phase, native, git, site, peer, full):
    # Neither a successful retry nor matching final objects prove the interrupted
    # states. Check both clients against their own predicted expiry sequences.
    case = classification(site, full)
    check(case and case[1] == peer and (git is None) == (case[0] == PRIVATE), ('wrong GC stop counterpart', site, peer))
    label, _ = case
    check((native.status, native.retry_status) == (128, 0)
          and (git is None or (git.status, git.retry_status) == (0 if label == EARLY else 128, 0)),
          ('wrong GC stop statuses', site))
    check(reference.refs == clean['references'] and reference.layers == retry_tables.members(clean)
          and not reference.logs and reference.outputs and 'installed pack' in reference.outputs,
          'wrong clean GC reference')
    check(initial.refs == reference.refs and initial.layers == retry_tables.assemble(clean, retry_tables.parts(clean)[:1])
          and initial.outputs and initial.outputs.get('loose objects') and 'installed pack' not in initial.outputs
          and {row.partition(b'@{')[0] for row in initial.logs.splitlines()} == set(retry_tables.LOGS),
          'wrong GC stop input')
    # Even matching clean runs cannot authorize losing a loose input.
    objects = initial.outputs['objects']
    check(objects and reference.outputs['objects'] == objects and not reference.outputs['loose objects']
          and [name.encode() for name, _ in initial.outputs['loose objects']] == sorted(objects)
          and sorted(oid.hex().encode() for oid in reference.outputs['installed pack'][1]) == sorted(objects),
          'wrong GC stop object inventory')
    # The clean trace fixes the exact prefix at each write, including split
    # layers whose last update number alone would also fit a compacted list.
    prefixes = [('append', ((5, 5),)), ('compact', ((5, 5), (6, 6))),
                ('append', ((5, 6),)), ('compact', ((5, 6), (7, 7))), ('objects', ((5, 7),))]
    action, suffix = prefixes[4 if site[1] >= 24 else (site[1]-8)//4]
    ranges = gc_faults.BASE + suffix
    check(phase == (action, ranges), ('wrong GC stop phase', site, phase))
    end = ranges[-1][1]
    stopped, retried = retry_tables.gc(clean, ranges)
    repaired, _ = retry_tables.gc(clean, gc_faults.BASE + ((5, end),))
    layers = stopped, repaired, retried
    expired = retry_tables.LOGS[:end-4]
    files = initial.outputs
    if site[1] in SERVER:
        files = reference.outputs.copy()
        for name in gc_faults.ADS[site[1]-29:]:
            del files['repo/.git/'+name]

    def verify(outcome, sequence, removed, outputs, final):
        visible = expiry.visible_before_retry(initial.logs+b'\n', [(name, None) for name in removed]).rstrip(b'\n')
        for i, state in enumerate((outcome.first, outcome.maintenance, outcome.retry)):
            expected = late_retry.State(reference.refs, retry_tables.assemble(clean, sequence[i]),
                                        b'' if i == 2 else visible, final if i == 2 else outputs)
            check(state == expected, ('wrong GC stop state', site, 'Git' if outcome is git else 'native', i))

    verify(native, layers, expired, files, reference.outputs)
    if label == EARLY:
        git_expired = list(retry_tables.LOGS)
        if action == 'append':
            del git_expired[end-4]
        git_files = reference.outputs.copy()
        if site[1] in SERVER:
            del git_files['repo/.git/'+SERVER[site[1]]]
        verify(git, git_layers(clean, phase), git_expired, git_files, reference.outputs)
    elif git is not None:
        # Persistent errors also block subsequent expiry writes. Only the
        # checked Git drafts may differ, and they must survive the retry.
        check(git.drafts and not git.drafts.keys() & (files.keys() | reference.outputs.keys()),
              ('missing or overlapping GC drafts', site))
        verify(git, layers, expired, files | git.drafts, reference.outputs | git.drafts)
    return case


@contextmanager
def prior_manifest(repo, before):
    # All selected stops are after the first append. A valid final stack
    # cannot show whether GC overwrote the old list before replacing it.
    path = Path(gc_faults.LIST)
    original = before[path]
    with (repo.root/path).open('rb') as held:
        info = os.fstat(held.fileno())
        check((info.st_dev, info.st_ino, info.st_mode, info.st_nlink, held.read()) == original,
              'changed GC manifest before command')
        yield
        held.seek(0)
        info = os.fstat(held.fileno())
        check(info.st_nlink == 0 and info.st_mode == original[2] and held.read() == original[-1],
              'GC modified or retained original manifest')


def recovery_files(before, after, *, native, packed=True):
    # Expiry may compact a subset of the stack. Members common to the two
    # manifests and unrelated files must keep their original generations.
    changes = retry_tables.table_changes(before, after)
    pack = Path('.git/objects/pack')
    if packed:
        installed, = [p for p in after if p.parent == pack and p.suffix == '.pack']
        components = {installed.with_suffix(ext) for ext in ('.pack', '.idx', '.rev')}
        check({p for p in after if p.parent == pack} == components, 'wrong recovery pack files')
        # Git repacks an already packed input. Native GC reuses it. Verify
        # contents and modes independently of compression in gc_faults.outputs.
        if not native:
            changes.update(p for p in before if p.parent == pack)
        changes.update(components - before.keys())
        changes.update({Path('.git')/name for name in gc_faults.ADS} - before.keys())
        changes.update(p for p in before.keys() - after.keys() if re.fullmatch(
            r'\.git/objects/[0-9a-f]{2}(/[0-9a-f]{38}|/[0-9a-f]{62})?', str(p)))
    for path in (before.keys() | after.keys()) - changes:
        old, new = before.get(path), after.get(path)
        if old == new:
            continue
        if packed and path == Path('.git/objects/info/commit-graph') and old and new and old[2:] == new[2:]:
            continue
        if packed and not native and path == Path('.git/objects/info/packs') and old and new and old[-1] != new[-1]:
            continue
        raise AssertionError(('changed GC recovery file', path))


def next_gc(copy, command, data, first, algo, source, original):
    copied = gc_faults.check_copy(original, copy.root)
    check(writers.retry_state(copy, algo) == first, 'changed next GC input')
    check(gc_faults.physical(copy.root) == copied, 'changed next GC copy before command')
    with prior_manifest(copy, copied):
        gc_faults.check_source(original, source)
        proc = copy.run(command, data, exe=copy.exe)
        gc_faults.check_source(original, source)
        check(not proc.returncode, ('next GC failed', proc.returncode))
        check(not proc.stdout and not proc.stderr, ('unexpected next GC output', proc.stdout[:120], proc.stderr[:120]))
    installed = gc_faults.physical(copy.root)
    recovery_files(copied, installed, native=copy.exe == FORI)
    return installed


def run(base, algo):
    trace = build_trace(base, io_errors=True)
    for tool in (GIT, FORI):
        require_dynamic(tool, trace, base)
    seed = Repo(base/'seed', GIT, {}, True, algorithm=algo)
    command, data = writers.prepare(seed, WRITER)
    seed.git('branch keep-tip')
    seed.git('config gc.reflogExpire all')
    seed.git('config gc.reflogExpireUnreachable all')
    expiry.peer(seed).write_bytes(b'other writer')
    names = seed.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    initial = upkeep.receipts(seed, GIT, names)
    seed_stack = expiry.stack(seed)
    original = expiry.log_rows(seed_stack)
    check(sorted(original) == list(retry_tables.LOGS) and initial[2] and b' missing\n' not in initial[3], 'bad GC seed')
    upkeep.verify(seed, names, initial)
    pins = late.pin_sites(base, seed, trace, command, data)

    def inject(repo, site=None, full=False):
        env = dict(repo.env, OV_IO_SERVER_INFO='1') if repo.exe == GIT else repo.env
        if repo.exe != GIT or not site:
            env = dict(env, OV_IO_GC_DRAFTS='1')
        proc, events = io_errors.run(trace, repo.base, repo.root, argv(repo.exe, command), env, data, site, WRITER, full=full)
        if site and repo.exe != GIT:
            gc_faults.check_drafts(repo, events, pack, site)
        return proc, events

    clean = Repo(base/'clean', FORI, {}, True, seed=seed)
    control = Repo(base/'control', GIT, {}, True, seed=seed)
    proc, native = inject(clean)
    other, git = inject(control)
    baseline = writers.retry_state(clean, algo)
    check(not proc.returncode and not other.returncode, 'failed clean GC')
    pack = gc_faults.pack_image(clean)
    gc_faults.check_drafts(clean, native, pack, None)
    gc_faults.git_drafts(control, algo, git, gc_faults.pack_image(control), None)
    reference = writers.retry_state(control, algo)
    outputs = completed(clean, baseline)
    verified = gc_faults.outputs(clean, clean.root, algo, baseline)['installed pack']

    def verify_pack(repo, image):
        check(gc_faults.outputs(repo, repo.root, algo, image)['installed pack'] == verified,
              'wrong recovery pack modes or contents')

    verify_pack(control, reference)
    check(completed(control, reference) == outputs and expiry.stack(control) == expiry.stack(clean),
          'different clean GC results')
    server_controls(trace, control)

    def recover(directory, repo, expired, visible, layers, first, original_input):
        expected = initial[:2] + (visible, initial[3])
        repaired = late.maintenance(directory, repo, algo, names, expected)
        gc_faults.check_source(original_input, repo.root)
        if repo.exe == FORI:
            expiry.check_passes(seed_stack, repaired, expired)
            check(expiry.ranges(repaired) == ((1, 4), (5, 4 + len(expired))), 'wrong repaired prefix')
        else:
            check_layers(reference, repaired, layers[1], 'maintenance')
        recovered = []
        for i, tool in enumerate((GIT, FORI)):
            copy = Repo(directory / f'next-{i}', tool, {}, True, seed=repo)
            held = upkeep.private_stamp(expiry.peer(copy))
            installed = next_gc(copy, command, data, first, algo, repo.root, original_input)
            physical, _, _ = expiry.inspect(copy, held, initial, names, original, complete=True)
            if repo.exe == FORI:
                expiry.check_passes(seed_stack, physical, expired, retry=True)
            else:
                check_layers(reference, physical, layers[2], 'next GC')
            image = writers.retry_state(copy, algo)
            verify_pack(copy, image)
            fields, mode, result = completed(copy, image)
            check((fields, mode) == outputs[:2] and result[:4] == outputs[2][:4], 'unexpected output after recovery')
            check(gc_faults.physical(copy.root) == installed, 'changed next GC result during inspection')
            gc_faults.check_source(original_input, repo.root)
            recovered.append((physical, result))
        check(recovered[0] == recovered[1], 'different next GC results')

    def trial(tool, site, full, phase, private):
        with TemporaryDirectory(dir=base) as td:
            directory = Path(td)
            repo = Repo(directory/'failed', tool, {}, True, seed=seed)
            held = upkeep.private_stamp(expiry.peer(repo))
            tables = upkeep.original_tables(repo)
            loose = late.loose_inputs(repo)
            before = writers.retry_state(repo, algo)
            inputs = gc_faults.physical(repo.root)
            with prior_manifest(repo, inputs):
                result, _ = inject(repo, site, full)
            interrupted = gc_faults.physical(repo.root)
            packed = tool == GIT or site[1] in SERVER
            recovery_files(inputs, interrupted, native=tool == FORI, packed=packed)
            image = writers.retry_state(repo, algo)
            if packed:
                verify_pack(repo, image)
            if tool == FORI:
                rows = list(io_errors.records(repo.base/'io.log', repo.root))
                gc_faults.check_writes(rows, site)
                gc_faults.check_stop(repo.root, result, site, rows[site[1]-1][1], *phase)
                stopped(result, site, phase, before, image, baseline)
                if site[1] in SERVER:
                    check(upkeep.result(repo)[:5] == outputs[2][:5], 'incomplete pack before server information')
                else:
                    check(loose and late.loose_inputs(repo) == loose and not list(repo.packs.iterdir()),
                          'object change before pack publication')
            else:
                actual = completed(repo, image, failed_packs=site[1] == 25)
                git_outputs(result, site, outputs, actual)
                repo.git('commit-graph verify')
            physical, expired, visible = expiry.inspect(repo, held, initial, names, original, complete=False)
            check(len(set(visible.values())) == 1, 'different visible logs')
            layers = None
            if tool == FORI:
                expiry.check_publication(phase[1], physical, site, tables, seed_stack)
                expiry.check_passes(seed_stack, physical, expired)
            else:
                layers = git_layers(reference, phase)
                expiry.check_publication(tuple(layer['range'] for layer in layers[0]), physical, site, tables, seed_stack)
                check_layers(reference, physical, layers[0], 'first GC')
            gc_faults.check_source(interrupted, repo.root)
            if private:
                late.interrupted_pin(directory, repo, algo, names, initial, original, seed_stack, clean, baseline, held, expired)
            else:
                recover(directory, repo, expired, visible['expected'], layers, image, interrupted)

    checked = set()
    stops = private = 0
    for site, peer, full, phase in schedule(native, git, pins):
        trial(FORI, site, full, phase, peer is None)
        if peer:
            if peer not in checked:
                trial(GIT, peer, full, phase, False)
                checked.add(peer)
            stops += 1
            print('GC recovery stops earlier than Git', site, 'Git', peer, 'full', full, flush=True)
        else:
            private += 1
            print('GC recovery no Git counterpart, recovery verified', site, 'full', full, flush=True)
    check((stops, private, len(checked)) == (36, 6, 20), 'incomplete GC recovery schedule')
    print('GC recovery counts stops', stops, 'private', private, flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('kind', choices=('sha1-reftable', 'sha256-reftable'))
    with TemporaryDirectory() as temp:
        run(Path(temp).resolve(), parser.parse_args().kind.split('-')[0])
