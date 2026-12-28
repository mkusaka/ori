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
         'patches.describe': descriptions, 'patches.names': names}
