"""Hold commit and collection at real file boundaries while an editor refreshes."""
from contextlib import contextmanager
from pathlib import Path
import subprocess as sp
from tempfile import TemporaryDirectory
import time

from overlap import FORI, GIT, Repo, TIMEOUT, argv, build_trace, check, require_dynamic


# Backend, editor client, commit first. Positions are stable case numbers.
CASES = (
    ('files', GIT, False),
    ('files', GIT, True),
    ('files', FORI, False),
    ('files', FORI, True),
    ('reftable', GIT, False),
    ('reftable', GIT, True),
    ('reftable', FORI, False),
    ('reftable', FORI, True),
)


@contextmanager
def stopped(r, tool, command, point):
    op, path = point.split(' ', 1)
    hit, go = r.base / ('hit-' + op), r.base / ('go-' + op)
    env = dict(r.env, **r.trace, OV_OP=op, OV_PATH=path, OV_HIT=str(hit), OV_GO=str(go))
    with sp.Popen(argv(tool, command), cwd=r.root, env=env, stdout=sp.PIPE, stderr=sp.PIPE) as proc:
        try:
            end = time.monotonic() + TIMEOUT
            while not hit.exists():
                if proc.poll() is not None:
                    raise AssertionError((point, proc.returncode, proc.communicate()))
                check(time.monotonic() < end, point)
                time.sleep(.005)
            yield
        finally:
            go.touch()
            try:
                out, err = proc.communicate(timeout=TIMEOUT)
            except sp.TimeoutExpired:
                proc.kill()
                raise
        check(not proc.returncode, (command, out, err))


def editor(r, tool, stage):
    status = r.run('status --porcelain', exe=tool)
    check(not status.returncode and status.stdout == stage + b'?? draft\n', status)
    fetch = r.run('fetch -q origin', exe=tool)
    check(not fetch.returncode, fetch.stderr)
    check(r.oid('origin/main') == r.git('-C ../source rev-parse HEAD').decode(), 'lost fetch')


def three(r, tool, commit_first):
    r.git('clone -q . ../source')
    r.git('-C ../source commit -qm incoming --allow-empty')
    r.git('remote add origin ../source')
    (r.root / 'one').write_bytes(b'edited\n')
    r.git('add one')
    (r.root / 'draft').write_bytes(b'draft\n')
    commit = stopped(r, FORI, 'commit -qm saved', 'after-create index.lock')
    gc = stopped(r, GIT, 'gc --no-detach --quiet', 'after-rename gc.pid')
    outer, inner = (commit, gc) if commit_first else (gc, commit)
    with outer:
        with inner:
            editor(r, tool, b'M  one\n')
        editor(r, tool, b'M  one\n' if commit_first else b'')
    check(r.oid('HEAD~') == r.b and r.git('show HEAD:one') == b'edited', 'lost commit')
    check(r.oid('origin/main') == r.git('-C ../source rev-parse HEAD').decode(), 'lost fetch')
    for client in (GIT, FORI):
        state = r.run('status --porcelain', exe=client)
        check(not state.returncode and state.stdout == b'?? draft\n', state)
    r.verify()
    check(not r.errors and not (r.dot / 'gc.pid').exists(), r.errors)


if __name__ == '__main__':
    with TemporaryDirectory() as tmp:
        base = Path(tmp).resolve()
        trace = build_trace(base)
        for exe in (FORI, GIT):
            require_dynamic(exe, trace, base)
        for i, (backend, client, first) in enumerate(CASES, 1):
            three(Repo(base / str(i), FORI, trace, backend == 'reftable'), client, first)
            print(i, backend, client.name, 'commit first' if first else 'gc first', 'ok')
