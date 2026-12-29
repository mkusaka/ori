import re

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
    yield step('describe', 'HEAD:a')
    yield step('describe', 'HEAD^:a')
    yield step('tag', 'tagged-file', 'v1:a')
    yield step('describe', 'tagged-file')
    yield step('tag', 'tagged-object', '-amnote', 'v1:a')
    yield step('describe', 'tagged-object')
    r.setup('tag', 'blob', 'HEAD:a')
    yield step('describe', 'blob')
    yield step('describe', 'HEAD^{tree}')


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


def interactive_clean(r):
    seed(r)
    for path in ('bar', 'foo', 'keep.txt', 'dir/drop', 'dir/save.txt'):
        r.write(path, b'untracked\n')
    yield step('clean', '--interactive', data=b'')
    yield step('clean', '-id', data=b'q\n')
    yield step('clean', '-nd', '-e', '*.txt')
    yield step('clean', '-nde*.txt', '--exclude=f?o')
    yield step('clean', '-ind', data=b's\n1-2\n\na\ny\nn\n')
    yield step('clean', '-i', data=b'f\n*.txt\n\nc\n')
    yield step('clean', '-id', '-e', '*.txt', data=b'c\n')
    assert (r.root/'keep.txt').exists() and (r.root/'dir/save.txt').exists()
    assert not (r.root/'dir/drop').exists()


def stash_show(r):
    seed(r)
    r.write('a', b'tracked change\n')
    r.write('0', b'untracked\n')
    r.write('sub/untracked', b'another\n')
    r.setup('stash', 'push', '-u', '-m', 'with untracked')
    yield step('stash', 'list', '-1')
    yield step('stash', 'show', '--include-untracked')
    yield step('stash', 'show', '-u', '-p')
    yield step('stash', 'show', '--only-untracked', '--stat')
    yield step('stash', 'show', '--only-untracked', '--no-include-untracked')
    yield step('stash', 'show', '--src-prefix=foo/', '--dst-prefix=bar/')
    yield step('-c', 'stash.showIncludeUntracked=true', 'stash', 'show', '0', '-p')
    yield step('-c', 'stash.showStat=false', '-c', 'stash.showPatch=true', 'stash', 'show')
    r.setup('stash', 'clear')
    r.write('a', b'staged\n')
    r.setup('add', 'a')
    r.write('a', b'working\n')
    r.setup('stash', 'push')
    yield step('stash', 'list', '--format=%gd', '-p')
    yield step('stash', 'list', '--format=%gd', '-p', '--cc')
    yield step('stash', 'list', '--max-count=1')


def redundant(r):
    seed(r)
    cmd = ('pack-redundant', '--i-still-use-this')
    yield step('pack-redundant')
    yield step(*cmd, '--all')
    blob = r.setup('rev-parse', 'HEAD:a')
    small = r.setup('pack-objects', '.git/objects/pack/pack', data=blob).strip().decode()
    yield step(*cmd, '--all')
    yield step(*cmd, '--all', data=blob)
    large = r.setup('pack-objects', '--all', '.git/objects/pack/pack').strip().decode()
    yield step(*cmd, '--all', '--verbose')
    yield step(*cmd, small, large)
    r.setup('clone', '-qs', '.', '../shared')
    r.setup('-C', '../shared', 'pack-objects', '.git/objects/pack/pack', data=blob)
    yield step('-C', '../shared', *cmd, '--all', '--alt-odb')


def quilt(r):
    seed(r)
    yield step('quiltimport', '-n')
    r.write('stack/series', b'# name and level\nmissing\na.patch -p1\n')
    r.write('stack/a.patch', b'From: Author <author@example.org>\n'
            b'Date: Thu, 7 Apr 2005 22:13:13 +0200\nSubject: [PATCH] [extra] update a\n\n'
            b'body\n\n---\ndiff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1 +1 @@\n-first\n+second\n')
    yield step('quiltimport', '--dry-run', '--patches=stack', '--series', 'stack/series')
    yield step('quiltimport', '--patches', 'stack', '--keep-non-patch')
    yield step('cat-file', 'commit', 'HEAD')


