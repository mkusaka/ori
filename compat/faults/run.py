#!/usr/bin/env python3
"""Interrupts commands of ori and of upstream Git, and makes system calls fail.

usage: run.py --all PREFIX --results DIR [--share K/N] [--hash ALGORITHM] [--every N] [--seconds N] [--jobs N] [scenarios...]
       run.py [--ori DIR] [--upstream DIR] [--jobs N] [--every N] [--faults LIST] [--formats LIST] [--hash ALGORITHM] [--fsync] [-v] [scenarios...]
       run.py --only FILE [--only FILE...] [--ori DIR] [--upstream DIR] [--jobs N] [--faults LIST] [--hash ALGORITHM] [--results DIR] [-v]
       run.py --listing [--all PREFIX --results DIR [--share K/N]] [--ori DIR] [--upstream DIR] [--jobs N] [--hash ALGORITHM] [-v] [commands...]
       run.py --controls
       run.py --parallel [--seconds N]
       run.py --children [--jobs N] [-v] [cases...]

Every scenario is one command in a prepared repository. interpose.c (supervise.c
on Linux) numbers the steps of the command and its children: each creation, renaming, linking,
truncation, writing, syncing and removal of a file in a directory "*.git".

1. The steps of both implementations are compared, without random names and
   without writes. If they differ, up to four times more, since an index is written after
   a refresh or not, depending on the second in which the files changed. No command starts in
   the second in which the setup ended. A command with steps at an index.lock is recorded three to
   nine times, until most runs of both programs have the same steps: those are faulted. Then it
   runs once for each step at that lock, which the observer holds until the next second has
   begun. The other sequences that this shows are faulted, too, from the first step that
   differs, with the same step held, if both programs have them; one that a program has alone is
   "not compared". How many were found and faulted is printed for each scenario; with
   --sequences NAME[/FORMAT]=N, fewer than N are "not compared".
2. For each step (or each N-th), the command runs again in a new copy and
   - the process gets SIGKILL, SIGTERM or SIGINT instead of a change of the
     directory (a step that creates, renames, links, truncates or removes), or
   - the step fails: EIO, EACCES once, ENOSPC from then on.
   If another step had the number, or the steps at an index.lock before it were others, it
   runs again, up to ten times in all, or 20 in another sequence than the usual one, beginning
   with a second. How many runs that were is printed, and what they met is recorded.
3. Then, judged with upstream's programs whoever ran the command:
   - fsck finds no error, and no object that was reachable is missing;
   - every reference has its old or its new value; the new one everywhere if
     the command reported success;
   - after removing the lock files, the command that follows works.
   A violation counts unless upstream has the same one at the same step; how
   many it shares is printed. Where both have the step, the exit status, the
   names of the lock files and the other files that are left, and the status of
   what follows must be equal, too, and the report of a crash of fast-import but
   for its process numbers, its time and the random name of the pack. Messages and
   the content of other files are not compared here.

--only runs a selection, at each step: that of the lines {"title": "SCENARIO/FORMAT", "hash", "fault", "operation", "step", "sequence"}
in FILE, of which all but the title can be missing. The operation is that of the records, the step
its number with ori, the sequence "usual", "other", or the list of its steps at the index. If FILE
has the results of a run, or is a directory with them, it is the faults that were not compared
there, but for those of --contents. How many of all faults were selected is printed; a line that names none is "not compared".

--listing is about commands that list the references while something fails or changes. Only here,
opendir, readdir (getdents64 on Linux), open and read are steps, too, for what is below refs/ and
reftable/, for packed-refs, and for the references beside HEAD. "errors": each of these fails once, with EIO
and with EACCES. "changes": the command is held before an opendir, readdir or open, the same one
by its name for both programs, while upstream's git changes something (CHANGES), and then goes on.
A change between an open and its read cannot be seen, since references are replaced, not written.
The order of the steps, exit status, output, messages, references, files left, and for commands that
write what follows must be equal. listing.tsv has the parts, which are not among those of --all.

--contents only lets writes to files below .git fail, other than objects and the index, and
compares messages, the entries of the index and the content of the files in .git as well.

--every with a number greater than that of the steps only does 1. --fsync has all files
synced (core.fsync=all), so that the order of that is compared, too.

--controls runs programs that make a known mistake, which must be found, and a
correct one, and with short limits programs that sleep, on one side and on both.
--parallel runs writers at the same time: no successful commit may be lost, and
nothing may fail for another reason than a lock or those of RACES, which upstream
alone has as well. On Linux it also counts the updates that a race of
upstream loses, on the file system of $TMPDIR; those are neither equal nor passed.
--children sends SIGTERM, SIGINT and SIGHUP while the command waits for a child
(a hook, an editor, a pager, ssh, an HTTP server that does not answer), to the
command alone or to its process group as a terminal does. The exit status,
whether the command and the child go on, messages, files and references must be
equal. If they are not, upstream runs again, up to 25 times in all, and one
run must be equal; how often that was needed is printed. A command that has not ended
after 15 seconds "goes on" only if all its processes sleep and use no CPU; how long it
took and what its processes did is recorded.
--all runs everything for the installation in PREFIX, with sha1 and sha256, files
and reftable: the controls, SIGKILL at each step, the other faults at each N-th
step (5), those of --contents at each step, the signals to waiting commands, and parallel writers for N seconds
(20). Names of scenarios restrict it to those. --share K/N only does the K-th of N
shares (../share.py), so that N processes or machines can do it, each with its own DIR. --hash only does
the parts with that algorithm; the others can follow in the same DIR.

A command that meets a time limit (LIMITS), on either side or on both, also one that
follows or one of the parallel writers, is "not compared", and so is a fault whose step is
not reached again in these tries. That is neither equal nor a finding: it is printed and
recorded with the side, the command and the seconds, or with what the tries met, the
others go on, and the exit status is not 0. Where a command had to be repeated until
both sides were equal, all attempts are recorded.

With --results, DIR/build.json has the SHA-256 of each program, of the harness
and the options, and DIR/results.jsonl one line for each case, with the SHA-256
of both "git". The programs are copied first, and the copies are hashed and run,
so that a new installation cannot change a run. A directory with results of
other programs, another harness or other options is refused; with the same ones,
the parts that are complete are skipped.
"""
import argparse, collections, concurrent.futures as cf, copy, difflib, hashlib, json, os, pty, re, shutil, signal, socket, struct, subprocess, sys, tempfile, threading, time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from patterns import accepting
import share as divide

HERE = Path(__file__).resolve().parent
MACOS = sys.platform == "darwin"
# What sees the steps, and how files are copied without their content where the file system can do that.
OBSERVER = "interpose.c" if MACOS else "supervise.c"
# Without System Integrity Protection the programs of macOS load the library, too, and need it for arm64e. It does nothing in them.
UNPROTECTED = ["-arch", "arm64", "-arch", "arm64e"] if MACOS and os.uname().machine == "arm64" and b"enabled" not in subprocess.run(["csrutil", "status"], capture_output=True).stdout else []
CLONE, CLONE_TREE = (["cp", "-c"], ["cp", "-Rpc"]) if MACOS else (["cp", "--reflink=auto"], ["cp", "-Rp", "--reflink=auto"])
WORK = Path(os.environ.get("ORI_WORK", HERE.parents[1] / ".work"))
ENV = {
    "LC_ALL": "C", "TZ": "UTC", "GIT_CONFIG_NOSYSTEM": "1", "GIT_PAGER": "cat", "GIT_EDITOR": ":",
    "GIT_AUTHOR_NAME": "A U Thor", "GIT_AUTHOR_EMAIL": "author@example.com", "GIT_AUTHOR_DATE": "1700000000 +0000",
    "GIT_COMMITTER_NAME": "C O Mitter", "GIT_COMMITTER_EMAIL": "committer@example.com",
    "GIT_COMMITTER_DATE": "1700000000 +0000", "GIT_TEMPLATE_DIR": "",
}
FSYNC = {}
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
    "fsync": (BASE, "-c core.fsync=all commit -q -a -m three", ()),
    "fsync-batch": (BASE + "for i in 1 2 3; do echo new $i >new$i; done\n", "-c core.fsync=all -c core.fsyncMethod=batch add .", ()),
    "add-large": (BASE + "seq 1 3000 >large; seq 1 4000 >large2\n", "-c core.bigFileThreshold=1k add large large2", ()),
    "compatible": (BASE.replace("mkdir d", "git config core.repositoryFormatVersion 1; git config extensions.compatObjectFormat $OTHER_HASH; mkdir d"), "add f3 .", ()),
    "rename-branch": (BASE, "branch -m side topic/side", ()),
    "copy-branch": (BASE, "branch -c side topic/side", ()),
    "symbolic-ref": (BASE, "-c core.fsync=all symbolic-ref -m moved HEAD refs/heads/side", ()),
    "reflog-expire": (BASE, "-c core.fsync=all reflog expire --expire=now --rewrite --updateref --all", ()),
    "reflog-delete": (BASE + "git commit -q --amend -m again\n", "-c core.fsync=all reflog delete --rewrite --updateref main@{0}", ()),
    "shared": (BASE + "git config core.sharedRepository group\n", "commit -q -a -m three", ()),
    "migrate-refs": (BASE + "case $GIT_DEFAULT_REF_FORMAT in files) t=reftable;; *) t=files;; esac; git config alias.go \"refs migrate --ref-format=$t\"\n", "go", ()),
    "prune": (BASE + "echo lost | git hash-object -w --stdin; git repack -q -d\n", "prune --expire=now", ()),
    "repack-cruft": (BASE + "git repack -q -a -d; echo lost | git hash-object -w --stdin; git commit -q -a -m three\n", "repack -q -d --cruft", ()),
    "repack-midx": (BASE + "git repack -q -d; git commit -q -a -m three; git repack -q -d; git commit -q --allow-empty -m four\n",
                    "repack -q -d --geometric=2 --write-midx --write-bitmap-index", ()),
    "midx": (BASE + "git repack -q -d; git multi-pack-index write --bitmap; git commit -q -a -m three; git repack -q -d\n", "multi-pack-index write --bitmap", ()),
    "midx-chain": (BASE + "git repack -q -d; git multi-pack-index write --bitmap; git commit -q -a -m three; git repack -q -d\n",
                   "multi-pack-index write --incremental --bitmap", ()),
    "midx-expire": (BASE + "git repack -q -d; git commit -q -a -m three; git repack -q -d; git multi-pack-index write; git multi-pack-index repack --batch-size=0\n",
                    "multi-pack-index expire", ()),
    "commit-graph": (BASE + "git commit-graph write --reachable\n", "commit-graph write --reachable", ()),
    "commit-graph-chain": (BASE + "git commit-graph write --reachable; git commit -q -a -m three\n", "commit-graph write --reachable --split", ()),
    "commit-graph-merge": (BASE + "git commit-graph write --reachable --split; git commit -q -a -m three\n",
                           "commit-graph write --reachable --split=replace --expire-time=now", ()),
    "server-info": (BASE + "git repack -q -a -d\n", "update-server-info --force", ()),
    "index-pack": (BASE + "git init -q --bare new.git\n", "--git-dir=new.git fetch -q --keep . refs/heads/*:refs/heads/*", ("new.git",)),
    "push-keep": (OTHER + "git -C other.git config receive.unpackLimit 1; git fetch -q; git rebase -q --autostash origin/main; git commit -q -a -m three\n",
                  "push -q origin main", ("other.git",)),
    "fetch-large": (OTHER + "git clone -q other.git w; (cd w && seq 1 3000 >large && git add large && git commit -q -m large && git push -q origin main); rm -rf w\n",
                    "-c core.bigFileThreshold=1k -c core.fsyncMethod=batch fetch -q", ("other.git",)),
    "hash-object": (BASE, "-c core.fsync=all -c core.fsyncMethod=batch hash-object -w f3", ()),
    "fsync-object-files": (BASE + "git config core.createObject rename\n", "-c core.fsyncObjectFiles=true commit -q -a -m three", ()),
    "symlink-ref": (BASE, "-c core.preferSymlinkRefs=true symbolic-ref -m moved HEAD refs/heads/side", ()),
    # Empty directories are in the way of the new names.
    "directories": (BASE + "mkdir -p .git/refs/heads/a/b .git/refs/heads/topic/x .git/logs/refs/heads/a/b .git/logs/refs/heads/topic/x 2>/dev/null || :\n", "update-ref --stdin", ()),
    "rename-over-directories": (BASE + "mkdir -p .git/refs/heads/topic/x .git/logs/refs/heads/topic/x 2>/dev/null || :\n", "branch -m side topic", ()),
    "delete-nested": (BASE + "git branch x/y/z; git pack-refs --all; git branch -f x/y/z main~1\n", "branch -q -D x/y/z", ()),
    "prune-temporary": (BASE + "for r in .git/objects .git/objects/pack; do mkdir -p $r; echo x >$r/tmp_obj_x; done; mkdir .git/objects/tmp_objdir-x; echo x >.git/objects/tmp_objdir-x/y\n"
                        "find .git/objects -name 'tmp*' -exec touch -t 200001010000 {} +\n", "prune", ()),
    "stale-table": (BASE + "for t in .git/reftable/*.ref; do cp $t .git/reftable/0x0000000000ff-0x0000000000ff-01234567.ref; break; done 2>/dev/null || :\n", "pack-refs --all", ()),
    "gc-garbage": (BASE + "git config gc.auto 1; git repack -q -d; for i in 1 2 3; do echo $i | git hash-object -w --stdin; done >/dev/null; "
               "echo >.git/objects/pack/tmp_pack_x; echo >.git/objects/pack/pack-1.bitmap\n", "gc -q --prune=now", ()),
    "repack-midx-chain": (BASE + "git repack -q -d; git multi-pack-index write --bitmap; git commit -q -a -m three\n",
                          "repack -q -d --geometric=2 --write-midx=incremental --write-bitmap-index", ()),
    "midx-unchain": (BASE + "git repack -q -d; git multi-pack-index write --incremental --bitmap; git commit -q -a -m three; git repack -q -d\n",
                     "multi-pack-index write --bitmap", ()),
    "remerge-diff": (BASE + "git commit -q -a -m three; git merge -q -s ours -m merged side\n", "log -p --remerge-diff --all", ()),
    "clone": (BASE, "clone -q --shared --bare . new.git", ()),
    "init": (BASE, "init -q --bare new.git", ()),
}
# Index, configuration, worktree metadata and the states of commands that go on later.
THREE = BASE + "git commit -q -a -m three\n"
CONFLICT = THREE + "git checkout -q -b clash; echo clash >>f3; git commit -q -a -m clash; git checkout -q -b clash2 main; echo other >>f3; git commit -q -a -m other; git config rerere.enabled true\n"
SUB = BASE + "git clone -q --bare . other.git; git config protocol.file.allow always; export GIT_ALLOW_PROTOCOL=file\n"
SUBMODULE = SUB + 'git -c protocol.file.allow=always submodule --quiet add "$PWD/other.git" m; git commit -q -m m\n'
SCENARIOS |= {
    "config": (BASE, "config user.x y", ()),
    "config-section": (BASE + "git config z.a b\n", "config --rename-section z y", ()),
    "config-worktree": (BASE + "git config extensions.worktreeConfig true\n", "config --worktree user.x y", ()),
    "branch-move": (BASE + "git config branch.main.remote .\n", "branch -m main trunk", ()),
    "branch-copy": (BASE + "git config branch.main.remote .\n", "branch -c main trunk", ()),
    "branch-track": (OTHER, "checkout -q -b new --track origin/main", ()),
    "remote-rename": (OTHER, "remote rename origin up", ()),
    "remote-remove": (OTHER, "remote remove origin", ()),
    "init-worktree": (BASE, "init -q new.git", ()),
    "clone-worktree": (OTHER, "clone -q --no-local other.git new", ()),
    "clone-local": (OTHER, "clone -q other.git new", ()),
    "tag": (BASE, "tag -a -m x v2", ()),
    "notes": (BASE, "notes add -m x", ()),
    "add-split": (BASE + "git update-index --split-index\n", "add f3 .", ()),
    "update-index-split": (BASE, "update-index --split-index", ()),
    "rm": (BASE, "rm -q f1 d/f1", ()),
    "mv": (BASE, "mv f1 d/new", ()),
    "reset": (THREE, "reset -q --hard HEAD~1", ()),
    "reset-mixed": (THREE, "reset -q HEAD~1", ()),
    "restore": (THREE, "checkout -q side -- f2 new", ()),
    "sparse": (THREE, "sparse-checkout set d", ()),
    "sparse-disable": (THREE + "git sparse-checkout set d\n", "sparse-checkout disable", ()),
    "commit-amend": (BASE, "commit -q --amend -a -m again", ()),
    "commit-path": (BASE + "echo x >>f4\n", "commit -q -m path f3", ()),
    "stash": (BASE + "echo u >u; git add f3\n", "stash push -q -u", ()),
    "stash-pop": (BASE + "echo u >u; git add f3; echo x >>f4; git stash push -q -u\n", "stash pop -q --index", ()),
    "merge-squash": (THREE, "merge -q --squash side", ()),
    "merge-octopus": (THREE + "git checkout -q -b third main~1; echo 3 >third; git add third; git commit -q -m third; git checkout -q main\n", "merge -q -m octopus side third", ()),
    "merge-autostash": (THREE + "echo x >>f4\n", "merge -q --autostash -m merged side", ()),
    "merge-conflict": (CONFLICT, "merge -q clash", ()),
    "merge-abort": (CONFLICT + "git merge -q clash || :\n", "merge --abort", ()),
    "merge-continue": (CONFLICT + "git merge -q clash || :; echo both >f3; git add f3\n", "commit -q --no-edit", ()),
    "cherry-pick": (THREE, "cherry-pick side~1 side", ()),
    "cherry-pick-conflict": (CONFLICT, "cherry-pick clash side", ()),
    "cherry-pick-continue": (CONFLICT + "git cherry-pick clash side || :; echo both >f3; git add f3\n", "cherry-pick --continue", ()),
    "cherry-pick-abort": (CONFLICT + "git config core.checkStat minimal; git cherry-pick side clash side~1 || :\n", "cherry-pick --abort", ()),
    "revert": (THREE, "revert --no-edit HEAD HEAD~1", ()),
    "rebase-i": (THREE + "echo a >>f5; git commit -q -a -m a; echo b >>f5; git commit -q -a --fixup=HEAD; echo c >c; git add c; git commit -q -m c\n",
                 "rebase -q -i --autosquash --exec true --update-refs HEAD~3", ()),
    "rebase-merges": (THREE + "git merge -q -m merged side\n", "rebase -q --rebase-merges --no-ff HEAD~2", ()),
    "rebase-apply": (THREE + "git checkout -q side\n", "rebase -q --apply main", ()),
    "rebase-autostash": (THREE + "git checkout -q side; echo x >>f4\n", "rebase -q --autostash main", ()),
    "rebase-conflict": (CONFLICT, "rebase -q clash", ()),
    "rebase-continue": (CONFLICT + "git rebase -q clash || :; echo both >f3; git add f3\n", "rebase --continue", ()),
    "rebase-abort": (CONFLICT + "git rebase -q clash || :\n", "rebase --abort", ()),
    "am": (THREE + "git format-patch -q --stdout main..side >mbox\n", "am -q mbox", ()),
    "am-3way-conflict": (CONFLICT + "git format-patch -q --stdout main..clash >mbox\n", "am -q -3 mbox", ()),
    "am-abort": (CONFLICT + "git format-patch -q --stdout main..clash >mbox; git am -q -3 mbox || :\n", "am --abort", ()),
    "apply-index": (THREE + "git diff side~1 side >p\n", "apply --index p", ()),
    "history-fixup": (THREE + "echo x >>f4; git add f4\n", "history fixup HEAD~1", ()),
    "bisect": (THREE, "bisect start HEAD HEAD~2", ()),
    "bisect-reset": (THREE + "git bisect start HEAD HEAD~2\n", "bisect reset", ()),
    "pull-rebase": (OTHER + "git config branch.main.remote origin; git config branch.main.merge refs/heads/main; git commit -q -a -m three\n", "pull -q --rebase", ()),
    "worktree-move": (BASE + "git worktree add -q wt side\n", "worktree move wt w2", ()),
    "worktree-remove": (BASE + "git worktree add -q wt side\n", "worktree remove wt", ()),
    "worktree-lock": (BASE + "git worktree add -q wt side\n", "worktree lock --reason why wt", ()),
    "worktree-prune": (BASE + "git worktree add -q wt side; rm -rf wt\n", "worktree prune", ()),
    "worktree-repair": (BASE + "git worktree add -q wt side; mv wt w2\n", "worktree repair w2", ()),
    "submodule-add": (SUB, "-c protocol.file.allow=always submodule --quiet add ./other.git m", ()),
    "submodule-update": (SUBMODULE + "git submodule deinit -f -q m 2>/dev/null || git submodule --quiet deinit -f m; rm -rf .git/modules\n",
                         "-c protocol.file.allow=always submodule --quiet update --init", ()),
    "submodule-deinit": (SUBMODULE, "submodule --quiet deinit -f m", ()),
    "fast-import": (THREE, "fast-import --quiet --export-marks=.git/marks", ()),
}
# Files that are written with stdio: messages, the state of a sequence, patches, logs and lists.
PATCHES = THREE + "git format-patch -q --stdout main..side >mbox\n"
HG = "# HG changeset patch\\n# User A <a@b>\\n# Date 1 0\\nmessage\\n\\n"
WRITES = {
    "commit-verbose": (BASE + "echo x >>.git/template; git config commit.template .git/template\n", "commit -q -v -a", ()),
    "commit-signoff": (BASE, "commit -q -s -a -m three --trailer a:b", ()),
    "commit-large": (BASE + "seq 1 5000 >.git/message\n", "commit -q -a -F .git/message", ()),
    "commit-large-editor": (BASE + "seq 1 5000 >.git/message\n", "commit -q -e -a -F .git/message", ()),
    "merge-edit": (THREE, "merge -q --edit side", ()),
    "merge-squash-commit": (THREE + "git merge -q --squash side\n", "commit -q --no-edit", ()),
    "merge-no-commit": (THREE, "merge -q --no-ff --no-commit side", ()),
    "rebase-i-edit": (CONFLICT + "git config sequence.editor 'sed -i.bak s/^pick/edit/'\n", "rebase -q -i --force-rebase main", ()),
    "rebase-i-reword": (THREE + "git config sequence.editor 'sed -i.bak s/^pick/reword/'\n", "rebase -q -i HEAD~2", ()),
    "rebase-i-squash": (THREE + "echo a >>f5; git commit -q -a --squash=HEAD -m a; echo b >>f5; git commit -q -a --fixup=HEAD~1; git config sequence.editor true\n", "rebase -q -i --autosquash HEAD~3", ()),
    "rebase-i-conflict": (CONFLICT + "git config rebase.updateRefs true\n", "rebase -q -i --reschedule-failed-exec clash", ()),
    "rebase-edit-todo": (CONFLICT + "git config sequence.editor true; git rebase -q -i clash || :\n", "rebase --edit-todo", ()),
    "am-hg": (THREE + f"(printf '{HG}'; git diff side~1 side) >hg\n", "am -q --patch-format=hg hg", ()),
    "am-stgit": (THREE + "(printf 'subject\\n\\nFrom: A <a@b>\\nDate: Thu, 7 Apr 2005 22:13:13 +0000\\n\\nbody\\n'; git diff side~1 side) >stg\n", "am -q --patch-format=stgit stg", ()),
    "am-stops": (CONFLICT + "git format-patch -q --stdout main..clash >mbox\n", "am -q mbox", ()),
    "am-interactive-signoff": (PATCHES, "am -q --signoff --keep-cr mbox", ()),
    "diff-output": (THREE, "diff --output=.git/out side", ()),
    "diff-output-large": (BASE + "seq 1 9000 >large; git add large; git commit -q -m large\n", "diff --output=.git/out HEAD~1", ()),
    "log-output": (THREE, "log -p --output=.git/out", ()),
    "format-patch": (THREE, "format-patch -q -o .git/patches --cover-letter main..side", ()),
    "format-patch-attach": (THREE, "format-patch -q -o .git/patches --attach --signoff main..side", ()),
    "notes-editor": (BASE + "git notes add -m x\n", "notes append", ()),
    "notes-edit": (BASE + "git notes add -m x\n", "notes edit", ()),
    "notes-merge": (BASE + "git notes add -m x; git notes --ref=y add -m y\n", "notes merge y", ()),
    "tag-editor": (BASE, "tag -a v2", ()),
    "tag-edit": (BASE, "tag -a -e -m message v2", ()),
    "branch-description": (BASE, "branch --edit-description", ()),
    "history-reword": (THREE, "history reword HEAD~1", ()),
    "bisect-log": (THREE, "bisect start HEAD HEAD~2", ()),
    "bisect-skip": (THREE + "git bisect start HEAD HEAD~2\n", "bisect skip", ()),
    "fetch-head": (OTHER, "fetch -q", ("other.git",)),
    "export-marks": (THREE, "fast-export --export-marks=.git/marks main", ()),
    "mailsplit": (PATCHES + "mkdir .git/split\n", "mailsplit -o.git/split mbox", ()),
    "mailinfo": (BASE, "mailinfo .git/m .git/p", ()),
    "merge-file": (THREE + "echo a >.git/a; echo b >.git/b; echo c >.git/c\n", "merge-file .git/a .git/b .git/c", ()),
    "rerere": (CONFLICT + "git merge -q clash || :; echo both >f3\n", "rerere", ()),
    "sparse-init": (BASE, "sparse-checkout init", ()),
    "alternates": (BASE, "clone -q --shared --bare . new.git", ()),
}
SCENARIOS |= WRITES
SED = "sed -i.bak '1s/^/more /'"
EDITOR = {name: SED for name in ("commit-verbose", "commit-large-editor", "merge-edit", "rebase-i-reword", "rebase-i-squash", "notes-editor", "notes-edit", "tag-edit", "history-reword")}
EDITOR |= {name: "echo message >" for name in ("tag-editor", "branch-description")}
# What those write that existed before.
WRITES |= {n: SCENARIOS[n] for n in ("commit", "commit-amend", "merge", "merge-squash", "merge-conflict", "merge-octopus", "merge-autostash", "merge-continue",
                                     "cherry-pick-conflict", "cherry-pick-continue", "revert", "rebase", "rebase-i", "rebase-merges", "rebase-conflict", "rebase-continue",
                                     "rebase-apply", "am", "am-3way-conflict", "notes", "tag", "server-info", "fast-import")}
