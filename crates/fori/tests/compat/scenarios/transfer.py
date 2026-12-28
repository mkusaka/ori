from . import seed, step


def listing(r):
    seed(r)
    r.setup('branch', 'topic/side')
    r.setup('tag', 'light')
    r.setup('tag', '-am', 'annotated', 'v1')
    r.setup('remote', 'add', 'source', '.')
    yield step('ls-remote', '--symref', '--show-object-format')
    yield step('ls-remote', '--branches', 'source', 'side')
    yield step('ls-remote', '--refs', '--tags', '.')
    yield step('ls-remote', '--sort=-refname', '.', 'v*', 'main')
    yield step('ls-remote', '--exit-code', 'source', 'missing')
    for version in ('0', '1', '2'):
        yield step('-c', 'protocol.version='+version, 'ls-remote', '--symref', 'source')
    yield step('-c', 'protocol.file.allow=never', 'ls-remote', '.')


def ssh_script(r):
    script = r.write('../ssh', b'''#!/bin/sh
if test "$1" = -o; then shift 2; fi
test "$1" = fixture || exit 1
exec sh -c "$2"
''')
    script.chmod(0o755)
    r.env.update(GIT_SSH='../ssh', GIT_SSH_VARIANT='ssh')


def ssh_listing(r):
    seed(r)
    ssh_script(r)
    yield step('ls-remote', '--symref', 'fixture:.')
    r.env['GIT_SSH_VARIANT'] = 'simple'
    yield step('ls-remote', '--heads', 'fixture:.')


def urls(r):
    r.setup('remote', 'add', 'z', 'alias:project')
    r.setup('remote', 'add', 'a.b', 'alias:sub/repo')
    r.setup('config', 'url.local/.insteadOf', 'alias:')
    r.setup('config', 'url.best/.insteadOf', 'alias:sub/')
    r.setup('config', 'url.write/.pushInsteadOf', 'alias:')
    r.setup('config', '--add', 'remote.z.url', 'other:repo')
    r.setup('config', 'branch.main.remote', 'a.b')
    yield step('remote')
    yield step('remote', '-v')
    yield step('remote', 'get-url', '--all', 'z')
    yield step('remote', 'get-url', '--push', '--all', 'a.b')
    yield step('remote', 'get-url', 'missing')
    yield step('ls-remote', '--get-url')
    yield step('ls-remote', '--get-url', 'alias:sub/elsewhere')
    r.setup('config', 'remote.z.pushurl', 'alias:sub/publish')
    yield step('remote', 'get-url', '--push', 'z')


def edit_remote(r):
    seed(r)
    yield step('remote', 'add', '--no-tags', 'up', '.')
    yield step('remote', 'add', 'up', 'duplicate')
    yield step('remote', 'set-url', 'up', 'first')
    yield step('remote', 'set-url', '--add', 'up', 'second')
    yield step('remote', 'set-url', '--push', 'up', 'publish')
    yield step('remote', 'get-url', '--all', 'up')
    yield step('remote', 'set-url', '--delete', 'up', '^second$')
    yield step('remote', 'set-url', 'up', '.', 'first')
    r.setup('config', 'branch.main.remote', 'up')
    r.setup('config', 'branch.main.merge', 'refs/heads/main')
    r.setup('config', 'remote.pushDefault', 'up')
    r.setup('fetch', 'up')
    yield step('remote', 'rename', 'up', 'peer')
    yield step('remote', '-v')
    yield step('config', '--local', '--list')
    yield step('remote', 'remove', 'peer')
    yield step('config', '--local', '--list')
    yield step('remote', 'rm', 'missing')


