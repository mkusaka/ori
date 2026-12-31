"""Check destructive receipts against writers racing the same reflog."""
from copy import copy
import hashlib
import re
import struct
import time

from mixed_checks import Loss


STASH = 'refs/stash'
LOG = 'refs/heads/cuts'


def dropped(output):
    matches = re.findall(r'^Dropped (?:refs/)?stash@\{0\} \(([0-9a-f]{40}|[0-9a-f]{64})\)$', output, re.M)
    if len(matches) != 1:
        raise Loss(('missing drop acknowledgement', output))
    return matches[0]


def published(output, error, epoch, tip):
    """Whether a failed push still published its stash, before its reset or before a peer cut it."""
    return (output == f'Saved working directory and index state On shelf: {epoch}\n'
            or f'fatal: stash reflog no longer records saved commit {tip}' in error
            or f'({tip}). Inspect with ' in error and 'fatal: refs/stash changed after publication' in error)


def log_result(before, appended, deleted, actual, order=None):
    # Delete @{1}, never the tip. The selector can resolve before or after
    # the append, but a cut must never roll back the acknowledged new tip.
    allowed = [before + appended]
    if deleted:
        allowed = []
        if order != 'append':
            allowed.append(before[:-2] + before[-1:] + appended)
        if appended and order != 'delete':
            allowed.append(before[:-1] + appended)
    if actual not in allowed:
        raise Loss(('reflog delete', allowed, actual))
    if deleted:
        return before[-2] if actual == before[:-2] + before[-1:] + appended else before[-1]


def verify_graph(repo, dropped_ids):
    # A commit-graph is a cache, not a root. Check every indexed commit
    # before allowing a rebuild after explicit removal and repacking.
    path = repo.root/'.git/objects/info/commit-graph'
    if not dropped_ids or not path.is_file():
        return
    command = ['commit-graph', 'verify', '--no-progress']
    code, out, err = repo.call(repo.git, command)
    if not code:
        return
    raw = path.read_bytes()
    width = hashlib.new(repo.algo).digest_size
    if (code != 1 or out or len(raw) < 8+width or raw[:5] != b'CGPH\x01' or raw[7]
            or raw[5] != (1 if width == 20 else 2)
            or hashlib.new(repo.algo, raw[:-width]).digest() != raw[-width:]):
        raise Loss(('commit-graph', code, out, err))
    chunks = [struct.unpack_from('>4sQ', raw, 8+i*12) for i in range(raw[6]+1)]
    data, = (raw[start:end] for (tag, start), (_, end) in zip(chunks, chunks[1:]) if tag == b'OIDL')
    ids = [data[i:i+width].hex().encode() for i in range(0, len(data), width)]
    found = repo.setup('-c', 'core.commitGraph=false', 'cat-file', '--batch-check=%(objectname) %(objecttype)',
                       data=b'\n'.join(ids)+b'\n').splitlines()
    missing = [oid for oid, row in zip(ids, found) if row == oid+b' missing']
    expected = b''.join(b'error: Could not read '+oid+b'\nfailed to parse commit '+oid+
                        b' from object database for commit-graph\n' for oid in missing)
    if (not missing or not set(missing) <= dropped_ids or expected != err or len(found) != len(ids)
            or any(row not in (oid+b' commit', oid+b' missing') for oid, row in zip(ids, found))):
        raise Loss(('commit-graph missing or corrupt', missing, err))
    print('refresh graph after explicit cuts', missing, flush=True)
    repo.setup('commit-graph', 'write', '--reachable')
    repo.setup(*command)
    return tuple(missing)


def check_stash_log(repo, stashes):
    history = repo.setup('reflog', 'show', '--format=%H %gs', STASH).splitlines()
    expected = [oid+b' On shelf: '+data.rstrip(b'\n') for oid, data in reversed(stashes.items())]
    if history != expected:
        raise Loss(('stash reflog', expected, history))


def controls():
    a, b, c = (bytes([digit])*40 for digit in b'abc')
    assert dropped(f'Dropped stash@{{0}} ({a.decode()})\n') == a.decode()
    assert log_result([a, b], [c], True, [a, c]) == b
    assert log_result([a, b], [c], True, [b, c]) == a
    for actual, order in [([a, b], None), ([c], None), ([a, c], 'delete'), ([b, c], 'append')]:
        try:
            log_result([a, b], [c], True, actual, order)
        except Loss:
            continue
        raise AssertionError(('accepted invalid log cut', actual, order))
    print('caught rolled-back append, double cut and non-overlapping wrong cuts')


