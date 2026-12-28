#!/usr/bin/env python3
"""Compares upstream Git and ori, one shell snippet at a time.

usage: run.py [--upstream DIR] [--ori DIR] [--jobs N] [--again N] [--record-known] [--dir DIR]
              [--limit SECONDS] [--results DIR] [-v] [cases...]

Every line of cases/<name> is run by sh in a new directory prepared by
cases/<name>.setup, once with each implementation as `git`; upstream runs the
setup, which can include others by `. "$CASES/<name>.setup"`, and every run gets
a copy of the result at the same path. Exit status, standard output, standard
error and all files below the directory must be equal, with their modes, links and extended
attributes; of their times, whether the command kept them, set them to now or to another
value, and whether those in an index are the ones of the files. If a line writes to standard
output and to standard error, both run again with one pipe for the two. Lines that start with `known:` have a
difference that is meant. cases/<name>.known holds, for each of
them, what differs, how upstream ended and exactly what ori did; anything else is
unexpected. --record-known writes these files: review the change as you would code. They are
made on macOS; cases/<name>.linux.known has the entries that are others on Linux, also for lines without
the mark, which are equal on macOS and may be so on Linux.

A line that starts with `waits:` never ends with either of them, because its programs wait for each
other: after WAIT seconds it is stopped as soon as none of them uses the processor any more. It is
unexpected if it ends.

Any other line that meets a time limit, with one program or with both and in any of its runs, is not
compared: it is "not run (time limit)", never equal, and has to be repeated on a machine with less load.
That is the general limit (--limit) and SIGALRM, with which a limit of the line itself or of git ends a
command (`alarm`, `git upload-pack --timeout`), if the status of the command is seen. Lines that start with
`known:` can have SIGALRM in their record. Not seen is a loop of a line that gives up, or a limit after which git
goes on. DIR/results.jsonl has the seconds of each run for both (output, one pipe, statuses), and how upstream and
each of its commands ended, also for lines that are equal.

A line with several commands runs once more to see the status of each program under test, wherever it
is in the line; its own status is only that of the last one. Whether a program still
writes when its reader has ended depends on the time: for a command whose output or errors go to a pipe
("|" after its status), SIGPIPE with one program and 0 with the other are no unexpected difference. Such a line is not
equal either, but "equal apart from SIGPIPE in a pipe", and the results have both. --only-statuses compares nothing else.

A line that prints NO_EVENTS had a daemon that macOS gave no events. That is unexpected, also with both. Only the
lines that ../events.tsv lists run again, alone, if they differ and fseventsd started meanwhile: ../events.py has the
rule. If that happens each time they are counted as not run. DIR/results.jsonl has the start times of fseventsd
before and after each line, and what differed in the runs that were repeated; DIR/events.jsonl has what the log
of the system says about the time of each failure of a listed line.

Processes that a line leaves in the background may still change files: they are waited for. It is
unexpected if one is there after BACKGROUND seconds, also with both, and an error in a setup.

With --again, upstream runs each line with an unexpected difference N more times, and the
report says whether upstream alone varies. It stays an unexpected difference.

--results writes a line of JSON for each case to DIR/results.jsonl, and what was compared to
DIR/meta.json. With a directory that has results of the same programs it goes on after them.

If there is a file cases/<name>.env, all of this is repeated for each of its
lines, with the variables that the line assigns.

With --processes, the commands that git starts are compared as well: their arguments,
directory, changes to the environment, order and exit status, from GIT_TRACE and
GIT_TRACE2_EVENT, and the numbers of its fsyncs. Lines that set these themselves are not
affected; those that print the environment or run many processes at once can differ.
Where a shell script of upstream is a program of ori (SCRIPTS), what the script itself traces is left
out, but not what the commands do that it starts. If the line or the setup limits the size of files
(ulimit -f), which holds for traces, too, these are written to pipes. A trace that cannot be
read is unexpected, also for a known difference, and so are other processes than upstream's
in a line whose known difference is as recorded.
"""
import argparse, collections, concurrent.futures as cf, contextlib, ctypes, errno, fcntl, hashlib, hmac, json, os, re, select, shlex, shutil, signal, stat, struct, subprocess, sys, tempfile
import threading, time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
sys.dont_write_bytecode = True
import events
from patterns import accepting

WORK = Path(os.environ.get("ORI_WORK", HERE.parents[1] / ".work"))
# The same dates everywhere: objects and reflogs must be identical.
ENV = {
    "LC_ALL": "C", "TZ": "UTC", "GIT_CONFIG_NOSYSTEM": "1", "GIT_PAGER": "cat", "EDITOR": ":",
    "GIT_AUTHOR_NAME": "A U Thor", "GIT_AUTHOR_EMAIL": "author@example.com",
    "GIT_AUTHOR_DATE": "1112911993 -0700",
    "GIT_COMMITTER_NAME": "C O Mitter", "GIT_COMMITTER_EMAIL": "committer@example.com",
    "GIT_COMMITTER_DATE": "1112911993 -0700",
    # Progress that is only shown when something takes long depends on the load.
    "GIT_PROGRESS_DELAY": "1000",
}


# Tables of reftable get random names.
TABLE = accepting(rb"(-0x[0-9a-f]{12}-)[0-9a-f]{8}(\.(?:ref|log))")
# So do the files that "git unpack-file" makes, which end up in conflict markers.
UNPACKED = accepting(rb"(<<<<<<<|\|{7}|>>>>>>>) \.merge_file_[A-Za-z0-9]{6}$", re.M)
# The keybox of GnuPG has the times at which it was made and last maintained at the start of its header.
KEYBOX = accepting(rb"(\x00\x00\x00\x20\x01.{3}KBXf.{4}).{8}", re.S)
# The token of the built-in file system monitor (number of flushes, process number, time and number
# of events), or the time in nanoseconds for a hook of version 1.
TOKEN = accepting(rb"(builtin:\d+)\.\d+\.\d{8}T\d{6}\.\d{6}Z(:\d+\0)|^(\x00\x00\x00\x02)\d{19}(?=\0)")


