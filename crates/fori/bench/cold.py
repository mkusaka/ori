"""Linux order diagnostic: separate guest page references, path activity and cold runs."""

import contextlib, json, os, subprocess as sp, sys, tempfile, time
from pathlib import Path

import bench, count, file_trace


def pages(lines, size):
    code, data = set(), set()
    for line in lines:
        if not line.startswith((b"I ", b" L ", b" S ", b" M ")):
            continue
        op, access = line.split()
        addr, length = access.split(b",")
        start = int(addr, 16)
        seen = code if op == b"I" else data
        seen.update(range(start // size, (start + int(length) - 1) // size + 1))
    if not code or not data:
        raise RuntimeError("missing guest references")
    return dict(page_size=size, instruction=len(code), data=len(data), distinct=len(code | data))


def trace(root, cmd, expected):
    path = root / "trace"
    actual = sp.check_output(["strace", "-f", "-ttt", "-yy", "-o", path, *cmd])
    if actual != expected:
        raise RuntimeError("output differs")
    with path.open(errors="replace") as lines:
        files = file_trace.files(lines, Path.cwd())
        lines.seek(0)
        # count.trace takes pid + syscall, file_trace.files also needs the timestamp.
        row = count.trace(f"{pid} {call}" for pid, _, call in (line.split(None, 2) for line in lines))
    if not files or not row["syscalls"].get("execve"):
        raise RuntimeError("missing file trace")
    row.update(paths=len(files), read_paths=sum(v[1] > 0 for v in files.values()))
    return row


def untracked(root, binary, args):
    bench.prepare("untracked", root, [])
    bench.git("config", "core.untrackedCache", "true")
    expected = bench.git("--no-optional-locks", "-c", "core.untrackedCache=false", *args)
    index = Path(".git/index")
    if b"UNTR" in index.read_bytes():
        raise RuntimeError("cache already primed")
    time.sleep(1.05)  # Move the index write past the directory mtime second.
    rows = {}
    for step in ("prime", "reuse"):
        events = root / step
        env = dict(os.environ, GIT_TRACE2_EVENT=str(events), GIT_TRACE2_EVENT_NESTING="20")
        if sp.check_output([binary, *args], env=env) != expected or b"UNTR" not in index.read_bytes():
            raise RuntimeError("untracked output or cache differs")
        rows[step] = {e["key"]: e["value"] for e in map(json.loads, events.read_text().splitlines())
                      if e.get("category") == "read_directory" and "key" in e}
    if int(rows["reuse"]["opendir"]) >= int(rows["prime"]["opendir"]):
        raise RuntimeError(f"no reuse: {rows}")
    for side, exe in [("git", bench.A), ("fori", binary)]:
        for mode in ("false", "true"):
            cmd = [exe, "--no-optional-locks", "-c", "core.untrackedCache=" + mode, *args]
            rows[f"{side}-{mode}"] = trace(root, cmd, expected)
    return rows


def main():
    bench.A = Path(os.environ["FORI_GIT"]).resolve()
    normal, ordered = (Path(p).resolve() for p in sys.argv[1:])
    out = Path("startup").resolve()
    os.environ.pop("GIT_OPTIONAL_LOCKS", None)
    with tempfile.TemporaryDirectory() as tmp, contextlib.chdir(tmp):
        root = Path.cwd()
        bench.environment(root)
        bench.fixture("go", root, root / "packs")
        launcher = bench.launcher(root)
        status = ["status", "--porcelain=v2", "-z"]
        if bench.git(*status):
            raise RuntimeError("dirty fixture")
        for label, args in [("head", ["rev-parse", "HEAD"]), ("status", status)]:
            expected = bench.git(*args)
            for side, exe in [("git", bench.A), ("fori", normal), ("ordered", ordered)]:
                cmd = [exe, *args]
                row = trace(root, cmd, expected)
                row["cold"] = bench.measure(launcher, cmd, Path(os.devnull), 1, True, faults=True)
                with sp.Popen(["valgrind", "--tool=lackey", "--trace-mem=yes", *cmd],
                              stdout=sp.DEVNULL, stderr=sp.PIPE) as proc:
                    row["guest"] = pages(proc.stderr, os.sysconf("SC_PAGE_SIZE"))
                    if proc.wait():
                        raise RuntimeError("guest trace failed")
                (out / f"cold-{label}-{side}.json").write_text(json.dumps(row, indent=2))
                print(label, side, row, flush=True)
        (out / "own-cache.json").write_text(json.dumps(untracked(root, normal, status), indent=2))


if __name__ == "__main__":
    main()
