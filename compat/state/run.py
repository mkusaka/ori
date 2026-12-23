#!/usr/bin/env python3
"""Compares more than the TAP output of the unmodified official scripts.

usage: run.py [--ori PREFIX] [--upstream PREFIX] [--lane LANE] [--label LABEL] [--jobs N] [GLOB...]

Each script runs once with upstream and once with ori, one after the other in
the same directory, so that no path differs. After each test the state of the
trash directory is recorded (hook.sh, snapshot.py); all the time each program
of the implementation records its arguments, output, exit status and children
(observe.c, processes.py). If something differs that differences.tsv does not explain, both
run up to two more times: a difference is open only if it is always there and
upstream never differs there from itself.

Everything is kept below .work/state/<label>/<lane>/<script>/<run>/; compare.py
evaluates it.
"""
import argparse, concurrent.futures as cf, fnmatch, hashlib, json, os, re, shutil, signal, subprocess, sys, threading
import time, zlib
from pathlib import Path

import compare, programs, snapshot

ROOT = Path(__file__).resolve().parents[2]
WORK = Path(os.environ.get("ORI_WORK", ROOT / ".work"))
UP = WORK / "upstream"
LANES = json.loads((ROOT / "compat/harness/lanes.json").read_text())
PORTS = ("LIB_HTTPD_PORT", "LIB_GIT_DAEMON_PORT", "LIB_GIT_SVN_PORT", "SVNSERVE_PORT", "P4DPORT")


script_group = None


def end_with_parent():
    """Lets a worker and its script end when run.py is killed."""
    def wait(parent=os.getppid()):
        while os.getppid() == parent:
            time.sleep(1)
        if script_group:
            os.killpg(script_group, signal.SIGKILL)
        os._exit(1)
    threading.Thread(target=wait, daemon=True).start()


class Recorder(threading.Thread):
    """Answers hook.sh: records the state after each test."""
    def __init__(self, pipe, log, trash, store, out):
        super().__init__(daemon=True)
        self.pipe, self.log, self.out = pipe, log, out
        self.snapshots = snapshot.Snapshots(trash, store, int(time.time()) - 1)
        self.failure = None
        os.mkfifo(pipe)
        os.mkfifo(f"{pipe}.reply")

    def run(self):
        with open(self.out, "w") as out:
            while True:
                with open(self.pipe) as pipe:
                    test = pipe.read().strip()
                if test == "quit":
                    return
                try:
                    changed, removed = self.snapshots.take()
                except Exception as e:  # reported by run_one
                    self.failure = self.failure or f"after test {test}: {e!r}"
                    changed, removed = {}, []
                out.write(json.dumps([test, os.path.getsize(self.log), changed, removed]) + "\n")
                with open(f"{self.pipe}.reply", "w") as reply:
                    reply.write("done\n")


def run_one(script, prefix, lane, directory, out, timeout):
    global script_group
    shutil.rmtree(out, ignore_errors=True)
    out.mkdir(parents=True)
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
    recorder = Recorder(pipe, log, directory / f"trash directory.{script[:-3]}", store, out / "states.jsonl")
    recorder.start()
    start, timed_out = time.time(), False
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
    while recorder.is_alive():
        # It may wait for the end of either pipe.
        for name, flags in (pipe, os.O_WRONLY), (f"{pipe}.reply", os.O_RDONLY):
            try:
                fd = os.open(name, flags | os.O_NONBLOCK)
            except OSError:
                continue
            if flags == os.O_WRONLY:
                os.write(fd, b"quit")
            os.close(fd)
        recorder.join(0.05)
    (out / "log.z").write_bytes(zlib.compress(log.read_bytes(), 1))
    remove(directory)
    states = (out / "states.jsonl").read_text().splitlines()
    tests = len(re.findall(r"^(?:not )?ok \d+", (out / "tap").read_text(errors="replace"), re.M))
    if not recorder.failure and not timed_out and tests and len(states) != tests + 1:
        recorder.failure = f"{len(states)} states of {tests} tests"
    result = {"exit": status, "timeout": timed_out, "seconds": round(time.time() - start, 1), "failure": recorder.failure}
    (out / "result.json").write_text(json.dumps(result))
    return result


def remove(directory):
    if directory.exists():
        subprocess.run(["chmod", "-R", "u+rwx", directory], stderr=subprocess.DEVNULL)
        shutil.rmtree(directory, ignore_errors=True)


def run_script(script, base, lane, timeout):
    directory, out = WORK / "state/run" / f"{lane}-{script[:-3]}", base / lane / script[:-3]
    shutil.rmtree(out, ignore_errors=True)
    for number in "", "-2", "-3":
        # First ori: usually nothing is left after that.
        order = ("upstream", "ori") if not number else ("ori", "upstream")
        for prefix in order:
            if not number or compare.is_open(compare.differences(out)):
                run_one(script, base / "programs" / prefix, lane, directory, out / (prefix + number), timeout)
        if not compare.is_open(compare.differences(out)):
            break
    (out / "done").touch()
    return script, compare.differences(out)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--ori", default=str(WORK / "ori-install"))
    ap.add_argument("--upstream", default=str(WORK / "upstream-install"))
    ap.add_argument("--lane", default="sha1-files", choices=list(LANES))
    ap.add_argument("--label", default="state")
    ap.add_argument("--jobs", type=int, default=4)
    ap.add_argument("--timeout", type=int, default=1800)
    ap.add_argument("--resume", action="store_true", help="only scripts without a result")
    ap.add_argument("tests", nargs="*")
    a = ap.parse_args()
    base = WORK / "state" / a.label
    meta = {name: hashlib.sha256(Path(prefix, "bin/git").read_bytes()).hexdigest()
            for name, prefix in (("upstream", a.upstream), ("ori", a.ori))}
    # The results of one label are those of one pair of binaries.
    if (base / "meta.json").exists():
        old = json.loads((base / "meta.json").read_text())
        if any(old[k] != meta[k] for k in meta):
            sys.exit(f"{base} has results of other binaries")
    else:
        for name, prefix in ("upstream", a.upstream), ("ori", a.ori):
            programs.observed(prefix, base / "programs" / name)
        git = ["git", "-C", str(ROOT)]
        meta["commit"] = subprocess.run([*git, "rev-parse", "HEAD"], capture_output=True, text=True).stdout.strip()
        meta["modified"] = subprocess.run([*git, "status", "--porcelain"], capture_output=True, text=True).stdout
        (base / "meta.json").write_text(json.dumps(meta, indent=1))
    scripts = sorted(p.name for p in (UP / "t").glob("t[0-9]*.sh"))
    if a.tests:
        scripts = [s for s in scripts if any(fnmatch.fnmatch(s, g.rstrip("*") + "*") for g in a.tests)]
    if a.resume:
        scripts = [s for s in scripts if not (base / a.lane / s[:-3] / "done").exists()]
    with cf.ProcessPoolExecutor(a.jobs, initializer=end_with_parent) as pool:
        futures = [pool.submit(run_script, s, base, a.lane, a.timeout) for s in scripts]
        for i, future in enumerate(cf.as_completed(futures), 1):
            script, found = future.result()
            print(f"[{i}/{len(scripts)}] {script}: {compare.count(found)}", flush=True)


if __name__ == "__main__":
    main()
