import os

from . import seed, step


def history_tree_entries(r):
    seed(r)
    r.write('dir/file', b'one\n')
    r.setup('add', 'dir/file')
    r.setup('commit', '-qm', 'add directory')
    yield step('log', '-1', '-t')
    yield step('log', '-1', '-t', '--name-status')
    yield step('log', '-1', '-t', '--stat')
    yield step('show', '-t', '--name-status', 'HEAD')
    yield step('log', '-1', '-p', 'HEAD', 'a')
    yield step('log', '-1', '-p', '--full-diff', 'HEAD', 'a')
    yield step('show', 'HEAD', 'dir/file')
    yield step('log', '--name-only', '-s', '--format=%h', 'HEAD')
    yield step('log', '--follow', '--boundary', '-1', '-p', '--oneline', '--', 'dir/file')
    yield step('log', '-g', '--expand-tabs=4', '-m', '-1', 'HEAD')
    yield step('diff-index', '--check', '--patch-with-stat', '--summary', 'HEAD^')
    yield step('merge-tree', '--write-tree', '--quiet', 'HEAD^', 'HEAD')
    for name in ('HEAD', 'HEAD^{tree}', 'HEAD:dir/file'):
        yield step('show', '--children', name)
        yield step('show', '--walk-reflogs', name)
    yield step('show', '--walk-reflogs', 'HEAD', 'HEAD:dir/file')
    r.write('dir/sub/deep.md', b'no match\n')
    r.setup('add', 'dir/sub')
    r.setup('commit', '-qm', 'nested markdown')
    r.write('dir/shallow.md', b'match\n')
    r.write('context.txt', b'Start\n match\n\x0c\nNext\n')
    r.setup('add', 'dir/shallow.md', 'context.txt')
    r.setup('commit', '-qm', 'shallow markdown')
    yield step('grep', '-W', '-F', 'match', '--', 'context.txt')
    r.setup('rm', 'context.txt')
    yield step('ls-files', '--with-tree=HEAD', '--', 'context.txt')
    yield step('ls-files', '--with-tree=HEAD', '-d', '--', 'context.txt')
    yield step('log', '-n2', '--graph', '--oneline', '--', ':(top,glob)*/*.md')
    yield step('log', '-n2', '--graph', '--log-size', '--oneline')
    yield step('rev-list', '-2', '--graph', '--header', 'HEAD', '--', 'dir/file')
    yield step('rev-list', '-2', '--graph', '--format=%h', 'HEAD')
    yield step('log', '-n2', '--graph', '--oneline', '--', ':(top,glob)**/*.md')
    yield step('rev-list', '--objects', 'HEAD', '--', 'dir/sub', 'dir/shallow.md')
    yield step('rev-list', '--objects', '--filter=blob:none', 'HEAD', '--', 'dir')


def history_sides(r):
    seed(r)
    for flag in ('--left-only', '--right-only', '--cherry', '--cherry-mark', '--cherry-pick'):
        yield step('log', '--oneline', flag, 'HEAD', '--', 'a')


def revision_dates(r):
    seed(r)
    yield step('rev-list', '--date=relative-local', '--count', 'HEAD')
    yield step('rev-list', '--date=invalid', 'HEAD')
    yield step('rev-list', '--disk-usage=human', '--date=short', '--abbrev-commit', 'HEAD')
    yield step('rev-list', '--count', '--disk-usage', '-n1', 'HEAD')
    yield step('rev-list', '--count', '--disk-usage', '--objects', 'HEAD')
    yield step('rev-list', '--count', '--disk-usage', '--children', 'HEAD')
    r.setup('tag', 'boundary', 'HEAD')
    r.write('a', b'second\n')
    r.setup('commit', '-qam', 'second')
    r.write('a', b'third\n')
    r.setup('commit', '-qam', 'third')
    yield step('rev-list', '--simplify-by-decoration', 'HEAD')
    yield step('rev-list', '-2', '--format=%(describe:tags,abbrev=4)', 'HEAD')
    yield step('name-rev', 'HEAD^!', 'HEAD')
    yield step('rev-list', '--bisect', '-n1', '--timestamp', 'HEAD')
    yield step('rev-list', '--bisect', '-n3', '--count', 'HEAD')
    yield step('rev-list', '--bisect', '-n0', '--count', 'HEAD')
    yield step('rev-list', '--bisect', '--format=%s', 'HEAD^..HEAD')
    yield step('rev-list', '-2', '--pretty=email', 'HEAD')
    yield step('rev-list', '-2', '--pretty=mboxrd', 'HEAD')
    yield step('rev-list', '--max-count=1', '--use-bitmap-index', '--grep=first', 'HEAD')
    yield step('rev-list', '-F', '--all-match', '--invert-grep', 'HEAD')


