import os
import random

from . import seed, step


def fork(r):
    seed(r)
    r.setup('branch', 'topic')
    r.setup('mv', 'a', 'odd\tfile')
    r.setup('commit', '-qm', 'rename')
    r.setup('switch', '-q', 'topic')
    r.write('binary', b'\0binary\r\n')
    r.setup('add', 'binary')
    r.setup('commit', '-qm', 'side')
    r.setup('switch', '-q', 'main')
    r.setup('merge', '--no-ff', 'topic', '-qm', 'merge')
    r.setup('tag', '-am', 'inner', 'inner', 'HEAD^1')
    r.setup('tag', '-am', 'outer', 'outer', 'inner')
    r.setup('pack-refs', '--all')
    r.setup('branch', 'loose', 'HEAD^2')


def revisions(r):
    fork(r)
    for args in [('-1',), ('--parents',), ('--children',), ('--abbrev=4',), ('--no-abbrev',), ('--objects',)]:
        yield step('rev-list', '--abbrev-commit', *args, 'HEAD')
    for args in [('HEAD',), ('--all',), ('outer',), ('HEAD^..HEAD',), ('--count', 'HEAD'),
                 ('--no-object-names', 'HEAD'), ('-1', 'HEAD'), ('--left-right', 'topic...main'),
                 ('HEAD', '--', 'binary'), ('HEAD', '--', 'a'), ('HEAD', '--', 'odd\tfile'),
                 ('HEAD^..HEAD', '--', 'binary'), ('--left-right', '--count', 'topic...main')]:
        yield step('rev-list', '--objects', *args)
    for flag in ('--date-order', '--author-date-order', '--topo-order', '--first-parent',
                 '--reverse', '--merges', '--no-merges', '--max-parents=0', '--min-parents=2',
                 '--since=@1699999999', '--until=@1699999999'):
        yield step('rev-list', flag, 'HEAD')
    for args in [('--all',), ('--branches', '--not', 'topic'), ('--tags',),
                 ('--branches=t*',), ('--tags=out*',), ('--branches=main',),
                 ('HEAD^1..',), ('HEAD', '^topic'), ('HEAD^!',), ('HEAD^@',),
                 ('--left-right', 'outer...topic'), ('--left-right', '--count', 'topic...outer'),
                 ('--ancestry-path', 'HEAD~2..HEAD'), ('--skip=1', '-n', '2', 'HEAD'),
                 ('--max-count=1', '--count', 'HEAD'), ('-2', 'HEAD'), (':/side',),
                 ('HEAD', '--', 'binary'), ('--full-history', 'HEAD', '--', 'odd\tfile'),
                 ('--simplify-merges', 'HEAD', '--', 'a')]:
        yield step('rev-list', *args)
    r.setup('switch', '--detach', '-q')
    r.setup('commit', '--allow-empty', '-qm', 'detached')
    yield step('rev-list', '--all')


def pretty_more(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'Longer example\n\nFrom body\n>From next\n\nCo-authored-by: Person <a@b>\nReviewed-by: Bob\n')
    r.setup('tag', 'v1')
    r.setup('branch', 'other')
    for fmt in ['mboxrd', 'email', '%S %<(8,trunc)%s %>(8,ltrunc)%s %><(8,mtrunc)%s',
                '%(decorate)', '%(decorate:prefix=,suffix=,tag=,separator=%x2C,pointer=->)',
                '%(decorate:prefix=[,suffix=],separator=; ,pointer=:,tag=@)',
                '%<(7)%an|%>(7)%an|%><(7)%an', '%(trailers)', '%(trailers:key=Reviewed-by,valueonly)',
                '%(trailers:separator=%x2C,keyonly)', '%<(10)%h|%>|(24)%s', '%w(10,1,2)%s',
                '%w(9)%s%w(0)%n%an', '%gD %gd %gs %gn %gN %gE', '%aQ:%Q:%Z:%xww']:
        yield step('log', '--format='+fmt, '-1')


def globs(r):
    seed(r)
    for path in ['top.rs', 'lib/src/mod.rs', 'lib/notes', 'doc/example.txt']:
        r.write(path, b'source\n')
        r.setup('add', path)
        r.setup('commit', '-qm', path)
    for paths in [('*.rs',), (':(glob)lib/**/*.rs',), ('lib', ':(exclude)lib/notes'),
                  (':(icase)TOP.RS',), ('lib/*',), ('*.txt', 'lib/notes')]:
        yield step('rev-list', 'HEAD', '--', *paths)
        yield step('log', '--oneline', '--', *paths)
        yield step('log', '-p', '--', *paths)
    yield step('rev-list', '--objects', 'HEAD', '--', '*.rs')


def encodings(r):
    seed(r)
    for name, text in [('CP1252', '€ café'), ('Shift_JIS', '日本語'), ('KOI8-R', 'привет'), ('ISO-8859-2', 'łódź')]:
        r.setup('-c', 'i18n.commitEncoding='+name, 'commit', '--allow-empty', '-q', '-F', '-',
                data=(text+'\n').encode(name))
        for dest in ['UTF-8', 'none', 'ISO-8859-1', 'windows-1252', 'bad-name']:
            yield step('log', '--pretty=raw', '-1', '--encoding='+dest)
        yield step('show', '--format=%e %s', '-s')


def encoded_padding(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'R\u00f8dt lys i tunnelen')
    r.setup('config', 'i18n.logOutputEncoding', 'ISO-8859-1')
    fmt = '--format=%<(8,trunc)%s/%>(8,ltrunc)%s'
    yield step('log', '-1', fmt)
    yield step('rev-list', '-1', fmt, 'HEAD')
    yield step('reflog', 'show', '-1', fmt)


def implicit_paths(r):
    seed(r)
    r.write('subdir/file', b'one\n')
    r.setup('add', 'subdir')
    r.setup('commit', '-qm', 'directory')
    r.setup('commit', '--allow-empty', '-qm', 'empty')
    for paths in [('subdir',), ('subdir/',), ('./subdir/file',), ('a', 'subdir'), ('.',), ('--', '.')]:
        yield step('rev-list', 'HEAD', *paths)
    r.cwd = r.root/'subdir'
    yield step('rev-list', 'HEAD', '.')
    yield step('rev-list', 'HEAD', 'file')
    yield step('rev-list', 'HEAD', '--', '../a')
    yield step('log', '--oneline', '--', '../a')
    yield step('rev-list', 'HEAD', '--', str(r.root/'a'))


def empty(r):
    yield step('rev-list', '--all')
    yield step('rev-list', '--count', '--branches')


def bases(r):
    fork(r)
    for args in [('HEAD', 'topic'), ('--all', 'outer', 'topic'),
                 ('--is-ancestor', 'topic', 'HEAD'), ('--is-ancestor', 'HEAD', 'topic'),
                 ('--octopus', 'main', 'outer', 'topic'), ('-a', 'topic', 'outer', 'main'),
                 ('--fork-point', 'main', 'topic'), ('--fork-point', 'topic')]:
        yield step('merge-base', *args)
    sibling = r.setup('commit-tree', 'HEAD^{tree}', '-p', 'topic', '-p', 'outer^{}',
                      '-m', 'other merge').strip().decode()
    yield step('merge-base', 'HEAD', sibling)
    yield step('merge-base', '--all', 'HEAD', sibling)
    r.setup('branch', '-f', 'topic', 'HEAD^1')
    yield step('merge-base', '--fork-point', 'topic', 'loose')
    root = r.setup('commit-tree', 'HEAD^{tree}', '-m', 'unrelated').strip().decode()
    yield step('merge-base', 'main', root)


def tracking(r):
    fork(r)
    r.setup('update-ref', 'refs/remotes/origin/main', 'topic')
    r.setup('symbolic-ref', 'refs/remotes/origin/HEAD', 'refs/remotes/origin/main')
    r.setup('config', 'remote.origin.url', '.')
    r.setup('config', 'remote.origin.fetch', '+refs/heads/*:refs/remotes/origin/*')
    r.setup('branch', '--set-upstream-to=origin/main', 'main')


