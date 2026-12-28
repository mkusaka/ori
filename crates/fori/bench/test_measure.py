"""Fast checks for harness logic, without a runner or release builds."""

import contextlib
import copy
import io
import json
import os
from pathlib import Path
import subprocess as sp
import sys
import tempfile
import unittest
import bench
import count


class Measurement(unittest.TestCase):
    def test_peak(self):
        with tempfile.TemporaryDirectory() as tmp:
            exe = bench.launcher(Path(tmp))

            def rss(command):
                return bench.measure(exe, command, Path(os.devnull), 1, False)[
                    "rss_bytes"
                ]

            small = rss(["/usr/bin/true"])
            large = rss(
                [sys.executable, "-c", 'x=bytearray(64<<20); x[::4096]=b"x"*16384']
            )
            print("peak bytes:", small, large)
            self.assertGreater(large - small, 48 << 20)

    def test_diagnostics(self):
        rows = []
        for state, exit_code in [("invalid", 0), ("not supported", 3)]:
            row = dict(group="Looking", name=state, reference="plain", cold=False)
            commands = [
                ["/usr/bin/printf", "aX"],
                [
                    "/bin/sh",
                    "-c",
                    f'printf aY; echo "not supported by fori yet: x | y" >&2; exit {exit_code}',
                ],
            ]
            bench.run(row, commands, Path(os.devnull), [lambda: None] * 2, None)
            self.assertEqual(row["state"], state)
            self.assertEqual(row["statuses"], [0, exit_code])
            rows.append(row)
        with tempfile.TemporaryDirectory() as tmp:
            samples = Path(tmp) / "samples.json"
            samples.write_text(json.dumps(rows))
            table = sp.check_output(
                [sys.executable, bench.HERE / "join.py", samples], text=True
            )
            print(table)
            for part in [
                "1 job",
                "invalid",
                "not supported",
                "exit 0/3",
                "stdout byte 1",
                "b'X' vs b'Y'",
                "x &#124; y",
            ]:
                self.assertIn(part, table)

    def test_trace(self):
        data = count.trace(
            [
                '42 read(3, ""..., 120) = 50',
                "42 pread64(3, <unfinished ...>",
                "43 close(4) = 0",
                '42 <... pread64 resumed>"", 50, 0) = 25',
                '42 read(4, "", 80) = -1 EBADF',
            ]
        )
        self.assertEqual(
            data, dict(bytes_read=75, syscalls=dict(read=2, pread64=1, close=1))
        )

    def test_limit(self):
        limits = json.loads((bench.HERE / "limits.json").read_text())
        row = dict(
            instructions=100, allocations=100, bytes_read=100, syscalls=dict(open=100)
        )
        old = dict(limits="same", platform="test", rows={"small/head": dict(fori=row)})
        for key in limits["metrics"]:
            new = copy.deepcopy(old)
            values = new["rows"]["small/head"]["fori"]
            if key == "syscalls":
                values, key = values[key], "open"
            with contextlib.redirect_stdout(io.StringIO()):
                values[key] = 105
                count.report(new, old, limits)
                values[key] = 106
                with self.assertRaises(SystemExit):
                    count.report(new, old, limits)
                new["limits"] = "changed"
                count.report(new, old, limits)


def repeat(first, second):
    a, b = [json.loads(Path(path).read_text())["rows"] for path in (first, second)]
    if not a or a.keys() != b.keys():
        raise SystemExit("workloads differ or empty")
    print("### Instructions on two identical tiny runs\n")
    print("|operation|binary|first|second|change|\n|---|---|---:|---:|---:|")
    worst = 0
    for name in a:
        for side in ("git", "fori"):
            x, y = [rows[name][side]["instructions"] for rows in (a, b)]
            change = 100 * (y - x) / x
            print(f"|{name}|{side}|{x}|{y}|{change:+.3f}%|")
            worst = max(worst, abs(change))
    if worst >= 1:
        raise SystemExit(f"largest instruction change: {worst:.3f}%")


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1].endswith(".json"):
        repeat(*sys.argv[1:])
    else:
        unittest.main()
