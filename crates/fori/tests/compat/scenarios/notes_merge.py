from . import seed, step


def merge(r):
    seed(r)
    r.setup('notes', '--ref=source', 'add', '-m', 'base')
    yield step('notes', '--ref=dest', 'merge', 'source')
    r.setup('notes', '--ref=source', 'append', '-m', 'incoming')
    yield step('notes', '--ref=dest', 'merge', 'source')
    yield step('notes', '--ref=dest', 'merge', 'source^')
    for strategy in ('ours', 'theirs', 'union', 'cat_sort_uniq'):
        r.setup('notes', '--ref=' + strategy, 'add', '-m', 'local\nbase')
        yield step('notes', '--ref=' + strategy, 'merge', '-s', strategy, 'source')
        yield step('notes', '--ref=' + strategy, 'show')


def fanout(r):
    seed(r)
    note = r.setup('hash-object', '-w', '--stdin', data=b'hello\n').strip()
    rows = [b'100644 blob ' + note + b'\t' + format(i, '02x').encode() + b'1' * (len(note) - 2) + b'\n'
            for i in range(256)]
    tree = r.setup('mktree', data=b''.join(rows)).strip().decode()
    commit = r.setup('commit-tree', tree, '-m', 'flat').strip().decode()
    r.setup('update-ref', 'refs/notes/big', commit)
    yield step('notes', '--ref=big', 'add', '-m', 'fanout')
    yield step('notes', '--ref=big', 'list')
    r.setup('notes', 'add', '-m', 'local')
    yield step('notes', 'merge', '-s', 'union', 'big')
    yield step('notes', 'show')


def manual(r):
    seed(r)
    r.setup('notes', 'add', '-m', 'local')
    r.setup('notes', '--ref=other', 'add', '-m', 'remote')
    oid = r.setup('rev-parse', 'HEAD').strip().decode()
    yield step('notes', 'merge', 'other')
    yield step('notes', 'merge', '--abort')
    yield step('notes', 'merge', 'other')
    r.write('.git/NOTES_MERGE_WORKTREE/' + oid, b'resolved\n')
    yield step('notes', 'merge', '--commit')
    yield step('notes', 'show')


cases = {'notes.merge': merge, 'notes.fanout': fanout, 'notes.manual': manual}
