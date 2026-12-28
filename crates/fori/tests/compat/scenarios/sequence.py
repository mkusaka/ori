from . import step


def merge_file(r):
    paths = ('left', 'base', 'right')
    blobs = []
    for path in paths:
        data = b'same\n' + path.encode() + b'\nend\n'
        r.write(path, data)
        blobs.append(r.setup('hash-object', '-w', path).strip().decode())
    yield step('merge-file', '-p', *paths)
    yield step('merge-file', '-p', '-L', 'ours', '-Lbase', '--diff3', '--marker-size=11', *paths)
    r.setup('config', 'merge.conflictStyle', 'zdiff3')
    yield step('merge-file', '--stdout', '--diff-algorithm', 'histogram', *paths)
    yield step('merge-file', '--object-id', '-p', *blobs)
    yield step('merge-file', '--object-id', '--union', *blobs)
    yield step('merge-file', '--theirs', *paths)
    yield step('merge-file', '-p', *paths)


cases = {'merge-file.text': merge_file}
