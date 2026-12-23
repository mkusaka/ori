#!/usr/bin/env python3
"""Compares the speed and the use of resources of ori and upstream. See README.md."""
import argparse, collections, hashlib, json, os, platform, random, re, resource, shutil, statistics, subprocess, sys
import tempfile, threading, time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.dont_write_bytecode = True
from workloads import W

WORK = Path(os.environ.get("ORI_WORK", HERE.parents[1] / ".work"))
REPOS, RESULTS = WORK / "bench/repos", WORK / "bench/results"
CRITERIA = json.loads((HERE / "criteria.json").read_text())
LOCKS = "index.lock", "HEAD.lock", "packed-refs.lock", "config.lock", "reftable/tables.list.lock"


def environment(bindir, home):
    """What a run sees: one implementation, first in PATH, and no configuration of the user."""
    return {
        "PATH": f"{bindir}:/usr/bin:/bin:/usr/sbin:/sbin", "HOME": str(home), "LC_ALL": "C", "TZ": "UTC", "TMPDIR": str(home),
        "GIT_CONFIG_NOSYSTEM": "1", "GIT_TERMINAL_PROMPT": "0", "GIT_PAGER": "cat", "R": str(REPOS), "O": str(home / "out"),
        **{f"GIT_{who}_{what}": value for who in ("AUTHOR", "COMMITTER")
           for what, value in (("NAME", "B"), ("EMAIL", "b@example.com"), ("DATE", "1700000000 +0000"))},
    }


def shell(script, env, cwd, **kw):
    return subprocess.run(["/bin/sh", "-c", script], env=env, cwd=cwd, stdin=subprocess.DEVNULL, **kw)


