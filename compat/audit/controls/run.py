#!/usr/bin/env python3
"""Negative controls: shows which mistakes of an implementation the harnesses find.

usage: run.py [--upstream DIR] [--jobs N] [diff] [report] [suite]

diff    Upstream's git with one mistake (mistake.py) is the subject of compat/diff/run.py. Without a
        mistake there must be no finding. GAPS stay unnoticed.
report  compat/harness/report.py gets made-up results with one defect each.
suite   compat/harness/run.py runs a script of the test suite with a git that makes a mistake.

compat/interop/self_test.py --controls and compat/faults/run.py --controls do the same for those.
"""
import argparse, concurrent.futures as cf, contextlib, io, json, os, re, shlex, subprocess, sys, tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
COMPAT = HERE.parents[1]
WORK = Path(os.environ.get("ORI_WORK", COMPAT.parent / ".work"))
sys.dont_write_bytecode = True

GAPS = {
    "known difference: as recorded": "equal to the record",
    "keybox: other times": "times of the clock, which GnuPG writes",
}
MISTAKES = sorted(set(re.findall(r'name == "([^"]+)"', (HERE / "mistake.py").read_text())))


def program(directory, git, mistake):
    """A directory like that of an installation, whose git makes a mistake."""
    (directory / "bin").mkdir(parents=True)
    run = [sys.executable, "-I", str(HERE / "mistake.py"), mistake, str(git)] if mistake else [str(git)]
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
        return job, done.returncode != 0, done.stdout

    with cf.ThreadPoolExecutor(args.jobs) as pool:
        traced = [m for m in MISTAKES if m.startswith("processes: ")]
        for (mistake, trace), found, text in pool.map(one, [(None, False), (None, True), *((m, m in traced) for m in MISTAKES)]):
            expected = mistake is not None and mistake not in GAPS
            where = ", ".join(dict.fromkeys("".join(m) for m in re.findall(r"^  (status|stdout|stderr|file .*|sizes in .*|stdout and stderr in one pipe|a process left behind|status of a command):$|^  (process|trace) [-+] |^  (files that change while the runner reads)", text, re.M)))
            yield found == expected, f"diff: {mistake or 'no mistake'}{' with --processes' if trace and not mistake else ''}", (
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


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--upstream", default=WORK / "upstream", type=Path)
    ap.add_argument("--jobs", type=int, default=3)
    ap.add_argument("parts", nargs="*", help="default: all")
    args = ap.parse_args()
    args.upstream = args.upstream.resolve()
    bad = 0
    for name in args.parts or ["diff", "report", "suite"]:
        with tempfile.TemporaryDirectory(prefix="ori-controls-") as scratch:
            for good, title, detail in {"diff": diff, "report": report, "suite": suite}[name](args, Path(scratch).resolve()):
                bad += not good
                print(f"{'ok' if good else 'WRONG'}\t{title}\t{detail}", flush=True)
    print(f"{bad} wrong" if bad else "all as expected")
    sys.exit(bad != 0)


if __name__ == "__main__":
    main()
