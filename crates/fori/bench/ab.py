"""Null experiment: both arms use the same binary and plain repository."""

import json, statistics, sys, tempfile
from pathlib import Path
import bench
from join import ratio, verdict
import random

with tempfile.TemporaryDirectory() as tmp:
    out = Path(tmp) / "control.json"
    if "--json" not in sys.argv:
        sys.argv.extend(["--json", str(out)])
    else:
        out = Path(sys.argv[sys.argv.index("--json") + 1]).absolute()
    bench.CONTROL = True
    bench.main()
    rows = json.loads(out.read_text())
    rng = random.Random(0)
    for row in rows:
        if row["state"] != "ok":
            print(row["name"], row["state"], row["error"])
    data = [ratio(r) for r in rows if r["state"] == "ok"]
    if not data:
        print("control: no valid operations")
        sys.exit(0)
    point = statistics.geometric_mean(map(statistics.median, data))
    interval, state = verdict(
        [
            statistics.geometric_mean(
                statistics.median(rng.choices(v, k=len(v))) for v in data
            )
            for _ in range(2000)
        ]
    )
    print(f"control {point:.3f} ({interval}) {state}")
    if state != "undecided" or not 0.95 <= point <= 1.05:
        if bench.TINY:
            print("noisy control (tiny smoke test, not a speed result)")
        else:
            sys.exit("noisy control")
