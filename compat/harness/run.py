#!/usr/bin/env python3
"""Run the unmodified upstream shell test suite against upstream Git or ori.

Every `git` found by the scripts is the selected implementation; the only
upstream code in an ori run is the C `test-tool` observer. Raw TAP output and
one JSON record per script are kept under .work/runs/<label>/<lane>/.

ori writes a line "##unported <message>" to the TAP output when it ends because
something is not ported (or panics). The test it belongs to gets these messages
in the field "unported", whatever its result: it may have expected a failure.

The record has the start times of fseventsd before and after the script ("fseventsd"). If a script of
../events.tsv fails and fseventsd started meanwhile, it runs again, alone, by the rule in ../events.py; "repeated" has the
records of the runs before the last one, whose TAP output is in tap/<script>.<n>.tap, and "events_lost" says that
each of them met a new start. events.jsonl has what the log of the system says about each failure of a listed script.

Upstream leaves out the tests that need a terminal (TTY) on macOS. --with-tty runs a copy of the tests with tty.patch, by
default the scripts that have such tests; terminal.py does that with both programs and compares them.
"""
import argparse, concurrent.futures as cf, fnmatch, hashlib, json, os, platform
import re, shutil, signal, subprocess, sys, tempfile, time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "compat"))
sys.dont_write_bytecode = True
import events
from exhaustion import Recorder
WORK = Path(os.environ.get("ORI_WORK", ROOT / ".work"))
UP = WORK / "upstream"
# Another directory with the tests than that of the build, see --with-tty.
TESTS = None
LANES = json.loads((Path(__file__).parent / "lanes.json").read_text())
# Servers listen on the number of the script by default, so that lanes which run
# at the same time would compete for them.
PORTS = ("LIB_HTTPD_PORT", "LIB_GIT_DAEMON_PORT", "LIB_GIT_SVN_PORT", "SVNSERVE_PORT", "P4DPORT")
TAP = re.compile(r"^(not ok|ok) (\d+)(?: - (.*?))?(?: # (SKIP|skip|TODO)\b ?(.*))?$")


def parse_tap(text):
    tests, plan, skip_all, bail = [], None, None, None
    unported = []
    for line in text.splitlines():
        m = TAP.match(line)
        if m:
            ok, n, title, directive, reason = m.groups()
            title = title or ""
            d = (directive or "").upper()
            if d == "SKIP":
                status = "skip"
            elif d == "TODO":
                # test_expect_failure: "not ok ... # TODO" is a known breakage,
                # "ok ... # TODO" is a known breakage that vanished.
                status = "known-breakage" if ok == "not ok" else "fixed-breakage"
            else:
                status = "pass" if ok == "ok" else "fail"
            tests.append({"n": int(n), "title": title, "status": status,
                          **({"reason": reason} if reason else {}),
                          **({"unported": unported} if unported else {})})
            unported = []
        elif line.startswith("##unported "):
            unported.append(line[len("##unported "):])
        elif re.match(r"^1\.\.\d+", line):
            plan = int(line[3:].split()[0])
            s = re.search(r"# SKIP ?(.*)", line)
            if s:
                skip_all = s.group(1) or "unspecified"
        elif line.startswith("Bail out!"):
            bail = line
    return tests, plan, skip_all, bail, unported


def parse_subject(text):
    """The numbers of the tests which start the implementation, from the verbose
    output of a run whose `git` writes a line "##git" for every start."""
    used, current = set(), None
    for line in text.splitlines():
        m = re.match(r"^(?:expecting success|checking known breakage) of \d+\.(\d+) ", line)
        if m:
            current = int(m[1])
        elif line == "##git" and current:
            used.add(current)
    return sorted(used)


def make_tracer(build, directory):
    """Wrappers of all programs of a build, for parse_subject()."""
    directory.mkdir()
    for program in (build / "bin-wrappers").iterdir():
        if program.name.startswith("test-") or not os.access(program, os.X_OK):
            continue
        wrapper = directory / program.name
        wrapper.write_text(f"""#!/bin/sh
if test -n "$ORI_TAP"; then echo "##git" >>"$ORI_TAP"; fi
exec "{program}" "$@"
""")
        wrapper.chmod(0o755)
    return directory


