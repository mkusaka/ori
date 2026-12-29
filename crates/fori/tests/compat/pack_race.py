"""Collector schedules and post-mortem evidence for concurrent_mixed.py."""
import json
import shutil
import subprocess
import sys
from time import monotonic, sleep


COLLECTORS = {'gc', 'repack', 'prune-packed', 'maintenance'}


def prepare(shared):
    # Start with a real packed history, not just newly written loose objects.
    shared.setup('repack', '-ad')
    if not inventory(shared):
        raise RuntimeError('missing initial pack')


def foreign_publication(repo, tool):
    """Stop upstream repack after pack-objects closes its files, before rename."""
    from scenarios import seed
    seed(repo)
    repo.setup('repack', '-adn')
    repo.write('a', b'next\n')
    repo.setup('commit', '-qam', 'next')
    directory = repo.root / '.git/objects/pack'

    def ids():
        return set(repo.setup('cat-file', '--batch-all-objects', '--batch-check=%(objectname)').splitlines())

    def collect():
        code, out, err = repo.call(tool, ['repack', '-adn'])
        assert code == 0, (code, out, err)

    expected = ids()
    shim = repo.base / 'git'
    shim.write_text('''#!/bin/sh
if test "$1" != pack-objects; then exec "$REAL" "$@"; fi
"$REAL" "$@" || exit 1
: > "$HOME/stopped"
while ! test -f "$HOME/go"; do sleep 0.01; done
''')
    shim.chmod(0o755)
    env = dict(repo.env, GIT_EXEC_PATH=str(repo.base), REAL=str(repo.git))
    with subprocess.Popen([repo.git, 'repack', '-adn'], cwd=repo.root, env=env, stderr=subprocess.PIPE) as git:
        try:
            end = monotonic() + 30
            while not (repo.base / 'stopped').exists():
                assert git.poll() is None and monotonic() < end, 'foreign repack never reached publication'
                sleep(.01)
            paused = {k: v for k, v in inventory(repo).items() if k.startswith('.tmp-') and '-pack-' in k}
            assert {'.idx', '.pack'} <= {('.' + name.rsplit('.', 1)[-1]) for name in paused}, paused
            collect()
            after = inventory(repo)
            assert all(after.get(k) == v for k, v in paused.items()), (paused, after)
            assert ids() == expected
        finally:
            (repo.base / 'go').touch()
            _, err = git.communicate(timeout=30)
        assert git.returncode == 0, err
    assert ids() == expected
    repo.setup('fsck', '--full')

    # A standalone completed pack with a decimal prefix is different from
    # the publishing pair. Unknown names, marked and partial pairs stay.
    head = repo.setup('rev-parse', 'HEAD')
    for prefix in ('.tmp-1234', '.tmp-1235', '.tmp-1236', '.tmp-other', '.tmp-1237-pack'):
        digest = repo.setup('pack-objects', '.git/objects/pack/' + prefix, data=head).strip().decode()
        path = directory / f'{prefix}-{digest}.pack'
        if prefix == '.tmp-1235':
            path.with_suffix('.keep').write_bytes(b'foreign\n')
        elif prefix == '.tmp-1236':
            path.with_suffix('.idx').unlink()
    before = inventory(repo)
    collect()
    after = inventory(repo)
    for name, stamp in before.items():
        if name.startswith('.tmp-1234-'):
            assert name not in after, name
        elif name.startswith('.tmp-'):
            assert after.get(name) == stamp, name
    assert ids() == expected
    repo.setup('fsck', '--full')


def collectors(shared, opts, epoch):
    # One collector of each program per round. Alternate their roles.
    gc = ('gc', '--quiet')
    repack = ('repack', '-ad')
    if not opts.pack_race:
        left, right = (opts.fori, opts.upstream) if epoch % 2 else (opts.upstream, opts.fori)
        return [(shared, left, gc, None), (shared, right, repack, None)]
    # A distinct unreferenced loose object exercises cruft handling. It is
    # deliberately not a receipt: its retention is not a writer's contract.
    shared.setup('hash-object', '-w', '--stdin', data=f'cruft {epoch}\n'.encode())
    # Give prune-packed a loose duplicate to remove, without manufacturing
    # sidecars or otherwise touching the packs outside the two clients.
    if epoch % 4 in (0, 3):
        blob = shared.setup('hash-object', '--stdin', data=f'{epoch}\n'.encode())
        shared.setup('pack-objects', '.git/objects/pack/pack', data=blob)
    gc += ('--no-detach',)
    prune = ('prune-packed',)
    maintenance = ('maintenance', 'run', '--no-detach', '--task=loose-objects')
    # Include isolated pairs as well as a full collision. Otherwise one
    # collector can starve behind another's lock throughout a short trial.
    schedules = [((gc,), repack), ((repack,), gc),
                 ((prune, maintenance), repack), ((gc, repack, prune, maintenance, repack), gc)]
    native, reference = schedules[(epoch-1) % len(schedules)]
    return [(shared, opts.fori, args, None) for args in native] + [(shared, opts.upstream, reference, None)]


def inventory(repo):
    folder = repo.root/'.git/objects/pack'
    result = {}
    for path in folder.iterdir():
        try:
            st = path.lstat()
        except FileNotFoundError:
            continue
        result[path.name] = (st.st_ino, st.st_size, st.st_mtime_ns)
    return result


def trace_collector(base, index, command, epoch):
    # Keep syscall histories only for the latest barrier. Do not trace all
    # epochs: stopping at every open changes which process wins the race.
    if not sys.platform.startswith('linux') or epoch % 4 != 0:
        return command
    dest = base/f'collector-{epoch}-{index}.trace'
    return ['strace', '-qq', '-f', '-ttt', '-s', '256', '-o', str(dest),
            '-e', 'trace=%file,flock', *command]


def failure_evidence(directory, repos):
    # These are disposable test fixtures. Collect backing logs even if a
    # missing object prevents normal revision traversal or a full snapshot.
    directory.mkdir(parents=True, exist_ok=True)
    for repo in repos:
        target = directory/repo.base.name
        target.mkdir(exist_ok=True)
        git = repo.root/'.git'
        for item in ('HEAD', 'packed-refs', 'refs', 'logs', 'reftable', 'index', 'worktrees'):
            path = git/item
            if path.is_dir():
                shutil.copytree(path, target/item, symlinks=True, dirs_exist_ok=True)
            elif path.is_file():
                shutil.copyfile(path, target/item)
        (target/'packs.json').write_text(json.dumps(inventory(repo), indent=1))
        for name, args in [('refs', ['show-ref', '--head']), ('fsck', ['fsck', '--full', '--strict']),
                           ('stash', ['reflog', 'show', '--format=%H %gs', 'refs/stash']),
                           ('index', ['ls-files', '--stage', '-z'])]:
            code, out, err = repo.call(repo.git, args)
            (target/(name+'.log')).write_bytes(str(code).encode()+b'\n'+out+b'\n'+err)
    for trace in repos[0].base.parent.glob('collector-*.trace'):
        shutil.copyfile(trace, directory/trace.name)
