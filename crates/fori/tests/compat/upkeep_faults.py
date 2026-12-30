"""Compare recovery at each client's own mutation sites on identical disposable stores."""
import argparse
from collections import Counter, namedtuple
import errno
import hashlib
import os
from pathlib import Path
import re
import shutil
import signal
import stat
import subprocess
from tempfile import TemporaryDirectory
import time
import zlib

from io_errors import sites
from tables import table
from overlap import FORI, GIT, Repo, argv, build_trace, check, require_dynamic


COMMANDS = {
    'gc': 'gc --no-detach',
    'repack': 'repack -ad',
    'prune': 'prune --expire=2.weeks.ago',
    'maintenance': 'maintenance run --task=loose-objects --task=incremental-repack --no-detach',
    'pack-refs': 'pack-refs --all',
}
ERRORS = ('ENOSPC', 'EIO', 'EACCES', 'SIGKILL')


def diagnostic(tool, stderr):
    # Recovery logs are archived. Compare raw messages in memory only.
    if tool == GIT:
        return 'stderr-sha256 ' + hashlib.sha256(stderr).hexdigest()
    return stderr[:240]


def receipts(repo, tool, names):
    def read(command, data=b''):
        p = repo.run(command, data, exe=tool)
        check(not p.returncode, (tool.name, command, p.returncode, diagnostic(tool, p.stderr)))
        return p.stdout
    return (read('symbolic-ref HEAD'), read('for-each-ref --format=%(refname):%(objectname):%(symref)'),
            read('reflog show --all --date=raw --format=%gD:%H:%gn:%ge:%gs'), read('cat-file --batch', names))


def verify(repo, names, expected):
    for tool in GIT, FORI:
        actual = receipts(repo, tool, names)
        for label, a, b in zip(('HEAD', 'refs', 'logs', 'objects'), expected, actual):
            check(a == b, (tool.name, label, 'changed or unreadable', a[:120], b[:120]))


def result(repo):
    # Compare completed work, not nondeterministic pack hashes or table names.
    loose = sorted(p.parent.name + p.name for p in (repo.dot / 'objects').glob('??/*'))
    indexes = sorted(sorted(row.split()[1] for row in repo.git('show-index', idx.read_bytes()).splitlines())
                     for idx in repo.packs.glob('*.idx'))
    refs = sorted(str(p.relative_to(repo.dot)) for p in (repo.dot / 'refs').rglob('*') if p.is_file())
    tables = repo.dot / 'reftable/tables.list'
    files = sorted(p.suffix for p in repo.packs.glob('*') if p.suffix in ('.pack', '.rev') and p.with_suffix('.idx').exists())
    table_count = len(tables.read_bytes().splitlines()) if tables.exists() else 0
    return (loose, indexes, files, refs, table_count,
            [(repo.dot / path).exists() for path in ('gc.pid', 'packed-refs', 'info/refs', 'objects/info/packs',
                                                    'objects/info/commit-graph', 'objects/pack/multi-pack-index')])


def pattern(name):
    name = re.sub(r'tmp_fori_\d+_\d+', 'tmp_fori_*', name)
    name = re.sub(r'\.tmp-\d+-pack-', '.tmp-*-pack-', name)
    name = re.sub(r'(0x[0-9a-f]+-0x[0-9a-f]+-)[0-9a-f]{8}(?=\.(?:ref|temp))', r'\1????????', name)
    return re.sub(r'(tmp_(?:idx|pack|rev|graph)_|info/(?:refs|packs)_|\.temp\.)[a-zA-Z0-9]{6}', r'\1??????', name)


