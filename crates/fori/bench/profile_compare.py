#!/usr/bin/env python3
"""Profile one workload with both clients and list where the CPU time goes.

python3 bench/profile_compare.py GIT FORI DIRECTORY [--runs N] [--folded DIR] -- SHELL-SCRIPT

The script runs in DIRECTORY with "git" resolving to the client under test, N times under
samply, which follows child processes, so bursts of commands that last a few milliseconds add up.
CPU time is what the kernel charged to each sampled thread, not the number of samples.
"""
import argparse, collections, gzip, json, os, re, resource, shutil, subprocess as sp, tempfile
from pathlib import Path


def symbols(path):
    data = json.loads(path.read_text())
    strings, libs = data["string_table"], {}
    for lib in data["data"]:
        table = lib["symbol_table"]
        libs[lib["debug_name"]] = {a: strings[table[i]["symbol"]] for a, i in lib["known_addresses"]}
    return libs


def plain(name):
    name = re.sub(r"::h[0-9a-f]{16}$", "", name)
    # Drop type arguments, then reduce "<Type as Trait>::method" to the type.
    while (short := re.sub(r"(?<=[\w:])<[^<>]*>", "", name)) != name:
        name = short
    return re.sub(r"<([^<> ]+)(?: as [^<>]*)?>", r"\1", name).replace("fori_", "") or "?"


def stacks(path):
    """Yield (process, frames from the root, CPU milliseconds) for each sample."""
    profile = json.loads(gzip.decompress(path.read_bytes()))
    known = symbols(path.with_name(path.name.replace(".json.gz", ".json.syms.json")))
    libs = profile["libs"]
    for thread in profile["threads"]:
        text = thread["stringArray"]
        frames, funcs, resources = (thread[t] for t in ("frameTable", "funcTable", "resourceTable"))
        table, samples = thread["stackTable"], thread["samples"]

        def label(frame):
            func = frames["func"][frame]
            resource = funcs["resource"][func]
            lib = libs[resources["lib"][resource]] if resource is not None and resource >= 0 else None
            name = known.get(lib["debugName"], {}).get(frames["address"][frame]) if lib else None
            return plain(name or text[funcs["name"][func]])

        seen = {None: ()}

        def expand(stack):
            path = []
            while stack not in seen:
                path.append(stack)
                stack = table["prefix"][stack]
            for s in reversed(path):
                seen[s] = seen[table["prefix"][s]] + (label(table["frame"][s]),)
                stack = s
            return seen[stack]

        for stack, cpu in zip(samples["stack"], samples["threadCPUDelta"]):
            if stack is not None and cpu:
                yield thread["processName"], expand(stack), cpu / 1000


def measure(client, name, args, directory):
    with tempfile.TemporaryDirectory() as root:
        root = Path(root)
        (root / "bin").mkdir()
        (root / "bin/git").symlink_to(Path(client).resolve())
        env = dict(os.environ, PATH=f"{root}/bin:{os.environ['PATH']}", GIT_CONFIG_NOSYSTEM="1",
                   GIT_CONFIG_GLOBAL="/dev/null", LC_ALL="C")
        # The kernel's own total shows how much the profiler missed: it loses short threads in bursts.
        before = resource.getrusage(resource.RUSAGE_CHILDREN)
        for _ in range(args.runs):
            sp.run([args.shell, "-c", args.script], cwd=directory, env=env, stdout=sp.DEVNULL, stderr=sp.DEVNULL)
        after = resource.getrusage(resource.RUSAGE_CHILDREN)
        real = 1000 * (after.ru_utime + after.ru_stime - before.ru_utime - before.ru_stime) / args.runs
        out = root / "profile.json.gz"
        sp.run([args.samply, "record", "--save-only", "--unstable-presymbolicate", "-r", str(args.rate), "-o", out,
                "--iteration-count", str(args.runs), "--", args.shell, "-c", args.script],
               cwd=directory, env=env, check=True, stdout=sp.DEVNULL, stderr=sp.DEVNULL)
        own, whole, folded, total = (collections.Counter() for _ in range(4))
        for process, frames, cpu in stacks(out):
            if process in ("sh", "bash", "dash"):
                continue
            cpu /= args.runs
            total["all"] += cpu
            own[frames[-1]] += cpu
            for frame in set(frames):
                whole[frame] += cpu
            folded[";".join((process, *frames))] += cpu
        if args.folded:
            lines = (f"{stack} {round(1000 * cpu)}\n" for stack, cpu in folded.most_common())
            (args.folded / f"{name}.folded").write_text("".join(lines))
        return real, total["all"], own, whole


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("git")
    parser.add_argument("fori")
    parser.add_argument("directory", type=Path)
    parser.add_argument("--runs", type=int, default=20)
    parser.add_argument("--top", type=int, default=18)
    # Each sample stops the thread; a high rate mostly measures the profiler in code full of system calls.
    parser.add_argument("--rate", type=int, default=250)
    parser.add_argument("--samply", default="samply")
    # macOS does not let a profiler into its own signed shells.
    parser.add_argument("--shell", default=shutil.which("bash", path="/opt/homebrew/bin:/usr/local/bin:/bin:/usr/bin"))
    parser.add_argument("--folded", type=Path, help="also write collapsed stacks for a flame graph")
    parser.add_argument("script")
    args = parser.parse_args()
    for name, client in (("git", args.git), ("fori", args.fori)):
        real, total, own, whole = measure(client, name, args, args.directory)
        print(f"{name}: {real:.2f} ms CPU for each run, of which {100 * total / real:.0f}% is below")
        for title, table in (("self", own), ("with callees", whole)):
            print(f"  {title}")
            # Entry points that contain everything say nothing.
            rows = [r for r in table.most_common() if r[1] < 0.985 * total]
            for frame, cpu in rows[: args.top]:
                print(f"  {cpu:9.2f} {100 * cpu / total:5.1f}%  {frame[:110]}")


if __name__ == "__main__":
    main()
