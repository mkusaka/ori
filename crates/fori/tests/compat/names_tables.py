"""Read and mutate foreign reftables, including either side of compaction publication."""
import signal
import subprocess as sp
import time
from pathlib import Path
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, TIMEOUT, Repo, argv, build_trace, check, require_dynamic

CASES = (
    'show-ref',
    'show-ref --heads',
    'show-ref --tags',
    'show-ref --verify refs/heads/topic',
    'show-ref --hash refs/heads/main',
    'show-ref --head',
    'for-each-ref --format=%(refname):%(objectname)',
    'for-each-ref --sort=-refname --count=3',
    'for-each-ref --points-at HEAD',
    'for-each-ref --merged HEAD',
    'for-each-ref refs/tags',
    'for-each-ref --format=%(symref) refs/remotes',
    'branch --list',
    'branch -r',
    'branch -a',
    'branch --show-current',
    'branch --contains HEAD',
    'branch --merged',
    'branch --format=%(refname:short)',
    'branch new topic',
    'branch -f topic HEAD~',
    'branch -m topic renamed',
    'branch -c topic copied',
    'branch -d topic',
    'tag --list',
    'tag --list v*',
    'tag --points-at HEAD',
    'tag --contains HEAD~',
    'tag new HEAD',
    'tag -a annotated -m signed-off HEAD',
    'tag -f v1 HEAD',
    'tag -d v1',
    'symbolic-ref HEAD',
    'symbolic-ref --short HEAD',
    'symbolic-ref refs/remotes/origin/HEAD',
    'symbolic-ref -m switch HEAD refs/heads/topic',
    'symbolic-ref refs/remotes/origin/alias refs/remotes/origin/main',
    'symbolic-ref --delete refs/remotes/origin/HEAD',
    'update-ref -m advance refs/heads/topic HEAD~ HEAD',
    'update-ref refs/heads/new HEAD',
    'update-ref -d refs/heads/topic HEAD',
    'update-ref --create-reflog refs/custom/new HEAD',
    'update-ref --no-deref refs/remotes/origin/HEAD HEAD',
    'rev-parse HEAD topic v1',
    'rev-parse --verify topic@{1}',
    'rev-parse --symbolic-full-name topic',
    'rev-parse --branches',
    'rev-parse --tags',
    'rev-parse --remotes',
    'reflog list',
    'reflog exists refs/heads/topic',
    'reflog show --format=%H topic',
    'reflog show --format=%gs HEAD',
    'reflog delete topic@{1}',
    'reflog expire --expire=all refs/heads/topic',
    'reflog expire --expire=never --all',
    'pack-refs --all',
    'pack-refs --auto',
    'refs verify',
    'worktree list --porcelain',
)


def image(r):
    return (r.git('for-each-ref --format=%(refname):%(objectname):%(symref)'), r.git('symbolic-ref HEAD'),
            r.git('reflog show --all --format=%gD:%H:%gs'), r.git('reflog list'))


def seed(base, trace, writer, block, restart):
    r = Repo(base, FORI, trace, True, algorithm='sha256')
    r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION'] = 'false'
    def write(cmd, data=b''):
        p = r.run(f'-c reftable.blockSize={block} -c reftable.restartInterval={restart} ' + cmd, data, exe=writer)
        check(not p.returncode, (cmd, p.stderr))
    write('branch topic HEAD~')
    write('update-ref -m advance refs/heads/topic HEAD')
    write('tag v1 HEAD~')
    write('tag v2 HEAD')
    write('update-ref refs/remotes/origin/main HEAD')
    write('symbolic-ref refs/remotes/origin/HEAD refs/remotes/origin/main')
    write('update-ref --stdin', ''.join(f'create refs/heads/group/{i:03} {r.b}\n' for i in range(48)).encode())
    directory = r.dot / 'reftable'
    names = (directory / 'tables.list').read_text().splitlines()
    check(len(names) >= 7 and int.from_bytes((directory / names[-1]).read_bytes()[5:8], 'big') == block, names)
    return r


def interrupt(r, writer, reader, phase):
    directory = r.dot / 'reftable'
    listing = directory / 'tables.list'
    old, expected = listing.read_bytes(), image(r)
    check(not list(directory.glob('*.lock')), 'dirty seed')
    hit = r.base / 'hit'
    env = dict(r.env, **r.trace, OV_OP=phase, OV_PATH='tables.list', OV_HIT=str(hit), OV_GO=str(r.base / 'go'))
    with sp.Popen(argv(writer, 'pack-refs --all'), cwd=r.root, env=env) as p:
        try:
            deadline = time.monotonic() + TIMEOUT
            while not hit.exists():
                check(p.poll() is None and time.monotonic() < deadline, (writer.name, phase, p.returncode))
                time.sleep(.005)
            held = {f: f.stat().st_ino for f in directory.glob('*.lock')}
        finally:
            p.kill()
            p.wait()
    check(p.returncode == -signal.SIGKILL and held and (listing.read_bytes() == old) == (phase == 'rename'), phase)
    result = r.run('for-each-ref --format=%(refname):%(objectname):%(symref)', exe=reader)
    check(not result.returncode and result.stdout.rstrip(b'\n') == expected[0] and image(r) == expected, result)
    # Only this fixture's dead writer ever held these exact locks.
    for f, ino in held.items():
        check(f.stat().st_ino == ino, f)
        f.unlink()
    r.run('pack-refs --all', exe=reader).check_returncode()
    check(image(r) == expected and not list(directory.glob('*.lock')), 'lost compaction receipt')
    r.git('fsck --strict --no-dangling')
    print(writer.name, phase, reader.name, 'recovered')


if __name__ == '__main__':
    with TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        trace = build_trace(root)
        for tool in (FORI, GIT):
            require_dynamic(tool, trace, root)
        for direction, (writer, reader) in enumerate(((GIT, FORI), (FORI, GIT))):
            base = root / str(direction)
            seeds = [seed(base / str(b), trace, writer, b, k) for b, k in ((256, 1), (1024, 7), (4096, 16))]
            for i, cmd in enumerate(CASES, 1):
                with TemporaryDirectory(dir=base) as case:
                    rows = []
                    for side, tool in enumerate((reader, writer)):
                        r = Repo(Path(case) / str(side), FORI, trace, True, seed=seeds[i % len(seeds)])
                        p = r.run(cmd, exe=tool)
                        check(not p.returncode and not list(r.dot.rglob('*.lock')), (i, cmd, p.stderr))
                        rows.append((p.stdout.replace(bytes(r.root), b'<repo>'), image(r)))
                    check(rows[0] == rows[1], (i, cmd, rows[0][0][:100], rows[1][0][:100]))
                    print(i, writer.name, reader.name, cmd, 'equal')
            many = seeds[0]
            for i in range(32):
                many.run(f'branch small/{i}', exe=writer).check_returncode()
            check(len((many.dot / 'reftable/tables.list').read_text().splitlines()) >= 39, 'small stack')
            for phase in ('rename', 'after-rename'):
                interrupt(Repo(base / phase, FORI, trace, True, seed=many), writer, reader, phase)
