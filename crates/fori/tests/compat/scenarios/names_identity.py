"""No user config, login environment, or explicit author/committer identity.

Keep only the two fixed clocks from Repo's synthetic identity so reflogs and
stash objects can be compared byte for byte across separate processes.
"""
from . import seed, step


def prepare(r, only):
    seed(r)
    for name in ('second', 'third'):
        r.write('a', (name+'\n').encode())
        r.setup('commit', '-qam', name)
    r.setup('branch', 'side', 'HEAD~2')
    if only:
        r.setup('config', 'user.useConfigOnly', 'true')
    for role in ('AUTHOR', 'COMMITTER'):
        for field in ('NAME', 'EMAIL'):
            r.env.pop(f'GIT_{role}_{field}')
    assert not any(key in r.env for key in ('EMAIL', 'USER', 'LOGNAME'))


def refs(r):
    yield step('update-ref', '-m', 'record', 'refs/heads/direct', 'HEAD')
    yield step('update-ref', '--stdin', data=b'create refs/heads/batch HEAD\n')
    yield step('symbolic-ref', '-m', 'symbolic', 'refs/heads/alias', 'refs/heads/direct')
    yield step('branch', '-m', 'batch', 'renamed')
    yield step('branch', '-c', 'renamed', 'copied')
    yield step('tag', 'light')
    yield step('reflog', 'show', '--format=%gn <%ge> %gs', 'direct')
    yield step('reflog', 'show', '--all', '--format=%gD %gs')
    yield step('reflog', 'expire', '--expire=never', '--expire-unreachable=never', '--all')
    yield step('update-ref', '-d', 'refs/heads/copied')
    yield step('pack-refs', '--all')


def checkout(r):
    yield step('checkout', '-q', 'side')
    yield step('reset', '--hard', 'main~')
    yield step('switch', '-q', 'main')
    yield step('reset', '--mixed', 'HEAD')
    yield step('reflog', 'show', '--format=%gn <%ge> %gs', 'HEAD')


def stash(r):
    r.write('a', b'local\n')
    yield step('stash', 'push', '-m', 'saved')
    yield step('stash', 'list')
    yield step('stash', 'pop')


def objects(r):
    # Contrast lightweight ref updates with strict object creation.
    yield step('notes', 'add', '-m', 'identity')
    yield step('tag', '-a', 'annotated', '-m', 'identity')
    yield step('commit', '--allow-empty', '-m', 'identity')


def worktree(r):
    yield step('worktree', 'add', '-q', '../linked', 'side')
    yield step('worktree', 'list', '--porcelain')


def fetch(r):
    yield step('fetch', '-q', '.', 'main:refs/remotes/local/main')
    yield step('reflog', 'show', 'refs/remotes/local/main')


def clone(r):
    yield step('clone', '-q', '--local', '--template=', '.', '../copy')
    yield step('-C', '../copy', 'reflog', 'show', '--format=%gn <%ge> %gs', 'HEAD')


def bisect(r):
    yield step('bisect', 'start', 'main', 'side')
    yield step('bisect', 'reset')


def gc(r):
    # Retain a known pack so that the identity checks do not compare
    # unrelated choices of compression or object ordering.
    r.setup('repack', '-adq')
    yield step('gc', '--quiet', '--keep-largest-pack')


def scenario(command, only):
    def run(r):
        prepare(r, only)
        yield from command(r)
    return run


cases = {f'names.identity-{fn.__name__}-{suffix}': scenario(fn, only)
         for fn in (refs, checkout, stash, objects, worktree, fetch, clone, bisect, gc)
         for suffix, only in (('absent', False), ('only', True))}
