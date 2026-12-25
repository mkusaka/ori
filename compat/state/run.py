#!/usr/bin/env python3
"""Compares more than the TAP output of the unmodified official scripts.

usage: run.py [--ori PREFIX] [--upstream PREFIX] [--lane LANE] [--label LABEL] [--jobs N] [--without PROGRAMS] [--part PART | GLOB...]

Each script runs once with upstream and once with ori, one after the other in
the same directory, so that no path differs. After each test the state of the
trash directory is recorded (hook.sh, snapshot.py); all the time each program
of the implementation records its arguments, output, exit status and children
(observe.c, processes.py). If something differs that differences.tsv does not explain, both
run up to two more times. No later run removes a difference; the differences of all
pairs are counted, and the later runs only give them a class (differences() in
compare.py). If some are in all of them, both run again with one clock for the two sides: in each test all
programs start at the same time, which depends only on the number of the test, and see one processor.
What is left then comes neither from the clock nor from threads; if anything is, this is repeated once. For those without an explanation both run twice more with the clock forced in the tests
concerned: once each program starts in a second of its own, once each ends with a
second, so that what follows happens in the same one. This is repeated once if these
runs show differences in other tests.

Programs that a script leaves running are recorded by side and then ended: those that work in the
directory of the run or have its name in their arguments.

A run that reaches the limit of --timeout, ends without the plan of its tests or is not recorded completely, on one side or
on both, makes the script "not run (cut short)", and nothing more is run for it. With --again such scripts are recorded once
more; what was there is kept below <label>/cut, and is in the summary.

A script of ../events.tsv in whose runs fseventsd started again is repeated by the rule in ../events.py, both sides with
all their runs, if something is not explained or it failed. The start times are in events.json.

Everything is kept below .work/state/<label>/<lane>/<script>/<run>/; compare.py
evaluates it. <label>/build.json has the version and the SHA-256 of all programs and
of the parts of this harness that record. The programs are copied first, so that a new
installation cannot change a run. The same command goes on after a stop with the
scripts that are not complete, in the order of the arguments; with other programs or another harness it is refused.

With --part the scripts are those of a part of parts.py, and the label is LABEL.PART. Parts can run at the same time: a script
has its own directory and port, and one that is in two of them (or in another run) waits until the other has ended.

programs.GUI is left out of both copies, with --without other programs too. build.json has
their names. All other programs that only one side has are printed at the start and are
in the summary. They matter where a script lists the commands: t1517 makes two tests for each
command, so that the numbers of all tests after the first command of one side only differ. It needs
  --without git-archimport,git-cvsexportcommit,git-cvsimport,git-cvsserver,git-p4,git-svn
which ori does not have; compat/manifest/scope.tsv leaves out their scripts.
"""
import argparse, concurrent.futures as cf, contextlib, fcntl, fnmatch, hashlib, json, os, re, shutil, signal, subprocess, sys, threading
import time, zlib
from pathlib import Path

import compare, parts, programs, snapshot
from compare import events

ROOT = Path(__file__).resolve().parents[2]
WORK = Path(os.environ.get("ORI_WORK", ROOT / ".work"))
UP = WORK / "upstream"
LANES = json.loads((ROOT / "compat/harness/lanes.json").read_text())
RECORDING = ("run.py", "hook.sh", "observe.c", "snapshot.py", "packs.py", "programs.py", "../events.py", "../events.tsv", "../patterns.py",
             *(("observe_macos.h", "macho.py") if sys.platform == "darwin" else ("observe_linux.h", "elf.py")))
PORTS = ("LIB_HTTPD_PORT", "LIB_GIT_DAEMON_PORT", "LIB_GIT_SVN_PORT", "SVNSERVE_PORT", "P4DPORT")


script_group = script_directory = None