def attributes(path):
    """The extended attributes, without those that the system sets on every file."""
    if sys.platform != "darwin":
        names = [n for n in os.listxattr(path, follow_symlinks=False) if n != "security.selinux"]
        return b"".join(b" %s=%r" % (os.fsencode(n), os.getxattr(path, n, follow_symlinks=False)) for n in sorted(names))
    path, nofollow = os.fsencode(path), 1
    size = LIBC.listxattr(path, None, 0, nofollow)
    if size <= 0:
        return b""
    names = ctypes.create_string_buffer(size)
    size = LIBC.listxattr(path, names, size, nofollow)
    found = b""
    for name in sorted(names.raw[:max(size, 0)].split(b"\0")[:-1]):
        if name != b"com.apple.provenance":
            value = ctypes.create_string_buffer(65536)
            length = LIBC.getxattr(path, name, value, len(value), 0, nofollow)
            found += b" %s=%r" % (name, value.raw[:max(length, 0)])
    return found


LIBC = ctypes.CDLL(None)
LIBC.listxattr.restype = LIBC.getxattr.restype = ctypes.c_ssize_t
LIBC.listxattr.argtypes = [ctypes.c_char_p, ctypes.c_void_p, ctypes.c_size_t, ctypes.c_int]
LIBC.getxattr.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_void_p, ctypes.c_size_t, ctypes.c_uint32, ctypes.c_int]


def work_tree(path):
    """The directory with the files of the index at `path`, or None."""
    for parent in path.parents:
        if (parent / "gitdir").is_file():  # of a linked work tree
            return (parent / (parent / "gitdir").read_text().strip()).parent
        if (parent / "HEAD").is_file() and (parent / "config").is_file():
            found = re.search(r"^\s*worktree\s*=\s*(.+?)\s*$", (parent / "config").read_text(errors="replace"), re.M)
            if found:
                return parent / found[1]
        if parent.name == ".git":
            return parent.parent
        if (parent / ".git").exists():
            return parent
    return None


def freshness(stats, path):
    """Whether the data from stat(), as of now, is that of the file."""
    if not any(stats[:4]):
        return b"none"  # never compared with a file
    try:
        info = path.lstat()
    except OSError:
        return b"gone"
    now = [info.st_ctime_ns // 10**9, info.st_ctime_ns % 10**9, info.st_mtime_ns // 10**9, info.st_mtime_ns % 10**9,
           info.st_dev & 0xffffffff, info.st_ino & 0xffffffff]
    if list(stats) == now:
        return b"fresh"
    now[1] = now[3] = 0
    # Which fields of an old one are right by chance depends on the second in which the files were copied.
    return b"fresh, no ns" if list(stats) == now else b"old"


def untracked_cache(data):
    """The parts of the extension UNTR that do not come from stat()."""
    size, at = data[0] & 127, 0
    while data[at] & 128:
        at += 1
        size = (size + 1 << 7) + (data[at] & 127)
    at += 1
    ident, rest = data[at:at + size], data[at + size:]
    # Two times stat data (36 bytes) and the flags of the directory walk.
    return ident + b" flags " + rest[72:76].hex().encode()


def index(data, sizes=None, top=None):
    """The content of an index file without inode numbers and times; other data as it is.

    With a list for the sizes of the files in the entries, everything else is kept, and of the times
    whether they are those of the files in the directory `top`. interop.py
    calls this without it: there, `ls-files --debug` shows whether the data from stat() is right."""
    if data[:4] != b"DIRC":
        return data
    exact = sizes is not None
    version, count = struct.unpack(">II", data[4:12])
    for rawsz in 20, 32:
        try:
            found, seen, pos, name = [b"version %d" % version], [], 12, b""
            for _ in range(count):
                stats = struct.unpack(">10I", data[pos:pos + 40])
                mode, uid, gid, size = stats[6:]
                oid = data[pos + 40:pos + 40 + rawsz].hex().encode()
                at = pos + 40 + rawsz
                flags, = struct.unpack(">H", data[at:at + 2])
                at += 2
                extended = 0
                if flags & 0x4000:
                    extended, = struct.unpack(">H", data[at:at + 2])
                    at += 2
                if version == 4:
                    strip = data[at] & 127
                    while data[at] & 128:
                        at += 1
                        strip = (strip + 1 << 7) + (data[at] & 127)
                    at += 1
                end = data.index(b"\0", at)
                name = name[:len(name) - strip] + data[at:end] if version == 4 else data[at:end]
                pos = end + 1 if version == 4 else pos + (end - pos + 8 & ~7)
                found.append(b"%o %s %x %x %s" % (mode, oid, flags & 0xf000, extended, name))
                if exact:
                    times = freshness(stats[:6], top / os.fsdecode(name)) if top else b"stat" if any(stats[:4]) else b"none"
                    found[-1] += b" %s %d %d" % (times, uid, gid)
                seen.append(size)
            while pos < len(data) - rawsz:
                signature, size = data[pos:pos + 4], int.from_bytes(data[pos + 4:pos + 8], "big")
                assert signature.isalnum()
                content = data[pos + 8:pos + 8 + size]
                if not exact:
                    content = content if signature in (b"TREE", b"REUC", b"sdir") else b""
                elif signature == b"link":
                    content = content[rawsz:]  # after the name of the shared index, a hash over times
                elif signature == b"UNTR" and content:
                    content = untracked_cache(content)
                elif signature == b"FSMN" and content[:4] == b"\0\0\0\1":
                    content = content[:4] + content[12:]  # after the time
                elif signature == b"FSMN":
                    content = TOKEN.sub(rb"\1\3.X\2", content)
                elif signature == b"EOIE" and any(e.startswith(b"FSMN") for e in found):
                    content = content[:4]  # before a hash over sizes, which depend on the process number
                found.append(signature + content)
                pos += 8 + size
            assert pos == len(data) - rawsz
            trailer = data[pos:]
            algorithm = hashlib.sha1 if rawsz == 20 else hashlib.sha256
            found.append(b"no checksum" if not any(trailer) else
                         b"checksum" if trailer == algorithm(data[:pos]).digest() else b"WRONG checksum")
            if exact:
                sizes += seen
            return b"\n".join(found)
        except (AssertionError, ValueError, struct.error, IndexError):
            pass
    # Damaged by a case; nobody knows which bytes of it are times.
    return b"unknown index of %d bytes" % len(data)


def times(root):
    return {os.path.join(base, name): os.lstat(os.path.join(base, name)).st_mtime_ns
            for base, dirs, files in os.walk(root) for name in dirs + files}


