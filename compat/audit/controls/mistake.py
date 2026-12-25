#!/usr/bin/env python3
"""Runs Git, then makes one mistake: mistake.py NAME FAILED GIT ARGUMENTS... (started by run.py here).

Makes the file FAILED if it cannot do that, as this is no mistake that a harness finds."""
import hashlib, os, re, struct, subprocess, sys, time, traceback
from pathlib import Path

name, failed, git, *args = sys.argv[1:]


def fail(*error):
    with open(failed, "a") as f:  # without content if the case has a limit for files
        traceback.print_exception(*error, file=f)


sys.excepthook = fail
if args[0] == "rev-parse" and name != "stdout before stderr":
    os.execv(git, [git, *args])
env = dict(os.environ)


def configure(key, value):
    env.update(GIT_CONFIG_COUNT="1", GIT_CONFIG_KEY_0=key, GIT_CONFIG_VALUE_0=value)


# These leave the output and the files as they are. The environment is not part of what is compared.
if name == "processes: another argument" and args[0] == "gc":
    configure("gc.pruneExpire", "3.weeks.ago")
elif name == "processes: missing" and args[0] == "gc":
    configure("gc.worktreePruneExpire", "never")
elif name == "processes: another order" and args[0] == "commit":
    configure("hook.a.event", "pre-commit")
elif name == "processes: another order with a limit for files" and args[0] == "hook":
    configure("hook.a.event", "pre-commit")
elif name == "processes: no fsync" and args[0] == "update-ref":
    env["GIT_TEST_FSYNC"] = "0"
# Without close_fds: what Git leaves in the background shall have the pipe on which compat/diff waits for it.
done = subprocess.run([git, *args], capture_output=True, env=env, close_fds=False)
if (name == "a process left behind" or name == "a process left in the group") and args[0] == "commit" and os.fork() == 0:
    if name == "a process left behind":
        os.setsid()
    os.closerange(0, 3)
    time.sleep(90)
    os._exit(0)
dot = Path(".git")
if name == "files that come and go" and args[0] == "commit" and os.fork() == 0:
    os.setsid()
    os.closerange(0, 256)  # also the pipe, so that nobody waits
    end = time.monotonic() + 10
    while time.monotonic() < end and dot.exists():
        for n in range(200):
            try:
                os.close(os.open(dot / f"x{n}", os.O_CREAT, 0o600))
            except FileNotFoundError:  # the runner has removed the directory: the end of this
                os._exit(0)
        for n in range(200):
            (dot / f"x{n}").unlink(missing_ok=True)
    os._exit(0)
out, err, status = done.stdout, done.stderr, done.returncode


def edit_index(change, checksum=True, path=dot / "index"):
    """`change` gets the content without the checksum and the position of the first entry."""
    data = bytearray(path.read_bytes()[:-20])
    if not change(data):
        return
    path.write_bytes(bytes(data) + (hashlib.sha1(data).digest() if checksum else b"\1" * 20))


def edit_keybox(change):
    """Keeps the modification time, which is compared for itself."""
    path = Path("pubring.kbx")
    info = path.stat()
    path.write_bytes(change(path.read_bytes()))
    os.utime(path, ns=(info.st_atime_ns, info.st_mtime_ns))


def put(at, value):
    def change(data):
        data[at:at + len(value)] = value
        return True
    return change


def extension(signature, change):
    def edit(data):
        at = data.find(signature)
        if at < 0:
            return False
        size, = struct.unpack(">I", data[at + 4:at + 8])
        new = change(bytes(data[at + 8:at + 8 + size]))
        data[at:at + 8 + size] = b"" if new is None else signature + struct.pack(">I", len(new)) + new
        return True
    return edit


# Which name comes first is a matter of chance; the times tell the older one.
shared = sorted(dot.glob("sharedindex.*"), key=lambda path: path.stat().st_mtime_ns)
writes, main = args[:1] in (["add"], ["commit"]), args[:1] == ["commit"]
if name == "hidden exit status" and args[0] == "add":
    # In the control this is followed by other commands.
    status = 3
if name == "exit status" and args[0] == "log":
    status = 1
elif name == "signal" and args[0] == "log":
    os.kill(os.getpid(), 9)
elif name == "line on stderr" and args[0] == "log":
    err += b"warning: extra\n"
elif name == "stdout on stderr" and args[0] == "log":
    out, err = b"", out
elif name == "order of lines" and args[0] == "log":
    out = b"".join(reversed(out.splitlines(True)))
elif name == "missing newline" and args[0] == "log":
    out = out[:-1]
elif name == "invalid byte" and args[0] == "log":
    out = out.replace(b"o", b"\xff", 1)
elif name == "index: object name" and writes:
    edit_index(put(12 + 40, b"\7"))
elif name == "index: size" and writes:
    edit_index(put(12 + 36, b"\0\0\0\x63"))
elif name == "index: owner" and writes:
    edit_index(put(12 + 28, b"\0\0\0\x63"))
elif name == "index: no stat data" and writes:
    edit_index(put(12, bytes(24)))
elif name == "index: length of the name" and writes:
    edit_index(put(12 + 61, b"\x05"))
elif name == "index: assume-valid" and writes:
    edit_index(put(12 + 60, b"\x80"))
elif name == "index: checksum" and writes:
    edit_index(put(12, b""), checksum=False)
elif name == "index: no cache tree" and main:
    edit_index(extension(b"TREE", lambda _: None))
elif name == "index: split" and args[0] == "update-index":
    edit_index(extension(b"link", lambda data: data[:20]))
elif name == "index: owner in the older of two shared indexes" and len(shared) == 2:
    edit_index(put(12 + 28, b"\0\0\0\x63"), path=shared[0])
