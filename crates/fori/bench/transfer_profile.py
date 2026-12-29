"""Decompose clone, fetch and push on the real bench fixtures, outside timed pairs.

Linux CI: --a /path/to/git --b /path/to/fori --size small|go|go-200.
--smoke checks the recordings without timing or strace. The replay starts a
real stateful receive-pack with exactly the bytes the sender wrote; no client
wait or SSH startup. Server and sender can overlap, so don't subtract medians.
"""

import argparse
import collections
import json
import os
from pathlib import Path
import re
import statistics
import subprocess as sp
import sys
import tempfile


# A pipe to tee would hold stdout open waiting for EOF while send-pack waits
# for the receiver. Stop copying when the actual receiver exits instead.
def record():
    import threading

    env = os.environ.copy()
    env.pop("GIT_EXEC_PATH", None)
    env["PATH"] = env["ORIGINAL_PATH"]
    peer = env["PROFILE_PEER"]
    if sys.argv[1:] not in ([peer], ["receive-pack", peer]):
        raise SystemExit("unexpected receive-pack arguments")
    with sp.Popen(
        [env["REAL_GIT"], "receive-pack", peer], stdin=sp.PIPE, env=env, bufsize=0
    ) as child:

        def copy():
            with open(env["WIRE"], "xb", buffering=0) as wire:
                while block := os.read(0, 65536):
                    wire.write(block)
                    view = memoryview(block)
                    while view:
                        view = view[os.write(child.stdin.fileno(), view) :]
                child.stdin.close()

        threading.Thread(target=copy, daemon=True).start()
        raise SystemExit(child.wait())


if (
    __name__ == "__main__"
    and os.environ.get("WIRE")
    and Path(sys.argv[0]).name == "git-receive-pack"
):
    record()

import bench
import cases
import file_trace


def capture(cmd, root, peer):
    wire = root / "input.pack-stream"
    wire.unlink(missing_ok=True)
    helper = root / "helpers" / "git-receive-pack"
    if not helper.exists():
        helper.parent.mkdir()
        helper.write_bytes(
            f"#!{sys.executable}\n".encode() + Path(__file__).read_bytes()
        )
        helper.chmod(0o700)
    env = dict(
        os.environ,
        PROFILE_PEER=str(peer),
        WIRE=str(wire),
        REAL_GIT=str(bench.A),
        FORI_SERVER=str(helper),
        GIT_EXEC_PATH=str(helper.parent),
        ORIGINAL_PATH=os.environ["PATH"],
        PATH=str(helper.parent) + os.pathsep + os.environ["PATH"],
    )
    sp.run(cmd, env=env, check=True, timeout=60)
    return wire


def describe(wire):
    data = wire.read_bytes()
    offset = commands = 0
    while True:
        size = int(data[offset : offset + 4], 16)
        if not size:
            offset += 4
            break
        if size < 4 or size > len(data) - offset:
            raise ValueError("bad push pkt-line")
        commands += 1
        offset += size
    pack = data[offset:]
    if pack and (not pack.startswith(b"PACK") or len(pack) < 32):
        raise ValueError("expected pack after commands")
    return dict(
        commands=commands,
        wire_bytes=len(data),
        pack_bytes=len(pack),
        objects=int.from_bytes(pack[8:12], "big"),
    )


def events(cmd, root, data):
    trace = root / "events"
    trace.unlink(missing_ok=True)
    with data.open("rb") as stdin:
        sp.run(
            cmd,
            stdin=stdin,
            stdout=sp.DEVNULL,
            check=True,
            env=dict(os.environ, GIT_TRACE2_EVENT=str(trace)),
        )
    rows = []
    for line in trace.read_text().splitlines():
        item = json.loads(line)
        if item["event"] == "child_start":
            rows.append(
                dict(args=item["argv"][:4], pid=item["sid"], child=item["child_id"])
            )
        if item["event"] == "child_exit":
            for row in reversed(rows):
                if (row["pid"], row["child"]) == (item["sid"], item["child_id"]):
                    row["seconds"] = item["t_rel"]
                    break
    return rows


