"""Distinguish reset --hard HEAD publication from cleanup despite an unchanged tip."""
import os

import retry_tables as tables
import writers


LOG = 'repo/.git/logs/HEAD'
ORIG = 'repo/.git/ORIG_HEAD'
MESSAGE = b'reset: moving to HEAD\n'


def phases(events, reftable):
    # Use the clean trace: a fault trace contains only the injected syscall class.
    prefix = [('rename', '0'), ('write', 'two'), ('close', 'two'), ('write', '.git/index.lock'),
              ('close', '.git/index.lock'), ('rename', '.git/index')]
    tail = events[len(prefix):]
    if reftable:
        root = '.git/reftable/'
        lock = root + 'tables.list.lock'

        def name(low, high):
            return f'{root}0x{low:012x}-0x{high:012x}-#.ref'

        def publish(low, high):
            return ([('write', root + 'tmp')] + [('write', lock)] * 3
                    + [('close', lock), ('close', root + 'tmp'), ('link', name(low, high)), ('rename', root + 'tables.list')])

        groups = [('orig', publish(5, 5)), ('orig-guard', [('close', lock)]), ('head', publish(6, 6)),
                  ('compact', [('close', name(6, 6)+'.lock'), ('close', name(5, 5)+'.lock'),
                               ('close', lock)] + publish(5, 6)), ('cleanup', [('close', lock)]*2)]
    else:
        orig = '.git/ORIG_HEAD.lock'
        groups = [('orig', [('write', orig)]*2 + [('close', orig), ('rename', '.git/ORIG_HEAD')]),
                  ('head', [('close', '.git/HEAD.lock'), ('close', '.git/refs/heads/main.lock'),
                            ('write', '.git/logs/HEAD'), ('close', '.git/logs/HEAD')]),
                  ('cleanup', [('close', '.git/AUTO_MERGE.lock')]*2)]
    if (len(set(events)) != len(events) or [e[::2] for e in events] != prefix + [e for _, group in groups for e in group]
            or tail[-1][1] != tail[-2][1] + 1):
        raise RuntimeError(('unexpected hard reset publication sequence', events))
    return dict(zip(tail, [phase for phase, group in groups for _ in group], strict=True))


def stack(initial, clean, tip):
    # ORIG_HEAD is the only ref written. The next table adds only a HEAD log.
    base, = tables.parts(initial)
    previous, merged = tables.parts(clean)
    header = {k: base[k] for k in ('version', 'width')}
    orig = {('ref', b'ORIG_HEAD'): (0, 1, (tip,))}
    key = 'log', b'HEAD', 6
    log = merged[key]
    if (previous != base or base['range'] != (1, 4) or log[:2] != (tip, tip) or log[-1] != MESSAGE
            or merged != header | orig | {'range': (5, 6), key: log}):
        raise RuntimeError('unexpected hard reset log or ORIG_HEAD generation')
    return [base, header | orig | {'range': (5, 5)}, header | {'range': (6, 6), key: log}]


def expected(initial, clean, phase, tip):
    old = initial['references']
    if (b'ORIG_HEAD' in old or old[b'HEAD'] != (b'refs/heads/main', tip.encode(), b'')
            or clean['references'] != old | {b'ORIG_HEAD': (b'', tip.encode(), b'')}):
        raise RuntimeError('unexpected hard reset reference baseline')
    image = clean.copy()
    if phase == 'orig':
        image['references'] = old
    if tables.LIST in clean:
        split = stack(initial, clean, tip)
        if phase != 'cleanup':
            count = {'orig': 1, 'orig-guard': 2, 'head': 2, 'compact': 3}[phase]
            for key in tables.members(clean):
                del image[key]
            image.update(tables.assemble(clean, split[:count]))
    else:
        mode, before = initial[LOG]
        line = clean[LOG][1][len(before):]
        main = 'repo/.git/logs/refs/heads/main'
        if (clean[LOG] != (mode, before + line) or line.count(b'\n') != 1 or not line.endswith(b'\t' + MESSAGE)
                or line.split(b' ', 2)[:2] != [tip.encode()]*2 or initial[main] != clean[main]
                or clean[ORIG][1] != tip.encode()+b'\n'):
            raise RuntimeError('unexpected hard reset files log or ORIG_HEAD')
        if phase == 'orig':
            del image[ORIG]
        if phase != 'cleanup':
            image[LOG] = initial[LOG]
    return image


def check(r, initial, clean, algorithm, result, site, phase, tip):
    committed = phase in ('compact', 'cleanup')
    status = 1 if phase in ('head', 'compact') else 128
    warning = f'warning: HEAD was updated to {tip} (previously {tip}); do not retry'.encode()
    lines = result.stderr.splitlines()
    warnings = [line for line in lines if line.startswith(b'warning: HEAD was updated')]
    diagnostic = b'error: ' if status == 1 else b'fatal: '
    if (result.returncode != status or warnings != ([warning] if committed else [])
            or not any(line.startswith(diagnostic) for line in lines)):
        raise RuntimeError(('wrong hard reset failure', phase, site, result.returncode, lines))
    if phase == 'cleanup':
        failure = b"fatal: cannot close '" + os.fsencode(r.root/site[2]) + b"': " + os.fsencode(os.strerror(site[3]))
        if (lines != [warning, failure + f' (os error {site[3]})'.encode()]
                or result.stdout != b'HEAD is now at ' + r.git('rev-parse --short HEAD') + b' two\n'):
            raise RuntimeError(('wrong hard reset cleanup receipt', site, result.stdout, lines))
    elif result.stdout:
        raise RuntimeError(('premature hard reset success output', site, result.stdout))
    if phase in ('orig-guard', 'compact'):
        tables.compaction_diagnostic(result, 'reset-hard', site, status=status)
    if tables.LIST in clean:
        writers.check_listed_tables(r)
    actual = writers.retry_state(r, algorithm)
    required = expected(initial, clean, phase, tip)
    check_image(required, actual, phase, site)
    if phase == 'compact':
        tables.maintenance_copy(r, algorithm, actual, tables.members(required), tables.members(clean), r.upstream)
        print('verified hard reset Git maintenance only', site, flush=True)
    print('verified hard reset image', phase, site, 'committed' if committed else 'retryable', flush=True)
    return committed


def check_image(required, actual, phase, site):
    if actual != required:
        changed = sorted(k for k in required.keys() | actual.keys() if required.get(k) != actual.get(k))
        raise RuntimeError(('incorrect hard reset publication image', phase, site, changed))
