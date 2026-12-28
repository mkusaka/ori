"""Run from the fori workspace. Unknown licence expressions fail closed."""

import json, re, subprocess
from pathlib import Path

ALLOWED = {
    "MIT",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "ISC",
    "Zlib",
    "GPL-2.0-only",
    "GPL-2.0-or-later",
    "Unlicense",
    "CC0-1.0",
}


def allowed(expr):
    # "MIT/Apache-2.0" is how cargo wrote OR before it had expressions.
    parts = re.split(r"\s+(OR|AND)\s+|([()])", (expr or "").replace("/", " OR "))
    tokens = iter(t.strip() for t in parts if t and t.strip())

    def parse():
        options = [True]
        op = False
        for token in tokens:
            if op:
                if token == ")":
                    return any(options), True
                if token == "OR":
                    options.append(True)
                elif token != "AND":
                    raise ValueError
            else:
                if token == "(":
                    value, closed = parse()
                    if not closed:
                        raise ValueError
                elif token in ("AND", "OR", ")"):
                    raise ValueError
                else:
                    value = token in ALLOWED
                options[-1] &= value
            op = not op
        if not op:
            raise ValueError
        return any(options), False

    try:
        return parse() == (True, False)
    except ValueError:
        return False


# What is really built on the machines that fori is for; the lock file also names crates for others.
TARGETS = ["aarch64-apple-darwin", "aarch64-unknown-linux-gnu", "x86_64-unknown-linux-gnu"]
packages = {}
for target in TARGETS:
    command = ["cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", target]
    metadata = json.loads(subprocess.check_output(command))
    packages.update((p["id"], p) for p in metadata["packages"])
errors = []
for p in packages.values():
    if p["id"] not in metadata["workspace_members"]:
        if not allowed(p["license"]):
            errors.append(f"{p['name']}: {p['license']}")
        continue
    for target in p["targets"]:
        path = Path(target["src_path"])
        if not re.search(r"^#!\[forbid\(unsafe_code\)\]$", path.read_text(), re.M):
            errors.append(str(path))
# The compiler forbids unsafe code; this finds an attribute or a macro that would get around it. The word may be in a string.
STRING = re.compile(r'r(#*)".*?"\1|"(?:\\.|[^"\\])*"', re.S)
for path in Path(".").rglob("*.rs"):
    if "target" not in path.parts and re.search(r"\bunsafe\b", STRING.sub('""', path.read_text())):
        errors.append(str(path))
if errors:
    raise SystemExit("\n".join(errors))
print("Checked Rust sources and", len(packages), "packages")
