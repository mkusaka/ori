"""Intent-to-add is not a saved copy, even if conversion would produce an empty blob."""
import os

from . import step


def prepare(r, kind):
    path = r.write('pending', b'worktree only\n')
    if kind == 'executable':
        path.chmod(0o755)
    if kind == 'link':
        path.unlink()
        path.symlink_to('other')
    if kind in ('empty', 'head-empty', 'executable'):
        path.write_bytes(b'')
    if kind.startswith('head-'):
        r.setup('add', 'pending')
        r.setup('commit', '-qm', 'base')
        r.setup('rm', '--cached', 'pending')
        path.write_bytes(b'')
    r.setup('add', '-N', 'pending')
    if kind == 'encoded':
        path.write_bytes(b'\xff\xfe')
        r.write('.gitattributes', b'pending working-tree-encoding=UTF-16\n')
    if kind == 'invalid-encoding':
        r.write('.gitattributes', b'pending working-tree-encoding=missing\n')
    if kind in ('filter', 'required', 'head-filter'):
        path.write_bytes(b'worktree only\n')
        r.write('.gitattributes', b'pending filter=sample\n')
        command = 'exit 9' if kind == 'required' else 'cat >/dev/null'
        r.setup('config', 'filter.sample.clean', 'echo called >>invoked; ' + command)
        r.setup('config', 'filter.sample.required', 'true')
    return path


def image(path):
    return os.readlink(path) if path.is_symlink() else path.read_bytes()


def protect(r, kind, force=False):
    path = prepare(r, kind)
    before = image(path)
    entries = r.setup('ls-files', '-s', '--debug')
    for args in [('-n',), (), ('-f', '--no-force'), ('--cached', '-n')]:
        yield step('rm', *args, 'pending')
        assert image(path) == before and r.setup('ls-files', '-s', '--debug') == entries
        assert not (r.root / 'invoked').exists()
    yield step('rm', '-f' if force else '--cached', 'pending')
    assert not r.setup('ls-files', '--', 'pending')
    assert not (r.root / 'invoked').exists()
    if force:
        assert not path.is_symlink() and not path.exists()
    else:
        assert image(path) == before


def batch(r, recursive):
    r.write('dir/clean', b'base\n')
    r.write('dir/local', b'base\n')
    r.write('dir/staged', b'base\n')
    r.setup('add', 'dir')
    r.setup('commit', '-qm', 'base')
    r.write('dir/pending', b'')
    r.setup('add', '-N', 'dir/pending')
    before = r.setup('ls-files', '-s', '--debug')
    if recursive:
        yield step('rm', '-r', 'dir')
    else:
        yield step('rm', '--pathspec-from-file=-', '--pathspec-file-nul', data=b'dir/clean\0dir/pending\0')
    assert r.setup('ls-files', '-s', '--debug') == before
    assert (r.root / 'dir/clean').read_bytes() == b'base\n' and (r.root / 'dir/pending').is_file()
    r.write('dir/local', b'edited\n')
    r.write('dir/staged', b'updated\n')
    r.setup('add', 'dir/staged')
    yield step('rm', '-r', 'dir')
    yield step('-c', 'advice.rmHints=false', '-C', 'dir', 'rm', '-r', '.')
    assert r.setup('show', ':dir/staged') == b'updated\n'
    assert (r.root / 'dir/local').read_bytes() == b'edited\n' and (r.root / 'dir/pending').is_file()
    yield step('rm', '--cached', '-r', 'dir')
    assert not r.setup('ls-files') and (r.root / 'dir/clean').is_file()


def gone(r):
    path = prepare(r, 'filter')
    path.unlink()
    yield step('rm', '-n', 'pending')
    yield step('rm', 'pending')
    assert not r.setup('ls-files') and not (r.root / 'invoked').exists()


def staged(r):
    # A real staged empty blob has the same ID, but not the cached-removal exception.
    path = r.write('saved', b'')
    r.setup('add', 'saved')
    pending = prepare(r, 'empty')
    path.write_bytes(b'new\n')
    pending.write_bytes(b'new\n')
    yield step('rm', '--cached', 'saved', 'pending')
    assert r.setup('ls-files') == b'pending\nsaved\n'
    yield step('rm', '--cached', 'pending')
    assert r.setup('ls-files') == b'saved\n'
    yield step('rm', '--cached', 'saved')
    assert path.read_bytes() == pending.read_bytes() == b'new\n'


cases = {
    'rm.intent-empty': lambda r: protect(r, 'empty'),
    'rm.intent-executable': lambda r: protect(r, 'executable'),
    'rm.intent-file': lambda r: protect(r, 'file'),
    'rm.intent-link': lambda r: protect(r, 'link'),
    'rm.intent-encoded': lambda r: protect(r, 'encoded'),
    'rm.intent-invalid-encoding': lambda r: protect(r, 'invalid-encoding'),
    'rm.intent-filter': lambda r: protect(r, 'filter'),
    'rm.intent-required': lambda r: protect(r, 'required'),
    'rm.intent-force': lambda r: protect(r, 'filter', True),
    'rm.intent-head-empty': lambda r: protect(r, 'head-empty'),
    'rm.intent-head-different': lambda r: protect(r, 'head-different'),
    'rm.intent-head-filter': lambda r: protect(r, 'head-filter'),
    'rm.intent-directory': lambda r: batch(r, True),
    'rm.intent-path-file': lambda r: batch(r, False),
    'rm.intent-gone': gone,
    'rm.intent-staged': staged,
}
