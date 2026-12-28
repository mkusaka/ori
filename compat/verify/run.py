#!/usr/bin/env python3
"""Runs the proofs of docs/verification.md with their negative controls.

    ORI_WORK=... run.py [--timeout SECONDS] [--no-controls] [ID...]

A proof runs on the sources as they are. A control then runs the same proof on a
copy of the sources with one change that breaks the property, and has to fail
with the message given here: a copy that does not compile, or a run that ends for
another reason, does not count. Running out of time is a failure in both cases.

The tools are those below $ORI_WORK/tools; docs/verification.md tells how to
install them. The logs go to $ORI_WORK/runs/verify.
"""

import argparse
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
WORK = Path(os.environ.get("ORI_WORK", ROOT / ".work")).resolve()
TOOLS = WORK / "tools"
LOGS = WORK / "runs/verify"
JOBS = "3"
VERUS_TOOLCHAIN = "1.100.1-aarch64-apple-darwin"

SRC = "crates/gitcore/src/"

VARINT, RECORD, PKT = SRC + "varint.rs", SRC + "reftable/record.rs", SRC + "pkt_line.rs"
WRITE, PACK = SRC + "pack_write.rs", SRC + "packfile.rs"
INDEX_ORDER, TREE_ORDER, MODE = SRC + "read_cache/order.rs", SRC + "tree/order.rs", SRC + "object/mode.rs"

TREE, OBJECT, HEX, LOOSE = SRC + "tree_walk.rs", SRC + "object.rs", SRC + "hex.rs", SRC + "object_file.rs"
EWAH, EWAH_IO, DELTA = SRC + "ewah/ewah_bitmap.rs", SRC + "ewah/ewah_io.rs", SRC + "patch_delta.rs"

PACKED = SRC + "refs/packed_backend.rs"

BAD_HEADER = 'if buf.len() <= used || usize::BITS - 7 < shift {\n            error!("bad object header")'
OUT_OF_BOUNDS = "index out of bounds: .*"

