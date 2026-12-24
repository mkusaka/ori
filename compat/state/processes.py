"""Reads the log of observe.c into trees of processes."""
import bisect, os, struct
from dataclasses import dataclass, field

HEAD = struct.Struct("<IIiiqqQ")


@dataclass
class Process:
    pid: int
    argv: list
    program: str = ""
    cwd: str = ""
    observed: bool = False
    status: object = None  # exit status, "signal n" or None if it is not known
    streams: dict = field(default_factory=lambda: {n: [b"", 0, 0] for n in range(3)})
    signals: list = field(default_factory=list)
    indexes: list = field(default_factory=list)  # (time of the record, path, time of modification in ns) of each index it wrote
    children: list = field(default_factory=list)
    test: int = 0
    start: int = 0
    last: int = 0  # the time of its last record
    variables: list = field(default_factory=list)  # GIT_* of its environment
    lost: int = 0  # records
    script: object = None  # the script that became this program with exec


def records(data):
    position = 0
    while position < len(data):
        magic, length, kind, pid, a, b, time = HEAD.unpack_from(data, position)
        if magic != 0x5342534F:
            raise ValueError(f"no record at {position}")
        body = position + HEAD.size
        yield position, chr(kind), pid, a, b, time, data[body:body + length]
        position = body + length


def strings(payload):
    return [s.decode("utf-8", "surrogateescape") for s in payload.split(b"\0")[:-1]]


def overlap(p, q):
    return p.start <= q.last and q.start <= p.last


def ended(status):
    signal = status & 127
    return f"signal {signal}" if signal else status >> 8


def end(process, status):
    while process:
        if process.status is None or isinstance(status, str):
            process.status = status
        process = process.script


def read(data, ends):
    """The processes that were started from outside, in order. `ends` are the
    sizes of the log at the ends of the tests."""
    live, top, ancestors = {}, [], {}
    known = {}  # by pid: the last process with it, also after its end
    exits = {}  # by pid: the time at which it called exit()
    attempts = {}  # by pid: what it was before the last exec
    forks = {}  # by pid: the parent of what a fork made, until it executes a program or records something

    def add(process, parents, position, parent=None):
        process.test = bisect.bisect_right(ends, position) + 1
        process.start = process.last = time
        # Nobody records the end of a process that a shell started. A child that starts
        # one second after its exit() belongs to a shell with the same process id.
        siblings = parent.children if parent else next((live[pid].children for pid in parents
                                                        if pid in live and time - exits.get(pid, time) < 10 ** 9), top)
        siblings.append(process)
        live[process.pid] = known[process.pid] = process
        exits.pop(process.pid, None)
        return process

    def forked(pid, position):
        """What a fork made is a process of its own. Its parent is the one that called fork(), however long ago
        that has ended: a process in the background may record nothing before its own end."""
        return add(Process(pid, ["(fork)"], observed=True), (), position, forks.pop(pid))

    for position, kind, pid, a, b, time, payload in records(data):
        current = live.get(pid)
        if current and pid not in exits:
            current.last = time
        if kind in "12EK" and pid in forks and (current is None or pid in exits):
            current = forked(pid, position)
        if kind == "A":
            ancestors[pid] = struct.unpack(f"<{len(payload) // 4}i", payload)
        elif kind == "F":
            # The parent may be one that has not recorded anything itself.
            forks[pid] = forked(a, position) if a in forks else known.get(a)
        elif kind == "G" and current:
            current.variables = payload and strings(payload)[1:]
        elif kind == "L" and current:
            current.lost += a
        elif kind == "S":
            forks.pop(pid, None)
            cwd, *argv = strings(payload)
            if current is None or current.observed:
                # Not started by one of the observed programs, or its parent has
                # not yet recorded it. A process id may be used again.
                current = add(Process(pid, argv), ancestors.get(pid, ()), position)
            elif current.argv != argv:
                current = add(Process(pid, argv, script=current), (pid,), position)
            current.argv, current.cwd, current.observed = argv, cwd, True
        elif kind == "X":
            path, *argv = strings(payload)
            parent = forks.pop(pid, None)
            if current and current.status is not None:
                current = None
            attempts[pid] = current
            add(Process(pid, argv, path), (pid,) if current else (a,), position, None if current else parent)
        elif kind == "x" and current:
            current.status = f"exec: errno {a}"
            if attempts.get(pid):
                live[pid] = known[pid] = attempts[pid]
            else:
                del live[pid]
        elif kind == "P":
            path, *argv = strings(payload)
            if b:
                (current.children if current else top).append(Process(0, argv, path, status=f"spawn: errno {b}"))
            elif a in live and current and any(live[a] is c for c in current.children):
                live[a].program = path
            else:
                add(Process(a, argv, path), (pid,), position)
        elif kind == "E" and current:
            end(current, a)
            exits[pid] = time
        elif kind == "K" and current:
            current.signals.append(f"{a} to another process" if b else a)
        elif kind == "I" and current:
            current.indexes.append((time, os.path.normpath(strings(payload)[0]), a))
        elif kind == "W" and a in live:
            end(live.pop(a), ended(b))
        elif kind in "012" and current:
            stream = current.streams[int(kind)]
            stream[0] += payload
            stream[1] += a
            stream[2] = b
    return top
