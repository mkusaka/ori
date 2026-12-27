#!/usr/bin/env python3
"""ori and upstream at the two ends of a connection.

usage: run.py --build | --ori PREFIX --commit HASH
              [--upstream DIR] [--out DIR] [--jobs N] [--part PART]... [--lane LANE]...
              [--layout LAYOUT]... [--name NAME --ports BASE] [--report]

--build makes a release of what is checked out. PREFIX is an installed ori
(compat/install.sh), and HASH the commit it was built from. Every layout is a directory with
the programs of a pair:

  client  ori with the servers of upstream     both     ori alone
  server  upstream with the servers of ori     upstream upstream alone, as a control

The servers are upload-pack, receive-pack, upload-archive, http-backend and daemon,
with everything that they start. LAYOUT.used counts how often each side was
started in its role, so that a layout that tests nothing is noticed. A wrapper that is
started by itself fails at once; every run checks this, and all wrappers, first.

The parts:

  cases     cases/* with compat/diff/run.py: ssh, git://, file://, ext::, fd::,
            bundles, bundle-uri, HTTP with passwords, cookies and proxies; and
            conversations that end early or are damaged. All files are compared afterwards
  areas     the cases of compat/diff that use a transport, for client and server
  suite     scripts of upstream's suite, for client and server
  versions  scripts about negotiation, shallow and partial clones, push options and atomic pushes,
            with protocol versions 0 and 1 by default, for client and server
  gpg       the scripts that need GnuPG, gpgsm or ssh-keygen, with ori alone, in a short directory

Upstream's suite is compared test by test with upstream itself: the recorded run
in .work/runs/upstream, or one in the same way, kept in .work/wire/upstream-SHA256. All raw results are in OUT, by default
.work/wire/COMMIT-SHA256. What is complete there is not run again, so that an interrupted
run can go on; other programs get another directory. OUT/meta.json has the
commit and the hashes of the binaries, OUT/report.txt what differs. The
With --name, processes with separate parts, lanes or layouts can run beside each other in one OUT: each has
its own layouts-NAME, meta-NAME.json and report-NAME.txt, and needs its own --ports, which is added to the
number of a script. The versions and gpg parts of one lane belong in one process, as both layouts need
the same run of upstream. Without --name, --report then evaluates everything. The
status is 1 if something differs, is missing or a program panicked.
"""
import argparse, hashlib, json, os, re, shutil, signal, subprocess, sys, time
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
WORK = Path(os.environ.get("ORI_WORK", ROOT / ".work"))
sys.dont_write_bytecode = True
LANES = list(json.loads((ROOT / "compat/harness/lanes.json").read_text()))
SERVERS = ["upload-pack", "receive-pack", "upload-archive", "http-backend", "daemon"]
# Wrappers for servers that start each other.
MAX_DEPTH = 20
PARTS = ["cases", "areas", "suite", "versions", "gpg"]

AREAS = ["clone", "fetch", "ls_remote", "names", "pull", "push", "receive_pack", "remote", "remote_helpers", "transfer", "upload_pack"]
# Everything that talks to a server over ssh, HTTP, git://, ext:: or a file.
SUITE = """t0410 t0411 t0611 t5000 t5409 t5411 t5500 t5503 t5505 t5507 t5509 t5510 t5511 t5512 t5514 t5515 t5516 t5518 t5519 t5521
 t5525 t5526 t5527 t5528 t5530 t5531 t5532 t5533 t5535 t5536 t5537 t5538 t5539 t5540 t5541 t5542 t5543 t5544 t5545 t5546 t5547
 t5548 t5549 t5550 t5551 t5552 t5554 t5555 t5557 t5558 t5559 t5560 t5561 t5562 t5563 t5564 t5567 t5570 t5581 t5583 t5584 t5601
 t5602 t5603 t5605 t5606 t5607 t5611 t5614 t5616 t5617 t5619 t5620 t5700 t5701 t5702 t5703 t5704 t5705 t5710 t5730 t5731
 t5732 t5750 t5801 t5802 t5810 t5811 t5812 t5813 t5814 t5815 t6020""".split()
