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


cases = {'names.validation': validation, 'names.listing': listing, 'names.branches': branches}
