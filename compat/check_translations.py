#!/usr/bin/env python3
"""Compares which messages upstream translates with which ones ori translates.

usage: check_translations.py --source DIR [--po DIR] [-v]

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
  untranslated  translated by upstream, but not by ori.
  table      only marked by N_(), so that it is translated where it is printed;
             that place has to be checked by hand.
  missing    marked by upstream, and in no Rust file. The text is composed in
             another way, or the code is not ported.

compat/translations.tsv lists explained exceptions: class, C file, key, reason.
Status 1 if there is a "wrong" or "mixed" one which is not listed there, or an
entry of the list that no longer applies.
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
ARG = "\1"
STRING = r'"(?:[^"\\]|\\[\s\S])*"'
# "a" "b" PRIuMAX "c"
C_STRINGS = rf'(?:{STRING}|\bPRI\w+)(?:\s*(?:{STRING}|\bPRI\w+))*'
CONVERSION = re.compile(r"%%|%(?:\d+\$)?[-+ #0']*(?:\*(?:\d+\$)?|\d*)(?:\.(?:\*(?:\d+\$)?|\d*))?(?:[hljztqL]*[diouxXeEfFgGaAcsp]|<PRI\w+>)")
# Functions of C that take a message, and their macros here.
REPORT = r"die|error|warning|die_errno|error_errno|warning_errno|usagef?|advise|advise_if_enabled|die_message|die_message_errno"
RUST_REPORT = {"die", "error", "warning", "die_errno", "error_errno", "warning_errno", "usagef", "advise", "advise_if_enabled"}
RUST_TRANSLATED = RUST_REPORT | {"tr", "trn", "gettext"}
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
    return "".join(unescape(p[1:-1]) if p[0] == '"' else "d" for p in parts)


def blank(m):
    """Comments become spaces, so that positions stay the same; strings stay."""
    return m[0] if m[0][0] in "\"'br" else re.sub(r"[^\n]", " ", m[0])


def c_messages(path):
    """Keys that are translated, those of N_(), and those of reports without a mark."""
    text = path.read_text(errors="replace")
    text = re.sub(rf"{STRING}|'(?:[^'\\\n]|\\.)+'|/\*[\s\S]*?\*/|//[^\n]*", blank, text)
    marked, tables, plain = collections.Counter(), collections.Counter(), collections.Counter()
    for m in re.finditer(rf"\b(N?_)\(\s*({C_STRINGS})\s*\)", text):
        (tables if m[1] == "N_" else marked)[key_of_c(c_value(m[2]))] += 1
    for m in re.finditer(rf"\bQ_\(\s*({C_STRINGS})\s*,", text):
        marked[key_of_c(c_value(m[1]))] += 1
    for m in re.finditer(rf"\b(?:{REPORT})\(\s*(?:[A-Z_]+,\s*)?({C_STRINGS})\s*[,)]", text):
        plain[key_of_c(c_value(m[1]))] += 1
    return marked, tables, plain


RUST_TOKEN = re.compile(rf"""(?P<string>\bb?r(?P<h>\#*)"[\s\S]*?"(?P=h)|\bb?{STRING}|{STRING})
    |'(?:[^'\\\n]|\\[^\n]+?)'|/\*[\s\S]*?\*/|//[^\n]*""", re.X)


def rust_messages(path):
    """(key, how, position) of all strings; how is "translated", "raw" or ""."""
    text = path.read_text()
    end = re.search(r"^#\[cfg\(test\)\]\s*mod ", text, re.M)
    text = text[:end.start()] if end else text
    plain = RUST_TOKEN.sub(lambda m: re.sub(r"[^\n]", " ", m[0]) if m[0].startswith("/") else m[0], text)
    out = []
    for m in RUST_TOKEN.finditer(plain):
        token = m["string"]
        if not token:
            continue
        body = token.removeprefix("b")
        value = body[2 + len(m["h"]):-1 - len(m["h"])] if m["h"] is not None else unescape(body[1:-1])
        # A second literal of trn!() does not count; nor does the kind of advice.
        before = plain[max(0, m.start() - 160):m.start()]
        call = re.search(r"\b(\w+)!?\(\s*(?:(?<=enabled!\()[\w:]+,\s*|(?<=trn!\()[^\"]+,\s*)?(raw\s+)?$", before)
        name = call[1] if call else ""
        how = ("raw" if call[2] else "translated") if name in RUST_TRANSLATED else ""
        # Text without arguments is no format.
        key = value if token[0] == "b" or name == "gettext" else key_of_rust(value)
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


