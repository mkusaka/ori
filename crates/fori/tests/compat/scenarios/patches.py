"""Object plumbing and interchange of patches, mail and archives."""

from . import step


def hashing(r):
    r.write('a', b'plain\n')
    r.write('odd name', b'x\x00y')
    r.write('.gitattributes', b'*.txt text\n')
    r.write('input.txt', b'one\r\ntwo\r\n')
    yield step('hash-object', '--stdin', data=b'a\x00b')
    yield step('hash-object', '-w', '--stdin', 'a', data=b'first\n')
    yield step('hash-object', '--stdin-paths', data=b'a\n"odd\\040name"\n')
    yield step('hash-object', '-w', 'input.txt')
    yield step('hash-object', '--no-filters', 'input.txt')
    yield step('hash-object', '--literally', '-t', 'tree', '--stdin', data=b'raw')
    yield step('hash-object', '-w', '-t', 'tree', '--stdin', data=b'raw')


def trees(r):
    blob = r.setup('hash-object', '-w', '--stdin', data=b'blob').strip()
    tree = r.setup('mktree').strip()
    file = b'100644 blob ' + blob + b'\t'
    sub = b'040000 tree ' + tree + b'\td\n'
    yield step('mktree', data=sub + file + b'd.\n' + file + b'"odd\\tname"\n')
    yield step('mktree', '--batch', '-z', data=file + b'one\ntwo\0\0\0' + file + b'last')
    yield step('mktree', '--missing', data=b'100755 blob ' + b'1' * len(blob) + b'\tmissing\n')
    yield step('mktree', data=file + b'a/b\n')
    yield step('mktree', '--missing', data=b'040000 tree ' + blob + b'\twrong\n')


def unpack(r):
    ids = [r.setup('hash-object', '-w', '--stdin', data=b'shared line\n' * 500 + suffix)
           for suffix in (b'first', b'second', b'third')]
    pack = r.setup('pack-objects', '--stdout', '--delta-base-offset', data=b''.join(ids))
    r.setup('prune', '--expire=now')
    yield step('unpack-objects', '-n', data=pack)
    yield step('unpack-objects', '-q', '--strict', data=pack + b'trailing data')
    yield step('cat-file', '--batch-check', data=b''.join(ids))
    yield step('unpack-objects', '--pack_header=2,3', data=pack[12:])
    yield step('unpack-objects', '-n', data=pack[:-1])


def descriptions(r):
    r.write('a', b'first\n')
    r.setup('add', 'a')
    r.setup('commit', '-qm', 'first')
    yield step('describe', '--always')
    r.setup('tag', '-a', 'release-1', '-m', 'release')
    yield step('describe', '--long')
    r.write('a', b'second\n')
    r.setup('commit', '-qam', 'second')
    r.setup('tag', 'light')
    yield step('describe', '--tags', '--exact-match')
    yield step('describe', '--abbrev=0')
    r.write('a', b'third\n')
    r.setup('commit', '-qam', 'third')
    r.setup('repack', '-ad')
    yield step('describe', '--tags', '--abbrev=10')
    yield step('describe', '--all', 'HEAD')
    yield step('describe', '--match', 'release-*', '--first-parent', 'HEAD', 'HEAD~1')
    yield step('describe', '--tags', '--exclude=light')


def cherry(r):
    r.write('f', b'base\n')
    r.setup('add', 'f')
    r.setup('commit', '-qm', 'base')
    r.setup('branch', 'topic')
    r.write('f', b'base\nnew line\n')
    r.setup('commit', '-qam', 'picked')
    r.write('bin', b'data\0binary')
    r.setup('add', 'bin')
    r.setup('commit', '-qm', 'binary')
    r.setup('branch', 'up')
    r.setup('checkout', '-q', 'topic')
    r.write('f', b'base\nnew  line\n')
    r.setup('commit', '-qam', 'same except whitespace')
    r.write('bin', b'data\0binary')
    r.setup('add', 'bin')
    r.setup('commit', '-qm', 'equivalent binary')
    r.write('f', b'base\nchanged\n')
    r.setup('commit', '-qam', 'not picked')
    yield step('cherry', 'up')
    yield step('cherry', '-v', '--abbrev=9', 'up', 'topic')
    yield step('cherry', '-v', 'up', 'topic', 'topic~2')
    yield step('cherry', 'HEAD', 'HEAD')


def identities(r):
    r.write('.mailmap', b'Real Name <canonical@example.org> <a@example.org>\n')
    yield step('check-mailmap', 'Alias <a@example.org>', 'a@example.org', 'unknown')
    yield step('check-mailmap', '--stdin', data=b'Other <a@example.org>\n<other@example.org>\n')
    for author, title in [('Alias <a@example.org>', 'first'), ('Other <c@example.org>', 'second'),
                          ('Another <a@example.org>', '[PATCH v2] third')]:
        r.setup('commit', '--allow-empty', '--author', author, '-qm', title)
    for opts in [(), ('-sne',), ('-sc',), ('--group=author', '--group=committer', '-sn'),
                 ('--format=%h %s', '-e')]:
        yield step('shortlog', *opts, 'HEAD')
    yield step('shortlog', '-nse', data=r.setup('log'))


