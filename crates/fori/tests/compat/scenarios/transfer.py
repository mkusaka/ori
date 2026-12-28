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
    spec = 'refs/heads/topic:refs/remotes/up/topic'
    yield step('fetch', '--porcelain', url, spec)
    yield step('fetch', '--porcelain', '-v', url, spec)
    yield step('fetch', '--dry-run', '--porcelain', url, 'topic:other')
    yield step('fetch', '--atomic', '--porcelain', url, 'topic:other')
    r.setup('fsck', '--full', '--strict')


cases = {'ls-remote.local': listing, 'ls-remote.ssh': ssh_listing, 'remote.urls': urls,
         'fetch.branch': fetch_branch, 'fetch.ssh': lambda r: fetch_branch(r, ssh=True)}
