"""Stream and history commands; compare raw output including traversal order."""

from . import step


def modified(r):
    for path in ['file', 'a/file', 'a/b/file', 'a/b/tab\tname']:
        r.write(path, b'base\n')
        r.setup('add', path)
        r.setup('commit', '-qm', path)
    r.setup('tag', '-am', 'version', 'v1', 'HEAD~2')
    for args in [(), ('-r',), ('-rt',), ('-rz',), ('--max-depth=1',),
                 ('--', 'a'), ('a/file',), ('-r', 'a'), ('v1',),
                 ('-1',), ('HEAD~2..HEAD',)]:
        yield step('last-modified', *args)
    r.setup('switch', '-qc', 'left')
    r.write('a/left', b'left\n')
    r.setup('add', 'a/left')
    r.setup('commit', '-qm', 'left')
    r.setup('switch', '-qc', 'right', 'HEAD^')
    r.write('a/right', b'right\n')
    r.setup('add', 'a/right')
    r.setup('commit', '-qm', 'right')
    r.setup('merge', '-qm', 'merge', 'left')
    yield step('last-modified')
    yield step('last-modified', '-rt')


def ingest(r):
    yield step('fast-import', '--quiet', '--export-marks=.git/marks', data=b'''feature done
blob
mark :1
data 4
abc\n
commit refs/heads/topic
mark :2
committer First <first@example.com> 1234567800 +0000
data 4
base
M 100644 :1 d/file

get-mark :2
cat-blob :1
ls :2 d/file
commit refs/heads/side
mark :3
committer Side <side@example.com> 1234567801 +0000
data <<END
side
END
from :2
M 100755 inline other
data 3
xyz

commit refs/heads/topic
mark :4
committer Merge <merge@example.com> 1234567802 +0000
data 5
merge
merge :3
C d/file copied
R d/file dest

done
''')
    yield step('fast-import', '--quiet', '--import-marks=.git/marks', data=b'''reset refs/heads/copy
from :4

get-mark :3
cat-blob :1
done
''')


def checkpoint(r):
    yield step('fast-import', '--quiet', '--import-marks-if-exists=.git/prior',
               '--export-marks=.git/prior', data=b'''blob
mark :1
data <<TEXT
one
two
TEXT
commit refs/heads/topic
mark :2
committer Test <test@example.com> 1234567800 +0000
data 4
base
M 100644 :1 file

alias
mark :3
to :2

checkpoint
get-mark :3
commit refs/heads/topic
mark :4
committer Test <test@example.com> 1234567801 +0000
data 3
new
D file
M 100755 inline dir/new
data 4
data

tag one
from :2
tagger Test <test@example.com> 1234567802 +0000
data 3
tag
done
''')


def annotate(r):
    r.write('file', b'one\ntwo\nthree\n')
    r.setup('add', 'file')
    r.setup('commit', '-qm', 'base')
    r.write('file', b'one\nchanged\nthree\n')
    r.setup('commit', '-qam', 'new')
    yield step('annotate', 'file')
    yield step('annotate', 'file', 'HEAD^')
    yield step('annotate', '-t', '-L2,3', 'HEAD', '--', 'file')
    yield step('blame', '-ce', 'file')


def branches(r):
    yield step('show-branch', '-r')
    r.setup('commit', '--allow-empty', '-qm', 'initial')
    r.setup('tag', 'base')
    for branch in ['branch1', 'branch2', 'branch10']:
        r.setup('switch', '-qc', branch, 'base')
        r.setup('commit', '--allow-empty', '-qm', branch)
    for args in [(), ('--list',), ('branch2',), ('--more=1', 'branch10'),
                 ('--color=always', 'branch1', 'branch10'),
                 ('--merge-base', 'branch1', 'branch2', 'branch10'),
                 ('--no-name', 'branch1', 'branch2')]:
        yield step('show-branch', *args)


def export(r):
    r.write('file', b'one\ntwo\n')
    r.write('dir/a b', b'binary\0blob')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('tag', '-am', 'release', 'v1')
    r.setup('mv', 'dir/a b', 'moved')
    r.write('file', b'one\nnew\n')
    r.setup('commit', '-qam', 'new')
    r.setup('repack', '-ad')
    for args in [('HEAD',), ('--all',), ('--no-data', 'HEAD'),
                 ('--show-original-ids', '--use-done-feature', '--all'),
                 ('--full-tree', 'HEAD'), ('HEAD^..HEAD',),
                 ('--reference-excluded-parents', 'HEAD^..HEAD')]:
        yield step('fast-export', *args)


def pairs(r):
    r.write('file', b'one\ntwo\n')
    r.write('source', b'rename\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('mv', 'source', 'tab\tname')
    r.write('file', b'one\nnew\n')
    r.setup('commit', '-qam', 'new')
    data = r.setup('diff-tree', '-r', '-M', '-z', 'HEAD^', 'HEAD')
    yield step('diff-pairs', '-z', '--raw', data=data + b'\0' + data)
    yield step('diff-pairs', '-z', '-p', data=data)


cases = {'streams.modified': modified, 'streams.ingest': ingest,
         'streams.annotate': annotate, 'streams.pairs': pairs,
         'streams.checkpoint': checkpoint, 'streams.export': export, 'streams.branches': branches}
