"""Small fixed-seed checks for path selection and index refresh."""

from random import Random

from . import seed, step


def case_aliases(command, number, path_file=False):
    def scenario(r):
        seed(r)
        random = Random(number)
        upper = random.choice(('Name', 'ITEM', 'Target'))
        lower = upper.lower()
        outside = random.choice(('spare', 'elsewhere'))
        r.write(upper, b'upper\n')
        r.write(outside, b'outside\n')
        r.setup('config', 'core.ignorecase', 'false')
        folding = (r.root/lower).exists()
        if not folding:
            r.write(lower, b'lower\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', 'paths')
        r.write(upper, b'upper edit\n')
        if not folding:
            r.write(lower, b'lower edit\n')
        operand = ':(icase)' + upper
        if path_file:
            yield step(*command, '--pathspec-from-file=-', '--pathspec-file-nul', data=operand.encode()+b'\0')
        else:
            yield step(*command, '--', operand)
    return scenario


def partial_refresh(r):
    seed(r)
    names = ('spare', 'other file', 'nested/file')
    for name in names:
        r.write(name, b'unselected\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'add unselected files')
    r.setup('config', 'core.ignorecase', 'false')
    for mode in ('--only', '--include'):
        for name in names:
            oid = r.setup('rev-parse', ':'+name).strip().decode()
            r.setup('update-index', '--force-remove', '--', name)
            r.setup('update-index', '--add', '--cacheinfo', f'100644,{oid},{name}')
        r.write('a', mode.encode()+b'\n')
        yield step('commit', mode, '-qm', 'partial', '--', 'a')
        yield step('diff-files', '--name-only')


def attributes(r):
    seed(r)
    r.write('.gitattributes', b'a selected\nuntracked-selected selected\nignored-dir/file selected\n')
    r.write('.gitignore', b'ignored-dir/\n')
    r.write('other', b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'declare attribute')
    operand = ':(attr:selected)*'
    r.write('ignored-dir/file', b'ignored\n')
    yield step('status', '--porcelain', '--ignored', '--', operand)
    yield step('status', '--porcelain', '--ignored=matching', '--', ':(attr:!selected)*')
    r.write('a', b'edit\n')
    r.write('other', b'unselected edit\n')
    r.setup('add', 'a', 'other')
    yield step('reset', '-q', '--pathspec-from-file=-', data=operand.encode()+b'\n')
    yield step('restore', '--staged', '--worktree', '--', operand)
    r.write('a', b'partial edit\n')
    yield step('commit', '--only', '-qm', 'one', '--', operand)
    r.write('a', b'another edit\n')
    yield step('commit', '--include', '-qm', 'two', '--', operand)
    r.write('a', b'restore this\n')
    yield step('checkout', '--', operand)
    r.write('a', b'stash this\n')
    r.write('untracked-selected', b'stash this too\n')
    r.write('untracked-other', b'leave this alone\n')
    yield step('stash', 'push', '-qu', '--pathspec-from-file=-', '--pathspec-file-nul', data=operand.encode()+b'\0')
    assert not (r.root/'untracked-selected').exists() and (r.root/'untracked-other').exists()


def include_submodule(r):
    seed(r)
    r.setup('-c', 'protocol.file.allow=always', 'submodule', 'add', '-q', './', 'sub')
    r.setup('commit', '-qm', 'submodule')
    r.write('sub/untracked', b'untracked\n')
    yield step('commit', '--include', '-qm', 'empty', '--', 'sub/')
    # Use a deliberately stale row so the comparison does not depend on racy stat data.
    oid = r.setup('-C', 'sub', 'rev-parse', ':a').strip().decode()
    r.setup('-C', 'sub', 'update-index', '--force-remove', '--', 'a')
    r.setup('-C', 'sub', 'update-index', '--add', '--cacheinfo', f'100644,{oid},a')
    r.write('sub/a', b'dirty\n')
    yield step('commit', '--include', '-qm', 'still empty', '--', 'sub/')


def sparse_clean(r):
    seed(r)
    r.write('inside/track', b'inside\n')
    r.write('outside/track', b'outside\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'directories')
    r.setup('sparse-checkout', 'set', '--cone', '--sparse-index', 'inside')
    r.write('outside/track', b'reappeared tracked file\n')
    r.write('outside/remove', b'not tracked\n')
    yield step('clean', '-fd', '--', 'outside/')
    assert (r.root/'outside/track').exists() and not (r.root/'outside/remove').exists()
    (r.root/'outside/track').unlink()
    r.write('outside/keep', b'unselected\n')
    r.write('inside/track', b'edit\n')
    yield step('restore', '--worktree', '--', 'inside/track')
    r.write('inside/track', b'partial edit\n')
    yield step('commit', '--only', '-qm', 'sparse partial', '--', 'inside/track')
    assert (r.root/'outside/keep').read_bytes() == b'unselected\n'


def sparse_refresh(r):
    seed(r)
    for name in ('inside/track', 'outside/track'):
        r.write(name, b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'directories')
    r.setup('sparse-checkout', 'set', '--cone', '--sparse-index', 'inside')
    for name in ('a', 'inside/track'):
        oid = r.setup('rev-parse', ':'+name).strip().decode()
        r.setup('update-index', '--force-remove', '--', name)
        r.setup('update-index', '--add', '--cacheinfo', f'100644,{oid},{name}')
    yield step('diff', '--stat', '--', 'inside/track')
    yield step('diff-files', '--name-only')
    r.write('inside/track', b'edit\n')
    yield step('commit', '--include', '-qm', 'unmatched', '--', '*.log')


def ignored_add(r):
    seed(r)
    r.write('ignored/tracked', b'base\n')
    r.setup('add', 'ignored/tracked')
    r.setup('commit', '-qm', 'tracked file')
    r.write('.gitignore', b'ignored/\n')
    r.write('ignored/tracked', b'edit\n')
    r.write('ignored/other', b'not staged\n')
    yield step('add', '--', 'ignored/')


def excluded_operand(r):
    # An operand that only an excluded path matches stops a checkout from a
    # tree, and the edit stays. Without a tree it counts as matched.
    seed(r)
    r.write('dir/a', b'base\n')
    r.write('dir/sub/c', b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'directory')
    names = ('dir', ':(exclude)dir/sub', 'dir/sub/c')
    for command in (('checkout', 'HEAD'), ('restore', '--source=HEAD'), ('checkout',)):
        r.write('dir/a', b'longer edit\n')
        yield step(*command, '--', *names)
        yield step('status', '--porcelain')


cases = {
    'scoped.excluded-operand': excluded_operand,
    'scoped.sparse-refresh': sparse_refresh,
    'scoped.ignored-add': ignored_add,
    'scoped.partial-refresh': partial_refresh,
    'scoped.attributes': attributes,
    'scoped.include-submodule': include_submodule,
    'scoped.sparse-clean': sparse_clean,
}
for number, (name, command, path_file) in enumerate((
    ('add', ('add', '-A'), True),
    ('rm', ('rm', '-f', '--cached'), False),
    ('restore', ('restore', '--staged', '--worktree'), True),
    ('checkout', ('checkout',), False),
    ('commit-only', ('commit', '--only', '-qm', 'partial'), True),
    ('commit-include', ('commit', '--include', '-qm', 'partial'), False),
    ('stash', ('stash', 'push', '-qu'), True),
), 41):
    cases['scoped.case-alias-'+name] = case_aliases(command, number, path_file)
