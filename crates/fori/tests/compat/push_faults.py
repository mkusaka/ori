"""Check local tracking failures after an acknowledged, successful push."""
import os
import stat

import retry_tables
import writers


REMOTE = 'refs/heads/published'
RECEIVED = ('rename', '../source/.git/'+REMOTE)
TRACK = '.git/'+writers.TRACKING
LOG = '.git/logs/'+writers.TRACKING
LOCK = '.git/reftable/tables.list.lock'


def phases(events, tables, compacting):
    # The receiver can close its maintenance lock on either side of tracking.
    # Keep it in the global ordinal counts, never in the local transaction.
    moves = [i for i, event in enumerate(events) if event[::2] == RECEIVED]
    local = [(i, event) for i, event in enumerate(events) if event[2].startswith('.git/')]
    if len(moves) != 1 or not local or moves[0] >= local[0][0]:
        raise RuntimeError('missing receiver publication before tracking')
    if tables:
        expected = retry_tables.push_append()
        labels = ['append']*len(expected)
        if compacting:
            tail = [event for _, event in local[len(expected):]]
            if set(tail) != compacting or len(tail) != len(compacting):
                raise RuntimeError('unexpected tracking compaction tail')
            # final_compaction already checked every input, draft and list move.
            expected.extend(event[::2] for event in tail)
            labels.extend(['compact']*len(tail))
        else:
            expected.append(('close', LOCK))
            labels.append('guard')
    else:
        expected = [('write', TRACK+'.lock')]*2 + [('close', TRACK+'.lock'), ('close', LOG+'.lock'),
                    ('write', LOG), ('close', LOG), ('rename', TRACK)]
        labels = ['ref']*3 + ['log']*4
    if [event[::2] for _, event in local] != expected:
        raise RuntimeError(('unexpected sender tracking sequence', local))
    for i, (op, nth, path) in local:
        leaf = op == 'close' and path != LOCK
        if nth != 1 + sum(o == op and (not leaf or p == path) for o, _, p in events[:i]):
            raise RuntimeError(('shifted sender tracking event', op, nth, path))
    return dict(zip((event for _, event in local), labels, strict=True))


def check_image(initial, clean, actual, phase):
    # The sender has not committed. Only the receiver and the specific empty
    # directories reached while locking the local files may have changed.
    expected = {k: v for k, v in initial.items() if not k.startswith('source/')}
    expected.update((k, v) for k, v in clean.items() if k.startswith('source/'))
    dirs = [] if phase == 'append' else ['refs/remotes']
    if phase == 'log':
        dirs += ['logs/refs/remotes', 'logs/refs/remotes/origin']
    for directory in dirs:
        path = 'repo/.git/'+directory
        if not stat.S_ISDIR(clean[path]):
            raise RuntimeError(('invalid tracking directory', path))
        expected[path] = clean[path]
    if actual != expected:
        changed = sorted(k for k in expected.keys() | actual.keys() if expected.get(k) != actual.get(k))
        raise RuntimeError(('incorrect push image before tracking publication', phase, changed))


def acknowledged(r, stack, initial, clean, algorithm, phase, site, result, tip):
    lines = result.stderr.splitlines()
    if (result.returncode != 128 or lines[:2] != [b'To ../source', b' * [new branch]      main -> published']
            or not any(line.startswith(b'fatal: ') and os.strerror(site[3]).encode() in line for line in lines)):
        raise RuntimeError(('missing push acknowledgement or tracking error', phase, site, result.stderr[:240]))
    # check_publication separately verifies pending compaction and recovery copies.
    if phase == 'guard':
        retry_tables.compaction_diagnostic(result, 'push', site)
        if writers.retry_state(r, algorithm) != clean:
            raise RuntimeError('idle guard failure lost published tracking state')
    elif phase != 'compact':
        if b'automatic reftable compaction failed' in result.stderr:
            raise RuntimeError('spurious tracking compaction diagnostic')
        check_image(initial, clean, writers.retry_state(r, algorithm), phase)
    writers.check_peer(r, 'push', tip, False)
    ref = tip.encode()+b'\n'
    log = clean['source/.git/logs/'+REMOTE][1]
    if (not log.startswith(b'0'*len(tip)+b' '+tip.encode()+b' ') or log.count(b'\n') != 1
            or not log.endswith(b'\tpush\n')):
        raise RuntimeError('expected one receiver creation log')
    pins = []
    for name, data in ((REMOTE, ref), ('logs/'+REMOTE, log)):
        path = r.base/'source/.git'/name
        if path.is_symlink() or not path.is_file():
            raise RuntimeError(('invalid receiver acknowledgement', name))
        held = stack.enter_context(path.open('rb'))
        if held.read() != data:
            raise RuntimeError(('changed receiver acknowledgement', name))
        pins.append((path, held, os.fstat(held.fileno()), data))
    return pins


def unchanged(pins, phase, site):
    for path, held, before, data in pins:
        current = path.lstat()
        held.seek(0)
        if (not os.path.samestat(before, current) or current.st_ctime_ns != before.st_ctime_ns
                or current.st_mtime_ns != before.st_mtime_ns or held.read() != data):
            raise RuntimeError(('retry rewrote acknowledged receiver state', phase, site, path.name))
    print('verified push receiver unchanged through tracking retry', phase, site, flush=True)
