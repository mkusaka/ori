#!/usr/bin/env python3
"""Negative controls: shows which mistakes of an implementation the harnesses find.

usage: run.py [--upstream DIR] [--jobs N] [diff] [report] [suite] [events] [limits]
              [signals]

diff    Upstream's git with one mistake (mistake.py) is the subject of compat/diff/run.py. Without a
        mistake there must be no finding. GAPS stay unnoticed.
report  compat/harness/report.py gets made-up results with one defect each.
suite   compat/harness/run.py runs a script of the test suite with a git that makes a mistake.
events  compat/diff/run.py and compat/harness/run.py get made-up start times of fseventsd, and tests that fail a number
        of times: which run again, and what the result is.
limits  compat/diff/run.py with a limit of 5 seconds and lines that meet it, or one of their own, with one
        program or with both, in each of the runs of a line: they never count as equal.
signals compat/diff/run.py with a command that a signal ends in the middle of a line: it is never recorded as 0,
        and SIGPIPE is accepted only for a command that writes to a pipe, as a class of its own.

compat/interop/self_test.py --controls and compat/faults/run.py --controls do the same for those.
"""
import argparse, concurrent.futures as cf, contextlib, importlib.util, io, json, os, re, shlex, subprocess, sys, tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
COMPAT = HERE.parents[1]
WORK = Path(os.environ.get("ORI_WORK", COMPAT.parent / ".work"))
sys.dont_write_bytecode = True

GAPS = {
    "known difference: as recorded": "equal to the record",
    "processes: another time to connect": "time that curl took",
    "keybox: other times": "times of the clock, which GnuPG writes",
}
TEXT = (HERE / "mistake.py").read_text()
TRACE = set(re.findall(r'^    "([^"]+)": \(', TEXT, re.M))  # what is changed in the trace alone
MISTAKES = sorted(set(re.findall(r'name == "([^"]+)"', TEXT))) + sorted(TRACE)


def program(directory, git, mistake):
    """A directory like that of an installation, whose git makes a mistake."""
    (directory / "bin").mkdir(parents=True)
    run = [sys.executable, "-I", str(HERE / "mistake.py"), mistake, str(directory / "failed"), str(git)] if mistake else [str(git)]
    wrapper = directory / "bin/git"
    wrapper.write_text(f'#!/bin/sh\nexec {shlex.join(run)} "$@"\n')
    wrapper.chmod(0o755)
    return directory


def diff(args, scratch):
    git = args.upstream / "bin-wrappers/git"

    def one(job):
        mistake, traced = job
        directory = program(scratch / (re.sub(r"\W+", "-", mistake or "none") + ("-traced" if traced else "")), git, mistake)
        known = (mistake or "").startswith("known difference")
        processes = ["--processes"] if traced else []
        cases = "wrong_known" if known else "processes" if traced else "control"
        done = subprocess.run([sys.executable, str(COMPAT / "diff/run.py"), "--upstream", args.upstream, "--ori", directory,
                               "--jobs", "1", "--dir", HERE / "cases", "-v", *processes, cases], capture_output=True, text=True,
                              env={**os.environ, "ORI_WORK": str(WORK)})
        if not re.search(r"^\d+ cases: ", done.stdout, re.M):
            return job, None, f"no result, exit {done.returncode}: {done.stdout}{done.stderr}"
        if (failed := directory / "failed").exists():
            return job, None, f"mistake.py failed: {failed.read_text()}"
        return job, done.returncode != 0, done.stdout

    with cf.ThreadPoolExecutor(args.jobs) as pool:
        traced = [m for m in MISTAKES if m.startswith("processes: ") or m.endswith(" in the trace")]
        for (mistake, trace), found, text in pool.map(one, [(None, False), (None, True), ("known difference: as recorded", True), *((m, m in traced) for m in MISTAKES)]):
            expected = mistake is not None and mistake not in GAPS
            where = ", ".join(dict.fromkeys("".join(m) for m in re.findall(r"^  (status|stdout|stderr|file .*|sizes in .*|stdout and stderr in one pipe|a process left behind|status of a command):$|^  (process|trace) [-+] |^  (files that change while the runner reads)", text, re.M)))
            # What only the trace says must be found there.
            right = found == expected and (mistake not in TRACE or not expected or where == "process")
            yield right, f"diff: {mistake or 'no mistake'}{' with --processes' if trace and mistake not in traced else ''}", (
                f"found in {where or 'the known difference'}" if found else text if found is None else GAPS.get(mistake, "nothing found"))
    # The shell would report the same error with both programs.
    done = subprocess.run([sys.executable, str(COMPAT / "diff/run.py"), "--upstream", args.upstream, "--ori", program(scratch / "unreadable", git, None),
                           "--jobs", "1", "--dir", HERE / "cases", "unreadable"], capture_output=True, text=True, env={**os.environ, "ORI_WORK": str(WORK)})
    yield done.returncode != 0 and "the shell cannot read this case: unreadable: " in done.stderr, "diff: a case that the shell cannot read", (
        f"exit {done.returncode}: {(done.stderr or done.stdout).strip().splitlines()[-1]}")


