#!/usr/bin/env python3
"""Lists the places of the C sources that somebody has to compare with the Rust code.

usage: sites.py <C sources> [--update] [--show [--file GLOB] [--status STATUS] [--kind KIND]]

The kinds:

  error   die, error, warning, BUG, usage and exit, and "return" of a negative value
  start   starts of processes and threads of the same role, their ends, and hooks
  file    fsync, rename, unlink, link, mkdir, locks and temporary files

read-packs.tsv and read-common.tsv say what came out for each place: the C file, function,
kind, text and a counter for equal texts in a function, which are the key; then the status
and a note. The status is "unread", "same", "fixed" (it was different), "differs" (with the
reason, see also docs/known-differences.md) or "n/a" (not on this platform, unreachable).
--update adds the places that are missing as "unread" and fails for those that are
no longer there; without options, the script counts.
"""
import argparse, collections, fnmatch, re, sys
from pathlib import Path

sys.dont_write_bytecode = True
from audit import CFile, HERE, ROOT

# Files whose "error" places are read; "start" and "file" places are of interest everywhere.
PACKS = """refs.c refs/* reftable/* object-file.c odb.c odb/* loose.c packfile.c pack-*.c midx*.c commit-graph.c
    csum-file.c tmp-objdir.c server-info.c builtin/pack-objects.c builtin/index-pack.c builtin/unpack-objects.c
    builtin/repack.c repack*.c builtin/gc.c builtin/prune*.c prune-packed.c builtin/multi-pack-index.c
    builtin/commit-graph.c builtin/refs.c builtin/pack-refs.c builtin/update-ref.c""".split()
COMMON = """config.c parse-options*.c setup.c environment.c path.c run-command.c hook.c tempfile.c lockfile.c strbuf.c
    wrapper.c write-or-die.c copy.c read-cache.c split-index.c revision.c unpack-trees.c entry.c merge-ort*.c
    transport*.c connect.c pkt-line.c sideband.c""".split()

KINDS = {
    "error": re.compile(r"(die|error|warning|usage)(_\w+)?|usagef|BUG|bug|_?exit|opterror|optbug"),
    "start": re.compile(r"(run|start|finish|capture|pipe)_command\w*|run_(processes_parallel|hooks\w*)|(start|finish)_async"
                        r"|execv\w*|fork|waitpid|system|popen|daemonize|run_auto_maintenance|run_\w*_hook"),
    "file": re.compile(r"fsync\w*|\w*_fsync|git_fsync|rename|unlink\w*|rmdir|link|symlink|mkdir|ftruncate|(hold|commit|rollback|close|reopen|repo_hold)_lock_?file\w*"
                       r"|(create|delete|rename|close_\w+|reopen|register|x?mks\w*|mks)_tempfile\w*|mkstemps?\w*|finalize_object_file\w*"
                       r"|adjust_shared_perm|safe_create_\w+|remove_dir_recurs\w*|raceproof_create_file|write_locked_index|repo_hold_locked_index"
                       r"|copy_file\w*|rename_index_lock\w*|write_file\w*|flush_\w*fsync\w*|remove_path"),
}


def functions(path):
    """(line of the opening brace, name) of each function definition."""
    lines, out = path.read_text(errors="replace").split("\n"), []
    for i, line in enumerate(lines):
        if not line.startswith("{"):
            continue
        j = i - 1
        while j > 0 and lines[j - 1].strip() and not lines[j - 1].rstrip().endswith((";", "}", "*/")) and lines[j - 1][0] != "#":
            j -= 1
        if m := re.search(r"(\w+)\s*\(", " ".join(lines[j:i])):
            out.append((i + 1, m[1]))
    return out


def join(tokens):
    out = ""
    for kind, s, _ in tokens:
        s = '"' + s.replace("\\", "\\\\").replace("\n", "\\n").replace("\t", "\\t") + '"' if kind == "str" else repr(s) if kind == "chr" else s
        out += (" " if out and re.match(r"\w", s) and re.search(r"[\w,]$", out) else "") + s
    return out


def sites(root, name):
    """(function, kind, text, counter, line) in the order of the source."""
    path = root / name
    file, starts = CFile(path, name), functions(path)
    source = path.read_text(errors="replace").split("\n")
    count = collections.Counter()

    def function(line):
        return next((n for l, n in reversed(starts) if l <= line), "-")

    found = []
    for callee, args, line, block in file.calls():
        kind = next((k for k, r in KINDS.items() if r.fullmatch(callee)), None)
        fn = function(line)
        # What starts in the first column is a declaration.
        if kind and fn != "-" and source[line - 1][:1].isspace():
            found.append((line, fn, kind, f"{callee}({', '.join(join(a) for a in args)})"))
    t = file.tokens
    for i in range(len(t) - 2):
        if t[i][1] == "return" and t[i + 1][1] == "-" and t[i + 2][0] in ("num", "id"):
            found.append((t[i][2], function(t[i][2]), "error", f"return -{t[i + 2][1]}"))
    for line, fn, kind, text in sorted(found, key=lambda f: f[0]):
        count[fn, kind, text] += 1
        yield fn, kind, text, count[fn, kind, text], line


def among(name, globs):
    return any(fnmatch.fnmatchcase(name, g) for g in globs)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("sources", type=Path)
    ap.add_argument("--update", action="store_true")
    ap.add_argument("--show", action="store_true")
    ap.add_argument("--file", default="*")
    ap.add_argument("--status", default="*")
    ap.add_argument("--kind", default="*")
    a = ap.parse_args()

    names = [l.split("\t")[0] for l in (ROOT / "docs/porting-map.tsv").read_text().splitlines() if l and l[0] != "#"]
    names = sorted({n for n in names if n.endswith(".c") and not n.startswith("t/") and (a.sources / n).is_file()})
    failed, total = False, collections.defaultdict(collections.Counter)
    for owner, mine in (("packs", lambda n: among(n, PACKS)), ("common", lambda n: not among(n, PACKS))):
        table = HERE / f"read-{owner}.tsv"
        known = {}
        for line in table.read_text().splitlines() if table.exists() else ():
            if line and line[0] != "#":
                *key, status, note = line.split("\t")
                known[tuple(key)] = (status, note)
        out = []
        for name in filter(mine, names):
            for fn, kind, text, n, line in sites(a.sources, name):
                if kind == "error" and not among(name, PACKS + COMMON):
                    continue
                key = (name, fn, kind, text, str(n))
                failed |= key not in known and not a.update
                status, note = known.pop(key, ("unread", ""))
                out.append("\t".join((*key, status, note)))
                total[owner, kind][status] += 1
                if a.show and all(map(fnmatch.fnmatchcase, (name, status, kind), (a.file, a.status, a.kind))):
                    print(f"{name}:{line}\t{fn}\t{kind}\t{text}\t{n}\t{status}\t{note}")
        for key, (status, _) in known.items():
            print("not in the sources:", *key, status)
            failed = True
        if a.update:
            table.write_text("# file\tfunction\tkind\tC text\tnumber\tstatus\tnote\n" + "\n".join(out) + "\n")
    for (owner, kind), count in sorted(total.items()):
        print(f"{owner:7} {kind:6} {sum(count.values()):6}", *(f"{s} {n}" for s, n in sorted(count.items())))
    sys.exit(failed)


if __name__ == "__main__":
    main()
