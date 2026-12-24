#!/usr/bin/env python3
"""Which status each command of the cases in compat/diff/cases ends with, for upstream alone.

    compat/audit/reached.py [--jobs N] FILE    runs what FILE does not have yet and appends to it
    compat/audit/reached.py --show FILE        the statuses of each command, and how often

docs/exit-statuses.tsv says which statuses C can return; with this one sees which of them no case reaches.
Only the first of several variants of a case is run."""
import argparse
import collections
import concurrent.futures as cf
import json
import re
import sys
import tempfile
import threading
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "diff"))
import run  # noqa: E402

CASES = HERE.parent / "diff/cases"
GROUPS = set("""bisect bundle commit-graph config fsmonitor--daemon history hook maintenance multi-pack-index notes reflog refs
remote repo scalar sparse-checkout stash submodule submodule--helper worktree""".split())


def jobs():
    for path in sorted(p for p in CASES.iterdir() if not p.suffix):
        setup, variants = (CASES / f"{path.name}{end}" for end in (".setup", ".env"))
        setup = setup.read_text() if setup.exists() else ""
        for variant in variants.read_text().splitlines()[:1] if variants.exists() else [""]:
            for line in path.read_text().splitlines():
                # The observers would be in the way of the others, as in run.py.
                if line and not line.startswith(("#", "waits:")) and "$!" not in line:
                    yield path.name, setup, variant, line


def command(words):
    """The program and its subcommand, without the options before that."""
    program, *words = words
    while words and words[0].startswith("-"):
        del words[:2 if words[0] in ("-c", "-C") else 1]
    name = words[:1] if program == "git" else [program]
    words = words[1:] if program == "git" else words
    return " ".join(name + [w for w in words[:1] if name[0] in GROUPS and re.fullmatch("[a-z][a-z-]+", w)])


def show(file):
    found = collections.defaultdict(collections.Counter)
    for entry in map(json.loads, file.open()):
        for text in entry["statuses"]:
            status, _, words = text.partition(": ")
            found[command(words.split() or ["?"]) or "git"][status] += 1
    for name, statuses in sorted(found.items()):
        print(name, *(f"{s}:{n}" for s, n in sorted(statuses.items())), sep="\t")


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--jobs", type=int, default=1)
    ap.add_argument("--show", action="store_true")
    ap.add_argument("file", type=Path)
    args = ap.parse_args()
    if args.show:
        return show(args.file)
    done = {(x["case"], x["variant"], x["line"]) for x in map(json.loads, args.file.open())} if args.file.exists() else set()
    upstream, thread = run.WORK / "upstream/bin-wrappers", threading.local()

    def observe(job):
        name, setup, variant, line = job
        variables = dict(word.split("=", 1) for word in variant.split())
        areas = thread.__dict__.setdefault("areas", {})
        if (name, variant) not in areas:
            top = Path(tempfile.mkdtemp(dir=scratch)) / "w"
            areas[name, variant] = top, run.prepare(upstream, setup, variables, top, CASES)
        top, before = areas[name, variant]
        found = run.statuses(upstream, re.sub("^known:", "", line), variables, top, CASES, before)
        return {"case": name, "variant": variant, "line": line, "statuses": sorted(found.elements())}

    with tempfile.TemporaryDirectory(prefix="ori-reached-") as scratch, cf.ThreadPoolExecutor(args.jobs) as pool, args.file.open("a") as out:
        scratch = Path(scratch).resolve()
        for entry in pool.map(observe, [j for j in jobs() if (j[0], j[2], j[3]) not in done]):
            out.write(json.dumps(entry) + "\n")
            out.flush()


if __name__ == "__main__":
    main()
