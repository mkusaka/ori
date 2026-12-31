"""Controlled helper inventories for both forms of help --all."""
import os

from . import step


def verbose(r, *options):
    for args in options:
        yield step('help', '-a', '--no-external-commands', *args.split())


def aliases(r, case):
    r.setup('config', 'alias.zz', '!: >invoked')
    r.setup('config', 'alias.Mixed.command', 'status')
    r.setup('config', '--add', 'alias.zz', 'second\nline')
    r.setup('config', 'alias.empty', '')
    fixed = ('help', '--all', '--no-external-commands')
    if case == 'order':
        yield from verbose(r, '', '--no-aliases', '--no-aliases --aliases', '--aliases --no-aliases')
        yield step('-c', 'alias.zz=last', *fixed)
    elif case == 'width':
        yield step('-c', 'alias.much-longer-than-any-of-the-builtins.command=status', *fixed)
        yield step('-c', 'alias.表.command=show', '-c', 'alias.e\u0301.command=log', *fixed)
        yield step('-c', os.fsdecode(b'alias.X\xff.command=raw\xfe'), *fixed)
    elif case == 'bare':
        yield step('-c', 'alias.bad', *fixed)
        yield step('-c', 'alias.bad', *fixed, '--no-aliases')
    else:
        r.write('sub/file', b'keep\n')
        path = r.root / '.git/config'
        original = path.read_bytes()
        broken = original + b'[alias]\n bad\n'
        path.write_bytes(broken)
        yield step(*fixed)
        yield step('-C', 'sub', *fixed)
        yield step('-C', 'sub', 'help', '--aliases-for-completion')
        assert path.read_bytes() == broken
        path.write_bytes(original)
    assert not (r.root / 'invoked').exists()


def inventory(r, case, width=80):
    r.setup('config', 'alias.custom', '!: >invoked')
    r.setup('config', 'column.help', 'plain')
    for file in ('bin/git-local', 'other/git-local', 'other/git-status', 'other/git-custom',
                 'other/git-echo.exe', 'other/git-one--two', 'other/git-表', 'more/git-custom',
                 'more/git-another', 'sub/bin/git-child', 'sub/other/git-other'):
        r.write(file, b'#!/bin/sh\n: >invoked\n').chmod(0o755)
    r.write('other/git-inert', b'not executable\n')
    (r.root / 'other/git-link').symlink_to('git-custom')
    (r.root / 'other/git-broken').symlink_to('missing')
    config = r.root / '.git/config'
    before = config.read_bytes()
    lock = r.write('.git/config.lock', b'peer')
    ino = lock.stat().st_ino
    saved = r.env.copy()
    r.env.update(PATH='other:bin:missing:more:other', GIT_EXEC_PATH='bin', COLUMNS=str(width))
    compact = ('help', '--all', '--no-verbose')
    try:
        if case == 'external':
            yield step('help', '-a')
            yield step('help', '-av', '--no-aliases')
            yield step('help', '--all', '--no-external-commands', '--external-commands')
            yield step('help', '-a', '--external-commands', '--no-external-commands')
        elif case == 'cwd':
            yield step('-C', 'sub', 'help', '--all')
            yield step('-C', 'sub', *compact)
            yield step('-C', 'sub', '--list-cmds=main,others')
        elif case == 'empty':
            r.env['PATH'] = 'missing'
            yield step('help', '-a')
            yield step(*compact)
        elif case == 'outside':
            r.cwd = r.base
            yield step('-c', 'alias.only=version', 'help', '-a')
            yield step(*compact)
        elif case == 'global-help':
            yield step('-h', '-a')
            yield step('--help', '--all', '--no-aliases')
            yield step('--help', '-a', '--no-verbose')
        elif case == 'raw':
            r.env['GIT_EXEC_PATH'] = os.fsdecode(b'missing-\xff')
            yield step('help', '-a')
            yield step(*compact)
            yield step('--list-cmds=others')
        elif case == 'switches':
            yield step(*compact, '--no-external-commands', '--no-aliases')
            yield step(*compact, '--verbose')
            yield step('help', '--no-verbose', '-a')
        elif case == 'bad':
            yield step('-c', 'column.help=row,bad,always', *compact)
            yield step('-c', 'column.ui', *compact)
            yield step('-c', 'column.help=bad', 'help', '-a')
        elif case == 'global':
            r.env['GIT_CONFIG_GLOBAL'] = str(r.write('global', b'[column]\n help = row\n'))
            yield step(*compact)
            yield step('-c', 'column.ui=plain', *compact)
            r.write('global', b'[column]\n help = bad\n')
            yield step(*compact)
        else:
            yield step(*compact)
            for mode in case:
                yield step('-c', 'column.help=' + mode, *compact)
    finally:
        r.cwd = r.root
        r.env.clear()
        r.env.update(saved)
    assert lock.stat().st_ino == ino and lock.read_bytes() == b'peer'
    assert config.read_bytes() == before
    assert not any((base / 'invoked').exists() for base in (r.root, r.root / 'sub', r.base))
    lock.unlink()


cases = {
    'tools.all-sections': lambda r: verbose(r, '--no-aliases', '--no-aliases --verbose', '--all'),
    'tools.all-alias-order': lambda r: aliases(r, 'order'),
    'tools.all-alias-width': lambda r: aliases(r, 'width'),
    'tools.all-alias-bare': lambda r: aliases(r, 'bare'),
    'tools.all-alias-file': lambda r: aliases(r, 'file'),
    'tools.all-external': lambda r: inventory(r, 'external'),
    'tools.all-cwd': lambda r: inventory(r, 'cwd'),
    'tools.all-empty': lambda r: inventory(r, 'empty'),
    'tools.all-outside': lambda r: inventory(r, 'outside'),
    'tools.all-global-help': lambda r: inventory(r, 'global-help'),
    'tools.all-raw': lambda r: inventory(r, 'raw'),
    'tools.all-switches': lambda r: inventory(r, 'switches'),
    'tools.all-invalid': lambda r: inventory(r, 'bad'),
    'tools.all-global': lambda r: inventory(r, 'global'),
    'tools.all-columns': lambda r: inventory(r, ('column', 'plain', 'never', 'auto', 'row')),
    'tools.all-narrow': lambda r: inventory(r, ('row', 'dense', 'row,dense'), 31),
    'tools.all-wide': lambda r: inventory(r, ('column', 'row', 'dense', 'row,dense'), 120),
    'tools.all-dense': lambda r: inventory(r, ('dense', 'column,dense', 'row,dense', 'row,dense,nodense'), 64),
}
