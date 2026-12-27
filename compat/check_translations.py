#!/usr/bin/env python3
"""Compares which messages upstream translates with which ones ori translates.

usage: check_translations.py --source DIR [--po DIR]

--source is a checkout of upstream, --po a directory with translations (by
default po/ of the checkout). Every string of a message is reduced to a key: the
text with a placeholder for each conversion of C or argument of Rust, as
crates/gitcore/src/gettext.rs does it. The files belong together by
docs/porting-map.tsv. For every key of a file, what the C code does with it is
compared with what the Rust code does:

  wrong      translated by ori, but not by upstream. Only if a catalogue has the
             text, as it makes no difference otherwise.
  mixed      upstream has the text with and without a mark in one file, and ori
             only does one of them.
  end of line  translated by ori with a "\\n" at the end that the msgid of upstream does not
             have, or without one that it has, so that no translation is found.
  plural     a Q_() of upstream whose two strings are no trn!() here.
  script     a text that only one of both passes to gettext or eval_gettext: a shell script that is a
             program here (PORTED_SCRIPTS), or the functions of sh_i18n.rs. What the programs use of
             git-sh-setup.sh has to be there as well.
  outdated   a msgid that is, or should be, in gettext/outdated.rs.
  untranslated  translated by upstream, but not by ori, or not everywhere, although upstream
             never has the text without a mark in that file.
  table      only marked by N_(), so that it is translated where it is printed;
             that place has to be checked by hand.
  missing    marked by upstream, and in no Rust file; or the message of an
             error, a warning or advice that is not in the Rust files of that C
             file. The text is composed in another way, or a check of upstream
             is not ported.

compat/translations.tsv lists explained exceptions: class, C file, key, reason and
evidence, which is the case of compat/diff (or the test, by its path) that shows the
message with upstream and ori, or "read" if the reason only comes from reading the source.
Status 1 if there is one which is not listed there, except for "table", or an entry of the
list that no longer applies.
"""
import argparse
import collections
import re
import struct
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUTDATED = ROOT / "crates/gitcore/src/gettext/outdated.rs"
ARG = "\1"
STRING = r'"(?:[^"\\]|\\[\s\S])*"'
# "a" "b" PRIuMAX "c"
C_STRINGS = rf'(?:{STRING}|\bPRI\w+)(?:\s*(?:{STRING}|\bPRI\w+))*'
CONVERSION = re.compile(r"%%|%(?:\d+\$)?[-+ #0']*(?:\*(?:\d+\$)?|\d*)(?:\.(?:\*(?:\d+\$)?|\d*))?(?:[hljztqL]*[diouxXeEfFgGaAcsp]|<PRI\w+>)")
# Functions of C that take a message, and their macros here.
REPORT = r"die|error|warning|die_errno|error_errno|warning_errno|usagef?|advise|advise_if_enabled|die_message|die_message_errno"
RUST_REPORT = {"die", "report", "error", "warning", "die_errno", "error_errno", "warning_errno", "usagef", "advise", "advise_if_enabled",
               "die_message", "die_message_errno"}
# The second line has macros that are local to a module.
RUST_TRANSLATED = RUST_REPORT | {"tr", "trn", "Q_", "gettext", "_"} \
    | {"die_usage", "graph_report", "midx_report", "print_verbose"}
PORTED_SCRIPTS = ["git-merge-octopus.sh", "git-merge-one-file.sh", "git-merge-resolve.sh", "git-submodule.sh"]
ESCAPES = {"n": "\n", "t": "\t", "r": "\r", "a": "\a", "b": "\b", "f": "\f", "v": "\v", "0": "\0"}


def key_of_c(text):
    return CONVERSION.sub(lambda m: "%" if m[0] == "%%" else ARG, text)


def key_of_rust(text):
    return re.sub(r"\{\{|\}\}|\{[^{}]*\}", lambda m: m[0][0] if m[0] in ("{{", "}}") else ARG, text)


def unescape(text):
    def value(m):
        e = m[1]
        if e[0] == "\n":
            return ""
        if e[0] == "u":
            return chr(int(e[2:-1].replace("_", ""), 16))
        if e[0] == "x":
            return chr(int(e[1:], 16))
        if len(e) == 3 and e.isdigit():
            return chr(int(e, 8))
        return ESCAPES.get(e, e)
    return re.sub(r"\\(\n\s*|u\{[0-9a-fA-F_]+\}|x[0-9a-fA-F]{2}|[0-3][0-7]{2}|.)", value, text)


def c_value(strings):
    parts = re.findall(rf"{STRING}|PRI\w+", strings)
    # Like msgfmt.pl does it.
    kind = {"PRItime": "ju", "PRIu32": "u", "PRIx32": "x"}
    return "".join(unescape(p[1:-1]) if p[0] == '"' else kind.get(p, "j" + p[3]) for p in parts)