def dirty_filter_branch(r):
    seed(r)
    r.env['FILTER_BRANCH_SQUELCH_WARNING'] = '1'
    r.setup('branch', 'other')
    cmd = ('filter-branch', '--prune-empty', '--', 'other')
    r.write('a', b'edited\n')
    yield step(*cmd)
    r.setup('add', 'a')
    yield step(*cmd)
    # Both layers differ even though the worktree now matches HEAD.
    r.write('a', b'first\n')
    yield step(*cmd)
    yield step('rev-parse', 'HEAD', 'other')


def resolved_filter_branch(r):
    seed(r)
    r.env['FILTER_BRANCH_SQUELCH_WARNING'] = '1'
    r.setup('checkout', '-qb', 'other')
    r.write('a', b'other\n')
    r.setup('commit', '-qam', 'other')
    r.setup('checkout', '-q', 'main')
    r.write('a', b'main\n')
    r.setup('commit', '-qam', 'main')
    assert r.call(r.git, ('merge', '--no-edit', 'other'))[0] == 1
    cmd = ('filter-branch', '--prune-empty', '--', 'other')
    yield step(*cmd)
    r.write('a', b'resolved\n')
    r.setup('commit', '-qam', 'resolved')
    assert r.setup('ls-files', '--resolve-undo')
    yield step('ls-files', '--resolve-undo')
    yield step('ls-files', '-tz', '--abbrev=6', '--resolve-undo', '--', 'a')
    yield step('ls-files', '-s', '--resolve-undo')
    yield step(*cmd)
    yield step('ls-files', '--resolve-undo')


def prune_empty(r):
    seed(r)
    r.env['FILTER_BRANCH_SQUELCH_WARNING'] = '1'
    r.setup('branch', 'side')
    yield step('filter-branch', 'side')
    r.setup('commit', '-qm', 'empty', '--allow-empty')
    r.write('a', b'second\n')
    r.setup('commit', '-qam', 'after')
    yield step('filter-branch', '--prune-empty', '--', 'HEAD')
    yield step('rev-parse', 'HEAD', 'refs/original/refs/heads/main')
    yield step('filter-branch', '-f', '--prune-empty', 'HEAD')


def elapsed_time(r, args, data):
    # The position and ETA are sampled together. A slower run can repeat
    # the last sample on later commits. Compare every oid, total and result.
    sample = rb'\((\d+)/(\d+)\) \(\d+ seconds passed, remaining \d+ predicted\)'
    readings = re.findall(sample, data)
    previous = 0
    for position, (count, total) in enumerate(readings, 1):
        assert max(previous, 1) <= int(count) <= position
        assert int(total) == len(readings)
        previous = int(count)
    return re.sub(sample, rb'(sample/\2) (elapsed)', data)


prune_empty.observe = elapsed_time
resolved_filter_branch.observe = elapsed_time


cases = {'ordinary.resolved-filter-branch': resolved_filter_branch,
         'ordinary.dirty-filter-branch': dirty_filter_branch,
         'ordinary.filter-branch': prune_empty,
         'ordinary.quilt': quilt, 'ordinary.pack-redundant': redundant,
         'ordinary.stash-show': stash_show, 'ordinary.clean': interactive_clean,
         'ordinary.clone-reference': clone_reference, 'ordinary.reset-unborn': unborn,
         'ordinary.reset-pick': operation('cherry-pick', False),
         'ordinary.reset-revert': operation('revert', False),
         'ordinary.reset-sequence': operation('cherry-pick', True),
         'ordinary.attached-tag': attached_tag, 'ordinary.directory': directory_listing,
         'ordinary.describe': describe_options}
