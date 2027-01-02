"""Pair late native faults with a real Git failure at the same publication boundary."""
from contextlib import nullcontext
from dataclasses import dataclass
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
from types import SimpleNamespace

import gc_faults
import retry_tables as tables
import writers


ROOT = '.git/reftable/'
LIST = ROOT+'tables.list'
LOCK = LIST+'.lock'
GC_OUTPUTS = {24: 'objects/pack/tmp_pack_#', 25: 'objects/pack/tmp_rev_#', 26: 'objects/pack/tmp_idx_#',
              29: 'info/refs_#', 30: 'objects/info/packs_#', 31: 'objects/info/commit-graph.lock'}


def transactions(events, git):
    # Match by installed update range, never by global syscall number. Git
    # renames a table; the native writer links it and splits the list write.
    targets = {}
    pending = []
    for event in events:
        op, _, path = event
        if not path.startswith(ROOT):
            continue
        pending.append(event)
        if op != 'rename' or path != LIST:
            continue
        installed, = [p for o, _, p in pending if o == ('rename' if git else 'link') and p.endswith('.ref')]
        draft = installed.removesuffix('.ref')+'.temp' if git else ROOT+'tmp'
        written = reserved = False
        for item in pending:
            action, _, name = item
            if name.endswith('.ref.lock'):
                reserved = True
            if name == draft:
                role = 'table', action
                if action == 'write':
                    written = True
            elif name == installed:
                role = 'install', installed
            elif name == LOCK and not written:
                # A no-work guard can precede the next table. It is not the
                # list lock released after reserving compaction inputs.
                if not reserved or action != 'close':
                    continue
                role = 'release', name
            else:
                role = action, name
            targets[item] = installed, role
        pending = []
    return targets


def cleanup_close(writer, events, git):
    last = max(i for i, e in enumerate(events) if e[::2] == ('rename', LIST))
    tail = [e for e in events[last+1:] if e[2].startswith(ROOT)]
    update = 6 if writer == 'commit-amend' else 8
    draft = f'{ROOT}0x{update:012x}-0x{update:012x}-#.temp'
    expected = [('write', draft)]*2 + [('close', draft)] if git else []
    if [e[::2] for e in tail] != expected + [('close', LOCK)]:
        raise RuntimeError(('unexpected cleanup after compaction', writer, tail))
    return tail[-1]


MESSAGE = '.git/COMMIT_EDITMSG'
COMMIT_PREFIX = [(op, n, path if op == 'rename' else path+'.lock')
                 for n, path in enumerate(('.git/index', MESSAGE), 1) for op in ('write', 'close', 'rename')]


def commit_prefix(events):
    if events[:6] != COMMIT_PREFIX or any(e[2].startswith(MESSAGE) for e in events[6:]):
        raise RuntimeError(('unexpected commit message publication', events))


def message_retry(events):
    if events != [('close', 1, '.git/index.lock'), ('write', 1, MESSAGE+'.lock'),
                  ('close', 2, MESSAGE+'.lock'), ('rename', 1, MESSAGE)]:
        raise RuntimeError(('wrong staged message retry', events))


def message_failure(root, original, events, site, result):
    from io_errors import file_error, physical_tree
    op, _, path, code = site
    expected = [e for e in COMMIT_PREFIX if e[0] == op]
    action = b'rename to' if op == 'rename' else op.encode()
    target = path if op == 'close' else MESSAGE
    error = b'fatal: '+file_error(action, root/target, code)+b'\n'
    if (events != expected or expected[-1] != site[:3] or result.returncode != 128
            or result.stdout or result.stderr != error):
        raise RuntimeError(('wrong commit message failure', site, events, result.stderr[:200]))
    # A successful index refresh precedes the message. No other publication is allowed.
    current = physical_tree(root)
    index = Path('.git/index')
    if current[index][3] != 1 or current != original | {index: current[index]}:
        raise RuntimeError(('changed files on commit message failure', site))