VERSIONS = {
    "t5500": "negotiation, shallow", "t5552": "skipping negotiator", "t5554": "null negotiator", "t5510": "fetch",
    "t5537": "shallow fetch", "t5538": "shallow push", "t5539": "shallow over HTTP", "t5616": "partial clone",
    "t0410": "partial clone", "t5545": "push options", "t5543": "atomic push", "t5516": "push", "t5541": "push over HTTP",
    "t5551": "fetch over HTTP", "t5570": "git://", "t5601": "clone, ssh",
}


def sha256(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def git(*args):
    """About the checkout; nothing where there is no git, as in the container of compat/linux."""
    if not shutil.which("git"):
        return ""
    return subprocess.run(["git", "-C", str(ROOT), *args], capture_output=True, text=True).stdout.strip()


def build():
    """Builds and installs what is checked out; returns the prefix and the commit."""
    if git("status", "--porcelain", "--", ":!compat", ":!docs"):
        sys.exit("--build: there are changes that are not committed")
    commit = git("rev-parse", "HEAD")
    prefix = WORK / "wire" / f"build-{commit[:12]}"
    if not (prefix / "done").exists():
        target = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target"))
        subprocess.run(["cargo", "+stable", "build", "--release", "-j3"], cwd=ROOT, check=True)
        subprocess.run([ROOT / "compat/install.sh", target / "release", prefix], check=True)
        (prefix / "done").touch()
    return prefix, commit


def script(path, text):
    """In bash also where sh is another one: dash does not pass on variables whose names are not valid in a shell, which
    a case of compat/diff has."""
    path.unlink(missing_ok=True)
    path.write_text("#!/bin/bash\n" + text)
    path.chmod(0o755)


def guard(name, used):
    """Shell code for a wrapper: ends it if it was started by itself, with the same arguments in the
    same directory, or by too many others. A server may well start another one, for example in a hook."""
    return f"""set_passed() {{
	c=$1; shift; k="$c $PWD $*|" n=$((${{WIRE_DEPTH-0}} + 1))
	case "$n:${{WIRE_PASSED-|}}" in
	*"|$k"*|{MAX_DEPTH}:*)
		echo "loop $c" >>"{used}"
		echo "compat/wire: the wrapper {name} for $c was started by itself (depth $n); its server side must not lead back to it" >&2
		exit 125 ;;
	esac
	export WIRE_PASSED="${{WIRE_PASSED-|}}$k" WIRE_DEPTH=$n
	echo "server $c" >>"{used}"
}}
"""


def dispatcher(server, other, used):
    """A program `git` that starts `server` for the servers, else `other`."""
    return guard("git", used) + f"""c= skip=
for a; do
	if test -n "$skip"; then skip=; continue; fi
	case $a in
	-C|-c|--git-dir|--work-tree|--namespace|--shallow-file|--attr-source|--config-env) skip=1 ;;
	-*) ;;
	*) c=$a; break ;;
	esac
done
case $c in
{"|".join(SERVERS)}) set_passed "$c" "$@"; {server} "$@" ;;
esac
echo "client $c" >>"{used}"
{other} "$@"
"""


def make_layout(name, top, ori, up):
    """Returns the directory; its bin and bin-v0, bin-v1 have the programs."""
    d = top / name
    shutil.rmtree(d, ignore_errors=True)
    for sub in "bin", "exec":
        (d / sub).mkdir(parents=True)
    used, real = top / f"{name}.used", d / "ori"
    used.touch()
    # The wrappers go to the exec path of the client, so the servers need a copy without them: a program that is
    # not a builtin (daemon, http-backend) is started from the exec path, and would be the wrapper again.
    for copy in real, d / "ori-server":
        subprocess.run(["cp", "-Rpc" if sys.platform == "darwin" else "-a", str(ori), str(copy)], check=True)
        # An install may be protected against changes; the wrappers only go to the copy.
        subprocess.run(["chmod", "-R", "u+w", str(copy)], check=True)
    upstream = f'exec "{up}/bin-wrappers/git"'
    # The client's environment must not reach the servers of the other side.
    own = f'unset GIT_EXEC_PATH; exec "{d}/ori-server/bin/git"'
    ori_client = name in ("client", "both")
    ori_server = name in ("server", "both")
    core = real / "libexec/git-core"
    if ori_client:
        client = f'exec "{real}/bin/git"'
        exec_dir = core
        for program in (real / "bin").iterdir():
            if program.name != "git":
                shutil.copy2(program, d / "bin" / program.name)
    else:
        client = f'export GIT_EXEC_PATH="{d}/exec" GIT_TEMPLATE_DIR="${{GIT_TEMPLATE_DIR-{up}/templates/blt}}"; exec "{up}/git"'
        exec_dir = d / "exec"
        for file in up.iterdir():
            if re.match(r"git(-|$)", file.name) and file.is_file() and (os.access(file, os.X_OK) or file.name.startswith("git-sh-")):
                (exec_dir / file.name).symlink_to(file)
    server = own if ori_server else upstream
    text = dispatcher(server, client, used)
    script(d / "bin/git", text)
    script(exec_dir / "git", text)
    for c in SERVERS:
        one = guard(f"git-{c}", used) + f'set_passed {c} "$@"; {server} {c} "$@"\n'
        script(exec_dir / f"git-{c}", one)
        script(d / f"bin/git-{c}", one)
    # For the cases, which prepare what is served in the role of the server.
    script(d / "bin/srv-git", guard("srv-git", used) + f'set_passed "$@"; {server} "$@"\n')
    for version in 0, 1:
        shutil.copytree(d / "bin", d / f"bin-v{version}")
        script(d / f"bin-v{version}/git", f"export GIT_TEST_PROTOCOL_VERSION=${{GIT_TEST_PROTOCOL_VERSION-{version}}}\n" + text)
    return d


def check_wrappers(d, used):
    """Starts every server through every wrapper of a layout: none may lead back to a wrapper. And as
    a control, a wrapper that does must be stopped by the guard."""
    exec_dir = d / ("ori/libexec/git-core" if d.name in ("client", "both") else "exec")
    def start(*command):
        # In a process group of its own, which ends as a whole.
        p = subprocess.Popen([*map(str, command)], stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, start_new_session=True)
        try:
            p.wait(60)
            return p.returncode, p.stdout.read().decode(errors="replace")
        except subprocess.TimeoutExpired:
            os.killpg(p.pid, signal.SIGKILL)
            return "timeout", ""
    for c in SERVERS:
        before = used.read_text().count(f"server {c}\n")
        ways = [[d / "bin/git", c], [d / "bin/srv-git", c], [d / f"bin/git-{c}"], [exec_dir / "git", c], [exec_dir / f"git-{c}"]]
        for way in ways:
            status, output = start(*way, "-h")
            if status in ("timeout", 125) or "compat/wire:" in output:
                sys.exit(f"layout {d.name}: {way}: {status}: {output}")
        if used.read_text().count(f"server {c}\n") != before + len(ways):
            sys.exit(f"layout {d.name}: {c} passes more than one wrapper")
    control, log = d / "control", d / "control.used"
    log.touch()
    script(control, guard("control", log) + f'set_passed daemon "$@"; "{control}" "$@"\n')
    status, output = start(control, "--inetd")
    if status != 125 or "was started by itself (depth 2)" not in output or log.read_text() != "server daemon\nloop daemon\n":
        sys.exit(f"the guard of the wrappers does not work: {status}: {output}")


def load(path):
    try:
        return {r["script"]: r for r in map(json.loads, open(path / "results.jsonl"))}
    except OSError:
        return None


def short_directory():
    """A new directory with a short name: with a process ID of five digits in it, the socket of gpg-agent in the test
    with the longest name did not fit, and upstream and ori both skipped the tests of signatures."""
    for n in range(1000):
        try:
            os.mkdir(f"/tmp/w{n}")
            return f"/tmp/w{n}"
        except FileExistsError:
            pass
    sys.exit("no free directory /tmp/w0 to /tmp/w999")


class Run:
    def __init__(self, args):
        self.args, self.problems, self.lines = args, 0, []
        self.up, ori = args.upstream.resolve(), args.ori.resolve()
        self.binaries = {"ori": sha256(ori / "bin/git"), "upstream": sha256(self.up / "git")}
        self.commit = args.commit
        self.out = (args.out or WORK / "wire" / f"{self.commit[:12]}-{self.binaries['ori'][:8]}").absolute()
        self.reference = WORK / "wire" / f"upstream-{self.binaries['upstream'][:12]}"
        self.out.mkdir(parents=True, exist_ok=True)
        meta = {"ori commit": self.commit, "ori": str(ori), "sha256": self.binaries, "tests": git("rev-parse", "HEAD"),
                "tests changed": bool(git("status", "--porcelain", "--", "compat")), "system": " ".join(v for n, v in enumerate(os.uname()) if n != 1)}
        self.suffix = f"-{args.name}" if args.name else ""
        for file in self.out.glob("meta*.json"):
            if json.loads(file.read_text())["sha256"] != self.binaries:
                sys.exit(f"{file} is about other binaries")
        file = self.out / f"meta{self.suffix}.json"
        if not args.report:
            file.write_text(json.dumps(meta, indent=1) + "\n")
        self.meta = meta
        self.layouts = {}
        if not args.report:
            for name in "client", "server", "both", "upstream":
                self.layouts[name] = make_layout(name, self.out / f"layouts{self.suffix}", ori, self.up)
                version = subprocess.run([self.layouts[name] / "bin/git", "version"], capture_output=True, text=True).stdout
                if not version.startswith("git version 2.98.0"):
                    sys.exit(f"layout {name}: {version!r}")
                check_wrappers(self.layouts[name], self.out / f"layouts{self.suffix}" / f"{name}.used")

    def say(self, text):
        print(text, flush=True)
        self.lines.append(text)

    def problem(self, text):
        self.problems += 1
        self.say(text)

    def execute(self, command, log):
        print(time.strftime("%T"), log.relative_to(WORK), flush=True)
        log.parent.mkdir(parents=True, exist_ok=True)
        with open(log, "a") as file:
            return subprocess.run(command, stdout=file, stderr=subprocess.STDOUT, env={**os.environ, "ORI_WORK": str(WORK)}).returncode

    # --- compat/diff

    def cases(self, title, layout, directory, names):
        out = self.out / title / layout
        done = out / "done"
        if not self.args.report and not done.exists():
            command = [sys.executable, ROOT / "compat/diff/run.py", "--upstream", self.up, "--ori", self.layouts[layout],
                       "--jobs", str(self.args.jobs), "--again", "10", "--dir", directory, "--results", out, "-v", *names]
            if self.execute(command, out.with_suffix(".log")) in (0, 1) and re.search(r"\n?\d+ cases: .*\n?\Z", out.with_suffix(".log").read_text()):
                done.touch()
        if not done.exists():
            return self.problem(f"{title} {layout}: not complete, see {out}.log")
        lines = {(name, line) for name in names for line in (directory / name).read_text().splitlines()}
        records = [r for r in map(json.loads, open(out / "results.jsonl")) if (r["case"], r["line"]) in lines]
        differ = [r for r in records if r["result"] == "unexpected"]
        varies = [r for r in differ if re.search(r"itself in [1-9]", " ".join(r["report"]))]
        # All classes of compat/diff, so that none is taken for another: only "equal" is equal.
        counts = {}
        for r in records:
            counts[r["result"]] = counts.get(r["result"], 0) + 1
        self.say(f"{title} {layout}: {len(records)} cases: {json.dumps(counts, sort_keys=True)}, of the unexpected {len(varies)} where upstream alone varies")
        for r in records:
            if r["result"].startswith("not run"):
                self.problem(f"  {r['result']} {r['case']} {r['variant']}: {r['line']}\n" + "\n".join(r["report"]))
            elif r["result"] not in ("equal", "known", "unexpected"):
                self.say(f"  {r['result']}: {r['case']} {r['variant']}: {r['line']}")
        for r in differ:
            self.problem(f"  {'varies ' if r in varies else 'DIFFERS'} {r['case']} {r['variant']}: {r['line']}\n" + "\n".join(r["report"]))

    # --- upstream's suite

    def harness(self, out, lane, directory, tests, ports, impl="ori", tmp=None):
        if (out / lane / "results.jsonl").exists() or self.args.report:
            return
        label = os.path.relpath(out, WORK / "runs")
        command = [sys.executable, ROOT / "compat/harness/run.py", "--impl", impl, "--label", label, "--lane", lane, "--jobs", str(self.args.jobs),
                   "--ports", str(ports), "--timeout", "3600", "-v", *(["--ori-dir", directory] if directory else []),
                   *(["--tmp", tmp] if tmp else []), *(f"{t}-" if "-" not in t else t for t in tests)]
        self.execute(command, out / f"{lane}.log")

    def suite(self, title, layouts, lane, directory, tests, ports, tmp=None):
        """`directory`: bin or bin-v0 or bin-v1 of the layouts."""
        reference = self.reference / title
        recorded = WORK / "runs/upstream" / lane
        try:
            same = json.loads((recorded / "meta.json").read_text())["binary_sha256"] == self.binaries["upstream"]
        except OSError:
            same = False
        if title == "suite" and same:
            reference = recorded.parent
        else:
            self.harness(reference, lane, self.layouts and self.layouts["upstream"] / directory, tests, ports, tmp=tmp)
        theirs = load(reference / lane)
        for layout in layouts:
            out = self.out / title / layout
            self.harness(out, lane, self.layouts and self.layouts[layout] / directory, tests, ports, tmp=tmp)
            ours = load(out / lane)
            # The reference may have all scripts.
            self.compare(f"{title} {layout} {lane}", ours,
                         theirs and {n: r for n, r in theirs.items() if any(n.startswith(t) for t in tests)}, out / lane)

    def compare(self, title, ours, theirs, out):
        if not ours or not theirs:
            return self.problem(f"{title}: no results")
        counts, differ = {}, []
        for name in sorted(theirs.keys() | ours.keys()):
            a, b = ours.get(name), theirs.get(name)
            if not a or not b:
                differ.append(f"  {name}: only one side has it")
                continue
            for r, side in (a, "ori"), (b, "upstream"):
                if r["timeout"] or r["bail"]:
                    differ.append(f"  {name}: {side}: timeout or bail-out")
            if a["skip_all"] != b["skip_all"]:
                differ.append(f"  {name}: skipped: {a['skip_all']!r}, upstream {b['skip_all']!r}")
            x, y = ({t["n"]: t for t in r["tests"]} for r in (a, b))
            for n in sorted(x.keys() | y.keys()):
                p, q = (s.get(n, {}).get("status", "missing") for s in (x, y))
                counts[p] = counts.get(p, 0) + 1
                if p != q:
                    differ.append(f"  {name}.{n} {(x.get(n) or y[n])['title']}: {p}, upstream {q}")
        for file in sorted((out / "tap").iterdir()):
            text = file.read_text(errors="replace")
            for m in re.finditer(r"^.*(?:panicked at|##unported).*$", text, re.M):
                differ.append(f"  {file.name}: {m[0][:300]}")
        self.say(f"{title}: {len(ours)} scripts, {sum(counts.values())} tests {json.dumps(counts, sort_keys=True)}, {len(differ)} differences")
        for text in differ:
            self.problem(text)

    def run(self):
        a = self.args
        wanted = lambda part: not a.part or part in a.part
        lanes = a.lane or LANES
        chosen = lambda *layouts: [l for l in layouts if not a.layout or l in a.layout]
        if wanted("cases"):
            for layout in chosen("client", "server"):
                self.cases("cases", layout, HERE / "cases", ["transports", "faults", "http_faults"])
                if (more := WORK / "withheld/compat/wire/cases").is_dir():
                    self.cases("cases-local", layout, more, sorted(p.name for p in more.iterdir() if "." not in p.name))
            for layout in chosen("both"):
                self.cases("cases", layout, HERE / "cases", ["transports"])
        if wanted("areas"):
            for layout in chosen("client", "server"):
                self.cases("areas", layout, ROOT / "compat/diff/cases", AREAS)
        for i, lane in enumerate(LANES):
            if lane not in lanes:
                continue
            if wanted("suite"):
                self.suite("suite", chosen("client", "server"), lane, "bin", SUITE, a.ports)
            if wanted("versions"):
                for version in 0, 1:
                    self.suite(f"version{version}", chosen("client", "server"), lane, f"bin-v{version}", list(VERSIONS), a.ports)
            if wanted("gpg") and chosen("both"):
                tests = [p.name for p in sorted((self.up / "t").glob("t[0-9]*.sh")) if re.search("GPG|lib-gpg", p.read_text(errors="replace"))]
                # The socket of gpg-agent needs a short path.
                tmp = short_directory()
                self.suite("gpg", ["both"], lane, "bin", tests, a.ports - 10000, tmp=tmp)
                shutil.rmtree(tmp, ignore_errors=True)
        for name in "client", "server", "both":
            counts, loops = {}, 0
            files = self.out.glob(f"layouts*/{name}.used") if a.report else [self.out / f"layouts{self.suffix}" / f"{name}.used"]
            for line in (line for used in files for line in open(used, errors="replace")):
                word = line.split()
                loops += word[:1] == ["loop"]
                if len(word) == 2 and (word[0] == "client" or word[1] in SERVERS):
                    key = word[0] if word[0] == "client" else word[1]
                    counts[key] = counts.get(key, 0) + 1
            self.say(f"started in layout {name}: {json.dumps(counts, sort_keys=True)}")
            if loops:
                self.problem(f"  {loops} times a wrapper was started by itself")
        head = [json.dumps(self.meta, indent=1), ""]
        (self.out / f"report{self.suffix}.txt").write_text("\n".join(head + self.lines) + "\n")
        print(f"{self.problems} problems; {self.out}/report{self.suffix}.txt")
        return self.problems != 0


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--build", action="store_true")
    ap.add_argument("--ori", type=Path)
    ap.add_argument("--upstream", type=Path, default=WORK / "upstream")
    ap.add_argument("--commit", help="from which PREFIX was built")
    ap.add_argument("--out", type=Path)
    ap.add_argument("--jobs", type=int, default=3)
    ap.add_argument("--part", action="append", choices=PARTS)
    ap.add_argument("--lane", action="append", choices=LANES)
    ap.add_argument("--layout", action="append", choices=["client", "server", "both"])
    ap.add_argument("--name", help="for a process beside others in OUT")
    ap.add_argument("--ports", type=int, default=50000, help="added to the number of a script, 10000 less for gpg")
    ap.add_argument("--report", action="store_true", help="only evaluate what is there")
    args = ap.parse_args()
    if args.build:
        args.ori, args.commit = build()
    if not args.ori or not args.commit:
        ap.error("--build, or --ori and --commit are needed")
    sys.exit(Run(args).run())


if __name__ == "__main__":
    main()