def copy_tests(directory):
    """The tests with tty.patch. The programs stay those of the build: test-lib.sh looks for GIT-BUILD-DIR."""
    built = {"helper", "unit-tests"}
    tests = directory / "t"
    shutil.copytree(UP / "t", tests, symlinks=True, ignore=lambda at, names: built if Path(at) == UP / "t" else ())
    for name in built:
        (tests / name).symlink_to((UP / "t" / name).resolve())
    (directory / "GIT-BUILD-DIR").write_text(f"{UP.resolve()}\n")
    subprocess.run(["patch", "-s", "-p1", "-F0", "-i", Path(__file__).with_name("tty.patch")], cwd=directory, check=True)
    return tests


def tty_scripts():
    """Those that load lib-terminal.sh, themselves or through a file that they load."""
    texts = {p.name: p.read_text(errors="replace") for p in (UP / "t").glob("*.sh")}
    loads = {"lib-terminal.sh"} | {name for name, text in texts.items() if "/lib-terminal.sh" in text}
    return [name for name, text in texts.items() if name in loads or any(f"/{other}" in text for other in loads)]


def run_one(script, impl_dir, lane, out, tmp, ports, timeout, verbose, trace=False):
    root = Path(tempfile.mkdtemp(prefix="o", dir=tmp))
    keep = ("PATH", "HOME", "USER", "LOGNAME", "SHELL", "TMPDIR")
    env = {k: os.environ[k] for k in keep if k in os.environ}
    env.update(LANES[lane], TEST_OUTPUT_DIRECTORY=str(root), LANG="C", LC_ALL="C",
               TEST_NO_MALLOC_CHECK="1", GIT_TEST_CHAIN_LINT="0",
               GIT_TEST_EXT_CHAIN_LINT="0")
    # GIT_TEST_HTTPD and GIT_TEST_GIT_DAEMON stay unset: upstream then runs
    # those tests when a server is available and skips them otherwise.
    port = ports + int(re.match(r"t(\d+)", script)[1])
    env.update({name: str(port) for name in PORTS})
    tap = out / "tap" / (script[:-3] + ".tap")
    if trace:
        env["ORI_TAP"] = str(tap)
    if impl_dir:
        env["GIT_TEST_INSTALLED"] = str(impl_dir)
        env["ORI_UNPORTED_LOG"] = str(tap)
    args = ["/bin/sh", script] + (["-v"] if trace else ["-v", "--verbose-log"] if verbose else [])
    start = time.time()
    timed_out = False
    with open(tap, "ab") as fh:
        p = subprocess.Popen(args, cwd=TESTS or UP / "t", env=env, stdin=subprocess.DEVNULL,
                             stdout=fh, stderr=subprocess.STDOUT, start_new_session=True)
        try:
            rc = p.wait(timeout)
        except subprocess.TimeoutExpired:
            timed_out, rc = True, -1
        try:
            os.killpg(p.pid, signal.SIGKILL)
        except (ProcessLookupError, PermissionError):
            pass
        p.wait()
    text = tap.read_text(errors="replace")
    tests, plan, skip_all, bail, unported = parse_tap(text)
    if verbose:
        for f in (root / "test-results").glob("*.out"):
            shutil.copy(f, out / "tap" / (script[:-3] + ".log"))
    subprocess.run(["chmod", "-R", "u+rwx", str(root)], stderr=subprocess.DEVNULL)
    shutil.rmtree(root, ignore_errors=True)
    return {"script": script, "exit": rc, "timeout": timed_out, "plan": plan,
            "skip_all": skip_all, "bail": bail, "started": round(start, 1), "seconds": round(time.time() - start, 2),
            "tests": tests, **({"unported": unported} if unported else {}), **({"subject": parse_subject(text)} if trace else {})}


