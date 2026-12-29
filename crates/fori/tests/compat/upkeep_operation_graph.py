"""Check graph publication without treating an operation's todo as a complete root set."""
import argparse
from pathlib import Path
import struct
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, Repo, check
from upkeep_faults import locks, private_stamp
from upkeep_graph_gc import TASKS
from upkeep_linked import verify
from upkeep_roots import inventory, state


def graph_ids(path, width):
    data = path.read_bytes()
    chunks = [struct.unpack_from('>4sQ', data, 8 + i * 12) for i in range(data[6] + 1)]
    rows, = (data[start:end] for (tag, start), (_, end) in zip(chunks, chunks[1:]) if tag == b'OIDL')
    return [rows[i:i + width].hex().encode() for i in range(0, len(rows), width)]


def conflict(repo, linked):
    git = repo.git
    git('switch -qc topic')
    for branch in ('topic', 'main'):
        git('switch -q ' + branch)
        (repo.root / 'one').write_text(branch + '\n')
        git('commit -qam ' + branch)
    cwd = repo.root
    if linked:
        git('worktree add -q -b replay ../linked')
        cwd = repo.base / 'linked'
    git('commit --allow-empty -qm pending', cwd=cwd)
    head = git('rev-parse HEAD', cwd=cwd)
    result = repo.run('rebase topic', cwd=cwd)
    check(result.returncode == 1 and git('ls-files -u', cwd=cwd), ('expected stopped rebase', result))
    directory = Path(git('rev-parse --absolute-git-dir', cwd=cwd).decode())
    todo = directory / 'rebase-merge/git-rebase-todo'
    check(head.startswith(todo.read_bytes().split()[1]) and b'pending' in todo.read_bytes(), 'missing pending pick')
    return cwd, directory, head


def operation(directory):
    paths = [directory / 'index']
    if (directory / 'ORIG_HEAD').exists():  # Reftable stores this ref in the stack.
        paths.append(directory / 'ORIG_HEAD')
    paths.extend(p for p in (directory / 'rebase-merge').rglob('*') if p.is_file())
    return {path: private_stamp(path) for path in paths}


def run(base, kind, tool, case):
    algorithm, refs = kind.split('-')
    r = Repo(base, tool, {}, refs == 'reftable', algorithm=algorithm)
    r.algorithm = algorithm
    r.env['GIT_CONFIG_COUNT'] = '0'
    git = r.git
    for key, value in [('maintenance.auto', 'false'), ('gc.auto', '0'), ('gc.pruneExpire', 'never'),
                       ('gc.reflogExpire', 'never'), ('gc.reflogExpireUnreachable', 'never')]:
        git(['config', key, value])
    info = r.dot / 'objects/info'
    graph = info / 'commit-graph'
    chain = info / 'commit-graphs/commit-graph-chain'
    if case in ('stale', 'disabled'):
        git('commit-graph write --reachable')
    if case == 'locked':
        git('commit-graph write --reachable --split')
    if case == 'auto':
        git('repack -ad')
    cwd, directory, head = conflict(r, case in ('linked', 'auto', 'locked'))
    if case == 'auto':
        git('repack -d')
        check(len(list(r.packs.glob('*.idx'))) == 2, 'missing auto pressure')
        git('config gc.auto 1')
        git('config gc.autoPackLimit 1')
        git('config maintenance.commit-graph.auto 1')
    if case in ('disabled', 'auto'):
        git('config gc.writeCommitGraph false')
    old = private_stamp(graph, optional=True)
    width = len(head) // 2
    if old:
        check(head not in graph_ids(graph, width), 'expected stale graph')
    views = {r.root, cwd}
    before = inventory(r, r.root)
    required = sorted(git('-c core.commitGraph=false rev-list --all').splitlines())
    check(head in required, 'pending branch tip is not visible')

    def snapshot():
        return (operation(directory), (cwd / 'one').read_bytes(), {view: state(r, view) for view in views},
                git('rev-parse REBASE_HEAD ORIG_HEAD AUTO_MERGE AUTO_MERGE:one', cwd=cwd),
                git('reflog show --all --format=%gD:%H:%gs', cwd=cwd))

    original = snapshot()

    def collect(command, code):
        held = locks(r)
        result = r.run(command, exe=tool)
        check(result.returncode == code and not result.stdout, (case, tool.name, command, result))
        check(locks(r) == held and not (r.dot / 'gc.pid').exists(), ('lock or PID changed', case))
        check(snapshot() == original, ('rebase state changed', case))
        verify(r, before)
        git('fsck --strict --full --no-dangling')
        return result.stderr

    gc = 'gc --quiet --no-detach'
    if case == 'locked':
        previous = private_stamp(chain)
        lock = graph.with_suffix('.lock')
        lock.write_bytes(b'peer graph writer')
        for command, code in [(gc, 128), ('maintenance run --no-detach --task=gc', 1)]:
            err = collect(command, code)
            check(str(lock).encode() in err and private_stamp(chain) == previous and not graph.exists(),
                  ('lost prior graph or unnamed obstruction', err))
            git('commit-graph verify')
        lock.unlink()
    collect('maintenance run --quiet --no-detach ' + TASKS if case == 'auto' else gc, 0)
    if case == 'auto':
        check(not graph.exists(), 'disabled GC graph was published')
        paths = [chain.parent / f'graph-{oid}.graph' for oid in chain.read_text().splitlines()]
    else:
        check(graph.is_file() and not chain.exists(), ('expected monolithic graph', case))
        paths = [graph]
    git('commit-graph verify')
    ids = sorted(oid for path in paths for oid in graph_ids(path, width))
    if case == 'disabled':
        check(private_stamp(graph) == old, 'disabled graph changed')
    else:
        check(ids == required, ('wrong graph membership', ids, required))
    if case == 'linked':
        git('checkout --ours one', cwd=cwd)
        git('add one', cwd=cwd)
        git('-c core.editor=true rebase --continue', cwd=cwd)
        check(git('log -1 --format=%s', cwd=cwd) == b'pending', 'pending pick not replayed')
    else:
        git('rebase --abort', cwd=cwd)
        check(git('rev-parse HEAD', cwd=cwd) == head and git('show :one', cwd=cwd) == b'main', 'abort failed')
    check(not (directory / 'rebase-merge').exists(), 'operation did not finish')
    return ids


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable'])
    args = parser.parse_args()
    for case in ('missing', 'stale', 'linked', 'disabled', 'locked', 'auto'):
        with TemporaryDirectory() as tmp:
            base = Path(tmp).resolve()
            expected = run(base / 'oracle', args.kind, GIT, case)
            actual = run(base / 'candidate', args.kind, FORI, case)
            check(actual == expected, (case, 'different graph IDs', expected, actual))
            print('PASS operation graph', args.kind, case, len(actual), flush=True)
