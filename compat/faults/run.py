#!/usr/bin/env python3
"""Interrupts commands of ori and of upstream Git, and makes system calls fail.

usage: run.py [--ori DIR] [--upstream DIR] [--jobs N] [--every N] [--faults LIST] [--formats LIST] [--hash ALGORITHM] [-v] [scenarios...]
       run.py --controls
       run.py --parallel [--seconds N]
       run.py --children [--jobs N] [-v] [cases...]

Every scenario is one command in a prepared repository. interpose.c numbers the
steps of the command and its children: each creation, renaming, linking,
truncation, writing, syncing and removal of a file in a directory "*.git".

1. The steps of both implementations are compared, without random names and
   without writes.
2. For each step (or each N-th), the command runs again in a new copy and
   - the process gets SIGKILL, SIGTERM or SIGINT instead of a change of the
     directory (a step that creates, renames, links, truncates or removes), or
   - the step fails: EIO, EACCES once, ENOSPC from then on.
3. Then, judged with upstream's programs whoever ran the command:
   - fsck finds no error, and no object that was reachable is missing;
   - every reference has its old or its new value; the new one everywhere if
     the command reported success;
   - after removing the lock files, the command that follows works.
   A violation counts unless upstream has the same one at the same step. Where
   both have the step, the exit status, the lock files and the other files that
   are left, and the status of what follows must be equal, too.

--controls runs programs that make a known mistake, which must be found, and a
correct one. --parallel runs writers at the same time: no successful commit may
be lost, and nothing may fail for another reason than a lock.
--children sends SIGTERM, SIGINT and SIGHUP while the command waits for a child
(a hook, an editor, a pager, ssh, an HTTP server that does not answer), to the
command alone or to its process group as a terminal does. The exit status,
whether the command and the child go on, messages, files and references must be
equal.
"""
import argparse, collections, concurrent.futures as cf, os, pty, re, shutil, signal, socket, struct, subprocess, sys, tempfile, time
from pathlib import Path

