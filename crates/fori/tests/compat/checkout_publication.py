"""Reproduce a blocked retry after checkout wrote files but not the index."""
import errno
from pathlib import Path
from tempfile import TemporaryDirectory

import io_errors
from overlap import FORI, Repo, build_trace, check, require_dynamic


def directory_blocker(base):
    r = Repo(base, FORI, {}, False)
    link = r.root/'zlink'
    link.symlink_to('one')
    r.git('add zlink')
    r.git('commit -qm link')
    link.unlink()
    link.mkdir()
    (link/'keep').write_text('local')
    (r.root/'two').write_text('edited')
    original = (r.dot/'index').read_bytes()
    p = r.run('restore -- two zlink', exe=FORI)
    check(p.returncode and (r.dot/'index').read_bytes() == original, p.stderr)
    check((link/'keep').read_text() == 'local' and (r.root/'two').read_text() == 'edited', 'partial restore')


def exercise(base, trace, table):
    seed = Repo(base/'seed', FORI, trace, table)
    seed.git('checkout -qb topic')
    seed.commit('added')
    seed.git('checkout -q main')
    args = [FORI, 'switch', 'topic']
    control = Repo(base/'control', FORI, trace, table, seed=seed)
    p, sites = io_errors.run(trace, control.base, control.root, args, control.env, b'', None, 'switch')
    check(not p.returncode, p.stderr)
    for op in ('write', 'close', 'rename'):
        target = '.git/index' if op == 'rename' else '.git/index.lock'
        site = next(s for s in sites if s[0] == op and s[2] == target)
        r = Repo(base/op, FORI, trace, table, seed=seed)
        before = (r.dot/'index').read_bytes()
        p, _ = io_errors.run(trace, r.base, r.root, args, r.env, b'', (*site, errno.EIO), 'switch')
        check(p.returncode and (r.dot/'index').read_bytes() == before, (site, p.stderr))
        check(not (r.root/'added').exists() and r.oid() == r.b, (site, 'left a blocker'))
        r.run('switch topic', exe=FORI).check_returncode()
        check((r.root/'added').read_bytes() == b'added\n' and not r.git('status --porcelain'), site)
        r.git('fsck --strict')


if __name__ == '__main__':
    with TemporaryDirectory() as tmp:
        root = Path(tmp)
        trace = build_trace(root, io_errors=True)
        require_dynamic(FORI, trace, root)
        directory_blocker(root/'blocker')
        for table in (False, True):
            exercise(root/str(table), trace, table)
            print('reftable' if table else 'files', 'write, close, rename retries passed')
