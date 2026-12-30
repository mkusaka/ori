"""Compare the editor input and the eventual index independently of the prompt."""
import os

from . import step


def setup(r, script, before=b'old\n', after=b'new\n'):
    os.utime(r.write('file', before), (1600000000,) * 2)
    r.setup('add', 'file')
    r.setup('commit', '-qm', 'base')
    r.write('file', after)
    # Save private copies regardless of the client's temporary file mode.
    r.write('editor', b'#!/bin/sh\nset -e\numask 077\n' + script).chmod(0o755)
    r.env['GIT_EDITOR'] = './editor'


def template(r):
    setup(r, b'cp "$1" guide\n')
    yield step('-c', 'color.ui=always', 'add', '-p', data=b'e\n')
    text = (r.cwd / 'guide').read_bytes()
    assert b'\x1b' not in text and b'\n@@ -1 +1 @@\n-old\n+new\n' in text
    assert b'marked for staging.' in text
    assert r.setup('show', ':file') == b'new\n'
    yield step('hash-object', 'guide')


def comments(r):
    setup(r, b'''cp "$1" guide
printf '%s\\n' '// before' '@@ -1 +1 @@' '-old' '// between' '+// literal  ' '// after' >"$1"
''')
    yield step('-c', 'core.commentChar=;', '-c', 'core.commentString=//', 'stage', '-p', data=b'e\nn\n')
    assert (r.cwd / 'guide').read_bytes().startswith(b'// Manual')
    assert r.setup('show', ':file') == b'// literal  \n'
    assert (r.cwd / 'file').read_bytes() == b'new\n'
    yield step('hash-object', 'guide')


def warnings(r, policy):
    setup(r, b'''printf '%s\\n' '-old' '+edited  ' >"$1"
''')
    yield step('-c', 'apply.whitespace=' + policy, 'add', '-p', '--no-auto-advance', data=b'e\nq\n')
    assert r.setup('show', ':file') == b'edited  \n'
    assert (r.cwd / 'file').read_bytes() == b'new\n'


def interior_blank(r):
    setup(r, b'exit 1\n', after=b'old\n\nmore\n')
    yield step('-c', 'apply.whitespace=fix', 'add', '-p', data=b'y\n')
    assert r.setup('show', ':file') == b'old\n\nmore\n'


def per_file(r):
    setup(r, b'exit 1\n')
    r.write('.gitattributes', b'a -whitespace\nb whitespace=trailing-space\n')
    for name in ('a', 'b', 'c'):
        r.write(name, b'base\n')
    r.setup('add', '.gitattributes', 'a', 'b', 'c')
    for name in ('a', 'b', 'c'):
        r.write(name, name.encode() + b'  \n')
    yield step('add', '-p', '--', 'a', 'b', 'c', data=b'y\ny\nn\n')
    assert r.setup('show', ':a') == b'a  \n'
    assert r.setup('show', ':b') == b'b  \n'
    assert r.setup('show', ':c') == b'base\n'


def cancel(r):
    setup(r, b'''if test -f seen; then : >"$1"; else touch seen; printf '; stop\\n' >"$1"; fi
''')
    yield step('-c', 'core.commentString=//', '-c', 'core.commentChar=;', 'add', '-p', data=b'e\ne\nn\n')
    assert (r.cwd / 'seen').exists()
    assert r.setup('show', ':file') == b'old\n'


def retry(r, manual):
    setup(r, b'''if test -f first; then
    cmp first "$1"
    printf '%s\\n' '# corrected' '-old' '+accepted' >"$1"
else
    cp "$1" first
    printf '%s\\n' '@@ -1 +1 @@' '-wrong' '+bad' >"$1"
fi
''')
    flags = ['--no-auto-advance'] if manual else []
    yield step('-c', 'color.interactive=always', '-c', 'color.interactive.prompt=green',
               'add', '-p', *flags, data=b'e\n?\nYes\nq\n')
    assert r.setup('show', ':file') == b'accepted\n'
    assert (r.cwd / 'file').read_bytes() == b'new\n'


def decline(r):
    setup(r, b'''printf '%s\\n' '@@ -1 +1 @@' '-wrong' '+bad' >"$1"
''')
    yield step('add', '-p', data=b'e\nNo\ny\n')
    assert r.setup('show', ':file') == b'new\n'


def repeat(r):
    setup(r, b'''if test -f first; then
    cp "$1" second
    printf '# cancel\\n' >"$1"
else
    cp "$1" first
    printf '%s\\n' '@@ -1 +1 @@' '-old' '+accepted' '+more' >"$1"
fi
''')
    yield step('stage', '-p', '--no-auto-advance', data=b'e\np\ne\nq\n')
    assert b'@@ -1 +1,2 @@\n-old\n+accepted\n+more\n' in (r.cwd / 'second').read_bytes()
    assert r.setup('show', ':file') == b'accepted\nmore\n'
    yield step('hash-object', 'second')


def overlap(r):
    setup(r, b'''printf '%s\\n' '# omit first addition' '+b' ' a' >"$1"
''', b'a\n' * 11, b'c\nb\n' + b'a\n' * 7 + b'b\n' + b'a\n' * 4)
    yield step('add', '-p', data=b'e\ny\nn\nq\n')
    assert r.setup('show', ':file') == b'b\n' + b'a\n' * 7 + b'b\n' + b'a\n' * 4


def previous(r):
    middle = b'2\n3\n4\n5\n6\n7\n8\n9\n'
    setup(r, b'''cp "$1" guide
printf '%s\\n' '@@ -7,4 +7,4 @@' ' 7' ' 8' ' 9' '-wrong' '+bad' >"$1"
''', b'first\n' + middle + b'last\n', b'new\n' + middle + b'end\n')
    yield step('add', '-p', data=b'y\ne\nno\nn\n')
    assert r.setup('show', ':file') == b'new\n' + middle + b'last\n'
    assert b'+end\n' in (r.cwd / 'guide').read_bytes()


def no_eol(r):
    setup(r, b'''cp "$1" guide
sed 's/^+new$/+edited/' guide >"$1"
''', b'old', b'new')
    yield step('-c', 'core.commentChar=auto', 'add', '-p', data=b'e\n')
    assert r.setup('show', ':file') == b'edited'
    yield step('hash-object', 'guide')


def intent(r):
    setup(r, b'''cp "$1" first
sed '/^+c$/d' first >"$1"
''')
    r.write('extra', b'a\nb\nc\nd\n')
    r.setup('add', '-N', 'extra')
    yield step('add', '-p', 'extra', data=b'e\n')
    assert r.setup('show', ':extra') == b'a\nb\nd\n'
    yield step('hash-object', 'first')


cases = {
    'ordinary.editor-template': template,
    'ordinary.editor-comments': comments,
    'ordinary.editor-cancel': cancel,
    'ordinary.editor-warn': lambda r: warnings(r, 'warn'),
    'ordinary.editor-nowarn': lambda r: warnings(r, 'nowarn'),
    'ordinary.editor-per-file': per_file,
    'ordinary.editor-interior-blank': interior_blank,
    'ordinary.editor-retry': lambda r: retry(r, False),
    'ordinary.editor-manual-retry': lambda r: retry(r, True),
    'ordinary.editor-decline': decline,
    'ordinary.editor-repeat': repeat,
    'ordinary.editor-context': overlap,
    'ordinary.editor-intent': intent,
    'ordinary.editor-previous': previous,
    'ordinary.editor-no-eol': no_eol,
}
