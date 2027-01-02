"""Run from the fori workspace. Unknown licence expressions fail closed."""

import json, re, subprocess, tomllib
from collections import Counter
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
# Pin the multiset of writer calls, not permission to write anywhere in a file.
# A new caller of a typed effect needs no entry. Include storage and inline tests.
WRITERS = dict(line.split(' ', 1) for line in Path('ci/file-writers.txt').read_text().splitlines())
NON_CODE = re.compile(r'''//[^\n]*|/\*.*?\*/|'(?:\\.|[^'\\])'|\b(?:b|c)?r(#*)".*?"\1|"(?:\\.|[^"\\])*"''', re.S)
FS_OP = (r'create_dir(?:_all)?|remove_(?:dir(?:_all)?|file)|write|copy|rename|hard_link|symlink|'
         r'set_permissions|chown|lchown|mkdirat|unlinkat|renameat(?:_with)?|linkat|symlinkat|'
         r'fchmod(?:at)?|fchown(?:at)?|utimensat|ftruncate|fallocate|mknodat|fclonefileat|ioctl_ficlone')
# Also match imports, including grouped imports and aliases. Don't count
# stdout, sockets or arbitrary Write implementations as filesystem handles.
WRITER = re.compile(
    rf'\bfs\s*::\s*(?:{FS_OP})\b|\bfs\s*::\s*\{{[^}};]*\b(?:{FS_OP})\b|'
    r'\bfs\s*::\s*(?:\*|\{[^};]*\bself\s+as\b)|\bfs\s+as\s+\w+|'
    r'\bTempFile\s*::\s*with_suffix\b|'
    r'\b(?:File|TempFile|DirBuilder)\s*::\s*(?:create(?:_new)?|new)\b|'
    r'\b(?:OpenOptions|TempFile|File|DirBuilder|Lock|OFlags)\s+as\s+\w+|'
    r'\bLock\s*::\s*take(?:_index)?\b|\bOFlags\s*::\s*(?:CREATE|WRONLY|RDWR|TRUNC|APPEND|TMPFILE)\b|'
    r'\.\s*(?:move_parent|commit_new|commit_or_restore|commit_or_rollback|unlock|release_private|create_new|set_len|set_times|set_modified|set_permissions|write_at|write_all_at|persist(?:_new)?)\s*\(|'
    r'\.\s*(?:create|truncate|append|write)\s*\(\s*true\b|'
    r'\b(?:file|tmp|temp|lock|gitfile|\w+_lock)\s*\.\s*(?:file_mut\(\)\.)?write(?:_all|_vectored)?\s*\(|'
    r'\bwrite(?:ln)?!\(\s*(?:file|tmp|temp|lock|gitfile|\w+_lock)\b|'
    r'\b(?:lock|\w+_lock)\s*\.\s*commit\s*\(|\.\s*unlink\s*\(|'
    r'\b(?:renameat(?:_with)?|unlinkat|mkdirat|linkat|symlinkat|utimensat)\s*\(')
OPTIONS = re.compile(r'\.\s*(?:create|truncate|append|write)\s*\(')
HANDLE = re.compile(r'\b(\w+)\s*:\s*(?:&\s*(?:mut\s+)?)?(?:(?:std::)?fs::)?(?:File|TempFile|Lock)\b')


def file_writers(source):
    code = NON_CODE.sub(lambda m: ' ' * len(m[0]), source)
    hits = {m.start(): m for m in WRITER.finditer(code)}
    if re.search(r'\buse\b[^;]*\bfs\s*::[^;]*\bsymlink\b', code):
        for m in re.finditer(r'(?<![.:])\bsymlink\s*\(', code):
            hits[m.start()] = m
    if 'OpenOptions' in code or 'File::options' in code:
        for m in OPTIONS.finditer(code):
            hits.setdefault(m.start(), m)
    for name in set(HANDLE.findall(code)):
        for m in re.finditer(rf'\b{name}\s*\.\s*write(?:_all|_vectored|_fmt)?\s*\(|\bwrite(?:ln)?!\(\s*{name}\b', code):
            hits.setdefault(m.start(), m)
    calls = Counter()
    for hit in hits.values():
        call = re.sub(r'\s+', '', hit[0])
        if call.startswith('fs::{'):
            call = 'import:' + call[5:].split(',')[-1]
        calls[call.rsplit('(', 1)[0]] += 1
    return ' '.join(name if count == 1 else f'{name}*{count}' for name, count in sorted(calls.items()))


# A second call in a reviewed file must not inherit the first one's approval.
if file_writers('draft.release_private()?;') != '.release_private':
    errors.append('direct writer check missed a private draft release')
if file_writers('marker.commit_new()?;') != '.commit_new':
    errors.append('direct writer check missed an exclusive lock rename')
if file_writers('lock.close()?.unlock()?;') != '.unlock':
    errors.append('direct writer check missed a checked unlock')
if file_writers('list.commit_or_rollback(undo)?;') != '.commit_or_rollback':
    errors.append('direct writer check missed publication with rollback')
if file_writers('TempFile::with_suffix(dir, mode, ".diff")?;') != 'TempFile::with_suffix':
    errors.append('direct writer check missed a suffixed temporary')
if file_writers('fs::write(a, data)?; fs::write(b, data)?; lock.commit()?;') != 'fs::write*2 lock.commit':
    errors.append('direct writer check missed a repeated call or lock publication')

# The compiler forbids unsafe code; this finds an attribute or a macro that would get around it. The word may be in a string.
STRING = re.compile(r'r(#*)".*?"\1|"(?:\\.|[^"\\])*"', re.S)
for path in Path(".").rglob("*.rs"):
    if 'target' in path.parts:
        continue
    source = path.read_text()
    if re.search(r"\bunsafe\b", STRING.sub('""', source)):
        errors.append(str(path))
    if 'src' in path.parts or path.name == 'build.rs':
        expected = WRITERS.pop(path.as_posix(), '')
        actual = file_writers(source)
        if actual != expected:
            errors.append(f'{path}: direct file writers changed; use a typed effect in commands/src/effects/ '
                          f'or review ci/file-writers.txt\n  expected: {expected}\n  found: {actual}')
for path in WRITERS:
    errors.append(f'{path}: stale entry in ci/file-writers.txt')
if errors:
    raise SystemExit("\n".join(errors))
print("Checked Rust sources and", len(licences), "packages")
