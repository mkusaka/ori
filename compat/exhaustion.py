#!/usr/bin/env python3
"""Records whether the machine had processes left while something ran.

usage: exhaustion.py FILE -- COMMAND [ARGUMENT]...    record while the command runs
       exhaustion.py FILE --pid PID                   record until another process ends
       exhaustion.py FILE                             tell what a file says

If fork() fails for the lack of processes, a comparison can find two sides equal that failed in the
same way, and a test that expects a failure passes. A result only counts if this says that there were
enough. The exit status is that of the command, or 1 if that is 0 and the processes ran short.

FILE gets a line for every few seconds: begin, end, most processes of the user, their limit, most
processes of the machine, their limit. Lines are added; what counts is their time.

Not seen are peaks of less than a second and other limits, such as that of threads on macOS.
"""
import ctypes, os, resource, subprocess, sys, threading, time
from pathlib import Path

NEAR = 0.8       # of a limit: there may be more between two samples
SAMPLE, LINE = 1, 10
NOT_RECORDED = "the number of processes was not recorded"
GAP = 60         # seconds without a line that are no gap, as the machine may be loaded


def number(path):
    try:
        text = Path(path).read_text().strip()
    except OSError:
        return None
    return int(text) if text.isdigit() else None


def count():
    """Processes of the user and of the machine with their limits; starts no process."""
    limit = resource.getrlimit(resource.RLIMIT_NPROC)[0]
    limit = float("inf") if limit == resource.RLIM_INFINITY else limit
    if sys.platform == "darwin":
        libc = ctypes.CDLL(None)

        def sysctl(name):
            value, size = ctypes.c_int(), ctypes.c_size_t(4)
            if libc.sysctlbyname(name, ctypes.byref(value), ctypes.byref(size), None, ctypes.c_size_t(0)):
                raise OSError(name)
            return value.value

        most = sysctl(b"kern.maxproc")
        pids = (ctypes.c_int * (most + 100))()

        def listed(kind, which):
            size = libc.proc_listpids(kind, which, pids, ctypes.sizeof(pids))
            if size <= 0:
                raise OSError("proc_listpids")
            return size // ctypes.sizeof(ctypes.c_int)
        PROC_ALL_PIDS, PROC_RUID_ONLY = 1, 5
        return listed(PROC_RUID_ONLY, os.getuid()), min(limit, sysctl(b"kern.maxprocperuid")), listed(PROC_ALL_PIDS, 0), most
    # Linux counts threads. What a container may have can be less than what the machine has.
    own = 0
    for status in Path("/proc").glob("[0-9]*/status"):
        try:
            fields = dict(line.split(":", 1) for line in status.read_text(errors="replace").splitlines() if ":" in line)
            own += int(fields["Threads"]) if int(fields["Uid"].split()[0]) == os.getuid() else 0
        except (OSError, KeyError):
            pass  # it has ended
    every = int(Path("/proc/loadavg").read_text().split()[3].split("/")[1])
    most = min(filter(None, map(number, ("/proc/sys/kernel/threads-max", "/proc/sys/kernel/pid_max"))))
    group = number("/sys/fs/cgroup/pids.current"), number("/sys/fs/cgroup/pids.max")
    if all(group) and group[0] / group[1] > every / most:
        every, most = group
    return own, limit, every, most


class Recorder:
    """Records from `with` on until its end."""
    def __init__(self, file):
        self.file, self.ended = Path(file), threading.Event()
        self.thread = threading.Thread(target=self.record, daemon=True)

    def record(self):
        with self.file.open("a") as out:
            while not self.ended.is_set():
                begin, most = time.time(), count()
                while time.time() < begin + LINE and not self.ended.wait(SAMPLE):
                    most = tuple(map(max, most, count()))
                print(f"{begin:.1f} {time.time():.1f}", *most, file=out, flush=True)

    def __enter__(self):
        count()  # fails here and not in the thread
        self.thread.start()
        return self

    def __exit__(self, *_):
        self.ended.set()
        self.thread.join()


def load(file):
    """The lines of a file in the order of time; nothing if there is no file."""
    try:
        lines = Path(file).read_text().splitlines()
    except FileNotFoundError:
        return []
    return sorted(tuple(map(float, line.split())) for line in lines if len(line.split()) == 6)


def short(lines, begin, end):
    """What was wrong between two times: a text, or None if processes were left."""
    lines = [x for x in lines if x[1] >= begin and x[0] <= end]
    for own, limit, every, most in (x[2:] for x in lines):
        if own >= NEAR * limit or every >= NEAR * most:
            return f"processes ran short: up to {max(x[2] for x in lines):.0f} of {limit:.0f} of the user, " \
                   f"{max(x[4] for x in lines):.0f} of {most:.0f} of the machine"
    at = begin
    for first, last in [*(x[:2] for x in lines), (end, end)]:
        if first > at + GAP:
            return NOT_RECORDED
        at = max(at, last)
    return None


def main():
    if len(sys.argv) < 2 or len(sys.argv) > 2 and not (sys.argv[2] == "--" and sys.argv[3:] or sys.argv[2] == "--pid" and len(sys.argv) == 4):
        sys.exit(__doc__)
    file, status, begin = sys.argv[1], 0, time.time()
    if len(sys.argv) > 2:
        with Recorder(file):
            if sys.argv[2] == "--pid":
                while exists(int(sys.argv[3])):
                    time.sleep(SAMPLE)
            else:
                status = subprocess.run(sys.argv[3:]).returncode
        problem = short(load(file), begin, time.time())
    else:
        lines = load(file)
        problem = short(lines, lines[0][0], lines[-1][1]) if lines else "nothing was recorded"
    if problem:
        print(f"exhaustion.py: {problem}", file=sys.stderr)
    sys.exit(128 - status if status < 0 else status or bool(problem))


def exists(pid):
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        pass
    return True


if __name__ == "__main__":
    main()