HERE = Path(__file__).resolve().parent
WORK = Path(os.environ.get("ORI_WORK", HERE.parents[1] / ".work"))
ENV = {
    "LC_ALL": "C", "TZ": "UTC", "GIT_CONFIG_NOSYSTEM": "1", "GIT_PAGER": "cat", "GIT_EDITOR": ":",
    "GIT_AUTHOR_NAME": "A U Thor", "GIT_AUTHOR_EMAIL": "author@example.com", "GIT_AUTHOR_DATE": "1700000000 +0000",
    "GIT_COMMITTER_NAME": "C O Mitter", "GIT_COMMITTER_EMAIL": "committer@example.com",
    "GIT_COMMITTER_DATE": "1700000000 +0000", "GIT_TEMPLATE_DIR": "",
}
DIRECTORY = {"create", "truncate", "append", "rename", "link", "clone", "symlink", "unlink", "mkdir", "rmdir"}
FAULTS = {
    "KILL": (signal.SIGKILL, 0, DIRECTORY), "TERM": (signal.SIGTERM, 0, DIRECTORY), "INT": (signal.SIGINT, 0, DIRECTORY),
    "EIO": (-5, 0, None), "EACCES": (-13, 0, DIRECTORY), "ENOSPC": (-28, 1, {"create", "write", "mkdir", "append", "truncate"}),
}
# One thread, nothing in the background: the steps have to have the same order each time.
CONFIG = """
for r in "$PWD" "$@"; do
	git -C "$r" config pack.threads 1; git -C "$r" config index.threads 1; git -C "$r" config checkout.workers 1
	git -C "$r" config gc.autoDetach false; git -C "$r" config maintenance.autoDetach false
done
"""
BASE = """
git init -q -b main . && rm -rf .git/hooks
mkdir d; for i in 1 2 3 4 5 6; do echo $i >f$i; echo $i >d/f$i; done; git add . && git commit -q -m one
echo two >>f1; git commit -q -a -m two
git checkout -q -b side HEAD~1; echo side >>f2; git commit -q -a -m side; echo more >new; git add new; git commit -q -m side2
git checkout -q main; git tag -a -m tag v1; git branch gone; echo work >>f3
"""
OTHER = BASE + """
git clone -q --bare . other.git; git remote add origin "$PWD/other.git"; git fetch -q
git clone -q other.git w; (cd w && echo o >o && git add o && git commit -q -m o && git tag o1 && git push -q origin main o1 && git push -q origin :gone); rm -rf w
"""
# name: setup, command, further repositories
SCENARIOS = {
    "add": (BASE, "add f3 .", ()),
    "commit": (BASE, "commit -q -a -m three", ()),
    "merge": (BASE + "git commit -q -a -m three\n", "merge -q -m merged side", ()),
    "fast-forward": (BASE + "git commit -q -a -m three; git checkout -q -b old main~2\n", "merge -q --ff-only main", ()),
    "rebase": (BASE + "git commit -q -a -m three; git checkout -q side\n", "rebase -q main", ()),
    "checkout": (BASE + "git commit -q -a -m three\n", "checkout -q side", ()),
    "worktree": (BASE, "worktree add -q wt side", ()),
    "pack-refs": (BASE, "pack-refs --all --prune", ()),
    # Several tables, for the compaction of reftables.
    "compact": (BASE + "export GIT_TEST_REFTABLE_AUTOCOMPACTION=false; for i in 1 2 3 4 5; do git branch c$i main~1; git tag t$i; done\n",
                "pack-refs --all", ()),
    "update-refs": (BASE, "update-ref --stdin", ()),
    "delete-ref": (BASE + "git pack-refs --all\n", "branch -q -D gone", ()),
    "repack": (BASE + "git repack -q -a -d; git commit -q -a -m three\n", "repack -q -a -d", ()),
    "gc": (BASE + "git commit -q -a -m three\n", "gc -q", ()),
    "fetch": (OTHER, "fetch -q --prune", ()),
    "push": (OTHER + "git fetch -q; git rebase -q --autostash origin/main; git commit -q -a -m three\n",
             "push -q origin main side:new v1 :o1", ("other.git",)),
}
STDIN = {"update-refs": "create refs/heads/a main\nupdate refs/heads/side main\ndelete refs/heads/gone\ncreate refs/heads/b main\n"}
HOOK = "mkdir -p .git/hooks; cp child .git/hooks/%s\n"
SSH = "git config remote.origin.url host:$PWD/other.git\n"
TOPIC = BASE + "git commit -q -a -m three; git checkout -q side\n"
PUSH = SCENARIOS["push"][0]
PACK = {"GIT_TRACE2": "0"}
# A child that waits: setup, command, environment. "./child" says that it runs.
CHILDREN = {
    "alias": (BASE, "-c alias.x=!./child x", {}),
    "pager": (BASE, "-c core.pager=./child -c pager.log=true -p log", {"GIT_PAGER": "./child"}),
    "filter": (BASE + "mkdir -p .git/info; echo 'f2 filter=x' >.git/info/attributes; git config filter.x.smudge ./child; git config filter.x.clean cat\n", "checkout -q -f side", {}),
    "commit-pre-commit": (BASE + HOOK % "pre-commit", "commit -q -a -m three", {}),
    "commit-editor": (BASE, "commit -q -a", {"GIT_EDITOR": "./child"}),
    "commit-msg": (BASE + HOOK % "commit-msg", "commit -q -a -m three", {}),
    "commit-transaction": (BASE + HOOK % "reference-transaction", "commit -q -a -m three", {}),
    "commit-post-commit": (BASE + HOOK % "post-commit", "commit -q -a -m three", {}),
    "commit-sign": (BASE, "-c gpg.program=./child commit -q -a -S -m three", {}),
    "merge-editor": (BASE + "git commit -q -a -m three\n", "merge -q --edit side", {"GIT_EDITOR": "./child"}),
    "rebase-exec": (TOPIC, "rebase -q -x ./child main", {}),
    "rebase-sequence": (TOPIC, "rebase -q -i main", {"GIT_SEQUENCE_EDITOR": "./child"}),
    "rebase-reword": (TOPIC, "rebase -q -i main", {"GIT_SEQUENCE_EDITOR": "sed -i.bak s/^pick/reword/", "GIT_EDITOR": "./child"}),
    "rebase-pre-rebase": (TOPIC + HOOK % "pre-rebase", "rebase -q main", {}),
    "rebase-pre-commit": (TOPIC + HOOK % "post-commit", "rebase -q main", {}),
    "rebase-apply": (TOPIC + HOOK % "applypatch-msg", "rebase -q --apply main", {}),
    "rebase-post-rewrite": (TOPIC + HOOK % "post-rewrite", "rebase -q main", {}),
    "fetch-ssh": (OTHER + SSH, "fetch -q", {"GIT_SSH_COMMAND": "./child"}),
    "fetch-pack": (OTHER, "fetch -q", PACK),
    "fetch-http": (OTHER, "fetch -q http://HTTP/r main", {}),
    "fetch-transaction": (OTHER + HOOK % "reference-transaction", "fetch -q", {}),
    "push-ssh": (PUSH + SSH, "push -q origin main", {"GIT_SSH_COMMAND": "./child"}),
    "push-pre-push": (PUSH + HOOK % "pre-push", "push -q origin main", {}),
    "push-pre-receive": (PUSH + "mkdir -p other.git/hooks; cp child other.git/hooks/pre-receive\n", "push -q origin main", {}),
    "push-http": (PUSH, "push -q http://HTTP/r main", {}),
    "clone-ssh": (OTHER, "clone -q host:other.git new", {"GIT_SSH_COMMAND": "./child"}),
    "clone-pack": (OTHER, "clone -q --no-local other.git new", PACK),
    "clone-http": (OTHER, "clone -q http://HTTP/r new", {}),
    "clone-checkout": (OTHER + "mkdir hooks; cp child hooks/post-checkout\n", "-c core.hooksPath=$PWD/hooks clone -q other.git new", {}),
}
RANDOM = [(re.compile(p), r) for p, r in (
    (r"(tmp_(?:obj|pack|idx|rev|mtimes|bitmap|midx|objdir-[a-z]+)[-_])\w{6}", r"\1X"),
    (r"(info/(?:refs|packs)_)\w{6}$", r"\1X"), (r"(\.tmp-)\d+(-)", r"\1N\2"), (r"(0x[0-9a-f]{12}-0x[0-9a-f]{12}-)[0-9a-f]{8}", r"\1X"),
    (r"(0x[0-9a-f]{12}-0x[0-9a-f]{12}-[^.]*)\.temp\.\w{6}", r"\1.temp.X"), (r"\.(ref|log)\.temp\.\w{6}", r".\1.temp.X"),
    (r"(\.git/(?:.*/)?[a-z-]*[._](?:tmp|temp)[._-]?)\w{6}$", r"\1X"))]