def left_running(directory):
    """{process id: command} of all processes that work in the directory or have its name in their arguments."""
    if sys.platform == "linux":
        return left_running_linux(directory)
    listed = subprocess.run(["ps", "-axww", "-o", "pid=,command="], capture_output=True).stdout.decode(errors="replace")
    commands = {int(pid): command for line in listed.splitlines() for pid, _, command in [line.strip().partition(" ")]}
    files = subprocess.run(["lsof", "-w", "-d", "cwd", "-Fpn"], capture_output=True, env={**os.environ, "LC_ALL": "C"}).stdout
    inside, pid = set(), 0
    for line in files.decode(errors="replace").splitlines():
        if line[0] == "p":
            pid = int(line[1:])
        elif line[0] == "n" and f"{line[1:]}/".startswith(f"{directory}/"):
            inside.add(pid)
    return {pid: command for pid, command in commands.items()
            if pid != os.getpid() and (pid in inside or f"{directory}/" in command)}


def left_running_linux(directory):
    found = {}
    for process in Path("/proc").glob("[0-9]*"):
        try:
            command = (process / "cmdline").read_bytes().replace(b"\0", b" ").decode(errors="replace").rstrip()
            state = (process / "stat").read_text(errors="replace").rpartition(")")[2].split()[0]
            place = os.readlink(process / "cwd") if os.stat(process).st_uid == os.getuid() else ""
        except (FileNotFoundError, ProcessLookupError, PermissionError):
            continue  # It has ended, or is not ours.
        place = place.removesuffix(" (deleted)")
        if int(process.name) != os.getpid() and state != "Z" and (f"{place}/".startswith(f"{directory}/") or f"{directory}/" in command):
            found[int(process.name)] = command
    return found


def end_all(directory):
    """Ends what a script left running, usually a server; returns the commands. A program that is
    about to end by itself has three seconds."""
    for _ in range(4):
        if not (left := left_running(directory)):
            return []
        time.sleep(1)
    for number in signal.SIGTERM, signal.SIGKILL:
        for pid in left_running(directory):
            try:
                os.kill(pid, number)
            except ProcessLookupError:
                pass
        time.sleep(1)
    # Only once each: servers have several processes.
    return sorted({command.replace(str(directory), "<directory>") for command in left.values()})


def end_with_parent():
    """Lets a worker, its script and the servers of that end when run.py is killed."""
    def wait(parent=os.getppid()):
        while os.getppid() == parent:
            time.sleep(1)
        if script_group:
            os.killpg(script_group, signal.SIGKILL)
        if script_directory:
            end_all(script_directory)
        os._exit(1)
    threading.Thread(target=wait, daemon=True).start()


class Recorder(threading.Thread):
    """Answers hook.sh: records the state after each test."""
    def __init__(self, pipe, log, trash, store, out, git, clock="", tests=(), begin=0):
        super().__init__(daemon=True)
        self.pipe, self.log, self.out = pipe, log, out
        self.snapshots = snapshot.Snapshots(trash, store, int(time.time()) - 1, git)
        self.failure = None
        self.clock, self.tests, self.tick, self.begin = clock, tests, Path(f"{log}.{clock}"), begin
        self.before(1)
        os.mkfifo(pipe)
        os.mkfifo(f"{pipe}.reply")

    def before(self, test):
        """Forces the clock for the tests whose differences may depend on it. Git compares times
        in seconds, e.g. that of a file with that of the index."""
        if self.clock == "same":
            new = self.tick.with_suffix(".new")
            new.write_text(str(self.begin + 2 * test))
            new.replace(self.tick)
            return
        self.tick.unlink(missing_ok=True)
        if self.clock and test in self.tests:
            self.tick.touch()  # observe.c looks for it
            if self.clock == "tock":
                time.sleep(1 - time.time() % 1)

    def end(self):
        """Lets it end after what the script has reported."""
        while self.is_alive():
            # It may wait for the end of either pipe.
            for name, flags in (self.pipe, os.O_WRONLY), (f"{self.pipe}.reply", os.O_RDONLY):
                try:
                    fd = os.open(name, flags | os.O_NONBLOCK)
                except OSError:
                    continue
                if flags == os.O_WRONLY:
                    os.write(fd, b"quit")
                os.close(fd)
            self.join(0.05)

    def run(self):
        with open(self.out, "w") as out:
            while True:
                with open(self.pipe) as pipe:
                    test = pipe.read().strip()
                # Several, if this thread did not run between two of them, see end().
                if re.fullmatch("(quit)+", test):
                    return
                try:
                    changed, removed, *more = self.snapshots.take()
                except Exception as e:  # reported by run_one
                    self.failure = self.failure or f"after test {test}: {e!r}"
                    changed, removed, *more = {}, [], {}, {}
                out.write(json.dumps([test, os.path.getsize(self.log), changed, removed, *more]) + "\n")
                if test.isdigit():
                    self.before(int(test) + 1)
                try:
                    with open(f"{self.pipe}.reply", "w") as reply:
                        reply.write("done\n")
                except BrokenPipeError:  # the script was killed, and end() has opened the pipe
                    return