def catalogue_keys(po):
    keys = set()
    with tempfile.TemporaryDirectory() as tmp:
        for path in sorted(po.glob("*.po")):
            mo = Path(tmp) / "git.mo"
            subprocess.run(["perl", str(ROOT / "compat/msgfmt.pl"), str(path), str(mo)], check=True)
            data = mo.read_bytes()
            count, ids = struct.unpack_from("<2I", data, 8)
            for i in range(count):
                size, at = struct.unpack_from("<2I", data, ids + 8 * i)
                keys.add(key_of_c(data[at:at + size].decode("utf-8", "replace").split("\0")[0]))
    return keys


def compare(source, po):
    known = catalogue_keys(po)
    if not known:
        sys.exit(f"no translations in {po}")
    compared = 0
    modules = collections.defaultdict(list)
    for line in (ROOT / "docs/porting-map.tsv").read_text().splitlines()[1:]:
        c, module, *_ = line.split("\t")
        for name in re.findall(r"\w+(?:::\w+)+", module):
            modules[c] += [f for f in rust_files(name) if f not in modules[c]]
    rust = {p: rust_messages(p) for p in sorted((ROOT / "crates").glob("*/src/**/*.rs"))}
    everywhere = {key for messages in rust.values() for key, _, _ in messages}
    everywhere |= {key.rstrip("\n") for key in everywhere}

    for c, files in sorted(modules.items()):
        path = source / c
        if not c.endswith(".c") or not path.is_file() or not files:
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
                if plain[key] and key in known and here and not (translated and raw):
                    yield "mixed", c, key, translated + raw
                elif here and not translated:
                    yield "untranslated", c, key, raw + here.get("", [])
            if (marked[key] or tables[key]) and not here and key.rstrip("\n") not in everywhere:
                yield "missing", c, key, []
            elif tables[key]:
                yield "table", c, key, []
            elif not marked[key] and translated and key in known:
                yield "wrong", c, key, translated
    if not compared:
        sys.exit(f"no source of upstream in {source}")


def show(key):
    return key.replace("\\", "\\\\").replace("\n", "\\n").replace("\t", "\\t").replace(ARG, "{}")


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--source", required=True, type=Path)
    ap.add_argument("--po", type=Path)
    ap.add_argument("-v", action="store_true", help='also list what is "untranslated" and "missing"')
    a = ap.parse_args()

    listed = {}
    for line in (ROOT / "compat/translations.tsv").read_text().splitlines():
        if line and not line.startswith("#"):
            kind, c, key, reason = line.split("\t")
            listed[kind, c, key] = reason
    count, explained, failed, seen = collections.Counter(), collections.Counter(), False, set()
    for kind, c, key, places in compare(a.source, a.po or a.source / "po"):
        entry = kind, c, show(key)
        count[kind] += 1
        if entry in listed:
            seen.add(entry)
            explained[kind] += 1
            continue
        serious = kind in ("wrong", "mixed")
        failed |= serious
        if serious or a.v and kind != "table":
            where = " ".join(f"{p.relative_to(ROOT)}:{p.read_text().count(chr(10), 0, at) + 1}" for p, at in places)
            print(*entry, where, sep="\t")
    for entry in sorted(listed.keys() - seen):
        failed = True
        print("no longer applies", *entry, sep="\t")
    for kind in ("wrong", "mixed", "untranslated", "table", "missing"):
        print(f"{kind}: {count[kind]}, explained {explained[kind]}", file=sys.stderr)
    return int(failed)


if __name__ == "__main__":
    sys.exit(main())
