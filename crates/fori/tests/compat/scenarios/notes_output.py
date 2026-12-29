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


cases = {'notes-output.words': words, 'notes-output.searches': searches, 'notes-output.distribution': distribution,
         'notes-output.no-index': no_index}