def blank(m):
    """Comments become spaces, so that positions stay the same; strings stay."""
    return m[0] if m[0][0] in "\"'br" else re.sub(r"[^\n]", " ", m[0])


def c_messages(path, key=key_of_c):
    """Keys that are translated, those of N_(), and those of strings without a mark."""
    text = path.read_text(errors="replace")
    text = re.sub(rf"{STRING}|'(?:[^'\\\n]|\\.)+'|/\*[\s\S]*?\*/|//[^\n]*", blank, text)
    marked, tables, plain = collections.Counter(), collections.Counter(), collections.Counter()
    for m in re.finditer(rf"\b(N?_)\(\s*({C_STRINGS})\s*\)", text):
        (tables if m[1] == "N_" else marked)[key(c_value(m[2]))] += 1
    for m in re.finditer(rf"\bQ_\(\s*({C_STRINGS})\s*,", text):
        marked[key(c_value(m[1]))] += 1
    # Those of both kinds of marks, with the second string of Q_(), are no strings without one.
    text = re.sub(rf"\b(?:N?_|Q_)\(\s*{C_STRINGS}(?:\s*,\s*{C_STRINGS})?", " ", text)
    text = re.sub(r"'(?:[^'\\\n]|\\.)+'", "' '", text)
    for m in re.finditer(C_STRINGS, text):
        plain[key(c_value(m[0]))] += 1
    return marked, tables, plain


def plurals(pattern, text, value):
    return {(value(m[1]), value(m[2])) for m in re.finditer(pattern, text)}


def c_plurals(path):
    text = re.sub(r"/\*[\s\S]*?\*/", " ", path.read_text(errors="replace"))
    return plurals(rf"\bQ_\(\s*({C_STRINGS})\s*,\s*({C_STRINGS})", text, lambda s: key_of_c(c_value(s)))


def rust_plurals(path):
    # The number comes first; it has no strings.
    return plurals(rf"\b(?:trn!|Q_)\([^\"]+?,\s*({STRING}),\s*({STRING})", path.read_text(), lambda s: key_of_rust(unescape(s[1:-1])))


def c_reports(path):
    """Keys of all strings in the format of a report, or of a text for `err`."""
    text = path.read_text(errors="replace")
    text = re.sub(rf"{STRING}|'(?:[^'\\\n]|\\.)+'|/\*[\s\S]*?\*/|//[^\n]*", blank, text)
    # A quote in a character is not the start of a string.
    text = re.sub(rf"{STRING}|'\\?\"'", lambda m: m[0] if m[0][0] == '"' else "' '", text)
    # The end of a call, or of its format.
    token = re.compile(rf"(?P<strings>{C_STRINGS})|[(),]")
    keys = set()
    for m in re.finditer(rf"\b(?:{REPORT}|usage_msg_optf?|(strbuf_add(?:f|str|_))\(&?\w*err\w*,)\(?", text):
        if not m[1] and m[0][-1] != "(":
            continue
        depth, at = 1, m.end()
        while depth and (part := token.search(text, at)):
            at = part.end()
            if part["strings"]:
                # The first argument of the two with a file or an advice before the format is no string.
                if '"' in part["strings"]:
                    keys.add(key_of_c(c_value(part["strings"])))
            elif part[0] == ",":
                if depth == 1 and not m[0].startswith("advise_if"):
                    break
            else:
                depth += 1 if part[0] == "(" else -1
    return keys


RUST_TOKEN = re.compile(rf"""(?P<string>\bb?r(?P<h>\#*)"[\s\S]*?"(?P=h)|\bb?{STRING}|{STRING})
    |'(?:[^'\\\n]|\\[^\n]+?)'|/\*[\s\S]*?\*/|//[^\n]*""", re.X)


def rust_messages(path):
    """(key, how, position) of all strings; how is "translated", "raw" or ""."""
    text = path.read_text()
    end = re.search(r"^#\[cfg\(test\)\]\s*mod ", text, re.M)
    text = text[:end.start()] if end else text
    plain = RUST_TOKEN.sub(lambda m: re.sub(r"[^\n]", " ", m[0]) if m[0].startswith("/") else m[0], text)
    # Every string of these is translated.
    lists = [m.span() for m in re.finditer(r"\bby_command!\([^)]*\)", plain)]
    out = []
    for m in RUST_TOKEN.finditer(plain):
        token = m["string"]
        if not token:
            continue
        body = token.removeprefix("b")
        value = body[2 + len(m["h"]):-1 - len(m["h"])] if m["h"] is not None else unescape(body[1:-1])
        # A second literal of trn!() does not count.
        before = plain[max(0, m.start() - 160):m.start()]
        call = re.search(r"\b(advise_if_enabled!|trn!|print_verbose!|Q_)\([^\"]+,\s*(raw\s+)?$|\b(\w+)!?\(\s*(raw\s+)?$", before)
        name = (call[1] or call[3]).rstrip("!") if call else ""
        how = ("raw" if call[2] or call[4] else "translated") if name in RUST_TRANSLATED else ""
        if any(start < m.start() < end for start, end in lists):
            how = "translated"
        # Bytes are no format, and gettext() takes one of C.
        key = key_of_c(value) if name == "gettext" else value if token[0] == "b" else key_of_rust(value)
        out.append((key, how, m.start()))
    return out


