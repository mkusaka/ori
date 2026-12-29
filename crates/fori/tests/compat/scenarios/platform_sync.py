"""Exercise each durability policy on files, object transactions and references."""

from . import seed, step


def sync_files(r, method):
    seed(r)
    r.env['GIT_TEST_FSYNC'] = '1'
    opts = ('-c', 'core.fsync=all', '-c', 'core.fsyncMethod=' + method)
    for number in range(3):
        r.write(f'files/{number}', f'{method}:{number}\n'.encode())
    yield step(*opts, 'add', 'files')
    yield step(*opts, 'commit', '-q', '-m', 'durable')
    yield step(*opts, 'rev-parse', 'HEAD^{tree}')
    yield step(*opts, 'update-ref', 'refs/heads/copy', 'HEAD')


def stash_batch(r):
    seed(r)
    r.env['GIT_TEST_FSYNC'] = '1'
    for directory in range(2):
        for number in range(4):
            r.write(f'files/{directory}/{number}', f'{directory}.{number}\n'.encode())
    yield step('-c', 'core.fsync=loose-object', '-c', 'core.fsyncMethod=batch',
               'stash', 'push', '-u', '--', './files/')
    yield step('ls-tree', '-rz', 'stash^3', '--', 'files/')


def pruned_fanout(r):
    data = b'pending after prune\n'
    oid = r.setup('hash-object', '-w', '--stdin', data=data).strip().decode()
    fanout = r.root / '.git/objects' / oid[:2]
    (fanout / oid[2:]).unlink()
    fanout.rmdir()
    r.write('pending', data)
    yield step('-c', 'core.fsync=loose-object', '-c', 'core.fsyncMethod=batch', 'add', 'pending')
    yield step('cat-file', 'blob', oid)
    yield step('commit', '-qm', 'publish')
    yield step('ls-tree', 'HEAD')


cases = {'platform.sync-stash': stash_batch, 'platform.pruned-fanout': pruned_fanout}
for method in ('fsync', 'writeout-only', 'batch'):
    cases['platform.sync-' + method] = lambda r, m=method: sync_files(r, m)