def staged_closes(events, git):
    # The commit appends update 9 without compacting. Only the native client
    # takes a list guard to discover that there is no compaction work.
    member = ROOT+'0x000000000009-0x000000000009-#'
    draft = member+'.temp' if git else ROOT+'tmp'
    cleanup = ROOT+'0x00000000000a-0x00000000000a-#.temp'
    close = ('close', LOCK)
    install = ('rename' if git else 'link', member+'.ref')
    if git:
        append = [('write', draft)]*3 + [('close', draft), install, ('write', LOCK), close]
        tail = [('write', cleanup)]*2 + [('close', cleanup), close]
    else:
        commit_prefix(events)
        append = [('write', draft)] + [('write', LOCK)]*3 + [close, ('close', draft), install]
        tail = [close, close]
    stack = [e for e in events if e[2].startswith(ROOT)]
    if [e[::2] for e in stack] != append + [('rename', LIST)] + tail:
        raise RuntimeError(('unexpected staged commit publication', stack))
    closes = [e for e in events if e[0] == 'close']
    selected = stack[-1:] if git else stack[-2:]
    paths = ['.git/index.lock'] + ([draft, LOCK, cleanup, LOCK] if git else
                                  [MESSAGE+'.lock', LOCK, draft, LOCK, LOCK])
    # The native temporary close is numbered by leaf but contributes to
    # the global ordinal of the following list guards.
    expected = [('close', 1 if path == ROOT+'tmp' else n, path) for n, path in enumerate(paths, 1)]
    if closes != expected:
        raise RuntimeError(('ambiguous staged commit guards', closes))
    return {e: closes[:e[1]] for e in selected}


def staged_guard(root, events, prefix, site, result, *, git=False, idle=None):
    ordinal = 5 if git or idle else 6
    if (events != prefix or len(prefix) != ordinal or prefix[-1] != site[:3]
            or site[:3] != ('close', ordinal, LOCK) or (git and idle)):
        raise RuntimeError(('shifted staged commit close', site, events))
    from io_errors import file_error
    error = file_error(b'close', root/LOCK, site[3])+b'\n'
    if idle:
        tables.compaction_diagnostic(result, 'commit-staged', site)
        old, new = idle
        expected = (tables.compaction_notice(root)
                    +f'warning: HEAD was updated to {new} (previously {old}); do not retry\n'.encode()
                    +b'fatal: '+error)
    else:
        expected = b'' if git else b'warning: AUTO_MERGE was already absent: '+error
    if result.stdout or result.returncode != (128 if idle else 0) or result.stderr != expected:
        raise RuntimeError(('unexpected staged commit diagnostic', site, result.stderr[:320]))


def installed_message(original, image, receipt):
    path = Path(MESSAGE)
    old, new = original[path], image[path]
    if (old[:2] == new[:2] or new[2:] != old[2:] or new[3:] != (1, b'three\n')
            or receipt.read_bytes() != f'{new[0]}:{new[1]}'.encode()):
        raise RuntimeError('wrong staged message generation')
    return original | {path: new}


def staged_publication(root, original, receipt=None):
    import io_errors
    from state import TABLE
    image = io_errors.physical_tree(root)
    if receipt is not None:
        original = installed_message(original, image, receipt)
    manifest = Path(LIST)
    index = Path('.git/index')
    if manifest not in image or index not in image or not image[manifest][-1]:
        raise RuntimeError('missing staged commit index or manifest')
    name = image[manifest][-1].splitlines()[-1]
    member = manifest.parent/os.fsdecode(name)
    if (not TABLE.fullmatch(name) or not name.startswith(b'0x000000000009-0x000000000009-')
            or member in original or member not in image
            or image[manifest][-1] != original[manifest][-1]+name+b'\n'
            or image[manifest][2] != original[manifest][2] or image[index][2] != original[index][2]
            or any(image[path][3] != 1 for path in (manifest, index, member))
            or image != original | {path: image[path] for path in (manifest, index, member)}):
        raise RuntimeError('changed retained staged commit files')
    return image


