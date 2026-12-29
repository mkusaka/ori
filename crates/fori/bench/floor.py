"""Controls for startup.py. All binaries run in the same fixture on one runner."""

import json
import math
import os
import pwd
import re
import statistics
import subprocess as sp
from pathlib import Path

import bench


def controls(root):
    c = root / "empty.c"
    rust = root / "empty.rs"
    c.write_text("int main(void) { return 0; }\n")
    rust.write_text("#![forbid(unsafe_code)]\nfn main() {}\n")
    programs = {"empty-c": root / "empty-c", "empty-rust": root / "empty-rust"}
    sp.run(["cc", "-O2", c, "-o", programs["empty-c"]], check=True)
    sp.run(
        [
            os.getenv("RUSTC", "rustc"),
            "-O",
            "-Cpanic=abort",
            rust,
            "-o",
            programs["empty-rust"],
        ],
        check=True,
    )
    return programs


def describe(program, prefix):
    info = {"file_bytes": program.stat().st_size}
    for tool in (
        ["readelf -W -h -l -d -S -r", "size -A"]
        if bench.LINUX
        else [
            "otool -L",
            "otool -l",
            "size -m",
            "dyld_info -fixups",
            "codesign -dv --verbose=4",
        ]
    ):
        # -L and -l must not collide on a case-insensitive volume.
        label = (
            "libraries"
            if tool == "otool -L"
            else tool.replace(" ", "_").replace("=", "_")
        )
        path = prefix.with_suffix("." + label)
        try:
            p = sp.run([*tool.split(), program], stdout=sp.PIPE, stderr=sp.STDOUT)
        except FileNotFoundError:
            continue
        path.write_bytes(p.stdout)
        text = p.stdout.decode(errors="replace")
        if tool.startswith("readelf"):
            info.update(
                pie=bool(re.search(r"Type:\s+DYN", text)),
                interpreter="INTERP" in text,
                needed=re.findall(r"Shared library: \[(.*?)\]", text),
                relative=text.count("_RELATIVE "),
                packed_relative=".relr.dyn" in text,
                relro="GNU_RELRO" in text,
                now="BIND_NOW" in text or "Flags: NOW" in text,
            )
        if tool == "otool -L":
            info["needed"] = [
                line.strip().split(" (")[0] for line in text.splitlines()[1:]
            ]
        if tool == "otool -l":
            for command in ["LC_CODE_SIGNATURE", "LC_DYLD_CHAINED_FIXUPS"]:
                m = re.search(
                    r"cmd "
                    + command
                    + r"\s+cmdsize \d+\s+dataoff \d+\s+datasize (\d+)",
                    text,
                )
                if m:
                    info[command] = int(m[1])
        if tool == "dyld_info -fixups" and not p.returncode:
            info["data_fixups"] = sum("__DATA" in line for line in text.splitlines())
    return info


def resolver(root, static):
    # Default ls-remote does not ship an HTTP helper. Exercise libc resolution
    # separately with the same Rust target; do not contact a remote server.
    source = root / "resolve.rs"
    source.write_text(
        """#![forbid(unsafe_code)]
use std::net::ToSocketAddrs;
fn main() -> std::io::Result<()> {
    let local = ("localhost", 80).to_socket_addrs()?.any(|a| a.ip().is_loopback());
    std::process::exit(i32::from(!local));
}
"""
    )
    flags = ["-Ctarget-feature=+crt-static", "-Crelocation-model=pic"] if static else []
    exe = root / "resolver"
    sp.run(
        [os.getenv("RUSTC", "rustc"), "-O", "-Cpanic=abort", *flags, source, "-o", exe],
        check=True,
    )
    return sp.run([exe], timeout=10).returncode == 0


