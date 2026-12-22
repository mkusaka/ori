#!/usr/bin/env python3
"""Git merge driver for docs/porting-map.tsv: merges by upstream file name.

    git config merge.porting-map.driver 'python3 compat/merge_porting_map.py %O %A %B'
    echo 'docs/porting-map.tsv merge=porting-map' >> .git/info/attributes

If both sides changed the status of a file, the incoming one wins and is
reported so that it can be reviewed.
"""
import sys


def read(path):
    rows = {}
    with open(path, encoding="utf-8") as f:
        for line in f:
            rows[tuple(line.split("\t")[:2])] = line
    return rows


base, ours, theirs = (read(p) for p in sys.argv[1:4])
out = []
for key, line in ours.items():
    if key in theirs:
        new = theirs[key]
        if new != line and new != base.get(key):
            if line != base.get(key):
                print(f"both changed {key[0]}:\n  ours   {line}  theirs {new}", end="", file=sys.stderr)
            line = new
    elif base.get(key) == line:
        continue  # removed by the other side
    out.append(line)
out += [line for key, line in theirs.items() if key not in ours and base.get(key) != line]
with open(sys.argv[2], "w", encoding="utf-8") as f:
    f.writelines(out)
