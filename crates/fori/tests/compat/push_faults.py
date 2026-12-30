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
    moves = [i for i, event in enumerate(events) if event[::2] == RECEIVED]
    local = [(i, event) for i, event in enumerate(events) if event[2].startswith('.git/')]
    if len(moves) != 1 or not local or moves[0] >= local[0][0]:
        raise RuntimeError('missing receiver publication before tracking')
    # The fixture waits for maintenance without disabling its fault sites.
    maintenance = [(i, n) for i, (op, n, path) in enumerate(events)
                   if op == 'close' and path == '../source/.git/objects/maintenance.lock']
    if len(maintenance) != 1 or maintenance[0][1] != 1 or not moves[0] < maintenance[0][0] < local[0][0]:
        raise RuntimeError(('expected receiver maintenance before tracking', maintenance))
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
    status, prefix = (0, b'error: ') if phase == 'compact' else (128, b'fatal: ')
    if (result.returncode != status or lines[:2] != [b'To ../source', b' * [new branch]      main -> published']
            or not any(line.startswith(prefix) and os.strerror(site[3]).encode() in line for line in lines)):
        raise RuntimeError(('missing push acknowledgement or tracking error', phase, site, result.stderr[:240]))
    # check_publication separately verifies pending compaction and recovery copies.
    if phase == 'compact':
        if result.stdout or len(lines) != 5 or not lines[-1].startswith(prefix):
            raise RuntimeError('unexpected tracking compaction output')
    elif phase == 'guard':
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


REMOTE_REF = 'source/.git/'+REMOTE
REMOTE_LOG = 'source/.git/logs/'+REMOTE


def receiver_close(events):
    # Both senders use an external receive-pack. Locate its log close, not
    # a sender close with the same ordinal or a background maintenance lock.
    ref, log = '../'+REMOTE_REF, '../'+REMOTE_LOG
    lock = ref+'.lock'
    expected = [('write', lock)]*2 + [('close', lock), ('write', log), ('close', log), ('rename', ref)]
    remote = [e for e in events if e[2] in (lock, log, ref)]
    if [e[::2] for e in remote] != expected:
        raise RuntimeError(('unexpected receiver publication sequence', remote))
    return remote[-2]


def rejected_image(initial, clean, first, tip):
    # A rejected branch creation must not install either ref. The object
    # transfer has finished, and the log can contain at most one whole entry.
    if REMOTE_REF in initial or REMOTE_LOG in initial or clean[REMOTE_REF][1] != tip.encode()+b'\n':
        raise RuntimeError('expected a new receiver branch')
    mode, entry = clean[REMOTE_LOG]
    if (not entry.startswith(b'0'*len(tip)+b' '+tip.encode()+b' ') or entry.count(b'\n') != 1
            or not entry.endswith(b'\tpush\n')):
        raise RuntimeError('invalid receiver creation entry')
    expected = initial | {k: v for k, v in clean.items() if k.startswith('source/.git/objects/')}
    if REMOTE_LOG in first:
        if first[REMOTE_LOG] not in ((mode, b''), (mode, entry)):
            raise RuntimeError('invalid rejected receiver log')
        expected[REMOTE_LOG] = first[REMOTE_LOG]
    if first != expected:
        changed = sorted(k for k in expected.keys() | first.keys() if expected.get(k) != first.get(k))
        raise RuntimeError(('unexpected rejected push image', changed))


def rejected(r, stack, initial, clean, algorithm, site, result, tip):
    if (result.returncode != 1 or result.stdout or os.strerror(site[3]).encode() not in result.stderr
            or b'! [remote rejected] main -> published (failed to update refs)' not in result.stderr
            or b'[new branch]' in result.stderr):
        raise RuntimeError(('wrong push rejection', site, result.returncode, result.stderr[:300]))
    first = writers.retry_state(r, algorithm)
    rejected_image(initial, clean, first, tip)
    if r.git('for-each-ref --format=%(objectname) '+REMOTE, cwd=r.base/'source'):
        raise RuntimeError('rejected receiver branch is visible')
    held = None
    if REMOTE_LOG in first:
        held = stack.enter_context((r.base/REMOTE_LOG).open('rb'))
        if held.read() != first[REMOTE_LOG][1]:
            raise RuntimeError('receiver log changed before retry')
    return first, held


def received_retry(r, clean, first, held, retry, image):
    if (retry.returncode or retry.stdout or retry.stderr.splitlines() !=
            [b'To ../source', b' * [new branch]      main -> published']):
        raise RuntimeError(('unexpected receiver retry', retry.returncode, retry.stderr[:240]))
    mode, entry = clean[REMOTE_LOG]
    prefix = first.get(REMOTE_LOG, (mode, b''))[1]
    if held is not None and (not os.path.samestat(os.fstat(held.fileno()), (r.base/REMOTE_LOG).lstat())
                             or held.read() != entry):
        raise RuntimeError('receiver retry did not append to the original log')
    if image != clean | {REMOTE_LOG: (mode, prefix+entry)}:
        raise RuntimeError('receiver retry did not add exactly one creation to the checked prefix')


def paired_retry(trial, opts, site, initial, clean, first):
    git_clean = {}
    events = trial(opts, 'push', oracle=True, baseline=git_clean)
    if git_clean != clean:
        raise RuntimeError('different uninterrupted push images')
    peer = (*receiver_close(events), site[3])
    git_initial, git_first, git_retry = trial(opts, 'push', oracle=True, io_site=peer, baseline=git_clean)
    if git_initial != initial or git_first != first:
        raise RuntimeError(('different Git receiver input or rejection', site, peer))
    print('push receiver counterpart', site, 'Git', peer, flush=True)
    return git_retry