def report(args, scratch):
    sys.path.insert(0, str(COMPAT / "harness"))
    import report as module
    module.RUNS, module.MANIFEST = scratch / "runs", scratch / "manifest"
    module.MANIFEST.mkdir()
    lane = module.LANES[0]
    titles = ["one", "same", "same", "breakage", "skipped"]
    marks = ["pppp", "pppp", "pppp", "kkkk", "ssss"]
    (module.MANIFEST / "darwin.tsv").write_text("".join(
        f"t0001-x.sh\t{n}\tbehavior\t{m}\t{t}\n" for n, (t, m) in enumerate(zip(titles, marks), 1)))
    (module.MANIFEST / "differences.tsv").write_text("")

    def tests(*statuses):
        return [{"n": n, "title": "" if s == "skip" else t, "status": s, **({"reason": f"{t} (missing X)"} if s == "skip" else {})}
                for n, (t, s) in enumerate(zip(titles, statuses), 1)]

    right = tests("pass", "pass", "pass", "known-breakage", "skip")
    record = {"script": "t0001-x.sh", "exit": 0, "timeout": False, "plan": 5, "skip_all": None, "bail": None, "tests": right,
              "started": 1000.0, "seconds": 100.0}
    enough = ["990 1050 500 10666 700 16000", "1050 1110 600 10666 800 16000"]
    unported = [{**right[0], "unported": ["x"]}, *right[1:]]
    cases = {
        "no mistake": (record, False),
        "a failure": ({**record, "exit": 1, "tests": tests("fail", "pass", "pass", "known-breakage", "skip")}, True),
        "one of two tests with the same title fails": ({**record, "tests": tests("pass", "pass", "fail", "known-breakage", "skip")}, True),
        "a test with the title of another is missing": ({**record, "tests": [right[0], right[1], *right[3:]]}, True),
        "another title": ({**record, "tests": [{**right[0], "title": "other"}, *right[1:]]}, True),
        "a skipped test that upstream runs": ({**record, "tests": tests("skip", "pass", "pass", "known-breakage", "skip")}, True),
        "end of the script with exit 0": ({**record, "plan": None, "tests": right[:1]}, True),
        "all tests pass, but the script fails": ({**record, "exit": 1}, True),
        "a time-out after the last test": ({**record, "timeout": True, "exit": -1}, True),
        "bail out after the last test": ({**record, "bail": "Bail out!"}, True),
        "a known breakage without a result": ({**record, "tests": [*right[:3], right[4]]}, True),
        "a test that upstream skips fails": ({**record, "tests": tests("pass", "pass", "pass", "known-breakage", "fail")}, True),
        "something is not ported": ({**record, "tests": unported}, True),
        "not ported after the last test": ({**record, "unported": ["x"]}, True),
        "a new start of fseventsd in each run": ({**record, "events_lost": True}, True),
        "a test that upstream does not have": ({**record, "tests": [*right, {"n": 6, "title": "new", "status": "fail"}]}, True),
    }
    recorded = {
        "no process left for the user": [enough[0], "1050 1110 10600 10666 10800 16000"],
        "no process left on the machine": [enough[0], "1050 1110 600 10666 15900 16000"],
        "no process left, before and after the script only": (["900 990 10600 10666 10800 16000", *enough, "1110 1200 10600 10666 10800 16000"], False),
        "processes not recorded": [],
        "processes not recorded at the end": ["990 1030 500 10666 700 16000"],
        "processes not recorded in the middle": ["900 1010 500 10666 700 16000", "1090 1110 500 10666 700 16000"],
    }
    recorded = {name: x if isinstance(x, tuple) else (x, True) for name, x in recorded.items()}
    cases.update({name: (record, bad) for name, (_, bad) in recorded.items()})
    cases["a script without its time"] = {k: v for k, v in record.items() if k != "started"}, True
    for number, (name, (made, bad)) in enumerate(cases.items()):
        place = module.RUNS / str(number) / lane
        place.mkdir(parents=True)
        (place / "results.jsonl").write_text(json.dumps(made) + "\n")
        (place / "processes").write_text("".join(f"{x}\n" for x in recorded.get(name, (enough,))[0]))
        (place / "meta.json").write_text(json.dumps({"binary_sha256": "0" * 64}))
        sys.argv, text = ["report.py", str(number)], io.StringIO()
        status = 0
        with contextlib.redirect_stdout(text):
            try:
                module.main()
            except SystemExit as e:
                status = e.code
        yield bool(status) == bad, f"report: {name}", f"exit {status!r}"


