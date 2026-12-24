#!/usr/bin/env python3
"""Says which cases, fault runs and tests execute the "file" places of read-common.tsv in upstream's git.

usage: evidence.py <build of upstream> <directory with *.profdata>

The build is a copy of the C sources compiled with -fprofile-instr-generate -fcoverage-mapping. Each profile
is that of one case file of compat/diff ("NAME.profdata"), one scenario of compat/faults with an error of every
operation ("fault-NAME.profdata"), a part of the tests of the workspace ("test-NAME.profdata") or a script of
upstream's test suite ("suite-tNNNN.profdata"), run with that build.

The result is evidence-common.tsv: the key of the place, then for cases, faults and tests how many reach it and the
first ones, and a note, which this script keeps. A place that is reached is compared as far as what the harness
looks at shows it: result, files, and processes; for the order of the operations see compat/faults. A line that ran is
not a proof that each way through it did.
"""
import collections, subprocess, sys
from pathlib import Path

sys.dont_write_bytecode = True
import sites

PROGRAMS = """git git-remote-http git-http-backend git-http-fetch git-http-push git-imap-send git-sh-i18n--envsubst
    git-daemon git-shell scalar t/helper/test-tool""".split()
PREFIXES = {"fault-": 1, "test-": 2, "suite-": 2}
OUT = sites.HERE / "evidence-common.tsv"


def lines(build, profile):
    """The lines of each source file that ran."""
    first, *others = [str(build / p) for p in PROGRAMS if (build / p).exists()]
    text = subprocess.run(["xcrun", "llvm-cov", "export", "-format=lcov", "-instr-profile", profile, first,
                           *(x for p in others for x in ("-object", p))], stdout=subprocess.PIPE, text=True, check=True).stdout
    ran = collections.defaultdict(set)
    for line in text.splitlines():
        if line.startswith("SF:"):
            path = Path(line[3:]).resolve()
            name = str(path.relative_to(build)) if path.is_relative_to(build) else None
        elif line.startswith("DA:"):
            number, count = line[3:].split(",")[:2]
            if int(count):
                ran[name].add(int(number))
    return ran


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    build, profiles = (Path(a).resolve() for a in sys.argv[1:])
    rows = [line.split("\t") for line in (sites.HERE / "read-common.tsv").read_text().splitlines() if line[0] != "#"]
    keys = [tuple(row[:5]) for row in rows if row[2] == "file"]
    where = {(name, function, kind, text, str(n)): line for name in {k[0] for k in keys}
             for function, kind, text, n, line in sites.sites(build, name)}
    notes = {}
    if OUT.exists():
        for line in OUT.read_text().splitlines():
            *key, _, _, _, note = line.split("\t")
            notes[tuple(key)] = note
    reached = collections.defaultdict(lambda: ([], [], []))
    for profile in sorted(profiles.glob("*.profdata")):
        ran, name = lines(build, profile), profile.stem
        kind, name = next(((k, name[len(p):]) for p, k in PREFIXES.items() if name.startswith(p)), (0, name))
        for key in keys:
            if where[key] in ran[key[0]]:
                reached[key][kind].append(name)
    result = ["# file\tfunction\tkind\tC text\tnumber\tcases\tfaults\ttests\tnote"]
    for key in keys:
        found = [f"{len(names)}: {' '.join(names[:3])}" if names else "-" for names in reached[key]]
        result.append("\t".join([*key, *found, notes.get(key, "")]))
    OUT.write_text("".join(f"{line}\n" for line in result))
    none = [key for key in keys if not any(reached[key])]
    print(f"{len(keys)} places: " + ", ".join(f"{sum(bool(reached[k][i]) for k in keys)} in {what}" for i, what in enumerate(("cases", "faults", "tests"))),
          f"{len(none)} in none", sep=", ")
    for key in none:
        print(f"{key[0]}:{where[key]}", key[1], key[3], notes.get(key) or "WITHOUT A NOTE", sep="\t")


if __name__ == "__main__":
    main()