def stable(path):
    for pattern, by in RANDOM:
        path = pattern.sub(by, path)
    return path


class Implementation:
    """Its programs, set up so that the children that a shell starts are watched as well."""
    def __init__(self, name, prefix, exec_path, tmp, library):
        self.name, self.library = name, library
        self.dir = tmp / f"bin-{name}"
        shutil.copytree(exec_path, self.dir, symlinks=True) if name != "upstream" else self.dir.mkdir()
        for program in ("git", "git-receive-pack", "git-upload-pack"):
            (self.dir / program).unlink(missing_ok=True)
        (self.dir / "git").symlink_to(prefix / "git")
        if name == "upstream":
            for program in ("git-remote-http", "git-sh-setup"):
                (self.dir / program).symlink_to(prefix / program)
        for program in ("receive-pack", "upload-pack"):
            wrapper = self.dir / f"git-{program}"
            # The system's shell drops the variable of the library.
            wrapper.write_text(f'#!/bin/sh\nDYLD_INSERT_LIBRARIES=$FAULT_LIBRARY exec "{self.dir}/git" {program} "$@"\n')
            wrapper.chmod(0o755)

    def env(self, home, extra=()):
        return {**ENV, "PATH": f"{self.dir}:/usr/bin:/bin:/usr/sbin:/sbin", "GIT_EXEC_PATH": str(self.dir), "HOME": str(home),
                "GIT_CONFIG_GLOBAL": "/dev/null", **dict(extra)}


