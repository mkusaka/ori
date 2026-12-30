"""Interactive whitespace decisions apply to the reviewed selection, not the worktree."""
from . import step
from .hunk_editor import setup


def direct(r, policy, manual=False):
    work = b'changed  \n\n'
    setup(r, b'exit 1\n', after=work)
    flags = ('--no-auto-advance',) if manual else ()
    yield step('-c', 'apply.whitespace=' + policy, 'stage', '-p', *flags, data=b'y\nq\n')
    expected = b'old\n' if policy.startswith('error') else b'changed\n'
    assert r.setup('show', ':file') == expected
    assert (r.root / 'file').read_bytes() == work
    assert r.setup('diff-files', '--name-only') == b'file\n'


def count(r, policy):
    setup(r, b'exit 1\n', after=b'bad \n' * 7)
    yield step('-c', 'apply.whitespace=' + policy, 'add', '-p', data=b'y\n')
    assert r.setup('show', ':file') == (b'bad\n' * 7 if policy == 'fix' else b'old\n')


def eof(r, policy):
    setup(r, b'exit 1\n', after=b'old\n\n')
    args = ('-c', 'apply.whitespace=' + policy) if policy else ()
    yield step(*args, 'add', '-p', data=b'y\n')
    assert r.setup('show', ':file') == (b'old\n' if policy else b'old\n\n')


def partial(r):
    middle = b'context\n' * 12
    setup(r, b'exit 1\n', b'first\n' + middle + b'last\n', b'new  \n' + middle + b'other  \n')
    yield step('-c', 'apply.whitespace=fix', 'add', '-p', data=b'y\nn\n')
    assert r.setup('show', ':file') == b'new\n' + middle + b'last\n'
    assert r.setup('diff-files', '--name-only') == b'file\n'


def mixed(r, manual):
    setup(r, b'exit 1\n', after=b'bad  \n')
    r.write('.gitattributes', b'a -whitespace\n')
    for name in ('a', 'tail'):
        r.write(name, b'base\n')
    r.setup('add', 'a', 'tail', '.gitattributes')
    r.write('a', b'allowed  \n')
    r.write('tail', b'clean\n')
    flags = ('--no-auto-advance',) if manual else ()
    replies = b'y\n>\ny\n>\ny\nq\n' if manual else b'y\ny\ny\n'
    yield step('-c', 'apply.whitespace=error', 'add', '-p', *flags, data=replies)
    assert r.setup('show', ':a') == b'allowed  \n'
    assert r.setup('show', ':file') == b'old\n'
    assert r.setup('show', ':tail') == b'clean\n'


def retry(r, manual):
    setup(r, b'''if test -f first; then
    cmp first "$1"
    printf '%s\\n' '-old' '+accepted' >"$1"
else
    cp "$1" first
    printf '%s\\n' '-old' '+invalid  ' >"$1"
fi
''')
    flags = ('--no-auto-advance',) if manual else ()
    yield step('-c', 'apply.whitespace=error', 'add', '-p', *flags, data=b'e\nYes\nq\n')
    assert r.setup('show', ':file') == b'accepted\n'
    assert (r.root / 'file').read_bytes() == b'new\n'


def decline(r):
    setup(r, b'''printf '%s\\n' '-old' '+invalid  ' >"$1"
''')
    yield step('-c', 'apply.whitespace=error-all', 'stage', '-p', '--no-auto-advance', data=b'y\ne\nNo\nq\n')
    assert r.setup('show', ':file') == b'new\n'


def edited(r):
    setup(r, b'''printf '%s\\n' '-old' '+edited  ' '+' >"$1"
''')
    yield step('-c', 'apply.whitespace=fix', 'add', '-p', data=b'e\n')
    assert r.setup('show', ':file') == b'edited\n'
    assert (r.root / 'file').read_bytes() == b'new\n'


def indent(r):
    setup(r, b'exit 1\n', after=b'    new  \n')
    yield step('-c', 'core.whitespace=indent-with-non-tab,tabwidth=4', '-c', 'apply.whitespace=fix',
               'add', '-p', data=b'y\n')
    assert r.setup('show', ':file') == b'\tnew\n'


def executable(r, selected):
    setup(r, b'exit 1\n', after=b'new  \n')
    (r.root / 'file').chmod(0o755)
    yield step('-c', 'core.filemode=true', '-c', 'apply.whitespace=fix', 'add', '-p',
               data=b'y\ny\n' if selected else b'n\ny\n')
    mode = b'100755 ' if selected else b'100644 '
    assert r.setup('ls-files', '--stage', 'file').startswith(mode)
    assert r.setup('show', ':file') == b'new\n'


def crlf(r):
    setup(r, b'exit 1\n', before=b'old\r\n', after=b'new  \r\n')
    yield step('-c', 'apply.whitespace=fix', 'add', '-p', data=b'y\n')
    assert r.setup('show', ':file') == b'new\r\n'
    assert (r.root / 'file').read_bytes() == b'new  \r\n'


def intent(r):
    setup(r, b'exit 1\n')
    r.write('extra', b'first  \n')
    r.setup('add', '-N', 'extra')
    yield step('-c', 'apply.whitespace=fix', 'add', '-p', 'extra', data=b'y\n')
    assert r.setup('show', ':extra') == b'first\n'
    assert (r.root / 'extra').read_bytes() == b'first  \n'


cases = {
    'ordinary.stage-space-fix': lambda r: direct(r, 'fix'),
    'ordinary.stage-space-strip': lambda r: direct(r, 'strip', True),
    'ordinary.stage-space-error': lambda r: direct(r, 'error'),
    'ordinary.stage-space-error-all': lambda r: direct(r, 'error-all', True),
    'ordinary.stage-space-cap': lambda r: count(r, 'error'),
    'ordinary.stage-space-all': lambda r: count(r, 'error-all'),
    'ordinary.stage-space-corrected': lambda r: count(r, 'fix'),
    'ordinary.stage-space-eof': lambda r: eof(r, None),
    'ordinary.stage-space-trim': lambda r: eof(r, 'fix'),
    'ordinary.stage-space-partial': partial,
    'ordinary.stage-space-mixed': lambda r: mixed(r, False),
    'ordinary.stage-space-manual': lambda r: mixed(r, True),
    'ordinary.stage-space-retry': lambda r: retry(r, False),
    'ordinary.stage-space-manual-retry': lambda r: retry(r, True),
    'ordinary.stage-space-decline': decline,
    'ordinary.stage-space-edited': edited,
    'ordinary.stage-space-indent': indent,
    'ordinary.stage-space-intent': intent,
    'ordinary.stage-space-mode': lambda r: executable(r, True),
    'ordinary.stage-space-no-mode': lambda r: executable(r, False),
    'ordinary.stage-space-crlf': crlf,
}