def rust_files(module):
    """The files of `gitcore::a::b`, with those of its submodules."""
    crate, *rest = module.split("::")
    base = ROOT / "crates" / crate / "src"
    if not rest or not base.is_dir():
        return []
    path = base.joinpath(*rest)
    return [p for p in [path.with_suffix(".rs"), *sorted(path.rglob("*.rs"))] if p.is_file()]


def catalogue_msgids(po):
    msgids = set()
    with tempfile.TemporaryDirectory() as tmp:
        for path in sorted(po.glob("*.po")):
            mo = Path(tmp) / "git.mo"
            subprocess.run(["perl", str(ROOT / "compat/msgfmt.pl"), str(path), str(mo)], check=True)
            data = mo.read_bytes()
            count, ids = struct.unpack_from("<2I", data, 8)
            for i in range(count):
                size, at = struct.unpack_from("<2I", data, ids + 8 * i)
                msgids.add(data[at:at + size].decode("utf-8", "replace").split("\0")[0])
    return msgids


def outdated(source, msgids):
    """The msgids that differ from those of the source only in the conversions:
    gettext.rs takes both for the same message."""
    now = collections.defaultdict(set)
    for path in [*source.glob("*.c"), *source.glob("*/*.c"), *source.glob("*/*/*.c")]:
        marked, tables, _ = c_messages(path, lambda text: text)
        for text in marked.keys() | tables.keys():
            now[key_of_c(text)].add(text)
    return sorted(t for t in msgids if ARG in key_of_c(t) and t not in now.get(key_of_c(t), {t}))


def scripts(source, rust):
    """The texts of shell scripts, with their variables."""
    def marked(name):
        text = re.sub(r"^\s*#.*", "", (source / name).read_text(), flags=re.M)
        return {re.sub(r'\\([$"\\`])', r"\1", m[1]) for m in re.finditer(rf'\b(?:eval_)?gettext(?:ln)?\s+"((?:[^"\\]|\\.)*)"', text)}

    here = collections.defaultdict(list)
    for file in rust:
        text = file.read_text().split("#[cfg(test)]")[0]
        for m in re.finditer(rf"\b(?:sh_gettext|eval_gettext)\(\s*({STRING})", text):
            here[unescape(m[1][1:-1])].append((file, m.start()))
    for name in PORTED_SCRIPTS:
        for text in sorted(marked(name) - here.keys()):
            yield "script", name, text, []
    everywhere = set().union(*(marked(path.name) for path in source.glob("git-*.sh")))
    for text in sorted(here.keys() - everywhere):
        yield "script", "", text, here[text]


