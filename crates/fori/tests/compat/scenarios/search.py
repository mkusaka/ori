"""Search in dirty files, the index, and packed history."""

import os
import random
from . import step


def sample(r):
    r.write('a', b'one\nneedle two\nend\nmiss\nneedle needle\n')
    r.write('d/b', b'Needle!\ntwo\nneedle\n')
    r.write('d/odd\tname', b'no newline: needle')
    r.write('bin', b'\0needle\n')
    r.write('empty', b'')
    r.write('plain', b'no match\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('repack', '-ad')
    r.write('a', b'first\nneedle foo\nlast\nmiss\nmiss\nfoo needle needle\n')
    r.write('new', b'needle')


def sources(r):
    sample(r)
    yield step('-C', 'd', 'grep', '-h', 'needle', '--', ':!b')
    for args in [('needle',), ('--cached', 'needle'), ('needle', 'HEAD'),
                 ('--untracked', 'needle'), ('--no-index', 'needle'),
                 ('-n', 'needle', 'HEAD', '--', 'd'),
                 ('--threads=3', '--column', '-n', 'needle'),
                 ('--threads=3', '--cached', '-nC1', 'needle', '--', 'a', 'd'),
                 ('--threads=2', '--heading', '--break', 'needle', 'HEAD'),
                 ('--max-depth=0', 'needle'), ('--max-count=1', 'needle'),
                 ('--max-depth=0', 'needle', '--', 'd'),
                 ('--max-depth=0', 'needle', '--', 'd/*'),
                 ('--cached', '-lz', 'needle'), ('-q', 'absent'),
                 ('--count', '--ignore-case', '--fixed-strings', 'needle'),
                 ('--quiet', '--word-regexp', 'needle'),
                 ('--column', '--invert-match', 'needle', '--', 'a'),
                 ('--line-number', '--no-line-number', '--context=1', 'needle', '--', 'a'),
                 ('--before-context', '1', '--after-context=2', 'needle', '--', 'a'),
                 ('--no-recursive', '--files-with-matches', 'needle'),
                 ('--max-depth=0', '--recursive', '--null', '--name-only', 'needle'),
                 ('--text', 'needle', '--', 'bin'), ('-IL', 'absent', '--', 'bin'),
                 ('-aI', 'needle'), ('-Ia', 'needle')]:
        yield step('grep', *args)
    yield step('grep', 'needle', '--', 'HEAD')
    r.write('.gitignore', b'd/*\n!d/b\n')
    r.write('d/.gitignore', b'b\n')
    yield step('grep', '--no-index', '--exclude-standard', 'needle')
    yield step('grep', '--no-index', '--no-exclude-standard', 'needle')
    yield step('grep', '--exclude-standard', 'needle')
    r.cwd = r.root / 'd'
    yield step('grep', '--full-name', 'needle')
    yield step('grep', '--full-name', 'needle', 'HEAD', '--', '../a', '.')
    yield step('grep', '--full-name', '--no-full-name', 'needle')
    r.cwd = r.root
    r.setup('update-index', '--assume-unchanged', 'a')
    r.setup('update-index', '--skip-worktree', 'd/b')
    yield step('grep', 'needle')
    yield step('grep', '--cached', 'needle')


def directory(r):
    # TMPDIR may itself be below a checkout; this case tests standalone grep.
    prior = r.env.get('GIT_CEILING_DIRECTORIES')
    r.env['GIT_CEILING_DIRECTORIES'] = str(r.base.resolve())
    r.cwd = r.base / 'outside'
    r.write('file', b'needle\nmiss\nneedle\n')
    r.write('dir/file', b'prefix needle\n')
    r.write('dir-other', b'needle\n')
    r.write('dir/sub/odd\tname', b'needle')
    (r.cwd / 'link').symlink_to('dir')
    (r.cwd / 'alias').symlink_to('file')
    yield step('grep', '--no-index', '--threads=2', '-nC1', 'needle')
    yield step('grep', '--no-index', '--max-depth=0', 'needle', '--', 'dir')
    yield step('grep', '--no-index', '-lz', 'needle')
    yield step('-c', 'grep.fallbackToNoIndex=true', 'grep', 'needle')
    yield step('-c', 'grep.fallbackToNoIndex=true', 'grep', '--cached', 'needle')
    yield step('grep', '--no-index', 'needle', '..')
    yield step('grep', '--no-index', 'needle', '../absent')
    yield step('grep', '--no-index', 'needle', '--', '../absent')
    r.write('.gitignore', b'dir-other\ndir/sub/\n')
    r.write('dir/.gitignore', b'file\n')
    r.write('global-ignore', b'/file\n')
    yield step('grep', '--no-index', '--exclude-standard', 'needle')
    yield step('grep', '--no-index', '--no-exclude-standard', 'needle')
    yield step('-c', 'core.excludesFile=global-ignore', '-c', 'grep.fallbackToNoIndex',
               'grep', '--exclude-standard', 'needle')
    r.cwd = r.root
    if prior is None:
        r.env.pop('GIT_CEILING_DIRECTORIES')
    else:
        r.env['GIT_CEILING_DIRECTORIES'] = prior


def patterns(r):
    sample(r)
    r.write('patterns', b'needle\nlast\n')
    yield step('grep', '-f', '-', data=b'needle\nlast\n')
    for args in [('-Fwi', 'needle'), ('-G', r'ne\+dle'), ('-Eo', 'need|needle'),
                 ('-Eo', '(need|needle)'), ('-Eo', '^n(e|eed)le$'),
                 ('-Eo', '--column', 'n(e|eed)le'), ('-Eo', 'n+e*d'),
                 ('--column', '--invert-match', '--not', '-e', 'foo', '--and', '--not', '-e', 'needle'),
                 ('--column', '--not', '-e', 'foo', '--or', '-e', 'needle'),
                 ('-n', '-e', 'needle', '--and', '--not', '-e', 'foo'),
                 ('-e', 'needle', '--or', '-e', 'first'),
                 ('--all-match', '-e', 'needle', '-e', 'two'),
                 ('-f', 'patterns'), ('-E', 'n[ae]+dle'), ('-G', '^foo'),
                 ('-Eo', '[[:alpha:]_]+', '--', 'a'), ('-G', '[[:space:]]needle'),
                 ('-nv', 'needle'), ('-Lo', 'needle'), ('-c', 'needle'),
                 ('-Lq', 'needle', '--', 'a'), ('-qL', 'absent'), ('-m0', '-L', 'needle')]:
        yield step('grep', *args)


def display(r):
    sample(r)
    for args in [('-h',), ('-H',), ('-n', '--heading', '--break'), ('-no', '--column'),
                 ('-C1',), ('-n', '-A', '1', '-B2'), ('-nz', '--column')]:
        yield step('grep', *args, 'needle', '--', 'a', 'd')
    yield step('grep', '--color=always', '-no', '--column', 'needle', '--', 'a')
    yield step('grep', '--color=always', '-nC1', 'needle', '--', 'a', 'd')
    r.setup('config', 'color.grep', 'always')
    r.setup('config', 'color.grep.filename', 'blue')
    r.setup('config', 'color.grep.match', 'green')
    yield step('grep', '-Oprintf "%s\\n"', 'needle', '--', 'a', 'd')
    yield step('grep', '--open-files-in-pager=printf "%s\\n"', 'absent')
    yield step('grep', '-Oexit 7;', 'needle', '--', 'a')
    yield step('grep', '-Ocat', '--cached', 'needle')
    yield step('grep', '-n', 'needle', '--', 'a')
    yield step('grep', '--no-color', 'needle', '--', 'a')


def functions(r):
    r.write('file', b'first()\n{\n  needle;\n}\n\nsecond()\n{\n  other;\n}\n')
    r.write('.gitattributes', b'file text\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'functions')
    yield step('grep', '-np', 'needle')
    yield step('grep', '--column', '-A1', '-m1', '-e', 'first', '-e', '{')
    yield step('grep', '-nW', 'needle')
    yield step('blame', '-L', ':first', '--', 'file')
    for command in ('blame', 'annotate'):
        for option in ('--git-completion-helper', '--git-completion-helper-all', '-h', '--help-all'):
            yield step(command, option)
    yield step('blame', '--exclude-promisor-objects', 'file')
    yield step('blame', '--no-abbrev', '-s', '-L1,1', '-L3,3', 'HEAD', '--', 'file')
    yield step('blame', '--color-lines', '--abbrev=12', 'file')
    yield step('-c', 'blame.showEmail=true', 'blame', '--no-show-email', '--abbrev=12', '^HEAD', '--', 'file')
    yield step('blame', '-b', '--abbrev=9000', '^HEAD', '--', 'file')
    yield step('blame', '--abbrev=9000', '^HEAD', '--', 'file')
    yield step('-c', 'blame.coloring=repeatedLines', '-c', 'color.blame.repeatedLines=yellow', 'blame', 'file')
    yield step('-c', 'blame.coloring=highlightRecent', 'blame', 'file')
    yield step('-c', 'color.blame.highlightRecent=yellow,1 month ago, cyan', 'blame', '--color-by-age', 'file')
    yield step('blame', '--color-lines', '--color-by-age', 'file')
    yield step('-c', 'color.blame.repeatedLines', 'blame', '--color-lines', 'file')
    yield step('blame', '-L', '/needle/,/second/', '--', 'file')
    yield step('blame', '-s', '--contents', '-', '--', 'file', data=b'new\nfirst()\n{\n')
    r.write('file', b'first()\n{\n  another;\n}\n')
    yield step('blame', '-s', 'file')
    (r.root / 'file').unlink()
    yield step('blame', '--', 'file')


def recursive_conversion(r):
    r.write('a', b'data\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('-c', 'protocol.file.allow=always', 'submodule', 'add', '-q', './', 'sub')
    r.write('sub/.gitattributes', b'a diff=upper\n')
    r.setup('-C', 'sub', 'add', '.gitattributes')
    r.write('sub/a', b'changed data\n')
    for source in ((), ('--cached',)):
        yield step('-c', 'diff.upper.textconv=tr a-z A-Z <', 'grep', '--textconv',
                   '--recurse-submodules', *source, 'DATA')


def cat_conversion(r):
    r.write('.gitattributes', b'*.txt eol=crlf diff=sample\n')
    r.write('text.txt', b'hello\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'text')
    r.setup('config', 'diff.sample.textconv', 'tr a-z A-Z <')
    blob = r.setup('rev-parse', 'HEAD:text.txt').strip()
    yield step('cat-file', '--filters', 'HEAD:text.txt')
    yield step('cat-file', '--textconv', ':text.txt')
    yield step('cat-file', '--textconv', '--path=text.txt', blob.decode())
    yield step('cat-file', '--textconv', '--batch', data=blob + b' text.txt\n' + blob + b' other\n')


def drivers(r):
    r.write('file.py', b'class X:\n    def method(self):\n        return "needle"\n\n    def other(self):\n        pass\n')
    r.write('.gitattributes', b'*.py diff=python\n*.data diff=opaque\n')
    r.write('file.data', b'needle\n')
    r.setup('config', 'diff.opaque.binary', 'true')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'drivers')
    yield step('grep', 'needle')
    yield step('grep', '-np', 'needle', '--', '*.py')
    yield step('grep', '--cached', '-nW', 'needle', '--', '*.py')
    yield step('grep', '-np', 'needle', 'HEAD', '--', '*.py')
    yield step('blame', '-L', ':method', '--', 'file.py')
    r.setup('config', 'diff.python.funcname', '^class')
    yield step('grep', '-np', 'needle', '--', '*.py')
    r.setup('config', 'diff.python.xfuncname', '!^class\n^    def .*$')
    yield step('grep', '--cached', '-nW', 'needle', '--', '*.py')
    yield step('grep', '-np', 'needle', 'HEAD', '--', '*.py')


def multibyte(r):
    r.write('utf', 'aéz café 漢字\na🌴z a.z a長長z\n'.encode())
    r.write('bad', b'\x80\nASCII\n')
    r.setup('add', 'bad')
    r.setup('add', 'utf')
    r.setup('commit', '-qm', 'multibyte')
    for locale in ('C', 'en_US.UTF-8' if os.uname().sysname == 'Darwin' else 'C.UTF-8'):
        r.env['LC_ALL'] = locale
        yield step('grep', 'A.', '--', 'bad')
        yield step('grep', '--column', '-Go', 'a.z')
        yield step('grep', '--cached', '--column', '-Eo', 'a.z|a..z')
        yield step('grep', '-Eo', 'a.{2}z', 'HEAD')
        yield step('grep', '-Go', 'a.*z')
    r.env['LC_ALL'] = 'C'


def perl(r):
    sample(r)
    yield step('grep', '-Po', 'nee(?=dle)')
    yield step('grep', '-Pi', '(*NO_JIT)needle')
    r.write('utf', 'CAFÉ café 漢字\nCafé.\n'.encode())
    r.setup('add', 'utf')
    r.env['LC_ALL'] = 'en_US.UTF-8' if os.uname().sysname == 'Darwin' else 'C.UTF-8'
    yield step('grep', '-Fio', 'café', '--', 'utf')
    yield step('grep', '-Fio', 'café.', '--', 'utf')
    yield step('grep', '-Po', r'\p{Han}+', '--', 'utf')
    r.env['LC_ALL'] = 'C'


def random_grep(r):
    rng = random.Random(72391)
    words = ['foo', 'bar', 'foo_bar', 'foobar', 'alpha', 'beta', 'AB', 'ab', 'abc', 'x123']
    for i in range(12):
        body = ''.join(' '.join(rng.choices(words, k=rng.randrange(6))) + '\n' for _ in range(12))
        r.write(f'd{i % 3}/f{i}', body.encode())
    r.setup('add', '.')
    r.setup('commit', '-qm', 'random')
    r.setup('repack', '-ad')
    for _ in range(300):
        syntax, pattern = rng.choice([('-F', rng.choice(words)), ('-E', 'ab|abc'),
                                      ('-G', 'a.*b'), ('-E', 'x[0-9]+'),
                                      ('-G', '^foo'), ('-E', 'bar$')])
        args = [syntax, rng.choice(['-n', '-l', '-L', '-c', '-q', '-o', '-h', '-C1'])]
        args += rng.sample(['-i', '-w', '--column', '-z', '--max-count=2'], rng.randrange(4))
        source = rng.randrange(3)
        if source == 1:
            args.append('--cached')
        args.append(pattern)
        if source == 2:
            args.append('HEAD')
        yield step('grep', *args)


def history(r):
    r.write('old', b'one\ntwo\nthree\nfour\nfive\nsix\nseven\n')
    r.setup('add', 'old')
    r.setup('commit', '-qm', 'base')
    r.setup('mv', 'old', 'file')
    r.setup('commit', '-qm', 'renamed')
    r.setup('branch', 'other')
    r.write('file', b'ONE\ntwo\nthree\nfour\nfive\nsix\nseven\n')
    r.setup('commit', '-qam', 'first')
    r.setup('switch', '-q', 'other')
    r.write('file', b'one\ntwo\nthree\nfour\nfive\nsix\nSEVEN\n')
    r.setup('commit', '-qam', 'second')
    r.setup('switch', '-q', 'main')
    r.setup('merge', '--no-ff', 'other', '-qm', 'both')
    r.setup('repack', '-ad')
    r.setup('commit-graph', 'write', '--reachable', '--changed-paths')
    for args in [(), ('-e',), ('-l', '-t', '-f'), ('-s',), ('-L2,5',), ('-L5,2',), ('-L', '1,+2'),
                 ('--first-parent',), ('--porcelain',), ('--line-porcelain',),
                 ('-b',), ('--root',), ('--root', '--porcelain'),
                 ('--incremental',), ('-w', 'HEAD^')]:
        yield step('blame', *args, '--', 'file')

    # A pending merge has an additional parent even before it is committed.
    # Limit porcelain to the other parent's line to avoid wall-clock metadata.
    r.setup('branch', 'incoming')
    r.write('file', b'ours\n')
    r.setup('commit', '-qam', 'ours')
    r.setup('switch', '-q', 'incoming')
    r.write('file', b'theirs\n')
    r.setup('commit', '-qam', 'theirs')
    r.setup('switch', '-q', 'main')
    status, _, _ = r.call(r.git, ('merge', '--no-edit', 'incoming'))
    if status != 1 or r.cwd.joinpath('file').read_bytes().splitlines()[3:4] != [b'theirs']:
        raise RuntimeError('expected conflicting merge')
    yield step('blame', '--porcelain', '-L4,4', '--', 'file')
    yield step('blame', '-s', '--', 'file')
    yield step('blame', '-s', '--first-parent', '--', 'file')


def attribution(r):
    first = b'First original line with more than forty interesting letters\n'
    second = b'Second original line with more than forty interesting letters\n'
    third = b'Third original line with more than forty interesting letters\n'
    r.write('file', first + second + third)
    r.setup('add', 'file')
    r.setup('commit', '-qm', 'base')
    r.write('file', third + first + second)
    r.setup('commit', '-qam', 'move')
    yield step('blame', '-M', 'file')
    r.write('file', third + second)
    r.write('copy', first + b'new line\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'copy')
    yield step('blame', '-C', 'copy')
    yield step('blame', '--reverse', 'HEAD~2..HEAD', '--', 'file')
    yield step('blame', '--reverse', '-M', '-sf', 'HEAD~2..HEAD', '--', 'file')
    yield step('blame', '--reverse', '-C', '-sf', 'HEAD~2..HEAD', '--', 'file')
    r.write('file', third + second.replace(b'original', b'updated'))
    r.setup('commit', '-qam', 'mechanical edit')
    r.write('ignore', b'# current revision\n' + r.setup('rev-parse', 'HEAD'))
    yield step('blame', '--ignore-rev', 'HEAD', '--', 'file')
    yield step('blame', '--ignore-revs-file', 'ignore', '--', 'file')
    yield step('blame', '--since=@1699999999', 'HEAD', '--', 'file')
    yield step('blame', '--since', '2020-01-01', 'HEAD', '--', 'file')
    yield step('blame', '--since=2001-02-03T04:05:06Z', 'HEAD', '--', 'file')

    # One commit can be responsible for lines from two distinct paths.
    # The shared commit metadata must not hide either previous pointer.
    for modified in (False, True):
        combined = b''
        for path, base in [('left', 3000), ('right', 4000)]:
            lines = [f'{base + i}\n' for i in range(11)]
            if modified:
                lines[5] = 'edited ' + lines[5]
            body = ''.join(lines).encode()
            r.write(path, body)
            combined += body
        r.setup('add', 'left', 'right')
        r.setup('commit', '-qm', 'edit' if modified else 'create')
    r.write('combined', combined)
    r.setup('add', 'combined')
    r.setup('rm', 'left', 'right')
    r.setup('commit', '-qm', 'combine')
    for mode in ('--porcelain', '--line-porcelain', '--incremental'):
        yield step('blame', '--root', '-C', mode, 'combined')


def promised(r):
    r.setup('config', 'uploadpack.allowFilter', 'true')
    r.setup('config', 'uploadpack.allowAnySHA1InWant', 'true')
    r.write('file', b'base\n')
    r.write('other', b'unrelated\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    body = b'base\n'
    for i in range(5):
        body += f'append {i}\n'.encode()
        r.write('file', body)
        r.setup('commit', '-qm', f'append {i}', 'file')
    refs = r.setup('rev-parse', '--show-ref-format').strip().decode()
    other = b'?' + r.setup('rev-parse', 'HEAD:other').strip()
    for dest in ('warm', 'cold'):
        r.setup('clone', '-q', '--no-local', '--template=', '--ref-format='+refs,
                '--filter=blob:none', '--no-checkout', '.', '../'+dest)
        at = ['-C', '../'+dest]
        if dest == 'warm':
            for rev in ('HEAD', 'HEAD~5'):
                r.setup(*at, 'cat-file', '-p', rev+':file')
        yield step(*at, 'blame', 'HEAD', '--', 'file')
        objects = r.setup(*at, 'rev-list', '--objects', '--missing=print', 'HEAD')
        assert [line for line in objects.splitlines() if line.startswith(b'?')] == [other]
        yield step(*at, 'grep', '-c', 'base', 'HEAD', '--', 'file')
        assert other in r.setup(*at, 'rev-list', '--objects', '--missing=print', 'HEAD').splitlines()
        yield step(*at, 'grep', '-c', 'unrelated', 'HEAD')
        assert other not in r.setup(*at, 'rev-list', '--objects', '--missing=print', 'HEAD').splitlines()
        assert not (r.base/dest/'.git/FETCH_HEAD').exists()
        r.setup(*at, 'fsck', '--full', '--strict')


def random_blame(r):
    rng = random.Random(7361)
    values = [str(i) for i in range(25)]

    def record(name, lines, message):
        r.write(name, ('\n'.join(lines) + '\n').encode())
        r.setup('add', name)
        r.setup('commit', '-qm', message)

    path = 'file'
    record(path, values, 'base')
    for i in range(20):
        new = f'file-{i}'
        r.setup('mv', path, new)
        path = new
        r.setup('commit', '-qm', 'rename')
        r.setup('branch', f'side-{i}')
        side = list(values)
        a, b = rng.randrange(10), rng.randrange(15, 25)
        values[a] = f'{i} left {rng.randrange(500)}'
        record(path, values, 'left')
        r.setup('switch', '-q', f'side-{i}')
        side[b] = f'{i} right {rng.randrange(500)}'
        record(path, side, 'right')
        values[b] = side[b]
        r.setup('switch', '-q', 'main')
        r.setup('merge', '--no-ff', f'side-{i}', '-qm', 'both')
        for _ in range(10):
            start = rng.randrange(1, 25)
            end = rng.randrange(start, 26)
            args = rng.choice([[], ['-e'], ['-s'], ['-lt'], ['-w'], ['--porcelain'], ['--line-porcelain']])
            yield step('blame', *args, '-L', f'{start},{end}', rng.choice(['HEAD', 'HEAD^1', 'HEAD^2']), '--', path)


cases = {'search.sources': sources, 'search.patterns': patterns, 'search.display': display, 'search.history': history}
cases['search.directory'] = directory
cases['search.drivers'] = drivers
cases['search.cat-conversion'] = cat_conversion
cases['search.recursive-conversion'] = recursive_conversion
cases['search.functions'] = functions
cases['search.attribution'] = attribution
cases['search.promised'] = promised
cases['search.multibyte'] = multibyte
if os.getenv('FORI_SEARCH_PCRE'):
    cases['search.perl'] = perl
if os.getenv('FORI_SEARCH_STRESS'):
    cases['search.grep-random'] = random_grep
    cases['search.blame-random'] = random_blame


def blame_encoding(r):
    data = b''
    for label, codec in [('UTF-8', 'utf8'), ('eucJP', 'euc_jp'), ('SJIS', 'shift_jis')]:
        data += label.encode() + b'\n'
        r.write('file', data)
        r.setup('add', 'file')
        r.setup('config', 'i18n.commitEncoding', label)
        author = os.fsdecode('名前 <author@example.com>'.encode(codec))
        r.setup('commit', '-q', '--author', author, '-m', os.fsdecode('変更'.encode(codec)))
    yield step('blame', '--incremental', 'file')
    r.setup('config', 'i18n.logOutputEncoding', 'eucJP')
    yield step('blame', '--line-porcelain', 'file')
    yield step('blame', '--incremental', '--encoding=UTF-8', 'file')
    yield step('blame', '--incremental', '--encoding=none', 'file')


cases['search.blame-encoding'] = blame_encoding


def blame_conversion(r):
    r.write('.gitattributes', b'*.bin diff=sample\n')
    r.write('file.bin', b'bin: first\n')
    link = r.root / 'link.bin'
    link.symlink_to('file.bin')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.write('file.bin', b'bin: first\nbin: second\n')
    link.unlink()
    link.symlink_to('missing.bin')
    r.setup('commit', '-qam', 'changed')
    r.setup('config', 'diff.sample.textconv', 'sed s/^bin:/converted:/')
    yield step('grep', '--no-textconv', 'converted:')
    yield step('grep', '--textconv', 'converted:')
    yield step('grep', '--textconv', 'converted:', 'HEAD:file.bin')
    for path in ['file.bin', 'link.bin']:
        yield step('blame', '--no-textconv', '-s', path)
        yield step('blame', '--textconv', '--line-porcelain', path)
        yield step('blame', '-s', 'HEAD^', '--', path)
    r.setup('config', 'diff.sample.cachetextconv', 'true')
    yield step('blame', '--textconv', '-s', 'file.bin')
    yield step('blame', '--textconv', '-s', 'HEAD', '--', 'file.bin')
    r.write('file.bin', b'bin: first\nbin: edited\n')
    yield step('blame', '-s', 'file.bin')
    yield step('blame', '--no-textconv', '-s', '^HEAD', '--', 'file.bin')


cases['search.blame-conversion'] = blame_conversion


def ignored_revisions(r):
    r.write('d/file', b'This is one long original sentence.\nunchanged\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.write('d/file', b'This is one long modified sentence.\nunchanged\n')
    r.setup('commit', '-qam', 'edit')
    rev = r.setup('rev-parse', 'HEAD').strip()
    name = '.git-blame-ignore-revs'
    data = b'# a comment\n  ' + rev + b' # ignore this edit\n'
    path = r.write(name, data)
    yield step('blame', '--porcelain', 'd/file')
    yield step('blame', '--incremental', 'd/file')
    for opt in ['-s', '--porcelain', '--line-porcelain', '--incremental', '-b']:
        yield step('-c', 'blame.markIgnoredLines=true', 'blame', opt, 'd/file')
    yield step('blame', '--no-ignore-revs-file', 'd/file')
    yield step('blame', '--ignore-revs-file', 'absent', '--ignore-revs-file=', 'd/file')
    yield step('blame', '--ignore-revs-file', 'absent', 'd/file')
    yield step('blame', '--ignore-rev', 'absent', 'd/file')
    r.cwd = r.root / 'd'
    yield step('blame', '--line-porcelain', 'file')
    yield step('blame', '--line-porcelain', '../d/file')
    r.cwd = r.root
    r.setup('add', name)
    r.setup('commit', '-qm', 'default')
    refs = r.setup('rev-parse', '--show-ref-format').strip().decode('ascii')
    r.setup('clone', '-q', '--bare', '--ref-format=' + refs, '.', '../bare')
    r.setup('-C', '../bare', 'remote', 'set-url', 'origin', '../repo')
    r.cwd = r.base / 'bare'
    yield step('blame', '--porcelain', 'HEAD~1', '--', 'd/file')
    yield step('blame', '--line-porcelain', 'd/file')
    r.cwd = r.root
    r.write(name, b'invalid # broken\n')
    yield step('blame', 'd/file')
    yield step('-c', 'blame.ignoreRevsFile=', 'blame', 'd/file')
    r.write(name, rev + b' # comment\x00tail\n')
    yield step('blame', 'd/file')
    r.setup('tag', '-am', 'inner', 'inner', 'HEAD^')
    r.setup('tag', '-am', 'outer', 'outer', 'inner')
    r.write(name, r.setup('rev-parse', 'outer') + b'0' * len(rev) + b'\n')
    yield step('blame', '--porcelain', 'd/file')
    path.unlink()
    r.write('other', data)
    path.symlink_to('other')
    yield step('blame', 'd/file')
    yield step('-c', 'blame.ignoreRevsFile=other', 'blame', 'd/file')
    path.unlink()
    r.write('d/file', b'This is one long modified sentence.\nunchanged\n1234567890\n')
    r.setup('commit', '-qam', 'add')
    r.write(name, r.setup('rev-parse', 'HEAD'))
    yield step('-c', 'blame.markUnblamableLines=true', 'blame', 'd/file')
    yield step('-c', 'blame.markUnblamableLines=true', 'blame', '--line-porcelain', 'd/file')


cases['search.ignored-revisions'] = ignored_revisions


def mapped_blame(r):
    r.write('file', b'first\nsecond\n')
    r.setup('add', 'file')
    r.setup('commit', '-qm', 'base')
    pair = b'Renamed <new@example.org> Test <test@example.org>\n'
    r.write('custom.map', pair)
    yield step('-c', 'mailmap.file=custom.map', 'blame', '--porcelain', 'file')
    yield step('-c', 'mailmap.file=custom.map', 'blame', '-e', 'file')
    r.write('.mailmap', pair)
    yield step('blame', 'file')
    yield step('blame', '--line-porcelain', 'file')


cases['search.mapped-blame'] = mapped_blame


def staged_copy(r):
    r.write('source', b'first\nsecond\nlast\n')
    r.setup('add', 'source')
    r.setup('commit', '-qm', 'base')
    r.write('middle', b'first\nsecond\nlast\n')
    r.setup('add', 'middle')
    r.setup('commit', '-qm', 'duplicate')
    r.write('middle', b'first\nsecond\nthird\nlast\n')
    r.setup('commit', '-qam', 'add a line')
    r.write('new', b'first\nsecond\nthird\nextra\nlast\n')
    r.setup('add', 'new')
    # Single -C considers changed paths. Repeated -C also examines
    # unchanged files and can follow copies back another generation.
    yield step('blame', '-sf', '-C1', 'new')
    yield step('blame', '-sf', '-C', '-C1', 'new')
    yield step('blame', '-sf', '-C', '-C1', '-L1,3', 'new')
    r.write('middle', b'replaced\n')
    r.setup('add', 'middle')
    yield step('blame', '-sf', '-C1', 'new')
    r.setup('rm', '-qf', 'middle')
    yield step('blame', '-sf', '-M1', 'new')
    yield step('blame', '-sf', '-C', '-C1', 'new')


cases['search.staged-copy'] = staged_copy
