"""Pair late native faults with a real Git failure at the same publication boundary."""
from dataclasses import dataclass
from pathlib import Path
import shutil
import subprocess
import tempfile
from types import SimpleNamespace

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
    if pending and pending[-1][::2] == ('close', LOCK):
        targets[pending[-1]] = 'cleanup', ('close', LOCK)
    return targets


def plan(writer, native, git, compacting):
    roles = transactions(native, False)
    peers = {}
    for event, role in transactions(git, True).items():
        # A write failure at the start of the same draft, with the same errno
        # and persistence, must still produce the exact same interrupted state.
        peers.setdefault(role, event)
    selected = set(compacting)
    if writer in ('commit-amend', 'pull'):
        guard, = [event for event, (name, _) in roles.items() if name == 'cleanup']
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


def state(r, algorithm, base=None):
    root = (base or r.base)/'repo'
    peer = SimpleNamespace(base=root.parent, dot=root/'.git')
    writers.check_locks(peer)
    writers.check_listed_tables(peer)
    r.git('fsck --full --strict', cwd=root)
    image = writers.retry_state(r, algorithm, base)
    if 'error' in image['references']:
        raise RuntimeError(('failed late reference read', image['references']['error']))
    logs = r.git('reflog show --all --format=%gD:%H:%gs', cwd=root)
    return State(image['references'], tables.members(image), logs)


def maintenance(r, algorithm, first):
    # Never let the maintenance command repair the fixture used for retry.
    with tempfile.TemporaryDirectory() as td:
        base = Path(td).resolve()
        root = shutil.copytree(r.root, base/'repo', symlinks=True)
        if state(r, algorithm, base) != first:
            raise RuntimeError('late retry: changed maintenance input')
        p = r.run('pack-refs --auto', exe=r.exe, cwd=root)
        if p.returncode:
            raise RuntimeError(('late retry: failed maintenance', p.returncode, p.stderr[:200]))
        after = state(r, algorithm, base)
        if (after.refs, after.logs) != (first.refs, first.logs):
            raise RuntimeError('late retry: maintenance changed references or ordered logs')
        return after


@dataclass
class Outcome:
    status: int
    first: State
    maintenance: State
    retry_status: int
    retry: State


def counterpart(r, algorithm, result, args, data, env):
    first = state(r, algorithm)
    recovered = maintenance(r, algorithm, first)
    retry = subprocess.run(args, input=data, env=env, cwd=r.root, capture_output=True, timeout=60)
    if retry.returncode < 0:
        raise RuntimeError(('Git retry signal', retry.returncode))
    return Outcome(result.returncode, first, recovered, retry.returncode, state(r, algorithm))


def logs(state):
    return {k: value for table in tables.parts(state.layers) for k, value in table.items()
            if isinstance(k, tuple) and k[0] == 'log' and value}


def compare(writer, clean, reference, git, native, site):
    if (clean['references'], tables.members(clean)) != (reference.refs, reference.layers):
        raise RuntimeError(('different uninterrupted transaction', writer, site))
    differences = [key for key in vars(git) if getattr(git, key) != getattr(native, key)]
    statuses = git.status, native.status, git.retry_status, native.retry_status
    if differences:
        raise RuntimeError(('late Git counterpart differs', writer, site, differences, statuses))
    # Git reports a successful push despite failed local tracking compaction.
    if (git.status == 0) != (writer == 'push') or git.retry_status:
        raise RuntimeError(('unconfirmed late failure or unsuccessful retry', writer, site, statuses))
    if writer == 'push' and git.first != git.retry:
        raise RuntimeError(('push retry changed published tracking state', site))
    if writer == 'gc-full':
        end = tables.parts(git.first.layers)[-1]['range'][1]
        layers, _ = tables.gc(clean, [(1, 4), (5, end)])
        recovered = State(git.first.refs, tables.assemble(clean, layers), git.first.logs)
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
    # Keep every non-reference field of the native uninterrupted image.
    return {k: v for k, v in clean.items() if k not in reference.layers} | git.retry.layers | {'references': git.retry.refs}
