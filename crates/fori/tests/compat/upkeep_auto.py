"""Compare automatic maintenance at foreground command boundaries on disposable stores."""
from contextlib import contextmanager
import hashlib
import json
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import time

from overlap import FORI, GIT, Repo, TIMEOUT, argv, build_trace, check, require_dynamic


CASES = (
    'disabled',
    'gc-zero',
    'at-limit',
    'over-limit',
    'detach',
    'pack-limit',
    'veto',
    'foreground',
    'running-gc',
    'default',
)


@contextmanager
def competing(repo, peer, case):
    if case not in ('foreground', 'running-gc'):
        yield
        return
    command, path = ('branch parallel', 'refs/heads/parallel') if case == 'foreground' else ('gc --no-detach', 'gc.pid')
    hit, go = repo.base / 'hit', repo.base / 'go'
    env = dict(repo.env, **repo.trace, OV_OP='after-rename', OV_PATH=path, OV_HIT=str(hit), OV_GO=str(go))
    with subprocess.Popen(argv(peer, command), env=env, cwd=repo.root, stderr=subprocess.PIPE) as p:
        try:
            deadline = time.monotonic() + TIMEOUT
            while not hit.exists():
                check(p.poll() is None and time.monotonic() < deadline, ('missed peer stop', command))
                time.sleep(.005)
            yield
        finally:
            go.touch()
            _, err = p.communicate(timeout=TIMEOUT)
            check(not p.returncode, (command, err))


def sample(repo, number):
    found = 0
    for i in range(10000):
        body = f'sample-{i}'.encode()
        if hashlib.sha1(b'blob %d\0' % len(body) + body).digest()[0] == 0x17:
            oid = repo.git('hash-object -w --stdin', body).decode()
            repo.git(f'update-ref refs/tags/sample-{found} {oid}')
            found += 1
            if found == number:
                return
    raise AssertionError('sample not populated')


def observe(base, trace, action, case, client, peer):
    r = Repo(base, client, trace, False, algorithm='sha1')
    r.git('repack -ad')
    r.git('switch -qc topic')
    r.commit('topic')
    r.git('switch -q main')
    r.commit('local')
    if case == 'pack-limit':
        r.git('repack -d')
    if action == 'fetch':
        r.git('clone -q --no-local . ../source')
        r.git('-C ../source commit --allow-empty -qm remote')
    if case != 'pack-limit':
        sample(r, 1 if case == 'at-limit' else 2)
    # The other client takes the preceding turn in this same store.
    prior = r.run('branch witness', exe=peer)
    check(not prior.returncode and r.oid('witness') == r.oid(), prior.stderr)
    hook = r.dot / 'hooks/pre-auto-gc'
    hook.parent.mkdir(exist_ok=True)
    hook.write_text('#!/bin/sh\necho start >>.git/started\nexit ' + ('1' if case == 'veto' else '0') + '\n')
    hook.chmod(0o755)
    command = {'commit': 'commit --allow-empty -q -m next', 'merge': 'merge -q --no-edit topic',
               'fetch': 'fetch -q ../source main:refs/remotes/source/main', 'rebase': 'rebase -q topic',
               'pull': 'pull -q --no-rebase --no-edit . topic',
               'pull-rebase': 'pull -q --rebase . topic'}[action]
    settings = ['maintenance.auto=' + str(case != 'disabled').lower(), 'gc.auto=' + ('0' if case == 'gc-zero' else '1'),
                'gc.autoPackLimit=1', 'maintenance.autoDetach=' + str(case == 'detach').lower(), 'gc.autoDetach=false']
    if case not in ('default', 'pack-limit'):
        settings.append('maintenance.strategy=gc')
    if case == 'over-limit':
        command = command.replace(' -q ', ' ')
    events = base / 'events'
    before = r.oid()
    with competing(r, peer, case):
        p = subprocess.run(argv(client, ''.join('-c ' + x + ' ' for x in settings) + command), cwd=r.root,
                           env=dict(r.env, GIT_TRACE2_EVENT=str(events)), capture_output=True, timeout=TIMEOUT)
        deadline = time.monotonic() + TIMEOUT
        while (r.dot / 'objects/maintenance.lock').exists() or (case != 'running-gc' and (r.dot / 'gc.pid').exists()):
            check(time.monotonic() < deadline, 'maintenance failed to finish')
            time.sleep(.01)
        packs = sorted(sorted(line.split()[1].decode() for line in r.git('show-index', idx.read_bytes()).splitlines())
                       for idx in r.packs.glob('*.idx'))
        loose = sorted(p.parent.name + p.name for p in (r.dot / 'objects').glob('??/*'))
        files = {'packs': sorted(map(len, packs)), 'loose': len(loose),
                 'sidecars': sorted(p.suffix for p in r.packs.iterdir() if p.is_file()),
                 'meta': [s for s in ('gc.log', 'gc.pid', 'packed-refs', 'objects/info/commit-graph') if (r.dot / s).exists()]}
        if not p.returncode:
            if action == 'fetch':
                check(r.oid('refs/remotes/source/main') == r.git('-C ../source rev-parse HEAD').decode(), 'wrong fetch')
            else:
                check(r.oid() != before, 'no foreground publication')
    r.git('fsck --full --strict --no-dangling')
    check(not list(r.dot.rglob('*.lock')) and not (r.dot / 'gc.pid').exists(), 'left a lock')
    records = [json.loads(line) for line in events.read_text().splitlines()] if events.exists() else []
    tasks = sorted({e.get('label') for e in records if e['event'] == 'region_enter' and e.get('category') == 'maintenance'})
    return dict(status=p.returncode, stdout=p.stdout.decode(), stderr=p.stderr.decode(), hook=(r.dot / 'started').exists(),
                placement=(packs, loose),
                tasks=tasks, files=files, ids=r.git('cat-file --batch-all-objects --batch-check=%(objectname)').decode().splitlines(),
                refs=r.git('show-ref').decode())