def tree(root, sizes=None, before=None, start=0):
    """What is below root. `sizes` gets those of index files, see index(); with it, more is compared.
    `before` has the times of the files at the time `start`."""
    exact = sizes is not None
    found = {".": b"%o" % root.lstat().st_mode} if exact else {}
    shared = {}  # by directory and content: the sizes

    def changed(path, info):
        old = (before or {}).get(str(path))
        if info.st_mtime_ns == old:
            return b" kept"
        second, rest = divmod(info.st_mtime_ns, 10**9)
        # utime() with time(NULL), as in commit-graph.c, sets the start of the second in which the command runs.
        return b" set" if info.st_mtime_ns >= start or not rest and second >= start // 10**9 else b" set to %d" % second

    def unreadable(error):
        found[os.path.relpath(error.filename, root)] += f" unreadable: {error.strerror}".encode()

    for base, dirs, files in os.walk(root, onerror=unreadable):
        for name in dirs + files:
            path = Path(base, name)
            info = path.lstat()
            mode = info.st_mode
            key = os.fsdecode(TABLE.sub(rb"\1X\2", os.fsencode(path.relative_to(root))))
            if stat.S_ISLNK(mode):
                data = b"link " + os.fsencode(os.readlink(path))
            elif stat.S_ISREG(mode):
                if not mode & 0o400:
                    path.chmod(stat.S_IMODE(mode) | 0o400)  # `mode` is compared; see also what is in it
                data = path.read_bytes()
                if data[:4] == b"DIRC":
                    seen = sizes.setdefault(key, []) if exact else None
                    data = index(data, seen, work_tree(path) if exact else None)
                elif name == "pubring.kbx" and (header := KEYBOX.match(data)):
                    data = header[1] + b"<times> " + data[header.end():]
                data = (b"%o" % stat.S_IMODE(mode) + (b" links %d" % info.st_nlink if exact else b"") + b"\n"
                        + UNPACKED.sub(rb"\1 .merge_file_X", TABLE.sub(rb"\1X\2", data)))
            else:
                data = b"%o" % mode
            if exact:
                head, newline, rest = data.partition(b"\n")
                data = head + changed(path, info) + attributes(path) + newline + rest
            if name.startswith("sharedindex."):
                # Named by a hash over times, so that there can be several with the same entries.
                same = shared.setdefault((os.path.dirname(key), data), [])
                same.append(sizes.pop(key, []) if exact else [])
                continue
            while exact and key in found:
                key += "'"  # another table of the same updates
            found[key] = data
    for (directory, data), seen in sorted(shared.items()):
        key = os.path.join(directory, "sharedindex.X")
        while key in found:
            key += "'"
        found[key] = data
        if exact:
            sizes[key] = [max(values) for values in zip(*seen)]  # 0 is equal to every size
    return found


def same_sizes(a, b):
    """The size is 0 if the file was changed in the second in which the index was written."""
    return len(a) == len(b) and all(x == y or not x or not y for x, y in zip(a, b))


def work(group):
    """The time that the git programs of a process group have used, or None if one is running."""
    listing = subprocess.run(["ps", "-axo", "pgid=,pid=,state=,time=,comm="], capture_output=True, text=True).stdout
    found = [line.split(None, 4) for line in listing.splitlines()]
    found = [x for x in found if x[0] == str(group) and os.path.basename(x[4]).startswith("git")]
    return None if any(x[2][0] == "R" for x in found) else [(x[1], x[3]) for x in found]


def end_group(group):
    """Ends what a line leaves behind in the process group that shell() made for it."""
    listing = subprocess.run(["ps", "-axo", "pgid=,pid="], capture_output=True, text=True).stdout
    members = [int(pid) for pgid, pid in map(str.split, listing.splitlines()) if int(pgid) == group]
    if group in members:
        return  # the shell of the line is gone, so that this is another group with the same number
    for pid in members:
        try:
            os.kill(pid, signal.SIGKILL)
        except ProcessLookupError:
            pass


def wait(process, waits, limit):
    """communicate(), for a line that does not end only until its programs just wait."""
    start = time.time()
    while waits and time.time() - start < limit:
        before = work(process.pid)
        try:
            return process.communicate(timeout=WAIT if time.time() - start < WAIT else 5)
        except subprocess.TimeoutExpired:
            if before and before == work(process.pid) and time.time() - start > WAIT + 4:
                raise
    return process.communicate(timeout=0 if waits else limit)


def shell(first, script, root, variables, cases=HERE / "cases", together=False, waits=False, limit=None, file=None):
    path = f"{first}:/usr/bin:/bin:/usr/sbin:/sbin"
    env = {**ENV, **variables, "HOME": str(root / "home"), "PATH": path, "CASES": str(cases)}
    # Maintenance goes on in the background, without these outputs. It inherits `alive` as well.
    ended, low = os.pipe()
    # Not one of the numbers that scripts use, or that they expect to be closed.
    alive = fcntl.fcntl(low, fcntl.F_DUPFD_CLOEXEC, 100)
    os.close(low)
    left = False
    try:
        p = subprocess.Popen(["/bin/sh", "-c", script], cwd=root / "repo", env=env, start_new_session=True, pass_fds=[alive],
                             stdin=subprocess.DEVNULL, stdout=file or subprocess.PIPE, stderr=subprocess.STDOUT if together else subprocess.PIPE)
    finally:
        os.close(alive)
    def written(out, err):
        if file:
            file.seek(0)
            out = file.read()
            file.seek(0)
            file.truncate()
        return out, err

    try:
        out, err = written(*wait(p, waits, limit or TIMEOUT))
        left = not select.select([ended], [], [], BACKGROUND)[0]
    except subprocess.TimeoutExpired:
        os.killpg(p.pid, signal.SIGKILL)
        out, err = written(*p.communicate())
        done = subprocess.CompletedProcess(script, "timeout", out, err)
        done.left = False
        return done
    finally:
        os.close(ended)
    if left:
        end_group(p.pid)
    done = subprocess.CompletedProcess(script, p.returncode, out, err)
    done.left = left
    return done


TIMEOUT, WAIT = 600, 30
ALARM = -signal.SIGALRM, 128 + signal.SIGALRM
ALARM_TRACED = accepting(rf"\n +(signal {signal.SIGALRM:d}|child_exit {ALARM[1]})$", re.M)
SIGPIPE = f"{128 + signal.SIGPIPE}|"
APART = "equal apart from SIGPIPE in a pipe"
# How long curl tried, in the messages of git-remote-http.
CONNECTING = accepting(r"(Failed to connect to \S+ port \d+ after )\d+(?= ms: )")
LIMIT_MET = "not run (time limit)"
BACKGROUND = 60  # more than maintenance needs on a loaded machine


