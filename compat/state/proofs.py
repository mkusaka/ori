#!/usr/bin/env python3
"""Shows that upstream alone gives both results of differences that run.py found, but that
no pair of its runs of upstream had. differences.tsv refers to them.

usage: proofs.py [--git PROGRAM] [--times N] [PROOF...]

PROGRAM is upstream's installed git; --git can be ori, to see that it does the same.
"""
import argparse, collections, os, re, subprocess, sys, tempfile, time
from pathlib import Path

WORK = Path(os.environ.get("ORI_WORK", Path(__file__).resolve().parents[2] / ".work"))
HELPERS = WORK / "upstream/t/helper"


class Trash:
    def __init__(self, git):
        self.directory = tempfile.TemporaryDirectory()
        self.path = Path(self.directory.name).resolve()
        self.env = {"PATH": f"{git.parent}:/usr/bin:/bin:{HELPERS}", "HOME": str(self.path), "GIT_CONFIG_NOSYSTEM": "1",
                    "GIT_AUTHOR_NAME": "A", "GIT_AUTHOR_EMAIL": "a@example.com", "GIT_COMMITTER_NAME": "C",
                    "GIT_COMMITTER_EMAIL": "c@example.com", "LC_ALL": "C"}

    def sh(self, script, ok=(0,)):
        p = subprocess.run(["sh", "-c", script], cwd=self.path, env=self.env, capture_output=True, text=True)
        if p.returncode not in ok:
            sys.exit(f"{script}: {p.returncode}\n{p.stderr}")
        return p.stdout

    def size(self, name):
        return int(re.search(r"size: (\d+)", self.sh(f"git ls-files --debug {name}"))[1])


def big(git, _):
    """t0021, index entry `big`: only the second of the index that git add wrote counts."""
    for name, change in [
        ("index and file in the same second, index later", lambda s, ns: (s, 900_000_000)),
        ("index and file in the same second, index earlier", lambda s, ns: (s, 0)),
        ("index in the next second", lambda s, ns: (s + 1, 0)),
    ]:
        t = Trash(git)
        t.sh("git init -q; test-tool genrandom foo 131073 >big; echo 'big filter=epipe' >.gitattributes; "
             "git config filter.epipe.clean 'echo xyzzy'")
        # In the middle of a second, so that there is a time before and after it.
        s = int(time.time()) - 5
        os.utime(t.path / "big", ns=(s * 10 ** 9 + 5 * 10 ** 8,) * 2)
        t.sh("git add big")
        second, ns = change(s, 5 * 10 ** 8)
        os.utime(t.path / ".git/index", ns=(second * 10 ** 9 + ns,) * 2)
        t.sh("git config --unset filter.epipe.clean; echo x >x; git add x")
        print(f"  {name}: size {t.size('big')}")


def rewritten(git, _):
    """t0021, index entry `test.t` and one more start of rot13.sh in the next git add: a file that
    is written again in the second of its checkout or later."""
    for name, pause in ("in the same second", 0), ("one second later", 1):
        for _ in range(100):
            t = Trash(git)
            t.sh("""git init -q; echo '*.t filter=rot13' >.gitattributes
                printf '#!/bin/sh\\necho x >>"$HOME/started"\\ntr a-zA-Z n-za-mN-ZA-M\\n' >rot13.sh; chmod +x rot13.sh
                git config filter.rot13.smudge ./rot13.sh; git config filter.rot13.clean ./rot13.sh
                echo abc >test.t; cp test.t test.o; git add test.t""")
            time.sleep(1 - time.time() % 1)
            t.sh(f"rm test.t; git checkout -- test.t; sleep {pause}; ./rot13.sh <test.o >test.t; rm started; echo x >x")
            times = [(t.path / f).stat().st_mtime for f in (".git/index", "test.t")]
            if (int(times[0]) == int(times[1])) == (not pause):
                break
        else:
            sys.exit("the machine is too slow for one second")
        t.sh("git add x")
        started = t.path / "started"
        print(f"  {name}: size {t.size('test.t')}, rot13.sh started {len(started.read_text().split()) if started.exists() else 0} times")


def orders(git, times):
    """t0411.7, the order of the lines of err: two processes write to it."""
    t = Trash(git)
    t.sh("""git init -q tmp; (cd tmp; echo a >a.t; git add a.t; git commit -q -m a; git config uploadpack.allowfilter 1)
        git clone -q --filter=blob:none --no-local --no-checkout tmp evil; rm -rf tmp
        printf '#!/bin/sh\\necho >&2 "fake-upload-pack running"\\nexit 1\\n' >fake-upload-pack; chmod +x fake-upload-pack
        git -C evil config remote.origin.uploadpack "$PWD/fake-upload-pack"; : >evil/.git/shallow""")
    found = collections.Counter()
    for _ in range(times):
        t.sh("rm -rf lazy-ok; GIT_TEST_PACK_PATH_WALK=0 GIT_NO_LAZY_FETCH=0 git clone evil lazy-ok 2>err", ok=(128,))
        found[(t.path / "err").read_text().replace(str(t.path), "<trash>")] += 1
    for text, n in found.most_common():
        print(f"  {n} times:\n" + "".join(f"    {line}\n" for line in text.splitlines()), end="")


def split(git, _):
    """t1701, the replaced entries of the split index: the test needs three commands in one second."""
    for name, first, second in [
        ("tests 12 to 16", "git update-index --add racy-file", "git update-index --split-index --add other-file"),
        ("tests 22 to 26", "git update-index --split-index --add racy-file", "git update-index --add other-file"),
    ]:
        for pause in 0, 1:
            for _ in range(100):
                t = Trash(git)
                t.sh("git init -q; git config splitIndex.maxPercentChange 100; echo x >other-file; test-tool chmtime =-20 other-file")
                time.sleep(1 - time.time() % 1)
                t.sh(f"echo 'cached content' >racy-file; sleep {pause}; {first}")
                index = (t.path / ".git/index").stat().st_mtime
                t.sh("cp -p racy-file before; echo 'dirty worktree' >racy-file")
                times = [int(x) for x in ((t.path / "before").stat().st_mtime, index, (t.path / "racy-file").stat().st_mtime)]
                if pause and times[0] < times[1] or times[0] == times[2]:
                    break
            else:
                sys.exit("the machine is too slow for one second")
            t.sh(f"sleep 1; {second}")
            shown = [line for line in t.sh("test-tool dump-split-index .git/index").splitlines() if not line.startswith(("own", "base"))]
            print(f"  {name}, {'a new second after the first command' if pause else 'one second'}: {shown}")


PROOFS = {f.__name__: f for f in (big, rewritten, orders, split)}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--git", type=Path, default=WORK / "upstream-install/bin/git")
    ap.add_argument("--times", type=int, default=200)
    ap.add_argument("proofs", nargs="*", choices=[[], *PROOFS])
    a = ap.parse_args()
    for name in a.proofs or PROOFS:
        print(f"{name}: {PROOFS[name].__doc__}")
        PROOFS[name](a.git, a.times)


if __name__ == "__main__":
    main()