def blame_source_number(r):
    seed(r)
    r.write('a', b'added\nfirst\n')
    r.setup('commit', '-qam', 'prepend')
    yield step('blame', '-n', '--', 'a')
    yield step('blame', '--show-number', '-s', '--', 'a')
    yield step('blame', '--score-debug', '--', 'a')
    yield step('blame', '--incremental', '--show-stats', '--', 'a')
    yield step('blame', '--show-stats', 'HEAD', '--', 'a')
    yield step('blame', '--show-stats', 'HEAD..HEAD', '--', 'a')


def patch_diff_options(r):
    seed(r)
    r.write('a', b'first\n# comment\n')
    r.write('dir/two', b'second\n')
    r.setup('add', 'a', 'dir/two')
    r.setup('commit', '-qm', 'second')
    for flag in ('-I^#', '--patch-with-stat', '--dirstat=files,cumulative', '--word-diff=plain', '--color-moved',
                 '--color=always', '--color-words=.', '--word-diff-regex=[a-z]+',
                 '--ws-error-highlight=all', '--submodule=log'):
        yield step('format-patch', '--stdout', flag, '-1', 'HEAD')
    yield step('format-patch', '--stdout', '--word-diff=plain', '-1', 'HEAD^1^@')
    yield step('format-patch', '--stdout', 'HEAD^..HEAD', '--', 'dir/missing*')
    for flag in ('-R', '-z', '--exit-code', '--ita-invisible-in-index', '--patch-with-raw'):
        yield step('format-patch', '--stdout', flag, '-1', 'HEAD')
    r.write('dir/two', b'changed\n')
    r.setup('commit', '-qam', 'change subdirectory')
    yield step('log', '-1', '--dirstat', '-I^$')
    yield step('log', '-1', '--dirstat=lines', '-I^$')
    yield step('format-patch', '--stdout', '-z', '--inline=bnd', '-2', 'HEAD')
    yield step('range-diff', '--creation-factor=999', '--max-memory=1g', '-w', 'HEAD^^..HEAD^', 'HEAD^..HEAD')


def batch_revision_sets(r):
    seed(r)
    yield step('cat-file', '--batch-check', data=b'HEAD^@\nHEAD^-\nHEAD^!:a\nHEAD:a\n')
    yield step('cat-file', '-t', '--allow-unknown-type', 'HEAD:a')
    yield step('cat-file', '--allow-unknown-type', '-p', 'HEAD:a')


def batch_check_textconv(r):
    seed(r)
    yield step('cat-file', '--batch-check=%(objecttype) %(rest)', '--textconv', '--filter=blob:none',
               data=b'HEAD some path\nHEAD:a some path\nmissing\n')


def merge_strategy(r):
    seed(r)
    r.write('a', b' first\nkeep\n')
    r.setup('commit', '-qam', 'indent')
    ours = r.setup('rev-parse', 'HEAD').strip().decode()
    r.setup('checkout', '-q', '--detach', 'HEAD^')
    r.write('a', b'changed\nkeep\n')
    r.setup('commit', '-qam', 'replace')
    for flag in ('ignore-space-change', 'histogram', 'find-renames=30'):
        yield step('merge-tree', '--write-tree', '-X', flag, ours, 'HEAD')
    r.setup('tag', '-am', 'ours', 'ours', ours)
    yield step('merge-tree', '--write-tree', '--merge-base=HEAD^', '-X', 'find-renames=30', 'ours', 'HEAD')


def modified_boundaries(r):
    seed(r)
    r.write('dir/sub/file.test', b'same\n')
    r.setup('add', 'dir')
    r.setup('commit', '-qm', 'directory')
    r.write('a', b'second\n')
    r.setup('commit', '-qam', 'second')
    r.write('a', b'third\n')
    r.setup('commit', '-qam', 'third')
    yield step('last-modified', 'HEAD..HEAD^')
    yield step('last-modified', 'HEAD^-', '--', 'a')
    yield step('last-modified', 'HEAD^!', '--', 'a')
    yield step('last-modified', 'HEAD^@', '--', 'a')
    yield step('last-modified', '--max-depth=1', '.')
    yield step('last-modified', '-t', 'dir/sub/')
    yield step('last-modified', '-rt', '--', '*.test')
    yield step('last-modified', '-r', '--', ':(exclude)a')
    yield step('last-modified', '--max-depth=0', '--', ':(icase)DIR/SUB/FILE.TEST')


