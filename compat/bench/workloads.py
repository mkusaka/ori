"""What is measured. See README.md: existing entries are fixed.

Each workload has a repository from bench.py, a preparation that upstream runs
before every single run without being timed, the timed script, and a check that
upstream runs afterwards. `git` is the implementation under test in the timed
script only. $R is the directory of the source repositories, $O a file name
outside of the repository for output, $N a number that differs between runs of
one implementation but not between implementations.
"""
from collections import namedtuple

Workload = namedtuple("Workload", "name repo prepare script check")
STATE = "git rev-parse HEAD; git write-tree; git for-each-ref; git status --porcelain=v2"
REFS = "git for-each-ref; git fsck --connectivity-only"
TOUCH = "git reset -q --hard && git clean -qfdx"
EDIT_FEW = TOUCH + " && for f in $(git ls-files | awk 'NR % 997 == 0' | head -20); do echo $N >>$f; done"
EDIT_MANY = TOUCH + " && git ls-files -z | awk 'BEGIN{RS=\"\\0\"} NR % 20 == 0' | while read -r f; do echo $N >>\"$f\"; done"
NEW = TOUCH + " && mkdir new && for i in $(seq 1000); do echo $i $N >new/$i; done"

W = [
    # Reading a worktree.
    *(Workload(f"status-clean-{r}", r, TOUCH + " && git status >/dev/null", "git status --porcelain", STATE)
      for r in ("small", "git", "many")),
    Workload("status-stale-many", "many", TOUCH + " && git ls-files -z | xargs -0 touch", "git status --porcelain", STATE),
    Workload("status-edited-many", "many", EDIT_FEW, "git status --porcelain", STATE),
    Workload("status-untracked-many", "many", NEW, "git status --porcelain -uall", STATE),
    Workload("status-sparse-many", "sparse", "git status >/dev/null", "git status --porcelain", STATE),
    Workload("status-parallel-many", "many", TOUCH, "for i in 1 2 3 4; do git status --porcelain >$O.$i & done; wait; cat $O.?", STATE),
    Workload("diff-edited-many", "many", EDIT_MANY, "git diff", STATE),
    Workload("diff-commits-git", "git", "true", "git diff v2.40.0 v2.45.0", "true"),
    # Changing the index and the worktree.
    Workload("add-few-many", "many", EDIT_FEW, "git add -A", STATE),
    Workload("add-many-many", "many", EDIT_MANY, "git add -A", STATE),
    Workload("add-new-git", "git", NEW, "git add new", STATE),
    Workload("add-one-small", "small", TOUCH + " && echo $N >>f1", "git add f1", STATE),
    Workload("commit-small", "small", TOUCH + " && git checkout -q -B work main && echo $N >>f1 && git add f1", "git commit -q -m x", STATE),
    Workload("commit-many", "many", TOUCH + " && git checkout -q -B work main && echo $N >>d1/f1 && git add d1/f1", "git commit -q -m x", STATE),
    Workload("switch-near-many", "many", TOUCH + " && git checkout -q main", "git switch -q near", STATE),
    Workload("switch-far-git", "git", TOUCH + " && git checkout -q v2.40.0", "git checkout -q v2.45.0", STATE),
    Workload("reset-hard-many", "many", EDIT_MANY, "git reset -q --hard", STATE),
    Workload("worktree-add-git", "git", "rm -rf ../wt && git worktree prune", "git worktree add -q --detach ../wt HEAD", "git -C ../wt write-tree; git -C ../wt status --porcelain=v2"),
    Workload("worktree-add-many", "many", "rm -rf ../wt && git worktree prune", "git worktree add -q --detach ../wt HEAD", "git -C ../wt write-tree; git -C ../wt status --porcelain=v2"),
    # History.
    Workload("log-git", "git", "true", "git log --format='%H %an %s'", "true"),
    Workload("log-path-git", "git", "true", "git log --oneline -- builtin/merge.c", "true"),
    Workload("log-patch-git", "git", "true", "git log -p -300", "true"),
    Workload("blame-git", "git", "true", "git blame --porcelain diff.c", "true"),
    Workload("grep-git", "git", "true", "git grep -n 'struct [a-z_]*list'", "true"),
    Workload("rev-list-objects-git", "git", "true", "git rev-list --objects --all", "true"),
    # Merging.
    Workload("merge-clean-many", "many", TOUCH + " && git checkout -q -B work main", "git merge -q -m x side", STATE),
    Workload("merge-conflict-many", "many", "git merge --abort 2>/dev/null; " + TOUCH + " && git checkout -q -B work main", "git merge -q -m x clash >/dev/null; true", "git ls-files -s; git status --porcelain=v2"),
    Workload("merge-tree-git", "git", "true", "git merge-tree --write-tree v2.45.0 v2.40.4", "true"),
    Workload("rebase-many", "many", TOUCH + " && git checkout -q -B work side", "git rebase -q main", STATE),
    # Transfer; both ends are the implementation under test.
    Workload("clone-local-git", "empty", "rm -rf c", "git clone -q --bare --no-local $R/git/.git c", "git -C c for-each-ref; git -C c fsck --connectivity-only"),
    Workload("clone-hardlink-git", "empty", "rm -rf c", "git clone -q $R/git c", "git -C c write-tree; git -C c status --porcelain=v2"),
    Workload("clone-many", "empty", "rm -rf c", "git clone -q --no-local $R/many c", "git -C c write-tree; git -C c status --porcelain=v2"),
    Workload("clone-shallow-git", "empty", "rm -rf c", "git clone -q --bare --no-local --depth 1 $R/git/.git c", "git -C c for-each-ref; git -C c fsck --connectivity-only"),
    Workload("clone-partial-git", "empty", "rm -rf c", "git clone -q --bare --no-local --filter=blob:none $R/git/.git c", "git -C c for-each-ref"),
    Workload("fetch-nothing-git", "fetch", "true", "git fetch -q", REFS),
    Workload("fetch-new-git", "fetch", "git update-ref -d refs/remotes/origin/new; git fetch -q origin; git repack -adq", "git fetch -q origin +refs/tags/v2.45.0:refs/remotes/origin/new", REFS),
    Workload("push-git", "git", "rm -rf ../dst && git init -q --bare ../dst && git push -q ../dst v2.44.0:refs/heads/x", "git push -q ../dst v2.45.0:refs/heads/x", "git -C ../dst for-each-ref; git -C ../dst fsck --connectivity-only"),
    # Maintenance.
    Workload("repack-git", "empty", "rm -rf c && git clone -q --bare $R/git/.git c", "git -C c repack -adq", "git -C c fsck --connectivity-only; git -C c count-objects -v"),
    Workload("repack-loose", "empty", "rm -rf c && cp -R $R/loose/.git c", "git -C c repack -adq", "git -C c fsck; git -C c count-objects -v"),
    Workload("gc-loose", "empty", "rm -rf c && cp -R $R/loose/.git c", "git -C c gc -q", "git -C c fsck; git -C c count-objects -v"),
    Workload("fsck-loose", "loose", "true", "git fsck", "true"),
    Workload("index-pack-git", "empty", "rm -f x.*; cp $R/git/.git/objects/pack/*.pack x.pack", "git index-pack x.pack", "git verify-pack x.idx && git show-index <x.idx | git hash-object --stdin"),
    Workload("commit-graph-git", "git", "rm -rf .git/objects/info/commit-graph*", "git commit-graph write --reachable", "git commit-graph verify"),
    # Many references.
    Workload("for-each-ref-files", "refs-files", "true", "git for-each-ref", "true"),
    Workload("for-each-ref-reftable", "refs-reftable", "true", "git for-each-ref", "true"),
    *(Workload(f"update-ref-{f}", f"refs-{f}", "git update-ref -d refs/heads/n", "git update-ref refs/heads/n HEAD", "git for-each-ref | git hash-object --stdin") for f in ("files", "reftable")),
    *(Workload(f"update-refs-stdin-{f}", f"refs-{f}", "git for-each-ref --format='delete %(refname)' refs/new | git update-ref --stdin",
               "for i in $(seq 1000); do echo create refs/new/$i HEAD; done | git update-ref --stdin", "git for-each-ref | git hash-object --stdin") for f in ("files", "reftable")),
    Workload("pack-refs-files", "refs-files", "git for-each-ref --format='update %(refname) HEAD' refs/tags | git update-ref --stdin", "git pack-refs --all", "git for-each-ref | git hash-object --stdin"),
]