def staged_unchanged(root, original, receipt=None):
    import io_errors
    image = io_errors.physical_tree(root)
    if receipt is not None:
        original = installed_message(original, image, receipt)
    if image != original:
        raise RuntimeError('changed staged commit generation')


def staged_refusal(retry):
    if (retry.returncode != 1 or retry.stderr
            or retry.stdout != b'On branch main\nnothing to commit, working tree clean\n'):
        raise RuntimeError(('wrong staged commit refusal', retry.returncode, retry.stdout[:160], retry.stderr[:160]))


def plan(writer, native, git, compacting):
    roles = transactions(native, False)
    peers = {}
    for event, role in transactions(git, True).items():
        # A write failure at the start of the same draft, with the same errno
        # and persistence, must still produce the exact same interrupted state.
        peers.setdefault(role, event)
    selected = set(compacting)
    if writer in ('commit-amend', 'pull'):
        guard = cleanup_close(writer, native, False)
        roles[guard] = 'cleanup'
        peers['cleanup'] = cleanup_close(writer, git, True)
        selected.add(guard)
    if writer == 'gc-full':
        selected = {e for e in native if e[0] == 'write' and e[1] >= 8}
        outputs = [path for op, n, path in native if op == 'write' and n >= 24]
        if outputs != ['.git/objects/pack/tmp']*5 + ['.git/info/tmp', '.git/objects/info/tmp',
                                                    '.git/objects/info/commit-graph.lock']:
            raise RuntimeError(('unexpected post-expiry writes', outputs))
        # Git has no corresponding private keep writes (27 and 28).
        for event in selected:
            if event[1] in GC_OUTPUTS:
                roles[event] = '.git/'+GC_OUTPUTS[event[1]]
        for candidate in git:
            if candidate[0] == 'write':
                peers.setdefault(candidate[2], candidate)
    return {e: peers.get(roles.get(e)) for e in selected}


@dataclass
class State:
    refs: dict
    layers: dict
    logs: bytes
    outputs: dict | None = None


def snapshot(r, algorithm, base=None, *, gc=False):
    root = (base or r.base)/'repo'
    peer = SimpleNamespace(base=root.parent, dot=root/'.git')
    writers.check_locks(peer)
    writers.check_listed_tables(peer)
    r.git('fsck --full --strict', cwd=root)
    image = writers.retry_state(r, algorithm, base)
    if 'error' in image['references']:
        raise RuntimeError(('failed late reference read', image['references']['error']))
    logs = r.git('reflog show --all --format=%gD:%H:%gs', cwd=root)
    outputs = gc_faults.outputs(r, root, algorithm, image) if gc else None
    return State(image['references'], tables.members(image), logs, outputs), image


def state(r, algorithm, base=None, *, gc=False):
    return snapshot(r, algorithm, base, gc=gc)[0]


def maintenance(r, algorithm, first, *, staged=None):
    # Never let the maintenance command repair the fixture used for retry.
    with tempfile.TemporaryDirectory() as td:
        base = Path(td).resolve()
        gc = first.outputs is not None
        if gc:
            original = gc_faults.physical(r.root)
        root = shutil.copytree(r.root, base/'repo', symlinks=True)
        initial, before = snapshot(r, algorithm, base, gc=gc)
        if initial != first:
            raise RuntimeError('late retry: changed maintenance input')
        if gc:
            copied = gc_faults.check_copy(original, root)
            gc_faults.check_source(original, r.root)
        if staged is not None:
            import io_errors
            copied = io_errors.physical_tree(root)
            io_errors.check_recovery_copy(staged, copied, 'staged commit')
            staged_unchanged(r.root, staged)
        tables.compact_copy(r, root, r.exe)
        after, image = snapshot(r, algorithm, base, gc=gc)
        if after.outputs != first.outputs:
            raise RuntimeError('late retry: maintenance changed GC outputs')
        if (after.refs, after.logs) != (first.refs, first.logs):
            raise RuntimeError('late retry: maintenance changed references or ordered logs')
        expected = {k: v for k, v in before.items() if k not in first.layers} | after.layers
        if image != expected:
            raise RuntimeError('late retry: maintenance changed non-table output')
        if gc:
            gc_faults.check_maintenance(copied, root)
            gc_faults.check_source(original, r.root)
        if staged is not None:
            staged_unchanged(root, copied)
            staged_unchanged(r.root, staged)
        return after


