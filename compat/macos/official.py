#!/usr/bin/env python3
"""The official tests with upstream and with ori on the same machine, all lanes, for a share of the scripts in scope.

usage: official.py --share K/N --out DIR [--jobs N] [--ori PREFIX]

Every test that upstream passes is a case. The manifest of macOS is counted as well, but another machine may lack something that it
needs: a test that both skip is "not run", and is never counted as equal. DIR/lanes.tsv has a line for each script and lane,
DIR/tests.tsv the tests that are not equal, DIR/summary.txt the numbers. The status is 1 if something differs, 5 if something has no record.
"""
import argparse, collections, json, os, subprocess, sys
from pathlib import Path

COMPAT = Path(__file__).resolve().parents[1]
sys.path[:0] = [str(COMPAT / "linux"), str(COMPAT / "harness")]
sys.dont_write_bytecode = True
import report, share

WORK = Path(os.environ.get("ORI_WORK", COMPAT.parent / ".work"))
LANES = json.loads((COMPAT / "harness/lanes.json").read_text())


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--share", required=True)
    ap.add_argument("--out", type=Path, required=True)
    ap.add_argument("--jobs", type=int, default=3)
    ap.add_argument("--ori", type=Path, default=WORK / "ori-install", help="the installation of ori")
    a = ap.parse_args()
    k, n = map(int, a.share.split("/"))
    scripts = share.shares(share.official(), n)[k - 1]
    (a.out / "scripts.json").write_text(json.dumps(scripts))
    label, records = f"official-{k}", {}
    for lane in LANES:
        for impl in ("upstream", "ori"):
            subprocess.run([sys.executable, COMPAT / "harness/run.py", "--impl", impl, *(["--ori-dir", a.ori / "bin"] if impl == "ori" else []), "--lane", lane,
                            "--label", f"{label}-{impl}", "--jobs", str(a.jobs), "--timeout", "3600", *scripts])
            file = WORK / "runs" / f"{label}-{impl}" / lane / "results.jsonl"
            records[lane, impl] = {r["script"]: r for r in map(json.loads, open(file))} if file.exists() else {}
    lines, differ, counts = [], [], collections.Counter()
    for lane in LANES:
        for script in scripts:
            up, ori = (records[lane, impl].get(script) for impl in ("upstream", "ori"))
            complete = bool(up and ori) and not any(r["timeout"] or r["bail"] or r["plan"] is None for r in (up, ori))
            lines.append(f"{script}\t{lane}\t{'recorded' if complete else 'NOT RECORDED'}")
            if not complete:
                continue
            x, y = ({t["n"]: t for t in r["tests"]} for r in (up, ori))
            if up["skip_all"] or ori["skip_all"]:
                counts["whole scripts skipped by both" if up["skip_all"] and ori["skip_all"] else "whole scripts skipped by one"] += 1
                if bool(up["skip_all"]) != bool(ori["skip_all"]):
                    differ.append(f"{script}\t{lane}\t-\tskipped\t{up['skip_all']}\t{ori['skip_all']}")
            for i in sorted(x.keys() | y.keys()):
                p, q = (s.get(i, {}).get("status", "missing") for s in (x, y))
                counts[f"{p}" if p == q else f"upstream {p}, ori {q}"] += 1
                if p != q:
                    differ.append(f"{script}\t{lane}\t{i}\t{(x.get(i) or y[i])['title']}\t{p}\t{q}")
    (a.out / "lanes.tsv").write_text("\n".join(lines) + "\n")
    (a.out / "tests.tsv").write_text("".join(d + "\n" for d in differ))
    rows, digest = report.load_manifest("darwin")
    rows, manifest = [r for r in rows if r[0] in set(scripts)], {}
    for impl in ("upstream", "ori"):
        classes = collections.Counter()
        for lane in LANES:
            if evaluated := report.evaluate(rows, {}, f"{label}-{impl}", lane):
                classes.update(cls for _, cls in evaluated[0].values())
        manifest[impl] = {c: classes[c] for c in report.CLASSES if classes[c]}
    text = [f"official tests, share {a.share}: {len(scripts)} scripts, {len(LANES)} lanes", *(f"  {v:6} {key}" for key, v in counts.most_common()),
            f"manifest darwin.tsv {digest[:12]}, {sum(manifest['upstream'].values())} tests of these scripts:", *(f"  {impl}: {json.dumps(v)}" for impl, v in manifest.items())]
    (a.out / "summary.txt").write_text("\n".join(text) + "\n")
    print("\n".join(text + differ[:200]))
    missing = [line for line in lines if "NOT RECORDED" in line]
    print(*missing, sep="\n")
    sys.exit(5 if missing else 1 if differ else 0)


if __name__ == "__main__":
    main()
