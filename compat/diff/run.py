#!/usr/bin/env python3
"""Compares upstream Git and ori, one shell snippet at a time.

usage: run.py [--upstream DIR] [--ori DIR] [--jobs N] [-v] [cases...]

Every line of cases/<name> is run by sh in a new directory prepared by
cases/<name>.setup, once with each implementation as `git`; upstream runs the
setup, and every run gets a copy of the result at the same path. A setup can
include others by `. "$CASES/<name>.setup"`. Exit status, standard output,
standard error and all files below the directory must be equal. Lines that start with `known:` have a
difference listed in docs/known-differences.md: they must keep differing.

If there is a file cases/<name>.env, all of this is repeated for each of its
lines, with the variables that the line assigns.
"""
import argparse, concurrent.futures as cf, os, re, shutil, stat, subprocess, sys, tempfile, threading
from pathlib import Path

HERE = Path(__file__).resolve().parent
WORK = Path(os.environ.get("ORI_WORK", HERE.parents[1] / ".work"))
# The same dates everywhere: objects and reflogs must be identical.
ENV = {
    "LC_ALL": "C", "TZ": "UTC", "GIT_CONFIG_NOSYSTEM": "1", "GIT_PAGER": "cat", "EDITOR": ":",
    "GIT_AUTHOR_NAME": "A U Thor", "GIT_AUTHOR_EMAIL": "author@example.com",
    "GIT_AUTHOR_DATE": "1112911993 -0700",
    "GIT_COMMITTER_NAME": "C O Mitter", "GIT_COMMITTER_EMAIL": "committer@example.com",
    "GIT_COMMITTER_DATE": "1112911993 -0700",
}


# Tables of reftable get random names.
TABLE = re.compile(rb"(-0x[0-9a-f]{12}-)[0-9a-f]{8}(\.(?:ref|log))")


def tree(root):
    found = {}
    for base, dirs, files in os.walk(root):
        for name in dirs + files:
            path = Path(base, name)
            mode = path.lstat().st_mode
            key = os.fsdecode(TABLE.sub(rb"\1X\2", os.fsencode(path.relative_to(root))))
            if stat.S_ISLNK(mode):
                found[key] = b"link " + os.fsencode(os.readlink(path))
            elif stat.S_ISREG(mode):
                # The index records inode numbers and times.
                data = path.read_bytes() if path.name != "index" else b"index"
                found[key] = b"%o\n" % stat.S_IMODE(mode) + TABLE.sub(rb"\1X\2", data)
            else:
                found[key] = b"%o" % mode
    return found


def shell(first, script, root, variables):
    path = f"{first}:/usr/bin:/bin:/usr/sbin:/sbin"
    env = {**ENV, **variables, "HOME": str(root / "home"), "PATH": path, "CASES": str(HERE / "cases")}
    return subprocess.run(["/bin/sh", "-c", script], cwd=root / "repo", env=env,
                          stdin=subprocess.DEVNULL, capture_output=True, timeout=120)


def prepare(upstream, setup, variables, root):
    """Runs the setup in `root`, which is part of the output of some commands,
    and moves the result away."""
    (root / "home").mkdir(parents=True)
    (root / "repo").mkdir()
    prepared = shell(upstream, setup, root, variables)
    if prepared.returncode:
        sys.exit(f"setup failed: {prepared.stderr.decode()}")
    root.rename(root.with_name("prepared"))


def run(bin_dir, line, variables, root):
    subprocess.run(["cp", "-Rp", root.with_name("prepared"), root], check=True)
    done = shell(bin_dir, line, root, variables)
    result = {"status": done.returncode, "stdout": done.stdout, "stderr": done.stderr, "files": tree(root)}
    subprocess.run(["chmod", "-R", "u+rwX", root], stderr=subprocess.DEVNULL)
    shutil.rmtree(root)
    return result


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--upstream", default=WORK / "upstream", type=Path, help="build directory")
    ap.add_argument("--ori", default=WORK / "ori-install", type=Path)
    ap.add_argument("--jobs", type=int, default=6)
    ap.add_argument("-v", action="store_true", help="show the values that differ")
    ap.add_argument("cases", nargs="*")
    args = ap.parse_args()
    # The cases run elsewhere: with relative directories PATH would select the system's Git.
    args.upstream, args.ori = args.upstream.absolute(), args.ori.absolute()
    upstream_bin, ori_bin = args.upstream / "bin-wrappers", args.ori / "bin"
    # Without this check a missing build would silently select the system's Git.
    for path in (upstream_bin, ori_bin):
        version = subprocess.run([path / "git", "version"], capture_output=True, text=True).stdout
        if not version.startswith("git version 2.98.0"):
            sys.exit(f"{path}/git is not a build of 2.98.0: {version!r}")
    names = args.cases or sorted(p.name for p in (HERE / "cases").iterdir() if not p.suffix)
    jobs = []
    for name in names:
        setup = HERE / "cases" / f"{name}.setup"
        setup = setup.read_text() if setup.exists() else ""
        variants = HERE / "cases" / f"{name}.env"
        variants = variants.read_text().splitlines() if variants.exists() else [""]
        lines = (HERE / "cases" / name).read_text().splitlines()
        jobs += [(name, setup, line, variant) for variant in variants for line in lines
                 if line and not line.startswith("#")]

    def normalize(value, prefix):
        return value.replace(os.fsencode(prefix), b"<prefix>") if isinstance(value, bytes) else value

    def compare(job):
        name, setup, line, variant = job
        variables = dict(word.split("=", 1) for word in variant.split())
        script = line.removeprefix("known:")
        # Every thread prepares each area once.
        areas = thread.__dict__.setdefault("areas", {})
        root = areas.get((name, variant))
        if root is None:
            root = areas[name, variant] = Path(tempfile.mkdtemp(dir=scratch)) / "w"
            prepare(upstream_bin, setup, variables, root)
        up, ori = (run(p, script, variables, root) for p in (upstream_bin, ori_bin))
        report = []
        for key in ("status", "stdout", "stderr"):
            a, b = normalize(up[key], WORK / "upstream-install"), normalize(ori[key], args.ori)
            if a != b:
                report.append(f"  {key}:\n    - {a!r:.1500}\n    + {b!r:.1500}")
        for path in sorted(up["files"].keys() | ori["files"].keys()):
            a, b = up["files"].get(path), ori["files"].get(path)
            if a != b:
                report.append(f"  file {path}:\n    - {a!r:.600}\n    + {b!r:.600}")
        return " ".join([name, *variant.split()]), line, report

    differ = known = 0
    thread = threading.local()
    with tempfile.TemporaryDirectory(prefix="ori-diff-") as scratch, cf.ThreadPoolExecutor(args.jobs) as pool:
        scratch = Path(scratch).resolve()
        for name, line, report in pool.map(compare, jobs):
            expected = line.startswith("known:")
            if expected and report:
                known += 1
            elif expected or report:
                differ += 1
                print(f"{name}: {line}", *(report if args.v else []), sep="\n")
                if expected:
                    print("  listed as a known difference, but equal")
    print(f"{len(jobs)} cases: {len(jobs) - differ - known} equal, {known} known differences, {differ} unexpected")
    sys.exit(differ != 0)


main()
