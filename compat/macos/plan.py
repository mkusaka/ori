#!/usr/bin/env python3
"""The jobs of a run of the whole comparison on macOS, as the matrix for the workflow.

usage: plan.py all|STEP [K]      all shares of all steps, or of one, or only its K-th; all is without "official", which the
                                  whole comparison has from a machine of the project

A share takes about 10 to 30 minutes on a machine of GitHub Actions, of which 5 can run at once (4 were seen, in December 2026).
"""
import json, sys

SHARES = {"diff": 10, "processes": 10, "german": 10, "fuzz": 10, "faults": 16, "listing": 4, "state": 20, "official": 8, "tty": 2}

if __name__ == "__main__":
    step, only = sys.argv[1], sys.argv[2:]
    steps = [s for s in SHARES if s != "official"] if step == "all" else [step]
    print(json.dumps({"include": [{"step": s, "share": k, "of": SHARES[s]} for s in steps for k in range(1, SHARES[s] + 1) if not only or only == [str(k)]]}))
