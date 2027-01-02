import os

from . import seed, step


def diff_operands(r):
    seed(r)
    for args in [('--cached', 'HEAD', 'HEAD'), ('--cached', 'HEAD:a'), ('--merge-base', 'HEAD:a'),
                 ('HEAD:a', 'HEAD:a', '--', 'a'), ('HEAD', 'HEAD:a')]:
        yield step('diff', *args)


def diff_right_parent_suffix(r):
    seed(r)
    r.write('a', b'second\n')
    r.setup('commit', '-qam', 'second')
    r.write('a', b'third\n')
    r.setup('commit', '-qam', 'third')
    yield step('diff', 'HEAD', 'HEAD^!')
    yield step('diff', 'HEAD', 'HEAD^^!')
    yield step('diff-tree', 'HEAD', 'HEAD^!')


def symmetric_mail(r):
    seed(r)
    r.setup('branch', 'left')
    r.write('a', b'right\n')
    r.setup('commit', '-qam', 'right')
    r.setup('switch', '-q', 'left')
    r.write('a', b'left\n')
    r.setup('commit', '-qam', 'left')
    yield step('format-patch', '--stdout', 'left...main')
    yield step('format-patch', '--stdout', 'main...left')
    yield step('format-patch', '--stdout', 'HEAD...HEAD')


def blame_path_first(r):
    seed(r)
    r.write('dir/child', b'child\n')
    yield step('-C', 'dir', 'blame', '--porcelain', '../a', 'HEAD')
    yield step('-C', 'dir', 'blame', '--porcelain', '--', '../a', 'HEAD')


def diff_blob_types(r):
    seed(r)
    os.symlink('a', r.root / 'link')
    r.setup('add', 'link')
    r.setup('commit', '-qm', 'link')
    yield step('diff', 'HEAD:link', 'HEAD:a')


def diff_word_regex(r):
    seed(r)
    r.write('a', b'first\n  {"new": 2}\n')
    yield step('diff', '--word-diff-regex=[a-z]+', '--color-words')


def diff_intent(r):
    seed(r)
    r.write('new', b'added\n')
    r.setup('add', '-N', 'new')
    for flag in ['--ita-visible-in-index', '--ita-invisible-in-index']:
        yield step('diff', '--cached', '--raw', flag)
        yield step('diff-index', '--cached', '--raw', flag, 'HEAD')
        yield step('diff-files', '--raw', flag)


def diff_raw_null(r):
    seed(r)
    oid = r.setup('rev-parse', 'HEAD:a').strip().decode()
    # Abbreviation consults the loose name, not its contents.
    fake = '.git/objects/00/0001' + '0' * (len(oid) - 6)
    r.write(fake, b'')
    r.write('a', b'changed\n')
    yield step('diff', '--raw', '--abbrev=4', 'HEAD:a', '--', 'a')
    (r.root / fake).unlink()


def diff_tree_stream(r):
    seed(r)
    r.setup('rm', 'a')
    r.setup('commit', '-qm', 'delete')
    yield step('diff-tree', '--always', '-D', 'HEAD')
    yield step('diff-tree', '--always', '--submodule=log', 'HEAD')
    yield step('diff-tree', '--combined-all-paths', '-m', 'HEAD')
    yield step('diff-tree', '--ita-invisible-in-index', 'HEAD')


def log_order(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'second')
    yield step('log', '--oneline', '--reverse', '--reverse')
    yield step('log', '--graph', '--children')
    yield step('log', '--full-diff', '--follow', '--', 'a')
    yield step('log', '--graph', '-1', '--', ':(glob)*')


def log_output(r):
    seed(r)
    r.write('old.out', b'old data\n')
    yield step('log', '--date', 'iso', '-u', '--output', 'old.out', 'HEAD')
    yield step('show', '--output=blob.out', 'HEAD:a')
    yield step('log', '--reverse', '--output=reverse.out', 'HEAD')


