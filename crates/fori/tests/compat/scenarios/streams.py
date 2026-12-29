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


cases = {'streams.modified': modified, 'streams.ingest': ingest,
         'streams.annotate': annotate}