def run_one(script, prefix, lane, directory, out, timeout, clock="", tests=(), begin=0):
    global script_group, script_directory
    shutil.rmtree(out, ignore_errors=True)
    out.mkdir(parents=True)
    script_directory = directory
    end_all(directory)
    remove(directory)
    directory.mkdir(parents=True)
    (directory / "git").symlink_to(prefix)
    log, pipe = directory / "log", directory / "pipe"
    log.touch()
    env = {k: os.environ[k] for k in ("PATH", "HOME", "USER", "LOGNAME", "SHELL", "TMPDIR") if k in os.environ}
    # As compat/harness/run.py, except for what observes the run.
    env.update(LANES[lane], TEST_OUTPUT_DIRECTORY=str(directory), LANG="C", LC_ALL="C", TEST_NO_MALLOC_CHECK="1",
               GIT_TEST_CHAIN_LINT="0", GIT_TEST_EXT_CHAIN_LINT="0", GIT_TEST_INSTALLED=str(directory / "git/bin"),
               GIT_TEST_EXEC_PATH=str(directory / "git/libexec/git-core"), ORI_OBSERVE=str(log),
               BASH_ENV=str(Path(__file__).with_name("hook.sh")), ORI_STATE_SCRIPT=script, ORI_STATE_PIPE=str(pipe))
    env.update(dict.fromkeys(PORTS, str(50000 + int(re.match(r"t(\d+)", script)[1]))))
    store = snapshot.Store(out.parents[2] / "contents")
    recorder = Recorder(pipe, log, directory / f"trash directory.{script[:-3]}", store, out / "states.jsonl",
                        UP.with_name("upstream-install") / "bin/git", clock, tests, begin)
    recorder.start()
    start, timed_out, watcher = time.time(), False, events.started()
    with open(out / "tap", "wb") as tap:
        p = subprocess.Popen(["/bin/bash", script], cwd=UP / "t", env=env, stdin=subprocess.DEVNULL, stdout=tap,
                             stderr=subprocess.STDOUT, start_new_session=True)
        script_group = p.pid
        try:
            status = p.wait(timeout)
        except subprocess.TimeoutExpired:
            timed_out, status = True, -1
        try:
            os.killpg(p.pid, signal.SIGKILL)
        except (ProcessLookupError, PermissionError):
            pass
        p.wait()
        script_group = None
    recorder.end()
    left = end_all(directory)
    (out / "log.z").write_bytes(zlib.compress(log.read_bytes(), 1))
    remove(directory)
    states = (out / "states.jsonl").read_text().splitlines()
    number = len(re.findall(r"^(?:not )?ok \d+", (out / "tap").read_text(errors="replace"), re.M))
    if not recorder.failure and not timed_out and number and len(states) != number + 1:
        recorder.failure = f"{len(states)} states of {number} tests"
    result = {"exit": status, "timeout": timed_out, "limit": timeout, "seconds": round(time.time() - start, 1), "failure": recorder.failure,
              "forced": sorted(tests), "left": left, "fseventsd": [watcher, events.started()]}
    (out / "result.json").write_text(json.dumps(result))
    return result


