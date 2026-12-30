"""Identify branch tracking separately from clone initialization and module relocation."""
import os


WRITERS = ('clone-local', 'clone-claimed')
STAGE = '../.fori-stage-#/.fori-stage-#/'


def tracking(writer, events, *, expected=None):
    root = '../copy/' if writer == 'clone-local' else STAGE
    admins = [root+'.git/']
    if writer == 'clone-claimed':
        admins.append(root+'.git/modules/sub/')
    operations = [(op, path) for op, _, path in events]
    selected = {}
    end = 0
    for admin in admins:
        # The branch move precedes tracking; the next checkout or relocation
        # write is not part of the batch, even when it also writes config.lock.
        anchor = ('rename', admin+'refs/heads/main')
        if operations.count(anchor) != 1 or operations.index(anchor) < end:
            raise ValueError(('missing or duplicate clone branch publication', writer, admin))
        start = operations.index(anchor)+1
        config = admin+'config'
        group = [('close', config), ('write', config+'.lock'), ('close', config+'.lock'), ('rename', config)]
        count = 2 if operations[start+4:start+8] == group else 1
        if expected is None:
            expected = count
        end = start+4*count
        following = root+('one' if writer == 'clone-local' else '.gitmodules')
        if admin != admins[0]:
            following = config+'.lock'
        if operations[start:end+1] != group*count + [('write', following)] or count != expected:
            raise ValueError(('wrong clone tracking schedule', writer, admin, operations[start:end+1]))
        for event in events[start:end]:
            key = tuple(event)
            if key in selected:
                raise ValueError(('duplicate clone target', key))
            selected[key] = 'parent' if admin == admins[0] else 'child'
    return selected


def failed(r, result, site):
    if (result.returncode != 128 or b'fatal:' not in result.stderr or os.strerror(site[3]).encode() not in result.stderr
            or os.path.lexists(r.base/'copy') or any(r.base.glob('.fori-stage-*'))):
        raise RuntimeError(('failed tracking update left a clone or lost the error', site, result.returncode, result.stderr[:240]))


def published(r, writer, tip):
    dest = r.base/'copy'
    if (dest.is_symlink() or not dest.is_dir() or any(r.base.glob('.fori-stage-*'))
            or r.git('symbolic-ref HEAD', cwd=dest) != b'refs/heads/main'):
        raise RuntimeError('wrong clone HEAD or leftover private stage')
    copies = [(dest, tip.encode())]
    if writer == 'clone-claimed':
        copies.append((dest/'sub', r.git('rev-parse HEAD:sub')))
    for path, oid in copies:
        if (not path.is_dir() or path.is_symlink() or r.git('rev-parse HEAD', cwd=path) != oid
                or r.git('config --local -z --get-all branch.main.remote', cwd=path) != b'origin\0'
                or r.git('config --local -z --get-all branch.main.merge', cwd=path) != b'refs/heads/main\0'
                or r.git('rev-parse main@{upstream}', cwd=path) != oid):
            raise RuntimeError(('incomplete clone tracking', path.name))
        if writer == 'clone-claimed':
            if r.git('status --porcelain', cwd=path):
                raise RuntimeError(('dirty recursive clone', path.name))
            r.git('fsck --full --strict', cwd=path)