# ID, tool, harness or file, functions that are used (an ID can have several harnesses, and is proved if all of them are),
# [(function to break, source file, text, its replacement, message)]
PROOFS = [
    ("E01", "kani", "e01_varint_round_trip", {"encode_varint", "decode_varint"}, [
        # The offset of one per byte is forgotten.
        ("encode_varint", VARINT, "        value -= 1;\n", "", "value"),
        ("decode_varint", VARINT, "*bufp = &buf[i + 1..];", "*bufp = &buf[i..];", "consumed length"),
    ]),
    ("E02", "kani", "e02_varint_decode_is_total", {"decode_varint"}, [
        ("decode_varint", VARINT, "val == 0 || val >> 57 != 0", "false", "longest integer"),
        ("decode_varint", VARINT, "return 0; // overflow", "return 1; // overflow", "failure"),
    ]),
    ("E03", "kani", "e03_pack_object_header_round_trip", {"encode_header", "unpack_header"}, [
        ("encode_header", WRITE, "        size >>= 7;\n        n += 1;", "        size >>= 8;\n        n += 1;",
         "type, size and length"),
        ("unpack_header", PACK, "    let mut shift = 4;\n    while c & 0x80", "    let mut shift = 5;\n    while c & 0x80",
         "type, size and length"),
    ]),
    ("E04", "kani", "e04_pack_object_header_is_total", {"unpack_header"}, [
        ("unpack_header", PACK, BAD_HEADER, BAD_HEADER.replace("buf.len() <= used || ", ""), OUT_OF_BOUNDS),
        ("unpack_header", PACK, BAD_HEADER, BAD_HEADER.replace(" || usize::BITS - 7 < shift", ""),
         "attempt to shift left with overflow"),
    ]),
    ("E05", "kani", "e05_ofs_delta_round_trip", {"encode_ofs_delta", "parse_ofs_delta"}, [
        ("encode_ofs_delta", WRITE, "        ofs -= 1;\n", "", "base"),
        ("parse_ofs_delta", PACK, "distance.checked_add(1)", "distance.checked_add(0)", "base"),
    ]),
    ("E06", "kani", "e06_ofs_delta_is_total", {"parse_ofs_delta"}, [
        ("parse_ofs_delta", PACK, "distance >> 57 == 0", "true", OUT_OF_BOUNDS),
        ("parse_ofs_delta", PACK, "distance.checked_add(1)", "Some(distance + 1)", "attempt to add with overflow"),
        ("parse_ofs_delta", PACK, "0 < base && base < delta_obj_offset", "base < delta_obj_offset", "the base precedes the delta"),
        # Signed arithmetic, as in C.
        ("parse_ofs_delta", PACK, "let distance = i64::try_from(distance).map_err(|_| BadOfsDelta::OutOfBound)?;",
         "let distance = distance as i64;", "attempt to subtract with overflow"),
    ]),
    ("E07", "kani", "e07_reftable_varint_round_trip", {"put_var_int", "get_var_int"}, [
        ("put_var_int", RECORD, "        value -= 1;\n", "", "value and length"),
        ("put_var_int", RECORD, "let mut varint = [0; 10];", "let mut varint = [0; 9];", "attempt to subtract with overflow"),
    ]),
    ("E08", "kani", "e08_reftable_varint_is_total", {"get_var_int"}, [
        ("get_var_int", RECORD, "val == 0 || val & (!0 << (64 - 7)) != 0", "false", "consumed length"),
        ("get_var_int", RECORD, "c = *buf.get(n).ok_or(Error::General)?;", "c = buf[n];", OUT_OF_BOUNDS),
    ]),
    ("E09", "kani", "e09_tree_entry_sha1", {"decode_tree_entry", "parse_mode"}, [
        ("decode_tree_entry", TREE, "if len == 0 {\n            return Err(tr!(\"empty filename", "if false {\n            return Err(tr!(\"empty filename", "a name"),
        ("decode_tree_entry", TREE, "path: &rest[..len],", "path: &rest[..len + 1],", "the name ends with a NUL|no NUL within the name"),
        ("parse_mode", OBJECT, "&s[i + 1..]", "&s[i..]", "the name follows the mode"),
    ]),
    ("E09", "kani", "e09_tree_entry_sha256", {"decode_tree_entry", "parse_mode"}, []),
    ("E20", "kani", "refs::packed_backend::proofs::e20_records_have_bounds", {"find_start_of_record", "find_end_of_record"}, [
        ("find_start_of_record", PACKED, "while p > start && (buf[p - 1]", "while (buf[p - 1]", "attempt to subtract with overflow|the record has the position"),
        ("find_end_of_record", PACKED, "    p += 1;\n    while p < end", "    while p < end", "the record has the position"),
    ]),
    ("E20", "kani", "refs::packed_backend::proofs::e20_search_is_total", {"find_start_of_record", "find_end_of_record", "find_location"}, [
        ("find_location", PACKED, "find_start_of_record(&self.buf, lo, mid)", "mid", "start of a record"),
    ]),
    ("E24", "kani", "e24_ewah_round_trip", {"serialize_to", "read_mmap"}, [
        ("serialize_to", EWAH_IO, "word.to_be_bytes()", "word.to_ne_bytes()", "the same bytes"),
        ("read_mmap", EWAH_IO, "self.rlw = get_be32(rlw) as usize;", "self.rlw = 0;", "the same bytes"),
    ]),
    ("E26", "kani", "e26_ewah_iterates_in_bounds", {"checked_len", "ewah_iter"}, [
        ("checked_len", EWAH, "if pointer == self.buffer.len() { words.checked_mul", "if true { words.checked_mul",
         "assertion failed: self.pointer < self.buffer.len\\(\\)"),
        ("ewah_iter", EWAH, "if self.pointer == self.buffer.len() {\n                return;", "if false {\n                return;", OUT_OF_BOUNDS),
    ]),
    ("E26", "kani", "e26_ewah_length_is_total", {"checked_len"}, [
        ("checked_len", EWAH, "words.checked_mul(BITS_IN_EWORD)", "Some(words * BITS_IN_EWORD * 1_000_000_000)", "attempt to multiply with overflow"),
    ]),
    ("E27", "kani", "e27_hex_sha1", {"to_hex", "hex_to_bytes", "hexval"}, [
        ("to_hex", HEX, "HEX[usize::from(v & 15)]", "HEX[usize::from(v & 7)]", "round trip"),
    ]),
    ("E27", "kani", "e27_hex_sha256", {"to_hex", "hex_to_bytes", "hexval"}, []),
    ("E27", "kani", "e27_not_hex_sha1", {"hex_to_bytes", "hexval"}, [
        ("hex_to_bytes", HEX, ".is_some()) && enough", ".is_some())", "refuses anything else than hex digits"),
    ]),
    ("E27", "kani", "e27_not_hex_sha256", {"hex_to_bytes", "hexval"}, []),
    ("E27", "kani", "e27_hexval", {"hexval"}, [
        ("hexval", HEX, "b'A'..=b'F' => Some(c - b'A' + 10)", "b'A'..=b'F' => Some(c - b'A' + 9)", "value of a digit"),
    ]),
    ("E28", "kani", "e28_loose_header_is_total", {"parse_loose_header"}, [
        ("parse_loose_header", LOOSE, "digits.is_empty() || !digits.iter()", "!digits.iter()", OUT_OF_BOUNDS),
        ("parse_loose_header", LOOSE, "!digits.iter().all(u8::is_ascii_digit) || ", "", "attempt to subtract with overflow|the number is at the end"),
    ]),
    ("E28", "kani", "e28_loose_header_too_large", {"parse_loose_header"}, []),
    ("E30", "kani", "e30_patch_delta_is_total", {"patch_delta"}, [
        ("patch_delta", DELTA, "if pos != delta.len() || size != 0 {", "if pos != delta.len() {", "announced size"),
        ("patch_delta", DELTA, "if cp_off + cp_size > src.len() || cp_size > size {", "if cp_size > size {", r"panic in core::slice::index::slice_index_fail\b.*"),
    ]),
    ("E17", "kani", "e17_packet_length", {"packet_header", "hexval"}, [
        ("packet_header", PKT, "[size >> shift & 15]", "[size >> shift & 7]", "round trip"),
        ("hexval", SRC + "hex.rs", "b'a'..=b'f' => Some(c - b'a' + 10)", "b'a'..=b'g' => Some(c - b'a' + 10)",
         "accepts hex digits only"),
    ]),
    ("O01", "verus", "compat/verify/orders.rs", set(), [
        ("", INDEX_ORDER, "stage1.cmp(&stage2)", "stage2.cmp(&stage1)", "postcondition not satisfied"),
        ("", INDEX_ORDER, "match name1.cmp(name2)", "match name2.cmp(name1)", "postcondition not satisfied"),
    ]),
    ("O02", "verus", "compat/verify/orders.rs", set(), [
        ("", INDEX_ORDER, "last = next,", "last = next - 1,", "invariant not satisfied at end of loop body"),
        ("", INDEX_ORDER, "Err(first)\n", "Err(last + 1)\n", "postcondition not satisfied"),
        ("", INDEX_ORDER, "first = next + 1,", "first = next,", "decreases not satisfied at end of loop"),
    ]),
    ("O05", "verus", "compat/verify/orders.rs", set(), [
        ("", TREE_ORDER, "None if s_isdir(mode) => b'/'", "None if s_isdir(mode) => b'.'", "postcondition not satisfied"),
        ("", TREE_ORDER, ".cmp(&next_byte(name2, len, mode2))", ".cmp(&next_byte(name2, len, mode1))",
         "postcondition not satisfied"),
        ("", MODE, "mode & S_IFMT == S_IFDIR", "mode & S_IFDIR == S_IFDIR", "postcondition not satisfied"),
    ]),
    ("O06", "verus", "compat/verify/orders.rs", set(), [
        ("", TREE_ORDER, "Ordering::Equal if name1.len() == name2.len() => Ordering::Equal",
         "Ordering::Equal if name1.len() == name2.len() => Ordering::Less", "postcondition not satisfied"),
        ("", TREE_ORDER, "(c1, c2) => c1.cmp(&c2)", "(c1, c2) => c2.cmp(&c1)", "postcondition not satisfied"),
    ]),
]