SCRIPTS = accepting(r"git-(merge-(resolve|octopus|one-file)|submodule)")
SETUP = accepting(r"\['git(-sh-i18n--envsubst'|', '(sh-i18n--envsubst'|--exec-path'\]|rev-parse', '--git-path', 'objects'\]))")


LIMIT = accepting(r"\bulimit\s+(-[SH]\s+)*-[SH]?f")


class Pipe(threading.Thread):
    """Reads a trace of commands that cannot write files of any size."""

    def __init__(self, path):
        super().__init__(daemon=True)
        os.mkfifo(path)
        # Open for writing as well: there is no end between two writers.
        self.fd, self.path, self.data = os.open(path, os.O_RDWR), path, b""
        self.ending, self.ended, self.left = threading.Event(), threading.Event(), False
        self.start()

    def run(self):
        while not self.ending.is_set() or select.select([self.fd], [], [], 0)[0]:
            if select.select([self.fd], [], [], 0.05)[0]:
                self.data += os.read(self.fd, 65536)
        # A process that was left behind must not be ended by SIGPIPE.
        rest = os.open(self.path, os.O_RDONLY | os.O_NONBLOCK) if self.left else None
        os.close(self.fd)
        self.path.unlink()
        self.ended.set()
        while rest is not None:
            select.select([rest], [], [])
            if not os.read(rest, 65536):
                os.close(rest)
                rest = None

    def end(self, left):
        """What was written; all of it if no process is left."""
        self.left = left
        self.ending.set()
        self.ended.wait()
        return self.data


def separate(events, directory):
    """Makes files for each process, as Git does itself in a directory."""
    directory.mkdir()
    found = {}
    for line in events.splitlines(True):
        try:
            sid = json.loads(line)["sid"]
        except ValueError:
            sid = None  # processes() complains
        found[sid] = found.get(sid, b"") + line
    for number, text in enumerate(found.values()):
        (directory / str(number)).write_bytes(text)


SID = r"\d{8}T\d{6}\.\d{6}Z-(H[0-9a-f]{8}|Localhost)-P[0-9a-f]{8}"
NONCE = accepting(r"(?<=\bGIT_PUSH_CERT_NONCE=)(\d+)-([0-9a-f]{40}|[0-9a-f]{64})\b")


def nonces(line, directories):
    """The line of a trace without the time of a nonce, if that has the hash that the time demands:
    HMAC of the seed, with "<directory>:<time>" as the key."""
    def check(nonce):
        repo = re.search(r"\bGIT_QUARANTINE_PATH=(\S+?)/objects/", line)
        config = Path(repo[1], "config").read_text() if repo else ""
        seeds = re.findall(r"^\s*certNonceSeed = (\S+)$", config, re.M | re.I)
        algo = "sha1" if len(nonce[2]) == 40 else "sha256"
        for directory in directories:
            if seeds and hmac.new(f"{directory}:{nonce[1]}".encode(), seeds[-1].encode(), algo).hexdigest() == nonce[2]:
                return f"<time>-<{algo} for {directory}>"
        return f"<time>-{nonce[2]} (wrong)"
    return NONCE.sub(check, line)


# Those of mkstemps() and of File::Temp in git-send-email, with the text before them.
RANDOM = accepting(r"(\.git_(?:signing_buffer|signing_key|vtag|cron_edit)_tmp|/schedule_[a-z]+_|/sharedindex_|/ref_migration\.)([A-Za-z0-9]{6})\b"
                   r"|(\.gitsendemail\.header\.)(\w{6})\b|((?<='format-patch', '-o', ')[^']*/)(\w{10})(?=')", re.A)


def clean(value, prefix, root, names=None):
    """Without what is another name or number in every run. `names` gets the random names."""
    # Upstream runs in its build directory, where the programs are not in a directory of their own.
    value = str(value)
    if prefix == WORK / "upstream":
        # It runs where it was built, but was built for this place.
        value = value.replace(f"{WORK / 'upstream-install'}/", f"{prefix}/")
    value = value.replace(f"{prefix}/libexec/git-core/", "<prefix>/").replace(str(prefix), "<prefix>").replace(str(root), "<root>")
    if names is not None:
        names.update(name[name.lastindex] for name in RANDOM.finditer(value))
    value = RANDOM.sub(lambda name: name[name.lastindex - 1] + "X" * len(name[name.lastindex]), value)
    value = re.sub(r"((?:tmp|ref-tips|merge_file|shallow|git-blob|git-difftool)[\w.-]*[-_.])[A-Za-z0-9]{6}\b", r"\1XXXXXX", value)
    return re.sub(r"\b\d{3,}\b", "N", value)


# More than one command, or one that is not a program under test and may start several.
SEVERAL = re.compile(r"[;|&`\n]|\$\(|^(?!\s*(\w+=\S*\s+)*(git|scalar)\b)")


def observable(line):
    """Whether statuses() can run the line. The observers would be in the way of one that asks for the number of a
    process, and of alarm(): they would get the signal, and a program without end would go on until TIMEOUT."""
    return bool(SEVERAL.search(line.removeprefix("known:"))) and not line.startswith("waits:") and not re.search(r"\$!|\balarm\b", line)


def observers(directory, bin_dir, pipe):
    """Programs that start those of `bin_dir` and write how they ended to `pipe`, but not
    for what these start: whether they find that in PATH is their own matter."""
    directory.mkdir()
    # Another process writes them: a process that a thread starts meanwhile has the open file for a moment,
    # and Linux does not run a program that is open for writing ("Text file busy").
    write = ""
    for program in bin_dir.iterdir():
        if re.match(r"git\b|scalar$", program.name):
            text = f"""#!/bin/sh
test -z "$ORI_OBSERVED" || exec {shlex.quote(str(program))} "$@"
ORI_OBSERVED=1 {shlex.quote(str(program))} "$@"
s=$?
p=
test -p /dev/fd/1 || test -p /dev/fd/2 && p='|'
printf '%s%s %s\\0' "$s" "$p" "{program.name} $*" >{shlex.quote(str(pipe))}
exit $s
"""
            observer = shlex.quote(str(directory / program.name))
            write += f"cat >{observer} <<'END OF OBSERVER'\n{text}END OF OBSERVER\nchmod 755 {observer}\n"
    subprocess.run(["/bin/sh", "-e"], input=write.encode(), check=True)
    return directory


