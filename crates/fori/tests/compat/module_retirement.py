"""An empty .gitmodules blob can be published before submodule removal starts."""
import os
import re
import stat

import writers


WRITERS = ('module-rm-populated', 'module-rm-embedded')
DIRECTORY = '.git/objects/tmp_objdir'
SITES = (('unlink', DIRECTORY+'/tmp'), ('rmdir', DIRECTORY))


def selected(writer, op, path):
    return writer in WRITERS and (op, path) in SITES


def inventory(writer, events):
    sites = [e for e in events if selected(writer, e[0], e[2])]
    if sites != [(op, 1, path) for op, path in SITES]:
        raise RuntimeError(('missing or shifted object retirement', writer, sites))
    return sites


def transactions(r):
    return list((r.dot/'objects').glob('tmp_objdir-*'))


def inputs(r):
    # Decoded index equality alone cannot detect replacing an unchanged child or index.
    paths = [r.dot/'index', r.root/'.gitmodules', r.root/'sub/one', r.root/'sub/two', r.root/'sub/.git']
    admin = paths[-1] if paths[-1].is_dir() else r.dot/'modules/sub'
    paths += [admin/'index', admin/'config']
    image = {}
    for path in paths:
        info = path.lstat()
        image[path] = (info.st_dev, info.st_ino, info.st_mode, path.read_bytes() if stat.S_ISREG(info.st_mode) else None)
    return image


class Removal:
    def __init__(self, r, writer, site):
        if transactions(r) or site[1] != 1 or not selected(writer, site[0], site[2]):
            raise RuntimeError(('unexpected object transaction baseline', writer, site))
        self.r, self.writer, self.site = r, writer, site
        self.algorithm = r.git('rev-parse --show-object-format').decode()
        self.before = writers.retry_state(r, self.algorithm)
        self.original = inputs(r)
        self.blob = r.git('hash-object --stdin')
        if self.blob in self.before['objects'] or 'error' in self.before['objects']:
            raise RuntimeError('missing fresh empty blob transaction')
        self.directory = None
        self.retained = {}

    def failed(self, result, records, stack):
        r = self.r
        op, _, _, error = self.site
        directory = op == 'rmdir'
        pattern = r'\.git/objects/tmp_objdir-fori-\d+-\d+'
        if not directory:
            pattern += r'/tmp_fori_\d+_\d+'
        # The temporary file gets one checked cleanup attempt on unwind. A directory
        # retirement error instead leaves the exact empty private directory behind.
        if not records or records[0][0] != op or not re.fullmatch(pattern, records[0][1]):
            raise RuntimeError(('wrong object retirement target', records))
        target = r.root/records[0][1]
        attempts = [row for row in records if row[1].startswith(DIRECTORY)]
        if attempts != [records[0]] * (1 if directory else 2):
            raise RuntimeError(('unexpected object cleanup attempts', records))
        action = b'remove temporary object directory' if directory else b'remove temporary object'
        diagnostic = b"fatal: cannot " + action + b" '" + os.fsencode(target) + b"': " + os.fsencode(os.strerror(error))
        if result.returncode != 128 or result.stderr.splitlines() != [diagnostic + f' (os error {error})'.encode()]:
            raise RuntimeError(('wrong object retirement failure', self.site, result.returncode, result.stderr[:240]))
        expected = self.before | {'objects': self.before['objects'] | {self.blob: (b'blob', b'')}}
        if directory:
            fd = os.open(target, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
            stack.callback(os.close, fd)
            self.directory = target, os.fstat(fd)
            self.retained = {str(target.relative_to(r.base)): stat.S_IFDIR | 0o700}
            expected.update(self.retained)
        self.check_directory()
        if inputs(r) != self.original:
            raise RuntimeError('failed object retirement changed removal inputs')
        actual = writers.retry_state(r, self.algorithm)
        if actual != expected:
            changed = sorted(k for k in expected.keys() | actual.keys() if expected.get(k) != actual.get(k))
            raise RuntimeError(('wrong pre-removal image', changed))
        if r.git('-C sub rev-parse HEAD') != r.private_tip:
            raise RuntimeError('lost private child before removal')
        r.git('-C sub fsck --full --strict')
        writers.check_locks(r)
        print('verified removal stopped before child edits', self.writer, self.site, self.blob.decode(), flush=True)

    def check_directory(self):
        if transactions(self.r) != ([self.directory[0]] if self.directory else []):
            raise RuntimeError('unexpected object transaction residue')
        if self.directory:
            path, original = self.directory
            current = path.lstat()
            if (not os.path.samestat(original, current) or current.st_mode != stat.S_IFDIR | 0o700
                    or current.st_uid != os.geteuid() or any(path.iterdir())):
                raise RuntimeError('changed retained object directory')

    def retried(self, result):
        if result.returncode or result.stdout != b"rm 'sub'\n":
            raise RuntimeError(('failed removal retry', result.returncode, result.stderr[:240]))
        self.check_directory()
        if self.directory:
            path, meta = self.directory
            print('retained empty object transaction', path.name, meta.st_dev, meta.st_ino, flush=True)
        writers.check_locks(self.r)
        writers.check_child(self.r)
        writers.check_publication(self.r, self.writer)
        if self.r.git('rev-parse :.gitmodules') != self.blob or self.r.git('show :.gitmodules'):
            raise RuntimeError('retry did not stage the empty manifest')
        self.r.git('fsck --full --strict')
        print('verified removal retry', self.writer, self.site, 'child', self.r.private_tip.decode(), flush=True)
