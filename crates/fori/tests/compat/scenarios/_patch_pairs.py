"""Batch the algorithm matrix by tree so process count is independent of pair count."""
import itertools
import random

from . import step


def pairs(count):
    rng = random.Random(982031)
    for i in range(count):
        end = b'\r\n' if i % 5 == 0 else b'\n'
        rows = [rng.choice((b'x', b'    y', b'}', b'{', b'', b'word pair'))
                for _ in range(rng.randrange(18, 48))]
        if i % 7 == 0:
            rows[7:7] = [b'common'] * 128
        if i % 6 == 0:
            rows[4] = b'raw\0bytes'
        at = rng.randrange(1, len(rows) - 6)
        moved = rows[:at] + rows[at + 5:] + rows[at:at + 5]
        moved.insert(rng.randrange(len(moved)), b'changed\0line' if i % 6 == 0 else b'changed')
        suffix = b'' if i % 4 == 0 else end
        # Keep ignored changes outside the context of the moved block. Such
        # patches should apply, but need not reconstruct the unfiltered tree.
        tail = [b'anchor'] * 8
        last = str(i).encode()
        old = rows + tail + [b'a b'] + tail + [last]
        new = moved + tail + [b'a  b'] + tail + [b'', last]
        yield end.join(old) + suffix, end.join(new) + suffix


def algorithms(r, count=2000):
    data = bytearray()
    inputs = list(pairs(count))
    assert len(set(inputs)) == count
    for version in (0, 1):
        data.extend(b'commit refs/heads/main\ncommitter Test <test@example.org> 1700000000 +0000\ndata 1\nx\n')
        for i, pair in enumerate(inputs):
            body = pair[version]
            data.extend(f'M 100644 inline pair-{i:04}\ndata {len(body)}\n'.encode() + body + b'\n')
        data.extend(b'\n')
    # Both independently built fixtures must publish the same pack names.
    r.setup('config', 'pack.threads', '1')
    r.setup('fast-import', '--quiet', data=data)
    r.setup('update-server-info')
    target = r.setup('rev-parse', 'HEAD^{tree}')
    flags = ('--minimal', '-w', '-b', '--ignore-blank-lines')
    for algorithm in ('myers', 'minimal', 'patience', 'histogram'):
        # Keep the ignored-change results without walking thousands of loose
        # files in every before/after snapshot of the next algorithm.
        if algorithm != 'myers':
            # Repack walks unreachable loose objects in directory order. Feed
            # them in ID order and add at most one new pack to the catalog.
            objects = r.root / '.git/objects'
            loose = sorted(p.parent.name + p.name for p in objects.glob('[0-9a-f][0-9a-f]/*'))
            if loose:
                r.setup('pack-objects', '-q', '.git/objects/pack/pack', data=('\n'.join(loose) + '\n').encode())
                r.setup('prune-packed')
                r.setup('update-server-info')
        for enabled in itertools.product((False, True), repeat=len(flags)):
            extra = itertools.compress(flags, enabled)
            args = ('diff', '--text', '--full-index', '--diff-algorithm=' + algorithm,
                    *extra, 'HEAD^', 'HEAD')
            patch = r.setup(*args)
            assert patch.count(b'diff --git ') == count, args
            yield step(*args)
            r.setup('read-tree', 'HEAD^')
            yield step('apply', '--cached', '--whitespace=nowarn', data=patch)
            if any(enabled[1:]):
                changed = r.setup('diff-index', '--cached', '--name-only', 'HEAD^')
                assert len(changed.splitlines()) == count, args
            else:
                assert r.setup('write-tree') == target, args