def execute(repo, trace, tool, command, target=None, error=None, peer=None, *, control=False, lock_change=None,
            rollback=False):
    log, hit = repo.base / 'io.log', repo.base / 'hit'
    log.write_bytes(b'')
    env = dict(repo.env, **trace, OV_IO_LOG=str(log), OV_IO_UNLINK='1', OV_IO_CREATE='1')
    pack_writer = tool != GIT and command in (COMMANDS['gc'], COMMANDS['repack'], COMMANDS['maintenance'])
    if pack_writer:
        # Pinned-directory unlinkat must not merge pack and reftable draft ordinals.
        env['OV_IO_UNLINK_AT'] = '1'
    if target:
        op, nth, path, leaf = target
        env.update(OV_IO_OP=op, OV_IO_NTH=str(nth), OV_IO_LEAF=leaf, OV_IO_HIT=str(hit))
        if error == 'SIGKILL':
            env['OV_IO_KILL'] = '1'
        else:
            env['OV_IO_ERR'] = str(getattr(errno, error))
    if peer:
        stopped, go = repo.base / 'stopped', repo.base / 'go'
        env.update(OV_OP='unlink' if lock_change else 'failed-unlink', OV_PATH=peer.name,
                   OV_HIT=str(stopped), OV_GO=str(go))
    with subprocess.Popen(argv(tool, command), env=env, cwd=repo.root, start_new_session=True,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE) as p:
        if peer:
            deadline = time.monotonic() + 10
            try:
                while not stopped.exists():
                    check(p.poll() is None and time.monotonic() < deadline, 'missed unlink gate')
                    time.sleep(.005)
                if lock_change:
                    victim = repo.dot / 'objects/maintenance.lock'
                else:
                    victim = peer if peer.suffix == '.ref' else peer.with_suffix('.rev')
                if lock_change == 'edit':
                    victim.write_bytes(b'peer')
                else:
                    replacement = repo.base / 'replacement'
                    shutil.copyfile(victim, replacement)
                    stamp = replacement.stat().st_ino
                    replacement.replace(victim)
                    check(victim.stat().st_ino == stamp, 'missed peer substitution')
                stamp = private_stamp(victim)
            finally:
                go.touch()
        _, err = p.communicate(timeout=20)
    if peer:
        stopped.rmdir()
        go.unlink()
        check(private_stamp(victim) == stamp, ('changed peer file', victim.name, p.returncode))
        if not lock_change:
            check(bool(p.returncode) == (peer.suffix == '.pack'), ('unexpected peer status', p.returncode))
            print('PASS replacement after failed unlink', victim.suffix, flush=True)
    # A Git helper may be the injected process. Never clean up a live group.
    try:
        os.killpg(p.pid, 0)
    except ProcessLookupError:
        pass
    else:
        raise AssertionError(('writer still alive', p.pid))
    events = [(op, n, pattern(path)) for op, n, path in sites(log, repo.root)]
    if pack_writer:
        check(not any(op == 'unlink' and path == 'tmp' for op, _, path in events), 'unqualified private draft unlink')
        if not target:
            check(any(op == 'unlink' and path == '.git/objects/pack/tmp' for op, _, path in events),
                  'missing pack draft unlink')
    if target:
        check(hit.is_dir() and len(events) >= nth and events[nth-1] == (op, nth, path),
              ('missed or shifted injection', op, nth, path, events[nth-1:nth]))
        hit.rmdir()
        if rollback:
            check(p.returncode != 0, ('silent table installation failure', target, error))
        killed = error == 'SIGKILL'
        if killed and tool == FORI and command == COMMANDS['maintenance'] and op in ('unlink', 'rmdir') and re.fullmatch(
                r'\.git/objects/[0-9a-f]{2}(/[0-9a-f]+)?', path):
            check(p.returncode == 128 and b'prune-packed failed: signal: 9' in err and not locks(repo),
                  ('child death not supervised', p.returncode, diagnostic(tool, err)))
        elif killed and tool == FORI and tool != GIT and command == COMMANDS['maintenance']:
            check(p.returncode == 128 and b'maintenance worker failed: signal: 9' in err,
                  ('pack worker death not supervised', target, p.returncode, err))
            lock = repo.dot / 'objects/maintenance.lock'
            check(os.path.lexists(lock) == bool(lock_change), ('wrong maintenance lock ownership', target))
        elif tool == FORI and not killed and op == 'fsync' and path == '.git/objects/info/commit-graph.lock':
            check(p.returncode == 128 and b'sync graph' in err and not (repo.root / path).exists(),
                  ('failed mandatory graph sync', p.returncode, diagnostic(tool, err)))
        elif tool == GIT and killed:
            # The hit is created immediately before raise; a parent can catch a child failure.
            check(p.returncode == -signal.SIGKILL or p.returncode >= 0 and p.returncode != 125, (target, diagnostic(tool, err)))
        elif killed:
            check(p.returncode == -signal.SIGKILL, (target, error, p.returncode, err[:200]))
        elif p.returncode not in (0, 1, 128, 255):
            # Keep independent trials running, but never use a failed control as an allowance.
            check(control and p.returncode != 125, (target, error, p.returncode, diagnostic(tool, err)))
            return p.returncode, err
        return
    check(not p.returncode, ('baseline', command, p.returncode, diagnostic(tool, err)))
    raw = log.read_bytes()
    counts = Counter()
    targets = []
    for i, (op, _, path) in enumerate(events):
        # Count repeated operations per destination, not in readdir order.
        name = os.fsdecode(raw[i*1024:(i+1)*1024].rstrip(b'\0')).split(' ', 1)[1]
        leaf = pattern(name)
        counts[op, leaf] += 1
        targets.append((op, counts[op, leaf], path, leaf))
    return targets


