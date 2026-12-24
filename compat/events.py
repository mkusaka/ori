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
"""
import os, subprocess, sys
from pathlib import Path

LIST = Path(__file__).with_name("events.tsv")
AGAIN = 3
LOST = "not run (events of macOS lost)"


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


def attempts(run, listed, failed):
    """Runs `run` as often as the rule above says. Gives (result, [start before, start after]) for each time,
    and whether the events were lost each time."""
    runs = []
    while True:
        before = started()
        result = run()
        after = started()
        runs.append((result, [before, after]))
        if not (listed and before != after and failed(result)):
            return runs, False
        if len(runs) > AGAIN:
            return runs, True
