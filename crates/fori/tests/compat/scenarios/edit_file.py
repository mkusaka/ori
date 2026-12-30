"""Compare the standalone editor template separately from the selected blob."""
from . import step
from . import hunk_editor


def setup(r, script, *args, **kwargs):
    # Compare failed drafts, including permissions, with a private-saving editor.
    hunk_editor.setup(r, b'chmod 600 "$1"\n' + script, *args, **kwargs)


def context(r):
    old = b''.join(b'line%d\n' % i for i in range(25))
    setup(r, b'cp "$1" guide\n', old, old.replace(b'line12', b'changed'))
    yield step('-c', 'color.ui=always', '-c', 'diff.context=1', 'add', '--edit', 'file')
    guide = (r.root / 'guide').read_bytes()
    assert b'@@ -6,15 +6,15 @@' in guide and b'\x1b' not in guide
    yield step('diff', '--cached', '--raw')


def policy(r, name):
    work = b'new  \n'
    setup(r, b'cp "$1" guide\n', after=work)
    yield step('-c', 'apply.whitespace=' + name, 'stage', '-e', 'file')
    expected = b'old\n' if name.startswith('error') else b'new\n' if name in ('strip', 'fix') else work
    if name.startswith('error'):
        assert (r.root / '.git/ADD_EDIT.patch').read_bytes() == (r.root / 'guide').read_bytes()
    assert r.setup('show', ':file') == expected
    assert (r.root / 'file').read_bytes() == work
    yield step('diff-files', '--name-only')


def edited(r):
    setup(r, b'''sed 's/^+new$/+reviewed  /' "$1" >choice
printf '+extra  \\n' >>choice
cat choice >"$1"
''')
    yield step('-c', 'apply.whitespace=fix', 'add', '-e', 'file')
    assert r.setup('show', ':file') == b'reviewed\nextra\n'
    assert (r.root / 'file').read_bytes() == b'new\n'


def attribute(r):
    setup(r, b':\n', after=b'new  \n')
    r.write('.gitattributes', b'file -whitespace\n')
    r.setup('add', '.gitattributes')
    yield step('-c', 'apply.whitespace=fix', 'add', '-e', 'file')
    assert r.setup('show', ':file') == b'new  \n'


def executable(r, choice):
    script = {'both': b':', 'mode': b'head -3 guide >"$1"', 'text': b'sed "2,3d" guide >"$1"'}[choice]
    setup(r, b'cp "$1" guide\n' + script + b'\n', after=b'new  \n')
    (r.root / 'file').chmod(0o755)
    yield step('-c', 'apply.whitespace=fix', 'add', '--edit', 'file')
    assert r.setup('show', ':file') == (b'old\n' if choice == 'mode' else b'new\n')
    assert r.setup('ls-files', '-s', 'file').startswith(b'100644' if choice == 'text' else b'100755')
    yield step('diff', '--cached', '--raw')


def mode_only(r):
    setup(r, b'cp "$1" guide\n', after=b'old\n')
    (r.root / 'file').chmod(0o755)
    yield step('add', '-e', 'file')
    assert r.setup('ls-files', '-s', 'file').startswith(b'100755')


def remove(r, old):
    setup(r, b'cp "$1" guide\n', before=old)
    (r.root / 'file').unlink()
    yield step('add', '-e')
    assert not r.setup('ls-files', 'file')
    yield step('diff', '--cached', '--raw')


def intent(r):
    r.write('file', b'new  \n')
    r.setup('add', '-N', 'file')
    r.env['GIT_EDITOR'] = 'umask 077; cp "$1" guide #'
    yield step('-c', 'apply.whitespace=fix', 'add', '-e', 'file')
    assert r.setup('show', ':file') == b'new\n'
    yield step('ls-files', '-s')


def cancel(r, clean):
    setup(r, b'cp "$1" guide\n: >"$1"\n', after=b'old\n' if clean else b'new\n')
    yield step('add', '-e', 'file')
    assert (r.root / '.git/ADD_EDIT.patch').read_bytes() == b''
    assert (r.root / 'guide').exists() and r.setup('show', ':file') == b'old\n'


def mismatch(r):
    setup(r, b'''sed 's/^-old$/-wrong/' "$1" >choice
cat choice >"$1"
''')
    yield step('add', '-e', 'file')
    assert (r.root / '.git/ADD_EDIT.patch').read_bytes() == (r.root / 'choice').read_bytes()
    assert r.setup('show', ':file') == b'old\n'


cases = {
    'ordinary.edit-file-context': context,
    'ordinary.edit-file-fix': lambda r: policy(r, 'fix'),
    'ordinary.edit-file-strip': lambda r: policy(r, 'strip'),
    'ordinary.edit-file-warn': lambda r: policy(r, 'warn'),
    'ordinary.edit-file-ignore': lambda r: policy(r, 'nowarn'),
    'ordinary.edit-file-error': lambda r: policy(r, 'error'),
    'ordinary.edit-file-all': lambda r: policy(r, 'error-all'),
    'ordinary.edit-file-recount': edited,
    'ordinary.edit-file-attribute': attribute,
    'ordinary.edit-file-mode': mode_only,
    'ordinary.edit-file-both': lambda r: executable(r, 'both'),
    'ordinary.edit-file-mode-part': lambda r: executable(r, 'mode'),
    'ordinary.edit-file-text-part': lambda r: executable(r, 'text'),
    'ordinary.edit-file-delete': lambda r: remove(r, b'old\n'),
    'ordinary.edit-file-delete-empty': lambda r: remove(r, b''),
    'ordinary.edit-file-intent': intent,
    'ordinary.edit-file-clear': lambda r: cancel(r, False),
    'ordinary.edit-file-clean': lambda r: cancel(r, True),
    'ordinary.edit-file-mismatch': mismatch,
}
