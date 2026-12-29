"""Compare maintenance configuration only in disposable repositories. No scheduler."""
import argparse
import json
from pathlib import Path
import shutil
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, Repo, check


TASKS = (
    'prefetch',
    'loose-objects',
    'incremental-repack',
    'geometric-repack',
    'gc',
    'commit-graph',
    'pack-refs',
    'reflog-expire',
    'worktree-prune',
    'rerere-gc',
)
REGISTRATION = (
    'register',
    'register',
    'unregister',
    'unregister',
    'unregister --force',
)
STRATEGIES = (
    None,
    'gc',
    'incremental',
    'geometric',
)


def compare(base, kind):
    algo, backend = kind.split('-')
    r = Repo(base, FORI, {}, backend == 'reftable', algorithm=algo)
    global_file = base / 'global'
    r.env.update(GIT_CONFIG_GLOBAL=str(global_file), GIT_CONFIG_COUNT='0')
    r.git('config gc.reflogExpire never')
    r.git('config gc.reflogExpireUnreachable never')
    r.git('config maintenance.autoDetach false')
    r.git('clone -q --no-local . ../source')
    r.git('-C ../source commit --allow-empty -qm incoming')
    saved = base / 'seed'
    shutil.copytree(r.root, saved)
    cases = []
    for custom in (False, True):
        cfg = ['maintenance.strategy=geometric'] if custom else []
        suffix = ' --config-file=.git/registry' if custom else ''
        cases.append((cfg, [cmd + suffix for cmd in REGISTRATION]))
    for strategy in STRATEGIES:
        cfg = ['maintenance.strategy=' + strategy] if strategy else []
        for period in ('hourly', 'daily', 'weekly'):
            cases.append((cfg, ['run --no-detach --schedule=' + period]))
    for task in TASKS:
        cases.append(([], ['run --no-detach --task=' + task]))
        prefix = 'maintenance.' + task
        cases.append(([prefix + '.enabled=true', prefix + '.schedule=daily'],
                      ['run --no-detach --schedule=hourly', 'run --no-detach --schedule=daily']))
    cases.append((['maintenance.strategy=geometric', 'maintenance.commit-graph.enabled=false'],
                  ['run --no-detach --schedule=hourly']))
    cases.append(([], ['run --schedule=invalid']))
    cases.append(([], ['run --schedule=daily --auto']))
    cases.append(([], ['run --schedule=weekly --task=gc']))

    remote = ['remote.origin.url=../source', 'remote.origin.fetch=+refs/heads/*:refs/remotes/origin/*']
    cases.append((remote, ['run --no-detach --task=prefetch']))
    cases.append((remote + ['remote.origin.skipDefaultUpdate=true'], ['run --no-detach --task=prefetch']))
    registered_hourly = ['register', 'run --no-detach --schedule=hourly']
    cases.append((remote, registered_hourly))
    registered_daily = ['register', 'run --no-detach --schedule=daily']
    cases.append((remote, registered_daily))

    def observe(tool, cfg, commands):
        shutil.rmtree(r.root)
        shutil.copytree(saved, r.root)
        global_file.write_text('[maintenance]\n\trepo = unrelated\n')
        for setting in cfg:
            r.git(['config', *setting.split('=', 1)])
        registered = commands in (registered_hourly, registered_daily)
        if registered:
            r.git('update-ref refs/prefetch/remotes/origin/gone HEAD')
            r.git('commit-graph write --split --reachable')
        rows = []
        for command in commands:
            trace = base / 'trace'
            trace.unlink(missing_ok=True)
            r.env['GIT_TRACE2_EVENT'] = str(trace)
            p = r.run('maintenance ' + command, exe=tool)
            del r.env['GIT_TRACE2_EVENT']
            order = [e['label'] for e in map(json.loads, trace.read_text().splitlines())
                     if e.get('event') == 'region_enter' and e.get('category') in
                     ('maintenance', 'maintenance foreground')] if trace.exists() else []
            tasks = sorted(set(order))
            if registered and command != 'register':
                tip = r.git('-C ../source rev-parse HEAD')
                check(not p.returncode and r.git('rev-parse refs/prefetch/remotes/origin/main') == tip,
                      ('missing prefetched tip', p.returncode, p.stderr))
                check(not r.git('for-each-ref refs/prefetch/remotes/origin/gone') and not (r.dot / 'FETCH_HEAD').exists(),
                      'stale prefetch or FETCH_HEAD')
                r.git('commit-graph verify')
                graphs = r.dot / 'objects/info/commit-graphs'
                chain = (graphs / 'commit-graph-chain').read_text().splitlines()
                check(any(bytes.fromhex(tip.decode()) in (graphs / f'graph-{oid}.graph').read_bytes() for oid in chain),
                      'graph did not include the prefetched commit')
                if commands == registered_daily:
                    check(order == ['prefetch', 'loose-objects', 'incremental-repack', 'commit-graph'], order)
                    r.git('multi-pack-index verify')
                    check(bytes.fromhex(tip.decode()) in (r.packs / 'multi-pack-index').read_bytes(),
                          'daily repack missed the prefetched commit')
            configs = [r.git(['config', '--file', str(f), '--null', '--list']) if f.exists() else None
                       for f in (global_file, r.dot / 'config', r.dot / 'registry')]
            rows.append(dict(code=p.returncode, stdout=p.stdout, stderr=p.stderr, config=configs, tasks=tasks,
                             fetch_head=(r.dot / 'FETCH_HEAD').exists(),
                             refs=r.git('show-ref'), logs=r.git('reflog show --all --format=%gD:%H:%gs'),
                             objects=r.git('cat-file --batch-all-objects --batch-check=%(objectname)')))
            check(not list(r.dot.rglob('*.lock')) and not (base / 'global.lock').exists(), ('lock', command))
        r.git('fsck --full --strict --no-dangling')
        return rows

    failures = []
    for number, (cfg, commands) in enumerate(cases, 1):
        git, fori = [observe(tool, cfg, commands) for tool in (GIT, FORI)]
        diff = sorted({key for g, f in zip(git, fori, strict=True) for key in g if g[key] != f[key]})
        print(json.dumps(dict(kind=kind, number=number, cfg=cfg, commands=commands, diff=diff,
                              codes=[[x['code'] for x in rows] for rows in (git, fori)],
                              tasks=[[x['tasks'] for x in rows] for rows in (git, fori)],
                              diagnostics=[[x['stderr'][:150].decode(errors='replace') for x in rows]
                                           for rows in (git, fori)] if 'stderr' in diff else [])), flush=True)
        if diff:
            failures.append((number, diff))
    check(not failures, ('maintenance differences', failures))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True)
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        compare(Path(tmp).resolve(), args.kind)
