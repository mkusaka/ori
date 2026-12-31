"""Shared operation fixtures for timings, counters and sampled profiles."""

from contextlib import contextmanager
import os
from pathlib import Path
import shlex
import shutil
import subprocess as sp
import tempfile


PARALLEL = ("status-20", "add-20", "commit-20")
LIMITED_CLONES = ("clone-ssh-depth", "clone-ssh-filter")

EXTRA = [
    ("Looking", "diff", "diff", "hundred", 1),
    ("Looking", "diff-commits", "diff HEAD~24 HEAD", "history", 1),
    ("Looking", "log-1", "log -1", "history", 5),
    ("Looking", "log-20", "log -20", "history", 2),
    ("Looking", "log", "log", "history", 1),
    ("Looking", "log-path", "log -- bench-history", "history", 1),
    ("Looking", "show", "show", "history", 1),
    ("Looking", "grep", "grep -F needle", "history", 1),
    ("Looking", "blame", "blame -- bench-history", "history", 1),
    ("Asked by tools", "rev-list-count", "rev-list --count HEAD", "history", 2),
    ("Asked by tools", "branch", "branch", "", 5),
    ("Asked by tools", "tag", "tag", "", 5),
    ("Asked by tools", "symbolic-ref", "symbolic-ref HEAD", "", 5),
    ("Asked by tools", "show-ref", "show-ref", "", 5),
    ("Asked by tools", "config-get", "config --get core.bare", "", 5),
    ("Asked by tools", "for-each-ref", "for-each-ref", "", 5),
    ("Asked by tools", "ls-files", "ls-files -z", "", 2),
    ("Asked by tools", "merge-base", "merge-base HEAD HEAD~24", "history", 5),
    ("Recording", "commit-a", "commit -a -m record", "hundred", 1),
    ("Recording", "restore", "restore -- .", "hundred", 1),
    ("Recording", "reset", "reset", "stage", 1),
    ("Recording", "stash", "stash push -q", "hundred", 1),
    ("Moving and joining", "switch-near", "switch --detach HEAD~1", "history", 1),
    ("Moving and joining", "switch-far", "switch --detach HEAD~24", "history", 1),
    ("Moving and joining", "merge", "merge --no-edit", "history", 1),
    ("Moving and joining", "rebase", "rebase", "history", 1),
    ("Moving and joining", "cherry-pick", "cherry-pick", "history", 1),
    ("Moving and joining", "cherry-pick-packed", "cherry-pick base..topic", "packed", 1),
    ("Moving and joining", "revert", "revert --no-edit base..topic", "packed", 1),
    ("Worktrees", "worktree-add", "worktree add --detach", "linked", 1),
    ("Worktrees", "worktree-list", "worktree list --porcelain -z", "linked", 5),
    ("Worktrees", "worktree-remove", "worktree remove", "linked", 1),
    ("Worktrees", "status-20", "status --porcelain=v2 -z", "linked", 1),
    ("Worktrees", "add-20", "add -- bench-input", "linked", 1),
    ("Worktrees", "commit-20", "commit -qm record", "linked", 1),
    ("Network", "clone-ssh-depth", "clone -q --depth=1", "history", 1),
    ("Network", "clone-ssh-filter", "clone -q --filter=blob:none", "history", 1),
    *[
        ("Network", f"fetch-{transport}-{volume}", "fetch origin", "history", 1)
        for transport in ("local", "ssh")
        for volume in ("none", "little", "much")
    ],
    *[
        ("Network", f"clone-{transport}", "clone -q", "history", 1)
        for transport in ("local", "ssh")
    ],
    *[
        ("Network", f"push-{transport}-{volume}", "push -q", "push", 1)
        for transport in ("local", "ssh")
        for volume in ("one", "200", "new", "uptodate")
    ],
    ("Upkeep", "pack-objects", "pack-objects --stdout", "batch", 1),
    ("Recording", "add-sparse", "add -- bench-bulk/0", "history", 1),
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


def transport(label, directory, source, service):
    url = str(source)
    if "-ssh" in label:
        url = "ssh://loopback" + url
        script = directory / "ssh"
        # Accept only the server and path of this private fixture.
        config = ""
        if label == "clone-ssh-filter":
            # Checkout must fetch the tip blobs from this disposable server.
            os.environ.pop("GIT_NO_LAZY_FETCH", None)
            config = "-c uploadpack.allowFilter=true -c uploadpack.allowAnySHA1InWant=true "
        wrapper = ''
        if 'FORI_SERVER_LOG' in os.environ:
            wrapper = '"$FORI_LAUNCHER" --server '
            if 'FORI_PACE' in os.environ:
                wrapper = '"$FORI_PYTHON" "$FORI_PACE" ' + wrapper
        # Match connect.c and sq_quote_buf without evaluating remote shell text.
        quoted = ''.join("'\\" + c + "'" if c in "'!" else c for c in str(source))
        request = shlex.quote(f"git-{service} '{quoted}'")
        script.write_text(
            '#!/bin/sh\nwhile [ "$1" = -o ]; do shift 2; done\n'
            f'[ "$#" = 2 ] && [ "$1" = loopback ] && [ "$2" = {request} ] || exit 2\n'
            f'exec {wrapper}"$FORI_SERVER" {config}{service} "$FORI_SOURCE"\n'
        )
        script.chmod(0o700)
        # Both clients prefer this override to the fixture's GIT_SSH.
        os.environ.pop('GIT_SSH_COMMAND', None)
        os.environ.update(
            GIT_SSH=str(script), GIT_SSH_VARIANT="ssh", FORI_SOURCE=str(source)
        )
    elif 'FORI_SERVER_LOG' in os.environ:
        # Keep local cloning local: --upload-pack would force a service even
        # for clients that can copy a complete source without starting one.
        helper = directory / ('git-' + service)
        helper.write_text('#!/bin/sh\nunset GIT_EXEC_PATH\n'
                          f'exec "$FORI_LAUNCHER" --server "$FORI_SERVER" {service} "$@"\n')
        helper.chmod(0o700)
        os.environ.update(GIT_EXEC_PATH=str(directory), PATH=str(directory) + os.pathsep + os.environ['PATH'])
    return url


def push_fixture(git, label, directory, argv):
    # Public fixtures can be shallow. Give the same tree a real root, then
    # disconnect from the fixture before creating any sender-only objects.
    seed = directory / "seed"
    receiver = directory / "receiver"
    tree = git("rev-parse", "HEAD^{tree}").strip()
    git("init", "-q", "--bare", "-b", "main", seed)
    alternate = seed / "objects/info/alternates"
    alternate.write_text(str(Path.cwd() / ".git/objects") + "\n")
    base = git("-C", seed, "commit-tree", tree, "-m", "base").strip()
    git("-C", seed, "update-ref", "refs/heads/main", base)
    git("-C", seed, "repack", "-ad")
    alternate.unlink()
    git("-C", seed, "config", "receive.autoGC", "false")
    git("-C", seed, "config", "gc.auto", "0")
    git("clone", "-qn", seed, directory / "client")
    os.chdir(directory / "client")
    git("remote", "remove", "origin")
    volume = label.split("-")[-1]
    # A new branch has a new tip; up-to-date sends neither commands nor a pack.
    length = {"one": 1, "200": 200, "new": 1, "uptodate": 0}[volume]
    if length:
        stream = bytearray()
        for i in range(length):
            data = f"revision {i}\n".encode()
            stream.extend(
                b"commit refs/heads/main\ncommitter Test <test@example.org> 1704067200 +0000\ndata 4\nstep\n"
            )
            if not i:
                stream.extend(b"from " + base + b"\n")
            stream.extend(
                b"M 100644 inline bench-history\ndata %d\n" % len(data) + data + b"\n"
            )
        sp.run(
            [os.environ["FORI_SERVER"], "fast-import", "--quiet"],
            input=stream,
            check=True,
        )
        git("repack", "-ad")
    url = transport(label, directory, receiver, "receive-pack")
    target = "topic" if volume == "new" else "main"
    argv.extend([url, f"HEAD:refs/heads/{target}"])

    def reset():
        # Removing just the branch leaves the sent objects behind. Start each
        # arm with the exact same packs; never hardlink mutable refs or config.
        if receiver.exists():
            shutil.rmtree(receiver)
        shutil.copytree(
            seed,
            receiver,
            copy_function=lambda s, d: (
                os.link(s, d) if "/objects/pack/" in s else shutil.copy2(s, d)
            ),
        )

    reset()
    return reset


def verify_push(binary, name):
    receiver = Path.cwd().parent / "receiver"
    volume = name.split("/")[1].split("-")[-1]
    target = "topic" if volume == "new" else "main"
    expected = sp.check_output([binary, "rev-parse", "HEAD"])
    actual = sp.check_output(
        [binary, "-C", receiver, "rev-parse", "refs/heads/" + target]
    )
    if expected != actual:
        raise ValueError(f"push did not update {target}: {actual!r} != {expected!r}")
    sp.run(
        [binary, "-C", receiver, "fsck", "--connectivity-only", "--no-dangling"],
        check=True,
    )


def network(git, label, directory, argv):
    source = Path.cwd()
    os.environ['FORI_SOURCE'] = str(source)
    url = transport(label, directory, source, "upload-pack")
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


JOIN = ("merge", "rebase", "cherry-pick")


def divergent_tip(git, directory, path):
    # A sibling of HEAD adds one independent file. Both sides of the
    # merge have real changes; rebase must replay HEAD, not fast-forward.
    parent = git("rev-parse", "HEAD^1").strip()
    path.write_bytes(b"other side\n")
    previous = os.environ.get("GIT_INDEX_FILE")
    os.environ["GIT_INDEX_FILE"] = str(directory / "index")
    try:
        git("read-tree", parent)
        git("add", "-f", "--", path)
        tree = git("write-tree").strip()
    finally:
        path.unlink()
        if previous is None:
            del os.environ["GIT_INDEX_FILE"]
        else:
            os.environ["GIT_INDEX_FILE"] = previous
    return git("commit-tree", tree, "-p", parent, "-m", "sibling").strip().decode()


def packed_replay(git, label, directory):
    from sequence import history

    os.chdir(directory)
    git("init", "-q", "-b", "topic")
    git("config", "gc.auto", "0")
    git("config", "maintenance.auto", "false")
    sp.run(
        [os.environ["FORI_SERVER"], "fast-import", "--quiet"],
        input=history(1),
        check=True,
    )
    git("repack", "-adq")
    objects = Path(".git/objects")
    if not any(objects.glob("pack/*.idx")) or any(objects.glob("??/*")):
        raise ValueError("expected packed-only replay input")
    start = "onto" if label == "cherry-pick-packed" else "topic"
    git("switch", "-qf", "-c", "replay", start)


def check_clone(git, label):
    source = os.environ["FORI_SOURCE"]

    def clone(*args):
        return git("--no-lazy-fetch", "-C", "checkout", *args)

    tip = git("-C", source, "rev-parse", "HEAD")
    if (
        clone("rev-parse", "HEAD") != tip
        or clone("write-tree") != git("-C", source, "rev-parse", "HEAD:")
        or clone("status", "--porcelain")
    ):
        raise ValueError("incorrect clone checkout")
    if label not in LIMITED_CLONES:
        return tip
    if label == "clone-ssh-depth":
        boundary = Path("checkout/.git/shallow").read_bytes()
        if clone("rev-list", "HEAD") != tip or boundary != tip:
            raise ValueError("wrong depth-one boundary")
        return
    objects = clone("rev-list", "--objects", "--missing=print", "HEAD")
    missing = next((x[1:] for x in objects.splitlines() if x.startswith(b"?")), None)
    if (
        clone("rev-list", "--count", "HEAD")
        != git("-C", source, "rev-list", "--count", "HEAD")
        or clone("config", "--bool", "remote.origin.promisor").strip() != b"true"
        or clone("config", "remote.origin.partialclonefilter").strip() != b"blob:none"
        or not missing
        or git("-C", source, "cat-file", "-t", missing) != b"blob\n"
    ):
        raise ValueError("expected complete history with omitted blobs")


def check_parallel(git, label, directory):
    base = git("rev-parse", "HEAD")
    results = []
    commit = label == "commit-20"
    for i in range(20):
        def linked(*args):
            return git("-C", directory / str(i), *args)

        if (
            linked("rev-parse", "HEAD^" if commit else "HEAD") != base
            or linked("diff", "--cached", "--name-only", base.strip()) != b"bench-input\n"
            or linked("show", ":bench-input") != f"edit {i}\n".encode()
            or linked("diff", "--name-only")
        ):
            raise ValueError(f"wrong {label} result in worktree {i}")
        if commit:
            linked("diff", "--cached", "--quiet")
        results.append(linked("rev-parse", "HEAD") if commit else linked("write-tree"))
    return results


def check_worktree(git, label, path):
    # The fixture starts with just the primary checkout. A successful remove
    # can print nothing, and an add's progress line doesn't prove a checkout.
    admin = Path('.git/worktrees')
    try:
        entries = list(admin.iterdir())
    except FileNotFoundError:
        entries = []
    listing = git('worktree', 'list', '--porcelain', '-z')
    if label == 'worktree-remove':
        if entries or listing.count(b'\0\0') != 1:
            raise ValueError('worktree remove left a registration')
        try:
            path.lstat()
        except FileNotFoundError:
            return listing
        raise ValueError('worktree remove left the checkout path')

    head = git('rev-parse', 'HEAD').strip()
    record = b'worktree ' + os.fsencode(path) + b'\0HEAD ' + head + b'\0detached\0\0'
    if len(entries) != 1 or listing.count(b'\0\0') != 2 or not listing.endswith(record):
        raise ValueError('expected one detached checkout registered at HEAD')
    if (not (path / '.git').is_file()
            or git('-C', path, 'rev-parse', '--absolute-git-dir') != os.fsencode(entries[0].absolute()) + b'\n'
            or git('-C', path, 'rev-parse', '--show-toplevel') != os.fsencode(path) + b'\n'
            or git('-C', path, '--no-optional-locks', 'status', '--porcelain', '--untracked-files=all')):
        raise ValueError('missing, misdirected or dirty linked checkout')
    return listing


def check_edit(git, label, cmd):
    if label in ('worktree-add', 'worktree-remove'):
        return check_worktree(git, label, Path(cmd[-1]))
    if label.startswith('clone-'):
        return check_clone(git, label)
    if label.startswith('fetch-'):
        tip = git('rev-parse', 'refs/remotes/origin/main')
        if tip != git('-C', os.environ['FORI_SOURCE'], 'rev-parse', 'HEAD'):
            raise ValueError('wrong fetched tip')
        return tip
    if label in ("add-20", "commit-20"):
        return check_parallel(git, label, cmd[1])
    if label == "reset":
        if (
            git("write-tree") != git("rev-parse", "HEAD:")
            or Path("bench-input").read_bytes() != b"x" * 10
        ):
            raise ValueError("reset did not restore the index and preserve the worktree")
        return git("rev-parse", "HEAD")
    elif label == "add-sparse":
        paths = git("ls-files", "--sparse", "-z").split(b"\0")
        if not any(p.endswith(b"/") for p in paths):
            raise ValueError("no collapsed directory in sparse index")
        if git("rev-parse", ":bench-bulk/0") != git("hash-object", "bench-bulk/0"):
            raise ValueError("sparse edit not staged")
        return git("write-tree")
    elif label in ("cherry-pick-packed", "revert"):
        start = "onto" if label == "cherry-pick-packed" else "topic"
        if git("rev-parse", "HEAD^") != git("rev-parse", start) or git(
            "status", "--porcelain"
        ):
            raise ValueError("incorrect replay parent or dirty checkout")
        return git("rev-parse", "HEAD")


@contextmanager
def setup(git, label, change, tracked, root, argv):
    repo = Path.cwd()
    saved = os.environ.copy()
    with tempfile.TemporaryDirectory(dir=root) as tmp:
        directory = Path(tmp)
        linked = directory / "linked"
        try:
            if change == "packed":
                packed_replay(git, label, directory)
            if label == "add-sparse":
                git("sparse-checkout", "set", "--cone", "--sparse-index", "bench-bulk")
                Path("bench-bulk/0").write_bytes(b"sparse edit\n")
            if label in JOIN:
                added = Path("bench-join")
                if added.exists() or added.is_symlink():
                    raise ValueError("bench-join already exists")
                argv.append(divergent_tip(git, directory, added))
            if label.startswith("push-"):
                yield push_fixture(git, label, directory, argv), directory
                return
            if label.startswith(("fetch-", "clone-")):
                network(git, label, directory, argv)
            if change == "linked":
                if label in PARALLEL:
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
                        tree = directory / str(i)
                        git("worktree", "add", "-q", "--detach", tree)
                        if label != "status-20":
                            (tree / "bench-input").write_text(f"edit {i}\n")
                            if label == "commit-20":
                                git("-C", tree, "add", "--", "bench-input")
                elif label == "worktree-list":
                    git("worktree", "add", "-q", "--detach", linked)
                else:
                    argv.append(str(linked))

            def reset():
                if change == "packed":
                    git("checkout-index", "-f", "-u", "--", "file")
                if label in JOIN:
                    # The benchmark restores .git separately. Only the new
                    # path differs from the original worktree after a join.
                    added.unlink(missing_ok=True)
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
            if label == "add-sparse":
                git("sparse-checkout", "disable")
            if label.startswith("switch-"):
                reset()
            os.chdir(repo)
            os.environ.clear()
            os.environ.update(saved)
            if change == "linked":
                shutil.rmtree(directory)
                git("worktree", "prune", "--expire=now")


def command(binary, argv, label, directory):
    if label in PARALLEL:
        return [directory / "many", directory, binary, *argv]
    return [binary, *argv]