STDIN = {"mailinfo": "From x\nFrom: A <a@b>\nSubject: subject\nDate: Thu, 1 Jan 1970 00:00:00 +0000\n\nbody\n---\n f3 | 1 +\n\ndiff --git a/f3 b/f3\n",
         "update-refs": "create refs/heads/a main\nupdate refs/heads/side main\ndelete refs/heads/gone\ncreate refs/heads/b main\n",
         "directories": "create refs/heads/a main\ncreate refs/heads/topic main\n",
         "fast-import": "blob\nmark :1\ndata 2\nx\ncommit refs/heads/imported\nmark :2\ncommitter C <c@d> 1 +0000\ndata 2\nc\nfrom refs/heads/main^0\nM 100644 :1 imported\n\n"}
# Those that end with another status than 0 without a fault.
STATUS = {"merge-conflict": 1, "cherry-pick-conflict": 1, "rebase-conflict": 1, "am-3way-conflict": 128, "rebase-i-conflict": 1, "am-stops": 128,
          "bisect-skip": 2, "merge-file": 1, "notes-merge": 1}
HOOK = "mkdir -p .git/hooks; cp child .git/hooks/%s\n"
SSH = "git config remote.origin.url host:$PWD/other.git\n"
TOPIC = BASE + "git commit -q -a -m three; git checkout -q side\n"
PUSH = SCENARIOS["push"][0]
FILTER = "mkdir -p .git/info; echo 'f2 filter=x' >.git/info/attributes; git config filter.x.smudge ./child; git config filter.x.clean cat\n"
PACK = {"GIT_TRACE2": "0"}
# A child that waits: setup, command, environment. "./child" says that it runs.
CHILDREN = {
    "alias": (BASE, "-c alias.x=!./child x", {}),
    "pager": (BASE, "-c core.pager=./child -c pager.log=true -p log", {"GIT_PAGER": "./child"}),
    "filter": (BASE + FILTER, "checkout -q -f side", {}),
    # Two files are filtered, as in the copy both look changed.
    "filter-ignoring": (BASE + FILTER, "checkout -q -f side", {"IGNORE_SIGINT": "1"}),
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
# What fails with several writers: "command: status: message".
LOCKED = accepting(r"Unable to create '[^']*\.lock': File exists|unable to lock|cannot lock ref|data is locked|gc is already running")
# Failures without a lock, seen in runs of upstream alone: git gc removes a directory of loose objects when another
# process is about to write to it (macOS may say EINVAL then), and two processes compact the tables of references.
RACES = accepting(r"unable to (?:write file \S*/objects/\w\w/(?:OID)+|create temporary file): (?:No such file or directory" + ("|Invalid argument" if MACOS else "") + r")|unable to compact stack: data concurrently modified|^pack-refs: 251: $")
# The end of `git log --remerge-diff` when an object of the merge cannot be written:
# upstream reads through a null pointer, ori stops at the same place. Only on the systems where that was seen.
REMERGE = {"darwin", "linux"}
REMERGE_PLACE = accepting(r"/tmp_objdir-remerge-diff-X/\w\w(?:/tmp_obj_X)?$")
REMERGE_BUG = accepting(r"^BUG: crates/gitcore/src/log_tree\.rs:\d+: no tree after the merge\n?", re.M)
REMERGE_END = accepting(r"(?:^|\n)error: (?:unable to create temporary file: [^\n]+|insufficient permission for adding an object to repository "
                        r"database \.git/objects/tmp_objdir-remerge-diff-X)\nBUG: [^\n]+\n?$")
# The message of `git gc` when repack or prune fails: upstream names the command from
# arguments that it has cleared. Only this line.
GC_NAME = accepting(r"^error: failed to run (?:repack|prune)$", re.M)
# Of upstream; programs of ori.
SCRIPTS = ("git-submodule", "git-merge-octopus", "git-merge-resolve", "git-merge-one-file")
RANDOM = [(accepting(p), r) for p, r in (
    (r"(ref_migration\.)\w{6}", r"\1X"),
    (r"(tmp_(?:obj|pack|idx|rev|mtimes|bitmap|midx|objdir-[a-z-]+)[-_]|(?:bulk_fsync|bitmap-ref-tips|tmp_graph)_)\w{6}", r"\1X"),
    (r"^(new\.git/t)\w{6}$", r"\1X"), (r"(info/(?:refs|packs)_)\w{6}$", r"\1X"), (r"(\.tmp-)\d+(-)", r"\1N\2"), (r"(0x[0-9a-f]{12}-0x[0-9a-f]{12}-)[0-9a-f]{8}", r"\1X"),
    (r"(0x[0-9a-f]{12}-0x[0-9a-f]{12}-[^.]*)\.temp\.\w{6}", r"\1.temp.X"), (r"\.(ref|log)\.temp\.\w{6}", r".\1.temp.X"),
    (r"(\.git/(?:.*/)?[a-z-]*[._](?:tmp|temp)[._-]?)\w{6}$", r"\1X"),
    (r"(\.git/(?:modules/\w+/)?)t\w{6}$", r"\1tX"), (r"((?:^|/)sed)\w{6}$", r"\1X"), (r"(git-interpret-trailers-)\w{6}$", r"\1X"), (r"(/sharedindex_)\w{6}$", r"\1X"), (r"(/(?:next-index-|index\.stash\.))\d+", r"\1N"),
    (r"(\.git/(?:.*/)?fast_import_crash_)\d+$", r"\1N"))]
# The same within messages.
TEMPORARY = (accepting(r"(\btmp_(?:obj|pack|idx|rev|mtimes|bitmap|midx|objdir-[a-z-]+)[-_]|\b(?:bulk_fsync|bitmap-ref-tips|tmp_graph)_)\w{6}\b"), r"\1X")
MESSAGES = [TEMPORARY, *((accepting(p), r) for p, r in (
    (r"(git-interpret-trailers-|\.temp\.)\w{6}\b", r"\1X"), (r"(\.git/(?:objects/)?info/(?:refs|packs)_)\w{6}(?=')", r"\1X"), (r"(\.git/(?:.*/)?sed)\w{6}(?=: )", r"\1X"), (r"(\.git/fast_import_crash_)\d+\b", r"\1N")))]
# What the report of a crash of fast-import has of the time and of the processes.
CRASH = accepting(r"(?:^|/)fast_import_crash_\d+$")
REPORT = [TEMPORARY, *((accepting(p, re.M), r) for p, r in (
    (r"^(    fast-import process: )\d+$", r"\1N"), (r"^(    parent process     : )\d+$", r"\1N"), (r"^(    at )\d{4}-\d\d-\d\d \d\d:\d\d:\d\d [+-]\d{4}$", r"\1TIME")))]


# Of a result, which has the messages and the content of files as well.
FIELDS = "status", "wrong", "left", "after"


def numbered(steps):
    """Each step with the count of the same ones before, that of a write or read since the last other step of the file."""
    count, others, found = collections.Counter(), collections.Counter(), []
    for step in steps:
        epoch = others[step[1]] if step[0] in ("write", "read") else 0
        others.update(step[1:] if step[0] not in ("write", "read") else ())
        count[step, epoch] += 1
        found.append((*step, epoch, count[step, epoch]))
    return found


def documented(title, key, result, reference, problems, system=sys.platform):
    """Whether the two results differ in the end of --remerge-diff, or in the name of a command that git gc could not
    run, and in nothing else. The results are the exit status, violations, what is left, what follows, the messages and
    the content of files."""
    if title.split("/")[0] in ("gc", "listing gc"):
        (named, names), others = GC_NAME.subn("error: failed to run (null)", result[4]), reference[4].count("failed to run (null)")
        return names == others == 1 and named == reference[4] and result[:4] == reference[:4] and result[5:] == reference[5:] and len(problems) == 1
    messages, expected = (re.sub(r"(/tmp_objdir-remerge-diff-)\w{6}", r"\1X", x[4]) for x in (result, reference))
    text, bugs = REMERGE_BUG.subn("", messages)
    return (system in REMERGE and title.split("/")[0] == "remerge-diff" and key[0] in ("create", "mkdir") and bool(REMERGE_PLACE.search(key[1]))
            and (result[0], reference[0]) == (-signal.SIGABRT, -signal.SIGSEGV) and len(problems) == 1
            and result[1:4] == reference[1:4] and result[5] == reference[5]
            and bugs == 1 and text.strip() == expected.strip() and bool(REMERGE_END.search(messages)))


def stable(path, patterns=RANDOM):
    for pattern, by in patterns:
        path = pattern.sub(by, path)
    return path


def differing(name, one, other):
    """How the content of a file, or a list of the reports of crashes, differs from that of upstream."""
    if not isinstance(one or other, list):
        return [f"{name}: {one!r:.300}, upstream {other!r:.300}"]
    lines = list(difflib.unified_diff(*("\n".join(x or ()).split("\n") for x in (other, one)), lineterm="", n=0))[2:]
    return [f"{name}: {len(one or ())} reports, upstream {len(other or ())}", *(f"{name}: {line}" for line in lines if line[0] != "@")]


def lost_updates(updates, kept, versions):
    """How many of the updates [(begin, end, old, new)] did not stay, and those for which a stale packed-refs is not
    shown to be the cause: while another update ran, a version of the file with the lost value, or with one added to it,
    replaced the one with the old value of that update, or one like it, with the same inode, size and second. The other
    one need not have the old value of the lost one: it may have got its own from what the lost one had replaced.
    versions: [(begin, end, identity, value)] in their order."""
    added, unexplained, places, like = collections.defaultdict(list), [], collections.defaultdict(list), collections.defaultdict(list)
    for update in updates:
        added[update[2]].append(update[3])
    for i, (_, _, identity, value) in enumerate(versions):
        places[value].append(i)
        like[identity].append(i)
    lost = [update for update in sorted(updates) if update[3] not in kept]
    for update in lost:
        values, more = {update[3]}, [update[3]]
        while more:
            new = [value for value in added[more.pop()] if value not in values]
            values.update(new)
            more += new
        if not any(j > i and versions[j][3] in values and versions[j][0] <= other[1] and versions[j][1] >= other[0]
                   and versions[i + 1][1] >= other[0]
                   for other in updates if other is not update for i in places[other[2]] for j in like[versions[i][2]]):
            unexplained.append(update)
    return len(lost), unexplained


# Seconds: for the command under a fault, for each other one (what follows, the writers), for the preparation; until a child
# runs; until a command that got a signal has ended, and until it at least rests; until all it started have ended.
LIMITS = {"command": 180, "other": 300, "setup": 900, "child": 180, "signal": 15, "rest": 40, "end": 20}


# When in a second a run begins that is to stay within it; how often a step is looked for, twice that in another
# sequence than the usual one; how many recordings at most show which is the usual one.
START, TRIES, RECORDINGS = 0.02, 10, 9


def at_index(steps):
    """The steps at the lock of an index, which depend on the second."""
    return [step for step in steps if step[0] != "write" and any(path.endswith("index.lock") for path in step[1:])]


# Of --listing. The packed value of "older" is not its loose one.
READS = {"opendir", "readdir", "open", "read"}
LIST = OTHER + """
git branch alpha main~1; git branch older main; git pack-refs --all; git update-ref refs/heads/older main~1; git branch zeta side
git branch topic/one main~1; git branch topic/two side; git update-ref refs/heads/main main~1; git update-ref refs/heads/main side; git tag v2 side
git update-ref ORIG_HEAD main~1; git update-ref AUTO_MERGE main^{tree}; git update-ref BISECT_HEAD side
"""
# name: command, further repositories, whether it writes
LISTING = {
    "for-each-ref": ("for-each-ref", (), False),
    "root-refs": ("for-each-ref --include-root-refs", (), False),
    "show-ref": ("show-ref", (), False),
    "pack-refs": ("pack-refs --all --prune", (), True),
    "gc": ("gc -q", (), True),
    "fetch": ("fetch -q --prune", ("other.git",), True),
}
# What another process does. {last} and {next} are the references that upstream opened last before the step, and opens next.
CHANGES = {
    "update-last": "update-ref {last} refs/tags/v1^{{commit}}", "update-next": "update-ref {next} refs/tags/v1^{{commit}}",
    "delete-last": "update-ref -d {last}", "delete-next": "update-ref -d {next}",
    "create": "branch topic/new main", "pack-refs": "pack-refs --all --prune",
}


class Limit(Exception):
    """A time limit was met. What was going to be compared then is "not compared", whatever the other side does."""
    def __init__(self, program, command, seconds, limit, state=""):
        super().__init__()
        self.side = self.program = program
        self.what = {"reason": "limit", "program": program, "command": command, "seconds": round(seconds, 1), "limit": limit, "state": state}

    def reason(self, side=None):
        return {"side": side or self.side, **self.what}


def told(reason):
    if reason["reason"] == "limit":
        return (f"{reason['side']}: {reason['command']} (of {reason['program']}) met the limit of {reason['limit']} s after {reason['seconds']} s"
                + (f", {reason['state']}" if reason["state"] else ""))
    return f"{reason['side']}: {reason['reason']}: " + "; ".join(reason["tries"])


def finish(p, data, limit, program, command):
    """Output and messages of a process that leads its own group; all of the group end with it if it meets the limit."""
    begin = time.monotonic()
    try:
        return p.communicate(data, limit)
    except subprocess.TimeoutExpired:
        ended = p.poll()
        try:
            os.killpg(p.pid, signal.SIGKILL)
        except (ProcessLookupError, PermissionError):
            pass
        try:
            p.communicate(timeout=10)
        except subprocess.TimeoutExpired:
            # A process that left the group has them.
            for pipe in filter(None, (p.stdin, p.stdout, p.stderr)):
                pipe.close()
        raise Limit(program, command, time.monotonic() - begin, limit, "" if ended is None else f"ended with {ended}, but its output is open") from None


def processes(group):
    """State and seconds of CPU of each process of a group."""
    found = {}
    if MACOS:
        for line in subprocess.run(["ps", "-axo", "pid=,pgid=,state=,time="], capture_output=True, text=True).stdout.splitlines():
            pid, of, state, spent = line.split()
            if int(of) == group:
                minutes, seconds = spent.rsplit(":", 1)
                found[int(pid)] = state[0], sum(int(x) * 60 ** (i + 1) for i, x in enumerate(reversed(minutes.split(":")))) + float(seconds)
    else:
        for file in Path("/proc").glob("[0-9]*/stat"):
            try:
                fields = file.read_text().rpartition(")")[2].split()
            except OSError:
                continue
            if int(fields[2]) == group:
                found[int(file.parent.name)] = fields[0], (int(fields[11]) + int(fields[12])) / os.sysconf("SC_CLK_TCK")
    return {pid: x for pid, x in found.items() if x[0] != "Z"}


class Implementation:
    """Its programs, set up so that the children that a shell starts are watched as well."""
    def __init__(self, name, prefix, exec_path, tmp, library):
        self.name, self.library = name, library
        self.dir = tmp / f"bin-{name}"
        self.dir.mkdir()
        wanted = {f.name: f for f in exec_path.iterdir() if f.is_file()} if name != "upstream" else {
            program: prefix / program for program in ("git-remote-http", "git-sh-setup", "git-sh-i18n", "git-sh-i18n--envsubst", *SCRIPTS)}
        wanted["git"] = prefix / "git"
        copies, self.digests = {}, {}
        for program, file in sorted(wanted.items()):
            # Most names are links to one program.
            info = file.stat()
            first = copies.setdefault((info.st_dev, info.st_ino), program)
            if first == program:
                subprocess.run([*CLONE, file.resolve(), self.dir / program], check=True)
                self.digests[program] = hashlib.sha256((self.dir / program).read_bytes()).hexdigest()
            else:
                os.link(self.dir / first, self.dir / program)
                self.digests[program] = self.digests[first]
        for program in SCRIPTS if name == "upstream" and MACOS else ():
            # The system's shell drops the variable of the library.
            script = self.dir / program
            first, rest = script.read_text().split("\n", 1)
            script.write_text(f"{first}\nexport DYLD_INSERT_LIBRARIES=$FAULT_LIBRARY\n{rest}")
        for program in ("git-receive-pack", "git-upload-pack"):
            (self.dir / program).unlink(missing_ok=True)
        for program in ("receive-pack", "upload-pack"):
            wrapper = self.dir / f"git-{program}"
            load = "DYLD_INSERT_LIBRARIES=$FAULT_LIBRARY " if MACOS else ""
            wrapper.write_text(f'#!/bin/sh\n{load}exec "{self.dir}/git" {program} "$@"\n')
            wrapper.chmod(0o755)
        # Written before there are threads: Linux does not run a file that a process has open for writing, and one that
        # another thread is starting has all files of this one.
        (self.dir / "ignoring").write_text(f"#!/bin/sh\ntrap '' INT\nexec {self.dir}/git \"$@\"\n")
        (self.dir / "ignoring").chmod(0o755)

    def env(self, home, extra=()):
        return {**ENV, "PATH": f"{self.dir}:/usr/bin:/bin:/usr/sbin:/sbin", "GIT_EXEC_PATH": str(self.dir), "HOME": str(home),
                "GIT_CONFIG_GLOBAL": "/dev/null", **FSYNC, **dict(extra)}


class Harness:
    def __init__(self, args):
        self.args = args
        self.tmp = Path(tempfile.mkdtemp(prefix="ori-faults-")).resolve()
        # On Linux a program that starts the command.
        self.library, self.control = self.tmp / "observer", self.tmp / "control"
        # Where the parallel writers work. A process takes the packed-refs it has read for the current one if inode, size
        # and second are the same. ext4 gives a new file the inode of one just deleted, so that upstream alone loses
        # about one of 1000 updates of a reference there; tmpfs does not, and so each lost one is a finding.
        self.shared = self.tmp if MACOS else Path(tempfile.mkdtemp(prefix="ori-faults-", dir="/dev/shm"))
        subprocess.run(["cc", "-O1", "-Wall", *(["-dynamiclib", *UNPROTECTED] if MACOS else []), "-o", self.library, HERE / OBSERVER], check=True)
        subprocess.run(["cc", "-O1", "-Wall", "-o", self.control, HERE / "control.c"], check=True)
        if not MACOS:
            subprocess.run(["cc", "-O1", "-Wall", "-static", "-DRAW", "-o", self.tmp / "control-raw", HERE / "control.c"], check=True)
        upstream, ori = Path(args.upstream), Path(args.ori)
        self.upstream = Implementation("upstream", upstream, upstream, self.tmp, self.library)
        self.ori = Implementation("ori", ori / "bin", ori / "libexec/git-core", self.tmp, self.library)
        self.count, self.results, self.done, self.editor = 0, None, set(), {}
        self.limits, self.uncompared = dict(LIMITS), 0
        # Runs at the same time that look for other sequences; they mostly wait.
        self.lookers = max(args.jobs, 4)
        self.reading = False
        if args.results:
            self.open_results(Path(args.results))

    def remove(self):
        for directory in {self.tmp, self.shared}:
            shutil.rmtree(directory, ignore_errors=True)

    def open_results(self, directory):
        build = {
            "harness": {f: hashlib.sha256((HERE / f).read_bytes()).hexdigest() for f in ("run.py", OBSERVER, "control.c", "list.c", "listing.tsv", "../patterns.py")},
            "options": {k: v for k, v in vars(self.args).items() if k not in ("results", "ori", "upstream", "all", "jobs", "verbose") and not (k == "hash" and self.args.all)},
        }
        for impl in (self.upstream, self.ori):
            version = subprocess.run(["git", "version", "--build-options"], env=impl.env(self.tmp), executable=impl.dir / "git", capture_output=True, text=True)
            build[impl.name] = {"version": version.stdout, "programs": impl.digests}
        directory.mkdir(parents=True, exist_ok=True)
        file, results = directory / "build.json", directory / "results.jsonl"
        if file.exists():
            before = json.loads(file.read_text())
            differing = [k for k in build if before.get(k) != build[k]]
            if differing:
                self.remove()
                sys.exit(f"{directory} has the results of another run: other {', '.join(differing)}")
        elif results.exists():
            self.remove()
            sys.exit(f"{results} exists without {file}")
        else:
            file.write_text(json.dumps(build, indent=1) + "\n")
        if results.exists():
            # What a run left that did not complete its last part is dropped.
            lines, kept = results.read_text().splitlines(True), 0
            for number, line in enumerate(lines, 1):
                record = json.loads(line) if line.endswith("\n") else {}
                if record.get("kind") == "part":
                    self.done.add(record["part"])
                    kept = number
            results.write_text("".join(lines[:kept]))
        self.results = open(results, "a")

    def record(self, kind, **what):
        if self.results:
            binaries = {f"{i.name}_git": i.digests["git"] for i in (self.upstream, self.ori)}
            self.results.write(json.dumps({"kind": kind, "hash": self.args.hash, **what, **binaries}) + "\n")
            self.results.flush()

    def not_compared(self, kind, title, reasons, **what):
        """Neither equal nor a finding, but the exit status is not 0."""
        self.uncompared += 1
        self.record(kind, title=title, finding=[], not_compared=reasons, **what)
        for reason in reasons:
            print(f"    NOT COMPARED {told(reason)}")
        sys.stdout.flush()

    def guarded(self, kind, title, run):
        """The findings of run(). If a limit is met where nothing can be said without the command, all of it is not compared."""
        try:
            return run()
        except Limit as limit:
            print(f"{title}:")
            self.not_compared(kind, title, [limit.reason()])
            return 0

    def all(self):
        """Every part once; whether there are findings, or parts missing or not compared."""
        faults = ",".join(f for f in FAULTS if f != "KILL")
        names = [n for n in self.args.scenarios or SCENARIOS if n in SCENARIOS]
        cases = [n for n in self.args.scenarios or CHILDREN if n in CHILDREN]
        parts = [("controls", "sha1", self.listing_controls if self.args.listing else self.controls)]
        every, only = self.args.every, self.args.hash
        if self.args.listing:
            parts += [(part, algorithm, run) for algorithm in ("sha1", "sha256") for part, run in self.listing_parts()]
        for algorithm in () if self.args.listing else ("sha1", "sha256"):
            for name in names:
                for formats in self.args.formats.split(","):
                    parts.append((f"KILL {name} {formats}", algorithm, lambda n=name, f=formats: self.scenario(n, f, ["KILL"], 1)))
                    parts.append((f"others {name} {formats}", algorithm, lambda n=name, f=formats: self.scenario(n, f, faults.split(","), every)))
                    if name in WRITES:
                        parts.append((f"contents {name} {formats}", algorithm, lambda n=name, f=formats: self.written(n, f)))
            for name in cases:
                parts.append((f"children {name}", algorithm, lambda n=name: self.children([n])))
            parts.append(("parallel", algorithm, self.parallel))
            if not MACOS:
                parts.append(("stale packed-refs", algorithm, self.stale))
        share, shares = map(int, (self.args.share or "1/1").split("/"))
        # They keep their numbers in the whole.
        mine = set(divide.shares("listing" if self.args.listing else "faults", [f"{algorithm} {part}" for part, algorithm, _ in parts], shares)[share - 1])
        selected = [p for p in enumerate(parts, 1) if f"{p[1][1]} {p[1][0]}" in mine and only in (None, p[1][1])]
        # What there is to do, for who adds up the shares.
        (Path(self.args.results) / "parts.json").write_text(json.dumps({"of": len(parts), "parts": [f"{algorithm} {part}" for _, (part, algorithm, _) in selected]}))
        for number, (part, algorithm, run) in selected:
            part = f"{algorithm} {part}"
            if part in self.done:
                continue
            print(f"[{number}/{len(parts)}] {part}", flush=True)
            self.args.hash = algorithm
            before, findings = self.uncompared, int(run())
            self.record("part", part=part, findings=findings, not_compared=self.uncompared - before)
        self.results.close()
        records = [json.loads(line) for line in open(self.results.name)]
        findings = {r["part"]: r["findings"] for r in records if r["kind"] == "part" and r["findings"]}
        uncompared = {r["part"]: r["not_compared"] for r in records if r["kind"] == "part" and r["not_compared"]}
        count = collections.Counter(r["kind"] for r in records)
        done = {r["part"] for r in records if r["kind"] == "part"}
        missing = [n for n, (part, algorithm, _) in selected if f"{algorithm} {part}" not in done]
        if self.args.listing:
            print(f"{count['listing']} changes while listing")
        print(f"{len(selected) - len(missing)} of the {len(selected)} parts to do; {len(done)} of {len(parts)} parts are in {self.args.results}: {count['fault']} faults, {count['signal']} signals to waiting commands, "
              f"{count['parallel']} runs of parallel writers; {sum(uncompared.values())} not compared {uncompared or ''}; {sum('known' in r for r in records)} known differences; {sum(findings.values())} findings {findings or ''}")
        print(f"ori: {self.ori.digests['git']}")
        return bool(findings or missing or uncompared)

    def written(self, name, formats):
        """A scenario with --contents."""
        self.args.contents = True
        try:
            return self.scenario(name, formats, ["EIO", "ENOSPC"], 1)
        finally:
            self.args.contents = False

    def git(self, repo, *args, impl=None, input=None):
        impl = impl or self.upstream
        p = subprocess.Popen(["git", *args], cwd=repo, env=impl.env(repo.parent), stdin=subprocess.DEVNULL if input is None else subprocess.PIPE,
                             stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, errors="replace", start_new_session=True)
        out, err = finish(p, input, self.limits["other"], impl.name, " ".join(["git", *args]))
        return subprocess.CompletedProcess(args, p.returncode, out, err)

    def prepare(self, name, setup, formats, others):
        """The repository before the command: always at the same path when it is used."""
        self.count += 1
        base = self.tmp / f"base-{self.count}-{name}"
        base.mkdir()
        script = "set -e\n" + setup + CONFIG
        env = {**self.upstream.env(self.tmp), "GIT_DEFAULT_REF_FORMAT": formats, "GIT_DEFAULT_HASH": self.args.hash,
               "OTHER_HASH": {"sha1": "sha256", "sha256": "sha1"}[self.args.hash]}
        p = subprocess.Popen(["sh", "-c", script, "sh", *others], cwd=base, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, start_new_session=True)
        out, err = finish(p, None, self.limits["setup"], self.upstream.name, f"setup of {name}")
        if p.returncode:
            sys.exit(f"{name}: setup failed\n{out}{err}")
        # An index has racy entries as long as the second of its files goes on.
        time.sleep(1 + START - time.time() % 1)
        return base

    def begin(self, phase, hold, target):
        """Waits for this part of a second; None is at once."""
        if phase is not None:
            time.sleep((phase - time.time()) % 1)

    def copy(self, base, below=None):
        self.count += 1
        top = (below or self.tmp) / f"case-{self.count}"
        top.mkdir()
        subprocess.run([*CLONE_TREE, base, top / "repo"], check=True)
        places = ("*.git/config", ".git", "gitdir", "modules/**/config")
        for file in {f for place in places for f in (top / "repo").rglob(place) if f.is_file()}:
            text = file.read_text()
            if str(base) in text:
                file.write_text(text.replace(str(base), str(top / "repo")))
        return top / "repo"

    def run(self, repo, impl, command, stdin, target=0, action=0, sticky=0, phase=None, hold=0, change=None):
        """Exit status, messages and the steps [(operation, path, path)]. hold is a step that waits for the next second, or two of them."""
        top = repo.parent
        state, log = top / "state", top / "log"
        state.write_bytes(struct.pack("IIiIII", 0, target, action, sticky, *(hold if isinstance(hold, tuple) else (hold, 0))))
        log.write_bytes(b"")
        env = impl.env(top, {"FAULT_STATE": state, "FAULT_LOG": log, "FAULT_ROOT": repo, **self.editor})
        if self.reading:
            env["FAULT_READS"] = "1"
        held = top / "held"
        if change:
            env["FAULT_HELD"] = held
        program = impl.dir / "git" if command[0] == "git" else command[0]
        if MACOS:
            env |= {"FAULT_LIBRARY": self.library, "DYLD_INSERT_LIBRARIES": self.library}
        else:
            env["FAULT_PROGRAM"], program = program, self.library
        env = {k: str(v) for k, v in env.items()}
        self.begin(phase, hold, target)
        p = subprocess.Popen(command, cwd=repo, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                             executable=str(program), start_new_session=True)
        failed = []
        if change:
            def other():
                while p.poll() is None and not held.exists():
                    time.sleep(0.002)
                if held.exists():
                    try:
                        change()
                    except Limit as limit:
                        failed.append(limit)
                    (top / "held.go").touch()

            thread = threading.Thread(target=other)
            thread.start()
        try:
            out, err = finish(p, stdin.encode(), self.limits["command"], impl.name, " ".join(command))
        finally:
            if change:
                thread.join()
        if failed:
            raise failed[0]
        steps = []
        for line in log.read_text().splitlines():
            number, _, op, *paths = line.split("\t")
            if number == "error":
                sys.exit(f"{command}: the steps cannot be observed: {line}")
            steps.append((int(number), op, *(stable(os.path.relpath(p, repo)) if p else "" for p in paths)))
        steps.sort()
        return p.returncode, (out + err).decode(errors="replace").replace(str(repo), "."), [s[1:] for s in steps]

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

    def reports(self, repo):
        """The reports of crashes of fast-import, all that have the same name but for the number."""
        found = collections.defaultdict(list)
        for file in repo.rglob("fast_import_crash_*"):
            if CRASH.search(file.name):
                found[stable(str(file.relative_to(repo)))].append(stable(file.read_text(errors="replace").replace(str(repo), "."), REPORT))
        return {name: sorted(texts) for name, texts in found.items()}

    def contents(self, repo, text):
        """The index, the messages and the files of the repository, without its objects."""
        # What lists references shows their values.
        found = {"messages": stable(text, MESSAGES) if self.reading else re.sub(r"\b[0-9a-f]{7,64}\b", "OID", stable(text, MESSAGES)), "index": self.git(repo, "ls-files", "--stage").stdout}
        for file in repo.rglob("*"):
            name = str(file.relative_to(repo))
            if file.is_file() and not re.search(r"\.git/(.*/)?(objects|reftable|refs|logs)/|index|\.git/config$|\.bak$", name) and not CRASH.search(name):
                found[stable(name)] = file.read_bytes().replace(str(repo).encode(), b".").decode(errors="replace")
        return found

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

    def scenario(self, name, formats, faults=None, every=None):
        setup, command, others = SCENARIOS[name]
        command, stdin = ["git", *command.split()], STDIN.get(name, "")
        self.editor = {"GIT_EDITOR": EDITOR[name]} if name in EDITOR else {}
        return self.guarded("start", f"{name}/{formats}", lambda: self.examine(
            f"{name}/{formats}", self.prepare(f"{name}-{formats}", setup, formats, others), command, stdin, [".", *others], [self.upstream, self.ori], faults, every))

    def examine(self, title, base, command, stdin, repos, impls, faults=None, every=None):
        faults, every = faults or self.args.faults.split(","), every or self.args.every
        repo = self.copy(base)
        old = {}
        for r in repos:
            listed = self.git(repo / r, "rev-list", "--objects", "--all", "HEAD").stdout
            old[r] = self.refs(repo / r), "".join(line.split()[0] + "\n" for line in listed.splitlines())
        shutil.rmtree(repo.parent)

        expected = STATUS.get(title.split("/")[0], 0)
        traces, new, extra, usual = {}, {}, {}, {}
        for impl in impls:
            repo = self.copy(base)
            try:
                status, text, steps = self.run(repo, impl, command, stdin, phase=START)
                if status != expected:
                    print(f"{title}: {impl.name} fails without a fault: {status} {text}")
                    self.record("start", title=title, finding=[f"{impl.name}: status {status}"], messages=text)
                    return 1
                traces[impl] = steps
                new[impl] = {r: self.refs(repo / r) for r in repos}
                # Values on the way, such as the commits of a rebase.
                log = self.git(repo, "log", "--all", "--reflog", "--format=%H").stdout
                extra[impl] = {"HEAD", *log.split()}
                usual[impl] = self.follow(repo, repos)
            except Limit as limit:
                limit.side = impl.name
                raise
            finally:
                shutil.rmtree(repo.parent, ignore_errors=True)

        findings, uncompared = 0, self.uncompared
        # The number of writes and reads does not matter.
        visible = lambda steps: [step for step in steps if step[0] not in ("write", "read")]
        order = {impl: visible(steps) for impl, steps in traces.items()}
        recorded = {impl: [traces[impl]] for impl in impls}
        # Whether a refreshed index is written depends on the second in which its files changed:
        # repeated, both must have the same steps once. With an index, one recording is not enough to
        # know the usual ones: they are those of most runs of both programs, of three at least.
        seen = {impl: [order[impl]] for impl in impls}
        slow, differs = None, False
        indexed = any(at_index(steps) for steps in traces.values())
        while len(impls) == 2:
            count, runs = {steps: [seen[impl].count(list(steps)) for impl in impls] for steps in map(tuple, seen[impls[1]])}, len(seen[impls[1]])
            usually = max(count, key=lambda steps: min(count[steps]))
            differs = not min(count[usually])
            if runs == RECORDINGS or (runs == 5 if differs else not indexed or runs >= 3 and 2 * min(count[usually]) > runs):
                break
            try:
                for impl in impls:
                    repo = self.copy(base)
                    recorded[impl].append(self.run(repo, impl, command, stdin, phase=START)[2])
                    seen[impl].append(visible(recorded[impl][-1]))
                    shutil.rmtree(repo.parent)
            except Limit as limit:
                shutil.rmtree(repo.parent, ignore_errors=True)
                slow = limit.reason()
                break
        if slow:
            print(f"{title}: the steps differ at first, and could not be repeated")
            self.not_compared("order", title, [slow], **{i.name: order[i] for i in impls})
        elif differs:
            findings += 1
            print(f"{title}: the steps differ")
            self.record("order", title=title, finding=["the steps differ"], **{i.name: order[i] for i in impls})
            for line in list(difflib.unified_diff(*([" ".join(s) for s in order[i]] for i in impls), "upstream", "ori", lineterm="", n=1))[2:]:
                print(f"    {line}")

        elif len(seen[impls[0]]) > 1:
            if any(steps != list(usually) for impl in impls for steps in seen[impl]):
                self.record("order", title=title, finding=[], attempts={i.name: seen[i] for i in impls})
            traces = {impl: recorded[impl][seen[impl].index(list(usually))] for impl in impls}

        # Each sequence with the step that has to wait for the next second, 0 for the usual one.
        sequences, looked = [{impl: (0, traces[impl]) for impl in impls}], 0
        if len(impls) == 2 and not slow and not differs and not self.reading and (self.args.only or every <= len(traces[impls[1]])) and at_index(traces[impls[1]]):
            try:
                others, failures, looked = self.other_sequences(title, base, command, stdin, impls, expected, traces)
                sequences += others
                findings += failures
            except Limit as limit:
                self.not_compared("order", title, [limit.reason()])
        name, formats = (*title.split("/"), "")[:2]
        wanted = self.args.sequences.get(title, self.args.sequences.get(name, 0))
        if len(sequences) < wanted:
            print(f"{title}:")
            self.not_compared("order", title, [{"side": "both", "reason": "fewer sequences at the index than expected", "tries": [f"{len(sequences)} of {wanted}"]}])

        # The number of a step depends on that of the writes, so what is selected are the
        # same steps, not the same numbers.
        work = []
        for which, sequence in enumerate(sequences):
            selected = None
            for impl in reversed([i for i in impls if i in sequence]):
                trace = sequence[impl][1]
                steps = list(enumerate(numbered(trace), 1))
                # Up to the first other step at the index, the other sequences are the first one.
                usually, here = at_index(traces[impl]), 0
                for first, step in enumerate(trace, 1) if which else ():
                    if step in at_index([step]):
                        if usually[here:here + 1] != [step]:
                            break
                        here += 1
                else:
                    first = 1
                selected = selected or {key for number, key in steps if number >= first and (self.args.only or number % every == 0 or which and number == first)}
                before = ("",)
                for number, key in steps:
                    # A signal between emptying and writing a file shows the empty one.
                    emptied = key[0] == "write" and before[:2] == ("truncate", key[1])
                    before = key
                    for fault in faults:
                        ops = FAULTS[fault][2]
                        if number < first or self.args.contents and (key[0] != "write" or "/objects/" in key[1] or "index" in key[1]):
                            continue
                        if self.reading and key[0] not in READS:
                            continue
                        if (self.reading or ops is None or key[0] in ops or emptied) and key in selected:
                            work.append((impl, number, (which, key), fault))

        total = None
        if self.args.only:
            total, work, unmet = self.chosen(title, work, sequences, impls)
            if unmet:
                print(f"{title}:")
                self.not_compared("selection", title, [{"side": "both", "reason": "named, but there is no such fault", "tries": [json.dumps(line) for line in unmet]}])

        def one(item):
            """The result, or None and why there is none; and what the tries before it met instead of the step."""
            impl, number, (which, key), fault = item
            hold, trace = sequences[which][impl]
            action, sticky, _ = FAULTS[fault]
            repo, tries = self.copy(base), []
            try:
                while True:
                    status, text, steps = self.run(repo, impl, command, stdin, number, action, sticky, START if tries or which else None, hold)
                    met = numbered(steps)[number - 1:number]
                    if met == [key] and at_index(steps[:number]) == at_index(trace[:number]):
                        break
                    # Another step got the number, since an index was written or not (see above).
                    tries.append(f"status {status}, " + (f"the step was {' '.join(met[0][:2])}" if met else f"only {len(steps)} steps") + (" after other steps at the index" if met == [key] else ""))
                    if len(tries) == TRIES * (2 if which else 1):
                        return None, {"side": impl.name, "reason": "not reached again", "tries": tries}, tries
                    shutil.rmtree(repo.parent)
                    repo = self.copy(base)
                wrong = self.judge(repo, repos, old, new[impl], extra[impl], status)
                left, content = self.leftovers(repo), {**(self.contents(repo, text) if self.args.contents or self.reading else {}), **self.reports(repo)}
                return (status, wrong, left, self.follow(repo, repos), text, content), None, tries
            except Limit as limit:
                return None, limit.reason(impl.name), tries
            finally:
                shutil.rmtree(repo.parent, ignore_errors=True)

        results, attempts, why = collections.defaultdict(dict), collections.defaultdict(lambda: collections.defaultdict(list)), collections.defaultdict(list)

        def attempt(impl, number, key, fault, made):
            result, reason, tries = made
            attempts[key, fault][impl.name].append({**(dict(zip(FIELDS, result[:4])) if result else {"reason": reason}), **({"tries": tries} if tries else {})})
            return result

        with cf.ThreadPoolExecutor(self.args.jobs) as pool:
            for (impl, number, key, fault), made in zip(work, pool.map(one, work)):
                results[key, fault][impl] = number, attempt(impl, number, key, fault, made)
                if made[1]:
                    why[key, fault].append(made[1])
        # A process whose child dies gets SIGPIPE or not, depending on the time: an outcome that differs
        # is tried again, and both must have the same one once. A wrong state stays a finding.
        outcome = lambda result: result[:1] + result[2:4] + result[5:]
        for (key, fault), found in results.items():
            if why[key, fault]:
                continue
            seen = {impl: [found[impl][1]] for impl in found}
            while len(seen) == 2 and not (same := [(a, b) for a in seen[impls[0]] for b in seen[impls[1]] if outcome(a) == outcome(b)]):
                if why[key, fault] or max(len(x) for x in attempts[key, fault].values()) == 5:
                    break
                for impl in impls:
                    made = one((impl, found[impl][0], key, fault))
                    if result := attempt(impl, found[impl][0], key, fault, made):
                        seen[impl].append(result)
                    elif made[1]["reason"] == "limit":
                        why[key, fault].append(made[1])
            if len(seen) == 2 and same:
                for impl, pair in zip(impls, same[0]):
                    found[impl] = found[impl][0], (pair[0], list(dict.fromkeys(w for r in seen[impl] for w in r[1])), *pair[2:])
        cases, alone, shared, known, repeated = collections.Counter(), 0, 0, 0, 0
        subject = impls[-1]
        for (place, fault), found in results.items():
            if subject not in found:
                continue
            cases[fault] += 1
            which, key = place
            number, result = found[subject]
            made = attempts[place, fault]
            # The result is that of the last ones; those before it are kept as well.
            several = {"attempts": made} if any(len(x) > 1 or "tries" in x[0] for x in made.values()) else {}
            repeated += sum(len(x.get("tries", ())) for a in made.values() for x in a)
            what = {**({"sequence": which} if which else {}), **{i.name: dict(zip((*FIELDS, "messages"), found[i][1])) for i in impls if i in found and found[i][1]}}
            for i in impls:
                if i in found and found[i][1] and (reports := [x for value in found[i][1][5].values() if isinstance(value, list) for x in value]):
                    what[i.name]["reports"] = reports
            if why[place, fault]:
                print(f"{title}: {fault} at step {number}: {' '.join(map(str, key[:-2]))}")
                self.not_compared("fault" if len(impls) == 2 else "control", title, why[place, fault], fault=fault, step=number, operation=key, **several, **what)
                continue
            status, wrong, left, after, text, content = result
            problems, reference = [f"WRONG {w}" for w in wrong], None
            if len(impls) == 2 and impls[0] in found:
                _, reference = found[impls[0]]
                problems = [p for p in problems if p[6:] not in reference[1]]
                shared += len(wrong) - len(problems)
                if status != reference[0]:
                    problems.append(f"exit status {status}, upstream {reference[0]}")
                if left != reference[2]:
                    # Several can have the same name without what is random in it.
                    problems += [f"left behind: {x}" for x in (collections.Counter(left) - collections.Counter(reference[2])).elements()]
                    problems += [f"not left behind: {x}" for x in (collections.Counter(reference[2]) - collections.Counter(left)).elements()]
                for name in sorted({*content, *reference[5]}):
                    if content.get(name) != reference[5].get(name):
                        problems += differing(name, content.get(name), reference[5].get(name))
                if after != reference[3]:
                    problems.append(f"afterwards {after}, upstream {reference[3]}")
            elif len(impls) == 2:
                alone += 1
            if reference is None and after != usual[subject] and re.search(r"=(?!0)", after.replace("status=0", "")):
                problems.append(f"WRONG afterwards {after}")
            accepted = problems if reference and documented(title, key, found[subject][1], reference, problems) else []
            if accepted:
                known, problems = known + 1, []
            self.record("fault" if len(impls) == 2 else "control", title=title, fault=fault, step=number, operation=key, finding=problems, **({"known": accepted} if accepted else {}), **several, **what)
            if problems or self.args.verbose and wrong:
                findings += bool(problems)
                if len(impls) == 1 and not self.args.verbose:
                    continue
                print(f"{title}: {fault} at step {number}: {' '.join(map(str, key[:-2]))}")
                for problem in problems or [f"like upstream: {w}" for w in wrong]:
                    print(f"    {problem}")
                if problems and self.args.verbose:
                    print("    ori:      " + text.strip().replace("\n", " | ")[:400])
                    if reference:
                        print("    upstream: " + reference[4].strip().replace("\n", " | ")[:400])
        print(f"{title}: {len(traces[subject])} steps, {sum(cases.values())} faults ({', '.join(f'{v} {k}' for k, v in cases.items())}), "
              f"{len(sequences)} sequences found{f' in {looked} runs' if looked else ''} and {len({p[0] for p, _ in results})} faulted, {f'SELECTION of {len(results)} of {total} faults, ' if total is not None else ''}{f'{repeated} runs repeated for their step, ' if repeated else ''}{f'{alone} without a counterpart, ' if alone else ''}{f'{shared} violations like upstream, ' if shared else ''}"
              f"{f'{self.uncompared - uncompared} not compared, ' if self.uncompared > uncompared else ''}{f'{known} known differences, ' if known else ''}{findings} findings", flush=True)
        shutil.rmtree(base)
        return findings

    def listing(self, name, formats, change=None):
        """A command of LISTING with errors, or with one of CHANGES."""
        command, others, writes = LISTING[name]
        self.editor, self.reading = {}, True
        title = f"listing {name}{f' {change}' if change else ''}/{formats}"
        try:
            impls = [self.upstream, self.ori]
            return self.guarded("start", title, lambda: self.listed(title, self.prepare(f"listing-{name}-{formats}", LIST, formats, others), ["git", *command.split()], [".", *others], impls, change, writes))
        finally:
            self.reading = False

    def listed(self, title, base, command, repos, impls, change, writes):
        if not change:
            return self.examine(title, base, command, "", repos, impls, ["EIO", "EACCES"], 1)
        repo, old, traces, findings = self.copy(base), {}, {}, 0
        for r in repos:
            old[r] = self.refs(repo / r), "".join(line.split()[0] + "\n" for line in self.git(repo / r, "rev-list", "--objects", "--all", "HEAD").stdout.splitlines())
        shutil.rmtree(repo.parent)
        for impl in impls:
            repo = self.copy(base)
            status, text, steps = self.run(repo, impl, command, "", phase=START)
            shutil.rmtree(repo.parent)
            if status:
                print(f"{title}: {impl.name} fails without a change: {status} {text}")
                self.record("start", title=title, finding=[f"{impl.name}: status {status}"], messages=text)
                return 1
            traces[impl] = steps
        visible = {impl: [step for step in steps if step[0] not in ("write", "read")] for impl, steps in traces.items()}
        if visible[impls[0]] != visible[impls[1]]:
            findings += 1
            print(f"{title}: the steps differ")
            self.record("order", title=title, finding=["the steps differ"], **{i.name: visible[i] for i in impls})
        places = {impl: {key: number for number, key in enumerate(numbered(steps), 1) if key[0] in READS - {"read"}} for impl, steps in traces.items()}
        # What is changed depends on the step of upstream alone, so that it is the same for both.
        names = [(number, step[1].partition(".git/")[2]) for number, step in enumerate(traces[impls[0]], 1) if step[0] == "open" and step[1].startswith(".git/refs/")]
        alone = [key for key in places[impls[1]] if key not in places[impls[0]]]

        def one(impl, key, words):
            number = places[impl][key]
            for tries in range(TRIES):
                repo, changes = self.copy(base), []
                try:
                    status, text, steps = self.run(repo, impl, command, "", hold=number, change=lambda: changes.append(self.git(repo, *words)))
                    if numbered(steps)[number - 1:number] != [key]:
                        continue
                    made = changes[0]
                    result = {"status": status, "messages": stable(text, MESSAGES), "change": [made.returncode, (made.stdout + made.stderr).replace(str(repo), ".")],
                              "refs": {r: self.refs(repo / r) for r in repos}, "left": self.leftovers(repo)}
                    if writes:
                        result["wrong"] = self.judge(repo, repos, old, {r: self.refs(repo / r) for r in repos}, set(), 1)
                        result["after"] = self.follow(repo, repos)
                    return result
                finally:
                    shutil.rmtree(repo.parent, ignore_errors=True)
            return {"reason": "not reached again", "side": impl.name, "tries": [f"not {' '.join(map(str, key[:2]))}"] * TRIES}

        def compare(item):
            key, at = item
            last = next((n for number, n in reversed(names) if number < at), names[-1][1] if names else "refs/heads/main")
            following = next((n for number, n in names if number >= at), names[0][1] if names else "refs/heads/main")
            words = CHANGES[change].format(last=last, next=following).split()
            attempts, missed, equal = {i.name: [] for i in impls}, [], None
            try:
                # What gc does can depend on the time.
                while not missed and not equal and len(attempts[impls[0].name]) < 5:
                    for impl in impls:
                        attempts[impl.name].append(one(impl, key, words))
                    missed = [x for made in attempts.values() for x in made if "reason" in x]
                    equal = next(((a, b) for a in attempts[impls[0].name] for b in attempts[impls[1].name] if a == b), None)
            except Limit as limit:
                missed = [limit.reason()]
            return key, words, attempts, missed, equal

        shared = [(key, at) for key, at in places[impls[0]].items() if key in places[impls[1]]]
        alone += [key for key in places[impls[0]] if key not in places[impls[1]]]
        with cf.ThreadPoolExecutor(self.args.jobs) as pool:
            for key, words, attempts, missed, equal in pool.map(compare, shared):
                what = {"step": places[impls[1]][key], "operation": key, "change": " ".join(words)}
                several = {"attempts": attempts} if len(attempts[impls[0].name]) > 1 else {}
                if missed:
                    print(f"{title}: {' '.join(map(str, key[:2]))}, {' '.join(words)}:")
                    self.not_compared("listing", title, missed, **what, **several)
                    continue
                a, b = equal or (attempts[impls[0].name][-1], attempts[impls[1].name][-1])
                # A wrong state of any run stays a finding, unless upstream has it, too.
                wrong = {w for x in attempts[impls[1].name] for w in x.get("wrong", ())} - {w for x in attempts[impls[0].name] for w in x.get("wrong", ())}
                problems = [f"{k}: {b[k]!r:.500}, upstream {a[k]!r:.500}" for k in a if a[k] != b[k]] + [f"WRONG {w}" for w in sorted(wrong)]
                self.record("listing", title=title, finding=problems, **what, upstream=a, ori=b, **several)
                if problems:
                    findings += 1
                    print(f"{title}: {' '.join(map(str, key[:2]))} {key[-1]}, {' '.join(words)}:")
                    for problem in problems:
                        print(f"    {problem}")
        print(f"{title}: {len(traces[impls[1]])} steps, {len(shared)} changes, {f'{len(alone)} steps without a counterpart, ' if alone else ''}{findings} findings", flush=True)
        shutil.rmtree(base)
        return findings

    def listing_parts(self):
        """[(part, function)] of one algorithm; the reftables have another mechanism and are at the end."""
        names = [n for n in self.args.scenarios or LISTING if n in LISTING]
        return [(f"listing {name} {change or 'errors'} {formats}", lambda n=name, f=formats, c=change: self.listing(n, f, c))
                for formats in ("files", "reftable") for name in names if formats == "files" or name == "for-each-ref" for change in (None, *CHANGES)]

    def listing_controls(self):
        """The part finds a program that reads the references after the loop, and one that says nothing about what it cannot read."""
        failed, kept, results, uncompared = 0, [], self.record, self.uncompared
        self.record = lambda kind, **what: kept.append((kind, what))
        self.editor, self.reading, programs = {}, True, {}
        for name, define in (("inside", "INSIDE"), ("first", "FIRST"), ("skip", "SKIP")):
            made = copy.copy(self.upstream)
            made.name, made.dir = "ori", self.tmp / f"bin-list-{name}"
            made.dir.mkdir()
            subprocess.run(["cc", "-O1", "-Wall", f"-D{define}", "-o", made.dir / "git", HERE / "list.c"], check=True)
            programs[name] = made
        reference = copy.copy(programs["inside"])
        reference.name = "upstream"
        # program, change: whether the order of the steps is a finding, and whether a case is
        for name, change, order, case in (("inside", None, False, False), ("inside", "update-last", False, False), ("inside", "delete-next", False, False), ("inside", "pack-refs", False, False),
                                          ("first", None, True, False), ("first", "update-last", True, True), ("skip", None, False, True), ("skip", "delete-next", False, True)):
            kept.clear()
            title = f"control listing {name} {change or 'errors'}"
            base = self.prepare("control-listing", LIST, "files", ())
            found = self.listed(title, base, ["git"], ["."], [reference, programs[name]], change, False)
            orders = any(kind == "order" and what["finding"] for kind, what in kept)
            cases = [what for kind, what in kept if kind in ("fault", "listing")]
            right = (orders, any(what["finding"] for what in cases)) == (order, case) and bool(found) == (order or case) and len(cases) > 5 and self.uncompared == uncompared
            print(f"control {title.removeprefix('control ')}: {'as expected' if right else f'FAILED: {found} findings, order {orders}, {cases}'}", flush=True)
            failed |= not right
        # What is written down before a run is what runs.
        written = [line.split("\t") for line in (HERE / "listing.tsv").read_text().splitlines() if not line.startswith("#")]
        scenarios, self.args.scenarios = self.args.scenarios, []
        right = written == [[algorithm, part] for algorithm in ("sha1", "sha256") for part, _ in self.listing_parts()]
        self.args.scenarios = scenarios
        print(f"control the parts of listing.tsv: {'as expected' if right else 'FAILED: they are others'}")
        self.record, self.reading = results, False
        return int(failed or not right)

    def other_sequences(self, title, base, command, stdin, impls, expected, traces):
        """[{implementation: (step that waits, steps)}] with other steps at an index.lock, because another second begins during the
        run: before each step at that lock once; the number of findings: runs that end with another status; and that of the runs."""
        found, failed, runs = {impl: {} for impl in impls}, {}, 0

        def probe(impl, hold):
            repo = self.copy(base)
            try:
                return self.run(repo, impl, command, stdin, phase=START, hold=hold)
            except Limit as limit:
                limit.side = impl.name
                raise
            finally:
                shutil.rmtree(repo.parent, ignore_errors=True)

        def keep(impl, hold, made):
            status, text, steps = made
            if status != expected:
                failed.setdefault((impl.name, status), text)
            elif at_index(steps) != at_index(traces[impl]):
                found[impl].setdefault(tuple(at_index(steps)), (hold, steps))

        # The same places for both; of the writes the first after another step.
        places = {impl: [n for n, step in enumerate(traces[impl], 1) if "index.lock" in step[1] and (step[0] != "write" or traces[impl][n - 2] != step)] for impl in impls}
        work = [(impl, hold) for impl in impls for hold in places[impl]]
        with cf.ThreadPoolExecutor(self.lookers) as pool:
            for (impl, hold), made in zip(work, pool.map(lambda item: probe(*item), work)):
                keep(impl, hold, made)
        runs = len(work)
        # A second can also have begun by chance. What one has alone is looked for again at the same place, and at those next to it.
        for one, other in (impls, impls[::-1]):
            for steps, (hold, _) in list(found[one].items()):
                at = min(places[one].index(hold), len(places[other]) - 1)
                for near in (0, 0, 0, -1, 1, 0, 0):
                    if steps in found[other]:
                        break
                    where = places[other][min(max(at + near, 0), len(places[other]) - 1)]
                    keep(other, where, probe(other, where))
                    runs += 1
        # A sequence that --only names can need two new seconds, at the places that gave the others.
        for steps in self.named_sequences(title) if self.args.only else ():
            for impl in impls:
                known = sorted({hold for hold, _ in found[impl].values() if not isinstance(hold, tuple)})
                for pair in (tuple(sorted((a, b))) for others in (known, places[impl]) for a in known for b in others if a != b):
                    if steps in found[impl] or steps == tuple(at_index(traces[impl])):
                        break
                    keep(impl, pair, probe(impl, pair))
                    runs += 1
        for (side, status), text in failed.items():
            print(f"{title}: {side} fails without a fault when another second begins: {status} {text}")
            self.record("start", title=title, finding=[f"{side}: status {status} when another second begins"], messages=text)
        both = [steps for steps in found[impls[1]] if steps in found[impls[0]]]
        reasons = [{"side": impl.name, "reason": "other steps at the index than the other program",
                    "tries": [line for line in difflib.unified_diff(*([" ".join(x) for x in y] for y in (at_index(traces[impl]), steps)), lineterm="", n=0) if line[:2] not in ("--", "++", "@@")]}
                   for impl in impls for steps in found[impl] if steps not in both]
        self.record("order", title=title, finding=[], usual={i.name: at_index(traces[i]) for i in impls}, sequences=[{i.name: at_index(found[i][steps][1]) for i in impls} for steps in both],
                    holds=[{i.name: found[i][steps][0] for i in impls} for steps in both], runs=runs)
        if reasons:
            print(f"{title}:")
            self.not_compared("order", title, reasons)
        return [{impl: found[impl][steps] for impl in impls} for steps in both], len(failed), runs

    def named_sequences(self, title):
        """The sequences of steps at the index that the lines of --only have for this title, each once."""
        return dict.fromkeys(tuple(tuple(step) for step in line["sequence"]) for line in self.args.only
                             if line.get("title") == title and line.get("hash", self.args.hash) == self.args.hash and isinstance(line.get("sequence"), list))

    def chosen(self, title, work, sequences, impls):
        """How many faults there are, the items of those that --only names, and the lines that name none."""
        lines = [line for line in self.args.only if line.get("title") == title and line.get("hash", self.args.hash) == self.args.hash]
        steps = [[list(step) for step in at_index(sequence[impls[-1]][1])] for sequence in sequences]
        met, kept = set(), []
        ours = {(place, fault): number for impl, number, place, fault in work if impl is impls[-1]}
        for item in work:
            _, _, (which, key), fault = item
            named = [n for n, line in enumerate(lines) if line.get("fault", fault) == fault and line.get("operation", list(key)) == list(key)
                     and line.get("step", ours.get(((which, key), fault))) == ours.get(((which, key), fault))
                     and (line.get("sequence", which) in (which, "other" if which else "usual", steps[which]))]
            met.update(named)
            if named:
                kept.append(item)
        return len({(place, fault) for _, _, place, fault in work}), kept, [line for n, line in enumerate(lines) if n not in met]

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
            found = self.examine(f"control {mode}", base, command, "", ["."], [self.upstream], faults, 1)
            if bool(found) != bool(expected):
                failed = 1
                print(f"control {mode}: {'not found' if expected else 'must have no finding'}")
        return failed + self.observed() + self.documented_only() + self.unexpected() + self.named_again() + self.limited() + (0 if MACOS else self.stale_controls())

    def documented_only(self):
        """The documented end of --remerge-diff and message of gc are accepted, and nothing that differs from it in one point."""
        title, key = "remerge-diff/files", ("create", ".git/objects/tmp_objdir-remerge-diff-X/5e/tmp_obj_X", "", 0, 1)
        first, left = "commit 1\n+two\nerror: unable to create temporary file: Input/output error\n", ["tmp_objdir-remerge-diff-X"]
        bug = "BUG: crates/gitcore/src/log_tree.rs:875: no tree after the merge\n"
        ori, upstream = (-signal.SIGABRT, [], left, "status=0", first + bug, {}), (-signal.SIGSEGV, [], left, "status=0", first, {})
        change = lambda result, at, value: (*result[:at], value, *result[at + 1:])
        good = title, key, ori, upstream, ["exit status"], "linux"
        others = [change(good, 0, "merge-ort/files"), change(good, 1, ("create", ".git/objects/5e/tmp_obj_X", "", 0, 1)), change(good, 1, ("write", *key[1:])),
                  change(good, 4, ["exit status", "WRONG main lost"]), change(good, 5, "another system"),
                  *(change(good, 2, change(ori, at, value)) for at, value in (
                      (0, -signal.SIGSEGV), (0, 128), (0, 0), (0, "timeout"), (1, ["main lost"]), (2, []), (2, [*left, "index.lock"]), (3, "status=1"),
                      (4, first), (4, bug), (4, first + bug + "more\n"), (4, bug + first), (4, first.replace("+two", "+2") + bug), (4, first + "BUG: crates/gitcore/src/log_tree.rs:1: other\n"), (5, {"HEAD": b"x"}))),
                  *(change(good, 3, change(upstream, at, value)) for at, value in ((0, -signal.SIGABRT), (0, 128), (2, []), (3, "status=1"), (4, "")))]
        said = "fatal: bad object HEAD\nerror: failed to run "
        ours, theirs = (128, [], left, "status=0", said + "repack\n", {}), (128, [], left, "status=0", said + "(null)\n", {})
        gc = "listing gc/files", ("read", ".git/HEAD", "", 14, 1), ours, theirs, ["messages"]
        goods = [good, gc, change(gc, 0, "gc/reftable"), change(gc, 2, change(ours, 4, said + "prune\n"))]
        others += [change(gc, 0, "fetch/files"), change(gc, 4, ["messages", "WRONG main lost"]), change(change(gc, 2, theirs), 3, ours),
                   *(change(gc, 2, change(ours, at, value)) for at, value in (
                       (0, 1), (1, ["main lost"]), (2, []), (3, "status=1"), (4, said + "pack-refs\n"), (4, said + "\n"), (4, said + "repack more\n"),
                       (4, said + "repack\nmore\n"), (4, said.replace("HEAD", "main") + "repack\n"), (4, said + "repack\nerror: failed to run prune\n"), (5, {"HEAD": b"x"}))),
                   change(gc, 3, change(theirs, 4, said + "repack 2\n")), change(gc, 3, change(theirs, 4, "fatal: bad object HEAD\n"))]
        wrong, refused = [case for case in others if documented(*case)], [case for case in goods if not documented(*case)]
        failed = bool(wrong or refused)
        print(f"control documented: {'as expected' if not failed else f'not accepted {refused}, accepted {wrong}'}")
        return failed

    def named_again(self):
        """--only with the results of a run: a title is in several parts, and each fault gets the steps of its own."""
        file, title = self.tmp / "named.jsonl", "add/files"
        order = lambda *steps: {"kind": "order", "hash": "sha1", "title": title, "sequences": [{"upstream": [x], "ori": [x]} for x in steps]}
        fault = lambda name, sequence, reasons=(1,): {"kind": "fault", "hash": "sha1", "title": title, "fault": name, "operation": ["x"], "sequence": sequence, "not_compared": list(reasons)}
        end = lambda name: {"kind": "part", "part": f"sha1 {name} add files"}
        file.write_text("".join(json.dumps(x) + "\n" for x in (
            order("a", "b"), fault("KILL", 2), fault("KILL", 1, ()), end("KILL"), order("c", "d"), fault("TERM", 1), fault("INT", 0), end("others"),
            order("e"), fault("EIO", 1), end("contents"), order("f"), fault("EACCES", 1))))
        lines, without = named([file])
        found = [(x["fault"], x["sequence"]) for x in lines], without
        right = found == ([("KILL", ["b"]), ("TERM", ["c"]), ("INT", "usual"), ("EACCES", ["f"])], 1)
        print(f"control named again: {'as expected' if right else f'FAILED: {found}'}", flush=True)
        return not right

    def unexpected(self):
        """A writer that fails once with a message that nobody has seen before is a finding."""
        broken = copy.copy(self.upstream)
        broken.name, broken.dir = "broken", self.tmp / "bin-unexpected"
        broken.dir.mkdir()
        (broken.dir / "git").write_text(f'''#!/bin/sh
case "$1" in commit-tree) mkdir "{broken.dir}/failed" 2>/dev/null && {{ echo "fatal: a failure that nobody knows" >&2; exit 1; }};; esac
export PATH="{self.upstream.dir}:$PATH" GIT_EXEC_PATH="{self.upstream.dir}"
exec "{self.upstream.dir}/git" "$@"
''')
        (broken.dir / "git").chmod(0o755)
        seconds, self.args.seconds = self.args.seconds, 5
        found = self.together("control unexpected", (broken, self.upstream), "files", "unexpected")
        self.args.seconds = seconds
        if found != 1:
            print(f"control unexpected: {found} findings instead of 1")
        return found != 1

    def limited(self):
        """A limit, or a step that is not reached again, is neither equal nor a finding, on whichever side; it is recorded
        with its side, and the rest goes on. So are the attempts before one that is equal."""
        kept, results, state = [], self.record, (self.args.jobs, self.limits, self.uncompared, self.upstream)
        self.record = lambda kind, **what: kept.append((kind, what))
        failed = 0

        def program(name, script, base=self.upstream):
            """One that does something else after its first run with a step to watch, which is that without a fault."""
            made = copy.copy(base)
            made.name, made.dir = name, self.tmp / f"bin-limited-{self.count}-{name}"
            self.count += 1
            made.dir.mkdir()
            load = "export DYLD_INSERT_LIBRARIES=$FAULT_LIBRARY\n" if MACOS else ""
            (made.dir / "git").write_text(f"""#!/bin/sh
real() {{ PATH="{base.dir}:$PATH" GIT_EXEC_PATH="{base.dir}" exec "{base.dir}/git" "$@"; }}
count={made.dir}/count; n=$(cat $count 2>/dev/null || echo 0); echo $((n + 1)) >$count
{load}{script}
""")
            (made.dir / "git").chmod(0o755)
            return made

        def expect(title, sides, good=lambda what: True, findings=0, reason="limit", call=None, last=1):
            """What is recorded last must be not compared because of these sides; without sides, compared."""
            nonlocal failed
            kept.clear()
            self.uncompared = 0
            found = call()
            records = [what for _, what in kept]
            reasons = [r for what in records for r in what.get("not_compared", ())]
            right = ((found == findings or findings is None and found) and {r["side"] for r in reasons} == set(sides) and all(r["reason"] == reason for r in reasons) and bool(self.uncompared) == bool(sides)
                     and last in (None, len(records)) and (last == 0 or good(records[-1])))
            print(f"control {title}: {'as expected' if right else f'FAILED: {found} findings, {self.uncompared} not compared, {records}'}", flush=True)
            failed |= not right

        base = self.prepare("control-limited", self.CONTROL, "files", ())
        read = lambda name: (base / name).read_text().strip()
        words = [read("new.ref"), read("object-path"), ".git/refs/heads/main", read("old-pack")]
        run = f"exec {self.control} correct {' '.join(words)}"
        shutil.rmtree(base)

        def faults(title, sides, upstream, ori, contents=False, **kw):
            impls = [program("upstream", upstream), program("ori", ori)]
            base = self.prepare("control-limited", self.CONTROL, "files", ())
            # The control has 14 steps; EIO at the seventh and the last, so that there is one after the first limit.
            # With contents, only the write to the lock file of the reference is one that can fail.
            self.args.contents = contents
            expect(title, sides, last=kw.pop("last", 1 if contents else 2), **kw, call=lambda: self.guarded(
                "start", f"control {title}", lambda: self.examine(f"control {title}", base, ["git"], "", ["."], impls, ["EIO"], 1 if contents else 7)))
            self.args.contents = False

        # The programs count their runs.
        self.lookers, self.args.jobs, self.limits = 1, 1, {**LIMITS, "command": 8, "signal": 1, "rest": 8, "end": 5}
        sleeps = f'[ $n = 0 ] || exec sleep 60\n{run}'
        timed = lambda what: all(r["limit"] == 8 and r["seconds"] >= 8 and r["command"] == "git" for r in what["not_compared"])
        faults("limit of ori", ["ori"], run, sleeps, good=timed)
        faults("limit of upstream", ["upstream"], sleeps, run, good=timed)
        faults("limit of both", ["ori", "upstream"], sleeps, sleeps, good=lambda what: timed(what) and len(what["not_compared"]) == 2)
        faults("limit without a fault", ["ori"], run, "exec sleep 60", good=timed, last=1)
        # The others must not meet one because of the load of the machine.
        self.limits["command"] = LIMITS["command"]
        gone = f"[ $n = 0 ] || exit 3\n{run}"
        faults("not reached again by both", ["ori", "upstream"], gone, gone, reason="not reached again",
               good=lambda what: all(r["tries"] == ["status 3, only 0 steps"] * TRIES for r in what["not_compared"]))
        faults("not reached again by ori", ["ori"], run, gone, reason="not reached again")
        # The first of the two faults meets another status, which is not there when it is repeated.
        faults("first attempts", [], run, f"[ $n = 1 ] || {run}\n{run.removeprefix('exec ')}; exit 9",
               good=lambda what: "attempts" not in what and [x["status"] for x in kept[0][1]["attempts"]["ori"]] == [9, 1] and len(kept[0][1]["attempts"]["upstream"]) == 2)
        # Names and numbers that are random are left out, and nothing else.
        after = lambda script: f"[ $n != 0 ] || {run}\n{run.removeprefix('exec ')}; s=$?\n{script}\nexit $s"
        says = lambda name: after(f"echo \"sed: couldn't write 4 items to ./.git/{name}: Input/output error\" >&2")
        faults("random name in a message", [], says("sedAb12Yz"), says("sedQ9w8E7"), contents=True)
        for name in ("sfdQ9w8E7", "sedQ9w8E", "sedQ9w8E77"):
            faults(f"other name in a message, {name}", [], says("sedAb12Yz"), says(name), contents=True, findings=1, good=lambda what: any("messages: " in x for x in what["finding"]))

        says = lambda name: after(f"echo \"warning: unable to unlink './.git/{name}': No space left on device\" >&2")
        for place in ("info/refs", "objects/info/packs"):
            faults(f"random name in a message, {place}", [], says(f"{place}_Ab12Yz"), says(f"{place}_Q9w8E7"), contents=True)
        for name in ("info/rafs_Q9w8E7", "info/refs_Q9w8E", "info/refs_Q9w8E77", "info/packs_Q9w8E7"):
            faults(f"other name in a message, {name}", [], says("info/refs_Ab12Yz"), says(name), contents=True, findings=1, good=lambda what: any("messages: " in x for x in what["finding"]))

        def crash(number, time="2026-12-24 12:00:00 +0000", pack="tmp_pack_Ab12Yz", clock=1, name="fast_import_crash_"):
            lines = ("fast-import crash report:", f"    fast-import process: {number}", f"    parent process     : {number - 1}", f"    at {time}", "",
                     f"fatal: fsync error on '.git/objects/pack/{pack}': Input/output error", "", f"  commit clock: {clock}", "END OF CRASH REPORT")
            return f"cat >.git/{name}{number} <<'E'\n" + "\n".join(lines) + f"\nE\necho 'fast-import: dumping crash report to .git/{name}{number}' >&2\n"

        first, second = crash(4711), dict(number=98765, time="2027-01-02 03:04:05 +0000", pack="tmp_pack_Q9w8E7")
        faults("report of a crash", [], after(first), after(crash(**second)), good=lambda what: len(what["ori"]["reports"]) == 1)
        faults("report of a crash, with contents", [], after(first), after(crash(**second)), contents=True)
        for title, script, words in (
            ("changed line in the report", crash(**second, clock=2), ["1 reports, upstream 1", "-  commit clock: 1", "+  commit clock: 2"]),
            ("another pack in the report", crash(**{**second, "pack": "tmp_pick_Q9w8E7"}), ["1 reports, upstream 1", "tmp_pick_Q9w8E7"]),
            ("two reports", first + crash(**second), ["left behind: .git/fast_import_crash_N", "2 reports, upstream 1"]),
            ("no report", ":", ["not left behind: .git/fast_import_crash_N", "0 reports, upstream 1"]),
            ("other name of the report", crash(**second, name="fast_import_crush_"), ["left behind: .git/fast_import_crush_98765", "0 reports, upstream 1"]),
        ):
            faults(title, [], after(first), after(script), findings=2, good=lambda what: all(any(w in x for x in what["finding"]) for w in words))
        self.sequences(program, expect, run)
        # The programs that judge are of upstream; the side is that whose repository it is.
        self.limits["other"], self.upstream = 10, program("upstream", '[ "$1" != pack-refs ] || [ ! -e slow ] || exec sleep 60\nreal "$@"')
        marks = f"[ $n = 0 ] || : >slow\n{run}"
        faults("limit of what follows", ["ori"], run, marks, good=lambda what: all(r["command"] == "git pack-refs --all" and r["program"] == "upstream" for r in what["not_compared"]))
        self.limits["other"], self.upstream = LIMITS["other"], state[3]

        def signals(title, sides, upstream, ori, **kw):
            impls = [program(name, script) for name, script in (("upstream", upstream), ("ori", ori))]
            work = self.signals(f"control {title}", BASE, "x", {}, "files", ("TERM",), ("command",))
            expect(title, sides, call=lambda: self.interrupted(work, *impls), **kw)
            shutil.rmtree(work[0][1])

        ends, ignores, busy = "exec ./child", "exec 2>/dev/null\ntrap '' TERM\n./child\nexit 5", "trap '' TERM\n./child &\nwhile :; do :; done"
        signals("signal that is ignored", [], ignores, ignores, good=lambda what: what["finding"] is False and what["ori"][0]["outcome"].startswith("goes on")
                and all(state == "S" for state, _ in what["ori"][0]["how"]["processes"]))
        signals("signal and slow ori", ["ori"], ignores, busy, good=lambda what: "R" in what["not_compared"][0]["state"])
        signals("signal and both slow", ["ori", "upstream"], busy, busy)
        signals("signal and a process left", ["ori", "upstream"], *["(trap '' TERM; exec sleep 60) &\nexec ./child"] * 2, good=lambda what: "has not ended" in what["not_compared"][0]["command"])
        signals("signal and equal ends", [], ends, ends, good=lambda what: what["finding"] is False)

        self.args.seconds, seconds, self.limits["other"] = 5, self.args.seconds, 20
        # Its first commit-tree; only one of the writers calls it with this program.
        slow = program("broken", '[ "$1" != commit-tree ] || ! mkdir "${count%count}slow" 2>/dev/null || { PATH=/bin:/usr/bin; exec sleep 60; }\nreal "$@"')
        expect("limit of a parallel writer", ["broken"], call=lambda: self.together("control parallel limit", (slow, self.upstream), "files", "limited"),
               good=lambda what: set(what["errors"]) == set(what["runs"]) == {"broken", "upstream"} and all(r["command"].startswith("git commit-tree") for r in what["not_compared"]))
        self.args.seconds = seconds
        self.record, self.lookers = results, max(state[0], 4)
        self.args.jobs, self.limits, self.uncompared, self.upstream = state
        return int(failed)

    def sequences(self, program, expect, run):
        """Programs that write the index or not, depending on the second. What that is, is told to them here: "new" is one that
        begins during the run. The first run for a fault is always in the wrong one, that of both at the start of a second in the right one."""
        second = self.tmp / "second"
        update = 'PATH="{0}:$PATH" GIT_EXEC_PATH="{0}" "{0}/git" update-index'.format(self.upstream.dir)
        writes, drops = f"{update} --chmod=+x f1", update
        depends = f'if [ "$(cat {second})" = new ]; then {writes}; else {drops}; fi'
        told = lambda phase, hold, target: second.write_text("new" if hold or phase != START else "old")
        self.begin = told

        def case(title, sides, upstream, ori, faults=("EIO",), every=8, **kw):
            nonlocal kept
            kept = []
            impls = [program("upstream", f"{upstream}\n{run}"), program("ori", f"{ori}\n{run}")]
            base = self.prepare("control-second", self.CONTROL, "files", ())
            record, self.record = self.record, lambda kind, **what: (kept.append((kind, what)), record(kind, **what))
            good = kw.pop("good")
            expect(title, sides, last=kw.pop("last"), good=lambda what: good([w for k, w in kept if k == "order"], [w for k, w in kept if k == "fault"]), **kw,
                   call=lambda: self.guarded("start", f"control {title}", lambda: self.examine(f"control {title}", base, ["git"], "", ["."], impls, faults, every)))
            self.record = record

        kept = []
        cases_of = lambda which: [{k: v for k, v in w.items() if k not in ("title", "attempts")} for k, w in kept if k == "fault" and w.get("sequence", 0) in which]
        both = lambda orders, cases: len(orders[0]["sequences"]) == 1 and {x.get("sequence", 0) for x in cases} == {0, 1} and all(
            set(x["attempts"]) == {"ori", "upstream"} and all(len(a[0]["tries"]) == 1 for a in x["attempts"].values()) for x in cases if "sequence" not in x and x["step"] > 1)
        case("index by the second", [], depends, depends, good=both, last=None)
        case("another end in the other second", [], depends, f'{depends}\n[ "$(cat {second})" != new ] || : >.git/junk', findings=None, last=None,
             good=lambda orders, cases: both(orders, cases) and all(bool(x["finding"]) == ("sequence" in x) for x in cases))
        case("other steps in the other second", ["ori"], drops, depends, last=None, reason="other steps at the index than the other program",
             good=lambda orders, cases: orders[0]["sequences"] == [] and any("+rename" in x for x in orders[1]["not_compared"][0]["tries"]) and cases and not any(x["finding"] for x in cases))
        case("another status in the other second", ["upstream"], depends, f'{depends}\n[ "$(cat {second})" != new ] || exit 7', findings=1, last=None, reason="other steps at the index than the other program",
             good=lambda orders, cases: orders[0]["sequences"] == [] and cases and not any(x["finding"] for x in cases))
        # Here a step after the index has the same number and name in both sequences, and the first run for a fault is in the wrong
        # one: with a hold it is told the old one.
        orders = [f'if [ "$(cat {second})" = new ]; then {a}; {b}; else {b}; {a}; fi' for a, b in [(writes, drops)] * 2]
        wrong = set()

        def first_wrong(phase, hold, target):
            told(phase, 0 if target and (hold, target) not in wrong and hold else hold, target)
            wrong.add((hold, target))

        self.begin = first_wrong
        case("a step after the wrong sequence", [], *orders, last=None, good=lambda orders, cases: len(orders[0]["sequences"]) == 1 and {x.get("sequence", 0) for x in cases} == {0, 1}
             and any("after other steps at the index" in t for x in cases if x.get("sequence") for a in x["attempts"].values() for t in a[0].get("tries", ()))
             and any("after other steps at the index" in t for x in cases if not x.get("sequence") for a in x.get("attempts", {}).values() for t in a[0].get("tries", ())))
        self.begin = told

        # The usual sequence is that of a run that does not look for others, and what is done to it as well.
        case("both sequences", [], depends, depends, every=1, last=None, good=lambda orders, cases: len(orders) == 1)
        whole = cases_of({0}), cases_of({1})
        self.other_sequences = lambda *args: ([], 0, 0)
        case("the usual sequence alone", [], depends, depends, every=1, last=None, good=lambda orders, cases: orders == [] and len(cases) > 20 and cases_of({0, 1}) == whole[0])
        self.args.sequences = {"control fewer sequences": 2}
        case("fewer sequences", ["both"], depends, depends, last=None, reason="fewer sequences at the index than expected", good=lambda orders, cases: orders[0]["not_compared"][0]["tries"] == ["1 of 2"])
        del self.other_sequences
        self.args.sequences = {"control enough sequences": 2}
        case("enough sequences", [], depends, depends, last=None, good=both)
        self.args.sequences = {}

        def selected(title, line, good, sides=(), **kw):
            self.args.only = [{"title": f"control {title}", **line}]
            case(title, sides, depends, depends, last=None, good=good, **kw)
            self.args.only = None

        some = whole[1][len(whole[1]) // 2]
        steps = [list(step) for step in next(w for k, w in kept if k == "order")["sequences"][0]["ori"]]
        name = {"fault": some["fault"], "operation": list(some["operation"])}
        selected("selection of a fault", {**name, "sequence": steps, "step": some["step"]}, lambda orders, cases: [(x["step"], x["sequence"], x["operation"]) for x in cases] == [(some["step"], 1, some["operation"])])
        selected("selection of the other sequence", {"sequence": "other"}, lambda orders, cases: cases_of({0, 1}) == whole[1])
        selected("selection of the usual sequence", {"sequence": "usual"}, lambda orders, cases: cases_of({0, 1}) == whole[0])
        selected("selection of what is not there", {**name, "sequence": steps[1:]}, lambda orders, cases: cases == [], ["both"], reason="named, but there is no such fault")
        # Steps that come only if two seconds begin during the run: without --only they are not looked for.
        twice = f'case "$(cat {second})" in both) {writes}; {update} --chmod=-x f1;; new) {writes};; *) {drops};; esac'
        self.begin = lambda phase, hold, target: second.write_text("both" if isinstance(hold, tuple) else "new" if hold or phase != START else "old")
        case("two seconds that are not named", [], twice, twice, last=None, good=lambda orders, cases: len(orders[0]["sequences"]) == 1)
        self.args.only = [{"title": "control two seconds", "sequence": steps + steps}]
        case("two seconds", [], twice, twice, last=None, good=lambda orders, cases: [x["ori"] for x in orders[0]["sequences"]].count([tuple(x) for x in steps + steps]) == 1
             and cases and all(x["sequence"] and x["upstream"] and x["ori"] for x in cases))
        self.args.only, self.begin = None, told
        # Of upstream the first recording is the rare one; what counts is what is usual.
        case("rare first recording", [], f'if [ $n = 0 ]; then {writes}; else {drops}; fi', drops, last=None, good=lambda orders, cases: len(orders[0]["attempts"]["upstream"]) == 3
             and not any("tries" in a[0] for x in cases for a in x.get("attempts", {}).values()) and all(x["upstream"] and x["ori"] for x in cases))
        del self.begin
        # The hold itself: the run goes on in the next second, with the same steps.
        base = self.prepare("control-hold", self.CONTROL, "files", ())
        repo = self.copy(base)
        words = [str(self.control), "correct", (base / "new.ref").read_text().strip(), (base / "object-path").read_text().strip(), ".git/refs/heads/main", (base / "old-pack").read_text().strip()]
        plain = self.run(repo, self.upstream, words, "")[2]
        shutil.rmtree(repo.parent)
        repo, begin = self.copy(base), time.time()
        held = self.run(repo, self.upstream, words, "", phase=START, hold=7)[2]
        expect("hold until the next second", [], last=0, call=lambda: held != plain or time.time() < int(begin) + 1 + START or (repo / ".git/refs/heads/main").stat().st_mtime < int(begin) + 1)
        shutil.rmtree(repo.parent)
        repo, begin = self.copy(base), time.time()
        held = self.run(repo, self.upstream, words, "", phase=START, hold=(7, 9))[2]
        expect("two holds until the next second", [], last=0, call=lambda: held != plain or time.time() < int(begin) + 2)
        shutil.rmtree(repo.parent)
        shutil.rmtree(base)
        case("other steps", [], drops, writes, findings=1, last=None, good=lambda orders, cases: orders[0]["finding"] == ["the steps differ"])

        base = self.prepare("control-second", self.CONTROL, "files", ())
        now, newest = time.time(), max(file.lstat().st_mtime for file in base.rglob("*"))
        expect("start after the second of the setup", [], last=0, good=None, call=lambda: int(newest) >= int(now))
        shutil.rmtree(base)

    def stale(self):
        """How often updates of a reference get lost, one process packing the references and two adding to one, on the
        file system of the temporary directory. That is a race of upstream, so that this
        is no comparison: it counts them. A lost one is a finding if its cause was another one."""
        mixes = {"upstream": (self.upstream, self.upstream), "ori": (self.ori, self.ori), "mixed": (self.upstream, self.ori)}
        return sum(self.guarded("stale", f"stale packed-refs {mix}", lambda: self.stale_updates(mix, impls)) for mix, impls in mixes.items())

    def stale_updates(self, mix, impls):
        base = self.prepare(f"stale-{mix}", OTHER + "git config gc.auto 0; git config maintenance.auto false; git config core.filesRefLockTimeout 5000; git config core.packedRefsTimeout 5000\n", "files", ())
        repo = self.copy(base)
        self.git(repo, "branch", "shared", "main")
        file, end = repo / ".git/packed-refs", time.time() + self.args.seconds
        versions, updates, failed = [], [], collections.Counter()

        def pack():
            while time.time() < end:
                begin, p = time.time(), self.git(repo, "pack-refs", "--all", impl=impls[0])
                # Nobody else writes the file.
                st = file.stat()
                value = next(line.split()[0] for line in file.read_text().splitlines() if line.endswith(" refs/heads/shared"))
                versions.append((begin, time.time(), (st.st_ino, st.st_size, int(st.st_mtime), int(st.st_ctime)), value))
                if p.returncode:
                    failed[p.stderr.strip()[:200]] += 1

        def add(impl, who):
            number = 0
            while time.time() < end:
                number += 1
                old = self.git(repo, "rev-parse", "--verify", "refs/heads/shared", impl=impl).stdout.strip()
                new = self.git(repo, "commit-tree", "-p", old, "-m", f"{who} {number}", "main^{tree}", impl=impl).stdout.strip()
                begin, p = time.time(), self.git(repo, "update-ref", "refs/heads/shared", new, old, impl=impl)
                if p.returncode == 0:
                    updates.append((begin, time.time(), old, new))
                elif "but expected" not in p.stderr:
                    failed[p.stderr.strip()[:200]] += 1
        with cf.ThreadPoolExecutor(3) as pool:
            for job in [pool.submit(pack), pool.submit(add, impls[0], "a"), pool.submit(add, impls[1], "b")]:
                job.result()
        kept = set(self.git(repo, "rev-list", "refs/heads/shared").stdout.split())
        lost, unexplained = lost_updates(updates, kept, versions)
        reused = len(versions) - len({v[2] for v in versions})
        wrong = [f"{len(unexplained)} updates lost for another reason"] if unexplained else []
        raw = {"unexplained": unexplained, "updates": updates, "kept": sorted(kept), "versions": versions} if unexplained else None
        wrong += [f"{count} x {error}" for error, count in failed.items() if not LOCKED.search(error)]
        wrong += [] if reused else ["no two versions of packed-refs with the same inode, size and second: the case was not met"]
        kind = subprocess.run(["stat", "-f", "-c", "%T", repo], capture_output=True, text=True).stdout.strip()
        print(f"stale packed-refs {mix} ({kind}): {lost} of {len(updates)} updates lost, {lost - len(unexplained)} of them with a packed-refs of the same inode, size and second; "
              f"{len(versions)} versions of it, {reused} like an earlier one; {len(wrong)} findings")
        for w in wrong:
            print("    WRONG " + w)
        sys.stdout.flush()
        self.record("stale", title=f"stale packed-refs {mix}", filesystem=kind, updates=len(updates), lost=lost, explained=lost - len(unexplained), versions=len(versions), reused=reused, finding=wrong, raw=raw)
        shutil.rmtree(repo.parent, ignore_errors=True)
        shutil.rmtree(base)
        return len(wrong)

    def stale_controls(self):
        """b replaces a, which was packed and then replaced: explained only by a version like that with a, which has b or
        what was added to it. The last two: w replaces x, which its writer did not see, and v, added to x, replaces w."""
        same, other = (7, 100, 5, 5), (8, 100, 5, 5)
        updates = [(1, 2, "0", "a"), (3, 4, "a", "b"), (6, 9, "a", "c")]
        results = [lost_updates(updates, {"0", "a", "c"}, [(2.1, 2.5, same, "a"), (begin, begin + .5, which, "b")])
                   for begin, which in ((7, same), (7, other), (4.5, same), (9.5, same))]
        results += [lost_updates([*updates, (4.2, 4.4, "b", "d")], {"0", "a", "c"}, [(2.1, 2.5, same, "a"), (7, 7.5, same, value)]) for value in "de"]
        twice = [(1, 2, "p", "x"), (0.5, 5, "p", "w"), (3, 9, "x", "v")]
        results += [lost_updates(twice, {"p", "x", "v"}, [(0.1, 0.4, same, "p"), (2.1, 2.5, same, "x"), (7, 7.5, which, "w")]) for which in (same, other)]
        good = [(lost, len(unexplained)) for lost, unexplained in results] == [(1, 0), (1, 1), (1, 1), (1, 1), (2, 0), (2, 2), (1, 0), (1, 1)]
        print(f"control stale: {'as expected' if good else results}")
        return not good

    def observed(self):
        """Whether the observer sees each step once, also those of a program that no library can watch."""
        failed = 0
        base = self.prepare("control-observer", self.CONTROL, "files", ())
        read = lambda name: (base / name).read_text().strip()

        def run(program, mode, *fault):
            repo = self.copy(base)
            command = [str(program), mode, read("new.ref"), read("object-path"), ".git/refs/heads/main", read("old-pack")]
            status, _, steps = self.run(repo, self.upstream, command, "", *fault)
            shutil.rmtree(repo.parent)
            return status, steps

        def expect(title, got, expected):
            nonlocal failed
            if got != expected:
                failed = 1
                print(f"control {title}: {got}, expected {expected}")

        object_path, ref = read("object-path"), ".git/refs/heads/main"
        steps = [(op, *map(stable, paths), *[""] * (2 - len(paths))) for tmp, to in ((".git/objects/tmp_obj_control", object_path), (ref + ".lock", ref))
                 for op, *paths in (("create", tmp), ("write", tmp), ("chmod", tmp), ("fsync", tmp), ("close", tmp), ("chmod", tmp), ("rename", tmp, to))]
        expect("steps", run(self.control, "correct"), (0, steps))
        # The signal comes before the step, which is then done, once.
        for number in range(1, len(steps) + 1):
            expect(f"signal at step {number}", run(self.control, "handler", number, signal.SIGTERM), (0, steps))
            expect(f"death at step {number}", run(self.control, "correct", number, signal.SIGTERM), (-signal.SIGTERM, steps[:number]))
        if not MACOS:
            raw = self.tmp / "control-raw"
            expect("steps of raw system calls", run(raw, "correct"), (0, steps))
            for number in range(1, len(steps) + 1):
                expect(f"raw: signal at step {number}", run(raw, "handler", number, signal.SIGTERM), (0, steps))
                expect(f"raw: fault at step {number}", run(raw, "correct", number, -5), (1, steps[:number]))
        shutil.rmtree(base)
        print(f"control observer: {len(steps)} steps, {'FAILED' if failed else 'each seen once'}")
        return failed

    # Signals while a child runs.

    # Only the first one waits: a command that goes on can start another.
    CHILD = "#!/bin/sh\n[ -e $MARK ] && exit 0\necho $$ >$MARK.new; mv $MARK.new $MARK; exec sleep 60\n"

    def children(self, names):
        work = []
        for name in names:
            for formats in self.args.formats.split(","):
                setup, command, env = CHILDREN[name]
                work += self.guarded("signal", f"{name}/{formats}", lambda: self.signals(f"{name}/{formats}", setup, command, env, formats)) or []
        findings = self.interrupted(work, self.upstream, self.ori)
        for base in {w[1] for w in work}:
            shutil.rmtree(base)
        return findings

    def signals(self, title, setup, command, env, formats, signals=("TERM", "INT", "HUP"), to=("command", "group")):
        make = "cat >child <<'E'\n" + self.CHILD + "E\nchmod +x child\n"
        base = self.prepare(f"child-{title.replace('/', '-')}", make + setup, formats, ())
        return [(f"{title}: SIG{sig} to the {whom}", base, command, env, sig, whom == "group") for sig in signals for whom in to]

    def interrupted(self, work, upstream, ori):
        findings = repeated = 0
        before = self.uncompared
        with cf.ThreadPoolExecutor(self.args.jobs) as pool:
            def compare(item):
                """What of ori upstream does not do, either: (upstream's, ori's), and the limits that were met. Each
                has what is compared, and how long the command took and what it did meanwhile."""
                theirs, ours, limits = [], [], []

                def add(found, impl):
                    try:
                        found.append(self.interrupt(impl, *item[1:]))
                    except Limit as limit:
                        limits.append(limit.reason(impl.name))

                add(theirs, upstream)
                add(ours, ori)
                # What happens first is a matter of luck in some cases: a thread of
                # upstream reports the end of a filter in about 1 of 5 runs
                # before the signal ends the command, which 5 runs often miss.
                while not limits and ours[0][0] not in [x[0] for x in theirs] and len(theirs) < 25:
                    add(theirs, upstream)
                return theirs, ours, limits

            for (title, *_), (theirs, ours, limits) in zip(work, pool.map(compare, work)):
                how = {"upstream": [{**x, "how": h} for x, h in theirs], "ori": [{**x, "how": h} for x, h in ours]}
                if limits:
                    print(f"{title}:")
                    self.not_compared("signal", title, limits, **how)
                    continue
                theirs, ours = [x[0] for x in theirs], ours[0][0]
                bad = ours not in theirs or "no child" in ours["outcome"]
                findings += bad
                repeated += len(theirs) > 1
                self.record("signal", title=title, finding=bad, **how)
                if bad or self.args.verbose or len(theirs) > 1:
                    print(f"{title}: {ours['outcome']}" + (f"; {len(theirs)} runs of upstream" if len(theirs) > 1 else ""))
                # Not "upstream": compare() still needs that one for the signals that follow.
                for expected in theirs if bad else ():
                    print("\n".join(f"    {k}: upstream {expected[k]}\n    {k}: ori      {ours[k]}" for k in ours if expected[k] != ours[k]))
                sys.stdout.flush()
        print(f"{len(work)} signals, {repeated} with repeated runs of upstream, {f'{self.uncompared - before} not compared, ' if self.uncompared > before else ''}{findings} findings", flush=True)
        return findings

    def rests(self, p, begin):
        """The status of a command that got a signal, or None if it goes on: that is not said of one that only is
        slow, but when all processes of its group sleep and use no CPU for a second and a half."""
        try:
            return p.wait(self.limits["signal"])
        except subprocess.TimeoutExpired:
            pass
        seen = []
        while p.poll() is None:
            if len(seen) > 3 and all(x == seen[-1] for x in seen[-4:]) and all(state == "S" for state, _ in seen[-1].values()):
                return None
            if time.monotonic() - begin > self.limits["rest"]:
                raise Limit("", "neither ends nor rests after the signal", time.monotonic() - begin, self.limits["rest"], f"processes (state, CPU): {[*processes(p.pid).values()]}")
            time.sleep(0.5)
            # Only whether it sleeps: how is a matter of time (macOS).
            seen.append({pid: ("S" if state == "I" else state, spent) for pid, (state, spent) in processes(p.pid).items()})
        return p.wait()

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
        program = impl.dir / ("ignoring" if "IGNORE_SIGINT" in env else "git")
        with open(top / "out", "wb") as out:
            p = subprocess.Popen(["git", *command.replace("$PWD", str(repo)).split()], cwd=repo, env=env, stdin=subprocess.DEVNULL, stdout=terminal if "GIT_PAGER" in extra else out, stderr=out,
                                 executable=str(program), start_new_session=True)
        os.close(terminal)
        child = None
        try:
            begin, limit = time.monotonic(), self.limits["child"]
            slow = lambda what, begin, limit, state="": Limit(impl.name, f"git {command}: {what}", time.monotonic() - begin, limit, state)
            if listener:
                listener.settimeout(limit)
                try:
                    connections.append(listener.accept()[0])
                except TimeoutError:
                    raise slow("no connection", begin, limit) from None
            else:
                while not mark.exists() and p.poll() is None and time.monotonic() - begin < limit:
                    time.sleep(0.02)
                if not mark.exists():
                    if p.poll() is None:
                        raise slow("no child runs", begin, limit)
                    return {"outcome": f"no child: {p.poll()} " + (top / "out").read_text(errors="replace")[:300]}, {}
                child = int(mark.read_text())
            time.sleep(0.3)  # Until the command waits for the child.
            spent, begin = processes(p.pid), time.monotonic()
            (os.killpg if group else os.kill)(p.pid, getattr(signal, "SIG" + sig))
            try:
                status = self.rests(p, begin)
            except Limit as limit:
                limit.program = limit.what["program"] = impl.name
                limit.what["command"] = f"git {command}: {limit.what['command']}"
                raise
            outcome = "goes on" if status is None else f"status {status}"
            how = {"seconds": round(time.monotonic() - begin, 1)}
            if status is None:
                how["processes"] = [(state, round(cpu - spent.get(pid, (0, 0))[1], 2)) for pid, (state, cpu) in processes(p.pid).items()]
            time.sleep(0.3)
            if child:
                try:
                    os.kill(child, 0)
                    outcome += ", child goes on"
                    os.kill(child, signal.SIGKILL)
                except ProcessLookupError:
                    outcome += ", child ended"
            if child and p.poll() is not None:
                # What the command left behind reports the end of the child.
                begin, limit = time.monotonic(), self.limits["end"]
                try:
                    while time.monotonic() - begin < limit:
                        os.killpg(p.pid, 0)
                        time.sleep(0.02)
                    raise slow("what it started has not ended", begin, limit, f"processes (state, CPU): {[*processes(p.pid).values()]}")
                except (ProcessLookupError, PermissionError):
                    how["left"] = round(time.monotonic() - begin, 1)
            for c in connections:
                c.close()
            if connections:
                time.sleep(1)  # A helper that is left reports the end of the connection.
            if p.poll() is None:
                begin, limit = time.monotonic(), self.limits["end"]
                try:
                    outcome += f", then status {p.wait(limit)}"
                except subprocess.TimeoutExpired:
                    raise slow("does not end after its child", begin, limit, f"processes (state, CPU): {[*processes(p.pid).values()]}") from None
            text = (top / "out").read_text(errors="replace").replace(str(repo), ".")
            files = sorted(stable(str(f.relative_to(repo))) for f in repo.rglob("*") if not f.is_dir() and "maintenance" not in f.name)
            return {"outcome": outcome, "messages": re.sub(r"127\.0\.0\.1:\d+", "HTTP", text), "files": files, "references": self.refs(repo)}, how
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
        return sum(self.guarded("parallel", f"parallel {mix}/{formats}", lambda: self.together(f"parallel {mix}/{formats}", impls, formats, mix))
                   for formats in self.args.formats.split(",") for mix, impls in mixes.items())

    def together(self, title, impls, formats, mix):
        base = self.prepare(f"parallel-{mix}-{formats}", OTHER + "git config gc.auto 0; git config maintenance.auto false; git config core.filesRefLockTimeout 5000; git config core.packedRefsTimeout 5000; git config reftable.lockTimeout 5000\n", formats, ())
        repo = self.copy(base, self.shared)
        made, runs, limits = collections.defaultdict(list), {i.name: collections.Counter() for i in impls}, []
        errors = {i.name: collections.Counter() for i in impls}

        def call(impl, *args, cwd=repo):
            runs[impl.name][args[0]] += 1
            try:
                p = self.git(cwd, *args, impl=impl)
            except Limit as limit:
                limits.append(limit.reason())
                return subprocess.CompletedProcess(args, 1, "", "")
            if p.returncode:
                text = re.sub(r"[0-9a-f]{40}|[0-9a-f]{7,}", "OID", stable((p.stderr.strip() or p.stdout.strip()).replace(str(repo), ".")))
                errors[impl.name][f"{args[0]}: {p.returncode}: " + " | ".join(text.splitlines()[:2])] += 1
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
                if call(impl, "update-ref", "refs/heads/shared", new, old).returncode == 0:
                    made["shared"].append(message)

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
        end = time.time() + self.args.seconds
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
            if not messages and not limits:
                wrong.append(f"{branch}: no commit succeeded")
        fsck = self.git(repo, "fsck", "--full", "--no-dangling", "--no-progress")
        if fsck.returncode:
            wrong.append("fsck: " + (fsck.stdout + fsck.stderr)[:300])
        locks = [str(p.relative_to(repo)) for p in repo.rglob("*.lock") if ".git/" in str(p)]
        # A process that was ended because of a limit leaves them.
        if locks and not limits:
            wrong.append(f"locks left: {locks}")
        every = [(count, f"{side}: {error}", error) for side in errors for error, count in errors[side].most_common()]
        wrong += [f"{count} x {name}" for count, name, error in every if not LOCKED.search(error) and not RACES.search(error)]
        print(f"{title}: {', '.join(f'{side}: {dict(x)}' for side, x in runs.items())}, {sum(map(len, made.values()))} commits, "
              f"{'not compared, ' if limits else ''}{len(wrong)} findings")
        for w in wrong:
            print("    WRONG " + w)
        for count, name, _ in every:
            print(f"    {count} x {name}")
        if limits:
            self.uncompared += 1
            for limit in limits:
                print(f"    NOT COMPARED {told(limit)}")
        sys.stdout.flush()
        self.record("parallel", title=title, runs=runs, commits=made, errors=errors, finding=wrong, **({"not_compared": limits} if limits else {}))
        shutil.rmtree(repo.parent, ignore_errors=True)
        shutil.rmtree(base)
        return len(wrong)


def named(files):
    """The lines of --only. From the results of a run: the faults that were not compared, with the steps at the index of
    their sequence. Also how many it leaves out, since they need --contents."""
    lines, without = [], 0
    for file in files:
        path = Path(file)
        records = [json.loads(line) for line in open(path / "results.jsonl" if path.is_dir() else path) if line.strip()]
        if not any("kind" in x for x in records):
            lines += records
            continue
        # A title can be in several parts, each with sequences of its own; the record of a part follows those of its cases.
        part = []
        for record in [*records, {"kind": "part", "part": ""}]:
            if record["kind"] != "part":
                part.append(record)
                continue
            left = [x for x in part if x["kind"] == "fault" and x.get("not_compared")]
            orders = {(x["hash"], x["title"]): x["sequences"] for x in part if x["kind"] == "order" and "sequences" in x}
            part = []
            if left and record["part"].split()[1:2] == ["contents"]:
                print(f"--only: {len(left)} of {record['part']} are not compared: they need --contents")
                without += len(left)
                continue
            lines += [{"title": x["title"], "hash": x["hash"], "fault": x["fault"], "operation": x["operation"],
                       "sequence": orders[x["hash"], x["title"]][x["sequence"] - 1]["ori"] if x.get("sequence") else "usual"} for x in left]
    for line in lines:
        if unknown := set(line) - {"title", "hash", "fault", "step", "operation", "sequence"}:
            sys.exit(f"--only: {line}: unknown {', '.join(sorted(unknown))}")
        if line.get("title", "").split("/")[0] not in SCENARIOS or not line["title"].endswith(("/files", "/reftable")):
            sys.exit(f"--only: {line}: no title SCENARIO/FORMAT")
    return lines, without


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--upstream", default=str(WORK / "upstream"))
    ap.add_argument("--ori", default=str(WORK / "ori-install"))
    ap.add_argument("--all", metavar="PREFIX", help="the installation of ori to run everything for")
    ap.add_argument("--results", metavar="DIR")
    ap.add_argument("--jobs", type=int, default=3)
    ap.add_argument("--every", type=int, help="only take each N-th step")
    ap.add_argument("--faults", default="KILL,TERM,INT,EIO,EACCES,ENOSPC")
    ap.add_argument("--formats", default="files,reftable")
    ap.add_argument("--hash", choices=("sha1", "sha256"))
    ap.add_argument("--only", metavar="FILE", action="append", help="only the faults that its lines name, or those that were not compared in these results")
    ap.add_argument("--sequences", metavar="NAME[/FORMAT]=N", action="append", default=[], help="how many sequences of steps at the index a scenario must have at least")
    ap.add_argument("--fsync", action="store_true", help="with core.fsync=all")
    ap.add_argument("--contents", action="store_true", help="only let writes to other files than objects and the index fail, and compare what all files contain")
    ap.add_argument("--share", metavar="K/N")
    ap.add_argument("--listing", action="store_true")
    ap.add_argument("--controls", action="store_true")
    ap.add_argument("--children", action="store_true")
    ap.add_argument("--parallel", action="store_true")
    ap.add_argument("--seconds", type=int)
    ap.add_argument("-v", "--verbose", action="store_true")
    ap.add_argument("scenarios", nargs="*")
    args = ap.parse_args()
    if args.only is not None:
        if args.all or args.scenarios or args.every or args.contents or args.controls or args.children or args.parallel:
            ap.error("--only names what to run")
        args.only, without = named(args.only)
        if not args.only:
            ap.error("--only names nothing")
        # A line without an algorithm is for that of --hash.
        algorithms = sorted({line.setdefault("hash", args.hash or "sha1") for line in args.only})
        if args.hash:
            args.only, algorithms = [line for line in args.only if line["hash"] == args.hash], [args.hash]
    if wrong := [x for x in args.sequences if not re.fullmatch(r"[\w-]+(/files|/reftable)?=[1-9]\d*", x) or re.split("[/=]", x)[0] not in SCENARIOS]:
        ap.error(f"--sequences: {' '.join(wrong)}")
    args.sequences = {name: int(count) for name, count in (x.split("=") for x in args.sequences)}
    if args.fsync:
        FSYNC.update(GIT_CONFIG_COUNT="1", GIT_CONFIG_KEY_0="core.fsync", GIT_CONFIG_VALUE_0="all")
    if args.all and not args.results:
        ap.error("--all needs --results")
    if args.share and not (args.all and re.fullmatch(r"([1-9]\d*)/([1-9]\d*)", args.share) and int(args.share.split("/")[0]) <= int(args.share.split("/")[1])):
        ap.error("--share needs --all and K/N")
    if unknown := [n for n in args.scenarios if (n not in LISTING if args.listing else n not in SCENARIOS and n not in CHILDREN)]:
        ap.error(f"no such scenario: {' '.join(unknown)}")
    args.ori = args.all or args.ori
    args.hash = args.hash or (None if args.all else "sha1")
    args.every = args.every or (5 if args.all else 1)
    args.seconds = args.seconds or (20 if args.all else 10)
    # A shell starts jobs in the background with SIGINT ignored, nohup ignores SIGHUP: so would the commands.
    signal.signal(signal.SIGINT, signal.default_int_handler)
    signal.signal(signal.SIGHUP, signal.SIG_DFL)
    harness = Harness(args)
    try:
        if args.all:
            return harness.all()
        if args.controls and args.listing:
            return bool(harness.listing_controls() or harness.uncompared)
        if args.listing:
            return bool(sum(run() for _, run in harness.listing_parts()) or harness.uncompared)
        if args.controls:
            return bool(harness.controls() or harness.uncompared)
        if args.children:
            return bool(harness.children(args.scenarios or list(CHILDREN)) or harness.uncompared)
        if args.parallel:
            return bool(harness.parallel() + (0 if MACOS else harness.stale()) or harness.uncompared)
        if args.only:
            findings = 0
            for algorithm in algorithms:
                args.hash = algorithm
                findings += sum(harness.scenario(*title.split("/")) for title in dict.fromkeys(line["title"] for line in args.only if line["hash"] == algorithm))
            return bool(findings or harness.uncompared or without)
        names = args.scenarios or list(WRITES if args.contents else SCENARIOS)
        findings = sum(harness.scenario(name, formats) for name in names for formats in args.formats.split(","))
        return bool(findings or harness.uncompared)
    finally:
        harness.remove()


if __name__ == "__main__":
    sys.exit(main())