def fetch_reads(lines, receiver):
    # A server pack can have the same basename. Count only the receiver's descriptors.
    reads = (line.lstrip() for line in lines if ' pread64(' in line or '<... pread64 resumed>' in line)
    totals = {ext: dict(calls=0, bytes=0, repeated_bytes=0) for ext in ('.pack', '.idx')}
    spans = collections.defaultdict(list)
    for path, name, args, ret in file_trace.accesses(reads, receiver):
        file = Path(path)
        if name != 'pread64' or file.parent != Path('.git/objects/pack') or file.suffix not in totals:
            continue
        offset = args.rpartition(',')[2].partition(')')[0].strip()
        if not offset.isdecimal() or not ret.isdecimal():
            raise ValueError('invalid receiver pread64 range')
        start, size = int(offset), int(ret)
        totals[file.suffix]['calls'] += 1
        totals[file.suffix]['bytes'] += size
        spans[file].append((start, start + size))
    # Subtract each file's union of returned ranges, regardless of process or order.
    for file, ranges in spans.items():
        end = 0
        for start, stop in sorted(ranges):
            totals[file.suffix]['repeated_bytes'] += max(0, min(end, stop) - start)
            end = max(end, stop)
    return totals


def syscalls(cmd, root):
    log = root / "strace"
    sp.run(
        [
            "strace",
            "-qq",
            "-f",
            "-r",
            "-T",
            *(['-y'] if cmd[1:] == ['fetch', 'origin'] else []),
            "-s",
            "160",
            "-o",
            log,
            "-e",
            "trace=%file,%process,read,pread64,write",
            *cmd,
        ],
        check=True,
    )
    counts = collections.Counter()
    programs = []
    # Per-syscall wall time under ptrace is diagnostic only. Exclude
    # unfinished/resumed pairs from sums; count starts once, across PIDs.
    seconds = collections.Counter()
    links = []
    with log.open(errors="replace") as lines:
        for line in lines:
            match = re.match(r"\s*\d+\s+\d+\.\d+\s+(\w+)\(", line)
            if not match:
                continue
            name = match[1]
            counts[name] += 1
            if duration := re.search(r"<([0-9.]+)>$", line):
                seconds[name] += float(duration[1])
            if name == "execve" and " = -1 " not in line:
                programs.append(line[:320].rstrip())
            if name in ("link", "linkat") and len(links) < 16:
                links.append(line.rstrip())
    if not programs:
        raise ValueError("strace produced no recognized executions")
    result = dict(calls=counts, execs=programs, traced_seconds=seconds, link_examples=links)
    if cmd[1:] == ['fetch', 'origin']:
        with log.open(errors='replace') as lines:
            result['receiver_pread'] = fetch_reads(lines, Path.cwd())
    return result


def operations(size):
    ops = ["clone-local", "clone-ssh"] if size != "go" else []
    if size != "go-200":
        ops.append('fetch-local-much')
        ops.extend(label for label in bench.LABELS if label.startswith(('push-', 'fetch-ssh-')))
    return ops