def statuses(bin_dir, line, variables, root, cases, before, limit=None):
    """How often each command of a line ended with each status, and the seconds of this run. The line runs once more
    for this, as the observers are in the way of signals, for example; nothing else of this run is compared."""
    directory, name = root.with_name("observers"), root.with_name("statuses")
    pipe = Pipe(name)
    try:
        with tempfile.TemporaryFile(dir=root.parent) as file:  # so that a pipe at a command is one of the line
            done = run(observers(directory, bin_dir, name), line, variables, root, cases, before, together=True, limit=limit, file=file)
    finally:
        shutil.rmtree(directory, ignore_errors=True)
        text = pipe.end(False)
    found = collections.Counter()
    for entry in text.decode(errors="backslashreplace").split("\0")[:-1]:
        status, command = entry.split(" ", 1)
        found[f"{status}: {clean(command, bin_dir.parent, root)}"] += 1
    if done["status"] == "timeout":
        found["timeout"] += 1
    return found, done["seconds"]


def without_mark(statuses, sigpipe=True):
    """The statuses without the mark of a pipe, which `test -p` sometimes misses: it alone is no difference.
    Without `sigpipe`, that of a command that writes to a pipe counts as 0."""
    found = collections.Counter()
    for entry, count in statuses.items():
        status, _, command = entry.partition(": ")
        found["0" if status == SIGPIPE and not sigpipe else status.removesuffix("|"), command] += count
    return found


def limits(results):
    """Where a time limit ended something, for each program and run."""
    met = []
    for side, result in results.items():
        for where, status in ("", result["status"]), (" with one pipe", result.get("status together")):
            if status == "timeout" or status in ALARM:
                met.append(f"{side}{where}: {status}")
        met += [f"{side}, status of a command: {x}" for x in sorted(result.get("statuses", ()))
                if x == "timeout" or re.match(rf"{ALARM[1]}\|?: ", x)]
        met += [f"{side}, in the trace: {x.splitlines()[0]}" for x in sorted(result["processes"]) if ALARM_TRACED.search(x)]
    return met


def processes(trace, prefix, root):
    """What was traced, for each process with the commands that it starts in order, and
    what stands for the session IDs. Raises ValueError if that cannot be read."""
    found, sids, names, directories = collections.Counter(), {}, set(), set()
    raw = []

    def cleaned(value):
        raw.append(str(value))
        return clean(value, prefix, root, names)

    scripted = False
    for path in (trace / "events").iterdir():
        lines, name = [], None
        for line in path.read_text(errors="replace").splitlines():
            e = json.loads(line)
            if e["event"] == "start":
                name = [os.path.basename(e["argv"][0]), *e["argv"][1:]]
            elif e["event"] in ("child_start", "exec"):
                scripted |= any(SCRIPTS.fullmatch(os.path.basename(word)) for word in e["argv"])
                lines.append(cleaned([e.get(k) for k in ("event", "child_class", "hook_name", "cd", "use_shell", "exe", "argv")]))
            elif e["event"] == "error":
                # Nobody sees those of a daemon.
                lines.append(f"error {cleaned(CONNECTING.sub(r'\1<time>', str(e.get('msg'))))}")
            elif e["event"] == "child_exit":
                lines.append(f"child_exit {e['code']}")
            elif e["event"] in ("exit", "signal"):
                lines.append(f"{e['event']} {e.get('code', e.get('signo'))}")
            elif e["event"] == "counter" and e["category"] == "fsync":
                lines.append(f"fsync {e['name']} {e['count']}")
        if name is None:
            raise ValueError(f"no start of a process in a trace of {path.stat().st_size} bytes")
        if re.fullmatch(f"{SID}(/{SID})*", e["sid"]):
            hosts = "/".join(host[1] for host in re.finditer(SID, e["sid"]))
            sids[e["sid"]] = f"<sid {hosts} of {clean(name, prefix, root)}>"
        if "receive-pack" in name:
            directories.add(name[-1])
        words = list(name)
        command = words.pop(0)
        while words and words[0].startswith("-"):
            del words[:2 if words[0] in ("-c", "-C") else 1]
        if SCRIPTS.fullmatch(command) or words[:1] == ["submodule"]:
            scripted = True
        else:
            found[cleaned(name) + "".join("\n      " + l for l in lines)] += 1
    commands = (trace / "commands").read_text(errors="replace").splitlines() if (trace / "commands").exists() else []
    # Also where the line sends the events somewhere else.
    scripted |= any(SCRIPTS.fullmatch(word[1]) for word in map(re.compile(r"trace: run_command: (\S+)").match, commands) if word)
    if scripted:
        # git-sh-setup and git-sh-i18n
        return collections.Counter({p: n for p, n in found.items() if not SETUP.match(p)}), sids
    for line in commands:
        if line.startswith("trace: run_command:"):
            found[cleaned(nonces(line, directories))] += 1
    for name in names:
        # The same in all places, and another one where it was.
        places = sorted(clean(text, prefix, root) for text in raw if name in text)
        found["a random name in" + "".join("\n      " + place for place in places)] += 1
    return found, sids


def prepare(upstream, setup, variables, root, cases):
    """Runs the setup in `root`, which is part of the output of some commands,
    and moves the result away. Returns the times of the files."""
    (root / "home").mkdir(parents=True)
    (root / "repo").mkdir()
    prepared = shell(upstream, setup, root, variables, cases)
    # Only the last status is that of the script; a command that dies on the way leaves cases that test nothing.
    if prepared.returncode or prepared.stderr.startswith(b"fatal: ") or b"\nfatal: " in prepared.stderr:
        sys.exit(f"setup failed: {prepared.stderr.decode()}")
    if EXHAUSTED in prepared.stdout + prepared.stderr:
        sys.exit(f"no processes left in a setup, run again later: {prepared.stderr.decode()}")
    if prepared.left:
        sys.exit(f"a process of a setup still runs after {BACKGROUND} s:\n{setup}")
    before = times(root)
    root.rename(root.with_name("prepared"))
    # An index written in the second of the files has suspect entries: not only for the first command, which is upstream's.
    time.sleep(1.02 - time.time() % 1)
    return before