def semantics(programs):
    # Compare libc account expansion and locale-sensitive input with the
    # pinned Git. Success on /etc/passwd does not imply LDAP NSS works.
    user = pwd.getpwuid(os.getuid())
    expected = os.fsencode(user.pw_dir.rstrip("/") + "/probe\n")
    rows = {}
    for name, exe in programs.items():
        if name.startswith("empty-"):
            continue
        probe = sp.run(
            [
                exe,
                "-c",
                "core.hooksPath=~" + user.pw_name + "/probe",
                "rev-parse",
                "--git-path",
                "hooks",
            ],
            capture_output=True,
        )
        row = {
            "named_home": probe.returncode == 0 and probe.stdout == expected,
        }
        # A local passwd hit can avoid the dynamic NSS modules consulted
        # on a miss. Reject signals as well as false-positive expansions.
        missing = sp.run(
            [
                exe,
                "-c",
                "core.hooksPath=~fori-no-such-user/probe",
                "rev-parse",
                "--git-path",
                "hooks",
            ],
            capture_output=True,
        )
        row["unknown_account"] = missing.returncode == 128 and not missing.stdout
        if not row["unknown_account"]:
            print(f"{name}: missing account exit {missing.returncode}, expected 128")
        for lang in ["C", "C.UTF-8" if bench.LINUX else "en_US.UTF-8"]:
            probe = sp.run(
                [exe, "grep", "--no-index", "-F", "café", "--", "utf-fixture"],
                env={**os.environ, "LC_ALL": lang},
                capture_output=True,
            )
            row[lang] = (
                probe.returncode == 0 and probe.stdout == "utf-fixture:café\n".encode()
            )
        rows[name] = row
    return rows


def static_comparison(images, rows):
    for name, pie in [("fori", True), ("static", False)]:
        image = images[name]
        if image["interpreter"] or image["needed"] or image["pie"] != pie:
            raise RuntimeError(f"expected {name} to be static with PIE={pie}")
    group = (
        "head",
        "log-1",
        "show",
        "merge-base",
        "for-each-ref",
        "config-get",
        "status-clean",
    )
    if not all(name in rows for name in group):
        return None
    ratio = statistics.geometric_mean(
        rows[name]["fori"]["wall_ns"] / rows[name]["static"]["wall_ns"]
        for name in group
    )
    return {"pie_over_nonpie": ratio, "reaches_three_percent": ratio >= 1.03}


def version_deltas(rows, summarize):
    baseline = rows.get("version", {})
    for name, arms in rows.items():
        if name == "version":
            continue
        for side, arm in arms.items():
            if side not in baseline:
                continue
            base = baseline[side]
            current, previous = summarize(arm), summarize(base)
            yield [
                name,
                side,
                (
                    current[0] - previous[0]
                    if None not in (current[0], previous[0])
                    else "—"
                ),
                arm["minor_faults"] - base["minor_faults"],
                arm["major_faults"] - base["major_faults"],
                current[2] - previous[2],
                current[3] - previous[3],
                current[4] - previous[4],
            ]


def orders(sides, tiny):
    if tiny:
        yield sides
        return
    # Complete whole cycles: each image gets each slot and precedes every peer equally.
    for _ in range(math.ceil(20 / (2 * len(sides)))):
        for offset in range(len(sides)):
            order = sides[offset:] + sides[:offset]
            yield order
            yield order[::-1]


def comparison(arms):
    git, base, variant = (arms[key]['samples'] for key in ('git', 'fori', 'variant'))
    if not git or len(git) != len(base) or len(base) != len(variant):
        raise ValueError('incomplete startup rounds')
    for samples in (git, base, variant):
        for sample in samples:
            if not math.isfinite(sample['wall_ns']) or sample['wall_ns'] <= 0:
                raise ValueError('invalid startup duration')

    def ratio(a, b):
        return statistics.median(x['wall_ns'] / y['wall_ns'] for x, y in zip(a, b))

    def delta(key):
        return statistics.median(y[key] - x[key] for x, y in zip(base, variant))

    return dict(rounds=len(git), git_over_fori=ratio(git, base), git_over_variant=ratio(git, variant),
                fori_over_variant=ratio(base, variant), wall_us=delta('wall_ns') / 1000,
                cpu_us=delta('cpu_s') * 1e6, minor_faults=delta('minor_faults'), major_faults=delta('major_faults'))


