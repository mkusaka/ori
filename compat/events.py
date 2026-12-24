"""Tests that watch directories, and restarts of the service of macOS that tells about the changes.

fseventsd may be ended and started again at any time, for example against its growth. Who watches a
directory in that moment gets no events, or cannot begin. That says nothing about the program, so such a
test runs again, but only if all of this is true:

  it is in events.tsv, which is made by reading, before a run, and not from failures;
  it failed or differed;
  fseventsd started between the begin and the end of this very run.

Then only this test runs again, up to AGAIN times if that happens each time. A failure without a restart is a
result like any other, for the tests of the list as well. If the last run has a restart, too, the test
was not run (LOST), which is never a success. The runners keep all the runs with their start times.

events.tsv has a kind and a name: "script" of the official test suite, "case" with the file and the line
in compat/diff/cases, "nextest". The last ones are only listed: no runner of ours repeats them.
Elsewhere than on macOS, nothing runs again.

fseventsd may refuse new clients some seconds before it is started again, so a listed test can fail and end
before that. It stays a failure. For those who examine it, explain() says what the log of the system has: the
refusals during the run and the next start after it. No result depends on that.
"""
import datetime, json, os, subprocess, sys
from pathlib import Path

LIST = Path(__file__).with_name("events.tsv")
AGAIN = 3
LOST = "not run (events of macOS lost)"
AFTER = 60  # seconds after a run in which a start is looked for
failures = []  # of tests in the list, for explain()


def started():
    """When fseventsd started, as `ps` says it, "" if there is none at the moment, None on other systems."""
    if sys.platform != "darwin":
        return None
    pid = subprocess.run(["pgrep", "-x", "fseventsd"], capture_output=True, text=True).stdout.split()
    if not pid:
        return ""
    return subprocess.run(["ps", "-o", "lstart=", "-p", pid[0]], capture_output=True, text=True,
                          env={**os.environ, "LC_ALL": "C"}).stdout.strip()


def watching(kind):
    """The tests of a kind in the list."""
    rows = [line.split("\t", 1) for line in LIST.read_text().splitlines() if line and line[0] != "#"]
    return {name for k, name in rows if k == kind}


def attempts(run, listed, failed, name=""):
    """Runs `run` as often as the rule above says. Gives (result, [start before, start after]) for each time,
    and whether the events were lost each time."""
    runs = []
    while True:
        before, begin = started(), datetime.datetime.now()
        result = run()
        after, end = started(), datetime.datetime.now()
        runs.append((result, [before, after]))
        if listed and before is not None and failed(result):
            failures.append({"test": name, "begin": str(begin), "end": str(end), "fseventsd": [before, after]})
        if not (listed and before != after and failed(result)):
            return runs, False
        if len(runs) > AGAIN:
            return runs, True


def log(begin, end):
    """Refusals and starts in the log, as (time, process, message), or None if it cannot be read."""
    query = ('eventMessage CONTAINS "register_with_server" OR '
             '(process == "launchd" AND eventMessage CONTAINS "Successfully spawned fseventsd")')
    done = subprocess.run(["/usr/bin/log", "show", "--style", "ndjson", "--start", f"{begin:%F %T}", "--end", f"{end:%F %T}",
                           "--predicate", query], capture_output=True, text=True)
    lines = [json.loads(line) for line in done.stdout.splitlines() if line.startswith("{")]
    if done.returncode or not lines or not lines.pop().get("finished"):
        return None
    return [(datetime.datetime.strptime(x["timestamp"], "%Y-%m-%d %H:%M:%S.%f%z").replace(tzinfo=None),
             f"{x['processImagePath']}[{x['processID']}]", x["eventMessage"]) for x in lines]


def explain():
    """The failures of tests in the list with what the log says about their time. For the end of a run."""
    second = datetime.timedelta(seconds=1)
    for failure in failures:
        begin, end = (datetime.datetime.fromisoformat(failure[key]) for key in ("begin", "end"))
        until = min(end + AFTER * second, datetime.datetime.now())
        entries = log(begin, until + second)
        if entries is None:
            failure["log"] = "cannot be read"
            continue
        failure["refused"] = [f"{time} {who}" for time, who, what in entries if "ERROR" in what and begin <= time <= end]
        failure["next start"] = next((str(time) for time, _, what in entries if "spawned" in what and time > end), f"none until {until}")
    result, failures[:] = failures[:], []
    return result


def write(file):
    """Prints that and appends it to a file, if there is anything."""
    for failure in explain():
        print("events:", json.dumps(failure), flush=True)
        if file:
            with open(file, "a") as f:
                f.write(json.dumps(failure) + "\n")
