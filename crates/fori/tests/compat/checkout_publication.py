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


def conflicted_retry(base, trace):
    seed = Repo(base/'seed', FORI, trace, False)
    seed.git('switch -qc topic')
    (seed.root/'two').write_bytes(b'topic\n')
    seed.git('commit -qam change')
    seed.git('switch -q main')
    (seed.root/'two').write_bytes(b'local edit\n')
    args = [FORI, 'checkout', '--merge', 'topic']
    control = Repo(base/'control', FORI, trace, False, seed=seed)
    p, sites = io_errors.run(trace, control.base, control.root, args, control.env, b'', None, 'checkout-merge')
    check(not p.returncode, p.stderr)
    site = next(s for s in sites if s[0] == 'write' and s[2] == '.git/HEAD.lock')
    r = Repo(base/'fault', FORI, trace, False, seed=seed)
    p, _ = io_errors.run(trace, r.base, r.root, args, r.env, b'', (*site, errno.ENOSPC), 'checkout-merge', full=True)
    check(p.returncode and r.oid() == r.b and r.git('ls-files -u'), (site, p.stderr))
    before = (r.dot/'index').read_bytes()
    retry = r.run('checkout --merge topic', exe=FORI)
    check(retry.returncode == 1 and b'git stash list' in retry.stderr, retry.stderr)
    check((r.dot/'index').read_bytes() == before and r.git('show stash:two') == b'local edit', 'lost saved edit')
    r.git('fsck --strict')


def merge_addition(base, trace):
    seed = Repo(base/'seed', FORI, trace, False)
    oid = seed.oid(':two')
    seed.git('update-index --index-info', f'100644 {oid} 3\tthree\n'.encode())
    args = ['merge-index', '-o', 'git-merge-one-file', '-a']
    control = Repo(base/'control', FORI, trace, False, seed=seed)
    p, sites = io_errors.run(trace, control.base, control.root, [FORI, *args], control.env, b'', None, 'merge-index')
    check(not p.returncode, p.stderr)
    site = next(s for s in sites if s[0] == 'write' and s[2] == 'three')
    for peer in (False, True):
        r = Repo(base/str(peer), FORI, trace, False, seed=seed)
        dest = r.root/'three'
        before = (r.dot/'index').read_bytes()
        p, _ = io_errors.run(trace, r.base, r.root, [FORI, *args], r.env, b'', (*site, errno.ENOSPC),
                             'merge-index', full=True)
        check(p.returncode and not dest.exists() and (r.dot/'index').read_bytes() == before, p.stderr)
        if peer:
            dest.touch()
        retry = r.run(args, exe=FORI)
        if peer:
            check(retry.returncode and dest.read_bytes() == b'' and r.oid(':3:three') == oid, retry.stderr)
        else:
            check(not retry.returncode and dest.read_bytes() == b'two\n' and r.oid(':three') == oid, retry.stderr)
        r.git('fsck --strict')


def reset_cleanup(base, trace):
    seed = Repo(base/'seed', FORI, trace, True)
    seed.git('switch -qc topic')
    new = seed.commit('three')
    seed.git('switch -q main')
    old = seed.oid()
    (seed.root/'two').write_bytes(b'local edit\n')
    warning = f'warning: HEAD was updated to {new} (previously {old}); do not retry'.encode()
    for mode in ('--keep', '--merge'):
        args = [FORI, 'reset', mode, 'topic']
        control = Repo(base/mode/'control', FORI, trace, True, seed=seed)
        p, sites = io_errors.run(trace, control.base, control.root, args, control.env, b'', None, 'reset')
        check(not p.returncode and control.oid() == new, p.stderr)
        closes = [s for s in sites if s[0] == 'close' and s[2] == '.git/reftable/tables.list.lock']
        # The final two locks clear AUTO_MERGE after HEAD publication.
        check(len(closes) >= 3, sites)
        for site in (closes[0], *closes[-2:]):
            r = Repo(base/mode/str(site[1]), FORI, trace, True, seed=seed)
            p, _ = io_errors.run(trace, r.base, r.root, args, r.env, b'', (*site, errno.EIO), 'reset')
            published = site != closes[0]
            check(p.returncode == 128 and b'cannot close' in p.stderr, (site, p.stderr))
            check((warning in p.stderr) == published, (site, p.stderr))
            check(r.oid() == (new if published else old), site)
            check(not published or r.oid('ORIG_HEAD') == old, site)
            check((r.root/'two').read_bytes() == b'local edit\n', site)
            r.git('fsck --strict')


def interrupted_output(base, trace):
    seed = Repo(base/'seed', FORI, trace, False)
    seed.git('checkout -qb topic')
    names = ('first', 'middle', 'third')
    for name in names:
        (seed.root/name).write_text(name)
    seed.git('add .')
    seed.git('commit -qm additions')
    seed.git('checkout -q main')
    args = [FORI, 'switch', 'topic']
    control = Repo(base/'control', FORI, trace, False, seed=seed)
    p, sites = io_errors.run(trace, control.base, control.root, args, control.env, b'', None, 'switch')
    check(not p.returncode, p.stderr)
    for op in ('write', 'close', 'full'):
        full = op == 'full'
        site = next(s for s in sites if s[0] == ('write' if full else op) and s[2] == 'middle')
        r = Repo(base/op, FORI, trace, False, seed=seed)
        before = (r.dot/'index').read_bytes()
        fault = (*site, errno.ENOSPC if full else errno.EIO)
        p, _ = io_errors.run(trace, r.base, r.root, args, r.env, b'', fault, 'switch', full=full)
        check(p.returncode and (r.dot/'index').read_bytes() == before and r.oid() == r.b, (site, p.stderr))
        check(not any((r.root/name).exists() for name in names), (site, 'left an addition'))
        r.run('switch topic', exe=FORI).check_returncode()
        check(all((r.root/name).read_text() == name for name in names), site)
        r.git('fsck --strict')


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
        root = Path(tmp).resolve()
        trace = build_trace(root, io_errors=True)
        require_dynamic(FORI, trace, root)
        directory_blocker(root/'blocker')
        merge_addition(root/'addition', trace)
        print('merge addition retried without replacing an empty peer file')
        reset_cleanup(root/'reset', trace)
        print('reset cleanup distinguished failed and committed HEAD updates')
        conflicted_retry(root/'conflict', trace)
        print('conflicted checkout retry named the saved edit')
        interrupted_output(root/'output', trace)
        print('middle output write, close and full-disk retries passed')
        for table in (False, True):
            exercise(root/str(table), trace, table)
            print('reftable' if table else 'files', 'write, close, rename retries passed')
