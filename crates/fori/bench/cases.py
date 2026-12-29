"""Shared operation fixtures for timings, counters and sampled profiles."""

from contextlib import contextmanager
import os
from pathlib import Path
import shutil
import subprocess as sp
import tempfile


EXTRA = [
    ("Looking", "diff", "diff", "hundred", 1),
    ("Looking", "diff-commits", "diff HEAD~24 HEAD", "history", 1),
    ("Looking", "log-20", "log -20", "history", 2),
    ("Looking", "log", "log", "history", 1),
    ("Looking", "log-path", "log -- bench-history", "history", 1),
    ("Looking", "show", "show", "history", 1),
    ("Looking", "grep", "grep -F needle", "history", 1),
    ("Looking", "blame", "blame -- bench-history", "history", 1),
    ("Asked by tools", "rev-list-count", "rev-list --count HEAD", "history", 2),
    ("Asked by tools", "branch", "branch", "", 5),
    ("Asked by tools", "for-each-ref", "for-each-ref", "", 5),
    ("Asked by tools", "ls-files", "ls-files -z", "", 2),
    ("Asked by tools", "merge-base", "merge-base HEAD HEAD~24", "history", 5),
    ("Recording", "commit-a", "commit -a -m record", "hundred", 1),
    ("Recording", "restore", "restore -- .", "hundred", 1),
    ("Recording", "reset", "reset", "stage", 1),
    ("Recording", "stash", "stash push -q", "hundred", 1),
    ("Moving and joining", "switch-near", "switch --detach HEAD~1", "history", 1),
    ("Moving and joining", "switch-far", "switch --detach HEAD~24", "history", 1),
    ("Worktrees", "worktree-add", "worktree add --detach", "linked", 1),
    ("Worktrees", "worktree-list", "worktree list --porcelain -z", "linked", 5),
    ("Worktrees", "worktree-remove", "worktree remove", "linked", 1),
    ("Worktrees", "status-20", "status --porcelain=v2 -z", "linked", 1),
    *[
        ("Network", f"fetch-{transport}-{volume}", "fetch origin", "history", 1)
        for transport in ("local", "ssh")
        for volume in ("none", "little", "much")
    ],
    *[
        ("Network", f"clone-{transport}", "clone -q", "history", 1)
        for transport in ("local", "ssh")
    ],
    ("Upkeep", "pack-objects", "pack-objects --stdout", "batch", 1),
]


def history(git, tiny):
    # The public pack fixtures have only one commit. Keep their shallow boundary.
    path = Path("bench-history")
    bulk = Path("bench-bulk")
    bulk.mkdir()
    for i in range(8 if tiny else 512):
        (bulk / str(i)).write_bytes((f"file {i}\n" * (2 if tiny else 256)).encode())
    length = 24 if tiny else 128
    # Do not refresh every tracked path in the kernel tree for each setup
    # commit. The index already names exactly the tree to record.
    parent = git("rev-parse", "HEAD").strip()
    for i in range(length):
        if i == length - 24:
            git("add", bulk)
        with path.open("a") as f:
            f.write(f"needle {i}\n")
        git("add", path)
        tree = git("write-tree").strip()
        parent = git("commit-tree", tree, "-p", parent, "-m", f"history-{i}").strip()
    git("update-ref", "HEAD", parent)
    # Keep reset cost independent of the number of loose objects.
    git("repack", "-d")


def network(git, label, directory, argv):
    source = Path.cwd()
    url = str(source)
    if "-ssh" in label:
        url = "ssh://loopback" + url
        script = directory / "ssh"
        # Accept only the server and path of this private fixture.
        script.write_text(
            '#!/bin/sh\nwhile [ "$1" = -o ]; do shift 2; done\n'
            '[ "$1" = loopback ] || exit 2\n'
            'exec "$FORI_SERVER" upload-pack "$FORI_SOURCE"\n'
        )
        script.chmod(0o700)
        os.environ.update(
            GIT_SSH=str(script), GIT_SSH_VARIANT="ssh", FORI_SOURCE=str(source)
        )
    os.chdir(directory)
    if label.startswith("clone-"):
        git("init", "-q")
        argv.extend([url, "checkout"])
        return
    git("init", "-q", "-b", "client")
    git("config", "gc.auto", "0")
    git("config", "maintenance.auto", "false")
    git("remote", "add", "origin", url)
    behind = {"none": 0, "little": 1, "much": 24}[label.split("-")[-1]]
    oid = git("-C", source, "rev-parse", f"HEAD~{behind}").strip().decode()
    git(
        "fetch",
        "-q",
        "--update-shallow",
        str(source),
        f"{oid}:refs/remotes/origin/main",
    )


@contextmanager
def setup(git, label, change, tracked, root, argv):
    repo = Path.cwd()
    saved = os.environ.copy()
    with tempfile.TemporaryDirectory(dir=root) as tmp:
        directory = Path(tmp)
        linked = directory / "linked"
        try:
            if label.startswith(("fetch-", "clone-")):
                network(git, label, directory, argv)
            if change == "linked":
                if label == "status-20":
                    sp.run(
                        [
                            "cc",
                            "-O2",
                            Path(__file__).resolve().with_name("many.c"),
                            "-o",
                            directory / "many",
                        ],
                        check=True,
                    )
                    for i in range(20):
                        git("worktree", "add", "-q", "--detach", directory / str(i))
                elif label == "worktree-list":
                    git("worktree", "add", "-q", "--detach", linked)
                else:
                    argv.append(str(linked))

            def reset():
                if label.startswith("clone-"):
                    shutil.rmtree(directory / "checkout", ignore_errors=True)
                if label in ("worktree-add", "worktree-remove"):
                    shutil.rmtree(linked, ignore_errors=True)
                    if label == "worktree-remove":
                        git("worktree", "add", "-q", "--detach", linked)
                if label in ("restore", "stash"):
                    git("checkout-index", "-f", "--", *tracked)
                    for p in tracked:
                        with p.open("ab") as f:
                            f.write(b"change\n")
                if label.startswith("switch-"):
                    git("checkout-index", "-f", "--", "bench-history")
                    if label == "switch-far":
                        paths = git("ls-files", "-z", "bench-bulk").split(b"\0")[:-1]
                        git("checkout-index", "-f", "--", *paths)

            yield reset, directory
        finally:
            if label.startswith("switch-"):
                reset()
            os.chdir(repo)
            os.environ.clear()
            os.environ.update(saved)
            if change == "linked":
                shutil.rmtree(directory)
                git("worktree", "prune", "--expire=now")


def command(binary, argv, label, directory):
    if label == "status-20":
        return [directory / "many", directory, binary]
    return [binary, *argv]