def compare(source, po):
    msgids = catalogue_msgids(po)
    if not msgids:
        sys.exit(f"no translations in {po}")
    known = {key_of_c(text) for text in msgids}
    compared = 0
    modules = collections.defaultdict(list)
    for line in (ROOT / "docs/porting-map.tsv").read_text().splitlines()[1:]:
        c, module, *_ = line.split("\t")
        for name in re.findall(r"\w+(?:::\w+)+", module):
            modules[c] += [f for f in rust_files(name) if f not in modules[c]]
    rust = {p: rust_messages(p) for p in sorted((ROOT / "crates").glob("*/src/**/*.rs"))}
    everywhere = collections.defaultdict(lambda: collections.defaultdict(list))
    for file, messages in rust.items():
        for key, how, at in messages:
            everywhere[key][how].append((file, at))
    stripped = {key.rstrip("\n") for key in everywhere}

    # Of all files, as a message can be in the one of a function that upstream calls.
    msgids_now = {key for path in [*source.glob("*.[ch]"), *source.glob("*/*.[ch]"), *source.glob("*/*/*.c")]
                  for keys in c_messages(path)[:2] for key in keys}
    counted = {pair for file in rust for pair in rust_plurals(file)}
    second = {many for _, many in counted}

    for c, files in sorted(modules.items()):
        path = source / c
        if not c.endswith((".c", ".h")) or not path.is_file() or not files:
            continue
        compared += 1
        marked, tables, plain = c_messages(path)
        places = collections.defaultdict(lambda: collections.defaultdict(list))
        for file in files:
            for key, how, at in rust[file]:
                places[key][how].append((file, at))
        for key in sorted(marked.keys() | tables.keys() | plain.keys()):
            # Like gettext.rs: a message of nothing but arguments has no language.
            if not re.search("[A-Za-z]", key):
                continue
            here = places.get(key, {})
            translated, raw = here.get("translated", []), here.get("raw", [])
            if marked[key]:
                # printf_ln() of C adds the end of the line.
                line = places.get(key + "\n", {}).get("", []) + places.get(key + "\n\n", {}).get("", [])
                if not here and not line:
                    # In another file, or written without the end of the line.
                    other = everywhere.get(key, {})
                    if not other.get("translated"):
                        line = other.get("", []) + other.get("raw", [])
                    if not other and key.endswith("\n"):
                        line = [place for how in places.get(key[:-1], {}).values() for place in how]
                if line and not here:
                    yield "untranslated", c, key, line
                raw = raw + [place for place in here.get("", []) if plain[key]]
                if plain[key] and key in known and here and not (translated and raw):
                    yield "mixed", c, key, translated + raw
                elif here and not translated:
                    yield "untranslated", c, key, raw + here.get("", [])
                elif translated and not (plain[key] or plain[key + "\n"] or tables[key]):
                    bare = [place for k in (key, key + "\n") for place in places.get(k, {}).get("", [])]
                    if bare and key not in second:
                        yield "untranslated", c, key, bare
            if (marked[key] or tables[key]) and not here and key.rstrip("\n") not in stripped:
                yield "missing", c, key, []
            elif tables[key]:
                yield "table", c, key, []
            elif not marked[key] and translated and key in known:
                yield "wrong", c, key, translated
        for key, hows in sorted(places.items()):
            other = key[:-1] if key.endswith("\n") else key + "\n"
            if hows.get("translated") and key not in msgids_now and other in marked:
                yield "end of line", c, key, hows["translated"]
        for one, many in sorted(c_plurals(path) - counted):
            if one in everywhere:
                yield "plural", c, one, [place for how in everywhere[one].values() for place in how]
        here = {key.rstrip("\n") for key in places}
        for key in sorted(c_reports(path)):
            if re.search("[A-Za-z]", key) and key.rstrip("\n") not in here:
                other = [place for end in ("", "\n") for how in everywhere.get(key + end, {}).values() for place in how]
                if other or not marked[key]:
                    yield "missing", c, key, other
    if not compared:
        sys.exit(f"no source of upstream in {source}")
    yield from scripts(source, rust)
    listed = [unescape(m[1:-1]) for m in re.findall(rf"(?<=b){STRING}", OUTDATED.read_text())]
    for text in sorted(set(outdated(source, msgids)) ^ set(listed)):
        yield "outdated", "", text, [(OUTDATED, 0)]


def show(key):
    return key.replace("\\", "\\\\").replace("\n", "\\n").replace("\t", "\\t").replace(ARG, "{}")


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--source", required=True, type=Path)
    ap.add_argument("--po", type=Path)
    a = ap.parse_args()

    listed = {}
    for line in (ROOT / "compat/translations.tsv").read_text().splitlines():
        if line and not line.startswith("#"):
            kind, c, key, _, evidence = line.split("\t")
            listed[kind, c, key] = evidence
            if evidence != "read" and not any((ROOT / d / evidence).is_file() for d in (".", "compat/diff/cases")):
                sys.exit(f"no case {evidence}")
    count, explained, failed, seen = collections.Counter(), collections.Counter(), False, set()
    for kind, c, key, places in compare(a.source, a.po or a.source / "po"):
        entry = kind, c, show(key)
        count[kind] += 1
        if entry in listed:
            seen.add(entry)
            explained[kind] += 1
            continue
        failed |= kind != "table"
        if kind != "table":
            where = " ".join(f"{p.relative_to(ROOT)}:{p.read_text().count(chr(10), 0, at) + 1}" for p, at in places)
            print(*entry, where, sep="\t")
    for entry in sorted(listed.keys() - seen):
        failed = True
        print("no longer applies", *entry, sep="\t")
    for kind in ("wrong", "mixed", "end of line", "plural", "script", "outdated", "untranslated", "table", "missing"):
        print(f"{kind}: {count[kind]}, explained {explained[kind]}", file=sys.stderr)
    read = sum(evidence == "read" for evidence in listed.values())
    print(f"explained by a run: {len(listed) - read}, by reading only: {read}", file=sys.stderr)
    return int(failed)


if __name__ == "__main__":
    sys.exit(main())
