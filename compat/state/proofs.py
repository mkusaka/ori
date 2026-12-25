#!/usr/bin/env python3
"""Shows that upstream alone gives both results of differences that run.py found, but that
no pair of its runs of upstream had. differences.tsv refers to them.

usage: proofs.py [--git PROGRAM] [--times N] [PROOF...]

PROGRAM is upstream's installed git; --git can be ori, to see that it does the same.
"""
import argparse, collections, hashlib, os, re, shutil, struct, subprocess, sys, tempfile, time, zlib
from pathlib import Path

import snapshot

WORK = Path(os.environ.get("ORI_WORK", Path(__file__).resolve().parents[2] / ".work"))
HELPERS = WORK / "upstream/t/helper"


class Trash:
    def __init__(self, git):
        self.directory = tempfile.TemporaryDirectory()
        self.path = Path(self.directory.name).resolve()
        self.env = {"PATH": f"{git.parent}:/usr/bin:/bin:{HELPERS}", "HOME": str(self.path), "GIT_CONFIG_NOSYSTEM": "1",
                    "GIT_EXEC_PATH": str(git.parents[1] / "libexec/git-core"),  # a copy has the path of the original in it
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
    """t0021, index entries `big`, `30MB` and `empty-in-repo`: only the second of the index that git add wrote counts."""
    for file, size, make, clean in [
        ("big", 131073, "test-tool genrandom foo 131073", "echo xyzzy"),
        ("30MB", 31457310, "for i in $(seq 30); do printf '%1048576d\\n' $i; done", "cat >/dev/null"),
        ("empty-in-repo", 18, "echo dead data walking", "cat >/dev/null"),
    ]:
        for name, change in [
            ("index and file in the same second, index later", lambda s, ns: (s, 900_000_000)),
            ("index and file in the same second, index earlier", lambda s, ns: (s, 0)),
            ("index in the next second", lambda s, ns: (s + 1, 0)),
        ]:
            t = Trash(git)
            t.sh(f"git init -q; ({make}) >{file}; echo '{file} filter=f' >.gitattributes; git config filter.f.clean '{clean}'")
            assert (t.path / file).stat().st_size == size
            # In the middle of a second, so that there is a time before and after it.
            s = int(time.time()) - 5
            os.utime(t.path / file, ns=(s * 10 ** 9 + 5 * 10 ** 8,) * 2)
            t.sh(f"git add {file}")
            second, ns = change(s, 5 * 10 ** 8)
            os.utime(t.path / ".git/index", ns=(second * 10 ** 9 + ns,) * 2)
            t.sh("git config --unset filter.f.clean; echo x >x; git add x")
            print(f"  {file}, {name}: size {t.size(file)}")


def converted(git, _):
    """t0027, all index entries: likewise for a file that is no longer converted to its object, since core.autocrlf, which the
    test only gives to git add, or the attributes have changed; not for one that is."""
    for name, before, after in (("still converted to its object", "text", "text"), ("other attributes since git add", "-text", "text"), ("not converted", "-text", "-text")):
        for when, ns in ("index and file in the same second", 900_000_000), ("index in the next second", 10 ** 9):
            t = Trash(git)
            t.sh(f"git init -q; git config core.autocrlf input; printf 'a\\r\\nb\\n' >f.txt; echo '*.txt {before}' >.gitattributes")
            s = (int(time.time()) - 5) * 10 ** 9
            os.utime(t.path / "f.txt", ns=(s + 5 * 10 ** 8,) * 2)
            t.sh("git add f.txt")
            os.utime(t.path / ".git/index", ns=(s + ns,) * 2)
            t.sh(f"echo '*.txt {after}' >.gitattributes; echo x >x; git add x")
            print(f"  {name}, {when}: size {t.size('f.txt')} of {(t.path / 'f.txt').stat().st_size}")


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


def reused(git, _):
    """t0021.16, git commit -m one: the numbers of its summary. Three files had a filter that is gone: `big` is one line in the index and
    128 KiB of binary data in the working tree, `30MB` nothing and 30 lines, `empty-in-repo` nothing and one. git reads each from the
    working tree, unless its size in the index is 0, see big. All combinations of an index in the second of the file or in the next."""
    files = {"big": ("test-tool genrandom foo 131073", "echo xyzzy"), "30MB": ("for i in $(seq 30); do printf '%1048576d\\n' $i; done", "cat >/dev/null"),
             "empty-in-repo": ("echo dead data walking", "cat >/dev/null")}
    for later in range(8):
        t, sizes = Trash(git), []
        t.sh("git init -q")
        s = (int(time.time()) - 5) * 10 ** 9
        for n, (file, (make, clean)) in enumerate(files.items()):
            t.sh(f"({make}) >{file}; echo '{file} filter=f' >.gitattributes; git config filter.f.clean '{clean}'")
            os.utime(t.path / file, ns=(s + n * 10 ** 9 + 5 * 10 ** 8,) * 2)
            t.sh(f"git add {file}; rm .gitattributes; git config --unset filter.f.clean")
            os.utime(t.path / ".git/index", ns=(s + (n + (later >> n & 1)) * 10 ** 9 + 6 * 10 ** 8,) * 2)
        t.sh("echo x >x; git add x")
        print("  " + ", ".join(f"{file} {t.size(file)}" for file in files) + f": {t.sh('git commit -m one').splitlines()[2].strip()}")


def between(git, _):
    """t0021.5, the size of `name  with 'sq' and $x`: git checkout writes two files with a filter. The size is 0 for those
    that differ from the object and were written in the second of the index."""
    for name, start in ("both in one second", 0), ("the second changes between them", 0.6):
        t = Trash(git)
        t.sh("git init -q; echo x >a; echo x >b; git add a b; git commit -q -m x; echo '? filter=f' >.gitattributes")
        time.sleep(1 + start - time.time() % 1)
        t.sh("rm a b; git -c filter.f.smudge='echo y; cat; sleep .2' checkout -- a b; echo x >xx; git add xx")
        print(f"  {name}: sizes {t.size('a')} and {t.size('b')}")


def filtered(git, _):
    """t0021.29, how often the filter runs: git commit runs it again for a file with the second of the index."""
    for name, start in ("added in its second", 0), ("added one second later", 1):
        t = Trash(git)
        t.sh("git init -q; echo '* filter=f' >.git/info/attributes; echo x >a; git config filter.f.clean 'echo x >>.git/log; cat'")
        os.utime(t.path / "a", (now := int(time.time()) + 1,) * 2)
        time.sleep(now + start + .05 - time.time())
        t.sh("git add a; git commit -q -m x")
        print(f"  {name}: {len((t.path / '.git/log').read_text().split())} times")


def refreshed(git, _):
    """t3600.63: git rm runs git status in the submodule, which writes its index again only if a file in it has
    the second of the index."""
    for name, second in ("index and file in the same second", 0), ("index one second later", 1):
        t = Trash(git)
        t.sh("git init -q s && cd s && echo x >f && git add f && git commit -q -m x && cd .. && git init -q && git add s 2>/dev/null"
             " && git commit -q -m s && printf '[submodule \"s\"]\\n\\tpath = s\\n\\turl = ./s\\n' >.gitmodules && git add .gitmodules"
             " && git submodule -q absorbgitdirs 2>/dev/null")
        index, now = t.path / ".git/modules/s/index", int(time.time()) - 5
        os.utime(t.path / "s/f", (now, now))
        t.sh("git -C s update-index --refresh")
        os.utime(index, (now + second,) * 2)
        before = index.stat().st_ino
        t.sh("git rm -q s")
        print(f"  {name}: {'written again' if index.stat().st_ino != before else 'as it was'}")


def copied(git, _):
    """t1092.102: a file that is written again with the same contents in the second of its checkout keeps its old
    times in the index, as the times are compared in seconds."""
    for name, first, then in ("all in one second", 0, 0), ("index one second later", 0, 1), ("copy one second later", 1, 0):
        t = Trash(git)
        t.sh("git init -q && echo x >x && echo y >y && git add x && git commit -q -m x && rm x")
        time.sleep(1 - time.time() % 1)
        t.sh(f"git checkout -q x && sleep {first} && cp x z && cp z x && sleep {then} && git add y && git commit -q -m y")
        recorded = re.search(r"mtime: (\d+):(\d+)", t.sh("git ls-files --debug x"))
        same = int(recorded[1]) * 10 ** 9 + int(recorded[2]) == (t.path / "x").stat().st_mtime_ns
        print(f"  {name}: the times {'of the copy' if same else 'before the copy'}")


def status_writes(git, _):
    """t1092.65 and .79, the unmodified tests at different moments of a second: git status, also that of git stash pop,
    writes the index again if a file has the second of the index; whether the tree of a directory is valid after
    git status depends on the moment, too."""
    script = "t1092-sparse-checkout-compatibility"
    for test in 65, 79:
        found = collections.Counter()
        for i in range(12):
            with tempfile.TemporaryDirectory() as directory:
                env = {"PATH": "/usr/bin:/bin:/usr/sbin", "HOME": directory, "TEST_DIRECTORY": str(WORK / "upstream/t"), "TEST_OUTPUT_DIRECTORY": directory,
                       "GIT_TEST_INSTALLED": str(git.parent), "GIT_TEST_EXEC_PATH": str(git.parents[1] / "libexec/git-core")}
                time.sleep((1 + i / 12 - time.time() % 1) % 1)
                subprocess.run(["sh", f"./{script}.sh", "--debug", f"--run=1,2,{test}"], cwd=WORK / "upstream/t", env=env, stdout=subprocess.DEVNULL,
                               stderr=subprocess.DEVNULL, check=True)
                trash = Path(directory, f"trash directory.{script}")
                if test == 65:
                    trace = (trash / "trace2.txt").read_text()
                    found[f"git stash pop and git status write the index {len(re.findall('region_enter.*do_write_index', trace))} times"] += 1
                else:
                    lines = snapshot.parse_index((trash / "sparse-checkout/.git/index").read_bytes(), [], {}).splitlines()
                    found[next(line for line in lines if line.startswith("tree /deep/deeper1/deepest "))] += 1
        print("\n".join(f"  .{test}, {n} times: {what}" for what, n in found.most_common()))


def orders(git, times):
    """t0411.7, the order of the lines of err: two processes write to it."""
    t = Trash(git)
    t.sh("""git init -q tmp; (cd tmp; echo a >a.t; git add a.t; git commit -q -m a; git config uploadpack.allowfilter 1)
        git clone -q --filter=blob:none --no-local --no-checkout tmp evil; rm -rf tmp
        printf '#!/bin/sh\\necho >&2 "fake-upload-pack running"\\nexit 1\\n' >fake-upload-pack; chmod +x fake-upload-pack
        git -C evil config remote.origin.uploadpack "$PWD/fake-upload-pack"; : >evil/.git/shallow""")
    counted(t, times, "rm -rf lazy-ok; GIT_TEST_PACK_PATH_WALK=0 GIT_NO_LAZY_FETCH=0 git clone evil lazy-ok 2>err", 128)


def not_our_ref(git, times):
    """t5526.52: git upload-pack tells the client the error and then writes it itself; the client writes it, too."""
    t = Trash(git)
    t.sh("git init -q s; git init -q; git -C s commit -q --allow-empty -m x")
    counted(t, times, f"git -c protocol.version=2 fetch ./s {'1' * 40} 2>err", 128)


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


def filter_program(git, times):
    """t0021.27, the errors for a filter that does not exist: git writes to its shell while that ends."""
    t = Trash(git)
    t.sh("git init -q; echo '*.r filter=protocol' >.gitattributes; echo a >test.r; git config filter.protocol.required true; "
         "git config filter.protocol.process '/non existent/tool'")
    counted(t, times, "git add . 2>err", 128)


def patterns(git, times):
    """t1091.48, how often git read-tree warns about the same pattern. The number varies when the
    commands follow each other at once."""
    t = Trash(git)
    t.sh("git init -q; mkdir -p folder1 deep; echo a >a; echo b >folder1/a; echo c >deep/a; git add .; git commit -qm one; "
         "git config core.sparseCheckout true; git config core.sparseCheckoutCone true")
    script = """printf '%s\\n' '/*' '!/*/' '/folder1/' >.git/info/sparse-checkout; git -c core.sparseCheckoutCone=false read-tree -mu HEAD
        printf '%s\\n' '/*' '!/*/' 'something?-else/' >.git/info/sparse-checkout; {} git read-tree -mu HEAD 2>err"""
    for pause in "", "sleep 1;":
        print(f"  {'one second later' if pause else 'at once'}:")
        counted(t, 5 if pause else times // 10, script.format(pause), 0)


PROC_RECEIVE = """#!/usr/bin/perl
sub packets { my ($n, $d); while (read(STDIN, $n, 4) == 4) { return if $n eq "0000"; read(STDIN, $d, hex($n) - 4); } }
$| = 1; packets(); $_ = "version=1\\0push-options\\n"; printf "%04x%s0000", 4 + length, $_; packets(); """


def push_options(git, times):
    """t5411.38 and .214, a hook proc-receive that ends before it reads the push options. git receive-pack
    notices that when it writes them, or, if they were in the pipe before, when it reads the answer."""
    t = Trash(git)
    t.sh("git init -q --bare up.git; git -C up.git config receive.procReceiveRefs refs/for; git -C up.git config receive.advertisePushOptions true; "
         "git init -q w; git -C w commit -q --allow-empty -m one; mkdir -p up.git/hooks")
    hook = t.path / "up.git/hooks/proc-receive"
    for name, script, options in [
        ("the hook of the test", "#!/bin/sh\ntest-tool proc-receive --die-read-push-options\n", "-o a=b"),
        ("a hook that ends a second later", PROC_RECEIVE + "sleep 1; exit 1;", "-o a=b"),
        ("options that do not fit into the pipe", PROC_RECEIVE + "exit 1;", "$(printf ' -o %01000d' $(seq 200))"),
    ]:
        hook.write_text(script)
        hook.chmod(0o755)
        print(f"  {name}:")
        counted(t, times // 10 if "test" in name else 3, f"git -C w push ../up.git {options} HEAD:refs/for/main 2>&1 | grep 'error:' | grep -v 'failed to push' >err; true", 0)


def early_ends(git, times):
    """t0005.4, t5411.32, .38, .57 and .95: who comes first of two programs, the one that ends or the one that writes to it or waits for it."""
    t = Trash(git)
    t.sh("git init -q w; cd w; test-tool genrandom foo 16384 >file; git add file")
    found = collections.Counter(t.sh("cd w; ( (git diff --cached --binary; echo $? >&3) | : ) 3>&1").strip() for _ in range(times))
    print(f"  exit status of git diff, whose reader ends at once: {', '.join(f'{n} times {status}' for status, n in found.most_common())}")
    t = Trash(git)
    t.sh("git init -q --bare up.git; git -C up.git config receive.procReceiveRefs refs/for; git -C up.git config receive.advertisePushOptions true; "
         "git init -q w; git -C w commit -q --allow-empty -m one; mkdir -p up.git/hooks")
    hook = t.path / "up.git/hooks/proc-receive"
    for end in "die-read-version", "die-read-push-options":
        hook.write_text(f"#!/bin/sh\nprintf >&2 '# proc-receive hook\\n'\ntest-tool proc-receive -v --{end}\n")
        hook.chmod(0o755)
        print(f"  a hook with --{end}:")
        counted(t, times, "git -C w push ../up.git -o a=b HEAD:refs/for/main 2>&1 | grep 'error:' | grep -v 'failed to push' | sort >err; true", 0)
    t.sh("git -C up.git config receive.advertisePushOptions false")
    print("  what git push and its git receive-pack have written when git push has ended, without support for push options:")
    counted(t, times, "git -C w push -o a=b ../up.git HEAD:refs/for/main >out 2>&1; cp out err; sleep 0.1; cmp -s out err || echo '(and more after that)' >>err; true", 0)


def pack_times(git, _):
    """t7705.5: the bytes of a pack that git repack --geometric makes of others depend on their order, and that on their times in seconds."""
    dates = "export GIT_AUTHOR_DATE=@1112354055 GIT_COMMITTER_DATE=@1112354055"
    for name, order in ("all in the same second", (0, 0, 0)), ("the first one second older", (0, 1, 1)), ("the last one second older", (1, 1, 0)), ("each in its own second", (0, 1, 2)), ("the other way round", (2, 1, 0)):
        t = Trash(git)
        t.sh(f"{dates}; git init -q; git config maintenance.auto false; for i in 1 2 3; do for j in 1 2 3; do test-tool genrandom $i 3000 >f; echo $i $j >>f; "
             "git add f; git commit -q -m $i.$j; done; git repack -q -d; ls -t .git/objects/pack/*.pack | sort >all; comm -13 seen all 2>/dev/null >>made || cat all >>made; cp all seen; done")
        made, now = (t.path / "made").read_text().split(), int(time.time()) - 9
        assert len(made) == 3
        for pack, n in zip(made, order):
            os.utime(t.path / pack, (now + n,) * 2)
        t.sh("sed 's|.*/||' made | git pack-objects --delta-base-offset --stdin-packs new >name 2>/dev/null")
        print(f"  {name}: {(t.path / 'name').read_text().strip()}")


def unreachable_times(git, _):
    """t7701.7: likewise the pack of git repack -adk, with the objects that cannot be reached from the other packs."""
    for name, order in ("both in the same second", (0, 0)), ("the first one second older", (0, 1)), ("the second one second older", (1, 0)):
        t = Trash(git)
        t.sh("export GIT_AUTHOR_DATE=@1112354055 GIT_COMMITTER_DATE=@1112354055; git init -q; git config maintenance.auto false; echo x >x; git add x; git commit -q -m x; git repack -q -ad")
        now = int(time.time()) - 9
        for blob, n in zip(("one", "two"), order):
            pack = t.sh(f"echo {blob} | git hash-object -w --stdin | git pack-objects -q .git/objects/pack/pack; git prune-packed").strip()
            os.utime(t.path / f".git/objects/pack/pack-{pack}.pack", (now + n,) * 2)
        print(f"  {name}: {Path(t.sh('git repack -q -adk; ls .git/objects/pack/*.pack').strip()).name}")


def split_racy(git, _):
    """t0090.22: git update-index --split-index and the next command that writes the index put the entries that may be racy into the new part, those of files with the second of the index or a later one."""
    for name, times in ("all files older", (0, 0, 0)), ("one file with the second of the index", (0, 0, 1)), ("two", (0, 1, 1)), ("all", (1, 1, 1)):
        t = Trash(git)
        t.sh("git init -q; for f in a b c; do echo $f >$f; done")
        s = int(time.time()) - 5
        for f, n in zip("abc", times):
            os.utime(t.path / f, (s + n,) * 2)
        t.sh("git add a b c; git update-index --split-index")
        for index in (t.path / ".git").glob("*index*"):
            os.utime(index, (s + 1,) * 2)
        shown = t.sh("echo x >split; git add split; test-tool dump-split-index .git/index")
        print(f"  {name}: {re.search('replacements:.*', shown)[0]}")


def nested_clone(git, times):
    """t7450.48: git clone --recurse-submodules --jobs=2 with the git directory of one submodule inside that of the other; which error comes, and what is left, depends on how far the other one is."""
    t = Trash(git)
    t.sh("git init -q nested; cd nested; echo x >x; git add x; git commit -q -m x; printf '[submodule \"hippo\"]\\n\\turl = .\\n\\tpath = thing1\\n[submodule \"hippo/hooks\"]\\n\\turl = .\\n\\tpath = thing2\\n' >.gitmodules; "
         "git clone -q . thing1; git clone -q . thing2; git add .gitmodules thing1 thing2 2>/dev/null; git commit -q -m nested")
    slow, path = t.path / "exec", Path(t.env["GIT_EXEC_PATH"])
    slow.mkdir()
    for f in path.iterdir():
        if f.name != "git":
            (slow / f.name).symlink_to(f)
    (slow / "git").write_text(f'#!/bin/sh\ncase "$*" in "submodule--helper clone"*"--path thing2 "*) sleep 0.3;; esac\nexec {git} "$@"\n')
    (slow / "git").chmod(0o755)
    for name, where, n in ("the second one 0.3 seconds later", slow, 5), ("at the same time", path, times):
        print(f"  {name}:")
        t.env["GIT_EXEC_PATH"] = str(where)
        counted(t, n, "rm -rf clone; ! GIT_ALLOW_PROTOCOL=file git clone --recurse-submodules --jobs=2 nested clone 2>all && { grep -v '^Cloning\\|^done\\|^Submodule\\|^hint' all | sort -u; "
                "cd clone && echo left: $(ls -d thing1/x thing2/x .git/modules/hippo/HEAD .git/modules/hippo/index .git/modules/hippo/hooks/HEAD .git/modules/hippo/hooks/index 2>/dev/null); } >err", 0)


def preferred(git, _):
    """t5326, bitmaps of a multi-pack-index: git multi-pack-index write prefers the pack with the oldest time in seconds,
    and of several the first in the order of the directory. The bitmap has the objects of that pack first,
    and git rev-list --use-bitmap-index shows the same objects in the order of the bitmap."""
    t = Trash(git)
    t.sh("export GIT_AUTHOR_DATE=@1112354055 GIT_COMMITTER_DATE=@1112354055; git init -q; git config maintenance.auto false; for i in 1 2 3; do echo $i >f; git add f; git commit -q -m $i; git repack -q; done")
    directory, now = t.path / ".git/objects/pack", int(time.time()) - 9
    packs = sorted(directory.glob("*.pack"))
    for name, oldest in ("all in the same second", None), *((f"pack {n} one second older", pack) for n, pack in enumerate(packs, 1)):
        for pack in packs:
            os.utime(pack, (now - (pack == oldest),) * 2)
        t.sh("rm -f .git/objects/pack/multi-pack-index*; git multi-pack-index write --bitmap 2>/dev/null")
        bitmap, = directory.glob("multi-pack-index-*.bitmap")
        shown, data = t.sh("git rev-list --objects --use-bitmap-index HEAD").splitlines(), bitmap.read_bytes()
        alone = t.sh("rm -rf .git/objects/pack/multi-pack-index*; git multi-pack-index write --bitmap --incremental --no-write-chain-file --base=none 2>/dev/null").strip()
        print(f"  {name}: {hashlib.sha1(data).hexdigest()}, one layer {alone[:12]}, rev-list {snapshot.digest(chr(10).join(shown).encode())[:12]}, "
              f"sorted {snapshot.digest(chr(10).join(sorted(line.split()[0] for line in shown)).encode())[:12]}")


def unordered(git, _):
    """t5334, git cat-file --batch-all-objects --unordered without the multi-pack-index: pack after pack, the newest by
    its time in seconds first, and those of one second in the order of the directory."""
    t = Trash(git)
    t.sh("export GIT_AUTHOR_DATE=@1112354055 GIT_COMMITTER_DATE=@1112354055; git init -q; git config maintenance.auto false; for i in 1 2 3; do echo $i >$i; git add $i; git commit -q -m $i; git repack -q -d; done")
    now = int(time.time()) - 9
    packs = sorted((t.path / ".git/objects/pack").glob("*.pack"))
    owner = {oid: n for n, pack in enumerate(packs, 1) for oid in t.sh(f"git show-index <{pack.with_suffix('.idx')} | cut -d' ' -f2").split()}
    for name, newest in ("all in the same second", None), *((f"pack {n} one second newer", pack) for n, pack in enumerate(packs, 1)):
        for pack in packs:
            os.utime(pack, (now + (pack == newest),) * 2)
        lines = [line.split() for line in t.sh("git cat-file --batch-all-objects --batch-check --unordered").splitlines()]
        print(f"  {name}: {' '.join(f'{kind}-of-{owner[oid]}' for oid, kind, _ in lines)}")


def delta_threads(git, times):
    """t5319.57: the names of the packs that git repack -adf makes from the same objects, first with one thread."""
    with tempfile.TemporaryDirectory() as directory:
        env = {"PATH": "/usr/bin:/bin", "HOME": directory, "TEST_OUTPUT_DIRECTORY": directory}
        subprocess.run(["sh", "t5319-multi-pack-index.sh", "--run=1-56", "--debug"], cwd=WORK / "upstream/t", env=env,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True)
        for threads, times in (1, 10), (0, times):
            found = collections.Counter()
            for _ in range(times):
                t = Trash(git)
                shutil.copytree(Path(directory, "trash directory.t5319-multi-pack-index/.git"), t.path / ".git")
                t.sh(f"git -c pack.threads={threads} -c core.multiPackIndex=true repack -adfq")
                found[t.sh("cd .git/objects/pack && echo pack-*.pack").strip()] += 1
            print(f"  pack.threads={threads}:", *(f"    {n} times {name}" for name, n in found.most_common()), sep="\n")


def bitmap_order(git, times):
    """t5326.265 and .267: the bitmaps that upstream writes for a pack or multi-pack-index, as the rule "written for" of
    differences.tsv has them: file=its bitmap. A result that depends on more than the file would be there twice."""
    with tempfile.TemporaryDirectory() as directory:
        env = {"PATH": "/usr/bin:/bin", "HOME": directory, "TEST_OUTPUT_DIRECTORY": directory}
        subprocess.run(["sh", "t5326-multi-pack-bitmaps.sh", "--run=1-264", "--debug"], cwd=WORK / "upstream/t", env=env,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True)
        found = {test: collections.defaultdict(collections.Counter) for test in (265, 267)}
        for _ in range(times):
            t = Trash(git)
            shutil.copytree(Path(directory, "trash directory.t5326-multi-pack-bitmaps/.git"), t.path / ".git")
            t.env.update(GIT_AUTHOR_NAME="A U Thor", GIT_AUTHOR_EMAIL="author@example.com", GIT_COMMITTER_NAME="C O Mitter",
                         GIT_COMMITTER_EMAIL="committer@example.com")
            t.sh("git repack -adbq")
            packs = t.path / ".git/objects/pack"

            def note(test, file, bitmap):
                (file,), (bitmap,) = packs.glob(file), packs.glob(bitmap)
                found[test][hashlib.sha1(file.read_bytes()).hexdigest()][hashlib.sha1(bitmap.read_bytes()).hexdigest()] += 1
            note(265, "*.pack", "*.bitmap")
            # The rest of 265, 266 and 267 with the dates of the test.
            t.sh("""
                date=$(git log -1 --format=%ct) && tick() { GIT_AUTHOR_DATE="$date -0700" GIT_COMMITTER_DATE="$date -0700" && export GIT_AUTHOR_DATE GIT_COMMITTER_DATE; } &&
                git reset -q --hard && tick && git commit -qm "an extra commit object" --allow-empty && git multi-pack-index write --bitmap &&
                echo respect--no-bitmap >respect--no-bitmap.t && git add respect--no-bitmap.t && date=$((date + 60)) && tick &&
                git commit -qm respect--no-bitmap && git tag respect--no-bitmap && git repack -dq && git multi-pack-index write --no-bitmap &&
                test_seq() { i=$1; while test $i -le $2; do echo $i; i=$((i + 1)); done; } &&
                test_seq 1 128 >a && test_seq 1 130 >b && git add a b && git commit -qm "initial commit" &&
                printf "%s\\n" $(git rev-parse HEAD:a HEAD:b) | git pack-objects -q .git/objects/pack/pack &&
                p2=$(printf "%s\\n" $(git rev-parse HEAD:b HEAD HEAD^{tree}) | git pack-objects -q .git/objects/pack/pack) &&
                git prune-packed -q && git multi-pack-index write --bitmap --preferred-pack=pack-$p2.idx""")
            note(267, "multi-pack-index", "multi-pack-index-*.bitmap")
            tip = t.sh("git rev-parse HEAD").strip()
        print("  HEAD after 267:", tip)
        for test, files in found.items():
            for file, bitmaps in files.items():
                print(f"  {test} {file[:12]}=" + ",".join(b[:12] for b in bitmaps), " times", sum(bitmaps.values()))


def indexes(git, _):
    """t5326 and t5327, bitmaps.tsv: which pack of 25 is the preferred one decides everything about the multi-pack-index that
    git multi-pack-index write --bitmap makes. For each of them the index, its bitmap, its .rev file (in t5327) and what git rev-list
    --use-bitmap-index shows, first with the commits of the index and then with ten more. A result that depends on more
    than the index would be there twice."""
    rows = {}
    for script, ends in ("t5326-multi-pack-bitmaps", (80, 254)), ("t5327-multi-pack-bitmaps-rev", (80, 237)):
        rev = script.startswith("t5327")
        for end in ends:
            t = Trash(git)
            env = {"PATH": "/usr/bin:/bin:/usr/sbin", "HOME": str(t.path), "TEST_OUTPUT_DIRECTORY": str(t.path)}
            subprocess.run(["sh", f"{script}.sh", f"--run=1-{end}", "--debug"], cwd=WORK / "upstream/t", env=env,
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True)
            t.path /= f"trash directory.{script}"
            t.env.update(GIT_COMMITTER_NAME="C O Mitter", GIT_TEST_MIDX_WRITE_REV=str(int(rev)), GIT_TEST_MIDX_READ_RIDX=str(int(not rev)))
            directory, now = t.path / ".git/objects/pack", int(time.time()) - 9
            packs, (tip, old), aside = sorted(directory.glob("*.pack")), t.sh("git rev-parse second second~10").split(), t.path / ".git/aside"
            aside.mkdir()
            later = [f for pack in packs if tip in t.sh(f"git show-index <{pack.with_suffix('.idx').relative_to(t.path)}") for f in directory.glob(f"{pack.stem}.*")]
            packs = [pack for pack in packs if pack not in later]
            if len(packs) != 25:
                sys.exit(f"{len(packs)} packs after {end} of {script}")

            def lists():
                return [t.sh(f"git rev-list {what}") for what in ("--use-bitmap-index second", "--objects --use-bitmap-index second",
                                                                  "--objects --use-bitmap-index second tagged-blob")]
            for oldest in packs:
                for pack in packs:
                    os.utime(pack, (now - (pack == oldest),) * 2)
                for f in later:
                    f.rename(aside / f.name)
                t.sh(f"rm -f .git/objects/pack/multi-pack-index*; git update-ref refs/heads/second {old} && git multi-pack-index write --bitmap 2>/dev/null")
                files = [next(directory.glob(name), None) for name in ("multi-pack-index", "multi-pack-index-*.bitmap", "multi-pack-index-*.rev")]
                shown = [f.read_bytes() if f else b"" for f in files] + [x.encode() for x in lists()]
                for f in later:
                    (aside / f.name).rename(f)
                t.sh(f"git update-ref refs/heads/second {tip}")
                shown += [x.encode() for x in lists()]
                index, bitmap, order, *rest = (hashlib.sha1(x).hexdigest()[:12] if x else "-" for x in shown)
                known = rows.setdefault((index, bitmap, *rest), order)
                if known == "-":
                    rows[index, bitmap, *rest] = order
                elif order not in ("-", known):
                    sys.exit(f"two .rev files for {index}")
    for (index, bitmap, *rest), order in sorted(rows.items()):
        print(index, bitmap, order, *rest, sep="\t")


def helper_end(git, times):
    """t5003.83: how git remote-http ends if git archive has all it wants: it writes one more packet, or gets SIGPIPE."""
    with tempfile.TemporaryDirectory() as directory:
        script = Path(directory, "t9999-helper.sh")
        script.write_text(f"""test_description=x
            . "$TEST_DIRECTORY"/test-lib.sh
            . "$TEST_DIRECTORY"/lib-httpd.sh
            start_httpd
            test_expect_success x '
                test_commit a && git init --bare "$HTTPD_DOCUMENT_ROOT_PATH/b.git" && cd "$HTTPD_DOCUMENT_ROOT_PATH/b.git" &&
                git config http.uploadarchive true && git fetch "$TRASH_DIRECTORY" HEAD:$(git symbolic-ref HEAD) &&
                for i in $(test_seq {times})
                do
                    GIT_TRACE2_EVENT={directory}/trace git archive --remote="$HTTPD_URL/smart/b.git" HEAD >/dev/null || return 1
                done
            '
            test_done""")
        env = {"PATH": "/usr/bin:/bin:/usr/sbin", "HOME": directory, "TEST_DIRECTORY": str(WORK / "upstream/t"), "TEST_OUTPUT_DIRECTORY": directory,
               "GIT_TEST_INSTALLED": str(git.parent), "GIT_TEST_EXEC_PATH": str(git.parents[1] / "libexec/git-core"), "LIB_HTTPD_PORT": "59876"}
        subprocess.run(["sh", str(script)], cwd=WORK / "upstream/t", env=env, stdout=subprocess.DEVNULL, check=True)
        codes = re.findall(r'"event":"child_exit".*"code":(\d+)', Path(directory, "trace").read_text())
        print("  exit codes:", ", ".join(f"{n} times {code}" for code, n in collections.Counter(codes).most_common()))


def fetch_error(git, times):
    """t5703.24: likewise with git fetch, which ends at the error of the server. The test is repeated as it is."""
    text = (WORK / "upstream/t/t5703-upload-pack-ref-in-want.sh").read_text()
    head, title, rest = text.partition("test_expect_success PERL_TEST_HELPERS 'server is initially ahead - no ref in want' '\n")
    body, end, _ = rest.partition("\n'\n")
    once = "test_must_fail git -C local fetch 2>err"
    assert title and end and body.count(once) == 1
    with tempfile.TemporaryDirectory() as directory:
        script = Path(directory, "t9999-fetch.sh")
        body = body.replace(once, f"test_must_fail env GIT_TRACE2_EVENT={directory}/trace git -C local fetch 2>err")
        script.write_text(f"{head}{title}for i in $(test_seq {times})\ndo\n{body} || return 1\ndone{end}test_done\n")
        env = {"PATH": "/usr/bin:/bin:/usr/sbin", "HOME": directory, "TEST_DIRECTORY": str(WORK / "upstream/t"), "TEST_OUTPUT_DIRECTORY": directory,
               "GIT_TEST_INSTALLED": str(git.parent), "GIT_TEST_EXEC_PATH": str(git.parents[1] / "libexec/git-core"), "LIB_HTTPD_PORT": "59877"}
        subprocess.run(["/bin/bash", str(script)], cwd=WORK / "upstream/t", env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True)
        time.sleep(1)
        codes = re.findall(r'"event":"child_exit".*"code":(\d+)', Path(directory, "trace").read_text())
        print("  exit codes:", ", ".join(f"{n} times {code}" for code, n in collections.Counter(codes).most_common()))


def counted(t, times, script, status):
    found = collections.Counter()
    for _ in range(times):
        t.sh(script, ok=(status,))
        found[(t.path / "err").read_text().replace(str(t.path), "<trash>")] += 1
    for text, n in found.most_common():
        print(f"  {n} times:\n" + "".join(f"    {line}\n" for line in text.splitlines()), end="")


def expired_copy(git, _):
    """t6500.28, git gc --cruft --expire-to: writes one of the unreachable objects there if a second ended while the test made them.
    want_cruft_object_mtime() looks for the time of an object with its position in the pack, but the times are in the order of the index."""
    for later in range(1, 7):
        t = Trash(git)
        t.sh("""git init -q; n=1112912173
            export GIT_AUTHOR_NAME="A U Thor" GIT_AUTHOR_EMAIL=author@example.com GIT_COMMITTER_NAME="C O Mitter" GIT_COMMITTER_EMAIL=committer@example.com
            for i in base foo bar; do n=$((n + 60)); export GIT_AUTHOR_DATE="$n -0700" GIT_COMMITTER_DATE="$n -0700"; echo $i >$i.t; git add $i.t; git commit -q -m $i; done
            git tag base HEAD^^; git reset -q HEAD^^; git reflog expire --expire=all --all; mkdir expired""")
        made = t.sh("git rev-parse ORIG_HEAD^:foo.t ORIG_HEAD^^{tree} ORIG_HEAD^ ORIG_HEAD:bar.t ORIG_HEAD^{tree} ORIG_HEAD").split()
        now = int(time.time()) - 10
        for path in (t.path / ".git/objects").glob("??/*"):
            name = path.parent.name + path.name
            os.utime(path, (now + (name in made and made.index(name) >= later),) * 2)
        t.sh("git gc -q --cruft --max-cruft-size=1M; git -c gc.maxCruftSize=2M gc -q --cruft; git -c gc.maxCruftSize=2M gc -q --cruft --max-cruft-size=3M")
        t.sh('git gc -q --cruft --expire-to="$PWD/expired/pack"')
        print(f"  the last {6 - later} of 6 a second later: " + (" ".join(p.name for p in sorted((t.path / "expired").iterdir())) or "nothing"))
        for index in (t.path / "expired").glob("*.idx"):
            print("    " + t.sh(f"git show-index <{index}").split()[1])


def moved(git, _):
    """t6423.71, the index entry `hello`: git mv changes the ctime of the file. As git compares whole seconds only, the index keeps the old
    one if the file is moved in the second in which it was made."""
    for name, pause in ("moved in the second in which it was made", 0), ("moved a second later", 1):
        t = Trash(git)
        time.sleep(1.05 - time.time() % 1)
        t.sh("git init -q; mkdir tools; echo hello >tools/hello; git add tools/hello")
        time.sleep(pause)
        t.sh("git mv tools/hello hello")
        seconds, ns = map(int, re.search(r"ctime: (\d+):(\d+)", t.sh("git ls-files --debug hello")).groups())
        print(f"  {name}: the index has {'the' if (t.path / 'hello').stat().st_ctime_ns == seconds * 10 ** 9 + ns else 'an older'} ctime of the file")


def stale_directory(git, _):
    """t7508.130, the mark of the root directory in the untracked cache: the first git status with fsmonitor takes the mark away if the index
    that it reads is not at least one second, in whole seconds, younger than the directory."""
    for name, pause in ("the index in the second of the directory", 0), ("the index a second later", 1.1):
        t = Trash(git)
        t.sh("""git init -q; printf '/actual\\n/expected\\n' >.gitignore; git add .gitignore; git commit -q -m x""")
        time.sleep(1.05 - time.time() % 1)
        t.sh("git config core.untrackedCache false; git config core.fsmonitor false; git status >actual; echo >expected")
        time.sleep(pause)
        t.sh('git config core.untrackedCache true; git status >actual; git config core.fsmonitor true; GIT_TRACE2_EVENT="$PWD/.git/t" git status >actual; git fsmonitor--daemon stop')
        print(f"  {name}: {re.findall(r'untr/invalidated.*?value.:.([0-9]+)', (t.path / '.git/t').read_text())} directories lose the mark")


def ticks(git, times):
    """What an index says of a file that was written again, on Linux: it has the same times if that was within a tick of the clock, 4 ms
    or more, and if it was made again after it had been removed, the same inode or not. On ext4 (not in a tmpfs, see TMPDIR)
    a file that was removed and made again after another one showed all four forms in 200 repetitions."""
    t, shown = Trash(git), {}
    t.sh("git init -q")
    for name, script in ("written again", "echo b >f"), ("written again after 20 ms", "sleep 0.02; echo b >f"), ("removed and made again", "rm f; echo b >f"), \
            ("removed and made again after another file", "rm f; echo x >g$i; echo b >f"):
        counts = collections.Counter()
        for i in range(times):
            t.env["i"] = str(i)
            t.sh(f"echo a >f; git update-index --add f; {script}")
            data = (t.path / ".git/index").read_bytes()
            text = snapshot.parse_index(data, [t.path], {})
            counts[re.search(r"0 f\tstat (\S+) ", text)[1]] += 1
        print(f"  {name}: " + ", ".join(f"{n} times {what}" for what, n in counts.most_common()))


def head(git, times):
    """t4202.95: how git log ends whose output goes to head -n3: it has written all of its 14 lines before head ends, or gets SIGPIPE."""
    t = Trash(git)
    t.sh("git init -q; for i in $(seq 14); do git commit -q --allow-empty -m $i; done")
    found = collections.Counter()
    for _ in range(times):
        with subprocess.Popen(["head", "-n3"], stdin=subprocess.PIPE, stdout=subprocess.DEVNULL) as reader:
            found[subprocess.run([git, "log", "--oneline", "--reverse"], cwd=t.path, env=t.env, stdout=reader.stdin).returncode] += 1
    print("  " + ", ".join(f"{n} times status {status}" for status, n in found.most_common()))


def encoded(git, _):
    """t0028.10: git reset --hard encodes a file with a working-tree-encoding again, and traces that, if the index was written in the second of the
    file; it cannot know then whether the file has changed."""
    for name, pause in ("the index in the second of the file", 0), ("the index a second later", 1.1):
        t = Trash(git)
        time.sleep(1.05 - time.time() % 1)
        t.sh("git init -q; echo '*.utf16 text working-tree-encoding=utf-16' >.gitattributes; printf hallo | iconv -t UTF-16 >test.utf16")
        time.sleep(pause)
        t.sh("git add .; git commit -q -m x")
        lines = t.sh("GIT_TRACE_WORKING_TREE_ENCODING=1 git reset -q --hard HEAD 2>&1").splitlines()
        print(f"  {name}: {len(lines)} lines" + (f", {lines[0]}" if lines else ""))


def attributes(git, _):
    """t6135.23: git restore reads the attributes, and warns of a wrong one, if the index is from the second of a file, whose contents it then compares."""
    for name, pause in ("the index in the second of the file", 0), ("the index a second later", 1.1):
        t = Trash(git)
        time.sleep(1.05 - time.time() % 1)
        t.sh("git init -q; printf '* label\\342\\230\\272\\n' >.gitattributes; echo a >a")
        time.sleep(pause)
        t.sh("git add . 2>/dev/null; git commit -q -m x 2>/dev/null")
        print(f"  {name}: {len(t.sh('git restore -W -S . 2>&1').splitlines())} warnings")


def promisor_order(git, _):
    """t5710.26: git repack -a -d of a partial clone gives the objects of its packs to git pack-objects pack after pack, the newest by its time in seconds first,
    and those of one second in another order, so that the bytes and the name of the new pack depend on these times."""
    t = Trash(git)
    t.sh("export GIT_AUTHOR_DATE=@1112354055 GIT_COMMITTER_DATE=@1112354055; git init -q; git config maintenance.auto false; git config remote.o.promisor true; git config remote.o.url x; "
         "for i in 1 2 3; do echo $i >$i; git add $i; git commit -q -m $i; git repack -q -d; done; for p in .git/objects/pack/*.pack; do : >${p%.pack}.promisor; done")
    directory, now = t.path / ".git/objects/pack", int(time.time()) - 9
    packs = sorted(directory.glob("*.pack"))
    for name, newest in ("all in the same second", None), *((f"pack {n} one second newer", pack) for n, pack in enumerate(packs, 1)):
        copy = Trash(git)
        shutil.copytree(t.path / ".git", copy.path / ".git")
        for pack in packs:
            os.utime(copy.path / ".git/objects/pack" / pack.name, (now + (pack == newest),) * 2)
        copy.sh("git -c repack.writebitmaps=false repack -a -d -q")
        print(f"  {name}: {' '.join(p.name for p in (copy.path / '.git/objects/pack').glob('*.pack'))}")


def cache_tree(git, _):
    """t2200.11-.17 and t3700.29: git add -u adds a file that has not changed again if the index is from the second of the file, and the
    tree of its directory in the cache tree is no longer valid then."""
    for name, pause in ("the index in the second of the file", 0), ("the index a second later", 1.1):
        t = Trash(git)
        time.sleep(1.05 - time.time() % 1)
        t.sh("git init -q; mkdir dir2; echo a >dir2/f; echo b >b")
        time.sleep(pause)
        t.sh("git add .; git commit -q -m x; echo c >b; git add -u")
        lines = snapshot.parse_index((t.path / ".git/index").read_bytes(), [], {}).splitlines()
        print(f"  {name}: {', '.join(line for line in lines if line.startswith('tree /'))}")


PROOFS = {f.__name__: f for f in (big, converted, rewritten, between, reused, filtered, refreshed, copied, status_writes, orders, not_our_ref, split, filter_program, patterns, preferred, unordered, delta_threads, bitmap_order, indexes, helper_end, fetch_error, push_options, early_ends, pack_times, unreachable_times, split_racy, nested_clone, expired_copy, moved, stale_directory, ticks, head, encoded, attributes, promisor_order, cache_tree)}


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
