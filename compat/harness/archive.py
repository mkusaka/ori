#!/usr/bin/env python3
"""Keeps the raw results of a run in the repository.

usage: archive.py LABEL [--os darwin] [--logs FILE...]

Writes compat/results/<os>-<commit>/: the records of all lanes and what identifies
the build (meta.json) and the numbers of processes, as they are, the report made from them, and the logs of the
comparisons with upstream (compat/diff). Refuses lanes of different builds or of
a modified checkout. Existing results are never overwritten.
"""
import argparse, gzip, io, json, os, subprocess, sys, tarfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
RUNS = Path(os.environ.get("ORI_WORK", ROOT / ".work")) / "runs"


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("label")
    ap.add_argument("--os", default="darwin")
    ap.add_argument("--logs", nargs="*", default=[], type=Path)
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
        (out / f"{lane.name}.jsonl.gz").write_bytes(gzip.compress((lane / "results.jsonl").read_bytes(), 9, mtime=0))
        if (lane / "processes").exists():
            (out / f"{lane.name}.processes.gz").write_bytes(gzip.compress((lane / "processes").read_bytes(), 9, mtime=0))
    report = subprocess.run([sys.executable, str(Path(__file__).parent / "report.py"), a.label, "--os", a.os,
                             *(x for c in ("environment", "display", "different", "unsupported", "not-run")
                               for x in ("--list", c))], capture_output=True, text=True)
    (out / "report.txt").write_text(report.stdout + report.stderr)
    if a.logs:
        data = io.BytesIO()
        with tarfile.open(fileobj=data, mode="w") as tar:
            for log in sorted(a.logs):
                info = tarfile.TarInfo(log.name)
                info.size = log.stat().st_size
                tar.addfile(info, io.BytesIO(log.read_bytes()))
        (out / "comparisons.tar.gz").write_bytes(gzip.compress(data.getvalue(), 9, mtime=0))
    print(out.relative_to(ROOT))


main()