def report_variant(rows, out):
    summary = {name: comparison(arms) for name, arms in rows.items()}
    (out / 'paired.json').write_text(json.dumps(summary, indent=2, allow_nan=False) + '\n')
    print('\n### Within-round medians (one runner, diagnostic only)\n')
    print('|Command|Rounds|Git/fori|Git/variant|fori/variant|Variant − fori µs|ΔCPU µs|Δminor|Δmajor|')
    print('|---|---:|---:|---:|---:|---:|---:|---:|---:|')
    for name, row in summary.items():
        print(f"|{name}|{row['rounds']}|{row['git_over_fori']:.3f}|{row['git_over_variant']:.3f}|"
              f"{row['fori_over_variant']:.3f}|{row['wall_us']:.1f}|{row['cpu_us']:.1f}|"
              f"{row['minor_faults']}|{row['major_faults']}|")


def measure(args, root, launcher, commands, probe, summarize):
    programs = {**controls(root), "git": bench.A, "fori": args.b}
    if args.static:
        programs["static"] = args.static
    if args.variant:
        programs["variant"] = args.variant
    images = {k: describe(v, args.out / k) for k, v in programs.items()}
    (args.out / "images.json").write_text(json.dumps(images, indent=2))
    if args.static:
        static_comparison(images, {})
    if bench.LINUX and args.variant:
        image = images["variant"]
        if image["interpreter"] or image["needed"] or not image["pie"]:
            raise RuntimeError("expected GNU variant to retain static PIE linkage")
        if os.getenv("LAYOUT") == "true" and not image["packed_relative"]:
            raise RuntimeError("layout variant has no packed relocations")
    data = Path(os.devnull)
    rows = {}
    print(
        "|command|image|µs|minor faults|major faults|peak KiB|Ir|alloc|calls|stat|read B|"
    )
    print("|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|")
    for name in args.ops:
        runs = {
            side: [path, *([] if side.startswith("empty-") else commands[name].split())]
            for side, path in programs.items()
            if name == "version" or not side.startswith("empty-")
        }
        ref = None
        arms = {}
        for side, cmd in runs.items():
            out = sp.run(cmd, capture_output=True, check=True)
            if side == "git":
                ref = out.stdout, out.stderr
            if ref is not None and (out.stdout, out.stderr) != ref:
                raise RuntimeError(f"{name}: {side} output differs")
            arms[side] = probe(cmd, args.out / f"{name}-{side}", root, False)
            arms[side]["samples"] = []
        for order in orders(list(runs), bench.TINY):
            for position, side in enumerate(order):
                sample = bench.measure(launcher, runs[side], data, 1, False, faults=True)
                sample['position'] = position
                arms[side]['samples'].append(sample)
        for side, arm in arms.items():
            for key in ("wall_ns", "minor_faults", "major_faults", "rss_bytes"):
                arm[key] = statistics.median(s[key] for s in arm["samples"])
            cols = [
                name,
                side,
                round(arm["wall_ns"] / 1000, 1),
                arm["minor_faults"],
                arm["major_faults"],
                round(arm["rss_bytes"] / 1024),
                *summarize(arm)[:5],
            ]
            print(
                "|" + "|".join("—" if v is None else str(v) for v in cols) + "|",
                flush=True,
            )
        rows[name] = arms
        (args.out / "floor.json").write_text(json.dumps(rows, indent=2))
    if args.variant:
        report_variant(rows, args.out)
    if "version" in rows:
        print("\n### Beyond version (same image)\n")
        print("|command|image|ΔIr|Δminor|Δmajor|Δcalls|Δstat|Δread B|")
        print("|---|---|---:|---:|---:|---:|---:|---:|")
        for row in version_deltas(rows, summarize):
            print("|" + "|".join(map(str, row)) + "|")
    Path("utf-fixture").write_text("café\n", encoding="utf-8")
    checks = semantics(programs)
    checks["rust_localhost"] = resolver(root, False)
    if args.static:
        checks["rust_static_localhost"] = resolver(root, True)
        comparison = static_comparison(images, rows)
        if comparison:
            print("\nStatic PIE / non-PIE, seven commands:", json.dumps(comparison))
            (args.out / "static.json").write_text(json.dumps(comparison, indent=2))
    print("\nLocal account and locale checks:", json.dumps(checks))
    (args.out / "checks.json").write_text(json.dumps(checks, indent=2))
    if not all(all(v.values()) if isinstance(v, dict) else v for v in checks.values()):
        raise RuntimeError("account, locale or localhost check failed; see checks.json")
