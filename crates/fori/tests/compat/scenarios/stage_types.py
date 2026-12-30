"""One index path, two independently selectable type-change sections."""
import os

from . import step


def change(r, to_file, case):
    name = 'dir/a\tb' if case == 'quoted' else 'file'
    path = r.root / name
    path.parent.mkdir(exist_ok=True)
    plain = b'' if case == 'empty' else b'plain text\n'
    target = 'plain text\n' if case == 'same' else 'target'
    r.write('target', b'not link contents\n')
    if to_file:
        path.symlink_to(target)
    else:
        os.utime(r.write(name, plain), (1600000000,) * 2)
    if case == 'mixed':
        for other in ('a', 'z'):
            os.utime(r.write(other, b'base\n'), (1600000000,) * 2)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    path.unlink()
    if to_file:
        path.write_bytes(plain)
        if case == 'executable':
            path.chmod(0o755)
    else:
        path.symlink_to(target)
    work = plain if to_file else target.encode()
    old = target.encode() if to_file else plain
    mode = b'120000' if not to_file else b'100755' if case == 'executable' else b'100644'
    expected = work
    if case.startswith('edit'):
        script = b'#!/bin/sh\nset -e\numask 077\ncp "$1" guide\n'
        if case == 'edit-remove':
            script += b'awk \'/^diff --git / && ++n == 2 {exit} {print}\' guide >"$1"\n'
            expected = None
        elif case == 'edit-rewrite':
            script += b'sed "s/^+target$/+reviewed/" guide >"$1"\n'
            expected = b'reviewed'
        r.write('editor', script).chmod(0o755)
        r.env['GIT_EDITOR'] = './editor'
        yield step('add', '-e', name)
        guide = (r.root / 'guide').read_bytes()
        assert guide.count(b'diff --git ') == 2
        assert guide.index(b'deleted file mode ') < guide.index(b'new file mode ' + mode)
    else:
        replies = {'keep': 'nn', 'occupied': 'ny', 'delete': 'yn', 'quit': 'yq',
                   'manual': 'y>yq', 'manual-back': 'n>y<yq', 'manual-no': 'y>y<nq',
                   'mixed': 'yyyy', 'menu': 'p*yyq', 'same': 'p*yyq'}.get(case, 'yy')
        if case in ('keep', 'occupied', 'manual-no'):
            expected = old
            mode = b'120000' if to_file else b'100644'
        elif case in ('delete', 'quit'):
            expected = None
        if case == 'mixed':
            for other in ('a', 'z'):
                r.write(other, b'changed\n')
        flags = ['--no-auto-advance'] if case.startswith('manual') else []
        args = ['stage', '-i'] if case in ('menu', 'same') else ['add', '-p']
        if case == 'color':
            args = ['-c', 'color.ui=always', *args]
        yield step(*args, *flags, data=b''.join(c.encode() + b'\n' for c in replies))
    if expected is None:
        assert not r.setup('ls-files', '--', name)
    else:
        assert r.setup('ls-files', '-s', '--', name).startswith(mode + b' ')
        assert r.setup('show', ':' + name) == expected
    if case == 'mixed':
        for other in ('a', 'z'):
            assert r.setup('show', ':' + other) == b'changed\n'
    if to_file:
        assert not path.is_symlink() and path.read_bytes() == work
    else:
        assert os.readlink(path) == target
    assert (r.root / 'target').read_bytes() == b'not link contents\n'
    yield step('ls-files', '-s')
    yield step('diff-files', '--raw')


cases = {
    'ordinary.stage-type-link': lambda r: change(r, False, 'both'),
    'ordinary.stage-type-file': lambda r: change(r, True, 'both'),
    'ordinary.stage-type-link-keep': lambda r: change(r, False, 'keep'),
    'ordinary.stage-type-file-keep': lambda r: change(r, True, 'keep'),
    'ordinary.stage-type-link-occupied': lambda r: change(r, False, 'occupied'),
    'ordinary.stage-type-file-occupied': lambda r: change(r, True, 'occupied'),
    'ordinary.stage-type-link-delete': lambda r: change(r, False, 'delete'),
    'ordinary.stage-type-file-delete': lambda r: change(r, True, 'delete'),
    'ordinary.stage-type-link-quit': lambda r: change(r, False, 'quit'),
    'ordinary.stage-type-file-quit': lambda r: change(r, True, 'quit'),
    'ordinary.stage-type-link-empty': lambda r: change(r, False, 'empty'),
    'ordinary.stage-type-file-empty': lambda r: change(r, True, 'empty'),
    'ordinary.stage-type-executable': lambda r: change(r, True, 'executable'),
    'ordinary.stage-type-link-menu': lambda r: change(r, False, 'menu'),
    'ordinary.stage-type-file-menu': lambda r: change(r, True, 'menu'),
    'ordinary.stage-type-link-same': lambda r: change(r, False, 'same'),
    'ordinary.stage-type-file-same': lambda r: change(r, True, 'same'),
    'ordinary.stage-type-link-manual': lambda r: change(r, False, 'manual'),
    'ordinary.stage-type-file-manual': lambda r: change(r, True, 'manual'),
    'ordinary.stage-type-link-back': lambda r: change(r, False, 'manual-back'),
    'ordinary.stage-type-file-back': lambda r: change(r, True, 'manual-back'),
    'ordinary.stage-type-link-no': lambda r: change(r, False, 'manual-no'),
    'ordinary.stage-type-file-no': lambda r: change(r, True, 'manual-no'),
    'ordinary.stage-type-link-mixed': lambda r: change(r, False, 'mixed'),
    'ordinary.stage-type-file-mixed': lambda r: change(r, True, 'mixed'),
    'ordinary.stage-type-color': lambda r: change(r, True, 'color'),
    'ordinary.stage-type-quoted': lambda r: change(r, False, 'quoted'),
    'ordinary.stage-type-link-edit': lambda r: change(r, False, 'edit'),
    'ordinary.stage-type-file-edit': lambda r: change(r, True, 'edit'),
    'ordinary.stage-type-link-edit-remove': lambda r: change(r, False, 'edit-remove'),
    'ordinary.stage-type-file-edit-remove': lambda r: change(r, True, 'edit-remove'),
    'ordinary.stage-type-edit-rewrite': lambda r: change(r, False, 'edit-rewrite'),
}
