"""Stop both clients around every deletion and rename in small path transactions."""
import os
import resource
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import time

from overlap import FORI, GIT, Repo, TIMEOUT, argv, build_trace, check, require_dynamic
from writers import prepare


def trial(base, trace, seed, writer, left, reverse, stop=None, dirty=False):
    r = Repo(base, left, trace, False, seed=seed)
    first, _ = prepare(r, writer)
    removing = writer.startswith('module-rm')
    if removing:
        # Do not let discovery climb into the parent once the gitfile disappears.
        r.env['GIT_CEILING_DIRECTORIES'] = str(r.root)
        if dirty:
            (r.root/'sub/two').write_bytes(b'staged edit\n')
            r.git('-C sub add two')
            (r.root/'sub/two').write_bytes(b'local edit\n')
        second = '-C sub commit --allow-empty -qm peer'
    else:
        second = 'add two'
    if reverse:
        first, second = second, first
    events = []
    gates = base/'gates'
    gates.mkdir()
    env = dict(r.env, **trace, OV_DELETE_DIR=str(gates), OV_MOVE_DIR=str(gates))
    peer = None
    relocate = dirty and left == FORI and writer == 'module-rm-embedded'
    with subprocess.Popen(argv(left, first), env=env, cwd=r.root, stdin=subprocess.DEVNULL,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
        try:
            deadline = time.monotonic() + TIMEOUT
            while proc.poll() is None:
                check(time.monotonic() < deadline, (writer, 'timeout', events))
                for marker in gates.iterdir():
                    phase = marker.name.rsplit('-', 2)[0]
                    events.append((phase, Path(os.readlink(marker)).name))
                    if len(events) == stop:
                        if relocate:
                            admin = r.dot/'modules/sub'
                            admin.parent.mkdir(exist_ok=True)
                            marker_path = r.root/'sub/.git'
                            marker_path.rename(admin)
                            marker_path.write_bytes(b'gitdir: ../.git/modules/sub\n')
                        else:
                            peer = r.run(second, exe=GIT if left == FORI else FORI)
                    marker.unlink()
                time.sleep(.002)
        finally:
            if proc.poll() is None:
                proc.kill()
            _, err = proc.communicate(timeout=TIMEOUT)
    if stop is None:
        check(not proc.returncode and events, (first, err, events))
        return events
    if relocate:
        check(len(events) >= stop, ('missed move', stop, events))
        check(proc.returncode in (0, 128) and b'not supported by fori yet' not in err, err)
        locks = list(admin.rglob('*.lock'))
        check(not locks, ('relocated locks', locks))
        check(r.git('-C sub show :two') == b'staged edit', 'lost staged edit')
        check((r.root/'sub/two').read_bytes() == b'local edit\n', 'lost local edit')
        if r.git('-C sub rev-parse HEAD') == r.private_tip:
            check(proc.returncode, 'missing successful commit')
        else:
            check(r.git('-C sub rev-parse HEAD^') == r.private_tip, 'wrong parent')
            check(r.git('-C sub show HEAD:two') == b'staged edit', 'lost commit')
        r.git('-C sub fsck --full --strict')
        return events[stop-1]
    check(peer is not None, ('missed stop', stop, events))
    for result, stderr in ((proc.returncode, err), (peer.returncode, peer.stderr)):
        check(result in (0, 1, 128) and b'not supported by fori yet' not in stderr, (first, second, result, stderr))
    mutation, other = (peer.returncode, proc.returncode) if reverse else (proc.returncode, peer.returncode)
    check(not mutation or not other, (first, second, err, peer.stderr))
    if removing:
        admin = 'sub/.git' if (r.root/'sub/.git').is_dir() else '.git/modules/sub'
        child = '--git-dir=' + admin + ' --work-tree=. '
        head = r.git(child + 'rev-parse HEAD')
        if not other:
            check(r.git(child + 'log -1 --format=%s') == b'peer', ('lost commit', head))
            check(r.git(child + 'rev-parse HEAD^') == r.private_tip, 'wrong parent')
        else:
            check(head == r.private_tip, ('unexpected child tip', head))
        r.git(child + 'fsck --full --strict')
        if dirty:
            check(mutation and not other, ('expected dirty child refusal', err, peer.stderr))
            check(r.git(child + 'show HEAD:two') == b'staged edit', 'lost staged child edit')
            check((r.root/'sub/two').read_bytes() == b'local edit\n', 'lost unstaged child edit')
        elif mutation:
            check((r.root/'sub/two').read_bytes() == b'two\n', 'lost child file')
        else:
            check(not (r.root/'sub').exists() and not r.git('ls-files -- sub'), 'partial removal')
    else:
        for name, data in r.edits.items():
            path = name if mutation else 'out/' + name
            check((r.root/path).read_bytes() == data, ('lost local edit', path))
            if name == 'two' and not other:
                check(r.git('show :' + path) == data.rstrip(), ('lost staged edit', path))
    r.git('fsck --full --strict')
    return events[stop-1]


def limited(repo, args, data=b'', *, cap=256):
    def limit():
        resource.setrlimit(resource.RLIMIT_NOFILE, (cap, cap))

    result = subprocess.run(argv(FORI, args), input=data, cwd=repo.root, env=repo.env,
                            preexec_fn=limit, capture_output=True, timeout=TIMEOUT)
    check(not result.returncode, (args, result.returncode, result.stderr[:400]))


def nested_repo(base, count):
    r = Repo(base, FORI, {}, False)
    r.git('init -q dir/sub')
    r.git('-C dir/sub commit --allow-empty -qm base')
    tip = r.git('-C dir/sub rev-parse HEAD').decode()
    r.git('submodule add ./dir/sub dir/sub')
    r.git('submodule absorbgitdirs')
    admin, root = r.dot/'modules/dir/sub', r.root/'dir/sub'
    entries, manifest = [], []
    for i in range(count):
        name = f'm{i}'
        child, git = root/name, admin/'modules'/name
        child.mkdir()
        (git/'objects/info').mkdir(parents=True)
        (git/'refs').mkdir()
        (git/'objects/info/alternates').write_text(str(admin/'objects') + '\n')
        (git/'HEAD').write_text(tip + '\n')
        (git/'config').write_text('[core]\n bare = false\n worktree = ' + os.path.relpath(child, git) + '\n')
        (child/'.git').write_text('gitdir: ' + os.path.relpath(git, child) + '\n')
        entries.append(f'160000 {tip}\t{name}\n')
        manifest.append(f'[submodule "{name}"]\n path = {name}\n url = ./{name}\n')
    (root/'.gitmodules').write_text(''.join(manifest))
    r.git('-C dir/sub update-index --index-info', ''.join(entries).encode())
    r.git('-C dir/sub add .gitmodules')
    r.git('-C dir/sub config submodule.active .')
    r.git('commit -qm base')
    return r, admin, tip


def nested_move(base):
    # Lower the local descriptor ceiling to reproduce exhaustion with a small fixture.
    count, cap = (1500, 256) if os.getenv('GITHUB_ACTIONS') == 'true' else (24, 32)
    r, admin, tip = nested_repo(base, count)
    limited(r, 'mv dir/sub top', cap=cap)
    for i in range(count):
        child, git = r.root/f'top/m{i}', admin/f'modules/m{i}'
        check((child/'.git').read_text() == 'gitdir: ' + os.path.relpath(git, child) + '\n', ('gitfile', i))
        worktree = (git/'config').read_text().split('worktree = ', 1)[1].strip()
        check((git/worktree).resolve() == child, ('config', i, worktree))
    check(r.git(f'-C top/m{count-1} rev-parse HEAD').decode() == tip, 'wrong nested head')
    check(not list(r.root.rglob('*.lock')) and not list(admin.rglob('tmp_fori_*')), 'leaked move files')
    r.git('fsck --full --strict')
    print(f'PASS descriptor limit {cap}, nested move {count}', flush=True)


def edited_gitfile(base, trace):
    r, admin, _ = nested_repo(base, 1)
    gates = base/'gates'
    gates.mkdir()
    env = dict(r.env, **trace, OV_MOVE_DIR=str(gates))
    dot = r.root/'top/m0/.git'
    edit = None
    with subprocess.Popen(argv(FORI, 'mv dir/sub top'), cwd=r.root, env=env,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
        try:
            deadline = time.monotonic() + TIMEOUT
            while proc.poll() is None:
                check(time.monotonic() < deadline, 'nested move timeout')
                for marker in gates.iterdir():
                    if marker.name.startswith('rename-after-') and Path(os.readlink(marker)).name == 'top':
                        original = dot.read_bytes()
                        edit = original.replace(b'/m0', b'/m1')
                        check(edit != original, 'expected nested gitfile')
                        dot.write_bytes(edit)
                    marker.unlink()
                time.sleep(.002)
        finally:
            if proc.poll() is None:
                proc.kill()
            _, err = proc.communicate(timeout=TIMEOUT)
    check(edit and proc.returncode == 128 and b'submodule file changed' in err and dot.read_bytes() == edit,
          ('lost gitfile edit', err))
    check(not list(r.root.rglob('*.lock')) and not list(admin.rglob('tmp_fori_*')), 'leaked move files')
    print('PASS nested move retained in-place gitfile edit', flush=True)


def failed_difftool(base):
    r = Repo(base, FORI, {}, False)
    r.env['TMPDIR'] = str(base)
    files = {'one': b'first edit\n', 'two': b'second edit\n'}
    for name, data in files.items():
        (r.root/name).write_bytes(data)
    index = (r.dot/'index').read_bytes()
    for trust, expected in (('--no-trust-exit-code', 0), ('--trust-exit-code', 2)):
        command = f'difftool -d --no-symlinks {trust} -t probe'
        r.git(['config', 'difftool.probe.cmd', 'exit 2'])
        unchanged = r.run(command, exe=FORI)
        check(unchanged.returncode == expected and b'edits retained' not in unchanged.stderr, (trust, unchanged))
        r.git(['config', 'difftool.probe.cmd', 'echo draft >"$REMOTE/one"; : >"$REMOTE/two"; exit 2'])
        result = r.run(command, exe=FORI)
        check(result.returncode == 2, (trust, result.returncode, result.stderr))
        for name, data in files.items():
            check((r.root/name).read_bytes() == data, ('lost worktree edit', name))
        check((r.dot/'index').read_bytes() == index, 'changed index')
        _, sep, draft = result.stderr.partition(b'edits retained in ')
        right = Path(os.fsdecode(draft.rstrip(b'\n')))
        check(sep and right.is_relative_to(base) and (right/'one').read_bytes() == b'draft\n'
              and (right/'two').read_bytes() == b'', ('missing recovery files', result.stderr))
    print('PASS failed directory tool preserved worktree and named edits', flush=True)


def descriptor_limit(base, table):
    source = Repo(base/'source', FORI, {}, table)
    dest = Repo(base/'dest', FORI, {}, table)
    tip = source.commit('incoming')
    names = sorted(f'd{i}/x' for i in range(1500))
    batch = ''.join(f'create refs/heads/{name} {tip}\n' for name in names)
    limited(source, 'update-ref --stdin', batch.encode())
    limited(dest, ['fetch', '-q', str(source.root), 'refs/heads/*:refs/remotes/test/*'])
    for repo, prefix in ((source, 'refs/heads'), (dest, 'refs/remotes/test')):
        actual = repo.git(['for-each-ref', '--format=%(refname) %(objectname)', prefix + '/d*/x'])
        expected = '\n'.join(f'{prefix}/{name} {tip}' for name in names)
        check(actual == expected.encode(), ('incomplete ref transaction', prefix))
        check(not list(repo.dot.rglob('*.lock')), ('leaked locks', prefix))
    print('PASS descriptor limit 256, 1500 refs, update-ref and fetch', 'reftable' if table else 'files', flush=True)


def main():
    with TemporaryDirectory() as td:
        base = Path(td).resolve()
        for backend in ('files', 'reftable'):
            descriptor_limit(base/backend, backend == 'reftable')
        nested_move(base/'nested')
        trace = build_trace(base)
        if FORI != GIT:
            failed_difftool(base/'tool')
            edited_gitfile(base/'edited', trace)
        seed = Repo(base/'seed', GIT, {}, False)
        for left in (FORI, GIT):
            require_dynamic(left, trace, base)
            for writer in ('mv-batch', 'module-rm-populated', 'module-rm-embedded'):
                orders = [(False, False), (True, False)]
                if writer.startswith('module-rm'):
                    orders.append((True, True))
                for reverse, dirty in orders:
                    def run(stop):
                        with TemporaryDirectory(dir=base) as work:
                            return trial(Path(work), trace, seed, writer, left, reverse, stop, dirty)
                    events = run(None)
                    order = 'dirty commit first' if dirty else 'peer first' if reverse else 'path first'
                    if dirty and left == FORI and writer == 'module-rm-embedded':
                        order = 'external admin move'
                    label = ('fori' if left == FORI else 'git', writer, order)
                    for n, point in enumerate(events, 1):
                        print(label, n, point, flush=True)
                        actual = run(n)
                        check(actual[0] == point[0], ('different stop', point, actual))
                    print('PASS', label, flush=True)


if __name__ == '__main__':
    main()
