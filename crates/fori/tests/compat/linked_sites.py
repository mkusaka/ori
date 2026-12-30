"""Publication boundary for the two-stack update-ref fixture, before compaction."""
from collections import Counter

COMMON = '.git/reftable/'
PRIVATE = '.git/worktrees/linked/reftable/'
BRANCH = 'refs/heads/linked'


def publication(target, sync):
    if target not in ('HEAD', BRANCH):
        raise ValueError('unknown linked update target')
    first, second = (PRIVATE, COMMON) if target == 'HEAD' else (COMMON, PRIVATE)
    events = []
    counts = Counter()

    def add(op, path):
        counts[op] += 1
        # Only the common temporary close is injected by leaf in this prefix.
        nth = 1 if (op, path) == ('close', COMMON+'tmp') else counts[op]
        events.append((op, nth, path))

    for root in (first, second):
        generation = 5 if root == COMMON else 4
        member = f'0x{generation:012x}-0x{generation:012x}-#.ref'
        add('write', root+'tmp')
        if sync:
            add('fsync', root+'tmp')
        for _ in range(3):
            add('write', root+'tables.list.lock')
        if sync:
            add('fsync', root+'tables.list.lock')
        add('close', root+'tables.list.lock')
        add('close', root+'tmp')
        add('link', root+member)
        if sync:
            add('unlink', root+'tmp')
    add('write', first+'tables.list.new')
    if sync:
        add('fsync', first+'tables.list.new')
    add('close', first+'tables.list.new')
    add('link', first+'tables.list.prev')
    add('rename', first+'tables.list')
    add('rename', second+'tables.list')
    if sync:
        add('unlink', first+'tables.list.prev')
    return events
