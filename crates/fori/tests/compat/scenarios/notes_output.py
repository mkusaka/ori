from . import seed, step


def searches(r):
    seed(r)
    r.write('a', b'first\nsecond\n')
    r.write('b', b'Second\n')
    r.setup('add', 'a', 'b')
    r.setup('commit', '-qm', 'new files')
    yield step('log', '--format=%H', '-i', '-Ssecond')
    yield step('log', '--format=%H', '--grep=first', '-1')
    yield step('log', '--format=%H', '--grep=first', '--grep=new')
    yield step('log', '--format=%H', '--invert-grep', '--grep=new')
    yield step('log', '--color=always', '--grep=^new')
    yield step('log', '--format=%H', ':!b')
    yield step('log', '--format=%H', '-G^second', '--', 'a')
    yield step('diff', '--name-only', '-Ssecond', 'HEAD^', 'HEAD')
    yield step('diff-tree', '-r', '--pretty=oneline', '-GSecond', 'HEAD')
    r.write('a', b'first\nend\n')
    yield step('diff', '-G^end', '--name-only')
    yield step('diff', '-Ssecond', '--stat')
    yield step('-c', 'diff.srcPrefix=x/', 'diff', '--dst-prefix=y/')
    yield step('-c', 'diff.dstPrefix=y/', 'diff', '--default-prefix')
    yield step('-c', 'log.showRoot=false', 'log', '-p', '--format=%s')
    yield step('-c', 'log.showRoot=false', 'log', '-p', '--root', '--format=%s')


def external(r):
    seed(r)
    r.write('a', b'changed\n')
    r.write('.gitattributes', b'a diff=color\n')
    r.setup('config', 'diff.color.command', 'echo "$GIT_DIFF_PATH_COUNTER/$GIT_DIFF_PATH_TOTAL $1 $4 $7"; cat "$2" "$5"; :')
    yield step('diff')
    yield step('diff', '--no-ext-diff')
    yield step('diff', '--output=driver-out')
    r.setup('config', 'diff.color.trustExitCode', 'true')
    r.setup('config', 'diff.color.command', 'echo same; exit 0;')
    yield step('diff', '--quiet')
    yield step('diff', '--exit-code')
    r.setup('config', 'diff.color.command', 'echo distinct; exit 1;')
    yield step('diff', '--quiet')
    yield step('diff', '--exit-code')


def conversion(r):
    seed(r)
    r.write('a', b'first\x00\n')
    r.setup('commit', '-qam', 'binary')
    r.write('.gitattributes', b'a diff=test\n')
    r.setup('config', 'diff.test.textconv', 'tr a-z A-Z <')
    r.setup('config', 'diff.test.cachetextconv', 'true')
    yield step('diff', 'HEAD^', 'HEAD')
    yield step('diff', 'HEAD^', 'HEAD')
    yield step('show', '--textconv', 'HEAD:a')
    yield step('log', '-p', '-GSECOND')
    r.setup('config', 'diff.test.textconv', 'wc -c <')
    yield step('diff', 'HEAD^', 'HEAD')
    yield step('show', '-s', '--format=%T %s', 'refs/notes/textconv/test')


def distribution(r):
    seed(r)
    r.write('one/a', b'first\n')
    r.write('one/two/b', b'a\nb\n')
    r.write('two/c', b'\x00binary')
    r.setup('add', 'one', 'two')
    for mode in ('files', 'lines', 'changes'):
        yield step('diff', '--cached', '--dirstat=' + mode + ',0,cumulative')
    yield step('diff', '--cached', '--stat-width=60', '--summary')


def no_index(r):
    seed(r)
    r.write('one/a', b'first\n')
    r.write('one/b', b'same\n')
    r.write('two/a', b'next\n')
    r.write('two/b', b'same\n')
    r.write('two/c/d', b'new\n')
    yield step('diff', '--no-index', 'one/a', 'two/a')
    yield step('diff', '--no-index', '--numstat', 'one/a', 'two/a')
    yield step('diff', '--no-index', '--raw', '-p', 'one/a', 'two/a')
    yield step('diff', '--no-index', '--name-status', 'one', 'two', ':!a')
    yield step('diff', '--no-index', '-R', 'one/a', 'two')
    yield step('diff', '--no-index', 'one/b', 'two/b')
    yield step('diff', '--no-index', '/dev/null', 'one/a')