def last_modified_gitlink(r):
    seed(r)
    oid = r.setup('rev-parse', 'HEAD').strip().decode()
    r.setup('update-index', '--add', '--cacheinfo', f'160000,{oid},sub')
    r.setup('commit', '-qm', 'gitlink')
    yield step('last-modified', '^HEAD')
    yield step('last-modified', 'HEAD', '--', ':(icase)SUB/')
    yield step('last-modified', 'HEAD', '--', 'sub/child')


def revision_paths(r):
    seed(r)
    yield step('rev-parse', 'HEAD^2...HEAD')
    yield step('rev-parse', '--flags', 'HEAD..HEAD^-')
    yield step('rev-parse', 'HEAD', 'missing@{upstream}')
    yield step('rev-parse', 'a', '--tags=v*')


def list_formats(r):
    seed(r)
    for flag in ['--stage', '--others', '--killed', '--eol', '--deduplicate', '-u', '-f']:
        yield step('ls-files', '--format=%(path)', flag)
    yield step('ls-files', '--format=%(path)', '-i', '--eol')
    yield step('ls-files', '-i', '--deduplicate')
    yield step('ls-files', '--format=%(objectname:short)', '-u')
    yield step('ls-tree', '--name-only', '--name-status', 'HEAD')
    yield step('ls-tree', '--format=%(path)', '-l', 'HEAD')
    r.write('dir/child', b'child\n')
    r.setup('add', 'dir/child')
    r.setup('commit', '-qm', 'directory')
    yield step('-C', 'dir', 'ls-tree', 'HEAD', '--', '..')


def batch_lookup(r):
    seed(r)
    yield step('cat-file', '--batch', '--follow-symlinks', data=b':/first\n')
    yield step('cat-file', '--batch', '--textconv', data=b'HEAD:a a\nHEAD:a\n')
    for mode in ('-e', '-p', '-s', '-t'):
        yield step('cat-file', mode, mode, mode, 'HEAD:a')


def blame_parents(r):
    seed(r)
    r.write('a', b'first\nsecond\nthird\n')
    r.setup('commit', '-qam', 'second')
    for suffix in ['^@', '^!', '^-']:
        yield step('blame', '--incremental', 'HEAD' + suffix, '--', 'a')
    yield step('blame', '--line-porcelain', '--porcelain', '--', 'a')
    yield step('blame', '--incremental', '--line-porcelain', '--', 'a')


def grep_context(r):
    seed(r)
    r.write('a', b'one\n  body\n\nsecond\nthird hit\n  body\n\nfourth\n  hit hit\n')
    yield step('grep', '-p', '-W', '-n', 'hit', '--', 'a')
    for threads in ['--threads=1', '--threads=2']:
        yield step('grep', threads, '-o', '-C1', '-n', 'hit', '--', 'a')


def merge_tree_bad_head(r):
    seed(r)
    yield step('merge-tree', '--write-tree', 'HEAD', 'HEAD^2')


def history_limits(r):
    seed(r)
    r.write('a', b'changed\n')
    r.setup('commit', '-qam', 'second')
    yield step('shortlog', '--no-walk', 'HEAD')
    yield step('last-modified', 'HEAD^...HEAD')
    yield step('show-branch', '--more=-1')
    yield step('merge-base', '--octopus', '--independent')
    yield step('merge-base', '--fork-point', 'missing')


cases = {
    'diff.operands': diff_operands,
    'diff.right-parent-suffix': diff_right_parent_suffix,
    'mail.symmetric-range': symmetric_mail,
    'blame.path-first': blame_path_first,
    'diff.word-regex': diff_word_regex,
    'diff.blob-types': diff_blob_types,
    'diff.intent-options': diff_intent,
    'diff.raw-null': diff_raw_null,
    'diff-tree.stream-options': diff_tree_stream,
    'log.walk-options': log_order,
    'log.output-file': log_output,
    'look.last-modified-gitlink-paths': last_modified_gitlink,
    'look.revision-paths': revision_paths,
    'look.list-formats': list_formats,
    'look.batch-lookup': batch_lookup,
    'blame.parent-suffixes': blame_parents,
    'grep.function-and-matches': grep_context,
    'look.history-limits': history_limits,
    'look.merge-tree-bad-head': merge_tree_bad_head,
}