def trailers(r):
    msg = (b'Subject\n\nBody\n\nReviewed-by: Person\n  continued\nKey: one\n'
           b'Empty:\nKey: two\n\n---\ndiff --git a/a b/a\n')
    for opts in [('--parse',), ('--only-trailers',), ('--unfold', '--trim-empty'),
                 ('--trailer', 'Key=two'), ('--if-exists=replace', '--trailer', 'Key=three'),
                 ('--where', 'before', '--trailer', 'Key=first'),
                 ('--where=start', '--trailer', 'Acked-by: A', '--where=end', '--trailer', 'Update=ok')]:
        yield step('interpret-trailers', *opts, data=msg)
    yield step('interpret-trailers', '--trailer', 'Reviewed-by=R', data=b'Subject')
    yield step('interpret-trailers', '--parse', data=b'Subject\n\nnot: trailer\nplain\n')
    yield step('-c', 'trailer.r.key=Reviewed-by: ', 'interpret-trailers', '--trailer', 'r=R', data=b'Subject\n')


def patch_ids(r):
    r.write('a', b'one\ntwo\nthree\n')
    r.write('b', b'binary\0file')
    r.write('z', b'no newline')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'root')
    r.write('a', b'one\ntwo words \t\nthree\n')
    r.write('b', b'binary\0files')
    r.write('z', b'now with newline\n')
    r.setup('commit', '-qam', 'second')
    log = r.setup('log', '--binary', '--full-index', '-p', '--root')
    for option in ['--stable', '--unstable', '--verbatim']:
        yield step('patch-id', option, data=log)
    yield step('patch-id', data=r.setup('format-patch', '--stdout', '--root'))
    yield step('-c', 'patchid.stable=true', 'patch-id', data=r.setup('diff', 'HEAD~', 'HEAD'))


def names(r):
    r.write('f', b'one')
    r.setup('add', 'f')
    r.setup('commit', '-qm', 'root')
    r.setup('tag', '-a', 'v1', '-m', 'one')
    r.write('f', b'two')
    r.setup('commit', '-qam', 'second')
    r.setup('tag', 'light')
    r.write('f', b'three')
    r.setup('commit', '-qam', 'third')
    yield step('name-rev', 'HEAD', 'HEAD~1', 'HEAD~2', 'v1')
    yield step('name-rev', '--tags', '--name-only', 'HEAD', 'HEAD~1', 'HEAD~2')
    yield step('name-rev', '--refs=refs/heads/*', 'HEAD~1', 'HEAD~2')
    yield step('name-rev', '--tags', '--exclude=light', '--no-undefined', '--always', 'HEAD')


def attributes(r):
    r.write('.gitattributes', b'*.txt text label=first\n*.bin -diff\n')
    r.write('sub/.gitattributes', b'*.txt label=nested -text\n')
    r.write('sub/a.txt', b'text\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'attributes')
    r.write('.gitattributes', b'*.txt label=second\n')
    yield step('check-attr', 'text', 'label', '--', 'a.txt', 'sub/a.txt', 'missing/a.txt')
    yield step('check-attr', '--cached', 'diff', 'text', 'label', '--', 'a.txt', 'b.bin')
    yield step('check-attr', '--source=HEAD', 'label', 'a.txt', 'sub/a.txt')
    yield step('check-attr', '-z', '--stdin', 'label', 'text', data=b'a.txt\0sub/a.txt\0odd\tname.txt\0')
    yield step('check-attr', 'builtin_objectmode', 'sub/a.txt')


def ignores(r):
    r.write('.gitignore', b'*.log\n!keep.log\nbuild/\n')
    r.write('src/.gitignore', b'*.o\n!main.o\n')
    r.write('tracked.log', b'known')
    r.setup('add', '-f', 'tracked.log')
    names = ['a.log', 'keep.log', 'tracked.log', 'build/bin', 'src/lib.o', 'src/main.o', 'none']
    yield step('check-ignore', *names)
    yield step('check-ignore', '-vn', *names)
    yield step('check-ignore', '--no-index', '-v', 'tracked.log')
    yield step('check-ignore', '-q', 'keep.log')
    yield step('check-ignore', '--stdin', '-zvn', data=b'\0'.join(n.encode() for n in names) + b'\0')
    yield step('check-ignore', '--stdin', data=b'"tab\\tname.log"\n')


def whitespace(r):
    raw = b'\n# comment\n  heading  \r\n\n\t\n// note\n\tindent\nlast\x0c'
    yield step('stripspace', data=raw)
    yield step('stripspace', '-s', data=raw)
    yield step('stripspace', '-c', data=raw)
    yield step('-c', 'core.commentString=//', 'stripspace', '--strip-comments', data=raw)
    yield step('-c', 'core.commentChar=;', 'stripspace', '--comment-lines', data=raw)


cases = {'patches.hash': hashing, 'patches.trees': trees, 'patches.unpack': unpack,
         'patches.stripspace': whitespace, 'patches.ignore': ignores, 'patches.attrs': attributes,
         'patches.describe': descriptions, 'patches.names': names, 'patches.patch-id': patch_ids,
         'patches.trailers': trailers, 'patches.identities': identities, 'patches.cherry': cherry}