def words(r):
    seed(r)
    r.write('a', b'one two\nsame\n')
    r.write('b', b'one more two\nsame\nlast\n')
    for mode in ('plain', 'color', 'porcelain'):
        yield step('diff', '--no-index', '--word-diff=' + mode, 'a', 'b')
    r.write('before', b'print(n + 1)\n')
    r.write('after', b'print(n + 2)\n')
    r.write('.gitattributes', b'* diff=python\n')
    yield step('diff', '--no-index', '--color-words', 'before', 'after')
    yield step('diff', '--no-index', '--word-diff-regex=[0-9]+', 'before', 'after')


def local_description(r):
    seed(r)
    r.setup('checkout', '-qb', 'side')
    r.write('other', b'side\n')
    r.setup('add', 'other')
    r.setup('commit', '-qm', 'side')
    r.setup('checkout', '-q', '-')
    r.write('ours', b'main\n')
    r.setup('add', 'ours')
    r.setup('commit', '-qm', 'ours')
    yield step('pull', '-q', '-s', 'ours', '--no-edit', '--no-rebase', '.', 'side')
    yield step('show', '-s', '--format=%s')
    yield step('show', '--first-parent', '--format=%s')
    yield step('log', '--diff-merges=first-parent', '-p', '--format=%s')
    yield step('diff', 'HEAD', 'HEAD^', 'side')
    r.write('series', b'resolution\n')
    r.setup('add', 'series')
    r.setup('commit', '-qm', 'resolution')
    yield step('diff', 'HEAD', 'HEAD^^', 'side')
    yield step('whatchanged', '--i-still-use-this', '--patch-with-stat', '-1')
    yield step('-c', 'log.showRoot=false', 'whatchanged', '--i-still-use-this', '--patch-with-stat')


def graph(r):
    seed(r)
    r.setup('branch', 'base')
    for side in ('left', 'right', 'third'):
        r.setup('checkout', '-qb', side, 'base')
        r.write(side, b'branch\n')
        r.setup('add', side)
        r.setup('commit', '-qm', side)
    r.setup('merge', '-q', '-m', 'octopus', 'left', 'right')
    for args in [('--oneline',), ('--format=%s', '--date-order', '--color=always'),
                 ('--pretty=short', '--stat', '-p'), ('--line-prefix=>>> ', '--name-status'),
                 ('--boundary', '--oneline', 'base..HEAD'), ('--graph-lane-limit=2', '--format=%s'),
                 ('--oneline', '--first-parent'), ('--no-graph', '--show-linear-break=***', '--oneline'),
                 ('--oneline', '-m', '--raw'), ('--format=%s', '-m', '--raw'), ('--pretty=short', '-m', '-p')]:
        yield step('log', '--graph', *args)


def ranges(r):
    seed(r)
    r.setup('branch', 'base')
    for side in ('first', 'second'):
        r.setup('checkout', '-qb', side, 'base')
        r.write('series', b'content\n')
        r.setup('add', 'series')
        r.setup('commit', '-qm', 'change ' + side)
        r.setup('notes', 'add', '-m', side)
        r.setup('notes', '--ref=extra', 'add', '-m', 'extra ' + side)
    yield step('range-diff', '--no-color', 'first^!', 'second^-1')
    yield step('range-diff', '--no-notes', 'first^!', 'second^-')
    yield step('range-diff', '--notes=extra', 'base..first', 'base..second')
    yield step('-c', 'diff.noprefix=true', 'range-diff', '--notes', '--notes=extra', 'first...second')


cases = {'notes-output.external': external, 'notes-output.conversion': conversion,
         'notes-output.graph': graph, 'notes-output.local-description': local_description, 'notes-output.ranges': ranges, 'notes-output.words': words, 'notes-output.searches': searches, 'notes-output.distribution': distribution,
         'notes-output.no-index': no_index}