def remove(directory):
    if directory.exists():
        subprocess.run(["chmod", "-R", "u+rwx", directory], stderr=subprocess.DEVNULL)
        shutil.rmtree(directory, ignore_errors=True)


@contextlib.contextmanager
def alone(lane, script):
    """The directory of a script, for one run at a time. All labels have the same: differences() looks for those of one label in
    another by names that can contain the path."""
    directory = WORK / "state/run" / f"{lane}-{script[:-3]}"
    directory.parent.mkdir(parents=True, exist_ok=True)
    with open(f"{directory}.lock", "w") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        yield directory


def keep(out, kept):
    """Moves the runs of a script below another directory of the label."""
    kept.parent.mkdir(parents=True, exist_ok=True)
    if not (contents := kept.parents[1] / "contents").is_symlink():
        contents.symlink_to("../contents")
    out.rename(kept)


def run_script(script, base, lane, timeout):
    with alone(lane, script) as directory:
        return run_attempts(script, base, lane, directory, timeout)


def run_attempts(script, base, lane, directory, timeout):
    """All runs of a script, again by the rule of events.py. The earlier ones are kept below <label>/repeated."""
    out, repeated, number = base / lane / script[:-3], base / "repeated" / lane, 0
    for old in out, *repeated.glob(f"{script[:-3]}.*"):
        shutil.rmtree(old, ignore_errors=True)

    def once():
        nonlocal number
        if number:
            keep(out, repeated / f"{out.name}.{number}")
        number += 1
        found = pairs(script, base, lane, directory, timeout)
        results = [json.loads(result.read_text()) for result in out.glob("*/result.json")]
        return found, any(d[-1] in compare.UNEXPLAINED for d in found) or any(r["exit"] or r["failure"] for r in results)
    runs, lost = events.attempts(once, script in events.watching("script"), lambda result: result[1], script)
    (out / "events.json").write_text(json.dumps({"fseventsd": [times for _, times in runs], "lost": lost}))
    found = compare.differences(out) if lost else runs[-1][0][0]
    if any(d[-1] == compare.CUT for d in found):
        (out / "cut").touch()
    (out / "done").touch()
    failures, events.failures[:] = events.failures[:], []
    return script, found, failures


