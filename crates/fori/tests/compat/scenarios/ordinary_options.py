from . import seed, step


def attached_tag(r):
    seed(r)
    yield step('tag', '-mrelease', 'v1')
    yield step('tag', '-famnew = message', '-msecond', 'v1')
    yield step('cat-file', '-p', 'refs/tags/v1')
    r.write('notes', b'from file\n')
    yield step('tag', '-aFnotes', 'v2')
    yield step('tag', '-am', 'separate', 'v3')
    yield step('tag', '-m=literal', 'v4')


def directory_listing(r):
    seed(r)
    r.write('tracked/file', b'tracked\n')
    r.write('.gitignore', b'*.ignore\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'dirs')
    (r.root/'empty').mkdir()
    r.write('ignored/a.ignore', b'ignored\n')
    opts = ('ls-files', '--others', '--directory', '--no-empty-directory', '--exclude-standard')
    yield step(*opts, '--error-unmatch', '--', ':/*')
    r.write('new/sub/file', b'untracked\n')
    r.write('tracked/extra', b'other\n')
    yield step(*opts, '-z')
    yield step(*opts, '--error-unmatch', '--', ':/*')
    yield step('-C', 'tracked', *opts, '--error-unmatch', '--', ':/*')
    yield step(*opts, '--modified', '--', '?*')


def describe_options(r):
    seed(r)
    r.setup('tag', '-a', 'v1', '-m', 'release')
    yield step('describe', '--long', '--match=v*', '--exclude=other')
    yield step('describe', '--long', '--no-long', '--dirty')
    r.write('untracked', b'not dirty\n')
    yield step('describe', '--broken')
    r.write('a', b'changed\n')
    yield step('describe', '--dirty=.modified')
    r.setup('add', 'a')
    yield step('describe', '--broken=oops')
    yield step('describe', '--dirty', 'HEAD')
    r.setup('commit', '-qm', 'next')
    r.setup('tag', '-a', 'v2', '-m', 'second')
    yield step('describe', '--contains')
    yield step('describe', '--contains', '--match=v*', '--exclude=v1', 'HEAD^')
    yield step('describe', '--contains', '--all', '--match=main', 'HEAD^')
    yield step('describe', '--contains', '--match=none', '--no-match', 'v1')


def unborn(r):
    r.write('tracked', b'staged\n')
    r.write('sub/file', b'in a directory\n')
    r.setup('add', '.')
    r.write('tracked', b'changed\n')
    r.write('untracked', b'preserve\n')
    yield step('reset', 'HEAD')
    yield step('reset', '--hard')
    yield step('ls-files', '--stage')
    yield step('symbolic-ref', 'HEAD')


def operation(action, multi):
    def test(r):
        seed(r)
        r.write('a', b'second\n')
        r.setup('commit', '-qam', 'second')
        r.write('a', b'third\n')
        r.setup('commit', '-qam', 'third')
        r.setup('tag', 'third')
        r.setup('checkout', '-q', '-b', 'topic', 'HEAD~2')
        r.write('a', b'conflicting\n')
        r.setup('commit', '-qam', 'conflict')
        args = ['third'] if not multi else ['third', 'third^']
        yield step(action, '--no-edit', *args)
        yield step('reset', '--merge')
        yield step('ls-files', '--stage')
        if multi:
            yield step(action, '--abort')
    return test


def clone_reference(r):
    seed(r)
    refs = r.setup('rev-parse', '--show-ref-format').strip().decode()
    args = ('clone', '--template=', '--ref-format=' + refs, '-q')
    r.setup(*args, '.', '../alternate')
    yield step(*args, '--reference', '../alternate', '.', '../normal')
    yield step(*args, '--shared', '--reference=../alternate', '--reference', '.',
               '--reference=../alternate', '.', '../borrowed')
    yield step(*args, '../borrowed', '../inherited')
    yield step('-C', '../inherited', 'cat-file', '-p', 'HEAD:a')
    yield step(*args, '--reference-if-able', '../absent', '.', '../optional')


cases = {'ordinary.clone-reference': clone_reference, 'ordinary.reset-unborn': unborn,
         'ordinary.reset-pick': operation('cherry-pick', False),
         'ordinary.reset-revert': operation('revert', False),
         'ordinary.reset-sequence': operation('cherry-pick', True),
         'ordinary.attached-tag': attached_tag, 'ordinary.directory': directory_listing,
         'ordinary.describe': describe_options}
