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
    r.setup('update-index', '--chmod=+x', 'file')
    r.setup('commit', '-qm', 'same blob, different mode')
    yield step('last-modified')
    r.setup('rm', '-f', 'file')
    r.write('file/nested', b'base\n')
    r.setup('add', 'file')
    r.setup('commit', '-qm', 'file becomes directory')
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
    yield step('fast-import', '--quiet', data=b'''feature date-format=rfc2822
commit refs/heads/dates
author First <first@example.com> Tue Feb 6 11:22:18 2007 -0500
committer Second <second@example.com> Tue, 6 Feb 2007 18:35:02 +0100
data 4
date
from refs/heads/copy

done
''')
    path = b'd/' * 200 + b'file'
    commit = (b'commit refs/heads/deep\ncommitter A <a@example.com> 1234 +0000\n'
              b'data 4\ndeep\n')
    yield step('fast-import', '--quiet', data=(
        commit + b'M 100644 inline ' + path + b'\ndata 3\nabc\nls "' + path +
        b'"\n\n' + commit + b'D ' + path + b'\nls "' + path + b'"\n\ndone\n'))


def import_edges(r):
    r.setup('config', 'fastimport.unpackLimit', '0')
    r.env['GIT_TEST_DISALLOW_ABBREVIATED_OPTIONS'] = 'false'
    row = b'committer A <a@example.invalid> 1234567800 +0000\ndata 4\ntip\n\n'
    yield step('fast-import', '--quiet', '--allow-unsafe', data=(
        b'option git export-pack-edges=/dev/stdout\ncommit refs/heads/topic\n' + row + b'done\n'))
    yield step('rev-parse', 'topic')


