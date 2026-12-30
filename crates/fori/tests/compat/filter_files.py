"""Physical receipts for the loose filter-branch backup and rewrite fixture."""
from collections import Counter
import os

import writers


TOPIC = 'refs/heads/topic'
BACKUP = 'refs/original/' + TOPIC
ROOT = 'repo/.git/'


def schedule(policy):
    steps = []
    for name in (BACKUP, TOPIC):
        lock = '.git/' + name + '.lock'
        steps.extend([('write', lock), ('write', lock), ('close', lock)])
    if policy == 'always':
        steps.append(('close', '.git/logs/' + BACKUP + '.lock'))
    for name in ([BACKUP, TOPIC] if policy in ('always', 'existing') else [TOPIC]):
        log = '.git/logs/' + name
        steps.extend([('write', log), ('close', log)])
    steps.extend([('link', '.git/' + BACKUP), ('rename', '.git/' + TOPIC)])
    counts = Counter()
    events = []
    for op, path in steps:
        counts[op] += 1
        events.append((op, counts[op], path))
    return events


def inventory(events, policy='normal'):
    if events != schedule(policy):
        raise RuntimeError(('unexpected loose filter publication order', policy, events))


def interrupted(events, site, policy):
    op, nth, path, _ = site
    expected = [e for e in schedule(policy) if e[0] == op][:nth]
    if not expected or expected[-1] != site[:3]:
        raise RuntimeError(('unknown loose filter site', site))
    if op == 'close' and path.startswith('.git/logs/') and not path.endswith('.lock'):
        # A failed close still consumed the descriptor. Roll back appends in reverse order.
        logs = [p for _, _, p in expected if p.startswith('.git/logs/') and not p.endswith('.lock')]
        expected.extend(('close', i, p) for i, p in enumerate(reversed(logs), nth + 1))
    if events != expected:
        raise RuntimeError(('wrong loose filter interruption or rollback', site, events))


def published(initial, policy):
    refs = initial['references']
    old = refs[TOPIC.encode()][1]
    new = refs[b'HEAD'][1]
    if old == new or BACKUP.encode() in refs or refs[b'refs/heads/keep-tip'][1] != new:
        raise RuntimeError('unexpected loose filter starting tips')
    result = initial.copy()
    result['references'] = refs | {TOPIC.encode(): (b'', new, b''), BACKUP.encode(): (b'', old, b'')}
    log = ROOT + 'logs/' + TOPIC
    mode, history = initial[log]
    # The fixture uses one fixed committer and date for branch creation and rewrite.
    actor = history.split(b'\t', 1)[0].split(b' ', 2)[2]
    result[log] = mode, history + b' '.join((old, new, actor)) + b'\tfilter-branch: rewrite\n'
    result[ROOT + TOPIC] = mode, new + b'\n'
    result[ROOT + BACKUP] = mode, old + b'\n'
    if policy in ('always', 'existing'):
        saved = ROOT + 'logs/' + BACKUP
        permissions, before = initial[saved] if policy == 'existing' else (mode, b'')
        line = b' '.join((b'0' * len(old), old, actor)) + b'\tfilter-branch: backup\n'
        result[saved] = permissions, before + line
    for prefix in (['', 'logs/'] if policy == 'always' else ['']):
        for suffix in ('original', 'original/refs', 'original/refs/heads'):
            result[ROOT + prefix + 'refs/' + suffix] = initial[ROOT + prefix + 'refs/heads']
    return result


class Rewrite:
    def __init__(self, r, algorithm, stack, policy='normal'):
        self.repo = r
        self.algorithm = algorithm
        self.policy = policy
        self.initial = writers.retry_state(r, algorithm)
        self.clean = published(self.initial, policy)
        # Keep the old inodes live so replacing a file with identical bytes cannot pass.
        self.pins = {}
        for name in (TOPIC, 'logs/' + TOPIC, 'logs/' + BACKUP, 'packed-refs'):
            if ROOT + name in self.initial:
                self.pins[name] = stack.enter_context((r.dot/name).open('rb'))

    def check(self, committed):
        expected = self.clean if committed else self.initial
        actual = writers.retry_state(self.repo, self.algorithm)
        if actual != expected:
            changed = sorted(k for k in actual.keys() | expected.keys() if actual.get(k) != expected.get(k))
            raise RuntimeError(('wrong loose filter image', committed, changed))
        for name, pin in self.pins.items():
            old = os.fstat(pin.fileno())
            replaced = committed and name == TOPIC
            if (os.path.samestat(old, (self.repo.dot/name).lstat()) == replaced
                    or old.st_nlink != int(not replaced)):
                raise RuntimeError(('unexpected loose filter replacement', name))
        if committed:
            for name in (TOPIC, BACKUP):
                if (self.repo.dot/name).lstat().st_nlink != 1:
                    raise RuntimeError(('retained loose filter guard', name))

    def failed(self, result, site, events):
        if (result.returncode != 128 or result.stdout or not result.stderr.startswith(b'fatal: ')
                or os.fsencode(os.strerror(site[3])) not in result.stderr):
            raise RuntimeError(('unexpected loose filter error', site, result.returncode, result.stderr[:240]))
        interrupted(events, site, self.policy)
        self.check(False)
        print('verified loose filter unchanged before retry', self.policy, site, flush=True)

    def success(self, result):
        if (result.returncode or result.stderr or not result.stdout.endswith(b"Ref 'refs/heads/topic' was rewritten\n")):
            raise RuntimeError(('loose filter did not finish', result.returncode, result.stderr[:240]))
        self.check(True)
