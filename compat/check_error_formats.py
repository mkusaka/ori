#!/usr/bin/env python3
"""Compares the formats of errors that trace2 records with upstream's.

usage: check_error_formats.py --source DIR [--write] [-v]

An event "error" of trace2 has the format of the C function, "%d" and all, so
that messages can be aggregated. The macros here only have the text around the
arguments. crates/gitmacros/src/formats.rs has the formats that are not
"%s" for every argument; this computes them for all places that report
something, from the C file that docs/porting-map.tsv names for the module, or
from any other. --write brings the file up to date.

  stale      a format is missing in formats.rs or should not be there.
  ambiguous  the C file has several formats with this text: call
             set_c_format() before the report.
  unknown    upstream has no such text. compat/error_formats.tsv lists those
             that are expected: file, text, reason. BUG() is not checked.
  unused     a line of that file that is not needed.

Status 1 if there is any.
"""
import argparse
import collections
import re
import sys
from pathlib import Path

sys.dont_write_bytecode = True
from check_translations import ARG, C_STRINGS, ROOT, RUST_TOKEN, STRING, blank, key_of_c, key_of_rust, rust_files, unescape

FORMATS = ROOT / "crates/gitmacros/src/formats.rs"
EXPECTED = ROOT / "compat/error_formats.tsv"
REPORT = r"die_usage|report|die|error|warning|die_errno|error_errno|warning_errno|die_message|die_message_errno|BUG|bug"
HEADER = """//! The C formats of messages, which trace2 records, where they are not "%s" for
//! every argument. Written by `compat/check_error_formats.py`.

"""


def c_format(strings, macros):
    """With "j" for the largest types and "ll" for those of 64 bits, see formats()."""
    out = ""
    for part in re.findall(rf"{STRING}|\w+", strings):
        if part[0] == '"':
            out += unescape(part[1:-1])
        elif part == "PRItime":
            out += "ju"
        elif part.startswith("PRI"):
            kind, size = part[3], part[4:]
            out += {"MAX": "j", "64": "ll", "32": ""}[size] + kind
        else:
            out += macros[part]
    return out


def c_formats(path, macros):
    """The formats of reports, and all strings."""
    text = path.read_text(errors="replace")
    text = re.sub(rf"{STRING}|'(?:[^'\\\n]|\\.)+'|/\*[\s\S]*?\*/|//[^\n]*", blank, text)
    # A quote in a character is not the start of a string.
    text = re.sub(rf"{STRING}|'\\?\"'", lambda m: m[0] if m[0][0] == '"' else "' '", text)
    names = "|".join(macros)
    strings = rf"(?:{STRING}|\bPRI\w+|\b(?:{names})\b)(?:\s*(?:{STRING}|\bPRI\w+|\b(?:{names})\b))*"
    reports, others = set(), set()
    for m in re.finditer(rf"\b(?:{REPORT})\(\s*(?:_\(\s*)?({strings})\s*\)?\s*[,)]", text):
        if '"' in m[1]:
            reports.add(c_format(m[1], macros))
    for m in re.finditer(strings, text):
        if '"' in m[0]:
            others.add(c_format(m[0], macros))
    return reports, others


def rust_reports(path):
    """(key, name of the macro, line) of all reports."""
    text = path.read_text()
    end = re.search(r"^#\[cfg\(test\)\]\s*mod ", text, re.M)
    text = text[:end.start()] if end else text
    text = RUST_TOKEN.sub(lambda m: re.sub(r"[^\n]", " ", m[0]) if m[0].startswith("/") else m[0], text)
    for m in re.finditer(rf"\b({REPORT})!\(\s*(?:raw\s+)?({STRING})", text):
        # These have their format from set_c_format().
        if not re.search(r"\bset_c_format\([^;]*\);\s*(?:return\s+)?$", text[:m.start()]):
            yield key_of_rust(unescape(m[2][1:-1])), m[1], text.count("\n", 0, m.start()) + 1
    for m in re.finditer(rf"\b({REPORT})!\(\s*Q_\([^\"]+({STRING}),\s*({STRING})", text):
        for string in m[2], m[3]:
            yield key_of_rust(unescape(string[1:-1])), m[1], text.count("\n", 0, m.start()) + 1


def default(key):
    return key.replace("%", "%%").replace(ARG, "%s")