NO_EVENTS = b"=no file events\n"
EXHAUSTED = b"Resource temporarily unavailable"
WAITS = 10, 30, 60, 120


def run(*args, **options):
    """What `run_once()` returns, but not of a run in which the machine had no process or thread left:
    both sides could fail in the same way and be equal."""
    for wait in *WAITS, None:
        result = run_once(*args, **options)
        if not any(EXHAUSTED in x for x in (result["stdout"], result["stderr"] or b"", *result["files"].values())):
            return result
        if wait is None:
            # Results that were written stay; the same command goes on from there.
            sys.exit(f"no processes left, run again later: {args[1]}")
        print(f"no processes left, waiting {wait} s: {args[1]}", file=sys.stderr, flush=True)
        time.sleep(wait)


def run_once(bin_dir, line, variables, root, cases, before, together=False, traced=False, waits=False, limited=False, limit=None, file=None):
    """`together`: only the status and the output, through one pipe. `traced`: also the processes.
    `limited`: the size of files is."""
    subprocess.run(["cp", "-Rp", root.with_name("prepared"), root], check=True)
    trace = root.with_name("trace")
    pipes = []
    if traced:
        trace.mkdir(parents=True)
        if limited:
            pipes = [Pipe(trace / name) for name in ("events", "commands")]
        else:
            (trace / "events").mkdir()
        variables = {**variables, "GIT_TRACE2_EVENT": str(trace / "events"), "GIT_TRACE2_EVENT_NESTING": "1",
                     "GIT_TRACE": str(trace / "commands"), "GIT_TRACE_BARE": "1",
                     # bin-wrappers/git sets it, which saves git-mergetool--lib a process.
                     "MERGE_TOOLS_DIR": str(bin_dir.parent / "libexec/git-core/mergetools")}
    # From a file, as the clock of the file system may be behind the other one.
    clock = root.with_name("clock")
    clock.touch()
    # Whole seconds: git gives some files the current time without the fraction.
    start = clock.lstat().st_mtime_ns // 10**9 * 10**9
    begin = time.monotonic()
    done = shell(bin_dir, line, root, variables, cases, together, waits, limit, file)
    seconds = round(time.monotonic() - begin, 2)
    sizes = {}
    result = {"status": done.returncode, "stdout": done.stdout, "stderr": done.stderr, "left": done.left, "seconds": seconds,
              "files": {} if together else tree(root, sizes, before, start), "sizes": sizes}
    result["processes"], result["trace"] = collections.Counter(), None
    if pipes:
        events, commands = (pipe.end(done.left) for pipe in pipes)
        separate(events, trace / "events")
        (trace / "commands").write_bytes(commands)
    if traced:
        try:
            result["processes"], sids = processes(trace, bin_dir.parent, root)
            # GIT_TRACE2_PARENT_SID, for hooks that print their environment. The longest first, as they start with those of their parents.
            for sid in sorted(sids, key=len, reverse=True):
                for name in ("stdout", "stderr"):
                    result[name] = result[name] and result[name].replace(sid.encode(), sids[sid].encode())
        except ValueError as e:
            result["trace"] = str(e)
    shutil.rmtree(trace, ignore_errors=True)
    subprocess.run(["chmod", "-R", "u+rwx", root], stderr=subprocess.DEVNULL)
    shutil.rmtree(root)
    return result


def known_differences(directory, name):
    """What the .known files say here, and what they say on macOS."""
    path = directory / f"{name}.known"
    common = json.loads(path.read_text()) if path.exists() else {}
    path = directory / f"{name}.linux.known"
    own = json.loads(path.read_text()) if sys.platform == "linux" and path.exists() else {}
    return {**common, **own}, common


def identity(program):
    text = subprocess.run([program, "version", "--build-options"], capture_output=True, text=True).stdout
    commit = re.search(r"^built from commit: (\S+)", text, re.M)
    return {"sha256": hashlib.sha256(Path(program).read_bytes()).hexdigest(), "commit": commit and commit[1]}