def environment():
    env = dict(os.environ)
    for name in ("RUSTC_WRAPPER", "RUSTFLAGS", "RUSTUP_TOOLCHAIN"):
        env.pop(name, None)
    env |= {
        "RUSTUP_HOME": str(TOOLS / "rustup"),
        "CARGO_HOME": str(TOOLS / "cargo"),
        "KANI_HOME": str(TOOLS / "kani-home"),
        "CARGO_BUILD_JOBS": JOBS,
        "PATH": f"{TOOLS / 'cargo/bin'}:{env['PATH']}",
    }
    return env


def finish(argv, extra, log, timeout):
    """Runs a command; returns its exit code, or None after the timeout, and what it printed."""
    with open(log, "wb") as out:
        proc = subprocess.Popen(argv, cwd=LOGS, env=environment() | extra, stdin=subprocess.DEVNULL, stdout=out,
                                stderr=subprocess.STDOUT, start_new_session=True)
        try:
            code = proc.wait(timeout)
        except subprocess.TimeoutExpired:
            os.killpg(proc.pid, 9)
            proc.wait()
            code = None
    return code, log.read_text(errors="replace")


# A result is 'proved', 'failed' (the property was refuted) or 'no result: ...',
# with the messages.


def kani(tree, target, harnesses, log, timeout):
    """The results of the harnesses."""
    argv = ["cargo", "kani", "--manifest-path", str(tree / "crates/gitcore/Cargo.toml"), "--target-dir", str(target), "--lib",
            "-Z", "stubbing", "-Z", "unstable-options", "--harness-timeout", f"{timeout}s", "--exact"]
    argv += [arg for harness in harnesses for arg in ("--harness", harness if "::" in harness else f"proofs::{harness}")]
    _, text = finish(argv, {}, log, 3600 + timeout * len(harnesses))
    parts = re.split(r"^Checking harness (?:proofs::)?([\w:]+)\.\.\.$", text, flags=re.M)
    parts = dict(zip(parts[1::2], parts[2::2]))
    results = {}
    for harness in harnesses:
        part = parts.get(harness, "")
        # A panic of the standard library may have no text; the function where it happens says what it is.
        found = [f"panic in {place}" if m.startswith("This is a placeholder message") and place else m.strip('"')
                 for m, place in re.findall(r"^Failed Checks: (.*)(?:\n File: .*, in (.*))?", part, re.M)]
        covered = re.search(r"\*\* (\d+) of (\d+) cover properties satisfied", part)
        # Harnesses with "should_panic": the function has to die for each of the inputs, shown by a cover property that cannot be met.
        dies = re.search(r"^VERIFICATION:- SUCCESSFUL \(encountered one or more panics as expected\)$", part, re.M)
        if dies:
            alive = not covered or int(covered[1])
            results[harness] = ("no result: it goes on, or that is not checked" if alive else "proved"), []
        elif re.search(r"^VERIFICATION:- SUCCESSFUL$", part, re.M) and re.search(r"^ \*\* 0 of \d+ failed", part, re.M):
            good = not covered or covered[1] == covered[2]
            results[harness] = "proved" if good else "no result: a cover property is not satisfied", []
        elif re.search(r"^VERIFICATION:- FAILED$", part, re.M) and found:
            results[harness] = "failed", found
        else:
            results[harness] = f"no result: see {log.name}", []
    return results


