"""Stop both clients around every deletion and rename in small path transactions."""
import os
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


def main():
    with TemporaryDirectory() as td:
        base = Path(td).resolve()
        trace = build_trace(base)
        seed = Repo(base/'seed', GIT, {}, False)
        for left in (FORI, GIT):
            require_dynamic(left, trace, base)
            for writer in ('mv-batch', 'module-rm-populated', 'module-rm-embedded'):
                orders = [(False, False), (True, False)]
                if writer == 'module-rm-populated' or (writer == 'module-rm-embedded' and left == GIT):
                    orders.append((True, True))
                for reverse, dirty in orders:
                    def run(stop):
                        with TemporaryDirectory(dir=base) as work:
                            return trial(Path(work), trace, seed, writer, left, reverse, stop, dirty)
                    events = run(None)
                    order = 'dirty commit first' if dirty else 'peer first' if reverse else 'path first'
                    label = ('fori' if left == FORI else 'git', writer, order)
                    for n, point in enumerate(events, 1):
                        print(label, n, point, flush=True)
                        actual = run(n)
                        check(actual[0] == point[0], ('different stop', point, actual))
                    print('PASS', label, flush=True)


if __name__ == '__main__':
    main()