def branch_names(r):
    seed(r)
    r.setup('switch', '-qc', 'side')
    r.write('b', b'side\n')
    r.setup('add', 'b')
    r.setup('commit', '-qm', 'side')
    r.setup('switch', '-qc', 'mainline', 'HEAD^')
    r.write('a', b'mainline\n')
    r.setup('commit', '-qam', 'mainline')
    r.setup('merge', '-qm', 'merge', 'side')
    yield step('show-branch', '--more=2', 'HEAD')
    yield step('show-branch', 'HEAD', 'HEAD^^')
    yield step('show-branch', '--no-name', 'HEAD', 'HEAD')
    yield step('show', '--children', 'HEAD^', '--', 'missing')
    yield step('show', '--diff-merges=first-parent', '--show-linear-break', 'HEAD^^', 'HEAD^@')
    yield step('show', '-m', '-I^$', '--dirstat=lines,0', '--format=%s %b', 'HEAD')
    yield step('show', '-m', '--line-prefix=> ', '--numstat', 'HEAD')
    yield step('rev-list', '--objects-edge', '--until=2000-01-01', 'HEAD^^..HEAD', '--', 'a')
    yield step('log', '-1', '--boundary', '--reverse', 'HEAD')
    yield step('log', '-1', '--boundary', '--date-order', 'HEAD')
    yield step('log', '-2', '-z', '--graph', 'HEAD')
    yield step('log', '--show-pulls', 'HEAD', '--', 'b')
    yield step('log', '--show-linear-break=break', '--follow', '--', 'a')
    yield step('log', '-1', '--skip=1', '--diff-filter=A')
    yield step('show', '-m', '--oneline', '--pretty=reference', 'HEAD')
    yield step('show', '-m', '--pretty=email', 'HEAD')
    yield step('log', '-n3', '--cc', '--follow', '--', 'a')
    yield step('log', '-n1', '--graph', '--follow', '--', 'a')
    r.write('a', b'after merge\n')
    r.setup('commit', '-qam', 'after merge')
    yield step('log', '-n1', '--full-diff', '--diff-merges=first-parent')
    yield step('log', '-n1', '--full-diff', '--diff-merges=first-parent', 'HEAD^', '--', 'b')
    yield step('log', '-n2', '--graph', '--', ':(glob)*')
    yield step('log', '-n2', '--graph', '--', ':(glob)a')
    yield step('log', '-n3', '--children', '--oneline')
    yield step('log', '-n3', '--children', '--abbrev-commit', '--', 'a')
    yield step('log', '-n2', '--children', '--numstat', '-m')
    yield step('log', '-n1', '--no-walk', '--graph', 'HEAD^...HEAD')
    yield step('log', '--graph', '--no-walk', 'HEAD')
    yield step('log', '-n2', '--graph', '--right-only', 'HEAD')
    yield step('log', '-n1', '--boundary', '--', 'a')
    yield step('log', '-n2', '--boundary', '--', 'a')
    yield step('log', '--follow', '--check', '-3', '--format=%h', '--', 'a')
    r.setup('mv', 'a', 'c')
    r.setup('commit', '-qm', 'rename')
    r.write('b', b'new side\n')
    r.setup('commit', '-qam', 'unrelated change')
    yield step('log', '-n1', '--diff-filter=R', '--graph')
    yield step('log', '-n1', '--follow', '--diff-filter=R', '--graph', '--', 'c')
    yield step('log', '--simplify-by-decoration', '--follow', '--right-only', '--', 'c')


def log_sizes(r):
    seed(r)
    for fmt in ('medium', 'oneline', 'reference', 'raw', 'email', 'format:%h %s', 'tformat:', 'tformat:%H'):
        yield step('log', '-1', '--log-size', f'--pretty={fmt}')
        yield step('show', '--log-size', f'--pretty={fmt}', 'HEAD')
    yield step('log', '-1', '--color-words', '--format=%<(12,trunc) %h %<(20) %C(auto) %GG')
    yield step('log', '-1', '--pretty=format:%ai %<(12,trunc) %w(40,2,4)')
    yield step('log', '-1', '--pretty=format:%>(15,ltrunc) %w(40,2,4) %S')
    yield step('log', '--walk-reflogs', '-1', '--diff-algorithm=histogram', '--compact-summary', 'HEAD')