def check_supervisor_death(repo, trace, loose, command):
    # Killing the observer must not open a window for a competing collector.
    stopped, go = repo.base / 'paused', repo.base / 'resume'
    env = dict(repo.env, **trace, OV_OP='unlink', OV_PATH=loose.name, OV_HIT=str(stopped), OV_GO=str(go))
    lock = repo.dot / 'objects/maintenance.lock'
    with subprocess.Popen(argv(FORI, command), env=env, cwd=repo.root, start_new_session=True,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE) as p:
        deadline = time.monotonic() + 10
        try:
            while not stopped.exists():
                check(p.poll() is None and time.monotonic() < deadline, 'missed live worker')
                time.sleep(.005)
            stamp = private_stamp(lock)
            p.kill()
            check(p.wait(timeout=5) == -signal.SIGKILL, 'observer survived')
            other = repo.run(command + ' --no-quiet', exe=GIT)
            check(not other.returncode and b'skipping maintenance' in other.stderr and loose.exists()
                  and private_stamp(lock) == stamp, 'lost live worker exclusion')
        finally:
            go.touch()
        # The worker inherits stderr, so wait for EOF before inspecting completion.
        out, err = p.communicate(timeout=20)
    check(not out and not err and not locks(repo) and not loose.exists(), ('worker failed', out, err))
    repo.git('multi-pack-index verify')
    repo.git('fsck --full --strict --no-dangling')


def check_auto(repo, trace):
    # Check the probe against an actual read before asserting no index opens.
    hit = repo.base / 'opened'
    env = dict(repo.env, **trace, OV_OP='open', OV_PATH='.idx', OV_HIT=str(hit), OV_GO=str(repo.root))
    for cmd, opened in [('cat-file -e HEAD', True), ('-c gc.auto=6700 -c gc.autoPackLimit=1 gc --auto', False)]:
        p = subprocess.run(argv(FORI, cmd), env=env, cwd=repo.root, capture_output=True, timeout=20)
        check(not p.returncode and hit.exists() == opened, (cmd, 'index open', hit.exists(), p.stderr[:120]))
        if opened:
            hit.rmdir()


def private_stamp(path, *, optional=False):
    try:
        st = path.lstat()
    except FileNotFoundError:
        if optional:
            return None
        raise
    check(stat.S_ISREG(st.st_mode) and st.st_nlink == 1 and path.resolve() == path,
          ('not a private file', path))
    return st.st_dev, st.st_ino, st.st_ctime_ns, path.read_bytes()


def locks(repo):
    return {path: private_stamp(path) for path in repo.dot.rglob('*.lock')}


def extra_effects(effects, controls):
    # One real interruption must cover every occurrence, including repeated suffixes.
    actual = Counter(effects)
    differences = (actual - allowed for allowed in controls)
    return sorted(min(differences, key=Counter.total, default=actual).elements())


Entry = namedtuple('Entry', 'device inode links ctime mtime mode size digest kind')


def pack_kind(prefix):
    # Classify residue without logging its contents or trusting a temporary suffix.
    if not prefix:
        return 'empty'
    if prefix.startswith(b'fori repack in progress pid '):
        return 'pin'
    return {b'PACK': 'pack', b'\xfftOc': 'index', b'RIDX': 'reverse', b'MTME': 'ages',
            b'BITM': 'bitmap', b'MIDX': 'midx'}.get(prefix[:4], 'other')


def entry_stamp(path):
    # A stopped link/unlink pair can legitimately leave two names on one inode.
    st = path.lstat()
    check(stat.S_ISREG(st.st_mode) and path.resolve() == path, ('unexpected recovery entry', path.name))
    with path.open('rb') as stream:
        kind = pack_kind(stream.peek(32)[:32])
        digest = hashlib.file_digest(stream, 'sha256').hexdigest()
    after = path.lstat()
    check((after.st_dev, after.st_ino, after.st_ctime_ns) == (st.st_dev, st.st_ino, st.st_ctime_ns),
          ('entry changed while reading', path.name))
    return Entry(st.st_dev, st.st_ino, st.st_nlink, st.st_ctime_ns, st.st_mtime_ns,
                 st.st_mode, st.st_size, digest, kind)