def suite(args, scratch):
    """t1401 calls symbolic-ref, whose status is then always 0."""
    for mistake in (False, True):
        directory = scratch / f"suite{mistake}"
        directory.mkdir()
        git = directory / "git"
        text = 'case $1 in symbolic-ref) "$real" "$@"; exit 0;; esac\n' if mistake else ""
        git.write_text(f'#!/bin/sh\nreal={shlex.quote(str(args.upstream / "bin-wrappers/git"))}\n{text}exec "$real" "$@"\n')
        git.chmod(0o755)
        work = scratch / f"work{mistake}"
        work.mkdir()
        (work / "upstream").symlink_to(args.upstream)
        done = subprocess.run([sys.executable, str(COMPAT / "harness/run.py"), "--impl", "ori", "--ori-dir", directory, "--jobs", "1",
                               "t1401-symbolic-ref.sh"], capture_output=True, text=True, env={**os.environ, "ORI_WORK": str(work)})
        found = '"fail"' in done.stdout
        yield found == mistake and '"pass"' in done.stdout, f"suite: {'another exit status' if mistake else 'no mistake'}", (
            done.stdout.strip().splitlines() or [done.stderr])[-1]


def events(args, scratch):
    def load(name, path):
        spec = importlib.util.spec_from_file_location(name, COMPAT / path)
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        return module

    runners = {"diff": load("diff_run", "diff/run.py"), "suite": load("harness_run", "harness/run.py")}
    shared = runners["diff"].events
    assert shared is runners["suite"].events

    def main_of(module, *argv):
        sys.argv, text = ["run.py", *map(str, argv)], io.StringIO()
        with contextlib.redirect_stdout(text):
            try:
                module.main()
            except SystemExit as e:
                return e.code or 0, text.getvalue()
        return 0, text.getvalue()

    # Whether the test is in the list, how often it fails, in which of its runs fseventsd starts, and then:
    # the result and the number of runs.
    cases = {
        "fails with a new start, then passes": (True, 1, [True, False], "good", 2),
        "fails with a new start, then without one": (True, 9, [True, False], "bad", 2),
        "fails without a new start": (True, 1, [False], "bad", 1),
        "not in the list, fails with a new start": (False, 1, [True], "bad", 1),
        "passes with a new start": (True, 0, [True], "good", 1),
        "fails with a new start four times": (True, 9, [True] * 4, "lost", 4),
    }
    for number, (title, (listed, fails, starts, expected, runs)) in enumerate(cases.items()):
        for kind, module in runners.items():
            place = scratch / f"events{number}{kind}"
            (place / "cases").mkdir(parents=True)
            line, counter, git = "git hash-object -t blob /dev/null", place / "count", args.upstream / "bin-wrappers/git"
            count = f'n=$(($(cat {shlex.quote(str(counter))} 2>/dev/null || echo 0) + 1)); echo $n >{shlex.quote(str(counter))}\n'
            shared.LIST = place / "list"
            shared.LIST.write_text(f"case\twatch\t{line}\nscript\tt0001-watch.sh\n" if listed else "")
            calls = iter([x for n, start in enumerate(starts) for x in (f"{n}", f"{n + start}")])
            shared.started = lambda: next(calls)
            shared.log = lambda begin, end: [(begin, "git[1]", "ERROR"), (end, "launchd[1]", "Successfully spawned fseventsd[2]")]
            explained = place / ("results" if kind == "diff" else "runs/upstream/sha1-files") / "events.jsonl"
            if kind == "diff":
                (place / "cases/watch").write_text(f"{line}\n")
                wrapper = program(place / "ori", git, None) / "bin/git"
                wrapper.write_text(f'#!/bin/sh\nif test "$1" = hash-object; then {count}test $n -gt {fails} || {{ echo wrong; exit; }}; fi\n'
                                   f'exec {shlex.quote(str(git))} "$@"\n')
                status, text = main_of(module, "--upstream", args.upstream, "--ori", place / "ori", "--dir", place / "cases",
                                       "--jobs", 1, "--results", place / "results")
                record = json.loads((place / "results/results.jsonl").read_text())
                found = {"equal": "good", "unexpected": "bad", shared.LOST: "lost"}[record["result"]]
                times, right = record["fseventsd"], len(record.get("repeated", [])) == runs - 1
            else:
                module.WORK, module.UP = place, place / "upstream"
                (place / "upstream/t").mkdir(parents=True)
                (place / "upstream/git").touch()
                (place / "upstream/t/t0001-watch.sh").write_text(
                    f'{count}test $n -gt {fails} || {{ echo "not ok 1 - x"; echo 1..1; exit 1; }}\necho "ok 1 - x"; echo 1..1\n')
                status, text = main_of(module, "--impl", "upstream", "--jobs", 1)
                record = json.loads((place / "runs/upstream/sha1-files/results.jsonl").read_text())
                found = "lost" if record.get("events_lost") else "bad" if module.failed(record) else "good"
                times = [x["fseventsd"] for x in [*record.get("repeated", []), record]]
                right = len(list((place / "runs/upstream/sha1-files/tap").iterdir())) == runs
            right = right and next(calls, None) is None and int(counter.read_text()) == len(times) == runs
            right = right and [before != after for before, after in times] == starts and (kind != "diff" or bool(status) == (expected != "good"))
            count = len(explained.read_text().splitlines()) if explained.exists() else 0
            right = right and count == (min(fails, runs) if listed else 0)
            yield found == expected and right, f"events: {kind}: {title}", f"{found} after {len(times)} runs, exit {status}"


