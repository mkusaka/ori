"""Run from the fori workspace. Unknown licence expressions fail closed."""

import json, re, subprocess, tomllib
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
    "BSL-1.0",
    "Unicode-3.0",  # The terms of MIT with the names of data files; the notice has to be kept.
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


# What is really built on the machines that fori is for. The lock file and `cargo metadata` also name optional crates that nothing uses.
TARGETS = ["aarch64-apple-darwin", "aarch64-unknown-linux-gnu", "x86_64-unknown-linux-gnu"]
licences = {}
for target in TARGETS:
    # The search workflow also ships a test build with static Perl matching.
    command = ["cargo", "tree", "--locked", "--workspace", "--features", "fori-commands/pcre2",
               "-e", "normal,build", "--target", target, "--prefix", "none", "-f", "{p}|{l}"]
    for line in subprocess.check_output(command, text=True).splitlines():
        if line:
            name, licence = line.removesuffix(" (*)").rsplit("|", 1)
            licences[name] = licence
metadata = json.loads(subprocess.check_output(["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"]))
errors = []
# Cargo metadata covers Rust dependencies, not the system archive. Keep this
# separate: it is not permission to add arbitrary LGPL crate dependencies.
config = tomllib.loads(Path('.cargo/config.toml').read_text())
gnu = config['target']['cfg(all(target_os = "linux", target_env = "gnu"))']
if config['build']['target'] != 'host-tuple' or '-Ctarget-feature=+crt-static' not in gnu['rustflags']:
    errors.append('unexpected GNU linking policy')
notice = Path('BUILD.md').read_text()
for term in ('glibc', 'LGPL-2.1-or-later', 'relink', 'GCC Runtime Library Exception'):
    if term not in notice:
        errors.append('missing static runtime notice: ' + term)
print('Linux GNU: static glibc (LGPL-2.1-or-later); see BUILD.md for relinking requirements')
for name, licence in licences.items():
    if not allowed(licence):
        errors.append(f"{name}: {licence}")
for p in metadata["packages"]:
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
print("Checked Rust sources and", len(licences), "packages")
