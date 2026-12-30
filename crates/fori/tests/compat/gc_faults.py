"""Bind each GC fault to the last successful expiry manifest replacement."""
import os
import stat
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


class Expiry:
    def __init__(self, r, stack):
        writers.check_listed_tables(r)
        self.manifest = r.dot/'reftable/tables.list'
        name, = self.manifest.read_text().splitlines()
        self.base = self.manifest.parent/name
        self.pins = []
        for path in (self.base, self.manifest):
            held = stack.enter_context(path.open('rb'))
            self.pins.append((path, held, held.read()))

    def check(self, r, algorithm, expectation, result, site):
        clean, (phase, ranges) = expectation
        writers.check_listed_tables(r)
        for path, held, data in self.pins:
            replaced = path == self.manifest and ranges != BASE
            same = os.path.samestat(path.stat(), os.fstat(held.fileno()))
            held.seek(0)
            if same == replaced or held.read() != data:
                raise RuntimeError(('changed GC input or wrong manifest generation', site, path.name))
        check_image(clean, writers.retry_state(r, algorithm), ranges)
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
        print('verified GC expiry prefix', phase, ranges, site, flush=True)