elif name == "index: owner in the newer of two shared indexes" and len(shared) == 2:
    edit_index(put(12 + 28, b"\0\0\0\x63"), path=shared[1])
elif name == "index: untracked cache" and "status" in args:
    edit_index(extension(b"UNTR", lambda data: data.replace(b"Location", b"location")))
elif name == "index: times" and writes:
    edit_index(put(12 + 8, b"\1\1\1\1"))
elif name == "mode of a file" and writes:
    os.chmod("file", 0o644)
elif name == "mode of a directory" and writes:
    os.chmod("dir", 0o700)
elif name == "mode of the top directory" and writes:
    os.chmod(".", 0o700)
elif name == "mode in .git" and writes:
    os.chmod(dot / "HEAD", 0o600)
elif name == "line of a reflog" and main:
    path = dot / "logs/HEAD"
    path.write_bytes(path.read_bytes().replace(b"commit: two", b"commit: Two"))
elif name == "date in a reflog" and main:
    path = dot / "logs/HEAD"
    path.write_bytes(path.read_bytes().replace(b"1112911993", b"1112911994"))
elif name == "lock file" and main:
    (dot / "index.lock").touch()
elif name == "empty directory" and main:
    (dot / "extra").mkdir()
elif name == "unreadable directory" and main:
    (dot / "logs").chmod(0)
elif name == "another hard link" and main:
    Path("../../outside").unlink(missing_ok=True)
    os.link("file", "../../outside")
elif name == "other modification time" and main:
    os.utime("dir/two", (1, 1))
elif name == "extended attribute" and main:
    if sys.platform == "linux":
        os.setxattr("file", "user.control", b"x")
    else:
        subprocess.run(["xattr", "-w", "control", "x", "file"], check=True)
elif name.startswith("known difference") and args[0] == "get-tar-commit-id":
    err = b"fatal: recorded\n"  # that of cases/wrong_known.known
    if name == "known difference: other message":
        err = b"fatal: other\n"
    elif name == "known difference: other status":
        status = 1
    elif name == "known difference: as recorded":
        pass
    elif name == "known difference: as recorded, another error in the trace" and "GIT_TRACE2_EVENT" in env:
        path = next(Path(env["GIT_TRACE2_EVENT"]).iterdir())
        path.write_text(path.read_text() + '{"event":"error","sid":"x","msg":"other"}\n')
elif name == "file written again" and args[0] == "log":
    os.utime("file")
elif name == "temporary file" and args[0] == "log":
    (dot / "tmp").touch()
    (dot / "tmp").unlink()
elif name == "keybox: other times" and main:
    edit_keybox(lambda data: data[:16] + b"\1" * 8 + data[24:])
elif name == "keybox: other flags" and main:
    edit_keybox(lambda data: data[:7] + b"\2" + data[8:])
elif name == "keybox: another key" and main:
    edit_keybox(lambda data: data + b"key")
elif name == "stdout before stderr" and args[0] == "rev-parse":
    pass  # as below; upstream writes stdout when it ends
elif args[0] == "update-ref" and (name == "processes: trace cut in a line" or name == "processes: trace without content"):
    path = next(p for p in Path(env["GIT_TRACE2_EVENT"]).iterdir() if b'"update-ref"' in p.read_bytes())
    path.write_bytes(b"" if name == "processes: trace without content" else path.read_bytes()[:-5])

# What the trace says in one place, or in all.
TRACE = {
    "processes: wrong hash of a nonce": (b"NONCE=", rb"(NONCE=\d+-)[0-9a-f]{4}", rb"\g<1>0000", 0),
    "processes: short hash of a nonce": (b"NONCE=", rb"(NONCE=\d+-[0-9a-f]+)[0-9a-f]", rb"\1", 0),
    "processes: another name of a key in one place": (b"_key_tmp", rb"(run_command:.*_key_tmp)\w{6}", rb"\1aaaaaa", 1),
    "processes: short name of a key": (b"_key_tmp", rb"(_key_tmp\w{5})\w", rb"\1", 0),
    "processes: letter that no name of a key has": (b"_key_tmp", rb"(_key_tmp)\w", rb"\1_", 0),
    "processes: another name of a header in one place": (b"email.header.", rb"(run_command:.*email.header.)\w{6}", rb"\1aaaaaa", 1),
    "processes: short name of a header": (b"email.header.", rb"(email.header.\w{5})\w", rb"\1", 0),
    "processes: short name of a shared index": (b"/sharedindex_", rb"(/sharedindex_\w{5})\w", rb"\1", 0),
    "processes: another time to connect": (b"Failed to connect", rb"(after )\d+( ms: )", rb"\g<1>4321\2", 0),
    "processes: another port in an error": (b"Failed to connect", rb"(port )\d+( after )", rb"\g<1>2\2", 0),
    "processes: short name of a directory": (b'"format-patch","-o"', rb'("-o","../\w{9})\w', rb"\1", 0),
}
# The runner reads it through a pipe where files cannot be written.
if name in TRACE and "GIT_TRACE" in env and Path(env["GIT_TRACE2_EVENT"]).is_dir():
    found, pattern, new, count = TRACE[name]
    for path in [Path(env["GIT_TRACE"]), *Path(env["GIT_TRACE2_EVENT"]).iterdir()]:
        old = path.read_bytes() if path.is_file() else b""
        if found in old:
            path.write_bytes(re.sub(pattern, new, old, count=count))
            if count:
                break
elif name == "processes: another session" and args[-1] == "show":
    err = re.sub(rb"\w\n", lambda end: b"1\n" if end[0] != b"1\n" else b"2\n", err)
elif name == "processes: session without the parent" and args[-1] == "show":
    err = b"\n"

os.write(1, out)
os.write(2, err)
sys.exit(status)