def pinned_files(repo):
    # The marker can precede the index. Never infer ownership from its contents.
    files = {}
    for marker in repo.packs.glob('*.keep'):
        files[marker] = entry_stamp(marker)
        for suffix in ('.pack', '.idx', '.rev', '.bitmap', '.mtimes', '.promisor'):
            path = marker.with_suffix(suffix)
            if os.path.lexists(path):
                files[path] = entry_stamp(path)
    return files


def check_pins(repo, before):
    current = pinned_files(repo)
    for path, stamp in before.items():
        check(current.get(path) == stamp, ('changed pinned file', path.name))
    # A successful repair may finish publishing an index. Protect it from now on.
    before.update(current)


def pack_drafts(repo):
    # This fixture starts without drafts. A failed link/unlink can leave both
    # an anonymous source and a published name referring to the same inode.
    return {p: entry_stamp(p) for p in repo.packs.iterdir() if p.name.startswith(('tmp_', '.tmp-'))}


def published_links(repo, drafts):
    linked = {(d.device, d.inode) for d in drafts.values() if d.links > 1}
    names = {}
    if linked:
        for path in repo.packs.iterdir():
            if path in drafts:
                continue
            st = path.lstat()
            key = st.st_dev, st.st_ino
            if key in linked:
                names.setdefault(key, []).append(path)
    return names


def check_drafts(repo, before, published=None):
    current = pack_drafts(repo)
    for path, stamp in before.items():
        after = current.get(path)
        if after == stamp:
            continue
        # A completed repack can replace the published link, not its draft.
        # Require a witnessed two-name inode and unchanged draft identity and contents.
        key = stamp.device, stamp.inode
        peers = (published or {}).get(key, [])
        check(after is not None and stamp.links == 2 and after.links == 1 and len(peers) == 1
              and re.fullmatch(r'(?:pack|loose)-(?:[0-9a-f]{40}|[0-9a-f]{64})', peers[0].stem)
              and peers[0].suffix == {'pack': '.pack', 'index': '.idx', 'reverse': '.rev'}.get(stamp.kind)
              and after == stamp._replace(links=1, ctime=after.ctime),
              ('changed pack draft during recovery', path.name))
        print('retired published pack link', peers[0].suffix, stamp.kind, flush=True)
    before.update(current)


def pack_effects(repo, drafts):
    effects = []
    aliases = {}
    for path, stamp in drafts.items():
        role = 'named' if path.name.startswith('.tmp-') else 'temporary'
        effects.append(('pack-stage', (role, stamp.kind)))
        if stamp.links > 1:
            aliases.setdefault((stamp.device, stamp.inode, stamp.links), []).append((role, stamp.kind))
    published = published_links(repo, drafts)
    for (device, inode, links), names in aliases.items():
        names.extend(('published', p.suffix) for p in published.get((device, inode), []))
        effects.append(('pack-alias', (links, tuple(sorted(names)))))
    return effects


def table_inventory(repo, *, clean=False):
    # Do not use a listed name as a path until it matches a real directory entry.
    directory = repo.dot / 'reftable'
    listing = directory / 'tables.list'
    names = private_stamp(listing)[-1].decode().splitlines()
    actual = {p.name for p in directory.iterdir() if p != listing}
    listed = set(names)
    check(names and len(names) == len(listed) and listed <= actual and (not clean or listed == actual),
          ('missing, repeated or unlisted table', names, sorted(actual)))
    records = []
    for name in names:
        path = directory / name
        entry = table(private_stamp(path)[-1])
        start, end = entry['range']
        check(name.startswith(f'0x{start:012x}-0x{end:012x}-') and name.endswith('.ref'),
              ('wrong update range', name, entry['range']))
        records.append((path.stat().st_mode, entry))
    # An interrupted link can leave the final name and its staging name on one inode.
    # Record both without granting cleanup authority over either.
    residue = {}
    for name in sorted(actual - listed):
        if name.endswith('.lock'):
            continue  # Handled by the dead-lock ownership checks.
        residue[name] = entry_stamp(directory / name)
    return (listing.stat().st_mode, records), residue


def table_effects(residue):
    effects = []
    aliases = {}
    for name, stamp in residue.items():
        if name.endswith('.ref'):
            effects.append(('orphan', pattern(name)))
        elif re.fullmatch(r'tmp_fori_\d+_\d+|0x[0-9a-f]+-0x[0-9a-f]+-[0-9a-f]{8}\.temp\.[a-zA-Z0-9]{6}', name):
            effects.append(('table-stage', 'written' if stamp.size else 'empty'))
        else:
            effects.append(('table-extra', name))
        if stamp.links != 1:
            aliases.setdefault((stamp.device, stamp.inode, stamp.links), []).append(effects[-1])
    for (_, _, links), entries in aliases.items():
        effects.append(('table-alias', (links, tuple(sorted(entries)))))
    return effects