def check_edges(r, args, data):
    if args[0] != 'fast-import':
        return data
    path, tip = data.rstrip(b'\n').split(b': ')
    pack = r.cwd / path.decode()
    # Compression may differ; the edge must identify the actual installed pack and its tip.
    checksum = pack.read_bytes()[-len(tip)//2:].hex()
    assert path == f'.git/objects/pack/pack-{checksum}.pack'.encode()
    assert r.setup('rev-parse', 'topic').strip() == tip
    assert tip in r.setup('verify-pack', '-v', str(pack.with_suffix('.idx')))
    return tip


import_edges.observe = check_edges


def invalid_tag_signatures(r):
    target = r.setup('hash-object', '-w', '--stdin', data=b'target').strip()
    r.write('sign', b'''#!/bin/sh
cat >/dev/null
case "$1" in
--keyid-format=long) exit 1;;
--status-fd=2)
    echo '[GNUPG:] SIG_CREATED D 1 10 00 1700000000 ABC' >&2
    echo '-----BEGIN PGP SIGNATURE-----'
    echo 'replacement'
    echo '-----END PGP SIGNATURE-----';;
*) exit 1;;
esac
''').chmod(0o755)
    r.setup('config', 'gpg.program', './sign')
    r.setup('config', 'user.signingKey', 'selected')
    for mode in ('strip-if-invalid', 'sign-if-invalid'):
        data = (b'tag ' + mode.encode() + b'\nfrom ' + target +
                b'\ntagger A <a@example.invalid> 1700000000 +0000\ndata <<END\nchanged\n'
                b'-----BEGIN PGP SIGNATURE-----\ninvalid\n-----END PGP SIGNATURE-----\nEND\ndone\n')
        yield step('fast-import', '--quiet', '--signed-tags=' + mode, data=data)
        yield step('cat-file', 'tag', 'refs/tags/' + mode)


def import_policy(r):
    yield step('fast-import', '--quiet', '--stats', data=b'blob\ndata 4\ntip\n\ndone\n')
    yield step('fast-import', '--quiet', '--allow-unsafe-features', data=(
        b'feature export-marks=marks\nblob\nmark :1\ndata 4\ntip\n\ndone\n'))
    yield step('fast-import', '--quiet', '--export-marks=more', data=b'blob\nmark :2\ndata 2\nb\n\ndone\n')
    yield step('fast-import', '--quiet', '--depth', '5', '--date-format', 'raw', '--import-marks=marks',
               '--import-marks=more', '--allow-unsafe-features',
               data=b'feature import-marks=absent\nfeature export-marks=combined\ndone\n')
    # A fatal import creates a PID-named crash report, so compare abort on unsigned input here.
    yield step('fast-import', '--quiet', '--signed-commits=abort', data=(
        b'commit refs/heads/unsigned\ncommitter A <a@example.invalid> 1234567800 +0000\ndata 4\ntip\n\ndone\n'))
    # An absent keyring makes GnuPG create a keybox stamped with the current second.
    home = r.base / '.gnupg'
    home.mkdir(mode=0o700)
    (home / 'pubring.gpg').touch()
    yield step('fast-import', '--quiet', '--signed-commits=strip-if-invalid', data=(
        b'commit refs/heads/conditional\ncommitter A <a@example.invalid> 1234567800 +0000\n'
        b'gpgsig sha1 openpgp\ndata <<END\n-----BEGIN PGP SIGNATURE-----\ninvalid\n'
        b'-----END PGP SIGNATURE-----\nEND\ndata 4\ntip\n\ndone\n'))
    assert b'\ngpgsig ' not in r.setup('cat-file', 'commit', 'refs/heads/conditional')
    for mode in ['strip', 'warn-strip', 'verbatim', 'warn-verbatim']:
        yield step('fast-import', '--quiet', '--signed-commits=' + mode, data=(
            b'commit refs/heads/' + mode.encode() + b'\ncommitter A <a@example.invalid> 1234567800 +0000\n'
            b'gpgsig sha1 ssh\ndata 4\nsig\n\ndata 4\ntip\n\ndone\n'))


def import_gitlink(r):
    old = r.setup('hash-object', '-w', '--stdin', data=b'old').strip()
    new = r.setup('hash-object', '-w', '--stdin', data=b'new').strip()
    r.write('from', b':12345 ' + old + b'\n')
    r.write('to', b':12345 ' + new + b'\n')
    yield step('fast-import', '--quiet', '--rewrite-submodules-from=sub:from',
               '--rewrite-submodules-to=sub:to', data=(
                   b'commit topic\ncommitter A <a@example.invalid> 1234567800 +0000\ndata 4\ntip\n\n'
                   b'M 160000 ' + old + b' sub\n\ndone\n'))
    yield step('rev-parse', 'topic:sub')
    yield step('update-ref', 'another', 'topic')


def import_identity(r):
    # The stream supplies object identities. Reflogs still use the account,
    # even if user.useConfigOnly would prevent an ordinary commit.
    for role in ('AUTHOR', 'COMMITTER'):
        for field in ('NAME', 'EMAIL'):
            r.env.pop(f'GIT_{role}_{field}', None)
    for suffix in (b'auto', b'config'):
        if suffix == b'config':
            r.setup('config', 'user.useConfigOnly', 'true')
        yield step('fast-import', '--quiet', '--export-marks=.git/import-marks', data=(
            b'commit refs/heads/' + suffix + b'\nmark :1\n'
            b'committer Stream <s@example.org> 1234567000 +0000\ndata 4\nbase\n\n'
            b'checkpoint\ncommit refs/heads/' + suffix + b'\nmark :2\n'
            b'committer Stream <s@example.org> 1234567100 +0000\ndata 4\nnext\n\n'
            b'tag tag-' + suffix + b'\nfrom :2\n'
            b'tagger Stream <s@example.org> 1234567200 +0000\ndata 3\ntag\ndone\n'))


def import_failures(ending):
    def scenario(r):
        r.write('base', b'base\n')
        r.setup('add', 'base')
        r.setup('commit', '-qm', 'base')
        r.setup('branch', 'imported/sub')
        old = r.setup('rev-parse', 'refs/heads/imported/sub')
        # A ref namespace conflict and an obstructed export directory fail
        # independently. Neither failure may replace the existing inputs.
        blocker = r.write('blocked', b'local\n')
        inode = blocker.stat().st_ino
        yield step('fast-import', '--quiet', '--export-marks=blocked/marks', data=(
            b'commit refs/heads/imported\nmark :1\ncommitter Test <test@example.org> 1750000000 +0000\n'
            b'data 4\ntext\n\n' + ending))
        assert blocker.read_bytes() == b'local\n' and blocker.stat().st_ino == inode
        assert r.setup('rev-parse', 'refs/heads/imported/sub') == old
        yield step('for-each-ref', '--format=%(refname) %(objectname)', 'refs/heads/imported')
    return scenario


def checkpoint(r):
    yield step('fast-import', '--quiet', '--import-marks-if-exists=.git/prior',
               '--export-marks=.git/prior', data=b'''feature alias
feature get-mark
option git depth=0x5
option git active-branches=0
option git big-file-threshold=1k
option git quiet
blob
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

progress checkpoint saved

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


def replay(r):
    r.setup('commit', '--allow-empty', '-qm', 'root')
    r.setup('tag', 'base')
    r.setup('switch', '-qc', 'topic')
    for path in ['first', 'second']:
        r.write(path, path.encode())
        r.setup('add', path)
        r.setup('commit', '-qm', path)
    r.setup('branch', 'partial', 'HEAD^')
    r.setup('switch', '-q', 'main')
    r.write('other', b'other')
    r.setup('add', 'other')
    r.setup('commit', '-qm', 'main')
    yield step('replay', '--ref-action=print', '--onto=main', '--contained', 'base..topic')
    yield step('replay', '--ref-action=print', '--advance', 'main', 'topic^!')
    yield step('replay', '--onto', 'main', '--ref=refs/heads/result', 'base..topic')
    yield step('replay', '--revert=result', 'result^!')
    r.setup('merge', '--no-edit', 'topic')
    r.env['GIT_COMMITTER_DATE'] = '1700000090 +0000'
    yield step('replay', '--onto', 'base', 'base..main')


def notes(r):
    # Cross both sides of Git's 256-note directory fanout transition.
    data = bytearray(b'blob\nmark :1\ndata 4\nnote\n')
    for n in range(2, 258):
        data.extend(f'commit refs/heads/topic\nmark :{n}\n'.encode())
        data.extend(b'committer Test <test@example.org> 1234567800 +0000\ndata 1\nx\n\n')
    header = (b'commit refs/notes/commits\ncommitter Test <test@example.org> '
              b'1234567801 +0000\ndata 5\nnotes\n')
    data.extend(header)
    for n in range(2, 258):
        data.extend(f'N :1 :{n}\n'.encode())
    data.extend(b'\ncheckpoint\n' + header + b'N ' + b'0' * len(r.setup('hash-object', '--stdin').strip()) + b' :2\n\ndone\n')
    yield step('fast-import', '--quiet', data=bytes(data))


def bisect_paths(r):
    for n in range(7):
        r.write('dir/file' if n % 2 == 0 else 'other', f'{n}\n'.encode())
        r.setup('add', '.')
        r.setup('commit', '-qm', f'change {n}')
    r.setup('tag', 'tip')
    yield step('bisect', 'start', 'tip', 'tip~6', '--', 'dir')
    yield step('bisect', 'bad')
    yield step('bisect', 'start', 'tip', 'invalid', '--')
    yield step('bisect', 'start', 'tip', 'tip~6', '--', 'other')
    yield step('bisect', 'start', 'tip', 'tip~6', '--', 'missing')
    yield step('bisect', 'start', 'foo', 'bar')
    yield step('bisect', 'reset')


def bisect(r):
    for n in range(1, 8):
        r.write('file', f'{n}\n'.encode())
        r.setup('add', 'file')
        r.setup('commit', '-qm', f'subject {n}')
        r.setup('tag', f'c{n}')
    yield step('bisect', 'start', '--no-checkout', 'c7', 'c1')
    yield step('bisect', 'start', '--no-checkout', 'c7', 'c1')
    yield step('bisect', 'terms')
    yield step('bisect', 'visualize', '--format=%H')
    yield step('bisect', 'view', 'log', '--oneline')
    yield step('bisect', 'bad')
    yield step('bisect', 'good')
    yield step('bisect', 'log')
    yield step('bisect', 'reset')
    yield step('bisect', 'start', '--no-checkout')
    yield step('bisect', 'good', 'c1', 'c2')
    yield step('bisect', 'bad', 'c7')
    yield step('bisect', 'next')
    yield step('bisect', 'reset')
    yield step('bisect', 'start', '--no-checkout', '--term-new=fixed', '--term-old', 'broken', '--first-parent')
    yield step('bisect', 'terms', '--term-good')
    yield step('bisect', 'broken', 'c1')
    yield step('bisect', 'fixed', 'c7')
    yield step('bisect', 'fixed')
    yield step('bisect', 'broken')
    yield step('bisect', 'log')
    r.write('saved-log', r.setup('bisect', 'log').replace(b'\n', b'\r\n'))
    yield step('bisect', 'reset')
    yield step('bisect', 'replay', 'saved-log')
    yield step('bisect', 'log')
    yield step('bisect', 'reset')
    yield step('bisect', 'start', '--no-checkout')
    yield step('bisect', 'old', 'c1')
    yield step('bisect', 'new', 'c7')
    yield step('bisect', 'reset')
    yield step('bisect', 'start', 'c7', 'c1')
    yield step('bisect', 'bad')
    yield step('bisect', 'good')
    yield step('bisect', 'log')
    yield step('bisect', 'reset')
    yield step('bisect', 'start', '--no-checkout', 'c7', 'c1')
    yield step('bisect', 'skip')
    yield step('bisect', 'skip', 'c1..c3', 'c4..c6')
    yield step('bisect', 'log')
    yield step('bisect', 'reset')
    yield step('bisect', 'start', 'c7', 'c1')
    yield step('bisect', 'run', 'sh', '-c', 'test "$(cat file)" -lt 5')
    yield step('bisect', 'log')
    yield step('bisect', 'reset')
    yield step('bisect', 'start', '--no-checkout', 'c7', 'c1')
    yield step('bisect', 'run', 'false')
    yield step('bisect', 'reset')
    yield step('bisect', 'start', '--reset-when-found', 'c7', 'c5')
    yield step('bisect', 'bad')
    yield step('bisect', 'start', 'c7', 'c1')
    yield step('bisect', 'run', '--reset-when-found=found', 'sh', '-c', 'test "$(cat file)" -lt 5')


def bisect_merges(r):
    r.setup('commit', '--allow-empty', '-qm', 'base')
    r.setup('tag', 'base')
    for branch in ['left', 'right']:
        r.setup('switch', '-qc', branch, 'base')
        for n in range(3):
            r.setup('commit', '--allow-empty', '-qm', f'{branch}-{n}')
    yield step('bisect', 'start', '--no-checkout', 'right', 'left')
    yield step('bisect', 'good')
    yield step('bisect', 'reset')
    r.setup('merge', '--no-edit', 'left')
    for flags in [(), ('--first-parent',)]:
        yield step('bisect', 'start', '--no-checkout', *flags, 'right', 'base')
        yield step('bisect', 'skip')
        yield step('bisect', 'reset')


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
                 ('--no-name', 'branch1', 'branch2'),
                 ('--independent', 'branch2', 'base', 'branch1', 'branch10'),
                 ('--current', 'branch2'), ('--current', '--list', 'branch1', 'branch10')]:
        yield step('show-branch', *args)
    r.env['GIT_COMMITTER_DATE'] = '1700000080 +0000'
    r.setup('commit', '--allow-empty', '-qm', 'longer first-parent chain')
    yield step('show-branch', 'branch1', 'branch10')
    yield step('show-branch', 'branch10', 'branch1')
    r.env['GIT_TEST_DATE_NOW'] = '1700000090'
    yield step('show-branch', '--reflog', 'branch10')
    yield step('show-branch', '--reflog=2,1', '--list', 'branch10')


def export_tagger(r):
    r.setup('commit', '--allow-empty', '-qm', 'base')
    target = r.setup('rev-parse', 'HEAD').strip()
    raw = b'object ' + target + b'\ntype commit\ntag legacy\n\nmessage\n'
    tag = r.setup('hash-object', '--literally', '-t', 'tag', '-w', '--stdin', data=raw).strip().decode()
    r.setup('update-ref', 'refs/tags/legacy', tag)
    yield step('fast-export', '--fake-missing-tagger', 'legacy')


def export_sources(r):
    r.setup('commit', '--allow-empty', '-qm', 'root')
    r.setup('switch', '-qc', 'other')
    r.setup('commit', '--allow-empty', '-qm', 'side base')
    r.setup('switch', '-q', 'main')
    r.setup('commit', '--allow-empty', '-qm', 'ours')
    r.setup('merge', '--no-edit', 'other')
    r.env['GIT_COMMITTER_DATE'] = '1700000040 +0000'
    r.setup('switch', '-q', 'other')
    r.setup('commit', '--allow-empty', '-qm', 'new side')
    r.setup('switch', '-q', 'main')
    r.setup('commit', '--allow-empty', '-qm', 'new main')
    yield step('fast-export', '--all')


def export_dash_ref(r):
    r.write('note', b'one revision\n')
    r.setup('add', 'note')
    r.setup('commit', '-qm', 'write note')
    r.setup('update-ref', 'refs/heads/--topic', 'HEAD')
    yield step('fast-export', '--end-of-options', '--topic')


def export_replacement(r):
    r.write('original', b'content\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'original')
    r.setup('mv', 'original', 'renamed')
    tree = r.setup('write-tree').strip().decode()
    replacement = r.setup('commit-tree', tree, '-m', 'replacement').strip().decode()
    r.setup('replace', 'HEAD', replacement)
    r.write('renamed', b'changed\n')
    r.setup('commit', '-qam', 'child')
    yield step('fast-export', '--all')
    yield step('-c', 'core.useReplaceRefs=false', 'fast-export', 'HEAD')


def replacement_objects(r):
    r.write('dir/old', b'old\n')
    r.write('other/new', b'longer replacement\n')
    r.write('original', b'old\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    base, tree, blob = r.setup('rev-parse', 'HEAD', 'HEAD:dir', 'HEAD:dir/old').decode().split()
    r.setup('replace', tree, 'HEAD:other')
    yield step('fast-export', 'HEAD')
    r.setup('replace', blob, 'HEAD:other/new')
    yield step('fast-export', 'HEAD')
    query = f'cat-blob {blob}\nls {tree} old\nls {base} dir/new\ndone\n'.encode()
    yield step('fast-import', '--quiet', data=query)
    yield step('-c', 'core.useReplaceRefs=false', 'fast-import', '--quiet', data=query)
    yield step('fast-import', '--quiet', data=b'blob\nmark :1\ndata 4\nold\n\ncat-blob :1\ndone\n')
    yield step('fast-import', '--quiet', data=(
        'commit refs/heads/imported\ncommitter Test <test@example.org> 1234567901 +0000\n'
        f'data 3\nmsg\nfrom {base}\nM 100644 {blob} dir/added\n\ndone\n').encode())
    yield step('--no-replace-objects', 'ls-tree', '-r', 'imported')


def export_moves(r):
    r.write('from here', b'old\n')
    r.write('unchanged', b'other\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('mv', 'from here', 'z')
    r.write('a copy', b'old\n')
    r.write('extra', b'other\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'copy before rename')
    r.write('a copy', b'new\n')
    r.write('late', b'old\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'copy from modified source')
    yield step('fast-export', '-M', 'HEAD')
    yield step('fast-export', '-C', '--all')
    yield step('fast-export', '-C', '-C', '--all')
    yield step('fast-export', '-C', '-C', 'HEAD', '--', 'extra')
    yield step('fast-export', '-C', '-C', 'HEAD', '--', 'unchanged', 'extra')


def export_anonymous(r):
    r.write('private/retain', b'secret content\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'private subject', '--author=Other <other@example.org>')
    tip = r.setup('rev-parse', 'HEAD').strip().decode()
    for path in ('first', 'second'):
        r.setup('update-index', '--add', '--cacheinfo', '160000,' + tip + ',' + path)
    r.setup('commit', '-qm', 'same gitlink twice')
    r.setup('tag', '-am', 'private message', 'release')
    yield step('fast-export', '--anonymize', '--all', '--anonymize-map=retain',
               '--anonymize-map=private:unused', '--anonymize-map=private:custom')
    yield step('fast-export', '--anonymize', '--no-data', 'HEAD')
    yield step('fast-export', '--anonymize-map=private', '--all')
    yield step('fast-export', '--anonymize', '--anonymize-map=private:', '--all')


def export(r):
    import os
    r.write('file', b'one\ntwo\n')
    r.write('dir/a b', b'binary\0blob')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('tag', '-am', 'release', 'v1')
    r.setup('mv', 'dir/a b', 'moved')
    # Force commit -a to refresh the post-rename ctime even with second-resolution stat checks.
    moved = r.root / 'moved'
    os.utime(moved, (1577880000,) * 2)
    r.write('file', b'one\nnew\n')
    r.setup('commit', '-qam', 'new')
    r.setup('repack', '-ad')
    debug = r.setup('ls-files', '--debug', 'moved')
    assert b'mtime: 1577880000:0' in debug
    assert b'ctime: %d:%d' % divmod(moved.stat().st_ctime_ns, 10**9) in debug
    for args in [('--signed-tags=verbatim',), ('--use-done-feature',),
                 ('HEAD',), ('--all',), ('--no-data', 'HEAD'),
                 ('--show-original-ids', '--use-done-feature', '--all'),
                 ('--progress=2', '--all'), ('--progress', '1', '--no-data', '--all'),
                 ('--full-tree', 'HEAD'), ('HEAD^..HEAD',),
                 ('--reference-excluded-parents', 'HEAD^..HEAD'),
                 ('--tag-of-filtered-object=rewrite', '^v1^{commit}', 'v1'),
                 ('--end-of-options', 'HEAD', '--', 'moved'),
                 ('HEAD', '--', 'dir'), ('HEAD', '--', 'missing'),
                 ('HEAD', '--', '--', 'missing'), ('HEAD', '--', '--first-parent'),
                 ('--refspec', 'refs/heads/main:refs/heads/renamed', 'main'),
                 ('--refspec=refs/heads/*:refs/export/heads/*', '--refspec=refs/tags/*:refs/export/tags/*',
                  'refs/heads/main', 'refs/heads/main', 'refs/tags/v1'),
                 ('--refspec', ':refs/heads/deleted')]:
        yield step('fast-export', *args)
    yield step('fast-export', '--import-marks-if-exists=.git/exported',
               '--export-marks=.git/exported', 'HEAD')
    yield step('fast-export', '--import-marks=.git/exported', 'HEAD')
    r.write('file', b'change after checkpoint\n')
    r.setup('commit', '-qam', 'tip')
    r.setup('tag', '-am', 'filtered', 'later')
    for mode in ('rewrite', 'drop'):
        yield step('fast-export', '--tag-of-filtered-object=' + mode, 'later', '--', 'moved')
    r.setup('tag', '-d', 'later')
    yield step('fast-export', '--import-marks=.git/exported', '--export-marks=.git/exported', 'HEAD')
    r.setup('checkout', '-q', '--detach')
    yield step('fast-export', '--all')
    r.setup('commit', '--allow-empty', '-qm', 'detached')
    yield step('fast-export', '--all')
    sig = b'-----BEGIN SSH SIGNATURE-----\nexample\n-----END SSH SIGNATURE-----\n'
    identity = b'A <a@example.com> 1234567800 +0000\n'
    yield step('fast-import', '--quiet', data=(
        b'commit refs/heads/signed\nmark :1\ncommitter ' + identity +
        b'gpgsig sha1 ssh\ndata %d\n%s\n' % (len(sig), sig) +
        b'gpgsig sha256 ssh\ndata %d\n%s\n' % (len(sig), sig) +
        b'data 4\ntip\n\ntag signed-tag\nfrom :1\ntagger ' + identity +
        b'data %d\ntag\n%s\ndone\n' % (len(sig) + 4, sig)))
    for mode in ['strip', 'verbatim', 'warn-strip', 'warn-verbatim']:
        yield step('fast-export', '--signed-commits=' + mode, '--signed-tags=' + mode, 'signed-tag')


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
    r.setup('commit', '--allow-empty', '-qm', 'unchanged')
    commits = r.setup('rev-list', 'HEAD')
    trees = r.setup('rev-parse', 'HEAD^^^{tree}', 'HEAD^{tree}').splitlines()
    requests = b'heading\n' + commits + b' '.join(trees) + b'\n'
    requests += b' '.join(commits.splitlines()[::2]) + b'\n'
    for args in [('--root', '--always'), ('-z', '--root'), ('--name-status',), ('--no-commit-id',)]:
        yield step('diff-tree', '-r', '--stdin', *args, data=requests)


cases = {'streams.export-tagger': export_tagger, 'streams.modified': modified, 'streams.ingest': ingest,
         'streams.invalid-tag-signatures': invalid_tag_signatures,
         'streams.export-replacement': export_replacement, 'streams.export-dash-ref': export_dash_ref,
         'streams.export-moves': export_moves,
         'streams.replacement-objects': replacement_objects,
         'streams.export-anonymous': export_anonymous,
         'streams.import-policy': import_policy,
         'streams.import-edges': import_edges,
         'streams.gitlink': import_gitlink,
         'streams.import-identity': import_identity, 'streams.export-sources': export_sources,
         'streams.import-failures-eof': import_failures(b''), 'streams.import-failures-done': import_failures(b'done\n'),
         'streams.annotate': annotate, 'streams.pairs': pairs,
         'streams.checkpoint': checkpoint, 'streams.export': export, 'streams.branches': branches,
         'streams.replay': replay,
         'streams.bisect-paths': bisect_paths,
         'streams.bisect': bisect, 'streams.bisect-merges': bisect_merges,
         'streams.notes': notes}