def failed(record):
    """Whether there is anything but passed, skipped and known breakages."""
    ended = record["skip_all"] is not None or record["plan"] == len(record["tests"])
    return bool(record["exit"] or record["timeout"] or record["bail"] or record.get("unported") or not ended
                or any(t["status"] == "fail" or t.get("unported") for t in record["tests"]))


def run_script(script, impl_dir, lane, out, *args):
    """What run_one() gives, again if the script met a new start of fseventsd."""
    tap, count = out / "tap" / f"{script[:-3]}.tap", 0

    def once():
        nonlocal count
        if count:
            tap.rename(tap.with_suffix(f".{count}.tap"))
        count += 1
        return run_one(script, impl_dir, lane, out, *args)

    runs, lost = events.attempts(once, script in events.watching("script"), failed, script)
    records = [{**record, "fseventsd": times} for record, times in runs]
    return {**records[-1], **({"repeated": records[:-1]} if records[1:] else {}), **({"events_lost": True} if lost else {})}


def main():
    global TESTS
    ap = argparse.ArgumentParser()
    ap.add_argument("--impl", choices=["upstream", "ori"], required=True)
    ap.add_argument("--ori-dir", default=str(WORK / "ori-install" / "bin"))
    ap.add_argument("--lane", default="sha1-files", choices=list(LANES))
    ap.add_argument("--label")
    ap.add_argument("--jobs", type=int, default=os.cpu_count())
    ap.add_argument("--timeout", type=int, default=1800)
    ap.add_argument("--tmp", type=Path,
                    help="where the scripts run instead of below .work, such as /tmp/g; the socket of gpg-agent"
                    " needs a path as short as this, or the GPG tests are skipped")
    ap.add_argument("--ports", type=int, help="added to the number of a script for the port of its server")
    ap.add_argument("-v", "--verbose", action="store_true")
    ap.add_argument("--update", action="store_true",
                    help="keep the records of all other scripts; the binary must be the same")
    ap.add_argument("--trace-subject", action="store_true",
                    help="record which tests start the implementation (for upstream)")
    ap.add_argument("--with-tty", action="store_true", help="also run the tests that need a terminal on macOS")
    ap.add_argument("tests", nargs="*", help="globs such as 't00*'; default: all")
    a = ap.parse_args()
    scripts = sorted(p.name for p in (UP / "t").glob("t[0-9]*.sh"))
    if a.tests:
        scripts = [s for s in scripts if any(fnmatch.fnmatch(s, g.rstrip("*") + "*") for g in a.tests)]
    elif a.with_tty:
        scripts = sorted(set(scripts) & set(tty_scripts()))
    if not scripts:
        # before anything is removed: a run of nothing must not look like one without failures
        sys.exit(f"no test scripts to run in {UP / 't'}; is ORI_WORK right?")
    out = WORK / "runs" / (a.label or a.impl) / a.lane
    old_meta, records = {}, {}
    if a.update:
        old_meta = json.loads((out / "meta.json").read_text())
        if ("with_tty" in old_meta) != a.with_tty:
            sys.exit("--update: --with-tty must be as it was")
        records = {r["script"]: r for r in map(json.loads, open(out / "results.jsonl"))}
    else:
        shutil.rmtree(out, ignore_errors=True)
    (out / "tap").mkdir(parents=True, exist_ok=True)
    if not a.tmp:
        shutil.rmtree(out / "tmp", ignore_errors=True)
    tmp = a.tmp or out / "tmp"
    tmp.mkdir(parents=True, exist_ok=True)
    if a.with_tty:
        shutil.rmtree(out / "tests", ignore_errors=True)
        TESTS = copy_tests(out / "tests")
    ports = a.ports if a.ports is not None else 10000 * (1 + list(LANES).index(a.lane))
    impl = Path(a.ori_dir) if a.impl == "ori" else None
    if a.trace_subject:
        impl = make_tracer(UP, out / "tracer")
    binary = (impl or UP) / "git"
    meta = {"impl": a.impl, "lane": a.lane, "os": platform.system(), "release": platform.release(),
            "machine": platform.machine(), "scripts": len(scripts), "started": time.strftime("%FT%T%z"),
            "binary_sha256": hashlib.sha256(binary.read_bytes()).hexdigest()}
    if a.with_tty:
        meta["with_tty"] = hashlib.sha256(Path(__file__).with_name("tty.patch").read_bytes()).hexdigest()
    if impl and "ORI_COMMIT" in os.environ:
        # compat/linux/lane.sh: a clean export in a place without Git
        meta.update(ori_commit=os.environ["ORI_COMMIT"], ori_dirty=False)
    elif impl:
        meta["ori_commit"] = subprocess.run(["git", "-C", str(ROOT), "rev-parse", "HEAD"],
                                            capture_output=True, text=True).stdout.strip()
        meta["ori_dirty"] = bool(subprocess.run(["git", "-C", str(ROOT), "status", "--porcelain"],
                                                capture_output=True, text=True).stdout)
    if impl:
        # What is tested is what is installed, which need not be the commit of the sources next to it.
        options = subprocess.run([binary, "version", "--build-options"], capture_output=True, text=True).stdout
        built = re.search("^built from commit: ([0-9a-f]+)$", options, re.M)
        if built and built[1] != meta["ori_commit"]:
            meta.update(sources=meta["ori_commit"], ori_commit=built[1])
    if a.update:
        if old_meta["binary_sha256"] != meta["binary_sha256"]:
            sys.exit("--update: the records are those of another binary")
        meta = {**old_meta, "updated": [*old_meta.get("updated", []), {"at": meta["started"], "scripts": scripts}]}
        for s in scripts:
            for old in (out / "tap").glob(f"{s[:-3]}*.tap"):
                old.unlink()
    (out / "meta.json").write_text(json.dumps(meta, indent=1))
    # Start historically slow scripts first so they do not dominate the tail.
    prev = WORK / "runs" / "upstream" / a.lane / "timing.json"
    if prev.exists():
        t = json.loads(prev.read_text())
        scripts.sort(key=lambda s: -t.get(s, 0))
    totals = {}
    timing = {s: r["seconds"] for s, r in records.items()}
    with Recorder(out / "processes"), open(out / "results.jsonl.new", "w") as fh, cf.ThreadPoolExecutor(a.jobs) as ex:
        futs = [ex.submit(run_script, s, impl, a.lane, out, tmp, ports, a.timeout, a.verbose, a.trace_subject) for s in scripts]
        for i, f in enumerate(cf.as_completed(futs), 1):
            r = f.result()
            records.pop(r["script"], None)
            fh.write(json.dumps(r, sort_keys=True) + "\n"); fh.flush()
            timing[r["script"]] = r["seconds"]
            for t in r["tests"]:
                totals[t["status"]] = totals.get(t["status"], 0) + 1
            if "repeated" in r:
                print(f"[{i}/{len(scripts)}] {r['script']}: {events.LOST if r.get('events_lost') else 'again'}, runs: {len(r['repeated']) + 1}", flush=True)
            nf = sum(t["status"] == "fail" for t in r["tests"])
            if nf or r["timeout"] or (r["exit"] and not nf):
                print(f"[{i}/{len(scripts)}] {r['script']}: {nf} failed of {len(r['tests'])}"
                      f" exit={r['exit']}{' TIMEOUT' if r['timeout'] else ''}", flush=True)
        for record in records.values():
            fh.write(json.dumps(record, sort_keys=True) + "\n")
    events.write(out / "events.jsonl")
    (out / "results.jsonl.new").replace(out / "results.jsonl")
    (out / "timing.json").write_text(json.dumps(timing, sort_keys=True, indent=0))
    if not a.tmp:
        shutil.rmtree(tmp, ignore_errors=True)
    shutil.rmtree(out / "tests", ignore_errors=True)
    print(json.dumps(totals, sort_keys=True))


if __name__ == "__main__":
    main()