@contextlib.contextmanager
def scratch_directory():
    """A temporary directory, also for programs that still write to it at the end of the run."""
    path = tempfile.mkdtemp(prefix="ori-diff-")
    try:
        yield path
    finally:
        end = time.monotonic() + 60
        while os.path.lexists(path):
            try:
                shutil.rmtree(path)
            except OSError as e:
                if e.errno not in (errno.ENOENT, errno.ENOTEMPTY) or time.monotonic() > end:
                    print(f"cannot remove {path}: {e}", file=sys.stderr)
                    break
                time.sleep(0.5)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--upstream", default=WORK / "upstream", type=Path, help="build directory")
    ap.add_argument("--ori", default=WORK / "ori-install", type=Path)
    ap.add_argument("--jobs", type=int, default=6)
    ap.add_argument("--again", type=int, default=0, metavar="N")
    ap.add_argument("--record-known", action="store_true")
    ap.add_argument("--dir", default=HERE / "cases", type=Path, help="directory with the cases")
    ap.add_argument("--limit", type=float, default=TIMEOUT, metavar="SECONDS", help="for each run of a line")
    ap.add_argument("--results", type=Path, metavar="DIR")
    ap.add_argument("-v", action="store_true", help="show the values that differ")
    ap.add_argument("--processes", action="store_true", help="also compare the commands that git starts")
    ap.add_argument("--only-statuses", action="store_true", help="compare only those, for lines with several commands")
    ap.add_argument("--locale", help="LC_ALL of the cases that do not set it, for instance de_DE.UTF-8")
    ap.add_argument("cases", nargs="*")
    args = ap.parse_args()
    # The cases run elsewhere: with relative directories PATH would select the system's Git.
    # Upstream without symlinks, as its bin-wrappers name it: hooks print GIT_TEXTDOMAINDIR.
    args.upstream, args.ori, args.dir = args.upstream.resolve(), args.ori.absolute(), args.dir.absolute()
    upstream_bin, ori_bin = args.upstream / "bin-wrappers", args.ori / "bin"
    # Without this check a missing build would silently select the system's Git.
    for path in (upstream_bin, ori_bin):
        version = subprocess.run([path / "git", "version"], capture_output=True, text=True).stdout
        if not version.startswith("git version 2.98.0"):
            sys.exit(f"{path}/git is not a build of 2.98.0: {version!r}")
    # Both read upstream's translations; they only matter with another locale than C.
    ENV["GIT_TEXTDOMAINDIR"] = str(args.upstream / "po/build/locale")
    if args.locale:
        ENV["LC_ALL"] = args.locale
    watching = {tuple(x.split("\t", 1)) for x in events.watching("case")}
    names = args.cases or sorted(p.name for p in args.dir.iterdir() if not p.suffix)
    jobs = []
    for name in names:
        setup = args.dir / f"{name}.setup"
        setup = setup.read_text() if setup.exists() else ""
        variants = args.dir / f"{name}.env"
        variants = variants.read_text().splitlines() if variants.exists() else [""]
        lines = (args.dir / name).read_text().splitlines()
        jobs += [(name, setup, line, variant) for variant in variants for line in lines
                 if line and not line.startswith("#")]
        if stale := {x for x in watching if x[0] == name} - {(name, line) for line in lines}:
            sys.exit(f"{events.LIST} has a line that is not in {args.dir / name}: {stale.pop()[1]}")
    if args.only_statuses:
        jobs = [j for j in jobs if observable(j[2])]

    def normalize(value, prefix):
        return value.replace(os.fsencode(prefix), b"<prefix>") if isinstance(value, bytes) else value

    def differences(up, ori):
        found = {}
        for key in ("status", "stdout", "stderr"):
            a, b = normalize(up[key], WORK / "upstream-install"), normalize(ori[key], args.ori)
            if a != b:
                found[key] = a, b
        if up["left"] != ori["left"]:
            found["a process left behind"] = up["left"], ori["left"]
        # Only if there is nothing else that explains it.
        if not found and "together" in up:
            a, b = (normalize(x["together"], prefix) for x, prefix in ((up, WORK / "upstream-install"), (ori, args.ori)))
            if a != b:
                found["stdout and stderr in one pipe"] = a, b
        for path in sorted(up["files"].keys() | ori["files"].keys()):
            a, b = up["files"].get(path), ori["files"].get(path)
            if a != b:
                found[f"file {path}"] = a, b
            elif not same_sizes(up["sizes"].get(path, []), ori["sizes"].get(path, [])):
                found[f"sizes in {path}"] = up["sizes"].get(path), ori["sizes"].get(path)
        a, b = up.get("statuses", collections.Counter()), ori.get("statuses", collections.Counter())
        if without_mark(a, False) != without_mark(b, False):
            found["status of a command"] = sorted((a - b).elements()), sorted((b - a).elements())
        return found

    def compare(job):
        """The result of the last run, what differed in those before it, and all start times of fseventsd."""
        runs, lost = events.attempts(lambda: compare_once(job), (job[0], job[2]) in watching, lambda result: bool(result[3]),
                                     f"{job[0]} {job[3]}: {job[2]}")
        *same, result, measured = runs[-1][0]
        # What differs with a time limit says nothing about the events either.
        result = events.LOST if lost and result != LIMIT_MET else result
        return *same, result, [run[3] for run, _ in runs[:-1]], [times for _, times in runs], measured

    def compare_once(job):
        try:
            return compare_line(job)
        except OSError as e:
            if e.errno not in (errno.ENOENT, errno.ENOTEMPTY):
                raise
            # Something changes the files that nobody waits for. It is a result of this line, not the end of the
            # run; and the next line does not go on with what may be left of the area.
            thread.areas.pop((job[0], job[3]), None)
            return job[0], job[3], job[2], [f"  files that change while the runner reads: {e}"], None, "equal", {}

    def compare_line(job):
        name, setup, line, variant = job
        variables = dict(word.split("=", 1) for word in variant.split())
        waits, limited = line.startswith("waits:"), bool(LIMIT.search(line) or LIMIT.search(setup))
        script = line.removeprefix("known:").removeprefix("waits:")
        # Such a case is equal for every program.
        if subprocess.run(["/bin/sh", "-n", "-c", script]).returncode:
            sys.exit(f"the shell cannot read this case: {name}: {line}")
        several = observable(line)
        # Every thread prepares each area once.
        areas = thread.__dict__.setdefault("areas", {})
        root = areas.get((name, variant))
        if root is None:
            top = Path(tempfile.mkdtemp(dir=scratch)) / "w"
            root = areas[name, variant] = top, prepare(upstream_bin, setup, variables, top, args.dir)
        root, before = root

        def observe(program, both):
            if args.only_statuses:
                found, seconds = statuses(program, script, variables, root, args.dir, before, args.limit)
                return {"status": None, "stdout": b"", "stderr": b"", "left": False, "files": {}, "sizes": {}, "trace": None,
                        "processes": collections.Counter(), "statuses": found, "seconds": {"statuses": seconds}}
            result = run(program, script, variables, root, args.dir, before, traced=args.processes, waits=waits, limited=limited, limit=args.limit)
            result["seconds"] = {"output": result["seconds"]}
            if both or both is None and result["stdout"] and result["stderr"]:
                again = run(program, script, variables, root, args.dir, before, together=True, waits=waits, limit=args.limit)
                result["status together"], result["seconds"]["one pipe"] = again["status"], again["seconds"]
                result["together"] = b"%s\n%s" % (str(again["status"]).encode(), again["stdout"])
            if several:
                result["statuses"], result["seconds"]["statuses"] = statuses(program, script, variables, root, args.dir, before, args.limit)
            return result

        up = observe(upstream_bin, None)
        ori = observe(ori_bin, "together" in up)
        found = differences(up, ori)
        record = None
        # Without the mark, a line that is equal on macOS can have a record for Linux.
        here = found and " ".join([line, *variant.split()]) in known_differences(args.dir, name)[0]
        if (here or line.startswith("known:")) and not args.only_statuses:
            text = {key: normalize(ori[key], args.ori).decode(errors="backslashreplace").replace(str(root), "<root>")
                    for key in ("stdout", "stderr")}
            record = {"differs": list(found), "upstream status": up["status"], "status": ori["status"], **text}
        report = [f"  {key}:\n    - {a!r:.1500}\n    + {b!r:.1500}" for key, (a, b) in found.items()]
        others = len(report)
        for sign, only in ("-", up["processes"] - ori["processes"]), ("+", ori["processes"] - up["processes"]):
            report += [f"  process {sign} {p}" for p in only]
        if record and report[others:]:
            record["processes"] = report[others:]
        for sign, side in ("-", up), ("+", ori):
            if side["trace"]:
                report.append(f"  trace {sign} cannot be read: {side['trace']}")
                record = None
        if silent := [side for side, x in (("upstream", up), ("ori", ori)) if NO_EVENTS in x["stdout"]]:
            report.append(f"  macOS gave no events to the daemon of {' and '.join(silent)}")
            record = None
        if report and record is None and args.again:
            # What upstream starts can vary by itself like everything else.
            itself = [observe(upstream_bin, "together" in up) for _ in range(args.again)]
            varies = sum(bool(differences(up, x)) or x["processes"] != up["processes"] for x in itself)
            report.append(f"  upstream differs from itself in {varies} of {args.again} runs")
        if up["left"] and ori["left"]:
            report.append(f"  with both a process still runs after {BACKGROUND} s")
        if waits and "timeout" not in (up["status"], ori["status"]):
            report.append("  it ends with both")
        measured = {"seconds": {"upstream": up["seconds"], "ori": ori["seconds"]}, "upstream status": up["status"],
                    **({"upstream commands": dict(up["statuses"])} if "statuses" in up else {}),
                    **({"ori commands": dict(ori["statuses"])} if up.get("statuses") != ori.get("statuses") else {})}
        met = [] if waits else limits({"upstream": up, "ori": ori})
        if line.startswith("known:"):
            met = [x for x in met if x.endswith("timeout")]
        if met:
            return name, variant, line, [f"  time limit: {x}" for x in met] + report, None, LIMIT_MET, measured
        return name, variant, line, report, record, (
            "both wait" if up["status"] == ori["status"] == "timeout" else
            APART if without_mark(up.get("statuses", {})) != without_mark(ori.get("statuses", {})) else "equal"), measured

    done, results = {}, None
    if args.results:
        args.results.mkdir(parents=True, exist_ok=True)
        meta = {"ori": identity(ori_bin / "git"), "upstream": identity(args.upstream / "git"), "system": [v for n, v in enumerate(os.uname()) if n != 1]}
        file = args.results / "meta.json"
        if file.exists() and json.loads(file.read_text()) != meta:
            sys.exit(f"{file} is about other programs")
        file.write_text(json.dumps(meta, indent=1) + "\n")
        results = (args.results / "results.jsonl").open("a+")
        results.seek(0)
        current = {(j[0], j[3], j[2]) for j in jobs}
        done = {(x["case"], x["variant"], x["line"]): x for x in map(json.loads, results)}
        done = {key: x for key, x in done.items() if key in current}
        jobs = [j for j in jobs if (j[0], j[3], j[2]) not in done]
    differ = sum(x["result"] == "unexpected" for x in done.values())
    known = sum(x["result"] == "known" for x in done.values())
    waiting = sum(x["result"] == "both wait" for x in done.values())
    lost = sum(x["result"] == events.LOST for x in done.values())
    apart = sum(x["result"] == APART for x in done.values())
    limited = sum(x["result"] == LIMIT_MET for x in done.values())
    total = len(done) + len(jobs)

    def write(name, variant, line, result, times, repeated, measured, report=()):
        if results:
            results.write(json.dumps({"case": name, "variant": variant, "line": line, "result": result, "report": list(report),
                                      "fseventsd": times, **measured, **({"repeated": repeated} if repeated else {})}) + "\n")
            results.flush()

    recorded = {}
    thread = threading.local()
    with scratch_directory() as scratch, cf.ThreadPoolExecutor(args.jobs) as pool:
        scratch = Path(scratch).resolve()
        for name, variant, line, report, record, result, repeated, times, measured in pool.map(compare, jobs):
            title = f"{' '.join([name, *variant.split()])}: {line}"
            if repeated:
                print(title, *(f"  run {n}: fseventsd started {before or '-'}, then {after or '-'}" for n, (before, after) in enumerate(times, 1)),
                      f"  {events.LOST if result == events.LOST else f'run again {len(repeated)} times'}", sep="\n", flush=True)
            if result == events.LOST:
                lost += 1
                write(name, variant, line, result, times, repeated, measured, report)
                continue
            if result == LIMIT_MET:
                limited += 1
                write(name, variant, line, result, times, repeated, measured, report)
                print(title, *(report if args.v else [x for x in report if x.startswith("  time limit: ")]), sep="\n", flush=True)
                continue
            if record:
                key = " ".join([line.removeprefix("known:").strip(), *variant.split()])
                # The .known files are of runs without --processes.
                traced = record.pop("processes", [])
                if report:
                    recorded.setdefault(name, {})[key] = record
                expected = known_differences(args.dir, name)[0].get(key)
                if traced and record == expected:
                    differ += 1
                    traced = ["  known difference as recorded, but the processes differ as well", *traced]
                    write(name, variant, line, "unexpected", times, repeated, measured, traced)
                    print(title, *(traced if args.v else traced[:1]), sep="\n", flush=True)
                    continue
                if report and (args.record_known or args.locale or record == expected):
                    known += 1
                    write(name, variant, line, "known", times, repeated, measured)
                    continue
                report = [f"  expected: {json.dumps(expected)}", f"  found:    {json.dumps(record)}", *traced]
            waiting += result == "both wait" and not report
            apart += result == APART and not report
            write(name, variant, line, "unexpected" if report else result, times, repeated, measured, report)
            if report:
                differ += 1
                print(title, *(report if args.v else []), sep="\n", flush=True)
                if record:
                    print("  not the difference in the .known file")
    events.write(args.results and args.results / "events.jsonl")
    if args.record_known:
        for name, records in recorded.items():
            path = args.dir / f"{name}.known"
            if sys.platform == "linux":
                common = known_differences(args.dir, name)[1]
                records = {key: record for key, record in records.items() if record != common.get(key)}
                path = args.dir / f"{name}.linux.known"
                path.unlink(missing_ok=True)
            if records:
                path.write_text(json.dumps(records, indent=1) + "\n")
    print(f"{total} cases: {total - differ - known - waiting - lost - limited - apart} equal, {known} known differences, {differ} unexpected"
          + (f", {waiting} where both wait without end" if waiting else "")
          + (f", {apart} {APART}" if apart else "")
          + (f", {lost} {events.LOST}" if lost else "")
          + (f", {limited} {LIMIT_MET}" if limited else ""))
    sys.exit(differ != 0 or lost != 0 or limited != 0)


if __name__ == "__main__":
    main()
