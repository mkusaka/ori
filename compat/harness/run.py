#!/usr/bin/env python3
"""Run the unmodified upstream shell test suite against upstream Git or ori.

Every `git` found by the scripts is the selected implementation; the only
upstream code in an ori run is the C `test-tool` observer. Raw TAP output and
one JSON record per script are kept under .work/runs/<label>/<lane>/.
"""
import argparse, concurrent.futures as cf, fnmatch, hashlib, json, os, platform
import re, shutil, signal, subprocess, sys, tempfile, time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
WORK = Path(os.environ.get("ORI_WORK", ROOT / ".work"))
UP = WORK / "upstream"
LANES = json.loads((Path(__file__).parent / "lanes.json").read_text())
TAP = re.compile(r"^(not ok|ok) (\d+)(?: - (.*?))?(?: # (SKIP|skip|TODO)\b ?(.*))?$")


def parse_tap(text):
    tests, plan, skip_all, bail = [], None, None, None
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
                          **({"reason": reason} if reason else {})})
        elif re.match(r"^1\.\.\d+", line):
            plan = int(line[3:].split()[0])
            s = re.search(r"# SKIP ?(.*)", line)
            if s:
                skip_all = s.group(1) or "unspecified"
        elif line.startswith("Bail out!"):
            bail = line
    return tests, plan, skip_all, bail


def run_one(script, impl_dir, lane, out, timeout, verbose):
    root = Path(tempfile.mkdtemp(prefix="o", dir=out / "tmp"))
    keep = ("PATH", "HOME", "USER", "LOGNAME", "SHELL", "TMPDIR")
    env = {k: os.environ[k] for k in keep if k in os.environ}
    env.update(LANES[lane], TEST_OUTPUT_DIRECTORY=str(root), LANG="C", LC_ALL="C",
               TEST_NO_MALLOC_CHECK="1", GIT_TEST_CHAIN_LINT="0",
               GIT_TEST_EXT_CHAIN_LINT="0")
    # GIT_TEST_HTTPD and GIT_TEST_GIT_DAEMON stay unset: upstream then runs
    # those tests when a server is available and skips them otherwise.
    if impl_dir:
        env["GIT_TEST_INSTALLED"] = str(impl_dir)
    args = ["/bin/sh", script] + (["-v", "--verbose-log"] if verbose else [])
    start = time.time()
    tap = out / "tap" / (script[:-3] + ".tap")
    timed_out = False
    with open(tap, "wb") as fh:
        p = subprocess.Popen(args, cwd=UP / "t", env=env, stdin=subprocess.DEVNULL,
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
    tests, plan, skip_all, bail = parse_tap(tap.read_text(errors="replace"))
    if verbose:
        for f in (root / "test-results").glob("*.out"):
            shutil.copy(f, out / "tap" / (script[:-3] + ".log"))
    subprocess.run(["chmod", "-R", "u+rwx", str(root)], stderr=subprocess.DEVNULL)
    shutil.rmtree(root, ignore_errors=True)
    return {"script": script, "exit": rc, "timeout": timed_out, "plan": plan,
            "skip_all": skip_all, "bail": bail, "seconds": round(time.time() - start, 2),
            "tests": tests}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--impl", choices=["upstream", "ori"], required=True)
    ap.add_argument("--ori-dir", default=str(WORK / "ori-install" / "bin"))
    ap.add_argument("--lane", default="sha1-files", choices=list(LANES))
    ap.add_argument("--label")
    ap.add_argument("--jobs", type=int, default=os.cpu_count())
    ap.add_argument("--timeout", type=int, default=1800)
    ap.add_argument("-v", "--verbose", action="store_true")
    ap.add_argument("tests", nargs="*", help="globs such as 't00*'; default: all")
    a = ap.parse_args()
    out = WORK / "runs" / (a.label or a.impl) / a.lane
    shutil.rmtree(out, ignore_errors=True)
    (out / "tap").mkdir(parents=True)
    (out / "tmp").mkdir()
    impl = Path(a.ori_dir) if a.impl == "ori" else None
    scripts = sorted(p.name for p in (UP / "t").glob("t[0-9]*.sh"))
    if a.tests:
        scripts = [s for s in scripts if any(fnmatch.fnmatch(s, g.rstrip("*") + "*") for g in a.tests)]
    binary = (impl or UP) / "git"
    meta = {"impl": a.impl, "lane": a.lane, "os": platform.system(), "release": platform.release(),
            "machine": platform.machine(), "scripts": len(scripts), "started": time.strftime("%FT%T%z"),
            "binary_sha256": hashlib.sha256(binary.read_bytes()).hexdigest()}
    if impl:
        meta["ori_commit"] = subprocess.run(["git", "-C", str(ROOT), "rev-parse", "HEAD"],
                                            capture_output=True, text=True).stdout.strip()
        meta["ori_dirty"] = bool(subprocess.run(["git", "-C", str(ROOT), "status", "--porcelain"],
                                                capture_output=True, text=True).stdout)
    (out / "meta.json").write_text(json.dumps(meta, indent=1))
    # Start historically slow scripts first so they do not dominate the tail.
    prev = WORK / "runs" / "upstream" / a.lane / "timing.json"
    if prev.exists():
        t = json.loads(prev.read_text())
        scripts.sort(key=lambda s: -t.get(s, 0))
    totals, timing = {}, {}
    with open(out / "results.jsonl", "w") as fh, cf.ThreadPoolExecutor(a.jobs) as ex:
        futs = [ex.submit(run_one, s, impl, a.lane, out, a.timeout, a.verbose) for s in scripts]
        for i, f in enumerate(cf.as_completed(futs), 1):
            r = f.result()
            fh.write(json.dumps(r, sort_keys=True) + "\n"); fh.flush()
            timing[r["script"]] = r["seconds"]
            for t in r["tests"]:
                totals[t["status"]] = totals.get(t["status"], 0) + 1
            nf = sum(t["status"] == "fail" for t in r["tests"])
            if nf or r["timeout"] or (r["exit"] and not nf):
                print(f"[{i}/{len(scripts)}] {r['script']}: {nf} failed of {len(r['tests'])}"
                      f" exit={r['exit']}{' TIMEOUT' if r['timeout'] else ''}", flush=True)
    (out / "timing.json").write_text(json.dumps(timing, sort_keys=True, indent=0))
    shutil.rmtree(out / "tmp", ignore_errors=True)
    print(json.dumps(totals, sort_keys=True))


if __name__ == "__main__":
    main()