def must(script, env, cwd):
    done = shell(script, env, cwd, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    if done.returncode:
        sys.exit(f"failed in {cwd}: {script}\n{done.stderr.decode(errors='replace')}")
    return done.stdout


def fast_import(files, commits, per_commit, branches=()):
    """A history with `files` files in directories of 100; the content is the same every time."""
    rnd, mark = random.Random(files), 0
    words = [f"{rnd.getrandbits(32):08x}" for _ in range(4096)]
    text = lambda: "".join(" ".join(rnd.choices(words, k=8)) + "\n" for _ in range(rnd.randint(5, 60)))
    path = lambda i: f"f{i}" if files <= 100 else f"d{i // 100 + 1}/f{i % 100}"

    def commit(ref, changes, parent=None):
        head = f"commit {ref}\ncommitter B <b@example.com> {1600000000 + commit.count} +0000\ndata 2\nc\n"
        commit.count += 1
        yield head + (f"from {parent}\n" if parent else "")
        for i, data in changes:
            yield f"M 100644 inline {path(i)}\ndata {len(data)}\n{data}\n"
    commit.count = 0

    yield from commit("refs/heads/main", ((i, text()) for i in range(1, files + 1)))
    for n in range(1, commits):
        yield from commit("refs/heads/main", [(rnd.randint(1, files), text()) for _ in range(per_commit)])
        if n == commits - 20 and branches:
            yield "reset refs/heads/fork\nfrom refs/heads/main\n\n"
    for name, chosen in branches:
        for n in range(10):
            yield from commit(f"refs/heads/{name}", [(i, text()) for i in chosen(rnd, n)], None if n else "refs/heads/fork")


def build_repos(upstream):
    """Builds what is missing. A repository appears under its name only when it is complete."""
    REPOS.mkdir(parents=True, exist_ok=True)
    env = environment(upstream, REPOS)

    def make(name, script, stream=()):
        """The script creates the repository `new`; the stream goes to fast-import."""
        if (REPOS / name).exists():
            return
        new = REPOS / "new"
        if new.exists():
            shutil.rmtree(new)
        create, _, finish = script.partition("|||")
        must(create, env, REPOS)
        if stream:
            importer = subprocess.Popen(["git", "fast-import", "--quiet"], cwd=new, env=env, stdin=subprocess.PIPE, text=True)
            importer.stdin.writelines(stream)
            importer.stdin.close()
            if importer.wait():
                sys.exit(f"fast-import failed for {name}")
            must("git reset -q --hard main", env, new)
        if finish:
            must(finish, env, new)
        new.rename(REPOS / name)

    source = os.environ.get("ORI_GIT_SRC", Path.home() / "src/github.com/git/git")
    init = "git init -q -b main new"
    make("git", f"git clone -q --no-local -b v2.98.0 '{source}' new|||git remote remove origin && git checkout -q --detach"
         " && git repack -adq && git pack-refs --all")
    make("small", init, fast_import(100, 100, 2))
    # Both sides change the same files, so merging the branch clash stops.
    make("many", init + "|||for i in 1 2 3; do echo main >>d701/f$i; done && git commit -qam clash && git repack -adq",
         fast_import(100000, 1000, 5, [
             ("near", lambda rnd, n: [n + 1]), ("side", lambda rnd, n: [50000 + n]), ("clash", lambda rnd, n: [70000 + n])]))
    make("loose", init + "|||mv .git/objects/pack/*.pack p.pack && rm -f .git/objects/pack/* && git unpack-objects -q <p.pack && rm p.pack",
         fast_import(2000, 1500, 3))
    make("sparse", "git clone -q many new|||git remote remove origin && git sparse-checkout set d1 d2 d3")
    make("fetch", f"{init}|||git remote add origin {REPOS}/git && git config remote.origin.tagOpt --no-tags"
         " && git fetch -q --no-tags origin v2.40.0 && git reset -q --hard FETCH_HEAD")
    for fmt in "files", "reftable":
        make(f"refs-{fmt}", f"git init -q -b main --ref-format={fmt} new"
             "|||for i in $(seq 50000); do echo create refs/tags/t$i HEAD; done | git update-ref --stdin && git pack-refs --all",
             fast_import(10, 10, 1))
    make("empty", "mkdir new")


class LockSampler(threading.Thread):
    """Adds up how long lock files exist."""
    def __init__(self, git_dir):
        super().__init__(daemon=True)
        self.paths, self.stop, self.held, self.rounds = [git_dir / name for name in LOCKS], False, 0.0, 0

    def run(self):
        last = time.perf_counter()
        while not self.stop:
            exists = any(os.path.exists(p) for p in self.paths)
            now = time.perf_counter()
            self.held += (now - last) * exists
            self.rounds, last = self.rounds + 1, now


def timed(script, env, cwd, out):
    # Every descendant inherits the pipe; it ends when the last one does, such as a detached `git maintenance run --auto`.
    alive, inherited = os.pipe()
    with open(out, "wb") as stdout:
        start = time.perf_counter()
        child = subprocess.Popen(["/bin/sh", "-c", script], env=env, cwd=cwd, stdin=subprocess.DEVNULL, stdout=stdout, stderr=subprocess.PIPE, pass_fds=[inherited])
        os.close(inherited)
        err = child.stderr.read()
        _, status, usage = os.wait4(child.pid, 0)
        wall = time.perf_counter() - start
    os.read(alive, 1)
    os.close(alive)
    detached = time.perf_counter() - start - wall
    child.returncode = os.waitstatus_to_exitcode(status)
    unit = 1 if sys.platform == "darwin" else 1024
    return {"wall": wall, "detached": detached, "cpu": usage.ru_utime + usage.ru_stime, "rss": usage.ru_maxrss * unit, "code": child.returncode,
            "in": usage.ru_inblock, "out": usage.ru_oublock, "stdout": hashlib.sha256(Path(out).read_bytes()).hexdigest(),
            "err": err.decode(errors="replace")[-2000:]}


def disk(path):
    return sum(os.lstat(os.path.join(d, f)).st_blocks * 512 for d, _, files in os.walk(path) for f in files)


class Image:
    """A disk image, to empty the cache for the files on it."""
    def __init__(self, directory):
        self.file, self.mount = directory / "cold.sparseimage", directory / "cold"
        if sys.platform != "darwin":
            sys.exit("cold runs need hdiutil")
        subprocess.run(["hdiutil", "create", "-quiet", "-size", "40g", "-fs", "Case-sensitive APFS", "-type", "SPARSE", "-volname", "ori-cold", self.file], check=True)
        self.attach()

    def attach(self):
        subprocess.run(["hdiutil", "attach", "-quiet", "-nobrowse", "-owners", "on", "-mountpoint", self.mount, self.file], check=True)

    def detach(self):
        for _ in range(20):
            if subprocess.run(["hdiutil", "detach", "-quiet", self.mount]).returncode == 0:
                return
            time.sleep(0.5)
        sys.exit("cannot detach the disk image")

    def flush(self):
        self.detach()
        self.attach()


def fsyncs(w, env, cwd, upstream_env, home):
    """How often the script asks for each kind of fsync, over all processes."""
    trace = home / "trace"
    trace.unlink(missing_ok=True)
    must(w.prepare, {**upstream_env, "N": "0"}, cwd)
    timed(w.script, {**env, "N": "0", "GIT_TRACE2_EVENT": str(trace)}, cwd, home / "stdout")
    counts = collections.Counter()
    for line in trace.read_text(errors="replace").splitlines() if trace.exists() else ():
        event = json.loads(line)
        if event.get("event") == "counter" and event.get("category") == "fsync":
            counts[event["name"]] += event["count"]
    return dict(counts)


def measure(w, impls, base, runs, warmup, image, locks, seed):
    """Runs of all implementations, one after the other in a random order. Each has its own copy of the repository."""
    home = base / "home"
    home.mkdir(exist_ok=True)
    top = image.mount if image else base
    envs, dirs = {}, {}
    for name, bindir in impls.items():
        envs[name] = environment(bindir, home)
        dirs[name] = top / w.name / name / "repo"
        dirs[name].parent.mkdir(parents=True)
        subprocess.run(["cp", "-cRp" if sys.platform == "darwin" and not image else "-Rp", REPOS / w.repo, dirs[name]], check=True)
        must("test ! -e .git || git status >/dev/null", envs["upstream"], dirs[name])
    result = {"workload": list(w), "load": os.getloadavg()[0], "runs": {name: [] for name in impls}, "check": {}, "fsync": {}, "disk": {}}
    order = random.Random(f"{seed} {w.name}")
    for n in range(-warmup, runs):
        for name in order.sample(list(impls), len(impls)):
            cwd, number = dirs[name], {"N": str(n + warmup)}
            must(w.prepare, {**envs["upstream"], **number}, cwd)
            if image:
                image.flush()
            sampler = LockSampler(cwd / ".git") if locks else None
            if sampler:
                sampler.start()
            run = timed(w.script, {**envs[name], **number}, cwd, home / "stdout")
            if sampler:
                sampler.stop = True
                sampler.join()
                run.update(lock=sampler.held, lock_resolution=run["wall"] / max(sampler.rounds, 1))
            if n >= 0:
                result["runs"][name].append(run)
    for name in impls:
        state = shell(w.check, {**envs["upstream"], "N": "0"}, dirs[name], stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        result["check"][name] = {"code": state.returncode, "sha256": hashlib.sha256(state.stdout).hexdigest(),
                                 "end": state.stdout.decode(errors="replace")[-2000:]}
        result["disk"][name] = disk(dirs[name].parent)
        result["fsync"][name] = fsyncs(w, envs[name], dirs[name], envs["upstream"], home)
    shutil.rmtree(top / w.name)
    return result


def run(args):
    target = RESULTS / args.label
    target.mkdir(parents=True, exist_ok=args.resume)
    impls = {"upstream": Path(args.upstream).resolve(), "ori": Path(args.ori).resolve()}
    digest = lambda p: hashlib.sha256((p / "git").read_bytes()).hexdigest()
    info = {"dev": args.dev, "cold": args.cold, "locks": args.locks, "machine": platform.platform(), "cpus": os.cpu_count(),
            "criteria": CRITERIA,
            "builds": {name: {"path": str(p), "sha256": digest(p), "options": subprocess.run([p / "git", "version", "--build-options"], capture_output=True, text=True).stdout}
                       for name, p in impls.items()}}
    runs, warmup = (args.runs or CRITERIA["cold_runs"], 0) if args.cold else (args.runs or CRITERIA["runs"], CRITERIA["warmup"])
    info["runs"] = runs
    if (target / "session.json").exists() and json.loads((target / "session.json").read_text()) != info:
        sys.exit(f"{args.label} was measured with other builds or options")
    (target / "session.json").write_text(json.dumps(info, indent=1))
    with tempfile.TemporaryDirectory(dir=WORK / "bench") as tmp:
        base = Path(tmp).resolve()
        image = Image(base) if args.cold else None
        try:
            for w in W:
                if args.names and w.name not in args.names or (target / f"{w.name}.json").exists():
                    continue
                if not args.dev and os.getloadavg()[0] > CRITERIA["max_load"]:
                    sys.exit(f"the load is {os.getloadavg()[0]:.1f}; continue later with --resume")
                result = measure(w, impls, base, runs, warmup, image, args.locks, args.label)
                (target / f"{w.name}.json").write_text(json.dumps(result))
                print(verdict(w.name, result), flush=True)
        finally:
            if image:
                image.detach()


def quantile(values, q):
    values = sorted(values)
    at = q * (len(values) - 1)
    low = int(at)
    return values[low] + (values[min(low + 1, len(values) - 1)] - values[low]) * (at - low)


def bootstrap(theirs, ours, statistic):
    """The upper end of the 95 % interval of the ratio."""
    rnd = random.Random(1)
    ratios = [statistic(rnd.choices(ours, k=len(ours))) / max(statistic(rnd.choices(theirs, k=len(theirs))), 1e-9) for _ in range(2000)]
    return quantile(ratios, 0.975)


def verdict(name, result):
    """A line for the report; the second word says whether the workload is at parity."""
    a, b_ = result["runs"]["upstream"], result["runs"]["ori"]
    problems = []
    # Every script and check ends with 0; a failure of both implementations is no parity.
    failed = next((r for r in b_ + a if r["code"]), None)
    if failed:
        problems.append(f"exit upstream {sorted({r['code'] for r in a})}, ori {sorted({r['code'] for r in b_})}: {failed['err'].strip().splitlines()[-1:]}")
    if any(state["code"] for state in result["check"].values()):
        problems.append(f"the check fails: {[state['end'].strip().splitlines()[-1:] for state in result['check'].values()]}")
    if [r["stdout"] for r in a] != [r["stdout"] for r in b_]:
        problems.append("standard output differs")
    if result["check"]["upstream"] != result["check"]["ori"]:
        problems.append("state differs")
    if result["fsync"]["upstream"] != result["fsync"]["ori"]:
        problems.append(f"fsync {result['fsync']['upstream']} != {result['fsync']['ori']}")
    shown = []

    def compare(key, theirs, ours, upper=None):
        ratio = ours / theirs if theirs else float(ours > 0) and float("inf")
        shown.append(f"{key} {ratio:.2f}" + (f"(<{upper:.2f})" if upper else ""))
        if (upper or ratio) > CRITERIA["ratio"][key] and ours - theirs > CRITERIA["floor"][key]:
            problems.append(key)

    column = lambda rows, key: [r[key] for r in rows]
    median = lambda values: quantile(values, 0.5)
    wall, cpu = [(column(a, k), column(b_, k)) for k in ("wall", "cpu")]
    compare("wall_p50", median(wall[0]), median(wall[1]), bootstrap(*wall, median))
    compare("wall_p95", quantile(wall[0], 0.95), quantile(wall[1], 0.95))
    compare("cpu", median(cpu[0]), median(cpu[1]), bootstrap(*cpu, median))
    compare("rss", median(column(a, "rss")), median(column(b_, "rss")))
    compare("disk", result["disk"]["upstream"], result["disk"]["ori"])
    if "lock" in a[0]:
        compare("lock", median(column(a, "lock")), median(column(b_, "lock")))
    return f"{name:28} {'no' if problems else 'yes':3} {median(wall[0]) * 1000:9.1f} ms  {' '.join(shown)}  {'; '.join(map(str, problems))}"


def invalid(info):
    """Why the session does not count."""
    enough = info["criteria"]["cold_runs" if info["cold"] else "runs"]
    return [why for why, true in (
        ("measured with --dev", info["dev"]), ("measured with --locks", info["locks"]), (f"{info['runs']} runs", info["runs"] < enough),
        ("other criteria", info["criteria"] != CRITERIA)) if true]


def report(args):
    parity = collections.Counter()
    builds = set()
    for label in dict.fromkeys(args.labels):
        info = json.loads((RESULTS / label / "session.json").read_text())
        builds.add(json.dumps([info["builds"], info["cold"]], sort_keys=True))
        why = invalid(info)
        print(f"== {label}: {'cold' if info['cold'] else 'warm'}{', INVALID: ' + ', '.join(why) if why else ''}")
        for w in W:
            path = RESULTS / label / f"{w.name}.json"
            if not path.exists():
                print(f"{w.name:28} not run")
                continue
            result = json.loads(path.read_text())
            if result["workload"] != list(w):
                print(f"{w.name:28} INVALID: the workload was another one")
                continue
            line = verdict(w.name, result)
            parity[w.name] += not why and line.split()[1] == "yes"
            print(line)
    if len(builds) > 1:
        print("the sessions have different builds or states of the cache: no parity can be claimed")
        return
    held = [w.name for w in W if parity[w.name] >= CRITERIA["sessions"]]
    print(f"parity in {CRITERIA['sessions']} sessions: {len(held)} of {len(W)} workloads")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--upstream", default=WORK / "upstream-install/bin")
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("repos")
    p = commands.add_parser("run")
    p.add_argument("--ori", required=True)
    for flag in "--cold", "--locks", "--dev", "--resume":
        p.add_argument(flag, action="store_true")
    p.add_argument("--runs", type=int)
    p.add_argument("label")
    p.add_argument("names", nargs="*")
    commands.add_parser("report").add_argument("labels", nargs="+")
    args = parser.parse_args()
    if args.command == "repos":
        build_repos(Path(args.upstream).resolve())
    else:
        {"run": run, "report": report}[args.command](args)


if __name__ == "__main__":
    main()