def signals(args, scratch):
    """Ends of a command in the middle of a line: what counts, and what is in the results."""
    git = args.upstream / "bin-wrappers/git"
    spec = importlib.util.spec_from_file_location("diff_run", COMPAT / "diff/run.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    for title, a, b, equal, apart in (
            ("a missing mark of a pipe", "0|", "0", True, False), ("SIGPIPE without the mark", "0|", "141", False, True),
            ("SIGPIPE with the mark, 0 without it", "0", "141|", True, True), ("another status without the mark", "1|", "0", False, True)):
        a, b = {f"{a}: git x": 1}, {f"{b}: git x": 1}
        found = module.without_mark(a, False) == module.without_mark(b, False), module.without_mark(a) != module.without_mark(b)
        yield found == (equal, apart), f"signals: {title}", f"no difference: {found[0]}, statuses differ: {found[1]}"
    # The place that a program was built for, in what it says about its processes.
    built, installed = module.WORK / "upstream", module.WORK / "ori-install"
    for title, text, prefix, equal in (
            ("the place of upstream", f"{built}-install/etc/gitconfig", built, True), ("the place of upstream from ori", f"{built}-install/etc/gitconfig", installed, False),
            ("another place beside upstream", f"{built}-other/etc/gitconfig", built, False)):
        found = module.clean(text, prefix, Path("/nowhere")) == module.clean(f"{installed}/etc/gitconfig", installed, Path("/nowhere"))
        yield found == equal, f"signals: processes: {title}", f"no difference: {found}"
    cases = {
        "SIGPIPE without a pipe": ("git version --build-options; echo end", 13, "unexpected", ""),
        "SIGPIPE before a pipe of another command": ("git version --build-options; echo end | cat", 13, "unexpected", ""),
        "SIGPIPE of the command that reads the pipe": ("echo in | git version --build-options; echo end", 13, "unexpected", ""),
        "SIGPIPE of a command that writes to a pipe": ("git version --build-options | head -1", 13, "equal apart from SIGPIPE in a pipe", "|"),
        "SIGTERM of a command that writes to a pipe": ("git version --build-options | head -1", 15, "unexpected", "|"),
        "SIGKILL of a command that writes to a pipe": ("git version --build-options | head -1", 9, "unexpected", "|"),
    }
    for number, (title, (line, signal, expected, pipe)) in enumerate(cases.items()):
        place = scratch / str(number)
        (place / "cases").mkdir(parents=True)
        (place / "cases/signal").write_text(f"{line}\n")
        wrapper = program(place / "ori", git, None) / "bin/git"
        # Its output is all there: only the status differs. The runner itself asks without a line.
        wrapper.write_text(f'#!/bin/sh\n{shlex.quote(str(git))} "$@" || exit\ntest "$CASES" = "" || kill -{signal} $$\n')
        done = subprocess.run([sys.executable, str(COMPAT / "diff/run.py"), "--upstream", args.upstream, "--ori", place / "ori", "--jobs", "1",
                               "--dir", place / "cases", "--results", place / "results", "-v"], capture_output=True, text=True,
                              env={**os.environ, "ORI_WORK": str(WORK)})
        try:
            record = json.loads((place / "results/results.jsonl").read_text())
        except (OSError, ValueError):
            yield False, f"signals: {title}", f"no result: {done.stdout}{done.stderr}"
            continue
        ends = [[x.split(":")[0] for x in record.get(f"{side} commands", {})] for side in ("upstream", "ori")]
        yield (record["result"] == expected and ends == [["0" + pipe], [f"{128 + signal}{pipe}"]] and (done.returncode == 0) == (expected != "unexpected"),
               f"signals: {title}", f"{record['result']}, recorded {ends}")