def failed_upkeep(base, trace, command):
    r = Repo(base, FORI, trace, False, algorithm='sha1')
    r.git('switch -qc topic')
    r.commit('topic')
    r.git('switch -q main')
    r.commit('local')
    if command == 'merge --continue':
        r.git('merge --no-commit topic')
    before = r.oid()
    rejected = r.run('-c maintenance.auto=invalid ' + command, exe=FORI)
    check(rejected.returncode and r.oid() == before, ('late maintenance config check', command))
    result = r.run('-c maintenance.auto=true -c maintenance.autoDetach=false -c maintenance.strategy=invalid ' + command,
                   exe=FORI)
    check(not result.returncode and r.oid() != before and b'automatic maintenance failed' in result.stderr,
          ('maintenance failure affected publication', command, result))
    r.git('fsck --full --strict --no-dangling')


def main():
    with TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        trace = build_trace(root)
        for tool in GIT, FORI:
            require_dynamic(tool, trace, root)
        for i, action in enumerate(('commit', 'merge', 'fetch', 'rebase', 'pull', 'pull-rebase')):
            for j, case in enumerate(CASES):
                number = i * len(CASES) + j + 1
                pair = [('git', GIT, FORI), ('fori', FORI, GIT)]
                row = {name: observe(root / f'{number}-{name}', trace, action, case, tool, peer)
                       for name, tool, peer in (pair if number % 2 else reversed(pair))}
                diff = [k for k in row['git'] if row['git'][k] != row['fori'][k]]
                for result in row.values():
                    del result['ids'], result['refs'], result['placement']
                print(json.dumps(dict(number=number, action=action, case=case, diff=diff, **row)), flush=True)
                check(not row['git']['status'] and not any(k in diff for k in ('ids', 'refs', 'status')), (number, diff))
                if action != 'fetch':
                    check('hook' not in diff, ('scheduling hook', number))
                    if action in ('commit', 'merge', 'rebase'):
                        check('placement' not in diff and 'files' not in diff, ('packing', number, diff))
                    if case == 'over-limit':
                        check('Auto packing the repository' in row['fori']['stderr'] and 'stderr' not in diff,
                              ('missing foreground maintenance advice', number))
                    else:
                        check('Auto packing the repository' not in row['fori']['stderr'], ('quiet maintenance', number))
                if case == 'running-gc':
                    check(row['git']['hook'] and row['fori']['hook'] and 'placement' not in diff,
                          ('missing scheduling hook or competing collector', number))
        for number, command in enumerate(('commit --allow-empty -m next', 'merge --no-edit topic', 'merge --continue',
                                          'rebase topic', 'pull --no-rebase --no-edit . topic', 'pull --rebase . topic'), 61):
            failed_upkeep(root / str(number), trace, command)
            print(json.dumps(dict(number=number, command=command, case='failed-upkeep', published=True)), flush=True)


if __name__ == '__main__':
    main()