def log_diff_status(r):
    seed(r)
    r.write('a', b'first\ntrailing \n')
    r.setup('commit', '-qam', 'trailing space')
    for command in ('log', 'show'):
        for flags in (('--exit-code',), ('--exit-code', '-s'), ('--check',), ('--check', '--exit-code')):
            yield step(command, '-1', *flags, 'HEAD')
    yield step('show', '--exit-code', 'HEAD', 'HEAD^')
    r.setup('commit', '--allow-empty', '-qm', 'empty')
    yield step('log', '-1', '--exit-code', 'HEAD')
    yield step('show', '--exit-code', 'HEAD')
    yield step('log', '-2', '--reverse', '--exit-code', 'HEAD')


def patch_blob_replacements(r):
    seed(r)
    shared = b'alpha\nbravo\ncharlie\ndelta\necho\nfoxtrot\ngolf\nhotel\n'
    r.write('a', b'old marker\n' + b'unrelated contents\n' * 8)
    r.setup('commit', '-qam', 'old blob')
    original = r.setup('rev-parse', 'HEAD:a').strip().decode()
    replacement = r.setup('hash-object', '-w', '--stdin', data=b'replacement marker\n' + shared).strip().decode()
    r.setup('mv', 'a', 'b')
    r.write('b', b'new marker\n' + shared)
    r.setup('commit', '-qam', 'rename blob')
    r.setup('replace', original, replacement)
    for args in (
        ('log', '-1', '-p'), ('show', '-1'), ('diff', '-M', 'HEAD^', 'HEAD'),
        ('diff-tree', '-M', '-p', 'HEAD'), ('format-patch', '--stdout', '-1', 'HEAD'),
        ('log', '-1', '--stat'), ('range-diff', 'HEAD^^..HEAD^', 'HEAD^^..HEAD'),
        ('log', '-1', '-p', '-Sreplacement marker'), ('log', '-1', '-p', '-Greplacement marker'),
        ('--no-replace-objects', 'diff', 'HEAD^', 'HEAD'),
        ('-c', 'core.useReplaceRefs=false', 'diff', 'HEAD^', 'HEAD'),
    ):
        yield step(*args)


def nested_diff_attributes(r):
    seed(r)
    r.write('dir/blob', b'older text\n')
    r.setup('add', 'dir/blob')
    r.setup('commit', '-qm', 'old')
    r.write('dir/.gitattributes', b'blob binary\n')
    r.write('dir/blob', b'newer text\n')
    r.setup('add', 'dir')
    r.setup('commit', '-qm', 'new')
    for flags in (('--stat',), ('--numstat',), ('-p',)):
        yield step('diff', *flags, 'HEAD^', 'HEAD')
    (r.cwd / 'dir' / '.gitattributes').unlink()
    yield step('diff', '--stat', 'HEAD^..HEAD')


def tag_many_merged(r):
    seed(r)
    for i in range(20):
        r.setup('tag', f'older-{i}')
    r.setup('commit', '--allow-empty', '-qm', 'newer')
    r.setup('tag', 'zz-newer')
    for flag in ('--merged', '--no-merged'):
        yield step('tag', flag, 'HEAD^')


def word_boundary_grep(r):
    seed(r)
    r.write('a', b'if @if@ bifb\n_ifi\n')
    for mode in ('-G', '-E'):
        yield step('grep', mode, '-no', r'\bif\b')
        yield step('grep', mode, '-n', r'\Bif\B')


def shortlog_query(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'fix one')
    r.setup('commit', '--allow-empty', '-qm', 'unrelated')
    yield step('shortlog', '--max-count=1', '-F', '--grep=fix', 'HEAD')
    yield step('shortlog', '--cherry-pick', '--max-count=1', 'HEAD')
    for flag in ('--cherry', '--cherry-mark', '--left-only', '--right-only', '--left-right', '--simplify-by-decoration'):
        yield step('shortlog', flag, 'HEAD')
    r.write('.gitattributes', b'a visible\n')
    yield step('shortlog', '--summary', 'HEAD', '--', ':(attr:visible)')
    yield step('shortlog', '--bisect', '--summary', 'HEAD', '--', ':(attr:visible)')
    yield step('log', '-p', 'HEAD', '--', ':(attr:visible)')
    yield step('show', '-p', 'HEAD', '--', ':(attr:visible)')
    yield step('format-patch', '--stdout', '-1', 'HEAD', '--', ':(attr:visible)')
    yield step('last-modified', '-rt', 'HEAD', '--', ':(attr:visible)')
    yield step('shortlog', '--summary', '--boundary', 'HEAD^..HEAD')
    yield step('rev-list', '--missing=print', 'HEAD', '--', ':(attr:visible)')
    yield step('diff-tree', '-r', 'HEAD', '--', ':(attr:visible)')


