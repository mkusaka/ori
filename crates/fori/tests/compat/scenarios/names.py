from . import seed, step


def validation(r):
    seed(r)
    for args in [
        ('refs/heads/next',), ('refs/heads/bad.lock',), ('one',),
        ('--allow-onelevel', 'one'), ('--normalize', '///refs//tags/v1'),
        ('--refspec-pattern', 'refs/heads/*'), ('--refspec-pattern', 'refs/*/*'),
        ('--allow-onelevel', '--refspec-pattern', '*'),
        ('--branch', 'topic/sub'), ('--branch', 'HEAD'), ('--branch', '-bad'),
    ]:
        yield step('check-ref-format', *args)
    yield step('var', 'GIT_AUTHOR_IDENT')
    yield step('var', 'GIT_COMMITTER_IDENT')


def listing(r):
    seed(r)
    r.setup('tag', '-m', 'release', 'release/v1')
    r.setup('branch', 'topic/v1')
    yield step('show-ref', '--head', '-d')
    yield step('show-ref', '--heads', '--hash=8', 'v1')
    yield step('show-ref', '--verify', 'refs/heads/topic/v1')
    yield step('show-ref', '--verify', '-q', 'refs/heads/missing')
    yield step('show-ref', '--tags', 'other')
    yield step('show-ref', '--exists', 'refs/heads/topic/v1')
    yield step('show-ref', '--exists', 'refs/heads/missing')
    r.setup('pack-refs', '--all')
    yield step('show-ref', '-d', 'v1')
    yield step('refs', 'list', '--format=%(objectname) %(refname)')


def branches(r):
    seed(r)
    yield step('branch', 'side')
    yield step('branch', '--no-track', 'nested/branch', 'HEAD')
    yield step('branch', '-f', 'side', 'nested/branch')
    r.setup('pack-refs', '--all')
    yield step('branch', '-d', 'side')
    yield step('branch', '-D', 'nested/branch')


def batch_delete(r):
    seed(r)
    for name in ['x', 'y']:
        r.setup('branch', name)
        r.setup('tag', name)
    r.write('.git/hooks/reference-transaction',
            b'#!/bin/sh\necho "$1" >>trace\ncat >>trace\n').chmod(0o755)
    yield step('branch', '-D', 'x', 'y')
    yield step('tag', '-d', 'x', 'y')


def veto(r):
    seed(r)
    r.setup('branch', 'x')
    r.setup('branch', 'y')
    r.write('.git/hooks/reference-transaction',
            b'#!/bin/sh\necho "$1" >>trace\ncat >>trace\ntest "$1" != prepared\n').chmod(0o755)
    yield step('branch', '-D', 'x', 'y')
    yield step('branch', 'rejected')
    yield step('tag', 'rejected')
    yield step('show-ref')


def packing(r):
    seed(r)
    r.setup('branch', 'side')
    r.setup('tag', '-m', 'release', 'v1')
    yield step('pack-refs', '--auto')
    yield step('pack-refs', '--no-prune')
    yield step('pack-refs', '--include=refs/heads/*', '--exclude', 'refs/heads/side')
    yield step('pack-refs')
    yield step('refs', 'optimize', '--all')
    yield step('show-ref', '-d')


def tags(r):
    seed(r)
    yield step('tag', 'light')
    yield step('tag', '-a', '-m', 'version one', '-m', 'details', 'v1')
    r.write('message', b'\nrelease  \n\n# details\n\n')
    yield step('tag', '-F', 'message', '--cleanup=whitespace', '--create-reflog', 'v2')
    yield step('tag', '--list')
    yield step('tag', '-l', 'v*', '--sort=-refname', '--format=%(refname:short) %(subject)')
    yield step('tag', '--contains', 'HEAD')
    yield step('tag', '-f', '-m', 'replacement', 'v1')
    yield step('tag', '-d', 'light')
    yield step('tag', '-d', 'v1', 'v2')


cases = {'names.tags': tags, 'names.validation': validation, 'names.listing': listing, 'names.branches': branches,
         'names.packing': packing, 'names.batch-delete': batch_delete, 'names.veto': veto}
