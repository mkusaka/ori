#!/usr/bin/env python3
"""Compares upstream Git and ori, one shell snippet at a time.

usage: run.py [--upstream DIR] [--ori DIR] [--jobs N] [-v] [cases...]

Every line of cases/<name> is run by sh in a new directory prepared by
cases/<name>.setup, once with each implementation as `git`; upstream runs the
setup, which can include others by `. "$CASES/<name>.setup"`. Exit status,
standard output, standard error and all files below the directory must be equal. Lines that start with `known:` have a
difference listed in docs/known-differences.md: they must keep differing.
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


class Worker(threading.local):
    """The directories of a thread. A setup runs once in each; every run gets a copy of the result."""

    def __init__(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="ori-diff-")
        self.base = Path(self.tmp.name).resolve()
        self.prepared = {}

    def run(self, bin_dir, upstream, setup, line):
        # All runs use the same path, because it may be part of the output or
        # of what the setup wrote.
        root = self.base / "w"
        env = {**ENV, "HOME": str(root / "home"), "CASES": str(HERE / "cases")}

        def sh(first, script):
            path = f"{first}:/usr/bin:/bin:/usr/sbin:/sbin"
            return subprocess.run(["/bin/sh", "-c", script], cwd=root / "repo", env={**env, "PATH": path},
                                  stdin=subprocess.DEVNULL, capture_output=True, timeout=300)

        def clear():
            if root.exists():
                # Cases may remove permissions.
                subprocess.run(["chmod", "-R", "u+rwx", root], check=True)
                shutil.rmtree(root)

        clear()
        if setup not in self.prepared:
            (root / "home").mkdir(parents=True)
            (root / "repo").mkdir()
            prepared = sh(upstream, setup)
            if prepared.returncode:
                sys.exit(f"setup failed: {prepared.stderr.decode()}")
            self.prepared[setup] = root.rename(self.base / str(len(self.prepared)))
        subprocess.run(["cp", "-Rp", self.prepared[setup], root], check=True)
        done = sh(bin_dir, line)
        return {"status": done.returncode, "stdout": done.stdout, "stderr": done.stderr, "files": tree(root)}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--upstream", default=WORK / "upstream", type=Path, help="build directory")
    ap.add_argument("--ori", default=WORK / "ori-install", type=Path)
    ap.add_argument("--jobs", type=int, default=6)
    ap.add_argument("-v", action="store_true", help="show the values that differ")
    ap.add_argument("cases", nargs="*")
    args = ap.parse_args()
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
        for line in (HERE / "cases" / name).read_text().splitlines():
            if line and not line.startswith("#"):
                jobs.append((name, setup, line))

    def normalize(value, prefix):
        return value.replace(os.fsencode(prefix), b"<prefix>") if isinstance(value, bytes) else value

    def compare(job):
        name, setup, line = job
        script = line.removeprefix("known:")
        up, ori = (worker.run(p, upstream_bin, setup, script) for p in (upstream_bin, ori_bin))
        report = []
        for key in ("status", "stdout", "stderr"):
            a, b = normalize(up[key], WORK / "upstream-install"), normalize(ori[key], args.ori)
            if a != b:
                report.append(f"  {key}:\n    - {a!r:.1500}\n    + {b!r:.1500}")
        for path in sorted(up["files"].keys() | ori["files"].keys()):
            a, b = up["files"].get(path), ori["files"].get(path)
            if a != b:
                report.append(f"  file {path}:\n    - {a!r:.600}\n    + {b!r:.600}")
        return name, line, report

    worker = Worker()
    differ = known = 0
    with cf.ThreadPoolExecutor(args.jobs) as pool:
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
