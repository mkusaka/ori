"""Read-only command profiling. Never record fixture setup or restoration."""

from collections import defaultdict
import os
from pathlib import Path
import re
import subprocess as sp
import bench


SHORT = (
    "show",
    "log-20",
    "log",
    "log-path",
    "merge-base",
    "rev-list-count",
    "for-each-ref",
    "branch",
    "head",
)


def accesses(lines, repo):
    pending = {}
    for line in lines:
        m = re.match(r"(\d+)\s+\d+\.\d+\s+(.*)", line)
        if not m:
            continue
        pid, text = m.groups()
        if text.endswith("<unfinished ...>"):
            pending[pid] = text.removesuffix("<unfinished ...>")
            continue
        if text.startswith("<..."):
            text = pending.pop(pid, "") + text.partition("resumed>")[2]
        name, _, args = text.partition("(")
        # A quoted buffer can itself contain ') = 123'. Use the final result.
        match = re.match(r".*\)\s+=\s+(\S+)", text)
        if not match or match[1].startswith("-"):
            continue
        ret = match[1]
        if name in ("open", "openat", "openat2", "creat"):
            fd = re.search(r"=\s+\d+<(/[^>]+)>", text)
        elif name in (
            "stat",
            "lstat",
            "access",
            "newfstatat",
            "statx",
            "readlink",
            "readlinkat",
            "faccessat",
            "faccessat2",
        ):
            fd = re.search(r'"([^"\n]+)"', args)
            if not fd:
                fd = re.search(r"\d+<(/[^>]+)>", args)
        else:
            fd = re.search(r"\d+<(/[^>]+)>", args)
        if not fd:
            continue
        yield fd[1].removeprefix(str(repo) + "/"), name, args, ret


def files(lines, repo):
    # Keep byte counts from successful reads separate from mapped lengths:
    # a mapping is not evidence that any particular page was faulted in.
    rows = defaultdict(lambda: [0, 0, 0])
    for path, name, args, ret in accesses(lines, repo):
        row = rows[path]
        row[0] += 1
        if (
            name in ("read", "pread64", "readv", "preadv", "preadv2")
            and ret.isdecimal()
        ):
            row[1] += int(ret)
        elif name in ("mmap", "mmap2"):
            length = args.split(",", 2)[1].strip()
            if length.isdecimal():
                row[2] += int(length)
    return rows


def report(path, arms):
    rows = [
        "file\tgit calls\tgit read bytes\tgit mmap bytes\tfori calls\tfori read bytes\tfori mmap bytes"
    ]
    for name in sorted(set().union(*arms)):
        values = [str(v) for arm in arms for v in arm.get(name, (0, 0, 0))]
        rows.append("\t".join([name, *values]))
    path.write_text("\n".join(rows) + "\n")


def profile(prefix, cmd, starts, *, stdin=sp.DEVNULL):
    # Only a silent launcher and repeated invocations run under perf. The
    # comm filter removes the launcher; no Git setup can pollute Git samples.
    data = str(prefix) + ".data"
    loop = 'n=$1; shift; while [ "$n" -gt 0 ]; do "$@" || exit $?; n=$((n-1)); done'
    sp.run(
        [
            "perf",
            "record",
            "-g",
            "-e",
            "cpu-clock:u",
            "-F",
            "3999",
            "-o",
            data,
            "--",
            "/bin/sh",
            "-c",
            loop,
            "repeat",
            str(starts),
            *cmd,
        ],
        stdin=stdin,
        stdout=sp.DEVNULL,
        check=True,
    )
    text = sp.check_output(
        [
            "perf",
            "report",
            "--stdio",
            "--no-children",
            "--call-graph",
            "none",
            "--comms",
            Path(cmd[0]).name,
            "--percentage",
            "relative",
            "--sort",
            "symbol",
            "-i",
            data,
        ],
        text=True,
        errors="replace",
    )
    Path(str(prefix) + ".perf.txt").write_text(text)
    print(f"### {prefix.name} — {starts} starts\n```text")
    print("\n".join(text.splitlines()[:30]))
    print("```")


def collect(args, root):
    repo = bench.fixture(args.size, root, args.cache.resolve())
    for _, name, _, _, command, save in bench.workloads(repo, root, args.ops):
        restore = save("base")
        arms = []
        for side, binary in [("git", args.a), ("fori", args.b)]:
            restore()
            cmd = command(binary)
            prefix = args.out / f"{args.size}-{name}-{side}"
            log = Path(str(prefix) + ".strace")
            with Path(str(prefix) + ".stderr").open("wb") as errors:
                sp.run(
                    ["strace", "-f", "-yy", "-ttt", "-T", "-o", log, *cmd],
                    stdin=sp.DEVNULL,
                    stdout=sp.DEVNULL,
                    stderr=errors,
                    check=True,
                )
            with log.open(errors="replace") as lines:
                arms.append(files(lines, repo))
        report(args.out / f"{args.size}-{name}.tsv", arms)
        if not args.collect:
            for side, binary in [("git", args.a), ("fori", args.b)]:
                restore()
                profile(
                    args.out / f"{args.size}-{name}-{side}",
                    command(binary),
                    1 if bench.TINY else args.starts,
                )
        restore()
    os.chdir(args.out)