def linked_drafts(targets):
    # The final link is installed, but the new list has not been published yet.
    return {number for number, (previous, target) in enumerate(zip(targets, targets[1:]), 2)
            if previous[0] == 'link' and previous[2].startswith('.git/reftable/') and previous[2].endswith('.ref')
            and target[0] == 'unlink' and target[2] == '.git/reftable/tmp'}


def original_tables(repo):
    # Only call on the clean seed. Recheck these exact generations before any retry.
    return {path: private_stamp(path) for path in (repo.dot / 'reftable').iterdir()}


def file_refs(repo):
    # A loose ref can hide a torn or stale packed row from both readers.
    packed = repo.dot / 'packed-refs'
    stamp = private_stamp(packed, optional=True)
    image = None if stamp is None else (packed.stat().st_mode, stamp[-1])
    loose = {}
    root = repo.dot / 'refs'
    check(stat.S_ISDIR(root.lstat().st_mode), 'invalid loose reference directory')
    for path in root.rglob('*'):
        if path.name.endswith('.lock') or stat.S_ISDIR(path.lstat().st_mode):
            continue
        loose[path.relative_to(repo.dot)] = private_stamp(path)
    return image, loose


def file_image(repo):
    # Clean runs start on separate copies, so inode numbers cannot be compared.
    packed, loose = file_refs(repo)
    return packed, {path: stamp[-1] for path, stamp in loose.items()}


class FilePublication:
    """Check one pack-refs transaction: publish before pruning, never resurrect loose refs."""
    def __init__(self, repo, completed):
        self.packed, self.loose = file_refs(repo)
        self.completed, self.survivors = completed
        check(not os.path.lexists(repo.dot / 'packed-refs.new'), 'packed draft in seed')

    def observe(self, repo, stage):
        packed, loose = file_refs(repo)
        check(packed == self.packed or packed == self.completed, 'torn or reverted packed references')
        check(self.survivors.keys() <= loose.keys() <= self.loose.keys(), 'lost or resurrected loose reference')
        for path, stamp in loose.items():
            check(stamp == self.loose[path], ('changed loose reference generation', path))
        if packed != self.completed:
            check(loose == self.loose, 'loose reference removed before packed publication')
        if stage is not None:
            check(packed != self.completed and self.completed is not None and self.completed[1].startswith(stage[-1]),
                  'invalid packed reference draft')
        self.packed, self.loose = packed, loose

    def finished(self):
        return self.packed == self.completed and {p: s[-1] for p, s in self.loose.items()} == self.survivors


