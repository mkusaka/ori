"""Profile dense and sparse linear log walks. Only --check is for local use."""

import argparse, contextlib, json, os, subprocess as sp, tempfile
from pathlib import Path

import bench, count, file_trace


def fixture(length):
    bench.git("init", "-q", "-b", "main", "--object-format=sha1")
    with sp.Popen([bench.A, "fast-import", "--quiet"], stdin=sp.PIPE) as proc:
        for i in range(length):
            # Each root differs; the rare path changes once per hundred commits.
            body = f"{i:08}"
            entry = f"M 100644 inline dense\ndata 8\n{body}\n"
            if i % 100 == 0:
                entry += f"M 100644 inline rare\ndata 8\n{body}\n"
            proc.stdin.write((f"commit refs/heads/main\ncommitter A <a@b> {1700000000+i} +0000\n"
                              f"data 8\n{body}\n{entry}\n").encode())
        proc.stdin.close()
        if proc.wait():
            raise RuntimeError("fast-import failed")
    if int(bench.git("rev-list", "--count", "HEAD")) != length:
        raise RuntimeError("incomplete history")


def probe(prefix, cmd, inflate, root, length, path, side):
    trace = root / "trace"
    events = root / "events"
    events.unlink(missing_ok=True)
    sp.run(cmd, env=dict(os.environ, GIT_TRACE2_EVENT=str(events)), stdout=sp.DEVNULL, check=True)
    bloom = {}
    for line in events.read_text().splitlines():
        event = json.loads(line)
        if event.get("category") == "bloom" and event.get("key") == "statistics":
            bloom = event["value"]
    if prefix.name.startswith("bloom-rare-") and not bloom.get("definitely_not"):
        raise RuntimeError(f"no Bloom negatives: {prefix.name}")
    sp.run(["strace", "-f", "-e", "trace=read,readv,pread64,write,writev", "-o", trace, *cmd],
           stdout=sp.DEVNULL, check=True)
    with trace.open() as lines:
        row = count.trace(lines)
    calls = row["syscalls"]
    row["reads_per_commit"] = sum(calls.get(k, 0) for k in ("read", "readv", "pread64")) / length
    row["bloom"] = bloom
    # One first-parent comparison per commit (root vs empty), except definite negatives.
    row["comparisons_per_commit"] = (length - bloom.get("definitely_not", 0)) / length if path else 0
    row.update(count.inflated([inflate, *cmd[1:]], Path(os.devnull), lambda: None, root, side))
    if "bytes_inflated" not in row:
        # An ID-only walk can be answered entirely by the commit graph.
        control = count.inflated([inflate, "log", "-1"], Path(os.devnull), lambda: None, root, side)
        if cmd[1:] != ["log", "--format=%H"] or not control.get("bytes_inflated"):
            raise RuntimeError(f"missing inflate counter: {prefix.name}")
        row.update(bytes_inflated=0, control_bytes_inflated=control["bytes_inflated"])
    prefix.with_suffix(".json").write_text(json.dumps(row, indent=2))
    print(prefix.name, row, flush=True)
    file_trace.profile(prefix, cmd, 1)
    prefix.with_suffix(".data").unlink()


def display(root, out, binary, counter, check):
    data = root / "ids"
    data.write_bytes(bench.git("rev-list", "-1001", "--objects", "--no-object-names", "HEAD"))
    launcher = None if check else bench.launcher(root)
    for name, args in [("patch", ["log", "-1001", "-p"]), ("show", ["show"]), ("batch", ["cat-file", "--batch"]),
                       ("headers", ["cat-file", "--batch-check"])]:
        source = Path(os.devnull) if name in ('patch', 'show') else data
        for side, exe in [("git", bench.A), ("fori", binary)]:
            cmd = [exe, *args]
            with source.open("rb") as stream:
                result = sp.check_output(cmd, stdin=stream)
            if side == "git":
                expected = result
            elif expected != result:
                raise RuntimeError(f"{name} output differs")
            if check:
                continue
            prefix = out / f"display-{name}-{side}"
            row = count.inflated([exe if side == "git" else counter, *args], source, lambda: None, root, side)
            row["samples"] = [bench.measure(launcher, cmd, source, 1, False) for _ in range(5)]
            prefix.with_suffix(".json").write_text(json.dumps(row, indent=2))
            with source.open("rb") as stream:
                file_trace.profile(prefix, cmd, 100 if name == 'show' else 1, stdin=stream)
            prefix.with_suffix(".data").unlink()
        print(name, len(expected), "bytes equal")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true")
    parser.add_argument("--fori", type=Path, required=True)
    parser.add_argument("--inflate", type=Path)
    args = parser.parse_args()
    if not args.check and not args.inflate:
        parser.error("supply --inflate with the counter build")
    bench.A = Path(os.environ["FORI_GIT"]).resolve()
    binary = args.fori.resolve()
    counter = args.inflate.resolve() if args.inflate else None
    length = 101 if args.check else 100_001
    out = Path("log-profile").resolve()
    if not args.check:
        out.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory() as tmp, contextlib.chdir(tmp):
        root = Path.cwd()
        bench.environment(root)
        fixture(length)
        display(root, out, binary, counter, args.check)
        for graph in ("none", "graph", "bloom"):
            if graph != "none":
                bench.git("commit-graph", "write", "--reachable",
                          "--changed-paths" if graph == "bloom" else "--no-changed-paths")
            for label, flags in [("log", []), ("dense", ["--", "dense"]), ("rare", ["--", "rare"]),
                                 ("decorate", ["--decorate"]), ("date", ["--date=raw"]),
                                 ("ids", ["--format=%H"])]:
                for side, exe in [("git", bench.A), ("fori", binary)]:
                    cmd = [exe, "log", *flags]
                    data = sp.check_output(cmd)
                    if side == "git":
                        expected = data
                    elif data != expected:
                        raise RuntimeError(f"{graph}/{label} output differs")
                    if not args.check:
                        probe(out / f"{graph}-{label}-{side}", cmd, exe if side == "git" else counter,
                              root, length, label in ("dense", "rare"), side)
                print(graph, label, len(data), "bytes equal")


if __name__ == "__main__":
    main()
