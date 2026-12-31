"""Standalone edit parses revision-like operands before selecting index entries."""
from . import step
from .edit_batch import setup


NAMES = ('one.txt', 'other', 'sub/two.txt', 'sub/more')


def selected(r, args, expected, sub=False, names=NAMES):
    setup(r, names=names)
    prefix = ('-C', 'sub') if sub else ()
    yield step(*prefix, 'stage', '-e', *args)
    guide = (r.root / 'guide').read_bytes()
    assert guide.count(b'diff --git ') == len(expected)
    assert r.setup('diff', '--cached', '--name-only').splitlines() == sorted(p.encode() for p in expected)
    yield step('diff-files', '--name-only')


def unverified(r, args):
    setup(r, names=('one', 'lost', 'HEAD', 'branch'))
    r.setup('branch', 'branch')
    (r.root / 'lost').unlink()
    before = (r.root / '.git/index').read_bytes()
    yield step('add', '-e', *args)
    assert not (r.root / 'guide').exists()
    assert not (r.root / '.git/ADD_EDIT.patch').exists()
    assert (r.root / '.git/index').read_bytes() == before


def delete(r, args):
    setup(r, names=('one', 'lost'))
    (r.root / 'lost').unlink()
    yield step('add', '-e', *args)
    assert not r.setup('ls-files', 'lost')
    assert r.setup('show', ':one') == b'old\n'
    yield step('diff', '--cached', '--raw')


def attribute(r, source, mode):
    setup(r, names=NAMES)
    rules = r.write('.gitattributes', b'*.txt pick\n')
    r.setup('add', '.gitattributes')
    expected = ['one.txt', 'sub/two.txt']
    if source == 'index':
        rules.unlink()
    elif source == 'local':
        # Another length: equal sizes in one second leave the index entry racily clean or not by chance.
        rules.write_bytes(b'other  pick\n')
        expected = ['other']
    elif source == 'nested':
        r.write('sub/.gitattributes', b'two.txt -pick\nmore pick\n')
        expected = ['one.txt', 'sub/more']
    elif source == 'exclude':
        expected = ['other', 'sub/more']
    elif source == 'mode':
        (r.root / 'other').chmod(0o755)
        expected = ['other']
    paths = ('*.txt', 'other', 'sub/more', ':(exclude,attr:pick)') if source == 'exclude' else (':(attr:pick)',)
    if source == 'mode':
        paths = (':(attr:builtin_objectmode=100755)',)
    answers = b'y\n>\ny\nq\n' if '--no-auto-advance' in mode else b'y\ny\nq\n'
    yield step('add', *mode, *paths, data=answers)
    actual = r.setup('diff', '--cached', '--name-only', '--', *NAMES).splitlines()
    assert actual == [p.encode() for p in expected], actual
    assert (r.root / 'guide').exists() == (mode == ('-e',))
    yield step('diff', '--cached', '--raw')


cases = {
    'ordinary.edit-path-wild': lambda r: selected(r, ('*.txt',), ('one.txt', 'sub/two.txt')),
    'ordinary.edit-path-glob': lambda r: selected(r, (':(glob)*.txt',), ('one.txt',)),
    'ordinary.edit-path-icase': lambda r: selected(r, (':(icase)OTHER',), ('other',)),
    'ordinary.edit-path-top': lambda r: selected(r, (':(top)one.txt',), ('one.txt',), True),
    'ordinary.edit-path-relative': lambda r: selected(r, ('../other', '*.txt'), ('other', 'sub/two.txt'), True),
    'ordinary.edit-path-exclude': lambda r: selected(r, (':!more',), NAMES[:3], True),
    'ordinary.edit-path-mixed': lambda r: selected(r, ('*.txt', ':(exclude)sub'), ('one.txt',)),
    'ordinary.edit-path-literal': lambda r: selected(r, (':(literal)*',), ('*',), names=('*', 'file')),
    'ordinary.edit-path-after-file': lambda r: selected(r, ('file', 'HEAD'), ('file', 'HEAD'), names=('HEAD', 'file')),
    'ordinary.edit-path-inner-dash': lambda r: selected(r, ('--', '--', '-p'), ('-p',), names=('-p', 'file')),
    'ordinary.edit-path-inner-head': lambda r: selected(r, ('--', '--', 'HEAD'), ('HEAD',), names=('HEAD', 'file')),
    'ordinary.edit-path-revision': lambda r: selected(r, ('HEAD', '*.txt'), ('one.txt', 'sub/two.txt')),
    'ordinary.edit-path-rev-dash': lambda r: selected(r, ('HEAD', '--', '--', 'one.txt'), ('one.txt',)),
    'ordinary.edit-path-rev-lost': lambda r: delete(r, ('HEAD', '--', '--', 'lost')),
    'ordinary.edit-path-bad-rev': lambda r: unverified(r, ('one', '--', '--', 'lost')),
    'ordinary.edit-path-late-option': lambda r: unverified(r, ('one', '--', '-p')),
    'ordinary.edit-path-lost': lambda r: unverified(r, ('lost',)),
    'ordinary.edit-path-outer-dash': lambda r: unverified(r, ('--', 'lost')),
    'ordinary.edit-path-unknown': lambda r: unverified(r, ('unknown',)),
    'ordinary.edit-path-later': lambda r: unverified(r, ('one', 'lost')),
    'ordinary.edit-path-escaped': lambda r: unverified(r, ('lost\\*',)),
    'ordinary.edit-path-ambiguous': lambda r: unverified(r, ('HEAD',)),
    'ordinary.edit-path-branch': lambda r: unverified(r, ('branch',)),
    'ordinary.edit-path-slash': lambda r: unverified(r, ('one/',)),
    'ordinary.edit-path-delete': lambda r: delete(r, ('--', '--', 'lost')),
    'ordinary.edit-path-magic-delete': lambda r: delete(r, (':(literal)lost',)),
    'ordinary.edit-path-wild-delete': lambda r: delete(r, ('lo*',)),
    'ordinary.edit-path-attr-index': lambda r: attribute(r, 'index', ('-e',)),
    'ordinary.edit-path-attr-local': lambda r: attribute(r, 'local', ('-e',)),
    'ordinary.edit-path-attr-nested': lambda r: attribute(r, 'nested', ('-e',)),
    'ordinary.edit-path-attr-exclude': lambda r: attribute(r, 'exclude', ('-e',)),
    'ordinary.edit-path-attr-mode': lambda r: attribute(r, 'mode', ('-e',)),
    'ordinary.edit-path-attr-patch': lambda r: attribute(r, 'nested', ('-p',)),
    'ordinary.edit-path-attr-manual': lambda r: attribute(r, 'index', ('-p', '--no-auto-advance')),
}
