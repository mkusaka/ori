#!/usr/bin/env python3
"""The jobs of a run of the whole comparison, as the matrix for the workflows linux-full.yml and macos-full.yml.

usage: plan.py linux|macos all|STEP [K]      all shares of all steps, or of one, or only its K-th; "all" is without those of APART

The numbers of shares are chosen so that a share takes about 10 to 20 minutes on a machine of GitHub Actions (times.tsv), and 30 to 60 on macOS, where
few machines run at once and each has to prepare itself first. The steps with
the longest shares come first, so that none of them is left alone at the end. 5 machines run at once for macOS, and 20 for Linux, of
which linux-full.yml leaves some to the tests of each push.
"""
import json, sys

SHARES = {
    "linux": {"faults": 20, "state": 10, "again": 1, "processes": 3, "diff": 3, "german": 3, "controls-faults": 1, "listing": 2, "fuzz": 4, "official": 4, "wire": 5,
              "controls-diff": 1, "controls-state": 1},
    "macos": {"faults": 16, "listing": 2, "diff": 6, "processes": 6, "german": 5, "state": 10, "official": 8, "tty": 2, "fuzz": 3},
}
# On macOS the official tests are compared by hand, with upstream on the same machine: the manifest is from another version of the system.
APART = {"linux": [], "macos": ["official"]}


def steps(system, step):
    return [s for s in SHARES[system] if s not in APART[system]] if step == "all" else [step]


if __name__ == "__main__":
    system, step, only = sys.argv[1], sys.argv[2], sys.argv[3:]
    print(json.dumps({"include": [{"step": s, "share": k, "of": SHARES[system][s]} for s in steps(system, step) for k in range(1, SHARES[system][s] + 1) if not only or only == [str(k)]]}))