@dataclass
class Outcome:
    status: int
    first: State
    maintenance: State
    retry_status: int
    retry: State
    images: tuple | None = None
    drafts: dict | None = None


def counterpart(r, algorithm, result, args, data, env, writer, *, staged=None, gc_stop=False):
    capture = (writer in ('merge-pending', 'merge-driver', 'pull', 'commit-staged')
               or (writer == 'commit-amend' and not result.returncode))
    first, before = snapshot(r, algorithm, gc=writer == 'gc-full')
    if writer == 'commit-staged' and (staged is None or result.returncode or r.oid() != r.published):
        raise RuntimeError('Git did not publish the staged commit')
    recovered = maintenance(r, algorithm, first, staged=staged)
    path = r.root/'three'
    with path.open('rb') if writer == 'merge-pending' else nullcontext() as held:
        retry = subprocess.run(args, input=data, env=env, cwd=r.root, capture_output=True, timeout=60)
        if retry.returncode < 0:
            raise RuntimeError(('Git retry signal', retry.returncode))
        if gc_stop and (retry.returncode or retry.stdout or retry.stderr):
            raise RuntimeError(('unexpected Git GC retry', retry.returncode, retry.stdout[:160], retry.stderr[:160]))
        if writer == 'commit-staged':
            staged_refusal(retry)
            staged_unchanged(r.root, staged)
        if held:
            check_refusal(retry, path, held)
    end, after = snapshot(r, algorithm, gc=writer == 'gc-full')
    return Outcome(result.returncode, first, recovered, retry.returncode, end, (before, after) if capture else None)


def check_cleanup(site, result, clean, actual):
    # This is the final verification of an absent AUTO_MERGE, not a failed
    # transaction or an input lock released during compaction.
    warnings = [line for line in result.stderr.splitlines() if line.startswith(b'warning: ')]
    if (site[::2] != ('close', LOCK) or result.returncode or actual != clean
            or b'AUTO_MERGE' in actual['references'] or len(warnings) != 1
            or not warnings[0].startswith(b'warning: AUTO_MERGE was already absent: cannot close')
            or os.strerror(site[3]).encode() not in warnings[0]
            or b'automatic reftable compaction failed' in result.stderr):
        raise RuntimeError(('invalid end-of-command cleanup', site, result.returncode, result.stderr[:360]))


def check_refusal(retry, path, held):
    expected = b'error: The following untracked working tree files would be overwritten by merge:\n\tthree\n'
    if (retry.returncode != 2 or not retry.stderr.startswith(expected)
            or not os.path.samestat(os.fstat(held.fileno()), path.lstat())):
        raise RuntimeError(('expected refusal preserving untracked three', retry.returncode, retry.stderr[:200]))


def check_repeated_merge(clean, image):
    # Only the table layout may differ from an uninterrupted merge.
    def visible(state):
        return {k: v for k, v in state.items() if not str(k).startswith('repo/.git/reftable/')}
    changed = sorted(str(k) for k in visible(clean).keys() | visible(image).keys()
                     if visible(clean).get(k) != visible(image).get(k))
    if changed:
        raise RuntimeError(('repeated merge differs from uninterrupted run', changed))


def merge_images(writer, initial, before, after, full):
    if writer == 'merge-driver' and not full:
        # check_final requires the exact native index bytes and checks its
        # stat correspondence after rollback. Git refreshes the restored file.
        key = 'repo/.git/index'
        mode, entries = initial[key]
        two = entries[1]
        stale = ('stale', 'match', 'match', 'nonzero', 'match', 'match', 'match', 'match')
        if two['path'] != b'two' or before[key] not in (initial[key], (mode, entries | {1: two | {'stat': stale}})):
            raise RuntimeError('unexpected driver rollback index change')
        before = before | {key: initial[key]}
    return before, after