class Cuts:
    def __init__(self, shared, restore, refs):
        self.repo = shared
        # The rest of the fixture uses fixed old commit dates. A simultaneous
        # GC may legitimately expire those records. Keep this log current.
        self.writer = copy(shared)
        self.writer.env = dict(shared.env, GIT_COMMITTER_DATE=f'{int(time.time())} +0000')
        self.restore = restore
        self.stashes = {}
        self.history = []
        self.removed = set()
        self.base = refs['refs/heads/main']
        self.targets = []
        for label in ('middle', 'new'):
            oid = shared.setup('commit-tree', 'HEAD^{tree}', '-p', 'HEAD', '-m', label).strip()
            name = 'refs/heads/cut-'+label
            shared.setup('update-ref', name, oid.decode())
            refs[name] = oid
            self.targets.append(oid)

    def schedule(self, jobs, opts, epoch, refs):
        middle, new = self.targets
        # The same tips recur, so keep the message as well as the ID. This
        # distinguishes losing an older occurrence from cutting the right one.
        message = 'prepare '+str(epoch)
        for oid in (self.base, middle):
            self.writer.setup('update-ref', '-m', message, LOG, oid.decode())
            self.history.append(oid+b' '+message.encode())
        refs[LOG] = middle
        jobs.append((self.writer, opts.upstream, ('update-ref', '-m', 'append '+str(epoch), LOG,
                                              new.decode(), middle.decode()), ('append', LOG, new)))
        jobs.append((self.repo, opts.fori, ('reflog', 'delete', '--rewrite', '--updateref', LOG+'@{1}'),
                     ('delete', LOG, b'@{1}')))
        self.action = None
        if self.stashes and epoch % 3 != 1:
            self.action = 'drop' if epoch % 3 == 2 else 'pop'
            if self.action == 'pop':
                self.restore.setup('reset', '--hard', '-q', 'HEAD')
            jobs.append((self.restore, opts.fori, ('stash', self.action, 'stash@{0}'),
                         (self.action, STASH, next(reversed(self.stashes)))))

    def verify(self, epoch, results, refs, objects, saved, index_tip):
        receipts = {r['receipt'][0]: r['receipt'][2] for r in results if r['receipt']}
        appended = []
        if 'append' in receipts:
            refs[LOG] = self.targets[1]
            appended.append(refs[LOG]+b' append '+str(epoch).encode())
        actual = self.repo.setup('reflog', 'show', '--format=%H %gs', LOG).splitlines()[::-1]
        timing = {r['expected'][0]: r for r in results if 'expected' in r}
        def first(a, b):
            if timing[a]['end'] <= timing[b]['start']:
                return a
            if timing[b]['end'] <= timing[a]['start']:
                return b
        order = first('append', 'delete') if appended else None
        removed = log_result(self.history, appended, 'delete' in receipts, actual, order)
        self.history = actual
        if removed:
            print('epoch', epoch, 'deleted', LOG, removed.decode(), flush=True)

        allowed = list(self.stashes)[-1:]
        if saved:
            oid, content = saved
            self.stashes[oid] = content
            if self.action in receipts:
                order = first('stash', self.action)
                if order == 'stash':
                    allowed = [oid]
                elif order is None:
                    allowed.append(oid)
        if self.action in receipts:
            oid = receipts[self.action].encode()
            if oid not in allowed:
                raise Loss(('unexpected stash cut', self.action, oid, allowed))
            if self.action == 'pop':
                restored = (self.restore.cwd/'a').read_bytes()
                if restored != self.stashes[oid] or self.restore.setup('show', ':a') != b'first\n':
                    raise Loss(('pop restored wrong edit', oid, restored))
            del self.stashes[oid]
            if saved and saved[0] == oid:
                objects.discard(oid)
                self.removed.update((oid, index_tip))
        if not self.stashes:
            refs.pop(STASH, None)
            if self.repo.call(self.repo.git, ['show-ref', '--verify', '--quiet', STASH])[0] != 1:
                raise Loss(('unexpected stash after final drop', epoch))
            if self.repo.call(self.repo.git, ['reflog', 'exists', STASH])[0] != 1:
                raise Loss(('unexpected stash log after final drop', epoch))
            return
        refs[STASH] = next(reversed(self.stashes))
        check_stash_log(self.repo, self.stashes)
        if saved and saved[0] in self.stashes:
            # A subsequent pop must not strand commits in an older commit
            # graph. Keep the objects reachable, but never repair refs/stash.
            name = 'refs/mixed/saved-'+str(epoch)
            self.repo.setup('update-ref', name, saved[0].decode(), '')
            refs[name] = saved[0]