def files_deduplicate(r):
    seed(r)
    (r.cwd / 'a').unlink()
    yield step('ls-files', '--deduplicate', '-cdm')
    yield step('ls-files', '--deduplicate', '-dm')
    yield step('ls-files', '--deduplicate', '-tcdm')
    yield step('ls-files', '--deduplicate', '--no-deduplicate', '-cdm')


def killed_paths(r):
    seed(r)
    r.write('dir/file', b'tracked\n')
    r.setup('add', 'dir/file')
    (r.cwd / 'a').unlink()
    r.write('a/child', b'untracked\n')
    (r.cwd / 'dir/file').unlink()
    (r.cwd / 'dir').rmdir()
    r.write('dir', b'obstruction\n')
    r.write('unrelated', b'untracked\n')
    yield step('ls-files', '-k')
    yield step('ls-files', '-okt')
    yield step('ls-files', '-kz', '--', 'a')
    yield step('ls-files', '-k', '--exclude=a/')


def batch_pack_recency(r):
    seed(r)
    common, older, newer = [r.setup('hash-object', '-w', '--stdin', data=data).strip()
                            for data in (b'compressible\n' * 256, b'older\n', b'newer\n')]
    for i, (marker, level) in enumerate(((older, '0'), (newer, '9'))):
        pack = r.setup('pack-objects', '--stdout', f'--compression={level}', '--window=0', '--no-reuse-object',
                       data=b'\n'.join((common, marker, b'')))
        packed = r.setup('index-pack', '--stdin', data=pack).split()[-1].decode()
        stamp = 1_000_000 + i
        os.utime(r.cwd / '.git' / 'objects' / 'pack' / f'pack-{packed}.pack', (stamp, stamp))
    for raw in (common, older, newer):
        oid = raw.decode()
        (r.cwd / '.git' / 'objects' / oid[:2] / oid[2:]).unlink()
    yield step('cat-file', '--batch-check=%(objectname) %(objectsize:disk) %(deltabase)',
               data=b'\n'.join((common, older, common, newer, common, b'')))
    objects = r.cwd / '.git' / 'objects'
    alternate = objects.parent / 'alternate-odb' / 'pack'
    alternate.mkdir(parents=True)
    for file in (objects / 'pack').glob(f'pack-{packed}.*'):
        file.rename(alternate / file.name)
    (objects / 'info' / 'alternates').write_bytes(b'../alternate-odb\n')
    yield step('cat-file', '--batch-check=%(objectname) %(objectsize:disk)',
               data=b'\n'.join((common, newer, common, b'')))


def root_reads_and_usage(r):
    seed(r)
    r.write('.gitattributes', b'* text\n')
    r.write('sub/.gitattributes', b'* -text\n')
    yield step('check-attr', 'text', '--', 'sub/a', '.', './')
    yield step('check-attr', '--cached', '-a', '--', '.')
    yield step('rev-parse', '--abbrev-ref', '-q', 'HEAD', 'missing@{upstream}')
    yield step('shortlog', '--committer=e', 'HEAD')


def batch_tracking_error(r):
    seed(r)
    r.setup('checkout', '-q', '--detach')
    yield step('cat-file', '--batch-check', data=b'HEAD:a\n@{u}:a\nHEAD:a\n')


cases = {
    'look.root-reads-and-usage': root_reads_and_usage,
    'grep.word-boundary-escapes': word_boundary_grep,
    'shortlog.revision-message-query': shortlog_query,
    'look.files-deduplicate': files_deduplicate,
    'look.killed-paths': killed_paths,
    'look.batch-pack-recency': batch_pack_recency,
    'look.batch-tracking-error': batch_tracking_error,
    'look.patch-blob-replacements': patch_blob_replacements,
    'look.nested-diff-attributes': nested_diff_attributes,
    'look.tag-many-merged': tag_many_merged,
    'log.diff-status': log_diff_status,
    'log.message-sizes': log_sizes,
    'look.last-modified-boundaries': modified_boundaries,
    'look.show-branch-merge-names': branch_names,
    'look.batch-revision-sets': batch_revision_sets,
    'look.batch-check-textconv': batch_check_textconv,
    'look.merge-strategy': merge_strategy,
    'log.tree-entries': history_tree_entries,
    'log.single-sided-ancestry': history_sides,
    'rev-list.date-without-pretty': revision_dates,
    'blame.source-number': blame_source_number,
    'patches.extra-diff-options': patch_diff_options,
}