def literal(text):
    for a, b in (("\\", "\\\\"), ('"', '\\"'), ("\n", "\\n"), ("\t", "\\t"), (ARG, "\\u{1}")):
        text = text.replace(a, b)
    return f'"{text}"'


def compare(source):
    """The content for formats.rs, and (kind, path, line, text) of problems."""
    macros = {"TMP_RENAMED_LOG": "refs/.tmp-renamed-log", "COMMAND_DIR": "git-shell-commands"}
    reports, strings, anywhere, texts = {}, {}, collections.defaultdict(set), collections.defaultdict(set)
    for path in sorted(source.rglob("*.[ch]")):
        name = str(path.relative_to(source))
        if name.startswith(("t/", "contrib/")):
            continue
        reports[name], strings[name] = (collections.defaultdict(set) for _ in range(2))
        for formats, here, everywhere in zip(c_formats(path, macros), (reports[name], strings[name]), (anywhere, texts)):
            for text in formats:
                here[key_of_c(text)].add(text)
                everywhere[key_of_c(text)].add(text)
    if len(anywhere) < 1000:
        sys.exit(f"no source of upstream in {source}")
    c_files = collections.defaultdict(list)
    for line in (ROOT / "docs/porting-map.tsv").read_text().splitlines()[1:]:
        c, module, *_ = line.split("\t")
        for name in re.findall(r"\w+(?:::\w+)+", module):
            for file in rust_files(name):
                c_files[file].append(c)

    expected = [line.split("\t")[:2] for line in EXPECTED.read_text().splitlines()[1:]]
    unused = {(file, unescape(text)) for file, text in expected}
    expected = set(unused)
    problems, found = [], collections.defaultdict(lambda: collections.defaultdict(set))
    for path in sorted((ROOT / "crates").glob("*/src/**/*.rs")):
        crate, _, name = str(path.relative_to(ROOT / "crates")).split("/", 2)
        for key, macro, line in rust_reports(path):
            for table in reports, strings:
                formats = set().union(*(table.get(c, {}).get(key, ()) for c in c_files[path]))
                if formats:
                    break
            else:
                formats = anywhere.get(key) or texts.get(key)
            if not formats:
                shown = key.replace(ARG, "{}")
                unused.discard((name, shown))
                if macro not in ("BUG", "bug") and (name, shown) not in expected:
                    problems.append(("unknown", path, line, shown))
            elif len(formats) > 1:
                problems.append(("ambiguous", path, line, " | ".join(sorted(formats))))
            else:
                found[key][next(iter(formats))].add(name)
    problems += [("unused", EXPECTED, 0, f"{file}: {text}") for file, text in sorted(unused)]

    everywhere, local = [], []
    for key, formats in found.items():
        # The ones of most files are for all files.
        common = max(sorted(formats), key=lambda f: (f == default(key), len(formats[f])))
        if common != default(key):
            everywhere.append(common)
        local += [(file, f) for f, files in formats.items() if f != common for file in files]
    content = HEADER + "/// (text, format), sorted.\n#[rustfmt::skip]\npub(crate) static FORMATS: &[(&str, &str)] = &[\n"
    content += "".join(f"    ({literal(key_of_c(f))}, {literal(f)}),\n" for f in sorted(everywhere, key=key_of_c)) + "];\n\n"
    content += "/// (file, text, format) for the reports in one file.\n#[rustfmt::skip]\npub(crate) static LOCAL: &[(&str, &str, &str)] = &[\n"
    content += "".join(f"    ({literal(file)}, {literal(key_of_c(f))}, {literal(f)}),\n" for file, f in sorted(local)) + "];\n"
    return content, problems


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--source", type=Path, required=True, help="the source of upstream")
    parser.add_argument("--write", action="store_true", help="write formats.rs")
    args = parser.parse_args()
    content, problems = compare(args.source.expanduser())
    if args.write:
        FORMATS.write_text(content)
    old, new = (set(text.splitlines()) for text in (FORMATS.read_text() if FORMATS.exists() else "", content))
    problems += [("stale", FORMATS, 0, line.strip()) for line in sorted(old ^ new)]
    for kind, path, line, text in problems:
        print(kind, f"{path.relative_to(ROOT)}:{line}", text.replace("\n", "\\n"), sep="\t")
    print(f"{content.count(chr(10) + '    ')} formats, {len(problems)} problems", file=sys.stderr)
    return bool(problems)


if __name__ == "__main__":
    sys.exit(main())
