"""One standalone editor session, one reviewed index update."""
import os

from . import step


def setup(r, script=b':', names=('a', 'b')):
    for name in names:
        os.utime(r.write(name, b'old\n'), (1600000000,) * 2)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    for name in names:
        r.write(name, b'new\n')
    r.write('editor', b'''#!/bin/sh
set -e
umask 077
test ! -e guide
chmod 600 "$1"
cp "$1" guide
''' + script + b'\n').chmod(0o755)
    r.env['GIT_EDITOR'] = './editor'


def policy(r, name):
    setup(r)
    r.write('a', b'first  \n')
    r.write('b', b'bad \n' * 6)
    yield step('-c', 'apply.whitespace=' + name, 'stage', '-e')
    for path in ('a', 'b'):
        work = (r.root / path).read_bytes()
        clean = b'first\n' if path == 'a' else b'bad\n' * 6
        expected = b'old\n' if name.startswith('error') else clean if name == 'fix' else work
        assert r.setup('show', ':' + path) == expected
    if name.startswith('error'):
        assert (r.root / '.git/ADD_EDIT.patch').read_bytes() == (r.root / 'guide').read_bytes()
    yield step('diff', '--cached', '--raw')


def select(r, choice):
    setup(r, b'''sed '/^diff --git a\\/b /,$d' guide >first
sed -n '/^diff --git a\\/b /,$p' guide >second
cat ''' + choice + b' >"$1"')
    yield step('add', '--edit')
    for path, part in (('a', b'first'), ('b', b'second')):
        assert r.setup('show', ':' + path) == (b'new\n' if part in choice else b'old\n')
    yield step('diff-files', '--name-only')


def recount(r):
    setup(r, b'''awk '/^\\+new$/ {print "+reviewed"; print "+extra"; next} {print}' guide >"$1"''')
    r.write('b', b'second \n')
    yield step('-c', 'apply.whitespace=fix', 'add', '-e', 'a', 'b')
    assert r.setup('show', ':a') == b'reviewed\nextra\n'
    assert r.setup('show', ':b') == b'second\n'


def mixed(r):
    setup(r, names=('a', 'b', 'c', 'd'))
    (r.root / 'a').unlink()
    r.write('b', b'old\n').chmod(0o755)
    (r.root / 'c').chmod(0o755)
    r.write('e', b'added\n')
    r.setup('add', '-N', 'e')
    yield step('add', '-e')
    assert not r.setup('ls-files', 'a')
    for path in ('b', 'c'):
        assert r.setup('ls-files', '-s', path).startswith(b'100755')
    assert r.setup('show', ':e') == b'added\n'
    yield step('diff', '--cached', '--raw')


def attributes(r):
    setup(r)
    r.write('.gitattributes', b'a -whitespace\n')
    r.setup('add', '.gitattributes')
    for name in ('a', 'b'):
        r.write(name, b'new  \n')
    yield step('-c', 'apply.whitespace=fix', 'add', '-e')
    assert r.setup('show', ':a') == b'new  \n'
    assert r.setup('show', ':b') == b'new\n'


def names(r):
    setup(r, names=('a b', 'a\tb', 'sub/deep', 'later'))
    r.write('a b', b'diff --git a/later b/later\n')
    yield step('stage', '-e', 'a b', 'a\tb', 'sub')
    assert r.setup('show', ':a b') == b'diff --git a/later b/later\n'
    assert r.setup('show', ':later') == b'old\n'
    yield step('diff', '--cached', '--raw')


def mismatch(r):
    setup(r, b'''sed '/^diff --git a\\/b /,$s/^-old$/-wrong/' guide >"$1"''')
    yield step('add', '-e')
    assert (r.root / '.git/ADD_EDIT.patch').read_bytes().endswith(b'-wrong\n+new\n')
    assert not r.setup('diff', '--cached', '--raw')


def clean_candidate(r):
    setup(r)
    r.write('b', b'old\n')
    yield step('add', '-e')
    assert (r.root / 'guide').read_bytes().count(b'diff --git ') == 1
    assert r.setup('show', ':a') == b'new\n'


cases = {
    'ordinary.edit-batch-warn': lambda r: policy(r, 'warn'),
    'ordinary.edit-batch-fix': lambda r: policy(r, 'fix'),
    'ordinary.edit-batch-ignore': lambda r: policy(r, 'nowarn'),
    'ordinary.edit-batch-error': lambda r: policy(r, 'error'),
    'ordinary.edit-batch-all': lambda r: policy(r, 'error-all'),
    'ordinary.edit-batch-first': lambda r: select(r, b'first'),
    'ordinary.edit-batch-second': lambda r: select(r, b'second'),
    'ordinary.edit-batch-reorder': lambda r: select(r, b'second first'),
    'ordinary.edit-batch-recount': recount,
    'ordinary.edit-batch-mixed': mixed,
    'ordinary.edit-batch-attributes': attributes,
    'ordinary.edit-batch-names': names,
    'ordinary.edit-batch-mismatch': mismatch,
    'ordinary.edit-batch-clean': clean_candidate,
}