def verus(tree, path, log, timeout):
    argv = [str(TOOLS / "verus/verus-arm64-macos/verus"), "--crate-type=lib", "--edition", "2024", "--num-threads", JOBS,
            str(tree / path)]
    code, text = finish(argv, {"RUSTUP_TOOLCHAIN": VERUS_TOOLCHAIN}, log, timeout)
    m = re.search(r"verification results:: (\d+) verified, (\d+) errors", text)
    if m and code == 0 and int(m[1]) and not int(m[2]):
        return "proved", []
    if m and int(m[2]):
        return "failed", re.findall(r"^error: (?!aborting)(.*)", text, re.M)
    return f"no result: see {log.name}", []


def broken_copy(tree, changes):
    """Makes `tree` a copy of the sources with some changes. Files that are the same
    keep their time, so that only the changed crate is compiled again."""
    listed = subprocess.run(["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard"], cwd=ROOT, check=True,
                            stdout=subprocess.PIPE).stdout.decode().split("\0")
    for name in filter(None, listed):
        source, copy = ROOT / name, tree / name
        if not source.is_file():
            continue
        data = source.read_bytes()
        for path, old, new in changes:
            if name == path:
                text = data.decode()
                if text.count(old) != 1:
                    sys.exit(f"{path}: the text to break occurs {text.count(old)} times: {old!r}")
                data = text.replace(old, new).encode()
        if not copy.is_file() or copy.read_bytes() != data:
            copy.parent.mkdir(parents=True, exist_ok=True)
            copy.write_bytes(data)


