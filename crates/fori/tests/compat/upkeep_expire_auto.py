"""Distinguish automatic HEAD sampling from actual all-log reachability decisions."""
import argparse
import json
from pathlib import Path
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, Repo, check
from upkeep_faults import locks, receipts, verify


TASK = '--auto --task=reflog-expire'


def query(r, label, limit, due, extra=''):
    cmd = f'{extra} -c maintenance.reflog-expire.auto={limit} maintenance is-needed {TASK}'
    for tool in (GIT, FORI):
        p = r.run(cmd, exe=tool)
        check((p.returncode, p.stdout, p.stderr) == (int(not due), b'', b''), (label, tool.name, p))
    print('PASS expiry query', label, limit, int(due), flush=True)


def seed(base, kind):
    r = Repo(base, GIT, {}, kind.endswith('reftable'), algorithm=kind.split('-')[0])
    r.git('config gc.reflogExpire never')
    r.git('config gc.reflogExpireUnreachable all')
    return r


def endpoints(base, kind):
    r = seed(base, kind)
    git = r.git
    before = git('show-ref')
    query(r, 'disabled', 0, False)
    query(r, 'reachable', 2, True)
    query(r, 'below', 3, False)
    query(r, 'equal', 1, False, '-c gc.reflogExpireUnreachable=@1750000000')
    query(r, 'older', 2, True, '-c gc.reflogExpireUnreachable=@1750000001')
    query(r, 'head-override', 1, False, '-c gc.HEAD.reflogExpireUnreachable=never')
    query(r, 'total-only', 2, True, '-c gc.HEAD.reflogExpire=all')
    git('reflog expire --expire=all --all')
    query(r, 'empty', 1, False)
    query(r, 'forced', -1, True)
    git('tag -am annotated label')
    blob = git('hash-object -w --stdin', b'not a commit').decode()
    tip = r.oid()
    git(f'reflog write HEAD {blob} {blob} blob')
    query(r, 'blob', 1, False)
    query(r, 'total-counts-blob', 1, True, '-c gc.reflogExpire=all')
    git(f'reflog write HEAD {tip} {blob} old')
    query(r, 'old-end', 1, True)
    git(f'reflog write HEAD {blob} {r.oid("label")} tag')
    query(r, 'peeled-new-end', 2, True)
    git(f'reflog write HEAD {tip} {tip} both')
    query(r, 'both-ends', 3, True)
    query(r, 'count-once', 4, False)
    check(git('show-ref --heads') == before and not locks(r), 'queries moved refs or left a lock')


def observe(base, tool, kind, case):
    r = seed(base, kind)
    git = r.git
    git('branch old')
    git('config gc.refs/heads/old.reflogExpire all')
    if case == 'group':
        git('config maintenance.worktree-prune.auto -1')
    if case == 'packed':
        git('repack -ad')
        git('commit-graph write --reachable')
    limit = 3 if case == 'below' else 2
    if case == 'protected':
        git('config gc.HEAD.reflogExpireUnreachable never')
    git(f'config maintenance.reflog-expire.auto {limit}')
    task = TASK + (' --task=worktree-prune' if case == 'group' else '')
    hook = r.dot / 'hooks/pre-auto-gc'
    hook.parent.mkdir(exist_ok=True)
    hook.write_text('#!/bin/sh\ntest -f .git/objects/maintenance.lock || exit 2\n'
                    'echo called >>calls\n' + ('exit 1\n' if case == 'veto' else 'exit 0\n'))
    hook.chmod(0o755)
    calls = r.root / 'calls'
    held = r.dot / 'objects/maintenance.lock'
    if case == 'busy':
        held.write_bytes(b'peer')
    original = locks(r)
    names = git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    before = receipts(r, GIT, names)
    logs = {ref: git(f'reflog show --format=%H:%gs {ref}') for ref in ('main', 'HEAD', 'old')}
    check(all(logs.values()), 'missing initial log')
    due = case not in ('below', 'protected')
    q = r.run('maintenance is-needed ' + task, exe=tool)
    check(q.returncode == int(not due) and not calls.exists() and receipts(r, GIT, names) == before,
          ('query', tool.name, case, q))
    trace = base / 'events'
    r.env['GIT_TRACE2_EVENT'] = str(trace)
    p = r.run('maintenance run --no-detach ' + task, exe=tool)
    del r.env['GIT_TRACE2_EVENT']
    check(not p.returncode and not p.stdout and not p.stderr, (tool.name, case, p))
    invoked = due and case != 'busy'
    check((calls.read_bytes() if calls.exists() else b'') == (b'called\n' if invoked else b''), ('hook', case))
    check(locks(r) == original, ('lock changed', case))
    if case == 'busy':
        held.unlink()
    ran = invoked and case != 'veto'
    events = map(json.loads, trace.read_text().splitlines()) if trace.exists() else []
    tasks = [(e['category'], e['label']) for e in events if e['event'] == 'region_enter'
             and e.get('category') in ('maintenance', 'maintenance foreground')]
    expected = [('maintenance foreground', 'reflog-expire')] if ran else []
    if case == 'group':
        expected.append(('maintenance', 'worktree-prune'))
    check(tasks == expected, ('wrong phases', case, tasks))
    for ref, rows in logs.items():
        actual = git(f'reflog show --format=%H:%gs {ref}')
        check(actual == (b'' if ref == 'old' and ran else rows), (case, ref, actual, rows))
    after = receipts(r, GIT, names)
    check(before[:2] == after[:2] and before[3] == after[3], ('lost data', case))
    verify(r, names, after)
    git('fsck --strict --full')
    return after


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable'])
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        base = Path(tmp).resolve()
        endpoints(base / 'query', args.kind)
        for case in ('reachable', 'below', 'packed', 'protected', 'veto', 'busy', 'group'):
            left = observe(base / (case + '-reference'), GIT, args.kind, case)
            right = observe(base / (case + '-candidate'), FORI, args.kind, case)
            check(left == right, ('different receipts', case))
            print('PASS expiry task', args.kind, case, flush=True)