def fetch_branch(r, ssh=False):
    seed(r)
    r.setup('clone', '-q', '--no-local', '.', '../source')
    r.setup('-C', '../source', 'switch', '-qc', 'topic')
    r.write('../source/b', b'new object\n')
    r.setup('-C', '../source', 'add', 'b')
    r.setup('-C', '../source', '-c', 'maintenance.auto=false', '-c', 'gc.auto=0', 'commit', '-qm', 'topic')
    if ssh:
        ssh_script(r)
    url = 'fixture:../source' if ssh else '../source'
    r.write('.git/hooks/reference-transaction', b'''#!/bin/sh
printf '%s\\n' "$1" >>hook-log
cat >>hook-log
''').chmod(0o755)
    spec = 'refs/heads/topic:refs/remotes/up/topic'
    yield step('fetch', '--porcelain', url, spec)
    yield step('fetch', '--porcelain', '-v', url, spec)
    yield step('fetch', '--no-tags', '--porcelain', url, 'main')
    yield step('fetch', '--porcelain', '--no-write-fetch-head', url, 'main')
    yield step('fetch', '--dry-run', '--porcelain', url, 'topic:other')
    yield step('fetch', '--atomic', '--porcelain', url, 'topic:other')
    r.setup('fsck', '--full', '--strict')


def prune_order(r):
    seed(r)
    r.setup('remote', 'add', 'origin', '.')
    r.setup('fetch', '--no-tags', 'origin')
    r.write('.git/hooks/reference-transaction', b'''#!/bin/sh
printf '%s\\n' "$1" >>hook-log
cat >>hook-log
cat .git/FETCH_HEAD >>hook-log
''').chmod(0o755)
    for opts in ([], ['--atomic']):
        r.setup('update-ref', 'refs/remotes/origin/gone', 'HEAD')
        yield step('fetch', '--porcelain', '--no-tags', '--prune', *opts, 'origin')


def mapped(r, ssh=False):
    seed(r)
    r.setup('clone', '-q', '--no-local', '.', '../source')
    if ssh:
        ssh_script(r)
    url = 'fixture:../source' if ssh else '../source'
    r.setup('remote', 'add', 'up', url)
    r.setup('config', 'branch.main.remote', 'up')
    r.setup('config', 'branch.main.merge', 'refs/heads/main')
    r.setup('-C', '../source', 'branch', 'nested/topic')
    r.setup('-C', '../source', 'branch', 'skip')
    r.setup('-C', '../source', 'tag', 'light')
    r.setup('-C', '../source', 'tag', '-am', 'release', 'v1')
    yield step('fetch', '--porcelain')
    yield step('fetch', '--tags', '--porcelain', '-v', 'up')
    r.setup('-C', '../source', '-c', 'maintenance.auto=false', '-c', 'gc.auto=0',
            'commit', '--allow-empty', '-qm', 'new')
    yield step('fetch', '--porcelain', 'up', 'main')
    yield step('fetch', '--porcelain', '--atomic', 'up', 'main:other', 'nested/topic:topic')
    yield step('fetch', '--porcelain', url, 'refs/heads/*:refs/remotes/copy/*', '^refs/heads/skip')
    yield step('fetch', '--porcelain', '--atomic', url, 'nested/topic:other', 'main:extra')
    yield step('fetch', '--porcelain', url, 'nested/topic:other', 'main:extra')
    yield step('fetch', '--porcelain', '--force', url, 'nested/topic:other')
    r.setup('-C', '../source', 'tag', '-f', 'light')
    yield step('fetch', '--porcelain', '--tags', 'up')
    yield step('fetch', '--porcelain', '--force', '--tags', 'up')
    r.setup('-C', '../source', 'branch', '-D', 'skip')
    yield step('fetch', '--porcelain', '--prune', '--dry-run', 'up')
    yield step('fetch', '--porcelain', '--prune', '--atomic', 'up')
    r.setup('-C', '../source', 'branch', '-D', 'nested/topic')
    r.setup('config', 'remote.up.prune', 'true')
    yield step('fetch', '--porcelain', 'up')
    r.setup('fsck', '--full', '--strict')


cases = {'ls-remote.local': listing, 'ls-remote.ssh': ssh_listing, 'remote.urls': urls, 'remote.edit': edit_remote,
         'fetch.branch': fetch_branch, 'fetch.ssh': lambda r: fetch_branch(r, ssh=True),
         'fetch.prune-order': prune_order, 'fetch.mapping': mapped, 'fetch.mapping-ssh': lambda r: mapped(r, ssh=True)}
