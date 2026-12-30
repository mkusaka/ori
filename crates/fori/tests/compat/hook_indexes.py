"""Commit hooks own private regular replacements, not shared or special files."""
import os
import stat

from index_retirement import image
from overlap import FORI, GIT, Repo, check


COMMAND = {False: 'commit -qm selected -a', True: 'commit -qm selected --only two'}
EDITS = {
    'regular': 'mv ../copy "$GIT_INDEX_FILE"',
    'link': 'ln "$GIT_INDEX_FILE" ../alias',
    'symlink': 'rm "$GIT_INDEX_FILE"; ln -s ../../copy "$GIT_INDEX_FILE"',
    'fifo': 'rm "$GIT_INDEX_FILE"; mkfifo "$GIT_INDEX_FILE"',
}


def fixture(base, exe, partial):
    r = Repo(base, exe, {}, partial, algorithm='sha256' if partial else 'sha1')
    (r.root/'one').write_bytes(b'other staged work\n')
    r.git('add one')
    (r.root/'two').write_bytes(b'selected\n')
    hooks = r.dot/'hooks'
    hooks.mkdir(exist_ok=True)
    for name, script in [('post-commit', 'echo ran >>../post'), ('reference-transaction', 'echo "$1" >>../events')]:
        hook = hooks/name
        hook.write_text('#!/bin/sh\n'+script+'\n')
        hook.chmod(0o755)
    return r


def run_hook(r, partial, edit, veto):
    hook = r.dot/'hooks/commit-msg'
    hook.write_text('#!/bin/sh\nset -e\ncp "$GIT_INDEX_FILE" ../copy\n'+EDITS[edit]+
                    '\nls -di "$GIT_INDEX_FILE" >>../receipt\nexit '+str(int(veto))+'\n')
    hook.chmod(0o755)
    p = r.run(COMMAND[partial], exe=r.exe)
    hook.unlink()
    row, = (r.base/'receipt').read_text().splitlines()
    inode, name = row.split(maxsplit=1)
    path = r.root/name
    pattern = 'next-index-*.lock' if partial else 'index.lock'
    check(path.parent == r.dot and path.match(pattern), ('wrong hook index', path))
    return p, path, int(inode)


def completed(r, partial):
    check(r.oid('HEAD^') == r.b and r.git('show HEAD:two') == b'selected'
          and r.git('show HEAD:one') == (b'one' if partial else b'other staged work')
          and r.git('show :one') == b'other staged work', 'lost staged or selected changes')
    check((r.base/'post').read_bytes() == b'ran\n', 'wrong post-commit count')
    state = r.verify()
    check(not r.errors, r.errors)
    return image(r), state, (r.base/'events').read_bytes()


def trial(base, exe, partial, edit, veto):
    r = fixture(base, exe, partial)
    before = image(r)
    index = (r.dot/'index').read_bytes()
    p, path, inode = run_hook(r, partial, edit, veto)
    if edit == 'regular' and not veto:
        check(not p.returncode, ('regular replacement failed', p.stderr))
        return completed(r, partial)
    check(p.returncode == (1 if veto else 128) and b'HEAD was updated' not in p.stderr,
          (edit, veto, p.returncode, p.stderr))
    check(image(r) == before and (r.dot/'index').read_bytes() == index and not (base/'events').exists(),
          ('published after hook refusal', edit, veto))
    if edit != 'regular':
        check(os.path.lexists(path), ('lost disputed hook index', partial, edit, veto))
        stamp = path.lstat()
        check(stamp.st_ino == inode and b'expected a private regular index' in p.stderr,
              ('wrong hook refusal', edit, veto, p.stderr))
        if edit == 'link':
            check(stamp.st_nlink == 2 and os.path.samestat(stamp, (base/'alias').lstat())
                  and path.read_bytes() == (base/'copy').read_bytes(), 'changed linked index')
        elif edit == 'symlink':
            check(os.readlink(path) == '../../copy' and path.samefile(base/'copy'), 'changed symlink')
        else:
            check(stat.S_ISFIFO(stamp.st_mode), 'changed FIFO')
        path.unlink()  # Only the peer releases the disputed name.
    r.verify()
    check(not r.errors, r.errors)
    retry = r.run(COMMAND[partial], exe=exe)
    check(not retry.returncode, ('retry failed', retry.stderr))
    return completed(r, partial)


def check_hook_indexes(base):
    regular = rejected = vetoed = 0
    for partial in COMMAND:
        root = base/('partial' if partial else 'all')
        expected = trial(root/'clean', GIT, partial, 'regular', False)
        check(trial(root/'veto', GIT, partial, 'regular', True) == expected, 'Git retry mismatch')
        if FORI == GIT:
            continue
        for edit in EDITS:
            for veto in (False, True):
                actual = trial(root/f'{edit}-{veto}', FORI, partial, edit, veto)
                check(actual == expected, ('different hook result', partial, edit, veto))
                if edit == 'regular':
                    regular += 1
                elif veto:
                    vetoed += 1
                else:
                    rejected += 1
    if FORI == GIT:
        print('PASS hook indexes Git only regular 4')
    else:
        print('PASS hook indexes regular', regular, 'rejected', rejected, 'veto', vetoed)