def recover(repo, tool, command, names, expected, done, *, stacks, protected, files=None):
    pins = {}
    drafts = {}

    def check_state(published=None):
        check_pins(repo, pins)
        check_drafts(repo, drafts, published)
        check(private_stamp(stage, optional=True) == staged, 'lost or changed staging file during retry')
        if files is not None:
            files.observe(repo, staged)
        # An empty symbolic HEAD log may still display the branch's entries.
        # Compare the original bytes before a retry can conceal any damage.
        for path, contents in protected.items():
            check(private_stamp(path)[-1] == contents, ('changed protected file', path))
        verify(repo, names, expected)

    # The seed has no locks and the only writer group has exited. Snapshot
    # before even the first retry; a substituted lock must never be removed.
    dead = locks(repo)
    packing = repo.dot / 'packed-refs.lock' in dead
    if packing:
        locked = private_stamp(repo.dot / 'packed-refs', optional=True)
    stage = repo.dot / 'packed-refs.new'
    staged = private_stamp(stage, optional=True)
    check((repo.dot / 'reftable').exists() == (stacks is not None), 'changed reference storage')
    if stacks is not None:
        interrupted, residue = table_inventory(repo)
        check(interrupted in stacks, ('torn interrupted table stack', interrupted))
        if residue:
            print('interrupted tables', tool.name, residue, flush=True)
    check_state()
    if files is not None and command in (COMMANDS['gc'], COMMANDS['pack-refs']):
        print('interrupted file refs', tool.name, 'published', files.packed == files.completed,
              'loose', len(files.loose), 'draft bytes', len(staged[-1]) if staged else None, flush=True)
    if drafts:
        print('interrupted pack drafts', tool.name, sorted(pack_effects(repo, drafts)), flush=True)
    published = published_links(repo, drafts)
    retry = repo.run(command, exe=tool)
    check_state(published if not dead and not retry.returncode else None)
    effects = []
    if dead:
        check(locks(repo) == dead, 'lock changed during retry')
        if packing:
            check(private_stamp(repo.dot / 'packed-refs', optional=True) == locked,
                  'changed packed reference generation under lock')
        if stacks is not None:
            blocked, pending = table_inventory(repo)
            check(blocked in stacks, ('torn blocked table stack', blocked))
            # A stack cleanup can retire obsolete tables. A surviving name must not be substituted.
            for name in residue.keys() & pending.keys():
                check(pending[name] == residue[name], ('changed unlisted table before lock removal', name))
            if pending != residue:
                print('blocked retry tables', tool.name, pending, flush=True)
                residue.update(pending)
        graph_lock = repo.dot / 'objects/info/commit-graph.lock'
        if command == COMMANDS['gc'] and graph_lock in dead:
            check(retry.returncode == 128 and os.fsencode(graph_lock.resolve()) in retry.stderr,
                  ('GC ignored a blocked graph publication', retry.returncode, diagnostic(tool, retry.stderr)))
        if not retry.returncode or not any(os.fsencode(p.name) in retry.stderr for p in dead):
            for p in dead:
                effects.append(('skip' if not retry.returncode else 'unnamed', pattern(p.name)))
        print('dead', tool.name, retry.returncode, sorted(p.name for p in dead), diagnostic(tool, retry.stderr), flush=True)
        for path, stamp in dead.items():
            check(private_stamp(path) == stamp, 'lost dead lock ownership')
            path.unlink()
        published = published_links(repo, drafts)
        retry = repo.run(command, exe=tool)
        check_state(published if not retry.returncode else None)
        if command == COMMANDS['gc'] and graph_lock in dead:
            graph = graph_lock.with_suffix('')
            check(not retry.returncode and graph.is_file(), ('missing graph after retry', diagnostic(tool, retry.stderr)))
            repo.git('commit-graph verify')
    check(not locks(repo), 'new lock after retry')
    repo.git('fsck --full --strict --no-dangling')
    # Only an unchanged staging file can explain a matched obstruction. A
    # successful retry must not silently leave staging debris either.
    surviving = private_stamp(stage, optional=True)
    if surviving is not None:
        check(staged == surviving, 'new or changed staging file after retry')
    if files is not None:
        files.observe(repo, surviving)
    # A valid publication prefix is not a completed retry, even on exit zero.
    if (retry.returncode or result(repo) not in done or surviving is not None
            or (files is not None and not files.finished())):
        named = (packing and retry.returncode and surviving is not None
                 and os.fsencode(stage.name) in retry.stderr)
        effects.append(('blocked-stage' if named else 'incomplete', retry.returncode))
        print('retry', retry.returncode, diagnostic(tool, retry.stderr), flush=True)
    check_drafts(repo, drafts)
    effects.extend(pack_effects(repo, drafts))
    for path in repo.packs.iterdir():
        if path.suffix == '.keep':
            effects.append(('pin', path.suffix))
        elif path.suffix in ('.rev', '.pack') and not path.with_suffix('.idx').exists():
            effects.append(('orphan', path.suffix))
    if stacks is not None:
        current, remaining = table_inventory(repo)
        check(current in stacks, ('torn retry table stack', current))
        if not retry.returncode:
            check(current == stacks[-1], ('retry differs from completed table stack', current, stacks[-1]))
        for name in residue.keys() & remaining.keys():
            check(remaining[name] == residue[name], ('changed unlisted table entry', name))
        effects.extend(table_effects(remaining))
        if remaining:
            print('retry tables', tool.name, remaining, flush=True)
    return effects


def phase(target):
    op, _, path, _ = target
    # Match publication boundaries, not client-specific temporary filenames.
    if path.startswith('.git/reftable/'):
        if path.endswith('.ref') and op == 'unlink':
            return path
        if path.endswith('.ref') or path.endswith('tables.list') or path.endswith('tables.list.lock'):
            return 'publish-table'
        return 'prepare-table'
    if path.endswith('packed-refs.new'):
        return 'stage-refs'
    if path.startswith('.git/objects/pack/') and 'multi-pack-index' not in path:
        if op == 'unlink' and Path(path).name.startswith('pack-'):
            return 'retire' + Path(path).suffix
        return 'publish-pack'
    return path.removesuffix(' (deleted)')