def profile(args, root):
    bench.environment(root)
    repo = bench.fixture(args.size, root, args.cache)
    exe = None if args.smoke else bench.launcher(root)
    for _, label, _, data, command, save in bench.workloads(repo, root, operations(args.size)):
        restore = save("base")
        push = label.startswith("push-")
        peer = Path.cwd().parent / "receiver"
        for client in (bench.A, args.b):
            cmd = command(client)
            row = dict(op=label, client=client.name, size=args.size)

            def run(argv, stdin):
                samples = []
                for _ in range(1 if args.smoke else args.starts):
                    restore()
                    if args.smoke:
                        with stdin.open("rb") as f:
                            sp.run(argv, stdin=f, stdout=sp.DEVNULL, check=True)
                    else:
                        samples.append(bench.measure(exe, argv, stdin, 1, False))
                    if push:
                        cases.verify_push(bench.A, args.size + "/" + label + "/plain")
                    elif label.startswith('fetch-'):
                        cases.check_edit(bench.git, label, argv)
                    elif bench.git("-C", "checkout", "rev-parse", "HEAD") != bench.git(
                        "-C", repo, "rev-parse", "HEAD"
                    ):
                        raise ValueError("wrong clone tip")
                return samples

            row["full"] = run(cmd, data)
            if push:
                restore()
                wire = capture(cmd, root, peer)
                cases.verify_push(bench.A, args.size + "/" + label + "/plain")
                row.update(describe(wire))
                server = [bench.A, "receive-pack", peer]
                row["server"] = run(server, wire)
                restore()
                row["server_children"] = events(server, root, wire)
                cases.verify_push(bench.A, args.size + "/" + label + "/plain")
            elif label.startswith('clone-'):
                checkout = Path("checkout")
                row["tracked"] = (
                    len(bench.git("-C", checkout, "ls-files", "-z").split(b"\0")) - 1
                )
                packs = list((repo / ".git/objects/pack").glob("pack-*"))
                row["source_files"] = {p.name: p.stat().st_size for p in packs}
                row["hardlinks"] = [
                    p.name
                    for p in packs
                    if (checkout / ".git/objects/pack" / p.name).exists()
                    and p.samefile(checkout / ".git/objects/pack" / p.name)
                ]
                no_checkout = [*cmd[:-2], "-n", *cmd[-2:]]
                row["no_checkout"] = run(no_checkout, data)
                if label == "clone-local":
                    row["copy_no_checkout"] = run(
                        [*cmd[:-2], "-n", "--no-hardlinks", *cmd[-2:]], data
                    )
                    if not args.smoke:
                        restore()
                        row["no_checkout_trace"] = syscalls(no_checkout, root)
            if label in ('clone-ssh', 'fetch-ssh-much', 'fetch-local-much'):
                receive = no_checkout if label == 'clone-ssh' else cmd
                for threads in (1, 4):
                    row[f'threads_{threads}'] = run([client, '-c', f'pack.threads={threads}', *receive[1:]], data)
            if client == args.b and not push and not args.smoke:
                restore()
                with data.open('rb') as stream:
                    if label.startswith('fetch-'):
                        probe = bench.fetch_probe(cmd, stream, root, row, FORI_TRACE_RECEIVE='1')
                        probe.check_returncode()
                        cases.check_edit(bench.git, label, cmd)
                    else:
                        probe = sp.run(cmd, stdin=stream, stdout=sp.DEVNULL, stderr=sp.PIPE,
                                       env=dict(os.environ, FORI_TRACE_RECEIVE='1'), check=True)
                row['queues'] = [dict((k, int(v)) for k, v in re.findall(r'(\w+)=(\d+)', line))
                                 for line in probe.stderr.decode(errors='replace').splitlines()
                                 if line.startswith('receive: objects=')]
                print(label, 'queues', row['queues'])
            if client == bench.A:
                restore()
                row["git_children"] = events(cmd, root, data)
            if not args.smoke:
                restore()
                row.update(syscalls(cmd, root))
            yield row
        restore()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--size", choices=["small", "go", "go-200"], required=True)
    parser.add_argument("--a", type=Path, required=True)
    parser.add_argument("--b", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=Path("profiles"))
    parser.add_argument("--cache", type=Path, default=Path.home() / ".cache/fori-packs")
    parser.add_argument("--starts", type=int, default=5)
    parser.add_argument("--smoke", action="store_true")
    args = parser.parse_args()
    if args.starts < 1:
        parser.error("positive starts required")
    bench.A = args.a.resolve()
    args.b = args.b.resolve()
    args.cache = args.cache.resolve()
    out = args.out.resolve()
    out.mkdir(exist_ok=True, parents=True)
    rows = []
    with tempfile.TemporaryDirectory() as tmp:
        try:
            for row in profile(args, Path(tmp).resolve()):
                rows.append(row)
                (out / f"transfer-{args.size}.json").write_text(
                    json.dumps(rows, indent=2)
                )
                print(
                    row["op"],
                    row["client"],
                    {
                        k: round(statistics.median(s["wall_ns"] for s in v) / 1e6, 3)
                        for k, v in row.items()
                        if k in ("full", "no_checkout", "copy_no_checkout", "server", "threads_1", "threads_4")
                        and v
                    },
                    flush=True,
                )
        finally:
            os.chdir(out)


if __name__ == "__main__":
    main()
