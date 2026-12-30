"""Two independent message replacements in one interpret-trailers invocation."""
import os
import re
import stat


WRITER = 'trailers-in-place'
COMMAND = 'interpret-trailers --in-place --trailer Key=new out/first out/second'
MESSAGES = (
    ('first', 0o640, b'First subject\n\nBody.\n', b'First subject\n\nBody.\n\nKey: new\n'),
    ('second', 0o600, b'Second subject\n\nKey: old\n', b'Second subject\n\nKey: old\nKey: new\n'),
)
GIT_TEMP = re.compile(r'out/git-interpret-trailers-[A-Za-z0-9]{6}')
NATIVE_TEMP = re.compile(r'out/tmp_fori_[0-9]+_[0-9]+')


def target(op, path):
    if path in ('out/first', 'out/second'):
        return path
    if op in ('write', 'close'):
        if GIT_TEMP.fullmatch(path):
            return 'out/git-interpret-trailers-#'
        if NATIVE_TEMP.fullmatch(path):
            return 'out/tmp'
    if op == 'close' and (draft := re.fullmatch(r'out/tmp_fori_[0-9]+_([01]) \(deleted\)', path)):
        # Keep the draft number: only the interrupted input's final cleanup may use it.
        return 'out/deleted-' + draft[1]
    raise RuntimeError(('unexpected trailer target', op, path))


def schedule(git):
    # Git processes each input in turn. Native binds and verifies the entire batch first.
    events = []
    if not git:
        events = [('close', 1, 'out/first'), ('close', 2, 'out/second'),
                  ('close', 3, 'out/first'), ('close', 4, 'out/second')]
    temp = 'out/git-interpret-trailers-#' if git else 'out/tmp'
    for n, name in enumerate(('out/first', 'out/second'), 1):
        events.append(('write', n, temp))
        if not git:
            events.append(('close', 3 + 2*n, name))
        events.extend([('close', n if git else 4 + 2*n, temp), ('rename', n, name)])
    return events


def inventory(events, records, git):
    if events != schedule(git):
        raise RuntimeError(('unexpected trailer publication schedule', events))
    pattern = GIT_TEMP if git else NATIVE_TEMP
    drafts = [(op, path) for op, path in records if pattern.fullmatch(path)]
    writes = [path for op, path in drafts if op == 'write']
    if (len(writes) != 2 or writes[0] == writes[1]
            or drafts != [(op, path) for path in writes for op in ('write', 'close')]):
        raise RuntimeError(('mismatched trailer drafts', drafts))


def prepare(root):
    out = root/'out'
    out.mkdir()
    for name, mode, before, _ in MESSAGES:
        path = out/name
        path.write_bytes(before)
        path.chmod(mode)


def check(out, originals, published):
    if out.is_symlink() or sorted(p.name for p in out.iterdir()) != ['first', 'second']:
        raise RuntimeError('unexpected trailer output inventory')
    for i, (name, mode, before, after) in enumerate(MESSAGES):
        path = out/name
        original = originals[i]
        old = os.fstat(original.fileno())
        current = path.lstat()
        installed = i < published
        if (current.st_mode != stat.S_IFREG | mode or current.st_nlink != 1
                or os.path.samestat(current, old) == installed or old.st_nlink != int(not installed)
                or os.pread(original.fileno(), len(before) + 1, 0) != before
                or path.read_bytes() != (after if installed else before)):
            raise RuntimeError(('incorrect trailer replacement', name, published))


def success(out, originals, result):
    if result.returncode or result.stdout or result.stderr:
        raise RuntimeError(('unexpected trailer result', result.returncode, result.stdout, result.stderr[:200]))
    check(out, originals, 2)


def failure(out, originals, result, site, git, observed):
    events = schedule(git)
    op, nth, _, _ = site
    # Only the selected syscall class is traced. A failed input close still drops its draft.
    cleanup = not git and op == 'close' and nth in (5, 7)
    expected = [e for e in events if e[0] == op][:nth + cleanup]
    if cleanup and observed != expected:
        expected[-1] = ('close', nth + 1, 'out/deleted-0' if nth == 5 else 'out/deleted-1')
    if observed != expected:
        raise RuntimeError(('unexpected interrupted trailer trace', site, observed))
    first = events.index(('rename', 1, 'out/first'))
    published = int(events.index(site[:3]) > first)
    if (result.returncode != 128 or result.stdout or not result.stderr.startswith(b'fatal: ')
            or os.fsencode(os.strerror(site[3])) not in result.stderr):
        raise RuntimeError(('unexpected trailer failure', site, result.returncode, result.stdout, result.stderr[:200]))
    check(out, originals, published)
    print('checked trailer prefix', site, 'first' if published else 'empty', flush=True)