def tree_diff(r):
    fork(r)
    for args in [('-r', 'HEAD~2', 'HEAD'), ('-r', '--name-only', '-z', 'HEAD^'),
                 ('-r', '-M', '--name-status', 'HEAD~2', 'HEAD'), ('-p', 'HEAD~2', 'HEAD'),
                 ('-p', '-M', '--stat', '--numstat', '--shortstat', 'HEAD~2', 'HEAD'),
                 ('--root', '-r', 'HEAD~2'), ('-r', '--quiet', 'HEAD^'),
                 ('-r', '--exit-code', 'HEAD^'), ('-p', '-z', '--raw', 'HEAD~2', 'HEAD'),
                 ('-r', '--no-commit-id', '--abbrev=9', 'outer'), ('--name-status', 'HEAD'),
                 ('-r', '--exit-code', 'HEAD', 'HEAD'), ('-M', '--numstat', '-z', 'HEAD~2', 'HEAD')]:
        yield step('diff-tree', *args)
    for name, data in [('foo bar', b'abc'), ('dir/a', b'\n'), ('dir/z', b'123\n456\n'),
                       ('empty', b''), ('crlf', b'a\r\nb\r\n'), ('line\nbreak', b'old\n')]:
        r.write(name, data)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'new')
    for args in [('-p',), ('--name-only',), ('--stat',), ('--raw', '--stat'), ('--shortstat',),
                 ('--no-commit-id', '--numstat', '-z'), ('--abbrev', '-r', '-z')]:
        yield step('diff-tree', *args, 'HEAD')
    r.write('dir/z', b'123\nnew\n456\n')
    r.write('crlf', b'a\nb\n')
    r.write('binary', b'\0binary2')
    r.write('foo bar', b'abc xyz\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'change')
    for args in [(), ('--name-only',), ('--name-status', '-z'), ('--raw',), ('-p', '-U0'),
                 ('-w',), ('-b',), ('--ignore-cr-at-eol',), ('--stat', '--numstat'), ('--quiet',)]:
        yield step('diff', *args, 'HEAD^', 'HEAD')
    yield step('diff', 'HEAD^', 'HEAD', '--', 'dir')
    yield step('diff', 'HEAD^..HEAD', 'dir')
    yield step('diff', 'topic...HEAD', '--', 'dir')
    for args in [(), ('--raw',), ('-R',), ('--name-only',), ('--name-status', '-z'),
                 ('--numstat', '--stat'), ('--quiet',), ('--exit-code',)]:
        yield step('diff', *args, 'HEAD^:dir/z', 'HEAD:foo bar')
    yield step('diff', '-p', 'HEAD^:dir/z', 'HEAD:dir/z')
    oid = r.setup('rev-parse', 'HEAD^:dir/z').strip().decode()
    for args in [('--full-index',), ('--raw', '-p'), ('--name-status', '-z')]:
        yield step('diff', *args, 'HEAD^:dir/z..HEAD:foo bar')
        yield step('diff', *args, 'HEAD^:dir/z', 'foo bar')
        yield step('diff', *args, oid, 'foo bar')
    yield step('diff', '-R', 'HEAD^', 'HEAD')
    yield step('diff-tree', '--name-only', 'HEAD^', 'HEAD')


def diff_outputs(r):
    seed(r)
    r.write('a', b'one two\nline\nlast\n')
    r.setup('commit', '-qam', 'before')
    r.write('a', b'one  two\nline \n\nlast changed\n')
    r.setup('commit', '-qam', 'after')
    r.write('a', b'one two\nline\nlast\n')
    # Exercise the same renderer through each driver, including plumbing
    # where the default format, object IDs and exit status differ.
    for cmd, revs in [('diff-tree', ['HEAD^', 'HEAD']), ('diff-index', ['HEAD']),
                      ('diff-files', []), ('diff', [])]:
        for opts in [('--raw', '-z'), ('--name-only',), ('--name-status', '-z'),
                     ('--stat',), ('--numstat',), ('--shortstat',), ('-p', '-U1'),
                     ('-M', '--name-status'), ('-C', '-p'), ('--exit-code',),
                     ('--quiet',), ('-p', '--ignore-all-space'), ('-p', '--ignore-space-change'),
                     ('-p', '--ignore-space-at-eol'), ('-p', '--ignore-cr-at-eol'),
                     ('-p', '--ignore-blank-lines')]:
            yield step(cmd, *opts, *revs, '--', 'a')


def rename_matrix(r):
    for i in range(8):
        r.write(f'old{i}', (f'{i}keep\n' * (10 if i < 4 else 100) + 'last\n').encode())
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('branch', 'edit')
    for i in range(8):
        path = r.root / f'old{i}'
        r.write(f'new{i}', b'first\n' + path.read_bytes())
        path.unlink()
    r.setup('add', '-A')
    r.setup('commit', '-qm', 'rename')
    r.setup('switch', '-q', 'edit')
    for i in range(8):
        path = r.root / f'old{i}'
        r.write(path.name, path.read_bytes() + b'changed\n')
    r.setup('commit', '-qam', 'edit')
    for limit in (7, 8, 0):
        yield step('diff', '--name-status', '-M', f'-l{limit}', 'main^', 'main')
        yield step('-c', f'merge.renameLimit={limit}', 'merge-tree', '--write-tree', 'main', 'edit')


def copy_diff(r):
    seed(r)
    r.write('b', b'first\n')
    r.write('a', b'second\n')
    r.setup('add', 'a', 'b')
    r.setup('commit', '-qm', 'copy')
    for opts in [('--name-status',), ('--numstat', '-z'), ('-p',), ('--stat',), ('--raw', '-z')]:
        yield step('diff', '-C', *opts, 'HEAD^', 'HEAD')
    source = b''.join(b'line %04d\n' % i for i in range(50))
    r.write('source', source)
    r.setup('add', 'source')
    r.setup('commit', '-qm', 'source')
    (r.root/'source').unlink()
    for edits in (0, 1):
        r.write('source.1', source.replace(b'0000', b'EDIT', edits))
        r.write('source.2', source.replace(b'001', b'xyz', edits*4))
        r.setup('add', '-A')
        yield step('diff-index', '-C', '-p', '-U0', 'HEAD')
        yield step('diff', '--cached', '-C', '--name-status', '-z')
        yield step('diff', '--cached', '--name-status')
        yield step('diff', '--cached', '--raw', '-z')
        yield step('diff', '--cached', '--name-only', '--exit-code')


def embedded(r):
    seed(r)
    r.write('extra', b'')
    r.setup('add', 'extra')
    for path in ['a', 'extra']:
        (r.root/path).unlink()
        r.setup('init', '-q', '--object-format='+r.algo, path)
        r.setup('-C', path, 'commit', '--allow-empty', '-qm', 'nested')
    yield step('diff-files', '--raw', '--')
    yield step('diff-index', '--raw', 'HEAD', '--')
    yield step('diff', '--name-status')
    yield step('diff-files', '--name-only', '-z')


def gitlink_paths(r):
    seed(r)
    tip = r.setup('rev-parse', 'HEAD').strip().decode()
    r.setup('update-index', '--add', '--cacheinfo', '160000,'+tip+',sub')
    r.setup('commit', '-qm', 'unpopulated link')
    r.write('sub/a', b'old\n')
    r.write('a', b'changed but not staged\n')
    yield step('add', 'sub/a')
    yield step('-C', 'sub', 'add', '.')
    yield step('add', 'a', 'sub/a')
    yield step('add', '--force', 'sub/a')
    yield step('add', '-A', 'sub/a')
    yield step('add', 'sub/*')
    yield step('add', ':(top)sub/a')
    yield step('add', '--pathspec-from-file=-', data=b'sub/a\n')
    yield step('update-index', '--add', 'sub/a')
    blob = r.setup('rev-parse', 'HEAD:a').strip().decode()
    yield step('update-index', '--add', '--cacheinfo', '100644,'+blob+',sub/a')
    yield step('ls-files', '--stage')
    yield step('update-index', '--add', '--replace', 'sub/a')
    yield step('ls-files', '--stage')


def racy_submodule(r):
    import struct
    # Same-size edit within one filesystem tick. A child status must
    # invalidate the cached size, unless optional locks are disabled.
    setup = dirty_submodules(r)
    for _ in range(6):
        next(setup)
    r.setup('-C', 'sub', 'config', 'core.trustctime', 'false')
    index = r.root/'sub/.git/index'
    sec, ns = struct.unpack_from('>II', index.read_bytes(), 20)
    stamp = sec * 10**9 + ns
    for path in [r.root/'sub/f', index]:
        os.utime(path, ns=(stamp, stamp))
    yield step('--no-optional-locks', 'diff', '-p')
    yield step('diff', '-p')


def dirty_submodules(r):
    r.setup('init', '-q', '--object-format='+r.algo, 'sub')
    # Keep the later same-size edit outside the nested index's racy window.
    os.utime(r.write('sub/f', b'one\n'), (1577880000,) * 2)
    r.setup('-C', 'sub', 'add', 'f')
    assert b'mtime: 1577880000:0' in r.setup('-C', 'sub', 'ls-files', '--debug', 'f')
    r.setup('-C', 'sub', 'commit', '-qm', 'child')
    r.write('.gitmodules', b'[submodule "child"]\n path = sub\n')
    r.setup('add', 'sub', '.gitmodules')
    r.setup('commit', '-qm', 'parent')
    r.write('sub/untracked', b'new\n')
    for arg in [(), ('--ignore-submodules=none',), ('--ignore-submodules=untracked',)]:
        yield step('diff', *arg)
    yield step('-c', 'diff.ignoreSubmodules=none', 'diff', '--raw')
    yield step('-c', 'submodule.child.ignore=none', 'diff', '--raw')
    r.write('sub/f', b'two\n')
    for args in [('-p',), ('-R',), ('--raw',), ('--name-status', '-z'), ('--numstat',),
                 ('--shortstat',), ('--stat', '-p'), ('--quiet',), ('--exit-code',),
                 ('--ignore-submodules',), ('--ignore-submodules=dirty', '--raw'),
                 ('--ignore-submodules=untracked', '--raw'), ('--submodule=log',),
                 ('--ignore-submodules=none', '--submodule=log')]:
        yield step('diff', *args)
    for args in [('diff-files',), ('diff-index', 'HEAD'), ('diff', 'HEAD')]:
        yield step(*args, '--raw')
        yield step(*args, '--ignore-submodules=dirty', '--raw')
        yield step('-c', 'submodule.child.ignore=all', *args, '--raw')
        yield step('-c', 'diff.ignoreSubmodules=all', *args, '--raw')
    yield step('-c', 'submodule.child.ignore=all', 'diff', '--ignore-submodules=none', '--raw')
    r.setup('-C', 'sub', 'add', 'f')
    yield step('diff', '--raw')
    r.setup('-C', 'sub', 'commit', '-qm', 'second')
    r.write('sub/f', b'three\n')
    for args in [('--raw',), ('-p',), ('--stat',), ('--ignore-submodules=dirty',),
                 ('--ignore-submodules=all',), ('--ignore-submodules=none',)]:
        yield step('diff', *args)
    r.setup('add', 'sub')
    yield step('diff', '--cached', '--ignore-submodules=all', '--raw')
    yield step('-c', 'submodule.child.ignore=all', 'diff', '--cached', '--name-status')
    yield step('-c', 'diff.ignoreSubmodules=all', 'diff', '--cached', '--raw')
    yield step('-c', 'diff.submodule=log', 'diff', '--cached')
    yield step('diff', '--cached', '-R', '--submodule=log')
    yield step('diff', 'HEAD', '--submodule=log')
    r.write('.gitmodules', b'[submodule "child"]\n path = sub\n ignore = all\n')
    yield step('diff', '--cached', '--raw')
    yield step('diff', '--raw', '--', 'sub')
    yield step('-c', 'submodule.child.ignore=none', 'diff', '--name-status', '--', 'sub')
    yield step('diff', '--ignore-submodules=none', '--name-status', '--', 'sub')
    r.write('.gitmodules', b'[submodule "child"]\n path = sub\n')
    r.setup('rm', '--cached', '-f', 'sub')
    yield step('diff', '--cached', '--submodule=log')
    r.setup('commit', '-qm', 'remove')
    r.setup('add', 'sub')
    yield step('diff', '--cached', '--submodule=log')


def gitlink_diff(r):
    fork(r)
    for rev in ['HEAD^', 'topic']:
        tip = r.setup('rev-parse', rev).strip().decode()
        r.setup('update-index', '--add', '--cacheinfo', '160000,'+tip+',sub')
        r.setup('commit', '-qm', 'link')
        yield step('diff', 'HEAD^', 'HEAD')
        yield step('diff-tree', '-r', 'HEAD')
        yield step('diff', '--stat', 'HEAD^', 'HEAD')
        yield step('show', 'HEAD')


def index_paths(r):
    seed(r)
    yield step('diff', 'HEAD:a', 'HEAD:a')
    yield step('diff-index', '--patch', '--cached', 'HEAD', 'a')
    r.write('a', b'modified\n')
    r.setup('add', 'a')
    yield step('diff-index', '--patch', '--cached', 'HEAD', 'a')
    empty = r.setup('hash-object', '-t', 'tree', '--stdin').strip().decode()
    # Split index link IDs include stat data unique to each checkout;
    # compare that variant on one shared fixture instead of twin snapshots.
    yield step('diff-index', empty)
    r.write('a', b'worktree\n')
    yield step('diff-index', '--patch', '--cached', empty, 'a')
    yield step('diff-index', empty)
    yield step('diff-index', '--patch', empty)
    yield step('diff', empty, '--', 'a')


def index_diff(r):
    fork(r)
    r.setup('mv', 'odd\tfile', 'new name')
    r.write('binary', b'\0content\n')
    r.write('empty', b'')
    r.setup('add', '.')
    for args in [(), ('--name-only',), ('--raw', '-z'), ('--stat', '--numstat'), ('-p',),
                 ('-M', '--name-status'), ('-C', '-p'), ('--quiet',), ('--exit-code',)]:
        yield step('diff-index', '--cached', *args, 'HEAD')
    yield step('diff', '--cached')
    yield step('diff', '--cached', '-p', '--', 'binary')
    r.setup('checkout', '-q', '--detach', 'HEAD')
    yield step('diff', '--cached', '--raw', '-z')
    yield step('diff', '--cached', '-p', '--', 'binary')
    r.setup('repack', '-adq')
    yield step('diff', '--cached', '--name-only')


def work_diff(r):
    fork(r)
    r.write('odd\tfile', b'new\n')
    r.write('new', b'new\n')
    r.setup('add', 'new')
    r.write('file', b'ita')
    r.setup('add', '-N', 'file')
    (r.root / 'binary').unlink()
    yield step('-c', 'core.abbrev=auto', 'diff', '--raw')
    yield step('-c', 'core.abbrev=12', 'diff', '--raw')
    for cmd, rev in [('diff-files', ()), ('diff', ()), ('diff-index', ('HEAD',)), ('diff', ('HEAD',))]:
        for flags in [(), ('--raw',), ('--name-status', '-z'), ('--name-only',), ('--stat', '--shortstat'),
                      ('--numstat',), ('-p',), ('--quiet',), ('--exit-code',), ('-U0', '--full-index')]:
            yield step(cmd, *flags, *rev)
        yield step(cmd, '-p', *rev, '--', 'odd\tfile')
    r.setup('rm', '--cached', 'odd\tfile')
    yield step('diff-index', 'HEAD')
    yield step('diff', 'HEAD')


def files(r):
    yield step('ls-files', '-sz')
    fork(r)
    r.write('dir/crlf', b'a\r\nb\r\n')
    r.write('dir/café', b'text\n')
    r.write('line\nbreak', b'two\n')
    r.write('.gitignore', b'ignored*\n')
    r.setup('add', '.')
    tip = r.setup('rev-parse', 'HEAD').strip().decode()
    r.setup('update-index', '--add', '--cacheinfo', '160000,'+tip+',sub')
    r.setup('update-index', '--assume-unchanged', 'binary')
    r.setup('update-index', '--skip-worktree', 'dir/crlf')
    r.setup('update-index', '--index-version=4')
    r.write('odd\tfile', b'new\n')
    r.write('ignored.txt', b'ignored\n')
    r.write('dir/other', b'untracked\n')
    (r.root/'binary').unlink()
    for args in [(), ('-s',), ('-ct',), ('-v',), ('-dz',), ('-m',), ('-dmctv',),
                 ('-s', '--abbrev=8'), ('-o',), ('-coz',), ('-o', '--exclude-standard'),
                 ('-coz', '--exclude-standard'), ('-c', '--', 'dir'),
                 ('--error-unmatch', '--', 'binary', 'missing'),
                 ('--format=%(objectmode) %(objecttype) %(objectname) %(stage)%x09%(path)',),
                 ('-z', '--format=%(objectsize:padded)%x00%(objectsize)%x00%(path)%%')]:
        yield step('ls-files', *args)
    r.write('.gitattributes', b'dir/* label kind=text\nbinary -label\n')
    r.write('dir/.gitattributes', b'crlf kind=windows\n')
    yield step('ls-files', '-z', ':(attr:label)')
    yield step('ls-files', '--error-unmatch', ':(attr:-label)', ':(attr:kind=windows)')
    yield step('ls-files', '-oc', '--exclude-standard', ':(attr:label kind=text)')
    yield step('ls-files', ':(attr:!label)')
    r.cwd = r.root/'dir'
    yield step('ls-files', '-s')
    yield step('ls-files', '--full-name')
    yield step('ls-files', '--', '../binary', '../odd\tfile', 'crlf')


def materialized(r):
    seed(r)
    for path in ['inside/f', 'folder1/a', 'folder1/b', 'folder2/a']:
        r.write(path, b'contents\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'tree')
    for mode in ['--no-sparse-index', '--sparse-index']:
        r.setup('sparse-checkout', 'set', mode, 'inside')
        r.write('folder1/a', b'contents\n')
        yield step('ls-files', '-tcm', '--sparse')
        r.write('folder1/a', b'different\n')
        for flags in [('--modified',), ('--sparse', '--modified'), ('-tcm', '--sparse'), ('-v',), ('-d',)]:
            yield step('ls-files', *flags)
        (r.root / 'folder1/a').unlink()
        (r.root / 'folder1').rmdir()


def sparse(r):
    seed(r)
    r.write('inside/f', b'present\n')
    r.write('outside/nested/f', b'skipped\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'tree')
    r.setup('sparse-checkout', 'set', '--sparse-index', 'inside')
    for args in [(), ('-st',), ('-v', '--sparse'), ('-sz', '--sparse'), ('-m',), ('--', 'outside')]:
        yield step('ls-files', *args)


def combined(r):
    seed(r)
    r.write('a', b'start\nleft\nend\n')
    r.setup('commit', '-qam', 'left')
    r.setup('checkout', '-qb', 'right', 'HEAD^')
    r.write('a', b'start\nright\nend\n')
    r.setup('commit', '-qam', 'right')
    r.write('a', b'start\nresult\nend\n')
    r.setup('add', 'a')
    tree = r.setup('write-tree').strip().decode()
    oid = r.setup('commit-tree', tree, '-p', 'main', '-p', 'right', '-m', 'resolution').strip().decode()
    for flags in [(), ('--raw',), ('--name-status',), ('--name-only',), ('--stat', '-p')]:
        yield step('show', '--oneline', *flags, oid)
    ids = [r.setup('hash-object', '-w', '--stdin', data=b).strip().decode()
           for b in (b'base\n', b'ours\n', b'theirs\n')]
    records = ''.join(f'100644 {name} {stage}\tconflict\n' for stage, name in enumerate(ids, 1))
    r.setup('update-index', '--index-info', data=records.encode())
    for body in [b'ours\n', b'resolved\n', b'<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> other\n', b'\0binary']:
        r.write('conflict', body)
        yield step('diff-files', '-p')
        yield step('diff')
        yield step('diff', '--raw', '-p')
        yield step('diff', '--stat')
        yield step('diff', '--numstat')
        yield step('diff-files', '--shortstat')
        yield step('diff', '--cached', '--stat', '-p', '--', 'conflict')
    for stages in [(1, 2), (1, 3), (2, 3), (1, 2, 3)]:
        path = 'conflict-' + ''.join(map(str, stages))
        records = ''.join(f'100644 {ids[i-1]} {i}\t{path}\n' for i in stages)
        r.setup('update-index', '--index-info', data=records.encode())
        yield step('diff', '--', path)
        r.write(path, b'resolved\n')
        yield step('diff-files', '-p', '--', path)
        yield step('diff', '--stat', '-p', '--', path)


def unmerged(r):
    seed(r)
    ids = [r.setup('hash-object', '-w', '--stdin', data=body).strip().decode()
           for body in (b'base\n', b'ours\n', b'theirs\n')]
    records = ''.join(f'100644 {oid} {stage}\tconflict\n' for stage, oid in enumerate(ids, 1))
    r.setup('update-index', '--index-info', data=records.encode())
    r.write('conflict', b'ours\n')
    yield step('diff-files')
    yield step('diff-files', '--name-status')
    yield step('diff', '--raw')
    yield step('diff', '--quiet', '--', 'conflict')
    yield step('diff-index', '--cached', 'HEAD')
    yield step('diff', '--cached', '-p')
    for args in [('-u',), ('-sz',), ('-tv',), ('-m',), ('--format=%(stage) %(path)',)]:
        yield step('ls-files', *args)


def tabs_tags(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'sub\tject\n\nbody\ttab')
    r.setup('tag', '-a', '-m', 'annotated', 'v1')
    for rev in ['v1..v1', 'HEAD..v1', 'v1...HEAD', 'v1^...v1', 'v1^..v1']:
        yield step('rev-list', '--objects', rev)
    for fmt in ['medium', 'short', 'full', 'fuller', 'raw', 'email', 'oneline', 'format:%B']:
        yield step('show', '-s', '--pretty='+fmt)
        yield step('show', '-s', '--expand-tabs=4', '--pretty='+fmt)
    yield step('log', '--no-expand-tabs', '-1')
    yield step('show', '-s', '--pretty', '--expand-tabs=4')


def diff_config(r):
    seed(r)
    r.write('a', b'start\none\nmiddle\ntwo\nend\n')
    r.setup('commit', '-qam', 'before')
    r.write('a', b'start\nONE\nmiddle\nTWO\nend\n')
    yield step('-c', 'diff.interHunkContext=1', 'diff', '-U0')
    yield step('diff', '-U0', '--inter-hunk-context=1')
    yield step('-c', 'diff.interHunkContext=invalid', 'diff', '-U0')
    r.env['GIT_DIFF_OPTS'] = '--unified=0'
    yield step('diff-index', '-C', '-p', 'HEAD')
    del r.env['GIT_DIFF_OPTS']
    r.write('a', b'a\n'*101)
    r.write('long'*25, b'b\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'more')
    for columns in ['80', '25', '10', '120']:
        r.env['COLUMNS'] = columns
        for config in ['diff.statGraphWidth=8', 'diff.statNameWidth=12', 'diff.statNameWidth=0']:
            yield step('-c', config, 'show', '--stat', '--format=')
    yield step('-c', 'log.abbrevCommit=true', 'log', '-2')
    r.setup('mv', 'a', 'renamed')
    r.setup('commit', '-qm', 'renamed')
    yield step('-c', 'log.follow=true', 'log', '--oneline', '--', 'renamed')
    yield step('-c', 'log.follow=true', 'log', '--oneline', '--no-follow', '--', 'renamed')


def notes_fanout(r):
    seed(r)
    yield step('-c', 'notes.displayRef', 'log', '-0', '--notes')
    yield step('log', '--default', 'totally-bogus')
    yield step('log', '--default', 'HEAD', '-1')
    oid = r.setup('rev-parse', 'HEAD').strip()
    data = b'commit refs/notes/commits\ncommitter A <a@b> 1234 +0000\ndata 1\nx\n'
    r.setup('fast-import', '--quiet', data=data + b'M 100644 inline ' + oid + b'\ndata 0\n\n\n')
    yield step('log', '-1')
    yield step('log', '--format=%H%n%N')
    data += b'from refs/notes/commits^0\n'
    for path, note in [(oid, b'last'), (oid[:2]+b'/'+oid[2:], b'middle'),
                       (oid[:2]+b'/'+oid[2:4]+b'/'+oid[4:], b'first')]:
        data += b'M 100644 inline ' + path + b'\ndata <<END\n' + note + b'\nEND\n'
    r.setup('fast-import', '--quiet', data=data+b'\n')
    yield step('log', '-1')
    yield step('log', '--format=%H%n%N')
    r.setup('switch', '--detach', '-q')
    r.write('.git/rebase-merge/head-name', b'detached HEAD\n')
    r.write('.git/rebase-merge/orig-head', oid+b'\n')
    yield step('branch', '--list')


def note_refs(r):
    seed(r)
    r.setup('notes', '--ref=x', 'add', '-m', 'my note')
    yield step('-c', 'core.notesRef=refs/notes/x', 'log', '--format=%H %s%n%N')
    r.setup('notes', 'add', '-m', 'standard')
    r.setup('notes', '--ref=y', 'add', '-m', 'other')
    for config, flags in [('core.notesRef=refs/notes/x', []), ('notes.displayRef=refs/notes/x', []),
                          ('core.notesRef=refs/notes/x', ['--notes=y']),
                          ('core.notesRef=refs/notes/x', ['--notes=y', '--notes=x']),
                          ('core.notesRef=refs/notes/x', ['--no-notes'])]:
        yield step('-c', config, 'log', *flags)
        yield step('-c', config, 'log', '--format=%H %s%n%N', *flags)
    yield step('show', '--notes=x', '-s')
    yield step('log', '--pretty=raw', '--show-notes')
    yield step('show', '-s', '--show-notes=x')
    yield step('log', '--no-standard-notes', '--show-notes=x', '--standard-notes')
    yield step('log', '--show-notes=y', '--show-notes=x', '--no-standard-notes')


def full_diff(r):
    seed(r)
    r.write('b', b'unrelated\n')
    r.setup('add', 'b')
    r.setup('commit', '-qm', 'only b')
    r.write('a', b'new\n')
    r.write('b', b'changed\n')
    r.setup('commit', '-qam', 'both')
    yield step('log', '-p', '--pretty=%H', '--full-diff', '--parents', '--', 'a')
    yield step('show', '--full-diff', '--output-indicator-new=>', '--output-indicator-old=<',
               '--output-indicator-context=.', '--', 'a')


def depth_limit(r):
    path = b'a/' * 50 + b'file'
    r.setup('fast-import', '--quiet', data=b'commit refs/tags/small\ncommitter A <a@b> 1234 +0000\ndata 1\nx\nM 100644 inline ' + path + b'\ndata 1\ny\n\n')
    seed(r)
    for n in [50, 49]:
        yield step('-c', f'core.maxtreedepth={n}', 'ls-tree', '-r', 'small')
        yield step('-c', f'core.maxtreedepth={n}', 'rev-list', '--objects', 'small')
        yield step('-c', f'core.maxtreedepth={n}', 'rev-list', '--connectivity-check=incremental',
                   '--objects', 'small', '--not', 'HEAD')
    r.write('dir/one', b'one\n')
    r.setup('add', 'dir')
    r.setup('commit', '-qm', 'one')
    r.write('dir/two', b'two\n')
    r.setup('add', 'dir')
    r.setup('commit', '-qm', 'two')
    yield step('rev-list', '--connectivity-check=incremental', '--objects', 'HEAD', '--not', 'HEAD~2')
    yield step('rev-list', '--connectivity-check=incremental', '--objects', 'HEAD')


def short_history(r):
    fork(r)
    r.setup('tag', 'binary-blob', 'HEAD:binary')
    r.setup('tag', 'snapshot', 'HEAD^{tree}')
    r.setup('repack', '-adq')
    yield step('diff')
    yield step('rev-list', '--count', 'HEAD')
    r.write('.mailmap', b'Old <old@a> <test@example.org>\n' +
            b'Ignored <wrong@a> Someone <test@example.org>\n' * 200 +
            b'Correct <correct@a> Test <TEST@example.org>')
    for args in [('-1',), ('-20',), ('--parents', '--oneline'), ('-1', '--format=%ah %ch'),
                 ('-1', '--format=%x10%x10%>|(4)%x30'), ('-1', '--format=%H%<(20'),
                 ('--decorate', '--decorate-refs-exclude=tags/outer', '--oneline'),
                 ('--pretty=raw', '--no-abbrev'), ('--format=%S %s', 'main', 'topic')]:
        yield step('log', *args)
    yield step('rev-parse', ':dir/z', ':binary', ':dir/z')
    yield step('cat-file', '--batch-check', data=b':binary\n:missing\n:binary\n')
    yield step('log', '-p', '--first-parent')
    yield step('show', 'HEAD', 'HEAD^1')
    yield step('show', 'HEAD^1')
    yield step('show', '-c', 'main')
    for mode in ['--no-walk', '--no-walk=sorted', '--no-walk=unsorted']:
        yield step('log', mode, '--oneline', 'HEAD^', 'HEAD', 'HEAD^', 'topic')
    yield step('log', '--no-walk', '--graph', '--no-graph')
    yield step('reflog', '--abbrev-commit')
    yield step('for-each-ref', '--start-after=refs/heads/main', '--format=%(refname)')
    oid = r.setup('rev-parse', 'HEAD').strip()
    line = b'x' * 8188 + oid + b' ' + oid + b'a ' + oid.upper() + b'\n' + oid
    yield step('name-rev', '--annotate-stdin', data=line)
    yield step('name-rev', '--annotate-stdin', '--name-only', data=line)
    yield step('name-rev', '--annotate-stdin', data=b'x' * 8191 + b'\r\n' + oid + b'\0tail\n' + oid + b'\r\n')
    for args in [('HEAD^{tree}',), ('HEAD:binary',), ('^HEAD^{tree}', 'HEAD^{tree}'),
                 ('--count', '--all'), ('--count', '--tags'), ('--count', '--max-count=-1', 'HEAD')]:
        yield step('rev-list', '--objects', *args)


def batch_ahead(r):
    # Enough large bodies, already waiting on stdin, for the reader to work ahead.
    seed(r)
    for n in range(100):
        r.write(f'body/{n:03}', b''.join(b'%d %d\n' % (n, i * n) for i in range(900)))
    r.write('body/large', b'large\n' * 900000)
    r.setup('add', 'body')
    r.setup('commit', '-qm', 'bodies')
    rows = r.setup('ls-tree', '-r', 'HEAD', 'body').splitlines()
    ids = [row.split()[2] for row in rows]
    absent = ids[0][:-6] + b'000000'
    mixed = [*ids[:60], absent, b'HEAD', *ids[60:], b'nonsense', *ids[:40], absent.upper(), *ids[:70]]
    data = b'\n'.join(mixed) + b'\n'
    for _ in range(2):
        yield step('cat-file', '--batch', data=data)
        yield step('cat-file', '--batch=%(objecttype) %(objectname) %(rest)', '--buffer', data=data)
        yield step('cat-file', '--batch=%(objectsize) %(objectname)', '--buffer', data=data[:-1])
        yield step('cat-file', '--batch', '-Z', data=data.replace(b'\n', b'\0'))
        r.setup('repack', '-adq')
    # With one pack and nothing loose, --unordered follows the pack.
    yield step('cat-file', '--batch-all-objects', '--batch-check', '--unordered')


def blame_repeats(r):
    # Lines which repeat, before a long common end: Git cuts most of that end
    # off first, so its lines do not count when unique ones are looked for.
    import random
    seed(r)
    for number in range(30, 42):
        rng = random.Random(number)
        line = lambda: rng.choice(['}', '    }', '', '        }', f'x{rng.randrange(40)}'])
        old = [line() for _ in range(rng.randrange(20, 60))]
        new = list(old)
        for _ in range(rng.randrange(1, 5)):
            at = rng.randrange(len(new))
            new[at:at + rng.randrange(0, 6)] = [line() for _ in range(rng.randrange(0, 12))]
        end = ['}' if i % 3 else '    }' for i in range(rng.choice([0, 900, 2500]))]
        for text in (old, new):
            r.write('f', ('\n'.join(text + end) + '\n').encode())
            r.setup('add', 'f')
            r.setup('commit', '-qm', str(number), '--allow-empty')
    for args in (['-w'], ['-w', '-M1'], ['-C']):
        yield step('blame', '-s', *args, 'f')


def mapped_objects(r):
    seed(r)
    r.setup('tag', '-am', 'author Test <test@example.org>', 'example')
    r.write('.mailmap', b'Correct Name <correct@example.com> <test@example.org>\n')
    for name in ['HEAD', 'example']:
        for op in ['-p', '-s']:
            yield step('cat-file', '--use-mailmap', op, name)
            yield step('cat-file', '--mailmap', '--no-use-mailmap', op, name)
    yield step('cat-file', '--mailmap', '--batch-check', data=b'HEAD\nexample\nHEAD:a\n')
    yield step('cat-file', '--mailmap', '--batch', data=b'HEAD\nexample\nHEAD:a\n')
    commands = b'info HEAD\nmailmap yes\ncontents HEAD\ninfo example\nmailmap no\ncontents example\n'
    yield step('cat-file', '--batch-command', data=commands)
    yield step('cat-file', '--batch-command', '--buffer', data=commands+b'flush\n')
    yield step('cat-file', '--batch-command', data=b'mailmap maybe\n')


def mailmap_config(r):
    seed(r)
    r.write('aliases', b'Correct <correct@a> Test <test@example.org>\n')
    r.setup('add', 'aliases')
    r.setup('commit', '-qm', 'aliases')
    r.write('.mailmap', b'Other <other@b> Test <test@example.org>\n')
    for source in ['mailmap.file=aliases', 'mailmap.blob=HEAD:aliases', 'mailmap.blob=bogus', 'mailmap.file=missing']:
        yield step('-c', source, 'log', '-1', '--format=%aN %aE %cN %cE %an %ae')
        yield step('-c', source, 'show', '-s', '--format=fuller')


def exclude_files(r):
    r.write('whitespace/untracked', b'')
    slash = '\\'
    for names, patterns in [([''], ['   ']), (['  '], [r'\ \ ']),
            ([' 1  ', ' 2 '+slash*2, ' 3 '+slash*2, ' 4   '+slash+' ',
              ' 5 '+slash+' '+slash+' ', ' 6 '+slash+'a'+slash],
             [' 1 '+slash+'    ', ' 2 '+slash*4, ' 3 '+slash*4+' ',
              ' 4   '+slash*3+'    ', ' 5 '+slash*2+' '+slash*3+'   ',
              ' 6 '+slash*2+'a'+slash*2])]:
        for name in names:
            r.write('whitespace/trailing'+name, b'')
        r.write('ignore', ''.join('whitespace/trailing'+p+'\n' for p in patterns).encode())
        yield step('ls-files', '-o', '-X', 'ignore', 'whitespace')
        for name in names:
            (r.root/('whitespace/trailing'+name)).unlink()
    r.write('whitespace/hidden/file', b'')
    r.write('ignore', b'hidden/\n')
    yield step('ls-files', '-oXignore', 'whitespace')
    yield step('ls-files', '-o', '--exclude-from=ignore', 'whitespace')


def refresh_index(r):
    seed(r)
    r.write('b', b'second\n')
    r.setup('add', 'b')
    r.setup('commit', '-qm', 'second')
    for args in [('diff', '--name-only', '-z'), ('diff', '--name-only', '--', 'a'),
                 ('diff', 'HEAD'), ('diff', '--quiet'), ('diff', '--exit-code'),
                 ('--no-optional-locks', 'diff', '--name-only'),
                 ('-c', 'diff.autoRefreshIndex=false', 'diff', '--name-only')]:
        r.setup('read-tree', 'HEAD')
        yield step(*args)
        yield step('diff-files', '--name-only', '-z')
    r.setup('read-tree', 'HEAD')
    r.write('a', b'dirty\n')
    yield step('diff', '--name-only', '--', 'a')
    yield step('diff-files', '--name-only')
    yield step('diff', '--name-only', '-z')
    yield step('diff-files', '--name-only')
    ids = [r.setup('hash-object', '-w', '--stdin', data=b).strip().decode()
           for b in [b'base', b'ours', b'theirs']]
    records = ''.join(f'100644 {oid} {n}\tconflict\n' for n, oid in enumerate(ids, 1))
    r.setup('update-index', '--index-info', data=records.encode())
    for body in (b'ours', b'resolution'):
        r.write('conflict', body)
        for flag in ('--name-only', '--name-status', '--raw'):
            yield step('diff', flag, '-z', '--', 'conflict')


def stale_stat(r):
    seed(r)
    r.setup('rm', '--cached', '-q', 'a')
    r.setup('read-tree', 'HEAD')
    for args in [('diff-files',), ('diff-files', '--name-only'), ('diff-files', '--quiet'),
                 ('diff-index', 'HEAD', '--', 'a'), ('diff-files', '-p')]:
        yield step(*args)
    r.write('a', b'staged\n')
    r.setup('add', 'a')
    r.write('a', b'work\n')
    for args in [(), ('-R',), ('--cached',), ('HEAD',), ('--default-prefix',), ('--no-prefix',)]:
        yield step('-c', 'diff.mnemonicprefix=true', 'diff', *args)


def coverage(r):
    tracking(r)
    r.setup('branch', 't')
    for flag in ['--abbrev', '--abbrev=0', '--no-abbrev', '--abbrev=36']:
        yield step('branch', '-v', '--list', flag, 't')
    yield step('branch', '--sort=-refname', '--no-sort', '--sort=refname')
    yield step('-c', 'branch.sort=-refname', 'branch', '--no-sort')
    yield step('branch', '--forked', 'origin/*', '--format=%(refname:short)')
    yield step('branch', '--forked', 'origin/main', '--format=%(refname:short)')
    yield step('branch', '--forked', 'origin', '--format=%(refname:short)')
    yield step('branch', '--forked', 'origin/*', 'm*', '--format=%(refname:short)')
    yield step('branch', '--forked', 'origin/*', '--forked', 'topic', '--format=%(refname:short)')
    yield step('log', '-g', '--format=%gd %H %gs', '-2', 'HEAD')
    yield step('diff-tree', '-s', '--format=%s', 'HEAD')
    yield step('diff-tree', '-s', '--format=%s', 'HEAD^')
    yield step('diff-tree', '-s', '--format=%s', 'HEAD^^')
    yield step('rev-list', '--stdin', data=b'HEAD\n^topic\n')
    yield step('rev-list', '--stdin', '--count', data=b'HEAD\n')
    yield step('rev-list', '--objects', '--quiet', 'HEAD')
    for name in ['ab', 'cd', 'ef', 'gg', 'hh', 'jj', 'kk', 'll', 'mm', 'nn', 'pp', 'qq', 'rr']:
        r.setup('branch', name)
    yield step('branch', '--column=column')
    args = ['rev-list', '--objects', '--stdin', '--not', '--exclude-hidden=fetch', '--all',
            '--alternate-refs', '--quiet', '--connectivity-check=full']
    tree = r.setup('rev-parse', 'HEAD^{tree}').strip().decode()
    tip = r.setup('commit-tree', tree, '-p', 'HEAD', '-m', 'incoming')
    yield step(*args, data=tip)
    yield step(*args, data=r.setup('rev-parse', 'HEAD'))
    yield step(*args, data=b'f'*(len(tip.strip()))+b'\n')


def branches(r):
    yield step('-c', 'branch.autoSetupRebase=bogus', 'branch')
    yield step('-c', 'branch.sort=bad-sort', 'branch')
    yield step('branch', '--show-current')
    yield step('branch', '--list')
    tracking(r)
    for args in [(), ('--show-current',), ('--list', '*o*'), ('-a',), ('-r',), ('-v',), ('-vv',),
                 ('-avv',), ('-rvv',), ('-a', '--list', 'origin/*'), ('--sort=-refname',),
                 ('--merged', 'topic'), ('--contains=HEAD',), ('--points-at', 'topic'),
                 ('--format=%(HEAD)%(refname:short)%00%(upstream:short)%(upstream:track)',),
                 ('-a', '--format=%(refname) %(symref) %(objectname:short) %(subject)')]:
        yield step('branch', *args)
    r.setup('switch', '--detach', '-q', 'topic')
    yield step('branch', '--show-current')
    yield step('branch', '-avv')
    yield step('branch', '--format=%(HEAD)%(refname) %(subject)')
    r.setup('commit', '--allow-empty', '-qm', 'detached')
    yield step('branch', '--list')
    r.setup('switch', '--detach', '-q', 'HEAD~1')
    yield step('branch', '-v')
    r.write('.git/BISECT_LOG', b'git bisect start\n')
    r.write('.git/BISECT_START', b'main\n')
    yield step('branch')
    r.write('.git/BISECT_START', r.setup('rev-parse', 'HEAD'))
    yield step('branch', '-v')
    r.write('.git/rebase-merge/head-name', b'refs/heads/topic\n')
    yield step('branch')


def ref_pages(r):
    seed(r)
    updates = ''.join(f'create refs/heads/page/{i:04} HEAD\n' for i in range(520))
    r.setup('update-ref', '--stdin', data=updates.encode())
    r.setup('pack-refs', '--all')
    r.setup('symbolic-ref', 'refs/heads/alias', 'refs/heads/page/0519')
    yield step('for-each-ref', '--format=%(refname)%00%(symref)%00%(objectname)')
    yield step('for-each-ref', '--sort=-refname', '--count=10', '--format=%(refname:short)')
    yield step('rev-list', '--branches=page/*', '--count')


def references(r):
    yield step('for-each-ref')
    tracking(r)
    yield step('for-each-ref')
    for fmt in ['%(refname)%00%(symref)%00%(objectname)%00%(*objectname)',
                '%(HEAD) %(refname:short) %(symref:short) %(objectname:short) %(*objectname:short=9)',
                '%(refname:lstrip=2) %(refname:rstrip=-2) %(objecttype) %(objectsize) %(*objecttype)',
                '%(authorname) %(authoremail:trim) %(committeremail) %(authordate:unix) %(creator)',
                '%(taggername) %(taggerdate:raw) %(tag) %(type) %(object) %(*subject)',
                '%(creatordate) %(committerdate:short) %(authordate:iso) %(taggerdate:iso-strict)',
                '%(upstream) %(upstream:short) %(upstream:track) %(upstream:trackshort)',
                '%(upstream:remotename) %(upstream:remoteref) %(worktreepath)',
                '%(tree) %(parent:short) %(subject) %(body) %(contents:size) %(contents)',
                '%(numparent)|%(raw:size)|%(raw)',
                '%(if)%(HEAD)%(then)current%(else)%(refname:short)%(end)%%',
                '%(if:equals=tag)%(objecttype)%(then)%(tag)%(else)%(refname:strip=1)%(end)']:
        yield step('for-each-ref', '--format='+fmt)
    for args in [('--sort=-refname', '--count=3'), ('--sort=objectsize', 'refs/heads/'),
                 ('--sort=-refname', '--sort=-committerdate'), ('--sort=creatordate', 'refs/tags'),
                 ('--points-at', 'HEAD^1'), ('--points-at=inner',), ('--merged=topic',),
                 ('--contains', 'topic'), ('--no-contains=HEAD',), ('--no-merged', 'topic'),
                 ('--contains=HEAD', 'refs/heads/*'), ('--omit-empty', '--format=%(symref)')]:
        yield step('for-each-ref', *args)
    r.setup('switch', '--detach', '-q')
    yield step('for-each-ref', '--format=%(HEAD)%(refname)', 'refs/heads')
    for i, body in enumerate([b'abc', b'abc\0tail', b'abc\n', b'']):
        oid = r.setup('hash-object', '-w', '--stdin', data=body).strip().decode()
        r.setup('update-ref', f'refs/myblobs/blob{i}', oid)
    for test in ['equals', 'notequals']:
        fmt = f'%(if:{test}=abc)%(raw)%(then)%(refname)%(else)no%(end)'
        yield step('for-each-ref', '--format='+fmt, 'refs/myblobs/')
    yield step('for-each-ref', '--sort=raw:size', '--format=%(refname)|%(raw)', 'refs/myblobs/')
    for n in ('1', '10', '2', '02'):
        r.setup('branch', 'series'+n, 'HEAD^')
    for order in ('version:refname', '-v:refname'):
        yield step('for-each-ref', '--sort='+order, '--format=%(refname:strip=2)', 'refs/heads/series*')
    for pattern in ('refs/heads/series*', 'refs/heads', 'refs/myblobs'):
        yield step('for-each-ref', '--format=%(is-base:HEAD) %(is-base:topic) %(refname)', pattern)


def colours(r):
    tracking(r)
    r.setup('tag', 'release')
    for args in [('--oneline', '--decorate'), ('--format=reference',), ('--format=%C(auto)%h%d %s',),
                 ('--format=%Cred%h%Creset %C(green)%s',), ('--pretty=medium',), ('-p', '--stat')]:
        yield step('log', '--color=always', '-3', *args)
    for opt in ['-v', '-a', '-avv']:
        yield step('branch', '--color=always', opt)
    yield step('-c', 'color.ui=always', 'log', '-1', '--no-color')
    yield step('-c', 'color.diff.commit=blue', 'log', '--color', '--oneline', '-1')
    yield step('diff', '--color=always', '--stat', 'HEAD^', 'HEAD')
    r.write('odd\tfile', b'one\ntwo\nno newline')
    yield step('diff', '--color', '--stat', '-p')
    yield step('diff', '--color=auto')


def log_dates(r):
    fork(r)
    for args in [(), ('--oneline',), ('--format=%s',), ('--stat',), ('--stat', '-p'), ('--name-only',)]:
        yield step('show', *args, 'HEAD')
    for date in ['short', 'rfc2822', 'iso-strict', 'relative', 'local', 'iso-local', 'format:%Y%m%d-%H:%M:%S']:
        yield step('log', '--date='+date, '--format=%ar|%ad|%cr', '-1')


def log_show(r):
    fork(r)
    for args in [(), ('-10',), ('--oneline', '--decorate'), ('--oneline', '--all', '--decorate'),
                 ('--abbrev-commit', '--date=iso'), ('--pretty=raw',), ('--pretty=full',),
                 ('--pretty=fuller',), ('--pretty=short',), ('--pretty=reference',), ('--pretty=email', '-1'),
                 ('--pretty=oneline',), ('--format=%H%x00%h %P %p %T %t%n%s',),
                 ('--format=%an <%ae> %at %aD %ai %aI %as %cn %ce %cd %ct %cs',),
                 ('--pretty=format:%h %d %s %D',), ('--format=%B', '-z'), ('--oneline', '--', 'binary'),
                 ('-p',), ('--stat',), ('--oneline', '--stat'), ('--format=%s', '-p'),
                 ('--oneline', '--first-parent', '-2'), ('--format=%s', '--reverse', 'HEAD~2..HEAD')]:
        yield step('log', *args)
    for args in [('HEAD^',), ('--stat', 'HEAD^'), ('--oneline', 'HEAD^'), ('-s', 'HEAD'),
                 ('outer',), ('HEAD:binary',), ('HEAD:',), ('--format=%h%x00%s', 'HEAD^')]:
        yield step('show', *args)
    yield step('log', '--oneline', '--follow', '--', 'odd\tfile')
    yield step('log', '--follow', '-p', '--', 'odd\tfile')
    yield step('log', '--follow', '--name-status', '--', 'binary')
    r.setup('notes', 'add', '-m', 'one note', 'HEAD')
    yield step('log', '-2')
    yield step('log', '--format=%s%n%N', '-2')
    yield step('log', '--no-notes', '-2')
    r.write('.mailmap', b'Other <x@e> Test <test@example.org>\n')
    yield step('log', '-1')
    yield step('log', '--no-mailmap', '-1')
    yield step('log', '--format=%an %aN %ae %aE %cN %cE', '-1')
    r.setup('-c', 'i18n.commitEncoding=ISO-8859-1', 'commit', '--allow-empty', '-q', '-F', '-',
            data=b'caf\xe9\n\nbody\n')
    for args in [(), ('--format=%e %s',), ('--pretty=raw',), ('--encoding=none', '--pretty=raw'),
                 ('--encoding=ISO-8859-1', '--format=%e %s')]:
        yield step('log', '-1', *args)


def official_output(r):
    seed(r)
    yield step('for-each-ref', '--format=%(objectname:short=0)')
    empty = r.setup('hash-object', '-t', 'tree', '--stdin').strip().decode()
    yield step('diff-tree', empty, 'HEAD')
    yield step('diff-tree', 'HEAD', empty)
    r.setup('switch', '--detach', '-q', 'HEAD')
    yield step('branch')
    r.setup('switch', '-q', 'main')
    r.setup('tag', 'main')
    yield step('-c', 'core.warnAmbiguousRefs=false', 'for-each-ref', '--format=%(refname:short)')
    for i, msg in enumerate([b'', b'one\n', b'title\n\n  body\n']):
        raw = (b'object '+r.setup('rev-parse', 'HEAD') + b'type commit\ntag demo\n'
               b'tagger Test <test@example.org> 1700000000 +0000\n\n' + msg +
               b'-----BEGIN PGP SIGNATURE-----\nmock\n-----END PGP SIGNATURE-----\n')
        tag = r.setup('hash-object', '-t', 'tag', '-w', '--stdin', data=raw).strip().decode()
        r.setup('update-ref', f'refs/tags/signed{i}', tag)
    yield step('for-each-ref', '--format=%(subject)|%(body)|%(contents:body)|%(contents:signature)', 'refs/tags/signed*')
    r.write('d/e', b'hello\n')
    r.setup('add', 'd/e')
    r.setup('commit', '-qm', 'add file')
    # Re-add both paths so the index does not carry the pre-rename ctime.
    (r.root / 'd/e').unlink()
    r.write('d/f/e', b'hello\n')
    r.setup('add', '-A', 'd')
    r.setup('commit', '-qm', 'move file')
    yield step('diff', '-M', '--stat', 'HEAD^', 'HEAD')
    yield step('diff', '-U', 'HEAD^..HEAD')
    r.env['GIT_PRINT_SHA1_ELLIPSIS'] = 'yes'
    yield step('diff-tree', '--abbrev', '-r', 'HEAD')
    r.write('binfilë', b'\1\0' + b' ' * 1024)
    r.write('tëxtfilë', b'1\n' * 10000)
    r.setup('add', 'binfilë', 'tëxtfilë')
    yield step('-c', 'core.quotePath=false', 'diff', '--cached', '--stat', 'binfilë', 'tëxtfilë')


def random_walk(r):
    rng = random.Random(17301)
    stream = []
    for i in range(1, 33):
        stream.extend([f'commit refs/heads/r{i}', f'mark :{i}',
                       f'committer Test <test@example.org> {1700000000+i} +0000',
                       'data 1', 'x'])
        if i > 1:
            parent = rng.randrange(max(1, i-4), i)
            stream.append(f'from :{parent}')
            if i > 3 and rng.randrange(2):
                other = rng.randrange(1, i)
                if other != parent:
                    stream.append(f'merge :{other}')
        stream.extend([f'M 100644 inline f{rng.randrange(3)}', 'data 1', chr(65+i%26), ''])
    r.setup('fast-import', '--quiet', data=('\n'.join(stream)+'\n').encode())
    # Four disjoint seeds, 50 comparisons per storage kind.
    rng.seed(17302 + 2 * (r.algo == 'sha256') + (r.root / '.git/reftable').is_dir())
    for i in range(50):
        a, b = rng.sample(range(10, 33), 2)
        order = rng.choice(['--date-order', '--topo-order', '--author-date-order', '--reverse'])
        select = rng.choice(['--first-parent', '--count', '--left-right', '--no-merges', '--merges'])
        limit = f'-{rng.randrange(1, 15)}'
        if i % 5 == 0:
            yield step('rev-list', order, select, limit, f'r{a}...r{b}')
        elif i % 5 == 1:
            yield step('log', order, limit, rng.choice(['--oneline', '--format=%h %s', '--pretty=fuller']), f'r{a}')
        elif i % 5 == 2:
            yield step('diff-tree', '-r', rng.choice(['--name-status', '--raw', '-p', '--stat', '--numstat']),
                       rng.choice(['-M', '-C', '--no-renames']), f'r{a}', f'r{b}')
        elif i % 5 == 3:
            yield step('merge-base', rng.choice(['--all', '--is-ancestor']), f'r{a}', f'r{b}')
        else:
            yield step('for-each-ref', f'--count={a}', rng.choice(['--sort=refname', '--sort=-committerdate']),
                       rng.choice(['--format=%(refname:short)', '--format=%(objectname) %(subject)']))


def real_calls(r):
    """Differences that random calls on real repositories showed."""
    seed(r)
    lines = [f'line {i}\n'.encode() for i in range(40)]
    lines[0] = ('f ' + 'é' * 38 + ' é x\n').encode()
    r.write('lib/t', b''.join(lines))
    r.write('zbin', b'\0line 1\n')
    r.setup('add', 'lib/t', 'zbin')
    r.setup('commit', '-qm', 'base')
    r.setup('switch', '-qc', 'side')
    # Two changes near each other: one combined hunk must not swallow both.
    lines[10] = b'side\n'
    r.write('lib/t', b''.join(lines))
    r.setup('commit', '-qam', 'Merge side')
    r.setup('switch', '-q', 'main')
    theirs = list(lines)
    # The long first line heads the hunk of this change.
    theirs[2], theirs[10], theirs[15] = b'early\n', b'main\n', b'removed later\n'
    r.write('lib/t', b''.join(theirs))
    r.setup('commit', '-qam', 'main', '--author', 'Zoë Ärger <z@example.org>')
    r.setup('merge', '-q', '--no-ff', '-s', 'ours', '--no-commit', 'side')
    theirs[10], theirs[15] = b'both\n', b'line 15\n'
    r.write('lib/t', b''.join(theirs))
    r.setup('commit', '-qam', 'Merge branch side')
    for args in [('--cc',), ('-c', '-U0'), ('-U1',), ('--relative-date',), ('--binary', '-1'), ('--compact-summary',),
                 ('--indent-heuristic', '--ita-invisible-in-index')]:
        yield step('show', *args)
    for args in [('--word-diff', '-2'), ('--binary', '-2'), ('--graph', '--merges', '--oneline'),
                 ('--graph', '--no-merges'), ('--simplify-by-decoration', '--stat'), ('-p', '-I^$'), ('-p', '-I[^e]'), ('-w', '-p'),
                 ('--date=format:%c|%x|%X|%r|%Z', '-1'), ('--date=format-local:%c %Z', '-1')]:
        yield step('log', *args)
    for args in [('-n2', 'HEAD'), ('-sn2', 'HEAD'), ('HEAD', '--', 'l*/t')]:
        yield step('shortlog', *args)
    for args in [('-c', 'HEAD'), ('--cc', '--name-only', 'HEAD'), ('--stat-name-width=9', '--name-status', 'HEAD~1')]:
        yield step('diff-tree', *args)
    yield step('grep', '-C1', 'line 1')
    yield step('grep', '-p', '-C1', 'line 3')
    yield step('blame', 'lib/t')
    yield step('blame', '--reverse', 'HEAD~2..HEAD', '--', 'lib/t')
    for fmt in ['%<|(40) %<|(40) %T|', '%at %<|(40) %aL %an']:
        yield step('log', '-1', '--format=' + fmt)
    yield step('log', '-2', '--color=always', '--source')
    yield step('describe', '--always', '--abbrev=0')
    yield step('diff', '--word-diff=porcelain', '--word-diff', 'HEAD~1')
    yield step('diff', '--color-words=.', 'HEAD~2', 'HEAD')
    yield step('range-diff', '--diff-merges=1', 'HEAD~2..HEAD', 'HEAD~2..HEAD')
    yield step('diff', '-U1', 'HEAD~2', 'HEAD', '--', 'lib/t')
    r.write('lib/t', b'new\n')
    r.setup('add', 'lib/t')
    for args in [('-vv', '-uno'), ('-vv', 'zbin'), ('-v', '-uno')]:
        yield step('status', *args)
    (r.root / 'lib/t').unlink()
    (r.root / 'lib').rmdir()
    yield step('archive', '--worktree-attributes', 'HEAD')


def graph_existing_lanes(r):
    tree = r.setup('mktree', data=b'').strip().decode()
    tick = 1000000000

    def commit(label, *parents):
        nonlocal tick
        tick += 1
        r.env['GIT_AUTHOR_DATE'] = r.env['GIT_COMMITTER_DATE'] = f'@{tick} +0000'
        args = [arg for parent in parents for arg in ('-p', parent)]
        return r.setup('commit-tree', tree, *args, '-m', label).strip().decode()

    base = commit('base')
    tail, west, east, bypass = (commit(label, base) for label in ('tail', 'west', 'east', 'bypass'))
    second = commit('second', west, east)
    first = commit('first', bypass, second)
    tip = commit('tip', first, second, tail)
    yield step('log', '--date-order', '--graph', '--format=%s', tip)


cases = {'look.real-calls': real_calls, 'look.gitlink-paths': gitlink_paths, 'look.mapped-objects': mapped_objects, 'look.blame-repeats': blame_repeats, 'look.batch-ahead': batch_ahead, 'look.short-history': short_history, 'look.racy-submodule': racy_submodule, 'look.materialized': materialized, 'look.notes-fanout': notes_fanout, 'look.dirty-submodules': dirty_submodules, 'look.exclude-files': exclude_files, 'look.refresh-index': refresh_index, 'look.diff-outputs': diff_outputs, 'look.tabs-tags': tabs_tags, 'look.diff-config': diff_config, 'look.notes-refs': note_refs, 'look.full-diff': full_diff, 'look.depth-limit': depth_limit, 'look.mailmap-config': mailmap_config, 'look.stale-stat': stale_stat, 'look.coverage': coverage, 'look.pretty-more': pretty_more, 'look.combined': combined, 'look.globs': globs, 'look.encodings': encodings, 'look.embedded': embedded, 'look.copy': copy_diff, 'look.colours': colours, 'look.official-output': official_output, 'rev-list.walk': revisions, 'rev-list.empty': empty, 'rev-list.random': random_walk,
         'look.rename-matrix': rename_matrix, 'look.encoded-padding': encoded_padding,
         'look.graph-existing-lanes': graph_existing_lanes,
         'merge-base.bases': bases, 'for-each-ref.list': references, 'for-each-ref.pages': ref_pages,
         'branch.list': branches, 'rev-list.implicit-paths': implicit_paths,
         'ls-files.list': files, 'ls-files.conflicts': unmerged, 'ls-files.sparse': sparse,
         'diff-tree.gitlink': gitlink_diff, 'log.dates.look': log_dates, 'log.show.look': log_show, 'diff-tree.look': tree_diff, 'diff-index.look': index_diff, 'diff-index.paths': index_paths, 'diff-files.look': work_diff}