class Harness:
    def __init__(self, args):
        self.args = args
        self.tmp = Path(tempfile.mkdtemp(prefix="ori-faults-")).resolve()
        self.library, self.control = self.tmp / "interpose.dylib", self.tmp / "control"
        subprocess.run(["cc", "-O1", "-Wall", "-dynamiclib", "-o", self.library, HERE / "interpose.c"], check=True)
        subprocess.run(["cc", "-O1", "-Wall", "-o", self.control, HERE / "control.c"], check=True)
        upstream, ori = Path(args.upstream), Path(args.ori)
        self.upstream = Implementation("upstream", upstream, upstream, self.tmp, self.library)
        self.ori = Implementation("ori", ori / "bin", ori / "libexec/git-core", self.tmp, self.library)
        self.count = 0

    def git(self, repo, *args, impl=None, **kw):
        return subprocess.run(["git", *args], cwd=repo, env=(impl or self.upstream).env(repo.parent), stdin=kw.pop("stdin", subprocess.DEVNULL) if "input" not in kw else None,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, errors="replace", timeout=300, **kw)

    def prepare(self, name, setup, formats, others):
        """The repository before the command: always at the same path when it is used."""
        base = self.tmp / f"base-{name}"
        base.mkdir()
        script = "set -e\n" + setup + CONFIG
        env = {**self.upstream.env(self.tmp), "GIT_DEFAULT_REF_FORMAT": formats, "GIT_DEFAULT_HASH": self.args.hash}
        p = subprocess.run(["sh", "-c", script, "sh", *others], cwd=base, env=env, capture_output=True, text=True)
        if p.returncode:
            sys.exit(f"{name}: setup failed\n{p.stdout}{p.stderr}")
        return base

    def copy(self, base):
        self.count += 1
        top = self.tmp / f"case-{self.count}"
        top.mkdir()
        subprocess.run(["cp", "-Rpc", base, top / "repo"], check=True)
        for file in [*(top / "repo").rglob("*.git/config"), top / "repo/.git/config"]:
            text = file.read_text()
            if str(base) in text:
                file.write_text(text.replace(str(base), str(top / "repo")))
        return top / "repo"

    def run(self, repo, impl, command, stdin, target=0, action=0, sticky=0):
        """Exit status, messages and the steps [(operation, path, path)]."""
        top = repo.parent
        state, log = top / "state", top / "log"
        state.write_bytes(struct.pack("IIiI", 0, target, action, sticky))
        log.write_bytes(b"")
        env = impl.env(top, {"FAULT_STATE": state, "FAULT_LOG": log, "FAULT_ROOT": repo, "FAULT_LIBRARY": self.library,
                             "DYLD_INSERT_LIBRARIES": self.library})
        env = {k: str(v) for k, v in env.items()}
        p = subprocess.Popen(command, cwd=repo, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                             executable=str(impl.dir / "git") if command[0] == "git" else None, start_new_session=True)
        try:
            out, err = p.communicate(stdin.encode(), 60)
            status = p.returncode
        except subprocess.TimeoutExpired:
            os.killpg(p.pid, signal.SIGKILL)
            out, err = p.communicate()
            status = "timeout"
        steps = []
        for line in log.read_text().splitlines():
            number, _, op, *paths = line.split("\t")
            steps.append((int(number), op, *(stable(os.path.relpath(p, repo)) if p else "" for p in paths)))
        steps.sort()
        return status, (out + err).decode(errors="replace").replace(str(repo), "."), [s[1:] for s in steps]

    def refs(self, repo):
        found = {}
        for line in self.git(repo, "for-each-ref", "--format=%(refname) %(objectname) %(symref)").stdout.splitlines():
            name, value = line.split(" ", 1)
            found[name] = value.strip()
        trees = self.git(repo, "worktree", "list", "--porcelain").stdout.split("\n\n")
        for tree in filter(None, map(str.strip, trees)):
            lines = tree.splitlines()
            found["HEAD of " + os.path.relpath(lines[0].removeprefix("worktree "), repo)] = " ".join(
                x for x in lines[1:] if not x.startswith("prunable"))
        return found

    def leftovers(self, repo):
        files = []
        for top, _, names in os.walk(repo):
            rel = os.path.relpath(top, repo)
            files += [stable(os.path.join(rel, n)) for n in names if ".git/" in rel + "/"]
        return sorted(files)

    def judge(self, repo, repos, old, new, extra, status):
        """What is wrong with the state after an interruption."""
        wrong = []
        for name in repos:
            path = repo / name
            fsck = self.git(path, "fsck", "--full", "--no-dangling", "--no-progress")
            if fsck.returncode:
                lines = [re.sub(r"\b[0-9a-f]{40,64}\b", "OID", x) for x in (fsck.stdout + fsck.stderr).splitlines()]
                wrong.append(f"{name}: fsck: {stable(lines[0]) if lines else fsck.returncode}".replace(str(repo), "."))
            present = self.git(path, "cat-file", "--batch-check", input=old[name][1]).stdout
            missing = [x for x in present.splitlines() if x.endswith(" missing")]
            if missing:
                wrong.append(f"{name}: {len(missing)} reachable objects lost")
            now = self.refs(path)
            for ref in sorted({*now, *old[name][0], *new[name]}):
                value = now.get(ref)
                if status == 0 and value != new[name].get(ref):
                    wrong.append(f"{name}: success, but {ref} is {value}")
                elif value not in (old[name][0].get(ref), new[name].get(ref)) and not (value and value.split()[0] in extra | {"HEAD"}):
                    wrong.append(f"{name}: {ref} is {value}")
        return wrong

    def follow(self, repo, repos):
        """The user removes the lock files and goes on."""
        for lock in [*repo.rglob("*.lock")]:
            if ".git/" in str(lock):
                lock.unlink()
        result = []
        for args in (["status", "--porcelain"], ["commit", "-q", "--allow-empty", "-m", "next"], ["pack-refs", "--all"], ["repack", "-q", "-a", "-d"]):
            for name in repos if args[0] in ("pack-refs", "repack") else ["."]:
                result.append(f"{args[0]}={self.git(repo / name, *args).returncode}")
        fsck = self.git(repo, "fsck", "--no-dangling", "--no-progress").returncode
        return " ".join([*result, f"fsck={fsck}"])

    def scenario(self, name, formats):
        setup, command, others = SCENARIOS[name]
        command, stdin = ["git", *command.split()], STDIN.get(name, "")
        return self.examine(f"{name}/{formats}", self.prepare(f"{name}-{formats}", setup, formats, others), command, stdin, [".", *others],
                            [self.upstream, self.ori])

    def examine(self, title, base, command, stdin, repos, impls, faults=None):
        repo = self.copy(base)
        old = {}
        for r in repos:
            listed = self.git(repo / r, "rev-list", "--objects", "--all", "HEAD").stdout
            old[r] = self.refs(repo / r), "".join(line.split()[0] + "\n" for line in listed.splitlines())
        shutil.rmtree(repo.parent)

        traces, new, extra = {}, {}, {}
        for impl in impls:
            repo = self.copy(base)
            status, text, steps = self.run(repo, impl, command, stdin)
            if status:
                print(f"{title}: {impl.name} fails without a fault: {status} {text}")
                return 1
            traces[impl] = steps
            new[impl] = {r: self.refs(repo / r) for r in repos}
            # Values on the way, such as the commits of a rebase.
            log = self.git(repo, "log", "--all", "--reflog", "--format=%H").stdout
            extra[impl] = {"HEAD", *log.split()}
            shutil.rmtree(repo.parent)

        findings = 0
        # Writes by stdio cannot be seen, and their number does not matter.
        order = {impl: [step for step in steps if step[0] != "write"] for impl, steps in traces.items()}
        if len(impls) == 2 and order[impls[0]] != order[impls[1]]:
            findings += 1
            print(f"{title}: the steps differ")
            import difflib
            for line in list(difflib.unified_diff(*([" ".join(s) for s in order[i]] for i in impls), "upstream", "ori", lineterm="", n=1))[2:]:
                print(f"    {line}")

        # The numbers of a step differ when the numbers of writes do, so what is
        # selected are the same steps, not the same numbers.
        work, selected = [], None
        for impl in reversed(impls):
            seen, steps = collections.Counter(), []
            for number, step in enumerate(traces[impl], 1):
                seen[step] += 1
                steps.append((number, (*step, seen[step])))
            selected = selected or {key for number, key in steps if number % self.args.every == 0}
            before = ("",)
            for number, key in steps:
                # A signal between emptying and writing a file shows the empty one.
                emptied = key[0] == "write" and before[:2] == ("truncate", key[1])
                before = key
                for fault in faults or self.args.faults.split(","):
                    ops = FAULTS[fault][2]
                    if (ops is None or key[0] in ops or emptied) and key in selected:
                        work.append((impl, number, key, fault))

        def one(item):
            impl, number, key, fault = item
            action, sticky, _ = FAULTS[fault]
            repo = self.copy(base)
            try:
                status, text, _ = self.run(repo, impl, command, stdin, number, action, sticky)
                wrong = self.judge(repo, repos, old, new[impl], extra[impl], status)
                left = self.leftovers(repo)
                after = self.follow(repo, repos)
                if status == "timeout":
                    wrong.append("does not end")
                return status, wrong, left, after, text
            finally:
                shutil.rmtree(repo.parent, ignore_errors=True)

        results = collections.defaultdict(dict)
        with cf.ThreadPoolExecutor(self.args.jobs) as pool:
            for item, result in zip(work, pool.map(one, work)):
                results[item[2], item[3]][item[0]] = item[1], result
        cases, alone = collections.Counter(), 0
        subject = impls[-1]
        for (key, fault), found in results.items():
            if subject not in found:
                continue
            cases[fault] += 1
            number, (status, wrong, left, after, text) = found[subject]
            problems, reference = [f"WRONG {w}" for w in wrong], None
            if len(impls) == 2 and impls[0] in found:
                _, reference = found[impls[0]]
                problems = [p for p in problems if p[6:] not in reference[1]]
                if status != reference[0]:
                    problems.append(f"exit status {status}, upstream {reference[0]}")
                if left != reference[2]:
                    problems += [f"left behind: {x}" for x in left if x not in reference[2]]
                    problems += [f"not left behind: {x}" for x in reference[2] if x not in left]
                if after != reference[3]:
                    problems.append(f"afterwards {after}, upstream {reference[3]}")
            elif len(impls) == 2:
                alone += 1
            if reference is None and re.search(r"=(?!0)", after.replace("status=0", "")):
                problems.append(f"WRONG afterwards {after}")
            if problems or self.args.verbose and wrong:
                findings += bool(problems)
                print(f"{title}: {fault} at step {number}: {' '.join(map(str, key[:-1]))}")
                for problem in problems or [f"like upstream: {w}" for w in wrong]:
                    print(f"    {problem}")
                if problems and self.args.verbose:
                    print("    ori:      " + text.strip().replace("\n", " | ")[:400])
                    if reference:
                        print("    upstream: " + reference[4].strip().replace("\n", " | ")[:400])
        print(f"{title}: {len(traces[subject])} steps, {sum(cases.values())} faults ({', '.join(f'{v} {k}' for k, v in cases.items())}), "
              f"{f'{alone} without a counterpart, ' if alone else ''}{findings} findings", flush=True)
        shutil.rmtree(base)
        return findings

    # Programs with known mistakes.

    CONTROL = BASE + """
git repack -q -a -d; old=$(ls .git/objects/pack/*.pack); echo ${old%.pack} >old-pack
new=$(echo control | git commit-tree -p main main^{tree}); echo $new >new.ref
path=.git/objects/$(echo $new | sed 's,..,&/,'); cp $path new.object; rm -f $path; echo $path >object-path
git rev-list --objects --all | git pack-objects -q --stdout >new.pack; echo >>f4; git index-pack -o new.idx new.pack >/dev/null
"""

    def controls(self):
        failed = 0
        for mode, faults, expected in (
            ("correct", ("KILL", "EIO", "ENOSPC"), 0), ("pack-first", ("KILL", "EIO"), 0), ("ref-first", ("KILL",), 1), ("in-place", ("KILL",), 1),
            ("ignore-errors", ("ENOSPC", "EIO"), 1), ("pack-last", ("KILL",), 1),
        ):
            base = self.prepare(f"control-{mode}", self.CONTROL, "files", ())
            read = lambda name: (base / name).read_text().strip()
            command = [str(self.control), mode, read("new.ref"), read("object-path"), ".git/refs/heads/main", read("old-pack")]
            found = self.examine(f"control {mode}", base, command, "", ["."], [self.upstream], faults)
            if bool(found) != bool(expected):
                failed = 1
                print(f"control {mode}: {'not found' if expected else 'must have no finding'}")
        return failed

    # Signals while a child runs.

    CHILD = "#!/bin/sh\necho $$ >$MARK.new; mv $MARK.new $MARK; exec sleep 25\n"

    def children(self):
        names = self.args.scenarios or list(CHILDREN)
        work = []
        for name in names:
            for formats in self.args.formats.split(","):
                setup, command, env = CHILDREN[name]
                make = "cat >child <<'E'\n" + self.CHILD + "E\nchmod +x child\n"
                base = self.prepare(f"{name}-{formats}", make + setup, formats, ())
                work += [(f"{name}/{formats}: SIG{sig} to the {to}", base, command, env, sig, to == "group")
                         for sig in ("TERM", "INT", "HUP") for to in ("command", "group")]
        findings = 0
        with cf.ThreadPoolExecutor(self.args.jobs) as pool:
            def compare(item):
                """What of ori upstream does not do, either: (upstream's, ori's)."""
                theirs = [self.interrupt(self.upstream, *item[1:])]
                ours = self.interrupt(self.ori, *item[1:])
                # What happens first is a matter of luck in some cases.
                while ours not in theirs and len(theirs) < 5:
                    theirs.append(self.interrupt(self.upstream, *item[1:]))
                return theirs, ours

            for (title, *_), (theirs, ours) in zip(work, pool.map(compare, work)):
                bad = ours not in theirs or "no child" in ours["outcome"]
                findings += bad
                if bad or self.args.verbose:
                    print(f"{title}: {ours['outcome']}")
                for upstream in theirs if bad else ():
                    print("\n".join(f"    {k}: upstream {upstream[k]}\n    {k}: ori      {ours[k]}" for k in ours if upstream[k] != ours[k]))
                sys.stdout.flush()
        print(f"{len(work)} signals, {findings} findings")
        return findings

    def interrupt(self, impl, base, command, extra, sig, group):
        repo = self.copy(base)
        top, mark = repo.parent, repo.parent / "mark"
        listener, connections = None, []
        if "HTTP" in command:
            # A server that accepts the connection and does not answer.
            listener = socket.create_server(("127.0.0.1", 0))
            command = command.replace("HTTP", "127.0.0.1:%d" % listener.getsockname()[1])
        env = {**impl.env(top, extra), "MARK": str(mark)}
        if extra is PACK:
            # Only protected configuration can name this hook.
            (top / "config").write_text(f"[uploadpack]\n\tpackObjectsHook = {repo}/child\n")
            env["GIT_CONFIG_GLOBAL"] = str(top / "config")
        # Only a terminal gets a pager.
        master, terminal = pty.openpty()
        with open(top / "out", "wb") as out:
            p = subprocess.Popen(["git", *command.replace("$PWD", str(repo)).split()], cwd=repo, env=env, stdin=subprocess.DEVNULL, stdout=terminal if "GIT_PAGER" in extra else out, stderr=out,
                                 executable=str(impl.dir / "git"), start_new_session=True)
        os.close(terminal)
        child = None
        try:
            if listener:
                listener.settimeout(60)
                connections.append(listener.accept()[0])
            else:
                end = time.time() + 60
                while not mark.exists() and p.poll() is None and time.time() < end:
                    time.sleep(0.02)
                if not mark.exists():
                    return {"outcome": f"no child: {p.poll()} " + (top / "out").read_text(errors="replace")[:300]}
                child = int(mark.read_text())
            time.sleep(0.3)  # Until the command waits for the child.
            (os.killpg if group else os.kill)(p.pid, getattr(signal, "SIG" + sig))
            try:
                outcome = f"status {p.wait(5)}"
            except subprocess.TimeoutExpired:
                outcome = "goes on"
            time.sleep(0.3)
            if child:
                try:
                    os.kill(child, 0)
                    outcome += ", child goes on"
                    os.kill(child, signal.SIGKILL)
                except ProcessLookupError:
                    outcome += ", child ended"
            for c in connections:
                c.close()
            if connections:
                time.sleep(1)  # A helper that is left reports the end of the connection.
            if p.poll() is None:
                # Later children are not to wait.
                (repo / "child").write_text("#!/bin/sh\nexit 0\n")
                try:
                    outcome += f", then status {p.wait(20)}"
                except subprocess.TimeoutExpired:
                    outcome += ", does not end"
            # In a group, the command can see its child die before its own signal comes.
            text = (top / "out").read_text(errors="replace").replace(str(repo), ".")
            files = sorted(stable(str(f.relative_to(repo))) for f in repo.rglob("*") if not f.is_dir() and "maintenance" not in f.name)
            return {"outcome": outcome, "messages": "" if group else re.sub(r"127\.0\.0\.1:\d+", "HTTP", text), "files": files, "references": self.refs(repo)}
        finally:
            try:
                os.killpg(p.pid, signal.SIGKILL)
            except (ProcessLookupError, PermissionError):
                pass
            p.wait()
            os.close(master)
            if listener:
                listener.close()
            shutil.rmtree(top, ignore_errors=True)

    # Writers at the same time.

    def parallel(self):
        mixes = {"upstream": (self.upstream, self.upstream), "ori": (self.ori, self.ori), "mixed": (self.upstream, self.ori)}
        return sum(self.together(f"parallel {mix}/{formats}", impls, formats, mix)
                   for formats in ("files", "reftable") for mix, impls in mixes.items())

    def together(self, title, impls, formats, mix):
        base = self.prepare(f"parallel-{mix}-{formats}", OTHER + "git config gc.auto 0; git config maintenance.auto false; git config core.filesRefLockTimeout 5000; git config core.packedRefsTimeout 5000; git config reftable.lockTimeout 5000\n", formats, ())
        repo = self.copy(base)
        end = time.time() + self.args.seconds
        made, errors, runs = collections.defaultdict(list), collections.Counter(), collections.Counter()

        def call(impl, *args, cwd=repo):
            p = self.git(cwd, *args, impl=impl)
            runs[args[0]] += 1
            if p.returncode:
                text = re.sub(r"[0-9a-f]{40}|[0-9a-f]{7,}", "OID", stable((p.stderr.strip() or p.stdout.strip()).replace(str(repo), ".")))
                errors[f"{args[0]}: {p.returncode}: " + " | ".join(text.splitlines()[:2])] += 1
            return p

        def commits(impl, tree):
            number = 0
            while time.time() < end:
                number += 1
                (repo / tree / f"n{impl.name}").write_text(str(number))
                call(impl, "add", ".", cwd=repo / tree) if tree != "." else None
                message = f"{impl.name} {number}"
                if call(impl, "commit", "-q", "--allow-empty", "-m", message, cwd=repo / tree).returncode == 0:
                    made[tree].append(message)

        def shared(impl, who):
            """Both add to one reference: none of the additions may be lost."""
            number = 0
            while time.time() < end:
                number += 1
                old = call(impl, "rev-parse", "--verify", "refs/heads/shared").stdout.strip()
                message = f"{who} {number}"
                new = call(impl, "commit-tree", "-p", old, "-m", message, "main^{tree}").stdout.strip()
                if not old or not new:
                    continue
                p = self.git(repo, "update-ref", "refs/heads/shared", new, old, impl=impl)
                runs["update-ref"] += 1
                if p.returncode == 0:
                    made["shared"].append(message)
                elif "but expected" not in p.stderr and "File exists" not in p.stderr:
                    errors[f"update-ref: {p.stderr.strip()[:200]}"] += 1

        def loop(impl, *args):
            while time.time() < end:
                call(impl, *args)

        a, b = impls
        self.git(repo, "branch", "shared", "main")
        # Not before the copy: the links between worktrees are absolute.
        for n in "12":
            self.git(repo, "worktree", "add", "-q", f"wt{n}", "-b", f"w{n}")
        jobs = [(commits, a, "wt1"), (commits, b, "wt2"), (shared, a, "a"), (shared, b, "b"), (loop, a, "pack-refs", "--all"),
                (loop, b, "gc", "-q"), (loop, a, "fetch", "-q", "--prune")]
        with cf.ThreadPoolExecutor(len(jobs)) as pool:
            for job in [pool.submit(*j) for j in jobs]:
                job.result()
        wrong = []
        for where in ("wt1", "wt2", "shared"):
            messages = made[where]
            branch = {"wt1": "w1", "wt2": "w2"}.get(where, where)
            log = self.git(repo, "log", "--format=%s", branch).stdout.splitlines()
            lost = set(messages) - set(log)
            if lost:
                wrong.append(f"{branch}: {len(lost)} of {len(messages)} successful commits lost")
            if not messages:
                wrong.append(f"{branch}: no commit succeeded")
        fsck = self.git(repo, "fsck", "--full", "--no-dangling", "--no-progress")
        if fsck.returncode:
            wrong.append("fsck: " + (fsck.stdout + fsck.stderr)[:300])
        locks = [str(p.relative_to(repo)) for p in repo.rglob("*.lock") if ".git/" in str(p)]
        if locks:
            wrong.append(f"locks left: {locks}")
        print(f"{title}: {dict(runs)}, {sum(map(len, made.values()))} commits, {len(wrong)} findings")
        for w in wrong:
            print("    WRONG " + w)
        for error, count in errors.most_common():
            print(f"    {count} x {error}")
        sys.stdout.flush()
        shutil.rmtree(repo.parent, ignore_errors=True)
        shutil.rmtree(base)
        return len(wrong)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--upstream", default=str(WORK / "upstream"))
    ap.add_argument("--ori", default=str(WORK / "ori-install"))
    ap.add_argument("--jobs", type=int, default=3)
    ap.add_argument("--every", type=int, default=1, help="only take each N-th step")
    ap.add_argument("--faults", default="KILL,TERM,INT,EIO,EACCES,ENOSPC")
    ap.add_argument("--formats", default="files,reftable")
    ap.add_argument("--hash", default="sha1", choices=("sha1", "sha256"))
    ap.add_argument("--controls", action="store_true")
    ap.add_argument("--children", action="store_true")
    ap.add_argument("--parallel", action="store_true")
    ap.add_argument("--seconds", type=int, default=10)
    ap.add_argument("-v", "--verbose", action="store_true")
    ap.add_argument("scenarios", nargs="*")
    args = ap.parse_args()
    # A shell starts jobs in the background with SIGINT ignored, nohup ignores SIGHUP: so would the commands.
    signal.signal(signal.SIGINT, signal.default_int_handler)
    signal.signal(signal.SIGHUP, signal.SIG_DFL)
    harness = Harness(args)
    try:
        if args.controls:
            return harness.controls()
        if args.children:
            return bool(harness.children())
        if args.parallel:
            return bool(harness.parallel())
        names = args.scenarios or list(SCENARIOS)
        return bool(sum(harness.scenario(name, formats) for name in names for formats in args.formats.split(",")))
    finally:
        shutil.rmtree(harness.tmp, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
