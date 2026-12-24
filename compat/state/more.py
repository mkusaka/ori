#!/usr/bin/env python3
"""Records further runs of upstream alone of scripts whose result depends on the time, below .work/state/upstream-more.

usage: more.py --times N [--upstream PREFIX] SCRIPT...

compare.py accepts a difference of ori in a test (class "seen") if one of these runs has the same form of the whole
test. The recording is that of run.py; the runs that are there stay, and N more are added.
"""
import argparse, hashlib, json, sys
from pathlib import Path

import programs, run


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--upstream", default=str(run.WORK / "upstream-install"))
    ap.add_argument("--lane", default="sha1-files", choices=list(run.LANES))
    ap.add_argument("--timeout", type=int, default=1800)
    ap.add_argument("--times", type=int, required=True)
    ap.add_argument("scripts", nargs="+")
    a = ap.parse_args()
    base = run.WORK / "state/upstream-more"
    build = {"upstream": programs.build(a.upstream), "harness": {name: hashlib.sha256((Path(run.__file__).parent / name).read_bytes()).hexdigest() for name in run.RECORDING}}
    if (path := base / "build.json").exists():
        if json.loads(path.read_text()) != build:
            sys.exit(f"{base} has runs of another upstream or harness")
    else:
        programs.observed(a.upstream, base / "programs/upstream", programs.GUI)
        path.write_text(json.dumps(build, indent=1) + "\n")
    for script in a.scripts:
        out = base / a.lane / script
        for _ in range(a.times):
            number = 1 + max([int(d.name) for d in out.glob("*")], default=0)
            with run.alone(a.lane, f"{script}.sh") as directory:
                result = run.run_one(f"{script}.sh", base / "programs/upstream", a.lane, directory, out / f"{number:03}", a.timeout)
            print(f"{script} {number:03}: exit {result['exit']}, {result['seconds']} s{', ' + result['failure'] if result['failure'] else ''}", flush=True)


if __name__ == "__main__":
    main()
