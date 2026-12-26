#!/usr/bin/env python3
"""Keeps the raw results of a run in the repository.

usage: archive.py LABEL [--os darwin] [--logs FILE...] [--tree NAME=DIR]...

Writes compat/results/<os>-<commit>/: the records of all lanes and what identifies
the build (meta.json) and the numbers of processes, the report made from them, and the logs of the
comparisons with upstream (compat/diff). Refuses lanes of different builds or of
a modified checkout. Existing results are never overwritten. The paths and names of
the machine are replaced, see ../local.py; everything else is as it was recorded.
"""
import argparse, gzip, io, json, os, subprocess, sys, tarfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "compat"))
import local
RUNS = Path(os.environ.get("ORI_WORK", ROOT / ".work")) / "runs"


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("label")
    ap.add_argument("--os", default="darwin")
    ap.add_argument("--logs", nargs="*", default=[], type=Path)
    ap.add_argument("--tree", action="append", default=[], metavar="NAME=DIR", help="all files below DIR, as NAME.tar.gz")
    a = ap.parse_args()
    lanes = sorted(p.parent for p in (RUNS / a.label).glob("*/results.jsonl"))
    metas = [json.loads((lane / "meta.json").read_text()) for lane in lanes]
    builds = {(m.get("ori_commit"), m["binary_sha256"], bool(m.get("ori_dirty"))) for m in metas}
    if len(builds) != 1:
        sys.exit(f"no single build: {builds or 'no results'}")
    commit, _, dirty = builds.pop()
    if dirty or not commit:
        sys.exit("the build is not that of a commit")
    out = ROOT / "compat" / "results" / f"{a.os}-{commit[:12]}"
    out.mkdir(parents=True)
    for lane, meta in zip(lanes, metas):
        (out / f"{lane.name}.meta.json").write_text(json.dumps(meta, indent=1) + "\n")
        # No time in the header: the same results give the same file.
        (out / f"{lane.name}.jsonl.gz").write_bytes(gzip.compress(local.clean((lane / "results.jsonl").read_bytes()), 9, mtime=0))
        if (lane / "processes").exists():
            (out / f"{lane.name}.processes.gz").write_bytes(gzip.compress(local.clean((lane / "processes").read_bytes()), 9, mtime=0))
    report = subprocess.run([sys.executable, str(Path(__file__).parent / "report.py"), a.label, "--os", a.os,
                             *(x for c in ("environment", "display", "different", "unsupported", "not-run")
                               for x in ("--list", c))], capture_output=True, text=True)
    (out / "report.txt").write_bytes(local.clean((report.stdout + report.stderr).encode()))
    if a.logs:
        data = io.BytesIO()
        with tarfile.open(fileobj=data, mode="w") as tar:
            for log in sorted(a.logs):
                info = tarfile.TarInfo(log.name)
                content = local.clean(log.read_bytes())
                info.size = len(content)
                tar.addfile(info, io.BytesIO(content))
        (out / "comparisons.tar.gz").write_bytes(gzip.compress(data.getvalue(), 9, mtime=0))
    for tree in a.tree:
        name, _, directory = tree.partition("=")
        data = io.BytesIO()
        with tarfile.open(fileobj=data, mode="w") as tar:
            for file in sorted(p for p in Path(directory).rglob("*") if p.is_file() and not p.is_symlink()):
                info, content = tarfile.TarInfo(str(file.relative_to(directory))), local.clean(file.read_bytes())
                info.size = len(content)
                tar.addfile(info, io.BytesIO(content))
        (out / f"{name}.tar.gz").write_bytes(gzip.compress(data.getvalue(), 9, mtime=0))
    print(out.relative_to(ROOT))


main()