def limits(args, scratch):
    git = args.upstream / "bin-wrappers/git"
    slow, shell = "sleep 20", "git -c alias.x='!sh ../home/x' x"
    # The line, what ../home/x does, what ori does before each command, the result, and where the limit is.
    cases = {
        "none": (f"{shell}; git version", "echo out; echo err >&2", "", "equal", []),
        "with both": (shell, slow, "", "not run", ["upstream: timeout", "ori: timeout"]),
        "only with ori": ("git hash-object -t blob /dev/null", "", slow, "not run", ["ori: timeout"]),
        "with both, in the run with one pipe": (
            shell, "echo out; echo err >&2; perl -e 'sleep 20 if (stat STDOUT)[1] == (stat STDERR)[1]'", "", "not run",
            ["upstream with one pipe: timeout", "ori with one pipe: timeout"]),
        "with both, in the run for the statuses": (
            f"case $PATH in *observers*) {slow};; esac; git version", "", "", "not run",
            ["upstream, status of a command: timeout", "ori, status of a command: timeout"]),
        "of the line, with both": ("sleep 4 | perl -e 'alarm 1; exec @ARGV' git hash-object --stdin", "", "", "not run",
                                   ["upstream: 142", "ori: 142"]),
        "of a command in the middle, with both": (
            f"{shell}; echo end", "exec perl -e 'kill ALRM => getppid; sleep 1'", "", "not run",
            [f"{side}, status of a command: 142: git -c alias.x=!sh ../home/x x" for side in ("upstream", "ori")]),
        "of a program that a command starts, with both": (
            "printf 'protocol=x\\nhost=y\\n' | git -c credential.helper='!kill -ALRM $$; :' credential fill", "", "", "not run", None),
        "that a line waits for": ("waits:" + shell, slow, "", "unexpected", []),
    }

    def one(case):
        number, (title, (line, script, before, expected, where)) = case
        place = scratch / str(number)
        (place / "cases").mkdir(parents=True)
        (place / "cases/limit").write_text(f"{line}\n")
        (place / "cases/limit.setup").write_text(f"cat >../home/x <<'END'\n{script}\nEND\n")
        wrapper = program(place / "ori", git, None) / "bin/git"
        if before:
            wrapper.write_text(f'#!/bin/sh\ntest "$1" = version || {before}\nexec {shlex.quote(str(git))} "$@"\n')
        traced = ["--processes"] if where is None else []
        done = subprocess.run([sys.executable, str(COMPAT / "diff/run.py"), "--upstream", args.upstream, "--ori", place / "ori", "--jobs", "1",
                               *traced, "--limit", "5", "--dir", place / "cases", "--results", place / "results"], capture_output=True, text=True,
                              env={**os.environ, "ORI_WORK": str(WORK)})
        try:
            record = json.loads((place / "results/results.jsonl").read_text())
        except (OSError, ValueError):
            return title, False, f"no result: {done.stdout}{done.stderr}"
        met = [x.removeprefix("  time limit: ") for x in record["report"] if x.startswith("  time limit: ")]
        counted = re.search(r"^1 cases: (\d) equal.* (\d) unexpected(, 1 not run \(time limit\))?$", done.stdout, re.M)
        right = record["result"].startswith(expected) and (met == where or traced and [x.split(":")[0] for x in met] == ["upstream, in the trace", "ori, in the trace"]) and (done.returncode != 0) == (expected != "equal")
        right = right and counted and [counted[1] == "1", counted[2] == "1", bool(counted[3])] == [
            expected == x for x in ("equal", "unexpected", "not run")]
        # A quick command takes 0.0 seconds, rounded; a run that met the limit at least as long as that.
        times = record["seconds"]
        right = right and "upstream status" in record and all(isinstance(times[side]["output"], float) for side in ("upstream", "ori"))
        for x in met:
            side, run = re.match(r"(\w+)(.*?): ", x).groups()
            if x.endswith(": timeout"):
                right = right and times[side][{"": "output", " with one pipe": "one pipe"}.get(run, "statuses")] >= 5
        return title, right, f"{record['result']}, exit {done.returncode}: {', '.join(met) or 'no limit met'}"

    with cf.ThreadPoolExecutor(args.jobs) as pool:
        for title, right, detail in pool.map(one, enumerate(cases.items())):
            yield right, f"limits: {title}", detail


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--upstream", default=WORK / "upstream", type=Path)
    ap.add_argument("--jobs", type=int, default=3)
    ap.add_argument("parts", nargs="*", help="default: all")
    args = ap.parse_args()
    args.upstream = args.upstream.resolve()
    bad = 0
    for name in args.parts or ["diff", "report", "suite", "events", "limits", "signals"]:
        with tempfile.TemporaryDirectory(prefix="ori-controls-") as scratch:
            for good, title, detail in {"diff": diff, "report": report, "suite": suite, "events": events, "limits": limits, "signals": signals}[name](args, Path(scratch).resolve()):
                bad += not good
                print(f"{'ok' if good else 'WRONG'}\t{title}\t{detail}", flush=True)
    print(f"{bad} wrong" if bad else "all as expected")
    sys.exit(bad != 0)


if __name__ == "__main__":
    main()