def replay(base, trace, args):
    algo, refs = args.kind.split('-')
    r = Repo(base, FORI, trace, refs == 'reftable', algorithm=algo)
    for key, value in [('core.fsync', 'all'), ('pack.threads', '1'), ('gc.reflogExpire', 'never'),
                       ('gc.reflogExpireUnreachable', 'never')]:
        r.git(f'config {key} {value}')
    r.git('repack -ad')
    if args.command == 'gc':
        check_auto(r, trace)
    r.commit('three')
    # Leave a real second table for the explicit compaction under test.
    r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION'] = '0'
    r.git('branch witness HEAD^')
    del r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION']
    oid = r.oid('HEAD:one')
    loose = r.dot / 'objects' / oid[:2] / oid[2:]
    loose.parent.mkdir(exist_ok=True)
    loose.write_bytes(zlib.compress(b'blob 4\0one\n'))
    names = r.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    expected = receipts(r, GIT, names)
    check(expected[1] and expected[2] and b' missing\n' not in expected[3], 'incomplete initial receipts')
    verify(r, names, expected)
    saved = base / 'saved'
    shutil.copytree(r.root, saved)
    command = COMMANDS[args.command]
    check(not locks(r), 'lock in seed')
    check(not pack_drafts(r), 'pack draft in seed')
    unchanged = [r.dot / 'index', *(r.root / name for name in ('one', 'two', 'three'))]
    if refs == 'files':
        unchanged.extend(r.dot / name for name in ('HEAD', 'logs/HEAD', 'logs/refs/heads/main', 'logs/refs/heads/witness'))
    protected = {path: private_stamp(path)[-1] for path in unchanged}
    initial = table_inventory(r, clean=True)[0] if refs == 'reftable' else None
    stacks = None
    completed_files = None
    deadline = time.monotonic() + 480
    failures = []
    reference = {}

    def reset():
        shutil.rmtree(r.root)
        shutil.copytree(saved, r.root)

    for tool, subset, control in [(GIT, args.git_site, True), (FORI, args.site, False)]:
        reset()
        targets = execute(r, trace, tool, command)
        verify(r, names, expected)
        check(not pack_drafts(r), 'pack draft after clean run')
        done = [result(r)]
        if args.command == 'maintenance':
            check(not r.run(command, exe=tool).returncode, 'clean repeat refused')
            check(not pack_drafts(r), 'pack draft after clean repeat')
            done.append(result(r))
            verify(r, names, expected)
        if initial is not None:
            # Expiry is disabled; the fixture can only retain or compact the original stack.
            completed = table_inventory(r, clean=True)[0]
            if control:
                stacks = (initial, completed)
            else:
                check(completed == stacks[-1], ('clean table stack differs from Git', completed, stacks[-1]))
        else:
            check(not os.path.lexists(r.dot / 'packed-refs.new'), 'packed draft after clean run')
            if control:
                completed_files = file_image(r)
            else:
                check(file_image(r) == completed_files, 'clean file references differ from Git')
        ops = {op for op, *_ in targets}
        check('unlink' in ops and (args.command == 'prune' or 'write' in ops or
              tool == GIT and args.command == 'pack-refs' and 'rename' in ops), ('missing mutation coverage', ops))
        if args.command == 'prune':
            check(not loose.exists(), 'no duplicate pruned')
        print('baseline', tool.name, args.kind, command, sorted(ops), flush=True)
        if tool == FORI and tool != GIT and not args.list and args.command == 'maintenance':
            reset()
            check_supervisor_death(r, trace, loose, command)
            verify(r, names, expected)
            check(result(r) in done, 'worker did not finish after supervisor death')
            print('PASS worker retained exclusion and finished after supervisor death', flush=True)
            # Substitute the lock at a real duplicate-removal stop, then kill the pack writer.
            publish = next(t for t in targets if t[0] == 'link' and t[2].endswith('.pack'))
            for change in ('replace', 'edit'):
                reset()
                execute(r, trace, tool, command, publish, 'SIGKILL', peer=loose, lock_change=change)
                verify(r, names, expected)
                print('PASS supervised worker retained peer maintenance.lock', change, flush=True)
        if tool == FORI and not args.list and (args.command == 'repack' or
                                              (args.command == 'pack-refs' and refs == 'reftable')):
            reset()
            if args.command == 'repack':
                old = next(r.packs.glob('pack-*.pack'))
                retire = next(t for t in targets if t[0] == 'unlink' and t[2].endswith(old.name))
            else:
                retire = next(t for t in targets if t[0] == 'unlink' and t[2].endswith('.ref'))
                old = next((r.dot / 'reftable').glob(Path(retire[2]).name.replace('#', '????????')))
            execute(r, trace, tool, command, retire, 'EIO', peer=old)
            verify(r, names, expected)
        drafts = linked_drafts(targets)
        if not control and tool != GIT and initial is not None and args.command in ('gc', 'pack-refs'):
            check(drafts, 'missing post-link table unlink gate')
        check(not subset or set(subset) <= set(range(1, len(targets)+1)), ('missing requested site', subset))
        for number, target in enumerate(targets, 1):
            if subset and number not in subset:
                continue
            print('site', tool.name, number, *target[:3], flush=True)
            if args.list:
                continue
            for error in args.error or ERRORS:
                check(time.monotonic() < deadline, 'replay budget exceeded')
                reset()
                files = FilePublication(r, completed_files) if completed_files is not None else None
                rollback = not control and error != 'SIGKILL' and number in drafts
                if rollback:
                    original = original_tables(r)
                unexpected = execute(r, trace, tool, command, target, error, control=control, rollback=rollback)
                if unexpected is not None:
                    print('FAILED CONTROL', number, error, target[:3], unexpected[0],
                          diagnostic(tool, unexpected[1]), flush=True)
                    failures.append(('control', number, error, unexpected[0]))
                if rollback:
                    active, residue = table_inventory(r)
                    unchanged = all(private_stamp(p, optional=True) == stamp for p, stamp in original.items())
                    if not unchanged or active != initial or residue or locks(r):
                        print('FAILED TABLE ROLLBACK', number, error, 'original stack', active == initial,
                              'same generations', unchanged, 'residue', residue, flush=True)
                        failures.append(('table rollback', number, error, sorted(residue)))
                    else:
                        print('PASS table rollback before retry', number, error, flush=True)
                effects = recover(r, tool, command, names, expected, done, stacks=stacks, protected=protected,
                                  files=files)
                if effects:
                    print('effects', tool.name, number, error, sorted(effects), flush=True)
                if tool == FORI and ('pin', '.keep') in effects and error == 'SIGKILL':
                    pins = pinned_files(r)
                    probe_drafts = pack_drafts(r)
                    for probe in ('count-objects -v', 'gc --no-detach'):
                        p = r.run(probe, exe=tool)
                        check_pins(r, pins)
                        check(pack_drafts(r) == probe_drafts, ('pack drafts changed during probe', probe))
                        check(not p.returncode and b'retained fori repack pin' in p.stderr,
                              (probe, p.returncode, diagnostic(tool, p.stderr)))
                        verify(r, names, expected)
                    print('PASS retained pin diagnostics and GC receipts', number, flush=True)
                key = (phase(target), error)
                if control:
                    trials = reference.setdefault(key, [])
                    if unexpected is None:
                        trials.append(Counter(effects))
                elif reference.get(key) == []:
                    # All matching controls failed. Report the effects without claiming a regression.
                    print('UNPAIRED', number, error, key[0], sorted(effects), flush=True)
                    failures.append(('unpaired', number, error, sorted(effects)))
                else:
                    worse = extra_effects(effects, reference.get(key, []))
                    if not worse and any(k == 'blocked-stage' for k, _ in effects):
                        print('MATCHED BLOCKER', number, error, key[0], flush=True)
                    if worse or any(k == 'incomplete' for k, _ in effects):
                        label = 'WORSE' if worse else 'BOTH INCOMPLETE'
                        print(label, args.kind, args.command, number, error, key[0], sorted(worse or effects), flush=True)
                        failures.append((number, error, sorted(worse or effects)))
        if not args.list:
            print('both clients read every receipt before and after retry', tool.name, args.error or ERRORS, flush=True)
    if not args.list:
        check(not failures, ('failed control, WORSE or incomplete', failures))
        print('PASS', args.kind, command, 'paired recovery')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-files', 'sha1-reftable', 'sha256-files', 'sha256-reftable'])
    parser.add_argument('--command', required=True, choices=COMMANDS)
    parser.add_argument('--site', type=int, action='append')
    parser.add_argument('--git-site', type=int, action='append')
    parser.add_argument('--error', choices=ERRORS, action='append')
    parser.add_argument('--list', action='store_true')
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        base = Path(tmp).resolve()
        trace = build_trace(base, io_errors=True)
        for tool in GIT, FORI:
            require_dynamic(tool, trace, base)
        replay(base, trace, args)