def logs(state):
    return {k: value for table in tables.parts(state.layers) for k, value in table.items()
            if isinstance(k, tuple) and k[0] == 'log' and value}


def compare(writer, clean, reference, git, native, site, *, cleanup=False):
    if (clean['references'], tables.members(clean)) != (reference.refs, reference.layers):
        raise RuntimeError(('different uninterrupted transaction', writer, site))
    differences = [key for key in vars(git) if getattr(git, key) != getattr(native, key)]
    statuses = git.status, native.status, git.retry_status, native.retry_status
    if writer == 'gc-full':
        for stage in ('first', 'maintenance', 'retry'):
            left, right = getattr(git, stage).outputs, getattr(native, stage).outputs
            if left is None or right is None:
                raise RuntimeError(('missing GC outputs', site, stage))
            if left != right:
                changed = sorted(k for k in left.keys() | right.keys() if left.get(k) != right.get(k))
                raise RuntimeError(('late Git counterpart differs', writer, site, differences, statuses, stage, changed))
        if reference.outputs != git.retry.outputs:
            raise RuntimeError(('GC retry changed uninterrupted outputs', site))
    if differences:
        raise RuntimeError(('late Git counterpart differs', writer, site, differences, statuses))
    if writer == 'commit-staged':
        if (not cleanup or site[::2] != ('close', LOCK) or git.status or git.retry_status != 1
                or git.images != (clean, clean) or git.first != reference or git.retry != reference
                or git.maintenance != reference):
            raise RuntimeError(('unconfirmed staged commit cleanup', site, statuses))
        return clean
    if cleanup:
        if (writer not in ('commit-amend', 'pull') or site[::2] != ('close', LOCK)
                or git.first != reference or git.status or git.retry_status or not git.images or git.images[0] != clean):
            raise RuntimeError(('unconfirmed cleanup outcome', writer, site, statuses))
    elif writer == 'merge-pending':
        if (git.status not in (2, 128) or git.retry_status != 2 or git.retry != git.first
                or not git.images or git.images[0] != git.images[1]):
            raise RuntimeError(('pending merge retry did not preserve the refused image', site, statuses))
    elif (git.status == 0) != (writer == 'push') or git.retry_status:
        raise RuntimeError(('unconfirmed late failure or unsuccessful retry', writer, site, statuses))
    if writer == 'push' and git.first != git.retry:
        raise RuntimeError(('push retry changed published tracking state', site))
    if writer == 'gc-full':
        end = tables.parts(git.first.layers)[-1]['range'][1]
        layers, _ = tables.gc(clean, [(1, 4), (5, end)])
        recovered = State(git.first.refs, tables.assemble(clean, layers), git.first.logs, git.first.outputs)
    else:
        recovered = reference
    if git.maintenance != recovered:
        raise RuntimeError(('maintenance did not recover published transaction', writer, site))
    if (git.retry.refs, git.retry.layers) == (reference.refs, reference.layers):
        raise RuntimeError(('Git retry did not reproduce late divergence', writer, site))
    refs = reference.refs
    if writer == 'pull':
        refs = refs | {b'ORIG_HEAD': refs[b'refs/heads/main']}
    # GC's markers and tombstones are checked separately by tables.verify.
    if git.retry.refs != refs or (writer != 'gc-full' and not logs(reference).items() <= logs(git.retry).items()):
        raise RuntimeError(('retry lost published state', writer, site))
    if writer == 'merge-pending':
        # Both retries refused the same untracked file. check_final has
        # independently derived the pre-retry image from the clean merge.
        return git.images[0]
    # Keep every non-reference field of the native uninterrupted image.
    files = {k: v for k, v in clean.items() if k not in reference.layers}
    expected = files | git.retry.layers | {'references': git.retry.refs}
    if writer == 'pull' and git.images != (files | git.first.layers, expected):
        raise RuntimeError(('wrong fast-forward outputs before or after retry', site))
    return expected