def rounds(proofs):
    """Puts controls for Kani together that do not touch the same functions, since
    each copy has to be compiled. Returns lists of (name, harness, uses, control)."""
    result = []
    for ident, _, harness, uses, controls in proofs:
        for i, control in enumerate(controls, 1):
            for others in result:
                if all(control[0] not in o[2] and o[3][0] not in uses for o in others):
                    break
            else:
                others = []
                result.append(others)
            others.append((f"{ident}-control{i} {harness}", harness, uses, control))
    return result


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--timeout", type=int, default=3600, help="for each harness")
    parser.add_argument("--no-controls", action="store_true")
    parser.add_argument("ids", nargs="*")
    args = parser.parse_args()
    if unknown := set(args.ids) - {p[0] for p in PROOFS}:
        sys.exit(f"no proof for {', '.join(sorted(unknown))}")
    proofs = [p for p in PROOFS if not args.ids or p[0] in args.ids]

    LOGS.mkdir(parents=True, exist_ok=True)
    copy = WORK / "verify/broken"
    shutil.rmtree(copy, ignore_errors=True)
    bad = 0

    def report(name, result, message=None):
        nonlocal bad
        status, found = result
        ok = status == "proved" if message is None else status == "failed" and any(re.fullmatch(message, m) for m in found)
        bad += not ok
        print(f"{'ok ' if ok else 'BAD'} {name:46} {': '.join([status, *filter(None, ['; '.join(dict.fromkeys(found))])])}", flush=True)

    if of_kani := [p for p in proofs if p[1] == "kani"]:
        results = kani(ROOT, WORK / "verify/target", [p[2] for p in of_kani], LOGS / "kani.log", args.timeout)
        for ident, _, harness, *_ in of_kani:
            report(f"{ident} {harness}", results[harness])
        for i, controls in enumerate([] if args.no_controls else rounds(of_kani), 1):
            broken_copy(copy, [c[1:4] for *_, c in controls])
            log = LOGS / f"kani-controls{i}.log"
            results = kani(copy, WORK / "verify/target-broken", [c[1] for c in controls], log, args.timeout)
            for name, harness, _, control in controls:
                report(name, results[harness], control[4])
    for ident, tool, path, _, controls in proofs:
        if tool != "verus":
            continue
        report(ident, verus(ROOT, path, LOGS / f"{ident}.log", args.timeout))
        for i, control in enumerate([] if args.no_controls else controls, 1):
            name = f"{ident}-control{i}"
            broken_copy(copy, [control[1:4]])
            report(name, verus(copy, path, LOGS / f"{name}.log", args.timeout), control[4])
    sys.exit(bool(bad))


main()