def pairs(script, base, lane, directory, timeout):
    out = base / lane / script[:-3]
    for number in compare.PAIRS:
        # First ori: usually nothing is left after that.
        order = ("upstream", "ori") if not number else ("ori", "upstream")
        for prefix in order:
            if not number or compare.is_open(compare.differences(out)):
                run_one(script, base / "programs" / prefix, lane, directory, out / (prefix + number), timeout)
        found = compare.differences(out)
        if any(d[-1] == compare.CUT for d in found):
            return found
        if not compare.is_open(found):
            break
    # Later than all files of these runs: git gc removes what is older than now.
    begin = int(time.time()) + 5 * timeout
    # Both pairs also for what is only not repeated: rules for threads need them.
    for clock in compare.SAME if any(d[-1] in compare.UNEXPLAINED for d in compare.differences(out)) else ():
        for prefix in "upstream", "ori":
            run_one(script, base / "programs" / prefix, lane, directory, out / (prefix + clock), timeout, "same", begin=begin)
    known = set()
    for clocks in compare.CLOCK[:2], compare.CLOCK[2:]:
        # These runs are also further ones for the tests in which the clock is not forced.
        tests = {int(d[1]) for d in compare.differences(out) if d[-1] in compare.UNEXPLAINED and d[1].isdigit()} - known
        for clock in clocks if tests else ():
            for prefix in "upstream", "ori":
                run_one(script, base / "programs" / prefix, lane, directory, out / (prefix + clock), 5 * timeout, clock[1:5], tests)
        known |= tests
    return compare.differences(out)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--ori", default=str(WORK / "ori-install"))
    ap.add_argument("--upstream", default=str(WORK / "upstream-install"))
    ap.add_argument("--lane", default="sha1-files", choices=list(LANES))
    ap.add_argument("--label", default="state")
    ap.add_argument("--jobs", type=int, default=4)
    ap.add_argument("--timeout", type=int, default=1800)
    ap.add_argument("--without", default="", help="programs that neither side shall have, separated by commas")
    ap.add_argument("--again", action="store_true", help="also scripts that were cut short")
    ap.add_argument("--part", help="see parts.py")
    ap.add_argument("tests", nargs="*")
    a = ap.parse_args()
    scripts = sorted(p.name for p in (UP / "t").glob("t[0-9]*.sh"))
    if a.part:
        plan = parts.plan(parts.in_scope(UP / "t"), parts.number_of(a.part))
        if a.tests or a.part not in plan:
            ap.error(f"the parts are {', '.join(plan)}, without other scripts")
        scripts, a.label = plan[a.part], f"{a.label}.{a.part}"
        a.without = a.without or (parts.WITHOUT if a.part == "t1517" else "")
    base = WORK / "state" / a.label
    build = {name: programs.build(prefix) for name, prefix in (("upstream", a.upstream), ("ori", a.ori))}
    build["harness"] = {name: hashlib.sha256((Path(__file__).parent / name).read_bytes()).hexdigest() for name in RECORDING}
    left_out = programs.GUI | set(filter(None, a.without.split(",")))
    installed = {Path(p).name for name in ("upstream", "ori") for p in build[name]["programs"]}
    if unknown := left_out - programs.GUI - installed:
        sys.exit(f"not installed: {', '.join(sorted(unknown))}")
    build["left out"] = sorted(left_out)
    for name, found in programs.one_sided(build).items():
        print(f"only {name} has: {' '.join(found) or 'nothing'}", flush=True)
    if (base / "build.json").exists():
        old = json.loads((base / "build.json").read_text())
        if differing := [k for k in build if old.get(k) != build[k]]:
            sys.exit(f"{base} has the results of another run: other {', '.join(differing)}")
    elif any(base.glob("*/*/done")):
        sys.exit(f"{base} has results without build.json")
    else:
        shutil.rmtree(base / "programs", ignore_errors=True)
        for name, prefix in ("upstream", a.upstream), ("ori", a.ori):
            programs.observed(prefix, base / "programs" / name, left_out)
        (base / "build.json").write_text(json.dumps(build, indent=1) + "\n")
    if a.tests:
        first = {s: i for i, g in reversed(list(enumerate(a.tests))) for s in fnmatch.filter(scripts, g.rstrip("*") + "*")}
        scripts = sorted(first, key=lambda s: (first[s], s))
    for out in [base / a.lane / s[:-3] for s in scripts] if a.again else ():
        if (out / "cut").exists():
            earlier = len(list((base / "cut" / a.lane).glob(f"{out.name}.*")))
            keep(out, base / "cut" / a.lane / f"{out.name}.{earlier + 1}")
    scripts = [s for s in scripts if not (base / a.lane / s[:-3] / "done").exists()]
    with cf.ProcessPoolExecutor(a.jobs, initializer=end_with_parent) as pool:
        futures = [pool.submit(run_script, s, base, a.lane, a.timeout) for s in scripts]
        for i, future in enumerate(cf.as_completed(futures), 1):
            script, found, failures = future.result()
            events.failures += failures
            print(f"[{i}/{len(scripts)}] {script}: {compare.count(found)}", flush=True)
    # For those who examine them; no result depends on it.
    events.write(base / "events.jsonl")


if __name__ == "__main__":
    main()
