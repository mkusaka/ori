"""The proofs of docs/verification.md and the changes that have to break them; see run.py."""

SRC = "crates/gitcore/src/"
SPEC = "compat/verify/spec/"

VARINT, RECORD, PKT = SRC + "varint.rs", SRC + "reftable/record.rs", SRC + "pkt_line.rs"
TREE_WRITE = SRC + "tree/write.rs"
DECIMAL = SRC + "object_file/decimal.rs"
WRITE, PACK = SRC + "pack_write.rs", SRC + "packfile.rs"
SEARCH, SEGMENT, LOG_KEY = SRC + "reftable/search.rs", SRC + "reftable/segment.rs", SRC + "reftable/key.rs"
PQ, MERGE, MERGED, WRITER = (SRC + f"reftable/{name}.rs" for name in ("pq", "merge", "merged", "writer"))
ENTRIES = SRC + "reftable/entries.rs"
REVINDEX = SRC + "pack_revindex/sort.rs"
QUEUE, HEAP = SRC + "prio_queue.rs", SRC + "prio_queue/heap.rs"
ENTRY = SRC + "cache_entry.rs"
INDEX, INDEX_ENTRIES = SRC + "read_cache.rs", SRC + "read_cache/entries.rs"
INDEX_ORDER, TREE_ORDER, MODE = SRC + "read_cache/order.rs", SRC + "tree/order.rs", SRC + "object/mode.rs"

TREE, OBJECT, HEX, LOOSE = SRC + "tree_walk.rs", SRC + "object.rs", SRC + "hex.rs", SRC + "object_file.rs"
EWAH, EWAH_IO = SRC + "ewah/ewah_bitmap.rs", SRC + "ewah/ewah_io.rs"
DELTA_OUT, DELTA_CREATE = SRC + "diff_delta.rs", SRC + "diff_delta/create.rs"
DELTA_INDEX, DELTA_APPLY = SRC + "diff_delta/index.rs", SRC + "patch_delta/apply.rs"

PACKED = SRC + "refs/packed_backend.rs"
PACKED_RECORDS, PACKED_MERGE, REFS = SRC + "refs/packed_backend/records.rs", SRC + "refs/packed_backend/merge.rs", SRC + "refs.rs"
BLOCK, DISK, COMMIT = SRC + "reftable/block.rs", SRC + "read_cache/disk.rs", SRC + "commit.rs"
# Modules with harnesses.
INTEGERS, PACKETS, TREES, NAMES = "proofs::integers::", "proofs::pkt_line::", "proofs::tree::", "proofs::hex::"
LOOSE_OBJECTS, BITMAPS, DELTAS = "proofs::loose::", "proofs::ewah::", "proofs::delta::"
REFTABLE_RECORD, REFTABLE_BLOCK = "reftable::record::proofs::", "reftable::block::proofs::"
IN_CORE = "read_cache::proofs::"
ON_DISK, COMMITS, PACKED_REFS = "read_cache::disk::proofs::", "commit::proofs::", "refs::packed_backend::proofs::"

LOOKUP, CHUNKS, MIDX, GRAPH, REFS = (SRC + name for name in ("hash_lookup.rs", "chunk_format.rs", "midx.rs", "commit_graph.rs", "refs.rs"))
WINDOW, TREE_COUNTS = SRC + "packfile/window.rs", SRC + "cache_tree/update.rs"
PACK_INDEX, HASH_SEARCH, CHUNK_TABLE = "packfile::proofs::", "hash_lookup::proofs::", "chunk_format::proofs::"
MULTI_PACK, COMMIT_GRAPH, REF_NAMES = "midx::proofs::", "commit_graph::proofs::", "refs::proofs::"
LEVEL, MKTREE, MERGE_ORT = SRC + "cache_tree/level.rs", SRC + "builtin/mktree.rs", SRC + "merge_ort.rs"
MMAP, ZLIB = SRC + "mmap.rs", SRC + "git_zlib.rs"
SYSTEM = SRC + "reftable/system.rs"
PCRE, REGEX = SRC + "grep/pcre2.rs", SRC + "regex.rs"
PCRE2, POSIX = "grep::pcre2::proofs::", "regex::proofs::"
ZSTREAM, REFTABLE_ZLIB = "git_zlib::proofs::", "reftable::system::proofs::"

BAD_HEADER = 'if buf.len() <= used || usize::BITS - 7 < shift {\n            error!("bad object header")'
OUT_OF_BOUNDS = "index out of bounds: .*"
SLICE = r"panic in core::slice::index::slice_index_fail\b.*"

HEADER = {"append_commit_header", "parse_buffer", "parse_tree_line", "parse_parent_line", "parse_commit_date"}

# ID, tool, harness or file, functions that are used (an ID can have several harnesses, and is proved if all of them are),
# [(function to break, source file, text, its replacement, message)]
TEMP = SRC + "tempfile.rs"
TX_GUARDS = {"check_prepare", "abort_backend", "prepare_before_commit"}
PACKED_SEQUENCE = {"merge", "merge_stream", "keep_old", "skip_old", "next_record", "write_update", "write_packed_entry",
                   "check_old_value", "maybe_set_rejected", "parse_ref_line", "parse_peeled_line"}
OUTSIDE = "dereference failure: pointer outside object bounds"

# Each harness of a stream opens and ends one.
STREAM = {"zstream_new", "zstream_end"}
PATTERN, EXPRESSION = {"pcre2_new", "pcre2_drop", "jit_compile"}, {"regex_new", "regex_drop"}

CE = SRC + 'cache_entry.rs'
CE_POOL = {'entry_size', 'chunk_size', 'fits', 'chunk_layout', 'CePool::alloc', 'new_chunk', 'close', 'release_chunk', 'deref', 'drop'}
STORED_ENTRY = CE_POOL | {'alloc_after', 'store_entry', 'parse_fields'}
DISK_ENTRY = STORED_ENTRY | {'create_from_disk', 'parse_entry'}
INDEX_REFS = CE_POOL | {'clone'}
FILES_ORDER = SRC + "refs/files_backend/order.rs"
PACKED_PUBLISH = SRC + "refs/packed_backend/publish.rs"
DECISION = SRC + "prune_packed/decision.rs"
CRUFT_SELECTION = "crates/fori/commands/src/repack/cruft/selection.rs"
PRUNE_DECISION = "crates/fori/commands/src/prune_packed/decision.rs"
RETIREMENT = "crates/fori/commands/src/repack/retirement.rs"
OWNERSHIP = "crates/fori/commands/src/effects/registration/ownership.rs"
LOCK_OWNERSHIP = "crates/fori/core/src/files/ownership.rs"
TABLE_PUBLICATION = "crates/fori/refs/src/table/write/publication.rs"
PACK_ORDER = "crates/fori/odb/src/receive/publish/order.rs"
DELTA_SEGMENT = "crates/fori/odb/src/delta/segment.rs"
TABLE_SEARCH = "crates/fori/odb/src/table/search.rs"
SEEK_BLOCK = "crates/fori/refs/src/table/decode/seek/block.rs"
CACHE_DECISION = "crates/fori/index/src/cache/decision.rs"
PAINT = "crates/fori/history/src/reach/paint.rs"
MERGE_REGION = "crates/fori/diff/src/text/merge/region.rs"
DELTA_OPERAND = "crates/fori/odb/src/delta/operand.rs"
DELTA_HEADER = "crates/fori/odb/src/delta/header.rs"
INDEX_NAME = "crates/fori/index/src/layout/name.rs"
INDEX_STAT = "crates/fori/index/src/stat.rs"
INDEX_WORDS = "crates/fori/index/src/stat_words.rs"
INDEX_FIXED = "crates/fori/index/src/fixed.rs"
INDEX_PLAIN = "crates/fori/index/src/plain.rs"
INDEX_UNCOMPRESSED = "crates/fori/index/src/layout/uncompressed.rs"
INDEX_ROW = "crates/fori/index/src/row.rs"
INDEX_HEADER = "crates/fori/index/src/layout/header.rs"
INDEX_ARENA = "crates/fori/index/src/layout/arena.rs"
LAYOUT_SCAN = "crates/fori/index/src/layout/scan.rs"
PLAIN_FIELDS = "compat/verify/fori_fields.rs"
V4_FIELDS = "compat/verify/v4_fields.rs"
FIELD_HANDOFF = "compat/verify/handoff.rs"
INDEX_RAW = "crates/fori/index/src/offsets/raw.rs"
INDEX_VISIT = "crates/fori/index/src/splice/visit.rs"
INDEX_CUTS = "crates/fori/index/src/splice/cuts.rs"
INDEX_PLAN = "crates/fori/index/src/splice/plan.rs"
INDEX_CONVERT = "crates/fori/index/src/emit/convert.rs"
INDEX_OUTPUT = "crates/fori/index/src/emit/output.rs"
INDEX_WALK = "crates/fori/index/src/offsets/walk.rs"
INDEX_EOIE = "crates/fori/index/src/offsets/eoie.rs"
INDEX_RECORDS = "crates/fori/index/src/offsets/records.rs"
INDEX_TABLE = "crates/fori/index/src/offsets/table.rs"
INDEX_BLOCK = "crates/fori/index/src/offsets/block.rs"
INDEX_COMPRESS = "crates/fori/index/src/compress.rs"
INDEX_COMPRESSED = "crates/fori/index/src/layout/compressed.rs"
INDEX_VARINT = "crates/fori/index/src/varint.rs"
BITMAP_MARKER = "crates/fori/index/src/bitmap/marker.rs"
BITMAP_SLOT = "crates/fori/index/src/bitmap/slot.rs"
BITMAP_DIRTY = "crates/fori/index/src/bitmap/dirty.rs"
BITMAP_EVIDENCE = "crates/fori/index/src/bitmap/evidence.rs"
MONITOR_EVENT = "crates/fori/index/src/changes/event.rs"
INDEX_CURSOR = "crates/fori/index/src/cursor.rs"
INDEX_BOUNDS = "crates/fori/index/src/layout/bounds.rs"
INDEX_EXPAND = "crates/fori/index/src/bitmap/expand.rs"
INDEX_FSMN_WRITE = "crates/fori/index/src/bitmap/extension.rs"
INDEX_EWAH_READ = "crates/fori/index/src/bitmap/decode.rs"
INDEX_EWAH = "crates/fori/index/src/bitmap/encode.rs"
INDEX_STREAM = "crates/fori/index/src/bitmap/stream.rs"
INDEX_FSMN = "crates/fori/index/src/bitmap/fsmn.rs"
INDEX_FRAME = "crates/fori/index/src/bitmap/frame.rs"
INDEX_MERGE = "crates/fori/index/src/split/merge.rs"
INDEX_LINK = "crates/fori/index/src/split/link.rs"
INDEX_FLAGS = "crates/fori/index/src/flags.rs"
INDEX_TALLY = "crates/fori/index/src/split/tally.rs"
SPLIT_EMIT = "crates/fori/index/src/split/emit.rs"
SPLIT_RECORD = "crates/fori/index/src/split/record.rs"
SPLIT_WALK = "crates/fori/index/src/split/walk.rs"
SPLIT_DELTA = "crates/fori/index/src/split/delta.rs"
INDEX_POLICY = "crates/fori/index/src/split/policy.rs"
INDEX_FORWARD = "crates/fori/index/src/split/forward.rs"
INDEX_ADDITIONS = "crates/fori/index/src/split/additions.rs"
INDEX_BASE = "crates/fori/index/src/split/base.rs"
INDEX_RANK = "crates/fori/index/src/split/rank.rs"
INDEX_SECTIONS = "crates/fori/index/src/sections.rs"
INDEX_ENVELOPE = "crates/fori/index/src/envelope.rs"
INDEX_METADATA = "crates/fori/index/src/metadata.rs"
INDEX_DISPATCH = "crates/fori/index/src/dispatch.rs"
INDEX_EXTENSION = "crates/fori/index/src/extension.rs"
INDEX_PREFIX = "crates/fori/index/src/layout/prefix.rs"
INDEX_COMPONENTS = "crates/fori/index/src/layout/components.rs"
INDEX_RANGES = "crates/fori/index/src/layout/ranges.rs"
ANCESTORS = "compat/verify/ancestors.rs"
INDEX_STACK = "crates/fori/index/src/layout/stack.rs"
INDEX_VALIDATE = "crates/fori/index/src/layout/validate.rs"
INDEX_PUBLICATION = "crates/fori/commands/src/effects/index/publication.rs"
INDEX_RETIRE = """    match old_base {
        Some(old) if result.is_ok() => retire(old),
        _ => (),
    }
"""
REPACK_ORDER = SRC + "builtin/repack/order.rs"
ROOT_CALLS = SRC + "reachable/roots.rs"
STACK = SRC + "reftable/stack.rs"
WRAPPER = SRC + "wrapper.rs"
WRAPPER_CONTROLS = {
    "xread": [("xread", WRAPPER, "libc::read(fd, buf.as_mut_ptr().cast(), len)", "libc::read(fd, buf.as_mut_ptr().cast(), len + 1)", "within borrowed slice")],
    "xwrite": [("xwrite", WRAPPER, "libc::write(fd, buf.as_ptr().cast(), len)", "libc::write(fd, buf.as_ptr().cast(), len + 1)", "within borrowed slice")],
    "xpread": [("xpread", WRAPPER, "buf.as_mut_ptr().cast(), len, offset)", "buf.as_mut_ptr().cast(), len + 1, offset)", "within borrowed slice")],
    "xwritev": [("xwritev", WRAPPER, "vec.len() as i32)", "vec.len() as i32 + 1)", "vector count")],
    "csprng_bytes": [("csprng_bytes", WRAPPER, "buf.chunks_mut(256)", "buf.chunks_mut(257)", "entropy chunk limit"),
                     ("csprng_bytes", WRAPPER, "c.as_mut_ptr().cast(), c.len()", "c.as_mut_ptr().cast(), c.len().max(2)", OUTSIDE)],
    "gethostname": [("gethostname", WRAPPER, "libc::gethostname(buf.as_mut_ptr().cast(), buf.len())", "libc::gethostname(buf.as_mut_ptr().cast(), buf.len() + 1)", "hostname capacity")],
    "sleep_millisec": [("sleep_millisec", WRAPPER, "std::ptr::null_mut(), 0, ms", "std::ptr::null_mut(), 2, ms", "one poll slot")],
    "stat": [("stat_with", WRAPPER, "f(st.as_mut_ptr()) == 0", "f(st.as_mut_ptr()) != 0", "stat success only")],
}


def wrapper_proofs():
    for ident, names in [("U08", "xread xwrite xpread xwritev csprng_bytes sleep_millisec gethostname"),
                         ("U09", "open_once mkdir unlink rmdir rename link symlink chmod chdir access utime"),
                         ("U10", "stat lstat fstat")]:
        for name in names.split():
            uses = {name}
            if ident == "U10":
                uses.add("stat_with")
            if ident in ("U09", "U10") and name != "fstat":
                uses.add("cstr")
            if name in ("xread", "xwrite", "xwritev"):
                uses.add("handle_nonblock")
            if name == "xwritev":
                uses.add("xwrite")
            controls = WRAPPER_CONTROLS.get(name, [])
            if ident == "U09":
                call = "open" if name == "open_once" else name
                arg = {"rename": "f", "link": "f", "symlink": "t", "utime": "cstr(path)"}.get(name, "p")
                prefix = f"libc::{call}("
                controls = [(name, WRAPPER, prefix + arg + ".as_ptr()", prefix + "std::ptr::null()", "live path")]
            yield ident, "kani", f"wrapper::proofs::{ident.lower()}_{name}", uses, controls


PROOFS = [
    ("U05", "kani", "sigchain::proofs::u05_dispositions", {"push_raw", "pop", "pop_and_raise"}, [
        ("pop", SRC + "sigchain.rs", "stack.old[n - 1].load", "stack.old[n].load", "restore exact disposition"),
    ]),
    ("U05", "kani", "sigchain::proofs::u05_full_stack", {"push_raw", "push_ignore"}, [
        ("push_raw", SRC + "sigchain.rs", 'BUG!("too many handlers for signal {}", sig);', "return -1;", "full stack must report BUG"),
    ]),
    *wrapper_proofs(),
    ("U08", "kani", "strbuf::proofs::u08_link_growth", {"readlink", "cstr"}, [
        ("readlink", SRC + "strbuf.rs", "if (n as usize) < size {", "if (n as usize) <= size {", "retry full link"),
    ]),
    ("U09", "kani", "wrapper::environment_proofs::u09_environment", {"setenv", "unsetenv", "cstr"}, [
        ("setenv", WRAPPER, "libc::setenv(n.as_ptr(), v.as_ptr()", "libc::setenv(n.as_ptr(), n.as_ptr()", "live environment prefix"),
    ]),
    ("U09", "kani", "wrapper::environment_proofs::u09_set_failure", {"setenv", "cstr"}, [
        ("setenv", WRAPPER, "v.as_ptr(), 1) } != 0", "v.as_ptr(), 1) } == 0", "setenv failure must be reported"),
    ]),
    ("U10", "kani", "date::proofs::u10_display", {"display_calendar", "time_to_tm", "gmtime", "localtime"}, [
        ("display_calendar", SRC + "date.rs", "time_to_tm(0, 0, tm);", "let _ = tm;", "display uses filled calendar"),
    ]),
    ("U10", "kani", "date::proofs::u10_calendar", {"gmtime", "localtime"}, [
        ("gmtime", SRC + "date.rs", "!unsafe { libc::gmtime_r", "unsafe { libc::gmtime_r", "conversion succeeds iff filled"),
    ]),
    ("U11", "kani", "run_command::proofs::u11_pipe_failure", {"pipe", "close_pair", "start_command"}, [
        ("close_pair", SRC + "run_command.rs", "close(fd[1]);", "close(fd[0]);", "close each owned end in order"),
    ]),
    ("U13", "kani", "run_command::proofs::child::u13_child", {"run_child", "child_die", "xwrite", "handle_nonblock"}, [
        ("run_child", SRC + "run_command.rs", "if errno() == libc::ENOEXEC {", "if errno() != libc::ENOEXEC {", "fallback only after ENOEXEC"),
    ]),
    ("U15", "kani", "terminal::proofs::u15_saved_term", {"save_term", "restore_term", "set_term", "close_term_fd"}, [
        ("save_term", SRC + "terminal.rs", "close_term_fd();\n        set_errno(e);", "set_errno(e);", "restore after capture only"),
    ]),
    ("U11", "kani", "wrapper::proofs::u11_fd_drop", {"open_once", "cstr", "close", "Fd::drop"}, [
        ("Fd::drop", WRAPPER, "if self.0 >= 0 {", "if self.0 > 0 {", "released descriptor"),
    ]),
    ("S06", "verus", "compat/verify/files_order.rs", set(), [
        ("prepare", FILES_ORDER, "cleanup(tx);", "", "postcondition not satisfied"),
        ("cleanup", FILES_ORDER, "tx.close();", "", "postcondition not satisfied"),
        ("cleanup", FILES_ORDER, "tx.release(i);", "", "invariant not satisfied at end of loop body"),
    ]),
    ("S07", "verus", "compat/verify/files_order.rs", set(), [
        ("finish", FILES_ORDER, "tx.update(j, symlinks)?;", "", "invariant not satisfied at end of loop body"),
        ("finish", FILES_ORDER, "tx.loose(i)?;", "", "invariant not satisfied at end of loop body"),
    ]),
    ("S08", "kani", PACKED_REFS + "s08_shadow", PACKED_SEQUENCE | {"replace", "cleanup", "publish_packed", "delete_loose"}, [
        ("merge", PACKED_MERGE, "                s.skip_old();\n", "", "no packed fallback"),
    ]),
    ("S08", "verus", "compat/verify/files_order.rs", set(), [
        ("finish", PACKED_PUBLISH, "let result = tx.replace();", "let result = Ok(());", "postcondition not satisfied"),
        ("finish", PACKED_PUBLISH, "tx.cleanup();", "", "postcondition not satisfied"),
        ("finish", FILES_ORDER, "tx.packed()?;", "let _ = tx.packed();", "invariant not satisfied before loop"),
    ]),
    ("F01", "verus", "compat/verify/fori_cruft.rs", set(), [
        ("root", CRUFT_SELECTION, "u64::from(age) > expiry", "u64::from(age) >= expiry", "postcondition not satisfied"),
        ("root", CRUFT_SELECTION, " || tip()", "", "postcondition not satisfied"),
        ("root", CRUFT_SELECTION, "!live && (u64", "live || (u64", "postcondition not satisfied"),
    ]),
    ("F02", "verus", "compat/verify/fori_prune.rs", set(), [
        ("old", PRUNE_DECISION, "seconds <= 0 || ", "", "postcondition not satisfied"),
        ("old", PRUNE_DECISION, "seconds as u64 <= expiry", "(seconds as u64) < expiry", "postcondition not satisfied"),
        ("candidate", PRUNE_DECISION, " || live()", " || true", "postcondition not satisfied"),
        ("candidate", PRUNE_DECISION, " || live()", "", "postcondition not satisfied"),
        ("verified", PRUNE_DECISION, "Self::RepackOutput) && unchanged()",
         "Self::RepackOutput | Self::RepackSource) && unchanged()", "postcondition not satisfied"),
        ("verified", PRUNE_DECISION, " && unchanged()", "", "postcondition not satisfied"),
        ("source", PRUNE_DECISION, " && checked()", "", "postcondition not satisfied"),
        ("source", PRUNE_DECISION, "Self::RepackSource) || matches!", "Self::RepackOutput) || matches!",
         "postcondition not satisfied"),
    ]),
    ("F03", "verus", "compat/verify/fori_retirement.rs", set(), [
        ("borrowed", RETIREMENT, "    slot >= local\n", "    slot > local\n", "postcondition not satisfied"),
        ("protected", RETIREMENT, "    marked || borrowed\n", "    borrowed\n", "postcondition not satisfied"),
        ("protected", RETIREMENT, "    marked || borrowed\n", "    marked\n", "postcondition not satisfied"),
        ("geometric", RETIREMENT, "let selected = rank < cut", "let selected = rank <= cut", "postcondition not satisfied"),
        ("geometric", RETIREMENT, "delete && selected &&", "selected &&", "postcondition not satisfied"),
        ("geometric", RETIREMENT, "delete && selected &&", "delete &&", "postcondition not satisfied"),
        ("geometric", RETIREMENT, "selected && !protected", "selected", "postcondition not satisfied"),
        ("replacement", RETIREMENT, "!same_path && verified()", "verified()", "postcondition not satisfied"),
        ("replacement", RETIREMENT, " && verified()", "", "postcondition not satisfied"),
        ("unpublished", RETIREMENT, "Ok(current && index_absent()", "Ok(index_absent()", "postcondition not satisfied"),
        ("unpublished", RETIREMENT, " && index_absent()?", "", "postcondition not satisfied"),
        ("unpublished", RETIREMENT, " && bitmap_absent()?", "", "postcondition not satisfied"),
        ("unpublished", RETIREMENT, "bitmap_absent()?", "match bitmap_absent() { Ok(v) => v, Err(_) => false }",
         "postcondition not satisfied"),
    ]),
    ("F04", "verus", "compat/verify/fori_worktree.rs", set(), [
        ("same", OWNERSHIP, "dev == device && ", "", "postcondition not satisfied"),
        ("same", OWNERSHIP, " && ino == inode", "", "postcondition not satisfied"),
        ("same", OWNERSHIP, "_ => false,", "_ => true,", "postcondition not satisfied"),
        ("pending", OWNERSHIP, "registration && root()", "!registration || root()", "postcondition not satisfied"),
        ("pending", OWNERSHIP, "root() && lock() && link()", "(!root() || lock() && link())", "postcondition not satisfied"),
        ("pending", OWNERSHIP, "lock() && link()", "(!lock() || link())", "postcondition not satisfied"),
        ("pending", OWNERSHIP, " && link()", "", "postcondition not satisfied"),
        ("pending", OWNERSHIP, "registration && root()", "(registration & root())",
         r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("blocked", OWNERSHIP, "Ok(force < 2", "Ok(force < 1", "postcondition not satisfied"),
        ("blocked", OWNERSHIP, "Ok(force < 2", "Ok(force <= 2", "postcondition not satisfied"),
        ("blocked", OWNERSHIP, "locked()?", "match locked() { Ok(v) => v, Err(_) => false }",
         "postcondition not satisfied"),
    ]),
    ("F05", "verus", "compat/verify/fori_lock.rs", set(), [
        ("same", LOCK_OWNERSHIP, "device == i128::from(expected.0) && ", "", "postcondition not satisfied"),
        ("same", LOCK_OWNERSHIP, " && inode == expected.1\n", "\n", "postcondition not satisfied"),
        ("same", LOCK_OWNERSHIP, "device == i128::from(expected.0)", "device as u64 == expected.0",
         "postcondition not satisfied"),
        ("may_unlink", LOCK_OWNERSHIP, "original || (editable", "!original && (editable", "postcondition not satisfied"),
        ("may_unlink", LOCK_OWNERSHIP, "editable && !moved()", "!editable || !moved()", "postcondition not satisfied"),
        ("may_unlink", LOCK_OWNERSHIP, "editable && !moved()", "editable", "postcondition not satisfied"),
        ("may_unlink", LOCK_OWNERSHIP, "original || (editable", "original | (editable",
         r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("inspect", LOCK_OWNERSHIP, "if transient(&error) => retry()", "if true => retry()",
         r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("inspect", LOCK_OWNERSHIP, "if transient(&error) => retry()", "if transient(&error) => Err(error)",
         "postcondition not satisfied"),
        ("inspect", LOCK_OWNERSHIP, "Ok(value) => Ok(value)", "Ok(_) => retry()",
         r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
    ]),
    ("F06", "verus", "compat/verify/fori_reftable.rs", set(), [
        ("finish", TABLE_PUBLICATION, "Err(error) => Err(error)", "Err(_) => Ok(())", "postcondition not satisfied"),
        ("finish", TABLE_PUBLICATION, "Err(error) => Err(error)", "Err(_) => validate()",
         r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("finish", TABLE_PUBLICATION, "Ok(()) => validate()", "Ok(()) => Ok(())",
         r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("finish", TABLE_PUBLICATION, "Err(error) => Err(abort(error))", "Err(_) => Ok(())", "postcondition not satisfied"),
        ("finish", TABLE_PUBLICATION, "Err(error) => Err(abort(error))", "Err(_) => commit()",
         r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("finish", TABLE_PUBLICATION, "Ok(()) => commit()", "Ok(()) => Ok(())", "postcondition not satisfied"),
        ("finish", TABLE_PUBLICATION, "Ok(()) => commit()", "Ok(()) => { let _ = commit(); Ok(()) }",
         "postcondition not satisfied"),
    ]),
    ("F07", "verus", "compat/verify/fori_index.rs", set(), [
        ("finish", INDEX_PUBLICATION, "    edited?;", "    let _ = edited;",
         r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("finish", INDEX_PUBLICATION, "    edited?;", "    if edited.is_err() { return Ok(()); }",
         "postcondition not satisfied"),
        ("finish", INDEX_PUBLICATION, "let result = commit();", "let result = Ok::<(), E>(());",
         r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("finish", INDEX_PUBLICATION, "if result.is_ok() => retire(old)", "if result.is_ok() || optional => retire(old)",
         r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("finish", INDEX_PUBLICATION, "if result.is_ok() => retire(old)", "if result.is_err() => retire(old)",
         r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("finish", INDEX_PUBLICATION, "=> retire(old)", "=> ()",
         r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("finish", INDEX_PUBLICATION, INDEX_RETIRE + "    notify()?;",
         "    let notice = notify();\n" + INDEX_RETIRE + "    notice?;",
         r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("finish", INDEX_PUBLICATION, "    let result = commit();\n" + INDEX_RETIRE + "    notify()?;",
         "    let notice = notify();\n    let result = commit();\n" + INDEX_RETIRE + "    notice?;",
         r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("finish", INDEX_PUBLICATION, "    notify()?;", "    let _ = notify();", "postcondition not satisfied"),
        ("finish", INDEX_PUBLICATION, "    notify()?;", "    if result.is_ok() { notify()?; }", "postcondition not satisfied"),
        ("finish", INDEX_PUBLICATION, "if optional { Ok(()) } else { result }", "Ok(())", "postcondition not satisfied"),
        ("finish", INDEX_PUBLICATION, "if optional { Ok(()) } else { result }", "result", "postcondition not satisfied"),
    ]),
    ("F08", "verus", "compat/verify/fori_pack.rs", set(), [
        ("sidecars", PACK_ORDER, "let cruft = ages.is_some();", "let cruft = reverse.is_some();",
         "postcondition not satisfied"),
        ("sidecars", PACK_ORDER, "files.push((file, ages_path()));", "let _ = file;", "postcondition not satisfied"),
        ("sidecars", PACK_ORDER, "files.push((file, reverse_path));", "let _ = file;", "postcondition not satisfied"),
        ("sidecars", PACK_ORDER, "files.push((index, index_path()));", "let _ = index;", "postcondition not satisfied"),
        ("sidecars", PACK_ORDER,
         "if let Some(file) = reverse {\n        files.push((file, reverse_path));\n    }\n    files.push((index, index_path()));",
         "files.push((index, index_path()));\n    if let Some(file) = reverse { files.push((file, reverse_path)); }",
         "postcondition not satisfied"),
        ("sidecars", PACK_ORDER, "let cruft = ages.is_some();", "let _ = files.pop(); let cruft = ages.is_some();",
         "postcondition not satisfied"),
        ("wait", PACK_ORDER, "!published && !visible()?", "!published && visible()?", "postcondition not satisfied"),
        ("wait", PACK_ORDER, "!published && !visible()?", "!visible()? && !published",
         r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("wait", PACK_ORDER, "!published && !visible()?", "!published && matches!(visible(), Ok(false))",
         "postcondition not satisfied"),
        ("keep", PACK_ORDER, "explicit || published", "false || published",
         r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("keep", PACK_ORDER, "explicit || published", "explicit || !published",
         r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("keep", PACK_ORDER, "!output()? && !canonical()?", "!canonical()? && !output()?",
         r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("keep", PACK_ORDER, "!output()? && !canonical()?", "!output()?", "postcondition not satisfied"),
        ("keep", PACK_ORDER, "!output()? && !canonical()?", "!output()? && canonical()?", "postcondition not satisfied"),
    ]),
    ("F09", "verus", "compat/verify/fori_delta.rs", set(), [
        ("literal", DELTA_SEGMENT, "if op == 0 || op >= 128", "if op >= 128", "postcondition not satisfied"),
        ("literal", DELTA_SEGMENT, "if op == 0 || op >= 128", "if op == 0 || op >= 127", "postcondition not satisfied"),
        ("literal", DELTA_SEGMENT, "input.split_at_checked(usize::from(op))", "input.split_at_checked(1)",
         "postcondition not satisfied"),
        ("literal", DELTA_SEGMENT, "input.split_at_checked(usize::from(op))",
         "let (data, rest) = input.split_at_checked(usize::from(op))?; Some((data, input))", "postcondition not satisfied"),
        ("masks", DELTA_SEGMENT, "(op & 15, (op >> 4) & 7)", "(op & 7, (op >> 4) & 7)", "postcondition not satisfied"),
        ("masks", DELTA_SEGMENT, "(op & 15, (op >> 4) & 7)", "(op & 15, op >> 4)", "postcondition not satisfied"),
        ("masks", DELTA_SEGMENT, "(op & 15, (op >> 4) & 7)", "(op & 15, (op >> 3) & 7)", "postcondition not satisfied"),
        ("copy", DELTA_SEGMENT, "if count == 0 { 65536 } else { count }", "count", "postcondition not satisfied"),
        ("copy", DELTA_SEGMENT, "base.split_at_checked(offset)?", "base.split_at_checked(0)?", "postcondition not satisfied"),
        ("copy", DELTA_SEGMENT, "tail.split_at_checked(count)?", "base.split_at_checked(count)?", "postcondition not satisfied"),
        ("copy", DELTA_SEGMENT, "let (data, _) = tail", "let (_, data) = tail", "postcondition not satisfied"),
        ("fits", DELTA_SEGMENT, "Some(end) if end <= target", "Some(end) if end < target", "postcondition not satisfied"),
        ("fits", DELTA_SEGMENT, "Some(end) if end <= target", "Some(_) if length <= target", "postcondition not satisfied"),
        ("fits", DELTA_SEGMENT, "matches!(written.checked_add(length), Some(end) if end <= target)",
         "written.wrapping_add(length) <= target", "postcondition not satisfied"),
    ]),
    ("F10", "verus", "compat/verify/fori_search.rs", set(), [
        ("lower_bound", TABLE_SEARCH, "let mut lo = start;", "let mut lo = 0;", "invariant not satisfied before loop"),
        ("lower_bound", TABLE_SEARCH, "let mut matched = false;", "let mut matched = true;",
         "invariant not satisfied before loop"),
        ("lower_bound", TABLE_SEARCH, "lo + (hi - lo) / 2", "(lo + hi) / 2", "possible arithmetic underflow/overflow"),
        ("lower_bound", TABLE_SEARCH, "let order = probe(mid)?;", "let order = probe(hi)?;",
         r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("lower_bound", TABLE_SEARCH, "let order = probe(mid)?;",
         "let order = match probe(mid) { Ok(v) => v, Err(_) => return Ok((hi, matched)) };",
         "postcondition not satisfied"),
        ("lower_bound", TABLE_SEARCH, "if matches!(order, Ordering::Less)", "if !matches!(order, Ordering::Greater)",
         "invariant not satisfied at end of loop body"),
        ("lower_bound", TABLE_SEARCH, "lo = mid + 1;", "lo = mid;", "decreases not satisfied at end of loop"),
        ("lower_bound", TABLE_SEARCH, "hi = mid;", "hi = mid + 1;", "decreases not satisfied at end of loop"),
        ("lower_bound", TABLE_SEARCH, "matched = matches!(order, Ordering::Equal);", "matched = false;",
         "invariant not satisfied at end of loop body"),
        ("lower_bound", TABLE_SEARCH, "matched = matches!(order, Ordering::Equal);",
         "matched = matched || matches!(order, Ordering::Equal);", "invariant not satisfied at end of loop body"),
        ("lower_bound", TABLE_SEARCH, "Ok((hi, matched))", "Ok((hi - start, matched))", "postcondition not satisfied"),
        ("lower_bound", TABLE_SEARCH, "Ok((hi, matched))", "Ok((hi, !matched))", "postcondition not satisfied"),
    ]),
    ("F11", "verus", "compat/verify/fori_seek.rs", set(), [
        ("rebuild", SEEK_BLOCK, "prefix > key.len()", "prefix >= key.len()", "postcondition not satisfied"),
        ("rebuild", SEEK_BLOCK, "suffix.len()) > 65536", "suffix.len()) >= 65536", "postcondition not satisfied"),
        ("rebuild", SEEK_BLOCK, "key.truncate(prefix);", "key.truncate(0);", "postcondition not satisfied"),
        ("rebuild", SEEK_BLOCK, "key.extend_from_slice(suffix);", "let _ = suffix;", "postcondition not satisfied"),
        ("rebuild", SEEK_BLOCK, "        return false;", "        key.clear(); return false;", "postcondition not satisfied"),
        ("records_end", SEEK_BLOCK, "if count == 0", "if count == 1", "postcondition not satisfied"),
        ("records_end", SEEK_BLOCK, "count.checked_mul(3)?", "count.checked_mul(2)?", "postcondition not satisfied"),
        ("restart", SEEK_BLOCK, "offset.checked_sub(base)?", "offset", "postcondition not satisfied"),
        ("restart", SEEK_BLOCK, "None => pos == 0", "None => true", "postcondition not satisfied"),
        ("restart", SEEK_BLOCK, "Some(old) => old < pos", "Some(old) => old <= pos", "postcondition not satisfied"),
        ("restart", SEEK_BLOCK, "ordered && pos < end", "ordered && pos <= end", "postcondition not satisfied"),
        ("restart", SEEK_BLOCK, "body.get(pos) == Some(&0)", "true", "postcondition not satisfied"),
        ("descend", SEEK_BLOCK, "if child >= *pos", "if child > *pos",
         r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("descend", SEEK_BLOCK, "if child >= *pos", "if child >= *pos || child == 0", "postcondition not satisfied"),
        ("descend", SEEK_BLOCK, "!matches!(compare(), Ordering::Less)", "matches!(compare(), Ordering::Greater)",
         "postcondition not satisfied"),
        ("descend", SEEK_BLOCK, "if selected {", "if !selected {", "postcondition not satisfied"),
        ("descend", SEEK_BLOCK, "*pos = child;", "*pos = 0;", "postcondition not satisfied"),
    ]),
    ("F12", "verus", "compat/verify/fori_cache.rs", set(), [
        ("invalidate", CACHE_DECISION, "    *valid = None;", "    let _ = valid;", "postcondition not satisfied"),
        ("invalidate", CACHE_DECISION, "    *valid = None;\n    let (i, rest) = find(children.as_slice())?;",
         "    let (i, rest) = find(children.as_slice())?;\n    *valid = None;", "postcondition not satisfied"),
        ("invalidate", CACHE_DECISION, "return Some((i, path));", "return None;", "postcondition not satisfied"),
        ("invalidate", CACHE_DECISION, "return Some((i, path));", "return Some((0, path));", "postcondition not satisfied"),
        ("invalidate", CACHE_DECISION, "return Some((i, path));", "children.remove(i); return Some((i, path));",
         "postcondition not satisfied"),
        ("invalidate", CACHE_DECISION, "children.remove(i);", "let _ = i;", "postcondition not satisfied"),
        ("invalidate", CACHE_DECISION, "children.remove(i);", "children.remove(0);", "postcondition not satisfied"),
        ("covers", CACHE_DECISION, "first.checked_add(count) else { return Ok(false)",
         "first.checked_add(count) else { return Ok(true)", "postcondition not satisfied"),
        ("covers", CACHE_DECISION, "count > 0 && end <= total && inside", "count == 0 || end <= total && inside",
         "postcondition not satisfied"),
        ("covers", CACHE_DECISION, "end <= total && inside", "end < total && inside", "postcondition not satisfied"),
        ("covers", CACHE_DECISION, "inside(end - 1)?", "inside(first)?",
         r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("covers", CACHE_DECISION, "(end == total || !inside(end)?)", "true", "postcondition not satisfied"),
        ("covers", CACHE_DECISION, "end == total || !inside(end)?", "end == total || inside(end)?",
         "postcondition not satisfied"),
        ("covers", CACHE_DECISION, "end == total || !inside(end)?", "!inside(end)? || end == total",
         r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("covers", CACHE_DECISION, "inside(end - 1)?", "matches!(inside(end - 1), Ok(true))",
         "postcondition not satisfied"),
    ]),
    ("F13", "verus", "compat/verify/fori_paint.rs", set(), [
        ("joined", PAINT, "if self as u8 == other as u8", "if self as u8 != other as u8", "postcondition not satisfied"),
        ("joined", PAINT, "|| matches!(other, Self::Older)", "", "postcondition not satisfied"),
        ("joined", PAINT, "matches!(self, Self::Older) || ", "", "postcondition not satisfied"),
        ("joined", PAINT, "            Self::Common\n", "            self\n", "postcondition not satisfied"),
        ("parents", PAINT, "if matches!(self, Self::Common)", "if matches!(self, Self::Older)",
         "postcondition not satisfied"),
        ("parents", PAINT, "matches!(goal, Goal::First)", "!matches!(goal, Goal::Counts)", "postcondition not satisfied"),
        ("parents", PAINT, "&& generation < ceiling;", "&& generation <= ceiling;", "postcondition not satisfied"),
        ("parents", PAINT, "then_some(Self::Older)", "then_some(Self::Common)", "postcondition not satisfied"),
        ("parents", PAINT, "(false, Some(self))", "(false, Some(Self::Older))", "postcondition not satisfied"),
        ("stop", PAINT, "if common == 0 {", "if common <= 1 {", "postcondition not satisfied"),
        ("stop", PAINT, "if left == 0 && right == 0 {", "if left == 0 || right == 0 {", "postcondition not satisfied"),
        ("stop", PAINT, "if generation < ceiling ||", "if generation <= ceiling ||", "postcondition not satisfied"),
        ("stop", PAINT, "!matches!(self, Self::Counts) && live <= 1", "live <= 1", "postcondition not satisfied"),
        ("stop", PAINT, "&& live <= 1) {", "&& live <= 2) {", "postcondition not satisfied"),
        ("stop", PAINT, "else if !matches!(self, Self::Counts) && generation < ceiling", "else if generation < ceiling",
         "postcondition not satisfied"),
        ("stop", PAINT, "generation < ceiling && (left", "generation <= ceiling && (left", "postcondition not satisfied"),
    ]),
    ("F14", "verus", "compat/verify/fori_region.rs", set(), [
        ("extend", MERGE_REGION, "if edit.start > *end", "if edit.start >= *end", "postcondition not satisfied"),
        ("extend", MERGE_REGION, "if edit.start > *end", "if edit.end > *end", "postcondition not satisfied"),
        ("extend", MERGE_REGION, "return false;", "return true;", "postcondition not satisfied"),
        ("extend", MERGE_REGION, "(*end).max(edit.end)", "edit.end", "postcondition not satisfied"),
        ("extend", MERGE_REGION, "(*end).max(edit.end)", "(*end).max(edit.start)", "postcondition not satisfied"),
        ("project", MERGE_REGION, "let start = cursor + (base.start - prev);", "let start = cursor;",
         "postcondition not satisfied"),
        ("project", MERGE_REGION, "let start = cursor + (base.start - prev);", "let start = base.start - prev;",
         "postcondition not satisfied"),
        ("project", MERGE_REGION, "=> new_end + (base.end - old_end)", "=> new_end", "postcondition not satisfied"),
        ("project", MERGE_REGION, "=> new_end + (base.end - old_end)", "=> start + (base.end - old_end)",
         "postcondition not satisfied"),
        ("project", MERGE_REGION, "None => start + (base.end - base.start)", "None => start",
         "postcondition not satisfied"),
        ("project", MERGE_REGION, "None => start + (base.end - base.start)", "None => cursor + (base.end - base.start)",
         "postcondition not satisfied"),
        ("absolute", MERGE_REGION, "block.start + part.start..", "part.start..", "postcondition not satisfied"),
        ("absolute", MERGE_REGION, "..block.start + part.end", "..block.start + part.start", "postcondition not satisfied"),
        ("absolute", MERGE_REGION, "..block.start + part.end", "..block.end", "postcondition not satisfied"),
    ]),
    ("F15", "verus", "compat/verify/fori_operand.rs", set(), [
        ("selected", DELTA_OPERAND, "if !present {", "if present {", "postcondition not satisfied"),
        ("selected", DELTA_OPERAND, "return Some((0, input));", "return Some((1, input));", "postcondition not satisfied"),
        ("selected", DELTA_OPERAND, "if !present {", "if !present || input.is_empty() {",
         "postcondition not satisfied"),
        ("selected", DELTA_OPERAND, "Some((byte, rest))", "Some((byte, input))", "postcondition not satisfied"),
        ("field", DELTA_OPERAND, "selected(input, mask & 1 != 0)", "selected(input, true)", "postcondition not satisfied"),
        ("field", DELTA_OPERAND, "selected(input, mask & 2 != 0)", "selected(input, mask & 4 != 0)",
         "postcondition not satisfied"),
        ("field", DELTA_OPERAND, "selected(input, mask & 4 != 0)", "selected(input, mask & 2 != 0)",
         "postcondition not satisfied"),
        ("field", DELTA_OPERAND, "selected(input, mask & 8 != 0)", "selected(input, false)", "postcondition not satisfied"),
        ("field", DELTA_OPERAND, "u32::from(b) * 0x100 +", "u32::from(b) +", "postcondition not satisfied"),
        ("field", DELTA_OPERAND, "u32::from(c) * 0x10000", "u32::from(c) * 0x100", "postcondition not satisfied"),
        ("field", DELTA_OPERAND, "u32::from(d) * 0x1000000", "u32::from(d) * 0x10000", "postcondition not satisfied"),
        ("field", DELTA_OPERAND, "Some((value as usize, rest))", "Some((value as usize, input))",
         "postcondition not satisfied"),
        ("decode", DELTA_OPERAND, "field(input, masks.0)?", "field(input, masks.1)?", "postcondition not satisfied"),
        ("decode", DELTA_OPERAND, "field(input, masks.1)?", "field(input, masks.0)?", "postcondition not satisfied"),
        ("decode", DELTA_OPERAND, "Some((offset, count, rest))", "Some((count, offset, rest))", "postcondition not satisfied"),
        ("decode", DELTA_OPERAND, "Some((offset, count, rest))", "Some((offset, count, input))", "postcondition not satisfied"),
    ]),
    ("F16", "verus", "compat/verify/fori_header.rs", set(), [
        ("size", DELTA_HEADER, "let mut shift = 7u32;", "let mut shift = 8u32;", "invariant not satisfied before loop"),
        ("size", DELTA_HEADER, "*input = tail;", "let _ = tail;", "postcondition not satisfied"),
        ("size", DELTA_HEADER, "u64::from(first & 127)", "u64::from(first & 63)", "postcondition not satisfied"),
        ("size", DELTA_HEADER, "if first < 128 {", "if first <= 128 {", "postcondition not satisfied"),
        ("size", DELTA_HEADER, "*input = rest;", "let _ = rest;", "postcondition not satisfied"),
        ("size", DELTA_HEADER, "if shift == 63 && part > 1", "if shift == 63 && part > 0", "postcondition not satisfied"),
        ("size", DELTA_HEADER, "if shift == 63 && part > 1", "if shift == 63 && part > 2", "postcondition not satisfied"),
        ("size", DELTA_HEADER, "if shift == 63 && part > 1", "if shift >= 56 && part > 1", "postcondition not satisfied"),
        ("size", DELTA_HEADER, "return None;", "return Some(value);", "postcondition not satisfied"),
        ("size", DELTA_HEADER, "value |= u64::from", "value = u64::from", "postcondition not satisfied"),
        ("size", DELTA_HEADER, "u64::from(part & 127)", "u64::from(part & 63)", "postcondition not satisfied"),
        ("size", DELTA_HEADER, "u64::from(part & 127) << shift", "u64::from(part & 127)", "postcondition not satisfied"),
        ("size", DELTA_HEADER, "if part < 128 {", "if part <= 128 {", "postcondition not satisfied"),
        ("size", DELTA_HEADER, "if part < 128 {", "if part < 127 {", "invariant not satisfied at end of loop body"),
        ("size", DELTA_HEADER, "shift += 7;", "shift += 6;", "invariant not satisfied at end of loop body"),
        ("sizes", DELTA_HEADER, "let target = size(input)?;", "let target = source;", "postcondition not satisfied"),
        ("sizes", DELTA_HEADER, "Some((source, target))", "Some((target, source))", "postcondition not satisfied"),
        ("sizes", DELTA_HEADER, "Some((source, target))", "None", "postcondition not satisfied"),
    ]),
    ("F17", "verus", "compat/verify/fori_name.rs", set(), [
        ("path", INDEX_NAME, "names.split_at_checked(start)", "names.split_at_checked(0)", "postcondition not satisfied"),
        ("path", INDEX_NAME, "tail.split_at_checked(len)", "tail.split_at_checked(start)", "postcondition not satisfied"),
        ("path", INDEX_NAME, "    Some(name)", "    Some(tail)", "postcondition not satisfied"),
        ("expanded", INDEX_NAME, "keep.checked_add(suffix)", "keep.checked_add(0)", "postcondition not satisfied"),
        ("expanded", INDEX_NAME, "len > limit.saturating_sub(used)", "len >= limit.saturating_sub(used)",
         "postcondition not satisfied"),
        ("expanded", INDEX_NAME, "len > limit.saturating_sub(used)", "len > limit", "postcondition not satisfied"),
        ("expanded", INDEX_NAME, "return Err(Failure::Limit);", "return Err(Failure::Invalid);", "postcondition not satisfied"),
        ("expanded", INDEX_NAME, "used.checked_sub(previous)", "used.checked_sub(keep)", "postcondition not satisfied"),
        ("expanded", INDEX_NAME, "Ok((start..start + keep, len))", "Ok((start..used, len))", "postcondition not satisfied"),
        ("expanded", INDEX_NAME, "Ok((start..start + keep, len))", "Ok((start..start + keep, suffix))",
         "postcondition not satisfied"),
        ("next", INDEX_NAME, "8 - ((header + len) % 8)", "(8 - ((header + len) % 8)) % 8", "invariant not satisfied before loop"),
        ("next", INDEX_NAME, "8 - ((header + len) % 8)", "8 - (len % 8)", "postcondition not satisfied"),
        ("next", INDEX_NAME, "if padding[i] != 0", "if padding[i] == 0", "postcondition not satisfied"),
        ("next", INDEX_NAME, "if padding[i] != 0", "if padding[i] > 1", "invariant not satisfied at end of loop body"),
        ("next", INDEX_NAME, "    Some(next)", "    Some(tail)", "postcondition not satisfied"),
    ]),
    ("F18", "verus", "compat/verify/fori_varint.rs", set(), [
        ("encode", INDEX_VARINT, "if n >= 128 {", "if n > 128 {", "postcondition not satisfied"),
        ("encode", INDEX_VARINT, "encode(out, n / 128 - 1, 128);", "encode(out, n / 128, 128);",
         "postcondition not satisfied"),
        ("encode", INDEX_VARINT, "encode(out, n / 128 - 1, 128);", "encode(out, n / 128 - 1, 0);",
         "postcondition not satisfied"),
        ("encode", INDEX_VARINT, "let low = (n % 128) as u8;", "let low = (n % 64) as u8;", "postcondition not satisfied"),
        ("encode", INDEX_VARINT, "out.push(low | continuation);", "out.push(low);", "postcondition not satisfied"),
        ("encode", INDEX_VARINT, "out.push(low | continuation);", "out.push(low | 128);", "postcondition not satisfied"),
        ("decode", INDEX_VARINT, "let mut n = 0usize;", "let mut n = 1usize;", "invariant not satisfied before loop"),
        ("decode", INDEX_VARINT, "*data = rest;", "let _ = rest;", "postcondition not satisfied"),
        ("decode", INDEX_VARINT, "n.checked_mul(128)?", "n.checked_mul(127)?", "postcondition not satisfied"),
        ("decode", INDEX_VARINT, "n.checked_mul(128)?", "n.saturating_mul(128)", "postcondition not satisfied"),
        ("decode", INDEX_VARINT, "usize::from(byte & 127)", "usize::from(byte & 63)", "postcondition not satisfied"),
        ("decode", INDEX_VARINT, "if byte < 128 {", "if byte <= 128 {", "postcondition not satisfied"),
        ("decode", INDEX_VARINT, "if byte < 128 {", "if byte < 127 {", "invariant not satisfied at end of loop body"),
        ("decode", INDEX_VARINT, "return Some(n);", "return None;", "postcondition not satisfied"),
        ("decode", INDEX_VARINT, "n = n.checked_add(1)?;", "n = n.checked_add(0)?;", "invariant not satisfied at end of loop body"),
        ("decode", INDEX_VARINT, "n = n.checked_add(1)?;", "n = n.saturating_add(1);", "invariant not satisfied at end of loop body"),
        ("common", INDEX_COMPRESS, "    if restart {", "    if !restart {", "postcondition not satisfied"),
        ("common", INDEX_COMPRESS, "return 0;", "return previous.len();", "postcondition not satisfied"),
        ("common", INDEX_COMPRESS, "previous.len().min(path.len())", "previous.len().max(path.len())", "invariant not satisfied before loop"),
        ("common", INDEX_COMPRESS, "let mut n = 0;", "let mut n = 1;", "invariant not satisfied before loop"),
        ("common", INDEX_COMPRESS, "while n < end", "while n <= end", "precondition not met: index in bounds for this access"),
        ("common", INDEX_COMPRESS, "previous[n] == path[n]", "previous[n] != path[n]", "assertion failed"),
        ("common", INDEX_COMPRESS, "n += 1;", "n += 2;", "possible arithmetic underflow/overflow"),
        ("write", INDEX_COMPRESS, "common(previous, path, restart)", "common(previous, path, false)", "postcondition not satisfied"),
        ("write", INDEX_COMPRESS, "previous.len() - n, 0", "path.len() - n, 0", "postcondition not satisfied"),
        ("write", INDEX_COMPRESS, "previous.len() - n, 0", "previous.len(), 0", "postcondition not satisfied"),
        ("write", INDEX_COMPRESS, "previous.len() - n, 0", "previous.len() - n, 128", "postcondition not satisfied"),
        ("write", INDEX_COMPRESS, "path.split_at_checked(n)", "path.split_at_checked(previous.len())", "postcondition not satisfied"),
        ("write", INDEX_COMPRESS, "out.extend_from_slice(suffix)", "out.extend_from_slice(path)", "postcondition not satisfied"),
        ("write", INDEX_COMPRESS, "out.push(0);", "out.push(1);", "postcondition not satisfied"),
        ("write", INDEX_COMPRESS, "out.push(0);", "out.push(0); out.push(0);", "postcondition not satisfied"),
        ("write", INDEX_COMPRESS, "    Some(())", "    None", "postcondition not satisfied"),
        ("read", INDEX_COMPRESSED, "decode(data).ok_or(Failure::Invalid)", "decode(data).ok_or(Failure::Limit)", "postcondition not satisfied"),
        ("read", INDEX_COMPRESSED, "previous.checked_sub(strip)", "previous.checked_sub(0)", "postcondition not satisfied"),
        ("read", INDEX_COMPRESSED, "previous.checked_sub(strip)", "strip.checked_sub(previous)", "postcondition not satisfied"),
        ("read", INDEX_COMPRESSED, "checked_sub(strip).ok_or(Failure::Invalid)", "checked_sub(strip).ok_or(Failure::Limit)", "postcondition not satisfied"),
        ("read", INDEX_COMPRESSED, "end.ok_or(Failure::Invalid)?", "end.unwrap_or(0)", "postcondition not satisfied"),
        ("read", INDEX_COMPRESSED, "end.ok_or(Failure::Invalid)?", "end.ok_or(Failure::Limit)?", "postcondition not satisfied"),
        ("read", INDEX_COMPRESSED, "*data = rest;", "*data = tail;", "postcondition not satisfied"),
        ("read", INDEX_COMPRESSED, "*data = rest;", "*data = suffix;", "postcondition not satisfied"),
        ("read", INDEX_COMPRESSED, "expanded(used, previous, keep,", "expanded(used, keep, keep,", "postcondition not satisfied"),
        ("read", INDEX_COMPRESSED, "expanded(used, previous, keep,", "expanded(used, previous, previous,", "postcondition not satisfied"),
        ("read", INDEX_COMPRESSED, "keep, suffix.len(), limit)", "keep, tail.len(), limit)", "postcondition not satisfied"),
        ("read", INDEX_COMPRESSED, "keep, suffix.len(), limit)", "keep, suffix.len(), usize::MAX)", "postcondition not satisfied"),
        ("read", INDEX_COMPRESSED, "Ok(Parts { prefix, suffix, len })", "Ok(Parts { prefix: 0..keep, suffix, len })", "postcondition not satisfied"),
        ("read", INDEX_COMPRESSED, "Ok(Parts { prefix, suffix, len })", "Ok(Parts { prefix, suffix: tail, len })", "postcondition not satisfied"),
        ("read", INDEX_COMPRESSED, "Ok(Parts { prefix, suffix, len })", "Ok(Parts { prefix, suffix, len: suffix.len() })", "postcondition not satisfied"),
        ("read", INDEX_COMPRESSED, "len.min(4095) != expected", "len != expected", "postcondition not satisfied"),
        ("read", INDEX_COMPRESSED, "len.min(4095) != expected", "suffix.len().min(4095) != expected", "postcondition not satisfied"),
        ("read", INDEX_COMPRESSED, "len.min(4095) != expected", "keep.min(4095) != expected", "postcondition not satisfied"),
        ("read", INDEX_COMPRESSED, "len.min(4095) != expected", "len.min(4094) != expected", "postcondition not satisfied"),
        ("read", INDEX_COMPRESSED, "len.min(4095) != expected", "expected != 4095 && len != expected", "postcondition not satisfied"),
        ("read", INDEX_COMPRESSED, "len.min(4095) != expected", "len.min(4095) < expected", "postcondition not satisfied"),
        ("read", INDEX_COMPRESSED, "len.min(4095) != expected", "len.min(4095) > expected", "postcondition not satisfied"),
        ("read", INDEX_COMPRESSED, "return Err(Failure::Invalid);", "return Err(Failure::Limit);", "postcondition not satisfied"),
    ]),
    ("F19", "verus", "compat/verify/fori_bitmap.rs", set(), [
        ("pack", BITMAP_MARKER, "(literals as u64) << 33", "(literals as u64) << 32", "postcondition not satisfied"),
        ("pack", BITMAP_MARKER, "(run as u64) << 1", "(run as u64) << 2", "postcondition not satisfied"),
        ("pack", BITMAP_MARKER, "| ones as u64;", "| (!ones) as u64;", "postcondition not satisfied"),
        ("decode", BITMAP_MARKER, "((word >> 1) & 0xffff_ffff) as usize", "((word >> 1) & 0x7fff_ffff) as usize",
         "postcondition not satisfied"),
        ("decode", BITMAP_MARKER, "(word >> 33) as usize", "(word >> 34) as usize", "postcondition not satisfied"),
        ("decode", BITMAP_MARKER, "used.checked_add(run)?", "used.saturating_add(run)", "postcondition not satisfied"),
        ("decode", BITMAP_MARKER, "end.checked_add(literals)? > capacity", "end > capacity", "postcondition not satisfied"),
        ("decode", BITMAP_MARKER, "end.checked_add(literals)? > capacity", "end.checked_add(literals)? >= capacity",
         "postcondition not satisfied"),
        ("decode", BITMAP_MARKER, "literals > input.len() / 8", "literals >= input.len() / 8", "postcondition not satisfied"),
        ("decode", BITMAP_MARKER, "let size = literals * 8;", "let size = literals * 4;", "postcondition not satisfied"),
        ("decode", BITMAP_MARKER, "if word & 1 == 0 { 0 }", "if word & 1 != 0 { 0 }", "postcondition not satisfied"),
        ("decode", BITMAP_MARKER, "}, bytes, rest))", "}, bytes, input))", "postcondition not satisfied"),
        ("capacity", BITMAP_MARKER, "bits / 64 + (!bits.is_multiple_of(64)) as usize", "bits / 64", "postcondition not satisfied"),
        ("complete", BITMAP_MARKER, "marker != last || words.len()", "words.len()", "postcondition not satisfied"),
        ("complete", BITMAP_MARKER, "words.len() != capacity(bits)", "words.len() > capacity(bits)", "postcondition not satisfied"),
        ("complete", BITMAP_MARKER, "bits.is_multiple_of(64) || matches!", "matches!", "postcondition not satisfied"),
        ("complete", BITMAP_MARKER, "word >> (bits % 64) == 0)", "word >> (bits % 64) <= 1)", "postcondition not satisfied"),
    ]),
    ("F20", "verus", "compat/verify/fori_slot.rs", set(), [
        ("set", BITMAP_SLOT, "words.get(pos / 64)", "words.get(pos / 32)", "postcondition not satisfied"),
        ("set", BITMAP_SLOT, "Some(&word) if word & (1u64 << (pos % 64))",
         "Some(&word) if word & (1u64 << (pos % 63))", "postcondition not satisfied"),
        ("set", BITMAP_SLOT, "matches!(words.get", "!matches!(words.get", "postcondition not satisfied"),
        ("mark", BITMAP_SLOT, "resize(pos / 64 + 1, 0)", "resize(pos / 64, 0)", "postcondition not satisfied"),
        ("mark", BITMAP_SLOT, "resize(pos / 64 + 1, 0)", "resize(pos / 64 + 1, 1)", "postcondition not satisfied"),
        ("mark", BITMAP_SLOT, "last_mut()? |=", "last_mut()? =", "postcondition not satisfied"),
        ("mark", BITMAP_SLOT, "last_mut()? |=", "last_mut()? ^=", "postcondition not satisfied"),
        ("mark", BITMAP_SLOT, "|= 1u64 << (pos % 64)", "|= 1u64 << (pos % 63)", "postcondition not satisfied"),
        ("action", BITMAP_SLOT, "set(replaced, pos)", "set(deleted, pos)", "postcondition not satisfied"),
        ("action", BITMAP_SLOT, "(true, true) => None", "(true, true) => Some(Action::Delete)", "postcondition not satisfied"),
        ("action", BITMAP_SLOT, "(true, false) => Some(Action::Delete)", "(true, false) => Some(Action::Keep)",
         "postcondition not satisfied"),
        ("action", BITMAP_SLOT, "(false, true) => Some(Action::Replace)", "(false, true) => Some(Action::Delete)",
         "postcondition not satisfied"),
        ("action", BITMAP_SLOT, "(false, false) => Some(Action::Keep)", "(false, false) => Some(Action::Replace)",
         "postcondition not satisfied"),
        ("inherited", BITMAP_SLOT, "update.is_empty()", "base.is_empty()", "postcondition not satisfied"),
        ("inherited", BITMAP_SLOT, "then_some(base)", "then_some(&[])", "postcondition not satisfied"),
        # F68: original-slot effects and the selected output row.
        ("route", SPLIT_RECORD, "Some(Row::Add(entry))", "Some(Row::Replace(entry))", "postcondition not satisfied"),
        ("route", SPLIT_RECORD, "Some(Row::Add(entry))", "Some(Row::Skip)", "postcondition not satisfied"),
        ("route", SPLIT_RECORD, "slot::mark(deleted, pos)?;", "", "postcondition not satisfied"),
        ("route", SPLIT_RECORD, "slot::mark(replaced, pos)?;", "", "postcondition not satisfied"),
        ("route", SPLIT_RECORD, "slot::mark(deleted, pos)?;", "slot::mark(replaced, pos)?;", "precondition not satisfied"),
        ("route", SPLIT_RECORD, "slot::mark(replaced, pos)?;", "slot::mark(deleted, pos)?;", "precondition not satisfied"),
        ("route", SPLIT_RECORD, "slot::mark(deleted, pos)?;", "slot::mark(deleted, pos / 64)?;", "precondition not satisfied"),
        ("route", SPLIT_RECORD, "if changed(before, entry)", "if !changed(before, entry)", "postcondition not satisfied"),
        ("route", SPLIT_RECORD, "if changed(before, entry)", "if changed(entry, before)", r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("route", SPLIT_RECORD, "Some(Row::Replace(entry))", "Some(Row::Replace(before))", "postcondition not satisfied"),
        ("route", SPLIT_RECORD, "Some(Row::Replace(entry))", "Some(Row::Add(entry))", "postcondition not satisfied"),
        ("route", SPLIT_RECORD, "Some(Row::Replace(entry))", "None", "postcondition not satisfied"),
    ]),
    ("F21", "verus", "compat/verify/fori_dirty.rs", set(), [
        ("chunk", BITMAP_DIRTY, "len.min(64 - src % 64)", "len.min(63 - src % 64)", "postcondition not satisfied"),
        ("chunk", BITMAP_DIRTY, ".min(64 - dst % 64)", ".min(63 - dst % 64)", "postcondition not satisfied"),
        ("chunk", BITMAP_DIRTY, "let n = len.min", "let n = len.min(1).min", "postcondition not satisfied"),
        ("chunk", BITMAP_DIRTY, "let bits = (word >> (src % 64))", "let bits = (word >> (dst % 64))",
         "postcondition not satisfied"),
        ("chunk", BITMAP_DIRTY, "u64::MAX >> (64 - n)", "u64::MAX << (64 - n)", "postcondition not satisfied"),
        ("merge", BITMAP_DIRTY, "*last |= payload << (dst % 64);", "*last |= payload;", "assertion failed"),
        ("merge", BITMAP_DIRTY, "if payload != 0 {", "if payload > 1 {",  "postcondition not satisfied"),
        ("merge", BITMAP_DIRTY, "resize(dst / 64 + 1, 0)", "resize(dst / 64, 0)", "postcondition not satisfied"),
        ("merge", BITMAP_DIRTY, "resize(dst / 64 + 1, 0)", "resize(dst / 64 + 1, 1)", "assertion failed"),
        ("merge", BITMAP_DIRTY, "*last |= payload", "*last = payload", "assertion failed"),
        ("merge", BITMAP_DIRTY, "*last |= payload", "*last ^= payload", "assertion failed"),
        ("copy", BITMAP_DIRTY, "while left > 0", "while left > 1", "postcondition not satisfied"),
        ("copy", BITMAP_DIRTY, "input.get(from / 64)", "input.get(to / 64)", "assertion failed"),
        ("copy", BITMAP_DIRTY, "chunk(word, from, to, left)", "chunk(word, to, from, left)", "assertion failed"),
        ("copy", BITMAP_DIRTY, "merge(words, to, bits);", "merge(words, to, 0);", "assertion failed"),
        ("copy", BITMAP_DIRTY, "from += n;", "from += n / 2;", "invariant not satisfied at end of loop body"),
        ("copy", BITMAP_DIRTY, "to += n;", "to += n / 2;", "invariant not satisfied at end of loop body"),
    ]),
    ("F22", "verus", "compat/verify/fori_monitor.rs", set(), [
        ("owns", BITMAP_EVIDENCE, "owner == image && pos < count\n}", "pos < count\n}", "postcondition not satisfied"),
        ("owns", BITMAP_EVIDENCE, "pos < count\n}", "pos <= count\n}", "postcondition not satisfied"),
        ("applies", BITMAP_EVIDENCE, "owner == image && count == rows\n}", "count == rows\n}", "postcondition not satisfied"),
        ("applies", BITMAP_EVIDENCE, "count == rows\n}", "count >= rows\n}", "postcondition not satisfied"),
        ("inherit", BITMAP_EVIDENCE, "words.len().min(before.len())", "words.len().min(before.len()).min(1)",
         "postcondition not satisfied"),
        ("inherit", BITMAP_EVIDENCE, "let mut i = n;", "let mut i = words.len();", "invariant not satisfied before loop"),
        ("inherit", BITMAP_EVIDENCE, "words[i] = 0;", "words[i] = 1;", "invariant not satisfied at end of loop body"),
        ("inherit", BITMAP_EVIDENCE, "words[..n].copy_from_slice(&before[..n]);", "", "postcondition not satisfied"),
        ("update", BITMAP_EVIDENCE, "get_mut(pos / 64)", "get_mut(pos / 32)", "postcondition not satisfied"),
        ("update", BITMAP_EVIDENCE, "let mask = 1u64 << (pos % 64)", "let mask = 1u64 << (pos % 63)",
         "postcondition not satisfied"),
        ("update", BITMAP_EVIDENCE, "if dirty {\n        *word", "if !dirty {\n        *word", "postcondition not satisfied"),
        ("update", BITMAP_EVIDENCE, "*word |= mask;", "*word = mask;", "postcondition not satisfied"),
        ("update", BITMAP_EVIDENCE, "*word |= mask;", "*word ^= mask;", "postcondition not satisfied"),
        ("update", BITMAP_EVIDENCE, "*word &= !mask;", "*word &= mask;", "postcondition not satisfied"),
        ("update", BITMAP_EVIDENCE, "*word &= !mask;", "*word = 0;", "postcondition not satisfied"),
        ("update", BITMAP_EVIDENCE, "Some(())\n}", "None\n}", "postcondition not satisfied"),
    ]),
    ("F23", "verus", "compat/verify/fori_event.rs", set(), [
        ("charge", MONITOR_EVENT, "if exact <= *remaining", "if exact < *remaining", "postcondition not satisfied"),
        ("charge", MONITOR_EVENT, "below <= *remaining - exact", "below < *remaining - exact", "postcondition not satisfied"),
        ("charge", MONITOR_EVENT, "below <= *remaining - exact", "below <= *remaining", "possible arithmetic underflow/overflow"),
        ("charge", MONITOR_EVENT, "*remaining -= exact + below;", "*remaining -= exact;", "postcondition not satisfied"),
        ("charge", MONITOR_EVENT, "*remaining -= exact + below;", "*remaining -= below;", "postcondition not satisfied"),
        ("charge", MONITOR_EVENT, "return true;", "return false;", "postcondition not satisfied"),
        ("charge", MONITOR_EVENT, "*words = baseline(count);", "", "postcondition not satisfied"),
        ("charge", MONITOR_EVENT, "*words = baseline(count);", "*words = baseline(0);", "postcondition not satisfied"),
        ("charge", MONITOR_EVENT, "false\n}", "true\n}", "postcondition not satisfied"),
        ("prefix", MONITOR_EVENT, "split_at_checked(len)", "split_at_checked(0)", "postcondition not satisfied"),
        ("prefix", MONITOR_EVENT, "None | Some(b'/')", "Some(b'/')", "postcondition not satisfied"),
        ("prefix", MONITOR_EVENT, "Some(b'/')", "Some(b'.')", "postcondition not satisfied"),
        ("prefix", MONITOR_EVENT, "then_some(head)", "then_some(tail)", "postcondition not satisfied"),
        ("baseline", MONITOR_EVENT, "vec![u64::MAX;", "vec![0u64;", "postcondition not satisfied"),
        ("baseline", MONITOR_EVENT, "crate::bitmap::marker::capacity(count)", "count / 64", "postcondition not satisfied"),
        ("baseline", MONITOR_EVENT, "*last >>= 64 - count % 64;", "*last <<= 64 - count % 64;", "postcondition not satisfied"),
        ("baseline", MONITOR_EVENT, "*last >>= 64 - count % 64;", "*last >>= count % 64;", "postcondition not satisfied"),
    ]),
    ("F24", "verus", "compat/verify/fori_cursor.rs", set(), [
        ("seek", INDEX_CURSOR, "if target > count", "if target >= count", "postcondition not satisfied"),
        ("seek", INDEX_CURSOR, "return false;", "*position = count; return false;", "postcondition not satisfied"),
        ("seek", INDEX_CURSOR, "return false;", "return true;", "postcondition not satisfied"),
        ("seek", INDEX_CURSOR, "*position = target;", "*position = count;", "postcondition not satisfied"),
        ("advance", INDEX_CURSOR, "if *position == count", "if *position <= count", "postcondition not satisfied"),
        ("advance", INDEX_CURSOR, "return Ok(None);", "*position = 0; return Ok(None);", "postcondition not satisfied"),
        ("advance", INDEX_CURSOR, "read(*position)?", "read(0)?",
         r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("advance", INDEX_CURSOR, "let row = read(*position)?;\n    *position += 1;",
         "let result = read(*position);\n    *position += 1;\n    let row = result?;", "postcondition not satisfied"),
        ("advance", INDEX_CURSOR, "*position += 1;", "*position = count;", "postcondition not satisfied"),
        ("advance", INDEX_CURSOR, "Ok(Some(row))\n}", "Ok(None)\n}", "postcondition not satisfied"),
        ("exact", INDEX_CURSOR, "actual == stage && same_path()", "actual == stage", "postcondition not satisfied"),
        ("exact", INDEX_CURSOR, "actual == stage && same_path()", "actual == stage && !same_path()", "postcondition not satisfied"),
        ("exact", INDEX_CURSOR, "actual == stage && same_path()", "same_path() && actual == stage",
         r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
    ]),
    ("F25", "verus", "compat/verify/fori_bounds.rs", set(), [
        ("before", INDEX_BOUNDS, "matches!(order, Ordering::Less)", "matches!(order, Ordering::Greater)",
         "postcondition not satisfied"),
        ("before", INDEX_BOUNDS, "matches!(order, Ordering::Equal)", "true", "postcondition not satisfied"),
        ("before", INDEX_BOUNDS, "& (actual < stage)", "& (actual <= stage)", "postcondition not satisfied"),
        ("before", INDEX_BOUNDS, "& (actual < stage)", "& (stage < actual)", "postcondition not satisfied"),
        ("directory", INDEX_BOUNDS, "split_at(n.min(name.len()))", "split_at(0)",
         r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("directory", INDEX_BOUNDS, "None => Ordering::Less", "None => Ordering::Equal", "postcondition not satisfied"),
        ("directory", INDEX_BOUNDS, "byte < b'/'", "byte <= b'/'", "postcondition not satisfied"),
        ("directory", INDEX_BOUNDS, "Some(&b'/') if tail.len() == 1", "Some(&b'/')", "postcondition not satisfied"),
        ("directory", INDEX_BOUNDS, "Some(&b'/') if tail.len() == 1", "Some(_) if tail.len() == 1", "postcondition not satisfied"),
        ("directory", INDEX_BOUNDS, "Some(_) => Ordering::Greater", "Some(_) => Ordering::Less", "postcondition not satisfied"),
        ("directory", INDEX_BOUNDS, "order => order,", "_ => Ordering::Less,", "postcondition not satisfied"),
        ("below", INDEX_BOUNDS, "Some(b'/')", "Some(b'.')", r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("below", INDEX_BOUNDS, "&& matches(&name[..n])", "&& !matches(&name[..n])", "postcondition not satisfied"),
        ("below", INDEX_BOUNDS, "&& matches(&name[..n])", "&& matches(name)",
         r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
    ]),
    ("F26", "verus", "compat/verify/fori_validate.rs", set(), [
        ("stage", INDEX_VALIDATE, "((flags >> 12) & 3) as u8", "((flags >> 11) & 3) as u8", "postcondition not satisfied"),
        ("stage", INDEX_VALIDATE, "((flags >> 12) & 3) as u8", "((flags >> 12) & 1) as u8", "postcondition not satisfied"),
        ("ordered", INDEX_VALIDATE, "Ordering::Less => true", "Ordering::Less => false", "postcondition not satisfied"),
        ("ordered", INDEX_VALIDATE, "Ordering::Greater => false", "Ordering::Greater => true", "postcondition not satisfied"),
        ("ordered", INDEX_VALIDATE, "(stage(old) != 0) & ", "", "postcondition not satisfied"),
        ("ordered", INDEX_VALIDATE, "stage(old) < stage(current)", "stage(old) <= stage(current)", "postcondition not satisfied"),
        ("separator", INDEX_VALIDATE, "if byte == 0 || at == start", "if at == start", "postcondition not satisfied"),
        ("separator", INDEX_VALIDATE, "if byte == 0 || at == start", "if byte == 0", "postcondition not satisfied"),
        ("separator", INDEX_VALIDATE, "if depth >= 128", "if depth > 128", "postcondition not satisfied"),
        ("separator", INDEX_VALIDATE, "if depth >= 128", "if depth >= 127", "postcondition not satisfied"),
        ("separator", INDEX_VALIDATE, "return Err(Failure::Depth);", "return Err(Failure::Invalid);", "postcondition not satisfied"),
        ("separator", INDEX_VALIDATE, "Ok(at + 1)", "Ok(at)", "postcondition not satisfied"),
        ("sparse", INDEX_VALIDATE, "if mode == 0o040000", "if mode != 0o040000", "postcondition not satisfied"),
        ("sparse", INDEX_VALIDATE, "(extra & 0x4000 != 0 && stage", "(extra & 0x2000 != 0 && stage", "postcondition not satisfied"),
        ("sparse", INDEX_VALIDATE, "stage == 0 && slash).then_some", "slash).then_some", "postcondition not satisfied"),
        ("sparse", INDEX_VALIDATE, "&& slash).then_some(true)", ").then_some(true)", "postcondition not satisfied"),
        ("sparse", INDEX_VALIDATE, "(!slash).then_some(false)", "Some(false)", "postcondition not satisfied"),
    ]),
    ("F27", "verus", "compat/verify/fori_stack.rs", set(), [
        ("open", INDEX_STACK, "active.push(dirs.len());", "active.push(active.len());", "postcondition not satisfied"),
        ("open", INDEX_STACK, "active.push(dirs.len());", "active.push(pos as usize);", "postcondition not satisfied"),
        ("open", INDEX_STACK, "dirs.push(Directory { first: pos", "dirs.push(Directory { first: count", "postcondition not satisfied"),
        ("open", INDEX_STACK, "end: count, len });", "end: pos, len });", "postcondition not satisfied"),
        ("open", INDEX_STACK, "end: count, len });", "end: count, len: pos });", "postcondition not satisfied"),
        ("close", INDEX_STACK, "else { return Some(0) }", "else { return None }", "postcondition not satisfied"),
        ("close", INDEX_STACK, "else { return Some(0) }", "else { return Some(1) }", "postcondition not satisfied"),
        ("close", INDEX_STACK, "let d = dirs.get_mut(i)?;", "let d = dirs.get_mut(0)?;", "postcondition not satisfied"),
        ("close", INDEX_STACK, "let n = d.len as usize;", "let n = d.first as usize;", "postcondition not satisfied"),
        ("close", INDEX_STACK, "if shared(n)", "if !shared(n)", "postcondition not satisfied"),
        ("close", INDEX_STACK, "return Some(n);", "return Some(0);", "postcondition not satisfied"),
        ("close", INDEX_STACK, "d.end = pos;", "d.end = d.first;", "invariant not satisfied at end of loop body"),
        ("close", INDEX_STACK, "d.end = pos;", "d.first = pos;", "invariant not satisfied at end of loop body"),
        ("close", INDEX_STACK, "d.end = pos;", "d.len = pos;", "invariant not satisfied at end of loop body"),
        ("close", INDEX_STACK, "active.pop();", "active.clear();", "assertion failed"),
    ]),
    ("F28", "verus", "compat/verify/fori_prefix.rs", set(), [
        ("reuse", INDEX_PREFIX, "if prefix != 0 && !shared(prefix)", "if prefix > 1 && !shared(prefix)", "postcondition not satisfied"),
        ("reuse", INDEX_PREFIX, "if prefix != 0 && !shared(prefix)", "if !shared(prefix)", r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("reuse", INDEX_PREFIX, "&& !shared(prefix)", "&& shared(prefix)", "postcondition not satisfied"),
        ("reuse", INDEX_PREFIX, "!shared(prefix)", "!shared(*depth)", r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("reuse", INDEX_PREFIX, "*depth = 0;", "*depth = 1;", "postcondition not satisfied"),
        ("reuse", INDEX_PREFIX, "return 0;", "return prefix;", "postcondition not satisfied"),
        ("reuse", INDEX_PREFIX, "    prefix\n}", "    0\n}", "postcondition not satisfied"),
        ("overlap", INDEX_PREFIX, "sparse && matches!", "!sparse && matches!", r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("overlap", INDEX_PREFIX, "matches!(prev.last()", "matches!(prev.first()", r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("overlap", INDEX_PREFIX, "Some(b'/')", "Some(b'.')", r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("overlap", INDEX_PREFIX, "&& starts()", "&& !starts()", "postcondition not satisfied"),
        ("overlap", INDEX_PREFIX, "&& starts()", "&& false", "postcondition not satisfied"),
        ("overlap", INDEX_PREFIX, "&& starts()", "&& true", "postcondition not satisfied"),
    ]),
    ("F29", "verus", "compat/verify/fori_extension.rs", set(), [
        ("payload", INDEX_EXTENSION, "let start = body - data.len();", "let start = data.len();", "postcondition not satisfied"),
        ("payload", INDEX_EXTENSION, "data.split_at_checked(len)?", "data.split_at_checked(0)?", "postcondition not satisfied"),
        ("payload", INDEX_EXTENSION, "let (_, rest) = data.split_at_checked", "let (rest, _) = data.split_at_checked", "postcondition not satisfied"),
        ("payload", INDEX_EXTENSION, "*data = rest;", "", "postcondition not satisfied"),
        ("payload", INDEX_EXTENSION, "Some(start..body - rest.len())", "Some(start..body)", "postcondition not satisfied"),
        ("payload", INDEX_EXTENSION, "Some(start..body - rest.len())", "Some(start..rest.len())", "postcondition not satisfied"),
        ("admit", INDEX_EXTENSION, "if unnamed && link.is_none() || sparse", "if sparse", "postcondition not satisfied"),
        ("admit", INDEX_EXTENSION, "|| sparse && sdir.is_none()", "", "postcondition not satisfied"),
        ("admit", INDEX_EXTENSION, "if unnamed && link.is_none()", "if unnamed && sdir.is_none()", "postcondition not satisfied"),
        ("admit", INDEX_EXTENSION, "if !data.is_empty()", "if data.is_empty()", "postcondition not satisfied"),
        ("admit", INDEX_EXTENSION, "return Err(Failure::SparsePayload);", "return Err(Failure::Invalid);", "postcondition not satisfied"),
        ("admit", INDEX_EXTENSION, "data.len() < width", "data.len() <= width", "postcondition not satisfied"),
        ("admit", INDEX_EXTENSION, "data.len() < width", "data.len() < 20", "postcondition not satisfied"),
        ("admit", INDEX_EXTENSION, "Some(_) => Ok(false)", "Some(_) => Ok(true)", "postcondition not satisfied"),
        ("admit", INDEX_EXTENSION, "None => Ok(true)", "None => Ok(false)", "postcondition not satisfied"),
    ]),
    ("F30", "verus", "compat/verify/fori_link.rs", set(), [
        ("parts", INDEX_LINK, "data.split_at_checked(width)", "data.split_at_checked(20)", "postcondition not satisfied"),
        ("parts", INDEX_LINK, "data.split_at_checked(width)", "data.split_at_checked(data.len())", "postcondition not satisfied"),
        ("parts", INDEX_LINK, "data.split_at_checked(width)", "Some((data, data))", "postcondition not satisfied"),
        ("accepts", INDEX_LINK, "equal && !nested()", "equal && nested()", "postcondition not satisfied"),
        ("accepts", INDEX_LINK, "equal && !nested()", "!nested()", r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("accepts", INDEX_LINK, "equal && !nested()", "equal", "postcondition not satisfied"),
        ("maps", INDEX_LINK, "if input.is_empty()", "if !input.is_empty()", "postcondition not satisfied"),
        ("maps", INDEX_LINK, "return Ok(Some((Vec::new(), Vec::new())));", "return Ok(None);", "postcondition not satisfied"),
        ("maps", INDEX_LINK, "read(rest)?", "read(input)?", "postcondition not satisfied"),
        ("maps", INDEX_LINK, "if !tail.is_empty()", "if tail.is_empty()", "postcondition not satisfied"),
        ("maps", INDEX_LINK, "if !tail.is_empty()", "if !rest.is_empty()", "postcondition not satisfied"),
        ("maps", INDEX_LINK, "return Ok(None);", "return Ok(Some((deleted, replaced)));", "postcondition not satisfied"),
        ("maps", INDEX_LINK, "Ok(Some((deleted, replaced)))", "Ok(Some((replaced, deleted)))", "postcondition not satisfied"),
        ("maps", INDEX_LINK, "Ok(Some((deleted, replaced)))", "Ok(Some((Vec::new(), replaced)))", "postcondition not satisfied"),
        ("maps", INDEX_LINK, "Ok(Some((deleted, replaced)))", "Ok(Some((deleted, Vec::new())))", "postcondition not satisfied"),
    ]),
    ("F31", "verus", "compat/verify/fori_merge.rs", set(), [
        ("addition_first", INDEX_MERGE, "Ordering::Less => Some(true)", "Ordering::Less => Some(false)", "postcondition not satisfied"),
        ("addition_first", INDEX_MERGE, "Ordering::Greater => Some(false)", "Ordering::Greater => Some(true)", "postcondition not satisfied"),
        ("addition_first", INDEX_MERGE, "if added == base => None", "if added == base => Some(false)", "postcondition not satisfied"),
        ("addition_first", INDEX_MERGE, "if added == base => None", "if added == base => Some(true)", "postcondition not satisfied"),
        ("addition_first", INDEX_MERGE, "if added == base => None", "if added <= base => None", "postcondition not satisfied"),
        ("addition_first", INDEX_MERGE, "Some(added < base)", "Some(added > base)", "postcondition not satisfied"),
        ("header", INDEX_MERGE, "if empty {", "if !empty {", "postcondition not satisfied"),
        ("header", INDEX_MERGE, "let next = if version == 2", "let next = if version == 4", "postcondition not satisfied"),
        ("header", INDEX_MERGE, "&& (intent || skip) { 3 }", "&& intent { 3 }", "postcondition not satisfied"),
        ("header", INDEX_MERGE, "&& (intent || skip) { 3 }", "&& skip { 3 }", "postcondition not satisfied"),
        ("header", INDEX_MERGE, "{ 3 } else { version }", "{ 4 } else { version }", "postcondition not satisfied"),
        ("header", INDEX_MERGE, "{ 3 } else { version }", "{ 3 } else { 2 }", "postcondition not satisfied"),
        ("header", INDEX_MERGE, "count.checked_add(1)?", "count.checked_add(2)?", "postcondition not satisfied"),
        ("header", INDEX_MERGE, "count.checked_add(1)?", "count", "postcondition not satisfied"),
        ("header", INDEX_MERGE, "count.checked_add(1)?", "count + 1", "possible arithmetic underflow/overflow"),
    ]),
    ("F32", "verus", "compat/verify/fori_frame.rs", set(), [
        ("field", INDEX_FRAME, "data.split_at_checked(4)?", "data.split_at_checked(5)?", "postcondition not satisfied"),
        ("field", INDEX_FRAME, "(bytes[0] as u32) * 0x1000000", "(bytes[0] as u32) * 0x10000", "postcondition not satisfied"),
        ("field", INDEX_FRAME, "(bytes[1] as u32)", "(bytes[2] as u32)", "postcondition not satisfied"),
        ("field", INDEX_FRAME, "bytes[3] as u32", "bytes[0] as u32", "postcondition not satisfied"),
        ("field", INDEX_FRAME, "*data = rest;\n    Some(value", "*data = bytes;\n    Some(value", "postcondition not satisfied"),
        ("read", INDEX_FRAME, "if bits > limit", "if bits >= limit", "postcondition not satisfied"),
        ("read", INDEX_FRAME, "if bits > limit || words == 0", "if words == 0", "postcondition not satisfied"),
        ("read", INDEX_FRAME, "|| words == 0 {", "{", "postcondition not satisfied"),
        ("read", INDEX_FRAME, "words.checked_mul(8)?", "words.checked_mul(4)?", "postcondition not satisfied"),
        ("read", INDEX_FRAME, "*data = rest;\n    let (trailer", "let (trailer", "postcondition not satisfied"),
        ("read", INDEX_FRAME, "rest.split_at_checked(4)?", "rest.split_at_checked(5)?", "postcondition not satisfied"),
        ("read", INDEX_FRAME, "trailer[2], trailer[3]", "trailer[3], trailer[2]", "assertion failed"),
        ("read", INDEX_FRAME, "*data = tail;", "*data = rest;", "assertion failed"),
        ("read", INDEX_FRAME, "Some(Frame { bits, words, encoded, last })", "Some(Frame { bits: words, words: bits, encoded, last })", "postcondition not satisfied"),
        ("read", INDEX_FRAME, "Some(Frame { bits, words, encoded, last })", "Some(Frame { bits, words, encoded: rest, last })", "postcondition not satisfied"),
    ]),
    ("F33", "verus", "compat/verify/fori_expand.rs", set(), [
        ("append", INDEX_EXPAND, "out.resize(end, fill);", "out.resize(end, 0);", "invariant not satisfied before loop"),
        ("append", INDEX_EXPAND, "out.resize(end, fill);", "out.resize(0, fill);", "invariant not satisfied before loop"),
        ("append", INDEX_EXPAND, "out.push(value);", "out.push(0);", "invariant not satisfied at end of loop body"),
        ("append", INDEX_EXPAND, "out.push(value);", "", "invariant not satisfied at end of loop body"),
        ("append", INDEX_EXPAND, "rest.split_at_checked(8)?", "rest.split_at_checked(4)?", "assertion failed"),
        ("append", INDEX_EXPAND, "rest = tail;", "rest = word;", "invariant not satisfied at end of loop body"),
        ("expand", INDEX_EXPAND, "let current = words - encoded.len() / 8;", "let current = 0;", "assertion failed"),
        ("expand", INDEX_EXPAND, "encoded.split_at_checked(8)?", "encoded.split_at_checked(4)?", "assertion failed"),
        ("expand", INDEX_EXPAND, "marker::decode(control, out.len()", "marker::decode(control, 0", "assertion failed"),
        ("expand", INDEX_EXPAND, "append(&mut out, end, fill, literals", "append(&mut out, end, 0, literals", "assertion failed"),
        ("expand", INDEX_EXPAND, "position = current;", "position = 0;", "invariant not satisfied at end of loop body"),
        ("expand", INDEX_EXPAND, "encoded = next;", "encoded = rest;", "invariant not satisfied at end of loop body"),
        ("expand", INDEX_EXPAND, "marker::complete(position, last,", "marker::complete(position, position,", "postcondition not satisfied"),
        ("expand", INDEX_EXPAND, "marker::complete(position, last,", "marker::complete(0, last,", "postcondition not satisfied"),
        ("expand", INDEX_EXPAND, "if !marker::complete", "if marker::complete", "postcondition not satisfied"),
        ("expand", INDEX_EXPAND, "    Some(out)\n}", "    None\n}", "postcondition not satisfied"),
        # F34: reject false negatives even when all zero-control streams still work.
        ("append", INDEX_EXPAND, "out.resize(end, fill);", "if !bytes.is_empty() { return None; } out.resize(end, fill);", "postcondition not satisfied"),
        ("append", INDEX_EXPAND, "out.push(value);", "if value == 0 { return None; } out.push(value);", "postcondition not satisfied"),
        ("append", INDEX_EXPAND, "out.push(value);", "if value == u64::MAX { return None; } out.push(value);", "postcondition not satisfied"),
        ("expand", INDEX_EXPAND, "let capacity = marker::capacity(bits);", "if bits % 64 != 0 { return None; } let capacity = marker::capacity(bits);", "postcondition not satisfied"),
        ("expand", INDEX_EXPAND, "let control = read(head)?;", "let control = read(head)?; if control != 0 { return None; }", "postcondition not satisfied"),
        ("expand", INDEX_EXPAND, "if !marker::complete", "if position > 0 && bits > 0 || !marker::complete", "postcondition not satisfied"),
        ("expand", INDEX_EXPAND, "    Some(out)\n}", "    if !out.is_empty() { return None; } Some(out)\n}", "postcondition not satisfied"),
    ]),
    ("F35", "verus", "compat/verify/fori_dispatch.rs", set(), [
        ("record", INDEX_DISPATCH, "[b'T', b'R', b'E', b'E']\n", "[b'T', b'R', b'E', b'X']\n", "postcondition not satisfied"),
        ("record", INDEX_DISPATCH, "| [b'F', b'S', b'M', b'N']", "", "postcondition not satisfied"),
        ("record", INDEX_DISPATCH, "| [b'l', b'i', b'n', b'k']", "", "postcondition not satisfied"),
        ("record", INDEX_DISPATCH, "| [b's', b'd', b'i', b'r']", "", "postcondition not satisfied"),
        ("record", INDEX_DISPATCH, "b'A'..=b'Z'", "b'B'..=b'Z'", "postcondition not satisfied"),
        ("record", INDEX_DISPATCH, "b'A'..=b'Z'", "b'A'..=b'Y'", "postcondition not satisfied"),
        ("record", INDEX_DISPATCH, "b'A'..=b'Z'", "b'A'..=b'z'", "postcondition not satisfied"),
        ("record", INDEX_DISPATCH, "_ => return false", "_ => return true", "postcondition not satisfied"),
        ("record", INDEX_DISPATCH, "rows.push(Extension { tag, payload })", "rows.push(Extension { tag, payload: 0..0 })", "postcondition not satisfied"),
        ("record", INDEX_DISPATCH, "_, _, _] => ()", "_, _, _] => rows.push(Extension { tag, payload })", "postcondition not satisfied"),
        ("first", INDEX_DISPATCH, "let mut i = 0;", "let mut i = 1;", "invariant not satisfied before loop"),
        ("first", INDEX_DISPATCH, "(row.tag[0] == tag[0]) & ", "", "postcondition not satisfied"),
        ("first", INDEX_DISPATCH, " & (row.tag[3] == tag[3])", "", "postcondition not satisfied"),
        ("first", INDEX_DISPATCH, "return Some(row);", "return None;", "postcondition not satisfied"),
        ("first", INDEX_DISPATCH, "return Some(row);", "return rows.last();", "postcondition not satisfied"),
        ("first", INDEX_DISPATCH, "i += 1;", "return None;", "postcondition not satisfied"),
    ]),
    ("F36", "verus", "compat/verify/fori_sections.rs", set(), [
        ("read", INDEX_SECTIONS, "while !data.is_empty()", "while data.len() >= 8", "postcondition not satisfied"),
        ("read", INDEX_SECTIONS, "data.split_at_checked(8)", "data.split_at_checked(9)", "postcondition not satisfied"),
        ("read", INDEX_SECTIONS, "split_at_checked(8).ok_or(Failure::Truncated)", "split_at_checked(8).ok_or(Failure::Mandatory)", "postcondition not satisfied"),
        ("read", INDEX_SECTIONS, "header[0], header[1]", "header[1], header[0]", "assertion failed"),
        ("read", INDEX_SECTIONS, "header[2], header[3]", "header[2], header[4]", "assertion failed"),
        ("read", INDEX_SECTIONS, "(header[4] as u32) * 0x1000000", "0u32", "assertion failed"),
        ("read", INDEX_SECTIONS, "(header[5] as u32) * 0x10000", "(header[5] as u32) * 0x100", "assertion failed"),
        ("read", INDEX_SECTIONS, "(header[6] as u32) * 0x100", "header[6] as u32", "assertion failed"),
        ("read", INDEX_SECTIONS, "+ header[7] as u32", "+ header[6] as u32", "assertion failed"),
        ("read", INDEX_SECTIONS, "&mut rest, body, len as usize", "&mut rest, input.len(), len as usize", "invariant not satisfied at end of loop body"),
        ("read", INDEX_SECTIONS, "len as usize).ok_or(Failure::Truncated)", "len as usize).ok_or(Failure::Mandatory)", "postcondition not satisfied"),
        ("read", INDEX_SECTIONS, "if !dispatch::record", "if dispatch::record", "postcondition not satisfied"),
        ("read", INDEX_SECTIONS, "return Err(Failure::Mandatory);", "return Err(Failure::Truncated);", "postcondition not satisfied"),
        ("read", INDEX_SECTIONS, "data = rest;", "return Ok(rows);", "postcondition not satisfied"),
        ("read", INDEX_SECTIONS, "    Ok(rows)\n}", "    Ok(Vec::new())\n}", "postcondition not satisfied"),
    ]),
    ("F37", "verus", "compat/verify/fori_rank.rs", set(), [
        ("count", INDEX_RANK, "let mut n = 0;", "let mut n = 1;", "invariant not satisfied before loop"),
        ("count", INDEX_RANK, "let mut i = 0;", "let mut i = 1;", "invariant not satisfied before loop"),
        ("count", INDEX_RANK, "while i < words.len()", "while i <= words.len()", "assertion failed"),
        ("count", INDEX_RANK, "n += words[i]", "n = words[i]", "invariant not satisfied at end of loop body"),
        ("count", INDEX_RANK, "words[i].count_ones()", "(words[i] >> 1).count_ones()", "invariant not satisfied at end of loop body"),
        ("count", INDEX_RANK, "words[i].count_ones()", "(words[i] as u32).count_ones()", "invariant not satisfied at end of loop body"),
        ("count", INDEX_RANK, "words[i].count_ones() as usize", "(words[i] != 0) as usize", "invariant not satisfied at end of loop body"),
        ("count", INDEX_RANK, "words[i].count_ones()", "words[0].count_ones()", "invariant not satisfied at end of loop body"),
        ("count", INDEX_RANK, "i += 1;", "return n;", "postcondition not satisfied"),
        ("count", INDEX_RANK, "    n\n}", "    words.len()\n}", "postcondition not satisfied"),
        ("scan", INDEX_BASE, "let mut changes = 0;", "let mut changes = 1;", "invariant not satisfied before loop"),
        ("scan", INDEX_BASE, "let mut pos = 0;", "let mut pos = len;", "invariant not satisfied before loop"),
        ("scan", INDEX_BASE, "while pos < len", "while pos < len && len - pos > 1", "postcondition not satisfied"),
        ("scan", INDEX_BASE, "while pos < len", "while pos <= len", r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("scan", INDEX_BASE, "match read(pos)", "match read(changes)", "assertion failed"),
        ("scan", INDEX_BASE, "slot::action(deleted, replaced, pos)", "slot::action(replaced, deleted, pos)", "assertion failed"),
        ("scan", INDEX_BASE, "slot::action(deleted, replaced, pos)", "slot::action(deleted, replaced, changes)", "assertion failed"),
        ("scan", INDEX_BASE, "return Ok(None);", "return Ok(Some((state, changes)));", "postcondition not satisfied"),
        ("scan", INDEX_BASE, "pos += 1;\n                continue;", "changes += 1; pos += 1;\n                continue;", "loop invariant not satisfied"),
        ("scan", INDEX_BASE, "pos += 1;\n                continue;", "continue;", "decreases not satisfied at continue"),
        ("scan", INDEX_BASE, "Some(Action::Keep) => None", "Some(Action::Keep) => Some(changes)", "assertion failed"),
        ("scan", INDEX_BASE, "let index = changes;", "let index = pos;", "assertion failed"),
        ("scan", INDEX_BASE, "changes += 1;", "changes += 0;", "invariant not satisfied at end of loop body"),
        ("scan", INDEX_BASE, "Some(index)", "Some(changes)", "assertion failed"),
        ("scan", INDEX_BASE, "step(state, row, replacement)", "step(state, row, None)", "assertion failed"),
        ("scan", INDEX_BASE, "pos += 1;\n    }", "pos = len;\n    }", "invariant not satisfied at end of loop body"),
        ("scan", INDEX_BASE, "Ok(Some((state, changes)))", "Ok(Some((state, pos)))", "postcondition not satisfied"),
    ]),
    ("F38", "verus", "compat/verify/fori_forward.rs", set(), [
        ("copy", INDEX_FORWARD, "let mut i = 0;", "let mut i = 1;", "invariant not satisfied before loop"),
        ("copy", INDEX_FORWARD, "while i < rows.len()", "while i <= rows.len()", "precondition not met: index in bounds for this access"),
        ("copy", INDEX_FORWARD, "let ext = &rows[i];", "let ext = &rows[0];", "invariant not satisfied at end of loop body"),
        ("copy", INDEX_FORWARD, "[b'E', b'O', b'I', b'E'] | ", "", "invariant not satisfied at end of loop body"),
        ("copy", INDEX_FORWARD, " | [b'I', b'E', b'O', b'T']", "", "invariant not satisfied at end of loop body"),
        ("copy", INDEX_FORWARD, "if EXPAND => ()", "if !EXPAND => ()", "invariant not satisfied at end of loop body"),
        ("copy", INDEX_FORWARD, "[b'l', b'i', b'n', b'k'] if", "[b'F', b'S', b'M', b'N'] if", "invariant not satisfied at end of loop body"),
        ("copy", INDEX_FORWARD, "checked_sub(8)", "checked_sub(9)", "postcondition not satisfied"),
        ("copy", INDEX_FORWARD, "checked_sub(8)", "checked_sub(0)", "invariant not satisfied at end of loop body"),
        ("copy", INDEX_FORWARD, "start..ext.payload.end", "start..ext.payload.start", "invariant not satisfied at end of loop body"),
        ("copy", INDEX_FORWARD, "start..ext.payload.end", "start..bytes.len()", "invariant not satisfied at end of loop body"),
        ("copy", INDEX_FORWARD, "out.extend_from_slice", "out.clear(); out.extend_from_slice", "invariant not satisfied at end of loop body"),
        ("copy", INDEX_FORWARD, "i += 1;", "return Some(());", "postcondition not satisfied"),
        ("copy", INDEX_FORWARD, "    Some(())\n}", "    None\n}", "postcondition not satisfied"),
    ]),
    ("F39", "verus", "compat/verify/fori_policy.rs", set(), [
        ("plain", INDEX_POLICY, "!linked && !sparse()", "!sparse() && !linked", r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("plain", INDEX_POLICY, "!sparse() && !null()", "!null() && !sparse()", r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("plain", INDEX_POLICY, " && !null()", "", "postcondition not satisfied"),
        ("plain", INDEX_POLICY, "&& !null()", "&& null()", "postcondition not satisfied"),
        ("plain", INDEX_POLICY, "!linked && !sparse() && !null()", "!linked && !sparse() && !null() && false", "postcondition not satisfied"),
        ("select", INDEX_POLICY, "if percent == 0", "if percent == 1", r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("select", INDEX_POLICY, "if percent == 0", "if percent <= 1", "postcondition not satisfied"),
        ("select", INDEX_POLICY, "let (id, added) = compare(base)?;", "let Ok((id, added)) = compare(base) else { return Ok(None) };", "postcondition not satisfied"),
        ("select", INDEX_POLICY, "added as u64 * 100", "added as u64 * 99", "postcondition not satisfied"),
        ("select", INDEX_POLICY, "100 <= rows as u64", "100 < rows as u64", "postcondition not satisfied"),
        ("select", INDEX_POLICY, "rows as u64 * percent as u64", "rows as u64 * 100", "postcondition not satisfied"),
        ("select", INDEX_POLICY, "added as u64 * 100", "(added * 100) as u64", "possible arithmetic underflow/overflow"),
        ("select", INDEX_POLICY, "rows as u64 * percent as u64", "(rows as u32 * percent as u32) as u64", "possible arithmetic underflow/overflow"),
        ("select", INDEX_POLICY, "Ok((added as u64 * 100 <= rows as u64 * percent as u64).then_some(id))", "Ok(Some(id))", "postcondition not satisfied"),
    ]),
    ("F40", "verus", "compat/verify/fori_tally.rs", set(), [
        ("step", INDEX_TALLY, "if removed {", "if !removed {", r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("step", INDEX_TALLY, "return Step::Delete;", "return Step::Match;", "postcondition not satisfied"),
        ("step", INDEX_TALLY, "order(), stage, base", "order(), base, stage", "postcondition not satisfied"),
        ("step", INDEX_TALLY, "order(), stage, base", "Ordering::Equal, stage, base", "postcondition not satisfied"),
        ("step", INDEX_TALLY, "Some(true) => Step::Add", "Some(true) => Step::Delete", "postcondition not satisfied"),
        ("step", INDEX_TALLY, "Some(false) => Step::Delete", "Some(false) => Step::Match", "postcondition not satisfied"),
        ("step", INDEX_TALLY, "None => Step::Match", "None => Step::Add", "postcondition not satisfied"),
        ("increment", INDEX_TALLY, "count.checked_add(1)?", "count", "postcondition not satisfied"),
        ("increment", INDEX_TALLY, "count.checked_add(1)?", "count + 1", "possible arithmetic underflow/overflow"),
        ("increment", INDEX_TALLY, "added.checked_add(1)?", "added + 1", "possible arithmetic underflow/overflow"),
        ("increment", INDEX_TALLY, "if addition { added.checked_add", "if !addition { added.checked_add", "postcondition not satisfied"),
        ("increment", INDEX_TALLY, "else { added };", "else { count };", "postcondition not satisfied"),
        ("increment", INDEX_TALLY, "Some((count, added))", "Some((added, count))", "postcondition not satisfied"),
    ]),
    ("F41", "verus", "compat/verify/fori_flags.rs", set(), [
        ("encode", INDEX_FLAGS, "self.skip_worktree as u16", "self.fsmonitor_valid as u16", "requires not satisfied"),
        ("encode", INDEX_FLAGS, "self.intent_to_add as u16", "self.skip_worktree as u16", "requires not satisfied"),
        ("encode", INDEX_FLAGS, "self.assume_valid as u16", "self.fsmonitor_valid as u16", "requires not satisfied"),
        ("encode", INDEX_FLAGS, "let name = len.min(4095)", "let name = len.min(4094)", "postcondition not satisfied"),
        ("encode", INDEX_FLAGS, "let name = len.min(4095)", "let name = len.min(4096)", "assertion failed"),
        ("encode", INDEX_FLAGS, "let bits = ((self.assume_valid as u16) << 15) | (((extra != 0)", "let bits = ((self.assume_valid as u16) << 15) | (((extra == 0)", "requires not satisfied"),
        ("encode", INDEX_FLAGS, "<< 12) | name;\n        #[cfg", "<< 11) | name;\n        #[cfg", "requires not satisfied"),
        ("encode", INDEX_FLAGS, "(bits, extra)\n    }", "(bits, 0)\n    }", "postcondition not satisfied"),
        ("decode", INDEX_FLAGS, "assume_valid: bits & 0x8000", "assume_valid: bits & 0x4000", "postcondition not satisfied"),
        ("decode", INDEX_FLAGS, "skip_worktree: extra & 0x4000", "skip_worktree: extra & 0x2000", "postcondition not satisfied"),
        ("decode", INDEX_FLAGS, "intent_to_add: extra & 0x2000", "intent_to_add: bits & 0x2000", "postcondition not satisfied"),
        ("decode", INDEX_FLAGS, "fsmonitor_valid: valid", "fsmonitor_valid: true", "postcondition not satisfied"),
        ("extended", INDEX_FLAGS, "    bits & 0x4000 != 0\n}", "    bits & 0x8000 != 0\n}", "postcondition not satisfied"),
        ("supported", INDEX_FLAGS, "extra & !0x6000 == 0", "extra & !0x6001 == 0", "postcondition not satisfied"),
        ("supported", INDEX_FLAGS, "extra & !0x6000 == 0", "extra & !0x4000 == 0", "postcondition not satisfied"),
        ("expected", INDEX_FLAGS, "    (bits & 4095) as usize", "    (bits & 8191) as usize", "postcondition not satisfied"),
    ]),
    ("F43", "verus", "compat/verify/fori_block.rs", set(), [
        ("width", INDEX_BLOCK, "count.min(entries)", "count.min(count)", "possible arithmetic underflow/overflow"),
        ("width", INDEX_BLOCK, "if count > 1", "if count > 2", "postcondition not satisfied"),
        ("width", INDEX_BLOCK, "(entries - 1) / count + 1", "entries / count + 1", "postcondition not satisfied"),
        ("width", INDEX_BLOCK, "(entries - 1) / count + 1", "(entries - 1) / count", "postcondition not satisfied"),
        ("run", INDEX_BLOCK, "return (len, false)", "return (len, true)", "postcondition not satisfied"),
        ("run", INDEX_BLOCK, "let within = first % width", "let within = len % width", "postcondition not satisfied"),
        ("run", INDEX_BLOCK, "len.min(width - within)", "len.min(width)", "postcondition not satisfied"),
        ("run", INDEX_BLOCK, "len.min(width - within)", "width - within", "postcondition not satisfied"),
        ("run", INDEX_BLOCK, "within == 0)", "within == 1)", "postcondition not satisfied"),
        ("rows", INDEX_BLOCK, "entries.checked_sub(first)?", "entries.saturating_sub(first)", "postcondition not satisfied"),
        ("rows", INDEX_BLOCK, "width.min(entries.checked_sub(first)?)", "entries.checked_sub(first)?", "postcondition not satisfied"),
        ("rows", INDEX_BLOCK, "width.min(entries.checked_sub(first)?)", "width", "postcondition not satisfied"),
        ("rewrite", INDEX_BLOCK, "!same_previous ||", "false ||", "postcondition not satisfied"),
        ("rewrite", INDEX_BLOCK, "restart != was_restart", "restart && !was_restart", "postcondition not satisfied"),
        ("rewrite", INDEX_BLOCK, "restart != was_restart", "!restart && was_restart", "postcondition not satisfied"),
        ("rewrite", INDEX_BLOCK, "&& first != 0", "&& first == 0", "postcondition not satisfied"),
    ]),
    ("F44", "verus", "compat/verify/fori_table.rs", set(), [
        ("word", INDEX_TABLE, "(s[0] as u32) * 0x1000000", "(s[0] as u32) * 0x10000", "postcondition not satisfied"),
        ("word", INDEX_TABLE, "s[3] as u32", "s[2] as u32", "postcondition not satisfied"),
        ("read", INDEX_TABLE, "input.split_at_checked(4)", "input.split_at_checked(5)", "postcondition not satisfied"),
        ("read", INDEX_TABLE, "word(version) != 1", "word(version) != 2", "postcondition not satisfied"),
        ("read", INDEX_TABLE, "|| data.is_empty() ||", "||", "invariant not satisfied before loop"),
        ("read", INDEX_TABLE, "is_multiple_of(8)", "is_multiple_of(16)", "postcondition not satisfied"),
        ("read", INDEX_TABLE, "let mut pos = 0usize", "let mut pos = 1usize", "invariant not satisfied before loop"),
        ("read", INDEX_TABLE, "data.split_at_checked(8)", "data.split_at_checked(9)", "postcondition not satisfied"),
        ("read", INDEX_TABLE, "let offset = word(record)", "let offset = word(&record[4..])", "postcondition not satisfied"),
        ("read", INDEX_TABLE, "let count = word(&record[4..])", "let count = word(record)", "postcondition not satisfied"),
        ("read", INDEX_TABLE, "let next = pos + count;", "let next = pos + 1;", "invariant not satisfied at end of loop body"),
        ("read", INDEX_TABLE, "if count == 0 || count", "if count == 1 || count", "postcondition not satisfied"),
        ("read", INDEX_TABLE, "count > entries - pos", "count >= entries - pos", "postcondition not satisfied"),
        ("read", INDEX_TABLE, "!matches(pos, offset)", "!matches(pos, count)", "postcondition not satisfied"),
        ("read", INDEX_TABLE, "!matches(pos, offset)", "!matches(entries, offset)", r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("read", INDEX_TABLE, "starts.push(pos);", "starts.push(next);", "invariant not satisfied at end of loop body"),
        ("read", INDEX_TABLE, "pos = next;", "pos = count;", "invariant not satisfied at end of loop body"),
        ("read", INDEX_TABLE, "if pos != entries {", "if pos > entries {", "postcondition not satisfied"),
        ("read", INDEX_TABLE, "while data.len() >= 8", "while data.len() > 8", "assertion failed"),
    ]),
    ("F45", "verus", "compat/verify/fori_raw.rs", set(), [
        ("before", INDEX_RAW, "    start <= cursor\n}", "    start < cursor\n}", "postcondition not satisfied"),
        ("clip", INDEX_RAW, "i > 0 && starts.get", "i > 1 && starts.get", "postcondition not satisfied"),
        ("clip", INDEX_RAW, "starts.get(i - 1)", "starts.get(i)", "postcondition not satisfied"),
        ("clip", INDEX_RAW, "== Some(&cursor)", "!= Some(&cursor)", "postcondition not satisfied"),
        ("clip", INDEX_RAW, "end.min(next)", "end.max(next)", "postcondition not satisfied"),
        ("clip", INDEX_RAW, "None => end,", "None => cursor,", "postcondition not satisfied"),
        ("shift", INDEX_RAW, "u32::try_from(from).ok()?", "from as u32", "postcondition not satisfied"),
        ("shift", INDEX_RAW, "offset.checked_sub(u32::try_from(from).ok()?)?", "offset.saturating_sub(u32::try_from(from).ok()?)", "postcondition not satisfied"),
        ("shift", INDEX_RAW, "u32::try_from(base).ok()?", "(base as u32)", "postcondition not satisfied"),
        ("shift", INDEX_RAW, "u32::try_from(base).ok()?.checked_add(rel)", "Some(u32::try_from(base).ok()?.saturating_add(rel))", "postcondition not satisfied"),
        ("relocate", INDEX_RAW, "let mut i = 0;", "let mut i = 1;", "invariant not satisfied before loop"),
        ("relocate", INDEX_RAW, "while i < rows.len()", "while i <= rows.len()", "precondition not met: index in bounds for this access"),
        ("relocate", INDEX_RAW, "offset(&rows[i])", "offset(&rows[0])", "assertion failed"),
        ("relocate", INDEX_RAW, "shift(original, from, base)?", "shift(original, base, from)?", "postcondition not satisfied"),
        ("relocate", INDEX_RAW, "out.push(value);", "out.push(original);", "invariant not satisfied at end of loop body"),
        ("relocate", INDEX_RAW, "i += 1;", "i += 2;", "possible arithmetic underflow/overflow"),
        ("relocate", INDEX_RAW, "    Some(())", "    None", "postcondition not satisfied"),
    ]),
    ("F46", "verus", "compat/verify/fori_plain.rs", set(), [
        ("length", INDEX_PLAIN, "if expected == 4095 {", "if expected >= 4094 {", r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("length", INDEX_PLAIN, "if expected == 4095 {", "if expected > 4095 {", "postcondition not satisfied"),
        ("length", INDEX_PLAIN, "Some(n) if n >= 4095", "Some(n) if n > 4095", "postcondition not satisfied"),
        ("length", INDEX_PLAIN, "Some(n) if n >= 4095", "Some(n) if n >= 4094", "postcondition not satisfied"),
        ("length", INDEX_PLAIN, "4095 => Some(n)", "4095 => Some(4095)", "postcondition not satisfied"),
        ("length", INDEX_PLAIN, "_ => None,", "_ => Some(expected),", "postcondition not satisfied"),
        ("length", INDEX_PLAIN, "        Some(expected)\n", "        Some(0)\n", "postcondition not satisfied"),
        ("write", INDEX_PLAIN, "out.extend_from_slice(path);", "out.clear(); out.extend_from_slice(path);", "possible arithmetic underflow/overflow"),
        ("write", INDEX_PLAIN, "out.extend_from_slice(path);", "out.extend_from_slice(&[]);", "postcondition not satisfied"),
        ("write", INDEX_PLAIN, "out.len() - start", "out.len()", "postcondition not satisfied"),
        ("write", INDEX_PLAIN, "out.len() - start", "path.len()", "postcondition not satisfied"),
        ("write", INDEX_PLAIN, "let pad = 8 - ((out.len()", "let pad = 7 - ((out.len()", "postcondition not satisfied"),
        ("write", INDEX_PLAIN, "(out.len() - start) % 8", "(out.len() - start) % 4", "postcondition not satisfied"),
        ("write", INDEX_PLAIN, "[0; 8][..pad]", "[1; 8][..pad]", "postcondition not satisfied"),
        ("write", INDEX_PLAIN, "[0; 8][..pad]", "[0; 8][..pad % 8]", "postcondition not satisfied"),
        ("write", INDEX_PLAIN, "[0; 8][..pad]", "[0; 8][..pad - 1]", "postcondition not satisfied"),
        ("read", INDEX_UNCOMPRESSED, "let input = *data;", "let input = *data; *data = b\"\";", "postcondition not satisfied"),
        ("read", INDEX_UNCOMPRESSED, "plain::length(expected, find)", "plain::length(4095, find)", "precondition not satisfied"),
        ("read", INDEX_UNCOMPRESSED, "let len = resolved?;", "let len = resolved.unwrap_or(expected);", "postcondition not satisfied"),
        ("read", INDEX_UNCOMPRESSED, "let len = resolved?;", "let len = expected;", "postcondition not satisfied"),
        ("read", INDEX_UNCOMPRESSED, "let len = resolved?;", "let len = resolved?; if len == 0 { return None; }", "postcondition not satisfied"),
        ("read", INDEX_UNCOMPRESSED, "let len = resolved?;", "let len = resolved?; if len == 4095 { return None; }", "postcondition not satisfied"),
        ("read", INDEX_UNCOMPRESSED, "name::next(input, header, len)?", "name::next(input, 0, len)?", "postcondition not satisfied"),
        ("read", INDEX_UNCOMPRESSED, "name::next(input, header, len)?", "name::next(input, header, expected)?", "postcondition not satisfied"),
        ("read", INDEX_UNCOMPRESSED, "name::next(input, header, len)?", "name::next(input, header, len).unwrap_or(input)", "postcondition not satisfied"),
        ("read", INDEX_UNCOMPRESSED, "*data = name::next", "let _ = name::next", "postcondition not satisfied"),
        ("read", INDEX_UNCOMPRESSED, "    Some(len)\n", "    Some(expected)\n", "postcondition not satisfied"),
        ("read", INDEX_UNCOMPRESSED, "    Some(len)\n", "    *data = b\"\"; Some(len)\n", "postcondition not satisfied"),
    ]),
    ("F47", "verus", "compat/verify/fori_fixed.rs", set(), [
        ("split", INDEX_FIXED, "row.split_at_checked(40)", "row.split_at_checked(39)", "postcondition not satisfied"),
        ("split", INDEX_FIXED, "row.split_at_checked(40)", "row.split_at_checked(41)", "postcondition not satisfied"),
        ("split", INDEX_FIXED, "rest.split_at_checked(width)", "rest.split_at_checked(20)", "postcondition not satisfied"),
        ("split", INDEX_FIXED, "Some(Fields { stat, id, tail })", "Some(Fields { stat, id: stat, tail })", "postcondition not satisfied"),
        ("split", INDEX_FIXED, "Some(Fields { stat, id, tail })", "Some(Fields { stat, id, tail: rest })", "postcondition not satisfied"),
        ("take", INDEX_FIXED, "data.split_at_checked(2)", "data.split_at_checked(3)", "postcondition not satisfied"),
        ("take", INDEX_FIXED, "*data = rest;", "*data = pair;", "postcondition not satisfied"),
        ("take", INDEX_FIXED, "(pair[0] as u16) * 256", "(pair[1] as u16) * 256", "postcondition not satisfied"),
        ("take", INDEX_FIXED, "+ pair[1] as u16", "+ pair[0] as u16", "postcondition not satisfied"),
        ("read", INDEX_FIXED, "if flags::extended(bits)", "if !flags::extended(bits)", "postcondition not satisfied"),
        ("read", INDEX_FIXED, "if !flags::supported(extra)", "if !flags::supported(bits)", "postcondition not satisfied"),
        ("read", INDEX_FIXED, "return Err(Failure::Unsupported);", "return Err(Failure::Truncated);", "postcondition not satisfied"),
        ("read", INDEX_FIXED, "Ok((bits, extra))", "Ok((extra, bits))", "postcondition not satisfied"),
        ("push", INDEX_FIXED, "&[(bits / 256) as u8", "&[(bits % 256) as u8", "postcondition not satisfied"),
        ("push", INDEX_FIXED, "(bits % 256) as u8]);", "(bits / 256) as u8]);", "postcondition not satisfied"),
        ("write", INDEX_FIXED, "out.extend_from_slice(id);", "out.extend_from_slice(&[]);", "postcondition not satisfied"),
        ("write", INDEX_FIXED, "push(out, bits);", "push(out, extra);", "postcondition not satisfied"),
        ("write", INDEX_FIXED, "    if extra != 0 {\n        push", "    if extra == 0 {\n        push", "postcondition not satisfied"),
        ("write", INDEX_FIXED, "push(out, extra);", "push(out, bits);", "postcondition not satisfied"),
    ]),
    ("F48", "verus", "compat/verify/fori_stat.rs", set(), [
        ("stored_size", INDEX_STAT, "0 if bytes != 0 => 1 << 31", "0 if bytes != 0 => 0", "assertion failed"),
        ("stored_size", INDEX_STAT, "0 if bytes != 0 => 1 << 31", "0 => 1 << 31", "assertion failed"),
        ("stored_size", INDEX_STAT, "low => low,", "low => low >> 1,", "assertion failed"),
        ("is_racy", INDEX_STAT, "        mode & 0o170000 != 0o160000\n", "        mode & 0o170000 != 0o120000\n", "postcondition not satisfied"),
        ("is_racy", INDEX_STAT, "&& index.sec != 0\n", "&& index.sec == 0\n", "postcondition not satisfied"),
        ("is_racy", INDEX_STAT, "if nanos && self.mtime.sec == index.sec", "if nanos", "postcondition not satisfied"),
        ("is_racy", INDEX_STAT, "self.mtime.nsec >= index.nsec\n", "self.mtime.nsec > index.nsec\n", "postcondition not satisfied"),
        ("is_racy", INDEX_STAT, "self.mtime.sec >= index.sec", "self.mtime.sec > index.sec", "postcondition not satisfied"),
        ("matches", INDEX_STAT, "self.size == actual.size", "true", "postcondition not satisfied"),
        ("matches", INDEX_STAT, "self.mtime.sec == actual.mtime.sec", "true", "postcondition not satisfied"),
        ("matches", INDEX_STAT, "&& (!opts.check_stat", "&& (opts.check_stat", "postcondition not satisfied"),
        ("matches", INDEX_STAT, "self.mtime.nsec == actual.mtime.nsec", "true", "postcondition not satisfied"),
        ("matches", INDEX_STAT, "&& (!opts.trust_ctime", "&& (opts.trust_ctime", "postcondition not satisfied"),
        ("matches", INDEX_STAT, "self.ctime.sec == actual.ctime.sec", "true", "postcondition not satisfied"),
        ("matches", INDEX_STAT, "self.ctime.nsec == actual.ctime.nsec", "true", "postcondition not satisfied"),
        ("matches", INDEX_STAT, "self.uid == actual.uid", "true", "postcondition not satisfied"),
        ("matches", INDEX_STAT, "self.gid == actual.gid", "true", "postcondition not satisfied"),
        ("matches", INDEX_STAT, "self.ino == actual.ino", "true", "postcondition not satisfied"),
        ("matches", INDEX_STAT, "!opts.check_device || self.dev == actual.dev", "true", "postcondition not satisfied"),
        ("compare", INDEX_STAT, "return if gitlink_changed", "return if !gitlink_changed", "postcondition not satisfied"),
        ("compare", INDEX_STAT, "if opts.file_mode && (mode ^ disk_mode) & 0o100", "if opts.file_mode && (mode ^ disk_mode) & 0o010", "postcondition not satisfied"),
        ("compare", INDEX_STAT, "if !opts.symlinks =>", "if opts.symlinks =>", "postcondition not satisfied"),
        ("compare", INDEX_STAT, "_ => return TypeChanged", "_ => return Clean", "postcondition not satisfied"),
        ("compare", INDEX_STAT, "self.size == 0 && !empty_blob", "self.size == 0 && empty_blob", "postcondition not satisfied"),
        ("compare", INDEX_STAT, "else if self.matches(actual, opts)", "else if !self.matches(actual, opts)", "postcondition not satisfied"),
    ]),
    ("F49", "verus", "compat/verify/fori_stat_words.rs", set(), [
        ("word", INDEX_WORDS, "decode([b[i], b[i + 1]", "decode([b[i + 1], b[i]", "postcondition not satisfied"),
        ("word", INDEX_WORDS, "b[i + 2], b[i + 3]", "b[i + 3], b[i + 2]", "postcondition not satisfied"),
        ("read", INDEX_WORDS, "if b.len() < 40", "if b.len() <= 40", "postcondition not satisfied"),
        ("read", INDEX_WORDS, "if b.len() < 40", "if b.len() < 39", "precondition not satisfied"),
        ("read", INDEX_WORDS, "word(b, 0,", "word(b, 4,", "postcondition not satisfied"),
        ("read", INDEX_WORDS, "word(b, 4,", "word(b, 8,", "postcondition not satisfied"),
        ("read", INDEX_WORDS, "word(b, 8,", "word(b, 0,", "postcondition not satisfied"),
        ("read", INDEX_WORDS, "word(b, 12,", "word(b, 4,", "postcondition not satisfied"),
        ("read", INDEX_WORDS, "word(b, 16,", "word(b, 20,", "postcondition not satisfied"),
        ("read", INDEX_WORDS, "word(b, 20,", "word(b, 24,", "postcondition not satisfied"),
        ("read", INDEX_WORDS, "word(b, 24,", "word(b, 20,", "postcondition not satisfied"),
        ("read", INDEX_WORDS, "word(b, 28,", "word(b, 32,", "postcondition not satisfied"),
        ("read", INDEX_WORDS, "word(b, 32,", "word(b, 28,", "postcondition not satisfied"),
        ("read", INDEX_WORDS, "word(b, 36,", "word(b, 35,", "postcondition not satisfied"),
        ("bytes", INDEX_WORDS, "(n / 0x1000000)", "(n / 0x2000000)", "postcondition not satisfied"),
        ("bytes", INDEX_WORDS, "(n / 0x10000 % 256)", "(n / 256 % 256)", "postcondition not satisfied"),
        ("bytes", INDEX_WORDS, "(n % 256)", "(n % 255)", "postcondition not satisfied"),
        ("write", INDEX_WORDS, "s.ctime.sec, s.ctime.nsec", "s.ctime.nsec, s.ctime.sec", "postcondition not satisfied"),
        ("write", INDEX_WORDS, "s.mtime.sec, s.mtime.nsec", "s.ctime.sec, s.ctime.nsec", "postcondition not satisfied"),
        ("write", INDEX_WORDS, "s.ino, mode, s.uid", "s.ino, s.uid, mode", "postcondition not satisfied"),
        ("write", INDEX_WORDS, "s.gid, s.size]", "s.size, s.gid]", "postcondition not satisfied"),
        ("write", INDEX_WORDS, "while i < 10", "while i < 9", "postcondition not satisfied"),
        ("write", INDEX_WORDS, "bytes(words[i])", "bytes(words[0])", "invariant not satisfied at end of loop body"),
        ("write", INDEX_WORDS, "out.extend_from_slice(&block)", "out.extend_from_slice(&block[1..])", "postcondition not satisfied"),
    ]),
    ("F50", "verus", "compat/verify/fori_records.rs", set(), [
        ("run", INDEX_RECORDS, "block::run(width, first, len)", "block::run(width, 0, len)", "postcondition not satisfied"),
        ("run", INDEX_RECORDS, "if restart {", "if !restart {", "postcondition not satisfied"),
        ("run", INDEX_RECORDS, "block::rows(width, entries, first)", "block::rows(n, entries, first)", "postcondition not satisfied"),
        ("run", INDEX_RECORDS, "block::rows(width, entries, first)", "block::rows(width, entries, 0)", "postcondition not satisfied"),
        ("run", INDEX_RECORDS, "u32::try_from(offset).ok()?", "offset as u32", "postcondition not satisfied"),
        ("run", INDEX_RECORDS, "u32::try_from(nr).ok()?", "nr as u32", "postcondition not satisfied"),
        ("run", INDEX_RECORDS, "&bytes(offset)", "&bytes(nr)", "postcondition not satisfied"),
        ("run", INDEX_RECORDS, "&bytes(nr)", "&bytes(offset)", "postcondition not satisfied"),
        ("run", INDEX_RECORDS, "Some((n, restart))", "Some((len, restart))", "postcondition not satisfied"),
        ("run", INDEX_RECORDS, "Some((n, restart))", "Some((n, false))", "postcondition not satisfied"),
        ("write", INDEX_RECORDS, "if !data.is_empty()", "if data.len() > 8", "postcondition not satisfied"),
        ("write", INDEX_RECORDS, "checked_add(4)", "checked_add(8)", "postcondition not satisfied"),
        ("write", INDEX_RECORDS, "&[b'I', b'E', b'O', b'T',", "&[b'E', b'O', b'I', b'E',", "assertion failed"),
        ("write", INDEX_RECORDS, "= bytes(size)", "= bytes(4)", "postcondition not satisfied"),
        ("write", INDEX_RECORDS, "d, 0, 0, 0, 1]", "d, 0, 0, 0, 2]", "postcondition not satisfied"),
        ("write", INDEX_RECORDS, "out.extend_from_slice(data)", "out.extend_from_slice(&data[1..])", "assertion failed"),
    ]),
    ("F51", "verus", "compat/verify/fori_eoie.rs", set(), [
        ("scan", INDEX_EOIE, "while !data.is_empty()", "while data.len() >= 8", "assertion failed"),
        ("scan", INDEX_EOIE, "data.split_at_checked(8)", "data.split_at_checked(9)", "postcondition not satisfied"),
        ("scan", INDEX_EOIE, "header[4] as u32", "header[0] as u32", "assertion failed"),
        ("scan", INDEX_EOIE, "header[5] as u32", "header[6] as u32", "assertion failed"),
        ("scan", INDEX_EOIE, "header[6] as u32", "header[5] as u32", "assertion failed"),
        ("scan", INDEX_EOIE, "header[7] as u32", "header[3] as u32", "assertion failed"),
        ("scan", INDEX_EOIE, "tail.split_at_checked(size as usize)", "tail.split_at_checked(0)", "assertion failed"),
        ("scan", INDEX_EOIE, "let next = step(state, header)", "let next = state", "assertion failed"),
        ("scan", INDEX_EOIE, "data = rest;", "data = tail;", "invariant not satisfied at end of loop body"),
        ("write", INDEX_EOIE, "if end > out.len()", "if end >= out.len()", "postcondition not satisfied"),
        ("write", INDEX_EOIE, "end.checked_sub(start)?", "end", "postcondition not satisfied"),
        ("write", INDEX_EOIE, "u32::try_from(end.checked_sub(start)?).ok()?", "end.checked_sub(start)? as u32", "postcondition not satisfied"),
        ("write", INDEX_EOIE, "checked_add(4)", "checked_add(8)", "postcondition not satisfied"),
        ("write", INDEX_EOIE, "&[b'E', b'O', b'I', b'E',", "&[b'I', b'E', b'O', b'T',", "assertion failed"),
        ("write", INDEX_EOIE, "a, b, c, d, e, f, g, h]", "e, f, g, h, a, b, c, d]", "postcondition not satisfied"),
        ("write", INDEX_EOIE, "out.extend_from_slice(digest)", "out.extend_from_slice(&[])", "assertion failed"),
    ]),
    ("F52", "verus", "compat/verify/fori_runs.rs", set(), [
        ("runs", INDEX_WALK, "let mut cursor = start", "let mut cursor = end", "invariant not satisfied before loop"),
        ("runs", INDEX_WALK, "while cursor < end", "while cursor < end && end - cursor > 1", "assertion failed"),
        ("runs", INDEX_WALK, "while cursor < end", "while cursor <= end", r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("runs", INDEX_WALK, "let ordinal = first + (cursor - start)", "let ordinal = cursor", r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("runs", INDEX_WALK, "let ordinal = first + (cursor - start)", "let ordinal = first", r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("runs", INDEX_WALK, "step(cursor, ordinal, end - cursor)", "step(start, ordinal, end - cursor)", r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("runs", INDEX_WALK, "step(cursor, ordinal, end - cursor)", "step(cursor, ordinal, end - start)", r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("runs", INDEX_WALK, "Ok(n) => n,", "Ok(n) => 1,", "assertion failed"),
        ("runs", INDEX_WALK, "return Err(e);", "return Ok(());", "postcondition not satisfied"),
        ("runs", INDEX_WALK, "cursor += len;", "cursor = end;", "invariant not satisfied at end of loop body"),
        ("runs", INDEX_WALK, "cursor += len;", "cursor += 1;", "invariant not satisfied at end of loop body"),
        ("runs", INDEX_WALK, "cursor += len;", "cursor += len - 1;", "decreases not satisfied at end of loop"),
    ]),
    ("F53", "verus", "compat/verify/fori_output.rs", set(), [
        ("boundary", INDEX_OUTPUT, "if n == rows.len()", "if n >= rows.len()", "postcondition not satisfied"),
        ("boundary", INDEX_OUTPUT, "return Some(end)", "return Some(0)", "postcondition not satisfied"),
        ("boundary", INDEX_OUTPUT, "rows.get(n)?", "rows.get(0)?", r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("boundary", INDEX_OUTPUT, "Some(offset(rows.get(n)?) as usize)", "None", "postcondition not satisfied"),
        ("position", INDEX_OUTPUT, "    end - start\n", "    end\n", "postcondition not satisfied"),
        ("mark", INDEX_OUTPUT, "position(start, end)", "position(0, end)", "postcondition not satisfied"),
        ("mark", INDEX_OUTPUT, "u32::try_from(position(start, end)).ok()?", "position(start, end) as u32", "postcondition not satisfied"),
        ("mark", INDEX_OUTPUT, "offsets.push(u32", "offsets.clear(); offsets.push(u32", "postcondition not satisfied"),
        ("copy", INDEX_OUTPUT, "source.get(from..to)", "source.get(..to)", "postcondition not satisfied"),
        ("copy", INDEX_OUTPUT, "source.get(from..to)", "source.get(from..)", "postcondition not satisfied"),
        ("copy", INDEX_OUTPUT, "source.get(from..to)", "source.get(to..from)", "postcondition not satisfied"),
        ("copy", INDEX_OUTPUT, "out.extend_from_slice(source", "out.clear(); out.extend_from_slice(source", "postcondition not satisfied"),
        ("finish", INDEX_OUTPUT, "if result.is_err()", "if result.is_ok()", "postcondition not satisfied"),
        ("finish", INDEX_OUTPUT, "out.truncate(start)", "out.truncate(0)", "postcondition not satisfied"),
        ("finish", INDEX_OUTPUT, "out.truncate(start)", "out.truncate(out.len())", "postcondition not satisfied"),
        ("finish", INDEX_OUTPUT, "    result\n}", "    Ok(())\n}", "postcondition not satisfied"),
    ]),
    ("F54", "verus", "compat/verify/fori_convert.rs", set(), [
        ("rows", INDEX_CONVERT, "let mut i = first", "let mut i = end", "invariant not satisfied before loop"),
        ("rows", INDEX_CONVERT, "while i < end", "while i < end && end - i > 1", "assertion failed"),
        ("rows", INDEX_CONVERT, "while i < end", "while i <= end", r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("rows", INDEX_CONVERT, "let full = restart && i == first", "let full = restart", r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("rows", INDEX_CONVERT, "let full = restart && i == first", "let full = i == first", r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("rows", INDEX_CONVERT, "let full = restart && i == first", "let full = restart && i == 0", r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("rows", INDEX_CONVERT, "step(i, prior, full)", "step(first, prior, full)", "assertion failed"),
        ("rows", INDEX_CONVERT, "step(i, prior, full)", "step(i, previous, full)", "assertion failed"),
        ("rows", INDEX_CONVERT, "Ok(path) => path", "Ok(_) => prior", "assertion failed"),
        ("rows", INDEX_CONVERT, "return Err(e);", "return Ok(prior);", "postcondition not satisfied"),
        ("rows", INDEX_CONVERT, "prior = next;", "prior = previous;", "invariant not satisfied at end of loop body"),
        ("rows", INDEX_CONVERT, "i += 1;", "i = end;", "invariant not satisfied at end of loop body"),
        ("rows", INDEX_CONVERT, "i += 1;", "i += 0;", "decreases not satisfied at end of loop"),
        ("rows", INDEX_CONVERT, "    Ok(prior)\n}", "    Ok(previous)\n}", "postcondition not satisfied"),
    ]),
    ("F55", "verus", "compat/verify/fori_plan.rs", set(), [
        ("push", INDEX_PLAN, "range.end - range.start", "range.end", "postcondition not satisfied"),
        ("push", INDEX_PLAN, "Source::Changed(_) => 1,\n    };", "Source::Changed(_) => 0,\n    };", "postcondition not satisfied"),
        ("push", INDEX_PLAN, "let first = *count;", "let first = 0usize;", "postcondition not satisfied"),
        ("push", INDEX_PLAN, "first.checked_add(len)?", "first + len", "possible arithmetic underflow/overflow"),
        ("push", INDEX_PLAN, "pieces.push(Piece { first, source });", "pieces.push(Piece { first: *count, source });", "postcondition not satisfied"),
        ("push", INDEX_PLAN, "pieces.push(Piece { first, source });", "pieces.pop();", "postcondition not satisfied"),
        ("advance", INDEX_PLAN, "if smudge && start < next", "if start < next", "postcondition not satisfied"),
        ("advance", INDEX_PLAN, "if smudge && start < next", "if smudge && start <= next", "postcondition not satisfied"),
        ("advance", INDEX_PLAN, "if smudge && start < next", "if smudge && end < next", "postcondition not satisfied"),
        ("advance", INDEX_PLAN, "Some(next.max(end))", "Some(end)", "postcondition not satisfied"),
        ("advance", INDEX_PLAN, "Some(next.max(end))", "Some(next.max(start))", "postcondition not satisfied"),
        ("before", INDEX_PLAN, "    first <= n\n}", "    first < n\n}", "postcondition not satisfied"),
        ("select", INDEX_PLAN, "split.checked_sub(1)?", "split", "postcondition not satisfied"),
        ("select", INDEX_PLAN, "split.checked_sub(1)?", "split - 1", "possible arithmetic underflow/overflow"),
        ("entry", INDEX_PLAN, "row(range.start + (n - piece.first))", "row(n)", r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("entry", INDEX_PLAN, "row(range.start + (n - piece.first))", "row(range.start)", r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("entry", INDEX_PLAN, "Source::Changed(e) => Ok(*e)", "Source::Changed(_) => row(n)", r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
    ]),
    ("F56", "verus", "compat/verify/fori_cuts.rs", set(), [
        ("append", INDEX_CUTS, "let promoted = flag || extended(&source)", "let promoted = extended(&source)", "precondition not satisfied"),
        ("append", INDEX_CUTS, "let promoted = flag || extended(&source)", "let promoted = flag", "precondition not satisfied"),
        ("append", INDEX_CUTS, "plan::push(pieces, count, source)?;", "", "postcondition not satisfied"),
        ("append", INDEX_CUTS, "Some(promoted)", "Some(!promoted)", "postcondition not satisfied"),
        ("build", INDEX_CUTS, "let mut next = 0;", "let mut next = len;", "invariant not satisfied before loop"),
        ("build", INDEX_CUTS, "let mut flag = false;", "let mut flag = true;", "invariant not satisfied before loop"),
        ("build", INDEX_CUTS, "while i < cuts.len()", "while i < cuts.len() && cuts.len() - i > 1", "postcondition not satisfied"),
        ("build", INDEX_CUTS, "let cut = &cuts[i];", "let cut = &cuts[0];", "invariant not satisfied at end of loop body"),
        ("build", INDEX_CUTS, "i += 1;", "i += 0;", "decreases not satisfied at continue"),
        ("build", INDEX_CUTS, "cut.range.end, cut.smudge)", "cut.range.end, false)", "invariant not satisfied at end of loop body"),
        ("build", INDEX_CUTS, "cut.range.end, cut.smudge)", "cut.range.end, true)", "loop invariant not satisfied"),
        ("build", INDEX_CUTS, "if next < cut.range.start", "if next <= cut.range.start", "precondition not satisfied"),
        ("build", INDEX_CUTS, "Source::Raw(next..cut.range.start)", "Source::Raw(next..cut.range.end)", "invariant not satisfied at end of loop body"),
        ("build", INDEX_CUTS, "next = after;", "next = cut.range.end;", "invariant not satisfied at end of loop body"),
        ("build", INDEX_CUTS, "flag = append(&mut pieces, &mut count, flag, changed, &extended)?;", "", "invariant not satisfied at end of loop body"),
        ("build", INDEX_CUTS, "if next < len {", "if next < len && next != 0 {", "postcondition not satisfied"),
        ("build", INDEX_CUTS, "Some((pieces, count, flag))", "Some((pieces, len, flag))", "postcondition not satisfied"),
        ("build", INDEX_CUTS, "Some((pieces, count, flag))", "Some((pieces, count, false))", "postcondition not satisfied"),
    ]),
    ("F57", "verus", "compat/verify/fori_visit.rs", set(), [
        ("visit", INDEX_VISIT, "let mut i = 0;", "let mut i = pieces.len();", "invariant not satisfied before loop"),
        ("visit", INDEX_VISIT, "while i < pieces.len()", "while i <= pieces.len()", "precondition not met: index in bounds for this access"),
        ("visit", INDEX_VISIT, "while i < pieces.len()", "while i < pieces.len() && pieces.len() - i > 1", "postcondition not satisfied"),
        ("visit", INDEX_VISIT, "let p = &pieces[i];", "let p = &pieces[0];", "assertion failed"),
        ("visit", INDEX_VISIT, "let p = &pieces[i];", "let p = &pieces[pieces.len() - 1 - i];", "invariant not satisfied at end of loop body"),
        ("visit", INDEX_VISIT, "step(state, p.first, &p.source)", "step(state, i, &p.source)", r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("visit", INDEX_VISIT, "step(state, p.first, &p.source)", "step(state, p.first, &pieces[0].source)", r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("visit", INDEX_VISIT, "Ok(next) => next,", "Ok(next) => return Ok(next),", "postcondition not satisfied"),
        ("visit", INDEX_VISIT, "Ok(next) => next,", "Ok(next) => step(next, p.first, &p.source)?,", "invariant not satisfied at end of loop body"),
        ("visit", INDEX_VISIT, "i += 1;", "i = pieces.len();", "invariant not satisfied at end of loop body"),
        ("visit", INDEX_VISIT, "i += 1;", "i += 0;", "decreases not satisfied at end of loop"),
        ("visit", INDEX_VISIT, "i += 1;", "i += 2;", "possible arithmetic underflow/overflow"),
    ]),
    ("F59", "verus", "compat/verify/fori_stream.rs", set(), [
        ("trim", INDEX_STREAM, "while n > 0", "while n > 1", "postcondition not satisfied"),
        ("trim", INDEX_STREAM, "input[n - 1] == 0", "input[n - 1] != 0", "invariant not satisfied at end of loop body"),
        ("trim", INDEX_STREAM, "n -= 1;", "n = 0;", "invariant not satisfied at end of loop body"),
        ("trim", INDEX_STREAM, "&input[..n]", "input", "postcondition not satisfied"),
        ("length", INDEX_STREAM, "return Some(0)", "return Some(1)", "postcondition not satisfied"),
        ("length", INDEX_STREAM, "words.len() > marker::capacity", "words.len() >= marker::capacity", "postcondition not satisfied"),
        ("length", INDEX_STREAM, "let zeros = last.leading_zeros();", "let zeros = 0u32;", "assertion failed"),
        ("length", INDEX_STREAM, "as u64 * 64 - zeros", "as u64 * 64 + zeros", "postcondition not satisfied"),
        ("length", INDEX_STREAM, "u32::try_from(words.len() as u64 * 64 - zeros as u64).ok()", "Some((words.len() as u64 * 64 - zeros as u64) as u32)", "postcondition not satisfied"),
        ("next", INDEX_STREAM, "marker::pack(0, 0, false)", "marker::pack(1, 0, false)", "postcondition not satisfied"),
        ("next", INDEX_STREAM, "if fill == 0 || fill == u64::MAX", "if fill == 0", "postcondition not satisfied"),
        ("next", INDEX_STREAM, "words[run] == fill", "words[run] != fill", "invariant not satisfied at end of loop body"),
        ("next", INDEX_STREAM, "run += 1;", "run += 0;", "decreases not satisfied at end of loop"),
        ("next", INDEX_STREAM, "let rest = words.get(run..)?;", "let rest = words;", "postcondition not satisfied"),
        ("next", INDEX_STREAM, "rest[n] != 0 && rest[n] != u64::MAX", "rest[n] != 0", "invariant not satisfied at end of loop body"),
        ("next", INDEX_STREAM, "rest[n] != 0 && rest[n] != u64::MAX", "rest[n] != u64::MAX", "invariant not satisfied at end of loop body"),
        ("next", INDEX_STREAM, "marker::pack(run, n, fill == u64::MAX)", "marker::pack(n, run, fill == u64::MAX)", "postcondition not satisfied"),
        ("next", INDEX_STREAM, "marker::pack(run, n, fill == u64::MAX)", "marker::pack(run, n, false)", "postcondition not satisfied"),
        ("next", INDEX_STREAM, "Some((control, literals, tail))", "Some((control, tail, literals))", "postcondition not satisfied"),
    ]),
    ("F60", "verus", "compat/verify/fori_ewah.rs", set(), [
        ("literals", INDEX_EWAH, "let mut i = 0;", "let mut i = 1;", "invariant not satisfied before loop"),
        ("literals", INDEX_EWAH, "while i < words.len()", "while i < words.len() && words.len() - i > 1", "postcondition not satisfied"),
        ("literals", INDEX_EWAH, "bytes(words[i])", "bytes(words[0])", "invariant not satisfied at end of loop body"),
        ("literals", INDEX_EWAH, "i += 1;", "i += 0;", "decreases not satisfied at end of loop"),
        ("append", INDEX_EWAH, "let b = bytes(control);", "let b = bytes(0);", "postcondition not satisfied"),
        ("append", INDEX_EWAH, "literals(out, words, bytes);", "literals(out, &[], bytes);", "postcondition not satisfied"),
        ("body", INDEX_EWAH, "let marker = (out.len() - start) / 8;", "let marker = 0usize;", "precondition not satisfied"),
        ("body", INDEX_EWAH, "append(out, control, literal, &bytes)", "append(out, control, tail, &bytes)", "precondition not satisfied"),
        ("body", INDEX_EWAH, "if tail.is_empty()", "if tail.is_empty() || literal.is_empty()", "precondition not satisfied"),
        ("body", INDEX_EWAH, "u32::try_from((out.len() - start) / 8)", "u32::try_from((out.len() - start) / 16)", "postcondition not satisfied"),
        ("body", INDEX_EWAH, "u32::try_from(marker).ok()?", "count", "postcondition not satisfied"),
        ("body", INDEX_EWAH, "words = tail;", "words = input;", "invariant not satisfied at end of loop body"),
        ("finish", INDEX_EWAH, "out.get_mut(size..start)?", "out.get_mut(0..4)?", "assertion failed"),
        ("finish", INDEX_EWAH, "copy_from_slice(&length)", "copy_from_slice(&trailer)", "assertion failed"),
        ("finish", INDEX_EWAH, "out.extend_from_slice(&trailer);", "out.extend_from_slice(&length);", "assertion failed"),
        ("write", INDEX_EWAH, "let words = stream::trim(input);", "let words = input;", "precondition not satisfied"),
        ("write", INDEX_EWAH, "let header = field(bits);", "let header = field(0);", "assertion failed"),
        ("write", INDEX_EWAH, "&[a, b, c, d, 0, 0, 0, 0]", "&[d, c, b, a, 0, 0, 0, 0]", "assertion failed"),
        ("write", INDEX_EWAH, "let length = field(count);", "let length = field(last);", "assertion failed"),
        ("write", INDEX_EWAH, "let trailer = field(last);", "let trailer = field(count);", "assertion failed"),
        # F61: the combined reader must return the exact vector and advance one frame.
        ("bitmap", INDEX_EWAH_READ, "frame::read(data, limit)?", "frame::read(data, usize::MAX)?", "postcondition not satisfied"),
        ("bitmap", INDEX_EWAH_READ, "frame::read(data, limit)?", "frame::read(data, 0)?", "postcondition not satisfied"),
        ("bitmap", INDEX_EWAH_READ, "trailer(last) as usize", "0usize", "assertion failed"),
        ("bitmap", INDEX_EWAH_READ, "trailer(last) as usize", "trailer([last[3], last[2], last[1], last[0]]) as usize", "assertion failed"),
        ("bitmap", INDEX_EWAH_READ, "encoded, words, bits, position, read", "encoded, words, limit, position, read", "postcondition not satisfied"),
        ("bitmap", INDEX_EWAH_READ, "encoded, words, bits, position, read", "encoded, words, bits, words, read", "postcondition not satisfied"),
        ("bitmap", INDEX_EWAH_READ, "encoded, words, bits, position, read", "*data, words, bits, position, read", "precondition not satisfied"),
        ("bitmap", INDEX_EWAH_READ, "    Some(out)", "    Some(Vec::new())", "postcondition not satisfied"),
        ("bitmap", INDEX_EWAH_READ, "    Some(out)", "    if out.is_empty() { return None; } Some(out)", "postcondition not satisfied"),
        ("bitmap", INDEX_EWAH_READ, "    Some(out)", "    *data = &[]; Some(out)", "postcondition not satisfied"),
        ("bitmap", INDEX_EWAH_READ, "    Some(out)", "    let mut v = out; v.push(0); Some(v)", "postcondition not satisfied"),
        ("bitmap", INDEX_EWAH_READ, "    Some(out)", "    let mut v = out; if v.len() > 1 { v[1] = v[0]; } Some(v)", "postcondition not satisfied"),
        # F63: FSMN header, version, nested byte lengths and rollback.
        ("header", INDEX_FSMN_WRITE, "let fixed = [b'F'", "let fixed = [b'M'", "assertion failed"),
        ("header", INDEX_FSMN_WRITE, "0, 0, 0, 2];", "0, 0, 0, 1];", "assertion failed"),
        ("header", INDEX_FSMN_WRITE, "let tail = [0; 5];", "let tail = [0; 4];", "assertion failed"),
        ("header", INDEX_FSMN_WRITE, "out.extend_from_slice(token);", "", "postcondition not satisfied"),
        ("header", INDEX_FSMN_WRITE, "out.extend_from_slice(&tail);", "out.extend_from_slice(&tail); out.push(0);", "postcondition not satisfied"),
        ("patch", INDEX_FSMN_WRITE, "u32::try_from(out.len() - start).ok()?", "(out.len() - start) as u32", "postcondition not satisfied"),
        ("patch", INDEX_FSMN_WRITE, "let b = field(len);", "let b = field(len / 8);", "postcondition not satisfied"),
        ("patch", INDEX_FSMN_WRITE, "out.get_mut(start - 4..start)", "out.get_mut(0..4)", "assertion failed"),
        ("finish", INDEX_FSMN_WRITE, "patch(out, base + 8, field)?;", "patch(out, 8, field)?;", "postcondition not satisfied"),
        ("finish", INDEX_FSMN_WRITE, "patch(out, start, field)?;", "patch(out, base + 8, field)?;", "postcondition not satisfied"),
        ("write", INDEX_FSMN_WRITE, "header(out, token);", "header(out, &[]);", "assertion failed"),
        ("write", INDEX_FSMN_WRITE, "let start = out.len();", "let start = base;", "assertion failed"),
        ("write", INDEX_FSMN_WRITE, "out.truncate(base);", "out.truncate(0);", "postcondition not satisfied"),
        ("write", INDEX_FSMN_WRITE, "out.truncate(base);", "out.truncate(start);", "postcondition not satisfied"),
        # F67: shared identifier, two consecutive frames and original slot actions.
        ("payload", SPLIT_DELTA, "out.extend_from_slice(id);", "out.extend_from_slice(id); out.push(0);", "postcondition not satisfied"),
        ("payload", SPLIT_DELTA, "write(out, &changes.deleted)?", "write(Vec::new(), &changes.deleted)?", "postcondition not satisfied"),
        ("payload", SPLIT_DELTA, "write(first, &changes.replaced)", "write(Vec::new(), &changes.replaced)", "postcondition not satisfied"),
        ("payload", SPLIT_DELTA, "write(first, &changes.replaced)", "write(first, &Vec::new())", "postcondition not satisfied"),
        ("parts", INDEX_LINK, "data.split_at_checked(width)", "data.split_at_checked(width.saturating_add(1))", "postcondition not satisfied"),
        ("maps", INDEX_LINK, "if input.is_empty()", "if input.len() <= 40", "postcondition not satisfied"),
        ("maps", INDEX_LINK, "let (replaced, tail) = read(rest)?;", "let (replaced, tail) = read(rest)?; if replaced.is_empty() { return Ok(None); }", "postcondition not satisfied"),
        ("maps", INDEX_LINK, "if !tail.is_empty()", "if tail.len() > 1", "postcondition not satisfied"),
        ("maps", INDEX_LINK, "let (deleted, rest) = read(input)?;", "let (deleted, rest) = read(input)?; if rest.is_empty() { return Ok(Some((deleted, Vec::new()))); }", "postcondition not satisfied"),
        ("action", BITMAP_SLOT, "(set(deleted, pos), set(replaced, pos))", "(set(deleted, pos), set(replaced, 0))", "postcondition not satisfied"),
    ]),
    ("F62", "verus", "compat/verify/fori_fsmn.rs", set(), [
        ("header", INDEX_FSMN, "match version {", "match version & 3 {", "postcondition not satisfied"),
        ("header", INDEX_FSMN, "data.split_at_checked(8)", "data.split_at_checked(4)", "assertion failed"),
        ("header", INDEX_FSMN, "Token::Timestamp(stamp)", "Token::Opaque(stamp)", "postcondition not satisfied"),
        ("header", INDEX_FSMN, "Token::Timestamp(stamp), rest", "Token::Timestamp(stamp), data", "postcondition not satisfied"),
        ("header", INDEX_FSMN, "find(data)", "find(input)", "assertion failed"),
        ("header", INDEX_FSMN, "find(data).ok_or(Failure::Invalid)?", "find(data).ok_or(Failure::Version)?", "postcondition not satisfied"),
        ("header", INDEX_FSMN, "tail.split_at_checked(1)", "tail.split_at_checked(0)", "assertion failed"),
        ("header", INDEX_FSMN, "Token::Opaque(opaque)", "Token::Opaque(tail)", "postcondition not satisfied"),
        ("header", INDEX_FSMN, "_ => Err(Failure::Version)", "_ => Err(Failure::Invalid)", "postcondition not satisfied"),
        ("parse", INDEX_FSMN, "if size != data.len()", "if size > data.len()", "assertion failed"),
        ("parse", INDEX_FSMN, "if size != data.len()", "if size <= data.len()", "postcondition not satisfied"),
        ("parse", INDEX_FSMN, "&mut data, count, trailer, read", "&mut data, usize::MAX, trailer, read", "assertion failed"),
        ("header", INDEX_FSMN, "let (opaque, tail) =", "if n == 0 { return Err(Failure::Invalid); } let (opaque, tail) =", "postcondition not satisfied"),
        ("parse", INDEX_FSMN, "if !data.is_empty()", "if data.len() > 1", "assertion failed"),
        ("parse", INDEX_FSMN, "let dirty = decode::bitmap", "let dirty = Vec::<u64>::new(); let _ = decode::bitmap", "assertion failed"),
        ("header", INDEX_FSMN, "Token::Opaque(opaque), rest", "Token::Opaque(input), rest", "postcondition not satisfied"),
    ]),
    ("F64", "verus", "compat/verify/fori_additions.rs", set(), [
        ("load", INDEX_ADDITIONS, "if pos == len", "if pos <= len", "postcondition not satisfied"),
        ("load", INDEX_ADDITIONS, "if pos == len", "if pos > len", r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("load", INDEX_ADDITIONS, "Some(read(pos)?)", "Some(read(0)?)", r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("load", INDEX_ADDITIONS, "Ok(Pending { pos, row })", "Ok(Pending { pos: 0, row })", "postcondition not satisfied"),
        ("drain", INDEX_ADDITIONS, "let mut state = initial;", "p.row = None; let mut state = initial;", "invariant not satisfied before loop"),
        ("drain", INDEX_ADDITIONS, "Ok(false) => return Ok(state),", "Ok(false) => {},", "assertion failed"),
        ("drain", INDEX_ADDITIONS, "Ok(true) => {}", "Ok(true) => return Ok(state),", "postcondition not satisfied"),
        ("drain", INDEX_ADDITIONS, "match before(row) {", "match before(row) { Err(_) if p.pos == 0 => return Ok(state),", "postcondition not satisfied"),
        ("drain", INDEX_ADDITIONS, "Ok(true) => {}", "Ok(true) => continue,", "decreases not satisfied at continue"),
        ("drain", INDEX_ADDITIONS, "p.pos += 1;", "p.pos += 0;", "invariant not satisfied at end of loop body"),
        ("drain", INDEX_ADDITIONS, "p.pos += 1;", "p.pos += 2;", "possible arithmetic underflow/overflow"),
        ("drain", INDEX_ADDITIONS, "p.row = None;", "p.row = Some(row);", "postcondition not satisfied"),
        ("drain", INDEX_ADDITIONS, "Ok(next) => Some(next),", "Ok(_) => Some(row),", "invariant not satisfied at end of loop body"),
        ("drain", INDEX_ADDITIONS, "state = match push(state, row) {", "state = match push(state, row) { Ok(s) if p.pos == 0 => return Ok(s),", "postcondition not satisfied"),
        ("drain", INDEX_ADDITIONS, "p.row = match read(p.pos) {", "p.row = match read(p.pos) { Err(_) if p.pos == 1 => return Ok(state),", "postcondition not satisfied"),
    ]),
    ("F65", "verus", "compat/verify/fori_compare.rs", set(), [
        ("compare", SPLIT_WALK, "(0, 0);", "(1, 0);", "invariant not satisfied before loop"),
        ("compare", SPLIT_WALK, "(0, 0);", "(0, 1);", "invariant not satisfied before loop"),
        ("compare", SPLIT_WALK, "next.is_none() && j < n", "next.is_none() && j <= n", r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("compare", SPLIT_WALK, "old.is_none() && i < m", "old.is_none() && i <= m", r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("compare", SPLIT_WALK, "match b(j)", "match b(0)", "assertion failed"),
        ("compare", SPLIT_WALK, "match a(i)", "match a(0)", "assertion failed"),
        ("compare", SPLIT_WALK, "(None, Some(row)) => Edit::Add(row)", "(None, Some(_)) => return Ok(state)", "postcondition not satisfied"),
        ("compare", SPLIT_WALK, "(Some(_), None) => Edit::Delete(i)", "(Some(_), None) => return Ok(state)", "postcondition not satisfied"),
        ("compare", SPLIT_WALK, "cmp(i, before, row)", "cmp(i, row, before)", "assertion failed"),
        ("compare", SPLIT_WALK, "Step::Add => Edit::Add(row)", "Step::Add => Edit::Add(before)", "assertion failed"),
        ("compare", SPLIT_WALK, "Step::Delete => Edit::Delete(i)", "Step::Delete => Edit::Delete(j)", "assertion failed"),
        ("compare", SPLIT_WALK, "Step::Match => Edit::Match(i, before, row)", "Step::Match => Edit::Match(i, row, before)", "assertion failed"),
        ("compare", SPLIT_WALK, "old = None;", "old = old;", "invariant not satisfied at end of loop body"),
        ("compare", SPLIT_WALK, "next = None;", "next = next;", "invariant not satisfied at end of loop body"),
        ("compare", SPLIT_WALK, "i += 1;", "i += 0;", "assertion failed"),
        ("compare", SPLIT_WALK, "j += 1;", "j += 0;", "assertion failed"),
        ("compare", SPLIT_WALK, "match push(state, edit)", "match push(state, Edit::Delete(i))", "assertion failed"),
    ]),
    ("F66", "verus", "compat/verify/fori_rollover.rs", set(), [
        ("new", SPLIT_DELTA, "count: 0,", "count: 1,", "postcondition not satisfied"),
        ("new", SPLIT_DELTA, "added: 0,", "added: 1,", "postcondition not satisfied"),
        ("resolve", SPLIT_DELTA, "return Ok((id, None));", "*changes = new(); return Ok((id, None));", "postcondition not satisfied"),
        ("resolve", SPLIT_DELTA, "*changes = new();", "changes.count = 0;", "postcondition not satisfied"),
        ("resolve", SPLIT_DELTA, "*changes = new();", "*changes = new(); changes.deleted.push(1);", "postcondition not satisfied"),
        ("resolve", SPLIT_DELTA, "Ok((id, Some(base)))\n}", "Ok((id, None))\n}", "postcondition not satisfied"),
        ("entries", SPLIT_DELTA, "let v = field(version)", "let v = field(changes.count)", "postcondition not satisfied"),
        ("entries", SPLIT_DELTA, "let n = field(changes.count)", "let n = field(changes.added)", "postcondition not satisfied"),
        ("entries", SPLIT_DELTA, "b'C', v[0]", "b'X', v[0]", "assertion failed"),
        ("entries", SPLIT_DELTA, "n[1], n[2], n[3]];", "n[2], n[1], n[3]];", "postcondition not satisfied"),
        ("entries", SPLIT_DELTA, "out.extend_from_slice(&changes.replacements);", "out.extend_from_slice(&changes.additions);", "assertion failed"),
        ("entries", SPLIT_DELTA, "out.extend_from_slice(&changes.additions);", "out.extend_from_slice(&changes.replacements);", "assertion failed"),
        ("payload", SPLIT_DELTA, "out.extend_from_slice(id);", "out.push(0);", "postcondition not satisfied"),
        ("payload", SPLIT_DELTA, "write(out, &changes.deleted)", "write(out, &changes.replaced)", "postcondition not satisfied"),
        ("payload", SPLIT_DELTA, "write(first, &changes.replaced)", "write(first, &changes.deleted)", "postcondition not satisfied"),
        ("payload", SPLIT_DELTA, "write(first, &changes.replaced)", "Ok(first)", "postcondition not satisfied"),
        ("entries", SPLIT_DELTA, "u32::try_from(link.len()).ok()?", "link.len() as u32", "precondition not satisfied"),
        ("append", SPLIT_DELTA, "b'k', n[0]", "b'K', n[0]", "assertion failed"),
        ("append", SPLIT_DELTA, "n[2], n[3]]);", "n[3], n[2]]);", "postcondition not satisfied"),
        ("append", SPLIT_DELTA, "out.extend_from_slice(link);", "out.push(0);", "assertion failed"),
    ]),
    ("F69", "verus", "compat/verify/fori_split_emit.rs", set(), [
        ("start", SPLIT_EMIT, 'previous: b""', 'previous: b"x"', "postcondition not satisfied"),
        ("start", SPLIT_EMIT, "count: 0, added: 0", "count: 1, added: 0", "postcondition not satisfied"),
        ("start", SPLIT_EMIT, "count: 0, added: 0", "count: 0, added: 1", "postcondition not satisfied"),
        ("push", SPLIT_EMIT, "return Ok(Some(s))", "return Ok(None)", "postcondition not satisfied"),
        ("push", SPLIT_EMIT, "write(true, entry, path, s.previous)?;", "", "postcondition not satisfied"),
        ("push", SPLIT_EMIT, "write(false, entry, empty, empty)?;", "", "postcondition not satisfied"),
        ("push", SPLIT_EMIT, "write(true, entry, path, s.previous)", "write(true, entry, path, path)", r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("push", SPLIT_EMIT, "write(true, entry, path, s.previous)", "write(false, entry, path, s.previous)", r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("push", SPLIT_EMIT, "write(false, entry, empty, empty)", "write(false, entry, empty, s.previous)", r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("push", SPLIT_EMIT, "write(false, entry, empty, empty)", "write(true, entry, empty, empty)", r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("push", SPLIT_EMIT, "(true, path)", "(true, s.previous)", "postcondition not satisfied"),
        ("push", SPLIT_EMIT, "(false, s.previous)", "(false, empty)", "postcondition not satisfied"),
        ("push", SPLIT_EMIT, "tally::increment(s.count, s.added, named)", "tally::increment(s.count, s.added, !named)", "postcondition not satisfied"),
        ("push", SPLIT_EMIT, "return Ok(None) };", "return Ok(Some(s)) };", "postcondition not satisfied"),
        ("push", SPLIT_EMIT, "State { previous, count, added }", "State { previous, count: added, added: count }", "postcondition not satisfied"),
        ("push", SPLIT_EMIT, "write(true, entry, path, s.previous)?;", "let _ = write(true, entry, path, s.previous);", "postcondition not satisfied"),
    ]),
    ("F70", "verus", "compat/verify/fori_row.rs", set(), [
        ("write", INDEX_ROW, "let start = out.len();", "let start = 0usize;", "assertion failed"),
        ("write", INDEX_ROW, "prefix(out, stat, id,", "prefix(out, stat, path,", "postcondition not satisfied"),
        ("write", INDEX_ROW, "prefix(out, stat, id,", "prefix(out, (stat.0, 0), id,", "postcondition not satisfied"),
        ("write", INDEX_ROW, "flags, stage, path.len());", "flags, 0, path.len());", "postcondition not satisfied"),
        ("write", INDEX_ROW, "flags, stage, path.len());", "flags, stage, 0);", "postcondition not satisfied"),
        ("write", INDEX_ROW, "suffix(out, start, path, v4)?;", "suffix(out, start, id, v4)?;", "postcondition not satisfied"),
        ("write", INDEX_ROW, "suffix(out, start, path, v4)?;", "suffix(out, start, path, None)?;", "postcondition not satisfied"),
        ("write", INDEX_ROW, "suffix(out, start, path, v4)?;", "suffix(out, start, path, v4)?; out.push(0);", "postcondition not satisfied"),
        ("prefix", INDEX_ROW, "fixed::write(out, id, bits, extra);", "fixed::write(out, id, bits, 0);", "assertion failed"),
        ("prefix", INDEX_ROW, "fixed::write(out, id, bits, extra);", "fixed::write(out, id, 0, extra);", "assertion failed"),
        ("prefix", INDEX_ROW, "flags.encode(stage, len)", "flags.encode(0, len)", "assertion failed"),
        ("suffix", INDEX_ROW, "compress::write(out, previous, path, restart)?;", "compress::write(out, path, path, restart)?;", "assertion failed"),
        ("suffix", INDEX_ROW, "compress::write(out, previous, path, restart)?;", "compress::write(out, previous, path, false)?;", "assertion failed"),
        ("suffix", INDEX_ROW, "plain::write(out, start, path);", "plain::write(out, 0, path);", "postcondition not satisfied"),
        ("suffix", INDEX_ROW, "plain::write(out, start, path);", "plain::write(out, start, b\"\");", "assertion failed"),
        ("read", INDEX_HEADER, "data.len() < 42 + width", "data.len() <= 42 + width", "postcondition not satisfied"),
        ("read", INDEX_HEADER, "data.len() < 42 + width", "data.len() < 40 + width", "assertion failed"),
        ("read", INDEX_HEADER, "return Err(Failure::Truncated);", "return Err(Failure::Unsupported);", "postcondition not satisfied"),
        ("read", INDEX_HEADER, "return Err(Failure::Truncated);", "*data = b\"\"; return Err(Failure::Truncated);", "postcondition not satisfied"),
        ("read", INDEX_HEADER, "*data = fields.tail;", "*data = fields.id;", "postcondition not satisfied"),
        ("read", INDEX_HEADER, "stat_words::read(fields.stat, decode)", "stat_words::read(fields.id, decode)", "postcondition not satisfied"),
        ("read", INDEX_HEADER, "let (bits, extra) = flags?;", "let (bits, extra) = flags.ok().ok_or(Failure::Truncated)?;", "postcondition not satisfied"),
        ("read", INDEX_HEADER, "let (bits, extra) = flags?;", "let (bits, extra) = flags.unwrap_or((0, 0));", "postcondition not satisfied"),
        ("read", INDEX_HEADER, "let (bits, extra) = flags?;", "let (bits, extra) = flags?; *data = fields.tail;", "postcondition not satisfied"),
        ("read", INDEX_HEADER, "stat, mode, id: fields.id", "stat, mode: stat.size, id: fields.id", "postcondition not satisfied"),
        ("read", INDEX_HEADER, "id: fields.id, bits, extra", "id: fields.stat, bits, extra", "postcondition not satisfied"),
        ("read", INDEX_HEADER, "id: fields.id, bits, extra", "id: fields.id, bits: extra, extra: bits", "postcondition not satisfied"),
        ("read", INDEX_HEADER, "id: fields.id, bits, extra", "id: fields.id, bits, extra: 0", "postcondition not satisfied"),
        ("read", INDEX_HEADER, "id: fields.id, bits, extra", "id: fields.id, bits: bits & 4095, extra", "postcondition not satisfied"),
    ]),
    ("F75", "verus", "compat/verify/fori_arena.rs", set(), [
        ("expand", INDEX_ARENA, "let start = names.len();", "let start = 0usize;", "postcondition not satisfied"),
        ("expand", INDEX_ARENA, "data, start, previous, limit, expected, find", "data, start, 0, limit, expected, find", "postcondition not satisfied"),
        ("expand", INDEX_ARENA, "data, start, previous, limit, expected, find", "data, start, start, limit, expected, find", "postcondition not satisfied"),
        ("expand", INDEX_ARENA, "data, start, previous, limit, expected, find", "data, start, previous, start, expected, find", "postcondition not satisfied"),
        ("expand", INDEX_ARENA, "data, start, previous, limit, expected, find", "data, start, previous, limit, previous, find", "postcondition not satisfied"),
        ("expand", INDEX_ARENA, "let start = names.len();", "names.clear(); let start = names.len();", "postcondition not satisfied"),
        ("expand", INDEX_ARENA, "copy(names, parts.prefix);", "copy(names, 0..parts.prefix.end);", "assertion failed"),
        ("expand", INDEX_ARENA, "copy(names, parts.prefix);", "copy(names, parts.prefix.start..start);", "assertion failed"),
        ("expand", INDEX_ARENA, "copy(names, parts.prefix);", "copy(names, 0..0);", "assertion failed"),
        ("expand", INDEX_ARENA, "copy(names, parts.prefix);", "copy(names, 0..parts.prefix.end - parts.prefix.start);", "assertion failed"),
        ("expand", INDEX_ARENA, "names.extend_from_slice(parts.suffix);", "names.extend_from_slice(data);", "assertion failed"),
        ("expand", INDEX_ARENA, "names.extend_from_slice(parts.suffix);", "names.push(0); names.extend_from_slice(parts.suffix);", "assertion failed"),
        ("expand", INDEX_ARENA, "names.extend_from_slice(parts.suffix);", "names.extend_from_slice(&[]);", "assertion failed"),
        ("expand", INDEX_ARENA, "Ok((start, parts.len))", "Ok((names.len(), parts.len))", "postcondition not satisfied"),
        ("expand", INDEX_ARENA, "Ok((start, parts.len))", "Ok((start, parts.suffix.len()))", "postcondition not satisfied"),
        ("expand", INDEX_ARENA, "Ok((start, parts.len))", "*data = b\"\"; Ok((start, parts.len))", "postcondition not satisfied"),
    ]),
    ("F76", "verus", "compat/verify/fori_scan.rs", set(), [
        ("admit", LAYOUT_SCAN, "42 + width;", "41 + width;", "postcondition not satisfied"),
        ("admit", LAYOUT_SCAN, "42 + width;", "42usize;", "postcondition not satisfied"),
        ("admit", LAYOUT_SCAN, "(count <= available / minimum).then_some", "(count < available / minimum).then_some", "postcondition not satisfied"),
        ("admit", LAYOUT_SCAN, "then_some(count as u32)", "then_some(available as u32)", "postcondition not satisfied"),
        ("collect", LAYOUT_SCAN, "let mut i = 0u32;", "let mut i = 1u32;", "invariant not satisfied before loop"),
        ("collect", LAYOUT_SCAN, "while i < count {", "while i <= count {", r"Call to non-static function fails to satisfy `callee\.requires\(args\)`"),
        ("collect", LAYOUT_SCAN, "next(i, previous, cursor)", "next(0, previous, cursor)", "assertion failed"),
        ("collect", LAYOUT_SCAN, "next(i, previous, cursor)", "next(i, None, cursor)", "assertion failed"),
        ("collect", LAYOUT_SCAN, "let row = result?;", "let Ok(row) = result else { return Ok(()) };", "postcondition not satisfied"),
        ("collect", LAYOUT_SCAN, "rows.push(row);", "rows.push(row); rows.push(row);", "invariant not satisfied at end of loop body"),
        ("collect", LAYOUT_SCAN, "rows.push(row);", "rows.clear(); rows.push(row);", "invariant not satisfied at end of loop body"),
        ("collect", LAYOUT_SCAN, "previous = Some(row);", "previous = None;", "invariant not satisfied at end of loop body"),
        ("collect", LAYOUT_SCAN, "i += 1;", "i += 0;", "decreases not satisfied at end of loop"),
        ("collect", LAYOUT_SCAN, "let result = next(i, previous, cursor);", "let mut stale = *cursor; let result = next(i, previous, &mut stale);", "assertion failed"),
    ]),
    ("F77", "verus", PLAIN_FIELDS, set(), [
        ("collect", LAYOUT_SCAN, "let row = result?;", "let row = result?; if i > 0 { return Ok(()); }", "postcondition not satisfied"),
        ("collect", LAYOUT_SCAN, "rows.push(row);", "rows.push(previous.unwrap_or(row));", "invariant not satisfied at end of loop body"),
        ("collect", LAYOUT_SCAN, "let result = next(i, previous, cursor);", "let saved = *cursor; let result = next(i, previous, cursor); if result.is_err() { *cursor = saved; }", "assertion failed"),
        ("read", INDEX_HEADER, "let (bits, extra) = flags?;", "let (bits, extra) = flags?; if extra != 0 { *data = fields.tail; }", "postcondition not satisfied"),
        ("read", INDEX_HEADER, "id: fields.id, bits, extra", "id: fields.tail, bits, extra", "postcondition not satisfied"),
        ("expected", INDEX_FLAGS, "    (bits & 4095) as usize", "    (bits & 2047) as usize", "postcondition not satisfied"),
        ("read", INDEX_UNCOMPRESSED, "name::next(input, header, len)?", "name::next(input, header % 4, len)?", "postcondition not satisfied"),
        ("next", INDEX_NAME, "    Some(next)", "    Some(padding)", "postcondition not satisfied"),
        ("read", PLAIN_FIELDS, "let header = size - tail.len();", "let header = 0usize;", "postcondition not satisfied"),
        ("read", PLAIN_FIELDS, "Ok((i, size, h.id, h.bits, path))", "Ok((i, tail.len(), h.id, h.bits, path))", "postcondition not satisfied"),
        ("read", PLAIN_FIELDS, "Ok((i, size, h.id, h.bits, path))", "Ok((i, size, path, h.bits, h.id))", "postcondition not satisfied"),
        ("lookup", PLAIN_FIELDS, "let offset = (at + header) as u32;", "let offset = header as u32;", "assertion failed"),
        ("lookup", PLAIN_FIELDS, "let length = row.4.len() as u32;", "let length = flags::expected(row.3) as u32;", "assertion failed"),
        ("collect", LAYOUT_SCAN, "previous = Some(row);", "if previous.is_none() { previous = Some(row); }", "invariant not satisfied at end of loop body"),
        ("read", INDEX_COMPRESSED, "previous.checked_sub(strip)", "used.checked_sub(strip)", "postcondition not satisfied"),
        ("read", INDEX_COMPRESSED, "*data = rest;", "*data = suffix;", "postcondition not satisfied"),
        ("read", INDEX_COMPRESSED, "keep, suffix.len(), limit)", "keep, suffix.len(), used)", "postcondition not satisfied"),
        ("read", INDEX_HEADER, "id: fields.id, bits, extra", "id: fields.id, bits: bits & 0xbfff, extra", "postcondition not satisfied"),
        ("read", V4_FIELDS, "Some(row) => row.len, None => 0", "Some(row) => row.start, None => 0", "postcondition not satisfied"),
        ("read", V4_FIELDS, "c.used += parts.len;", "c.used = parts.len;", "postcondition not satisfied"),
        ("read", V4_FIELDS, "let expected = flags::expected(h.bits);", "let expected = flags::expected(h.extra);", "postcondition not satisfied"),
        ("read", V4_FIELDS, "bits: h.bits, field, start, len: parts.len", "bits: h.bits, field: c.data, start, len: parts.len", "postcondition not satisfied"),
        ("read", V4_FIELDS, "bits: h.bits, field, start, len: parts.len", "bits: h.bits, field, start: c.used, len: parts.len", "postcondition not satisfied"),
        ("scan", FIELD_HANDOFF, "if e.version == 4 {", "if e.version == 3 {", "postcondition not satisfied"),
        ("scan", FIELD_HANDOFF, "e.body.len().saturating_mul(8)", "e.rows.len().saturating_mul(8)", "assertion failed"),
        ("scan", FIELD_HANDOFF, "super::check(e.rows, width, e.count, j)", "super::check(e.rows, width, 0, j)", "postcondition not satisfied"),
        ("scan", FIELD_HANDOFF, "v4_fields::check(e.rows, width, e.count, limit)", "v4_fields::check(e.rows, width, e.count, usize::MAX)", "postcondition not satisfied"),
        ("image", FIELD_HANDOFF, "match envelope::finish(body, rest)", "match envelope::finish(body, e.rows)", "assertion failed"),
        ("image", FIELD_HANDOFF, "match envelope::finish(body, rest)", "match envelope::finish(bytes.len(), rest)", "assertion failed"),
    ]),
    ("F79", "verus", "compat/verify/fori_envelope.rs", set(), [
        ("word", INDEX_ENVELOPE, "(s[at] as u32) * 0x1000000", "(s[at] as u32) * 0x10000", "postcondition not satisfied"),
        ("word", INDEX_ENVELOPE, "s[at + 3] as u32", "s[at + 2] as u32", "postcondition not satisfied"),
        ("read", INDEX_ENVELOPE, "bytes.len().checked_sub(width)", "bytes.len().checked_sub(20)", "postcondition not satisfied"),
        ("read", INDEX_ENVELOPE, "bytes.split_at_checked(end)", "bytes.split_at_checked(bytes.len())", "postcondition not satisfied"),
        ("read", INDEX_ENVELOPE, "end < 8 || word", "end < 12 || word", "postcondition not satisfied"),
        ("read", INDEX_ENVELOPE, "word(body, 0) != 0x4449_5243", "word(body, 0) == 0x4449_5243", "postcondition not satisfied"),
        ("read", INDEX_ENVELOPE, "let version = word(body, 4);", "let version = word(body, 0);", "postcondition not satisfied"),
        ("read", INDEX_ENVELOPE, "(2..=4).contains", "(1..=4).contains", "postcondition not satisfied"),
        ("read", INDEX_ENVELOPE, "(2..=4).contains", "(2..=3).contains", "postcondition not satisfied"),
        ("read", INDEX_ENVELOPE, "return Err(Failure::Version);", "return Err(Failure::Invalid);", "postcondition not satisfied"),
        ("read", INDEX_ENVELOPE, "body.split_at_checked(12)", "body.split_at_checked(13)", "assertion failed"),
        ("read", INDEX_ENVELOPE, "word(body, 8) as usize", "word(body, 4) as usize", "postcondition not satisfied"),
        ("read", INDEX_ENVELOPE, "Ok(Envelope { body, trailer, rows, version, count })", "Ok(Envelope { body: bytes, trailer, rows, version, count })", "postcondition not satisfied"),
        ("read", INDEX_ENVELOPE, "Ok(Envelope { body, trailer, rows, version, count })", "Ok(Envelope { body, trailer: rows, rows, version, count })", "postcondition not satisfied"),
        ("read", INDEX_ENVELOPE, "Ok(Envelope { body, trailer, rows, version, count })", "Ok(Envelope { body, trailer, rows: body, version, count })", "postcondition not satisfied"),
        ("read", INDEX_SECTIONS, "extension::payload(&mut rest, body, len as usize)", "extension::payload(&mut rest, input.len(), len as usize)", "invariant not satisfied at end of loop body"),
        ("finish", INDEX_ENVELOPE, "let end = body - rest.len();", "let end = rest.len();", "postcondition not satisfied"),
        ("finish", INDEX_ENVELOPE, "let end = body - rest.len();", "let end = body;", "postcondition not satisfied"),
        ("finish", INDEX_ENVELOPE, "sections::read(rest, body)?", "sections::read(rest, rest.len())?", "postcondition not satisfied"),
        ("finish", INDEX_ENVELOPE, "sections::read(rest, body)?", "sections::read(&[], body)?", "postcondition not satisfied"),
        ("finish", INDEX_ENVELOPE, "sections::read(rest, body)?", "sections::read(rest, body).unwrap_or(Vec::new())", "postcondition not satisfied"),
        ("finish", INDEX_ENVELOPE, "Ok((end, extensions))", "Ok((end, Vec::new()))", "postcondition not satisfied"),
    ]),
    ("F81", "verus", "compat/verify/fori_metadata.rs", set(), [
        ("get", INDEX_METADATA, "dispatch::first(rows, tag)?", "dispatch::first(&[], tag)?", "postcondition not satisfied"),
        ("get", INDEX_METADATA, "bytes.get(ext.payload.start..ext.payload.end)", "bytes.get(0..ext.payload.end)", "postcondition not satisfied"),
        ("get", INDEX_METADATA, "bytes.get(ext.payload.start..ext.payload.end)", "bytes.get(ext.payload.start..bytes.len())", "postcondition not satisfied"),
        ("get", INDEX_METADATA, "bytes.get(ext.payload.start..ext.payload.end)", "bytes.get(ext.payload.end..ext.payload.end)", "postcondition not satisfied"),
        ("monitor", INDEX_METADATA, "get(bytes, rows, &[0x6c, 0x69, 0x6e, 0x6b])", 'get(bytes, rows, &[0x4c, 0x49, 0x4e, 0x4b])', "postcondition not satisfied"),
        ("monitor", INDEX_METADATA, "get(bytes, rows, &[0x73, 0x64, 0x69, 0x72])", "link", "postcondition not satisfied"),
        ("monitor", INDEX_METADATA, "extension::admit(unnamed, sparse, link, marker, width)?", "extension::admit(false, sparse, link, marker, width)?", "postcondition not satisfied"),
        ("monitor", INDEX_METADATA, "extension::admit(unnamed, sparse, link, marker, width)?", "extension::admit(unnamed, false, link, marker, width)?", "postcondition not satisfied"),
        ("monitor", INDEX_METADATA, "extension::admit(unnamed, sparse, link, marker, width)?", "extension::admit(unnamed, sparse, marker, link, width)?", "postcondition not satisfied"),
        ("monitor", INDEX_METADATA, "extension::admit(unnamed, sparse, link, marker, width)?", "extension::admit(unnamed, sparse, link, marker, 20)?", "postcondition not satisfied"),
        ("monitor", INDEX_METADATA, "if extension::admit", "if !extension::admit", "postcondition not satisfied"),
        ("monitor", INDEX_METADATA, "Ok(get(bytes, rows, &[0x46, 0x53, 0x4d, 0x4e]))", "Ok(marker)", "postcondition not satisfied"),
        ("monitor", INDEX_METADATA, "        Ok(None)\n", "        Ok(link)\n", "postcondition not satisfied"),
        ("monitor", INDEX_METADATA, "        Ok(None)\n", "        Ok(get(bytes, rows, &[0x46, 0x53, 0x4d, 0x4e]))\n", "postcondition not satisfied"),
    ]),
    ("F82", "verus", "compat/verify/fori_components.rs", set(), [
        ("scan", INDEX_COMPONENTS, "let mut start = prefix;", "let mut start = 0usize;", "invariant not satisfied before loop"),
        ("scan", INDEX_COMPONENTS, "let mut level = depth;", "let mut level = 0usize;", "invariant not satisfied before loop"),
        ("scan", INDEX_COMPONENTS, "find(suffix) else", "find(tail) else", "precondition not satisfied"),
        ("scan", INDEX_COMPONENTS, "Ok((start, level))", "Ok((prefix, level))", "postcondition not satisfied"),
        ("scan", INDEX_COMPONENTS, "Ok((start, level))", "Ok((start, depth))", "postcondition not satisfied"),
        ("scan", INDEX_COMPONENTS, "Ok((start, level))", "Err(Failure::Invalid)", "postcondition not satisfied"),
        ("scan", INDEX_COMPONENTS, "start + n, byte, level)?", "start + n, 47, level)?", "postcondition not satisfied"),
        ("scan", INDEX_COMPONENTS, "start + n, byte, level)?", "start + n, byte, 128)?", "postcondition not satisfied"),
        ("scan", INDEX_COMPONENTS, "start + n, byte, level)?", "start + n, byte, level).map_err(|_| Failure::Invalid)?", "postcondition not satisfied"),
        ("scan", INDEX_COMPONENTS, "level += 1;", "level += 0;", "invariant not satisfied at end of loop body"),
        ("scan", INDEX_COMPONENTS, "suffix.get(n + 1..)", "suffix.get(n..)", "invariant not satisfied at end of loop body"),
        ("scan", INDEX_COMPONENTS, "suffix.get(n + 1..)", "suffix.get(suffix.len()..)", "invariant not satisfied at end of loop body"),
        ("find", "compat/verify/fori_components.rs", "s[i] == 0 || s[i] == 47", "s[i] == 47", "invariant not satisfied at end of loop body"),
        ("find", "compat/verify/fori_components.rs", "s[i] == 0 || s[i] == 47", "s[i] == 0", "invariant not satisfied at end of loop body"),
        ("check", "compat/verify/fori_components.rs", "components::scan(tail, start, depth, find)", "components::scan(tail, start, 0, find)", "assertion failed"),
    ]),
    ("F83", "verus", "compat/verify/fori_ranges.rs", set(), [
        ("scan", INDEX_RANGES, "let mut component = start;", "let mut component = 0usize;", "invariant not satisfied before loop"),
        ("scan", INDEX_RANGES, "while i < tail.len()", "while i <= tail.len()", "precondition not met: index in bounds for this access"),
        ("scan", INDEX_RANGES, "matches!(byte, 0 | b'/')", "byte == b'/'", "invariant not satisfied at end of loop body"),
        ("scan", INDEX_RANGES, "matches!(byte, 0 | b'/')", "byte == 0", "invariant not satisfied at end of loop body"),
        ("scan", INDEX_RANGES, "validate::separator(component, start + i, byte, active.len())?", "validate::separator(start, start + i, byte, active.len())?", "invariant not satisfied at end of loop body"),
        ("scan", INDEX_RANGES, "start + i, byte, active.len())?", "start + i, byte, dirs.len())?", "postcondition not satisfied"),
        ("scan", INDEX_RANGES, "start + i, byte, active.len())?", "start + i, byte, active.len()).map_err(|_| Failure::Invalid)?", "postcondition not satisfied"),
        ("scan", INDEX_RANGES, "stack::open(dirs, active, pos, count, component as u32);", "", "invariant not satisfied at end of loop body"),
        ("scan", INDEX_RANGES, "pos, count, component as u32);", "count, count, component as u32);", "invariant not satisfied at end of loop body"),
        ("scan", INDEX_RANGES, "pos, count, component as u32);", "pos, pos, component as u32);", "invariant not satisfied at end of loop body"),
        ("scan", INDEX_RANGES, "pos, count, component as u32);", "pos, count, i as u32);", "invariant not satisfied at end of loop body"),
        ("scan", INDEX_RANGES, "pos, count, component as u32);", "pos, count, (start + i) as u32);", "invariant not satisfied at end of loop body"),
        ("scan", INDEX_RANGES, "i += 1;", "i = tail.len();", "invariant not satisfied at end of loop body"),
        ("scan", INDEX_RANGES, "    Ok(())", "    Err(Failure::Depth)", "postcondition not satisfied"),
        ("check", "compat/verify/fori_ranges.rs", "components::scan(tail, start, depth, find)", "components::scan(tail, start, 0, find)", "assertion failed"),
        ("check", "compat/verify/fori_ranges.rs", "&mut active, tail, start, pos, count", "&mut active, tail, 0, pos, count", "assertion failed"),
        ("close", INDEX_STACK, "let n = d.len as usize;", "let n = d.end as usize;", "postcondition not satisfied"),
        ("close", INDEX_STACK, "if shared(n)", "if shared(0)", "postcondition not satisfied"),
        ("close", INDEX_STACK, "d.end = pos;", "d.end = 0;", "invariant not satisfied at end of loop body"),
        ("open", INDEX_STACK, "active.push(dirs.len());", "active.push(len as usize);", "postcondition not satisfied"),
        ("scan", INDEX_RANGES, "pos, count, component as u32);", "pos, count, (component - start) as u32);", "invariant not satisfied at end of loop body"),
        ("same", ANCESTORS, "n > prev.len() || n > path.len()", "n > prev.len() || n >= path.len()", "postcondition not satisfied"),
        ("same", ANCESTORS, "if prev[i] != path[i]", "if prev[i] == path[i]", "assertion failed"),
        ("step", ANCESTORS, "same(prev, path, n)", "same(prev, prev, n)", "unable to prove post-condition of closure"),
        ("step", ANCESTORS, "dirs.as_mut_slice(), active, pos, matches", "dirs.as_mut_slice(), active, count, matches", "precondition not satisfied"),
        ("step", ANCESTORS, "path.split_at(start)", "path.split_at(0)", "precondition not satisfied"),
        ("step", ANCESTORS, "ranges::scan(dirs, active, tail, start, pos, count)", "ranges::scan(dirs, active, tail, start, pos, pos)", "precondition not satisfied"),
        ("rows", ANCESTORS, "prev = path;", "prev = &[];", "invariant not satisfied at end of loop body"),
        ("close", INDEX_STACK, "d.end = pos;", "d.end = pos.saturating_sub(1);", "invariant not satisfied at end of loop body"),
        ("open", INDEX_STACK, "dirs.push(Directory { first: pos, end: count, len });", "dirs.push(Directory { first: 0, end: count, len });", "postcondition not satisfied"),
        ("scan", INDEX_RANGES, "pos, count, component as u32);", "pos, count, start as u32);", "invariant not satisfied at end of loop body"),
        ("rows", ANCESTORS, "let path = paths[i];", "let path = paths[0];", "precondition not satisfied"),
        ("rows", ANCESTORS, "prev, path, i as u32, count)", "prev, path, 0, count)", "precondition not satisfied"),
        ("rows", ANCESTORS, "first <= row && row < end", "first < row && row < end", "assertion failed"),
        ("rows", ANCESTORS, "first <= row && row < end", "first <= row && row <= end", "assertion failed"),
        ("rows", ANCESTORS, "same(paths[first], paths[row], r.len as usize)", "same(paths[first], paths[row], 0)", "assertion failed"),
        ("rows", ANCESTORS, "same(paths[first], paths[row], r.len as usize)", "same(paths[0], paths[row], r.len as usize)", "assertion failed"),
        ("rows", ANCESTORS, "let end = r.end as usize;", "let end = paths.len();", "assertion failed"),
    ]),
    ("R06", "verus", "compat/verify/prune.rs", set(), [
        ("prune", DECISION, "reachable || mtime > expire", "mtime > expire", "postcondition not satisfied"),
        ("prune", DECISION, "mtime > expire", "mtime < expire", "postcondition not satisfied"),
        ("duplicate", DECISION, "if !packed {", "if packed {", "postcondition not satisfied"),
        ("duplicate", DECISION, "if !packed {\n        Action::Keep\n    } else if dry_run",
         "if !packed { Action::Keep } else if false", "postcondition not satisfied"),
        ("prune", DECISION, "mtime > expire {\n        Action::Keep\n    } else if dry_run",
         "mtime > expire { Action::Keep } else if false", "postcondition not satisfied"),
    ]),
    ("R07", "verus", "compat/verify/repack_order.rs", set(), [
        ("publish", REPACK_ORDER, "batch.install(i);", "", "invariant not satisfied at end of loop body"),
        ("publish", REPACK_ORDER, "batch.retire();", "", "precondition not satisfied"),
        ("publish", REPACK_ORDER, "batch.prune();", "", "postcondition not satisfied"),
        ("publish", REPACK_ORDER, "ret == 0 && remove", "remove", "precondition not satisfied"),
    ]),
    ("R05", "verus", "compat/verify/roots.rs", set(), [
        ("collect", ROOT_CALLS, f"roots.{call};", "", "postcondition not satisfied")
        for call in ("indexes()", "refs(&store)", "head(store)", "other_heads()", "rebase()", "reflogs()")
    ]),
    ("S03", "kani", ON_DISK + "s03_alternate", {"with_index_lock", "finish_index", "seal_index", "commit_locked_index", "commit", "rename", "delete"}, [
        ("commit_locked_index", DISK, "Some(name) => lock.commit_to(&name),", "Some(_) => lock.commit(),", "alternate publication target"),
    ]),
    ("S03", "kani", ON_DISK + "s03_names", {"with_index_lock", "finish_index", "seal_index", "commit", "rename", "delete"}, [
        ("commit", SRC + "lockfile.rs", "self.commit_to(&dest)", "self.commit_to(b\"other\")", "rename to protected target"),
    ]),
    ("S03", "kani", ON_DISK + "s03_seal", {"seal_index"}, [
        ("seal_index", DISK, "finalize(CSUM_HASH_IN_STREAM | csum_fsync);", "finalize(CSUM_HASH_IN_STREAM);", "request index sync"),
    ]),
    ("S03", "kani", ON_DISK + "s03_finish", {"finish_index"}, [
        ("finish_index", DISK, "if !write(lock) {", "if false && !write(lock) {", "commit after write"),
    ]),
    ("S04", "kani", ON_DISK + "s04_names", {"publish_split", "with_shared_temp", "finish_shared", "seal_index", "rename", "delete"}, [
        ("delete", SRC + "tempfile.rs", "ok &= unlink_or_warn(&self.filename) == 0;", 'ok &= unlink_or_warn(b"sharedindex.a") == 0;', "unlink temporary only"),
    ]),
    ("S04", "kani", ON_DISK + "s04_shared", {"finish_shared"}, [
        ("finish_shared", DISK, "if !written || !chmod() {", "if !chmod() {", "shared rename after write and chmod"),
    ]),
    ("S04", "kani", ON_DISK + "s04_split", {"publish_split"}, [
        ("publish_split", DISK, "Ok(false) => return false,", "Ok(false) => (),", "shared before split"),
    ]),
    ("S13", "kani", "object_file::proofs::s13_target", {"place_object"}, [
        ("place_object", SRC + "object_file.rs", "if link(tmpfile, filename) != 0 {", "if link(filename, tmpfile) != 0 {", "publish temporary to final only"),
    ]),
    ("S13", "kani", "odb::source_loose::s13_loose", {"publish_loose"}, [
        ("publish_loose", SRC + "odb/source_loose.rs", "    sync_close();", "", "closed before touch"),
    ]),
    ("S13", "kani", "pack_write::s13_names", {"stage_names", "pack_destination", "publish_pack"}, [
        ("stage_names", SRC + "pack_write.rs", 'rename(pack, "pack");', 'rename(pack, "idx");', "no index rename"),
    ]),
    ("S13", "kani", "object_file::s13_pack", {"publish_pack"}, [
        ("publish_pack", SRC + "object_file.rs", "    rename_idx(index);", "", "index published last"),
    ]),
    ("S10", "verus", "compat/verify/publication.rs", set(), [
        ("splice", SRC + "reftable/stack/publication.rs", "&names[last + 1..]", "&names[last..]", "postcondition not satisfied"),
        ("commit_tables", SRC + "reftable/stack/publication.rs", "pending.clear();", "", "postcondition not satisfied"),
        ("commit_tables", SRC + "reftable/stack/publication.rs", "list.push(b'\\n');", "", "invariant not satisfied at end of loop body"),
    ]),
    ("S10", "kani", "reftable::system::publication::s10_names", {"write_list", "publish_list", "Flock::commit"}, [
        ("Flock::commit", SRC + "reftable/system.rs", "check(file.rename(&target))", 'check(file.rename(b"other"))', "replace list only from lock"),
    ]),
    ("S10", "kani", "reftable::stack::s10_add", {"record_table", "commit_tables", "join_lines"}, [
        ("commit_tables", SRC + "reftable/stack/publication.rs", "pending.clear();", "", "no published table left for drop"),
    ]),
    ("S10", "kani", "reftable::stack::s10_pair", {"record_table", "commit_tables", "join_lines"}, [
        ("commit_tables", SRC + "reftable/stack/publication.rs", "pending.clear();", "pending.truncate(1);", "published pair disjoint from cleanup"),
    ]),
    ("S10", "kani", "reftable::stack::s10_list", {"publish_list"}, [
        ("publish_list", STACK, "    sync(lock)?;", "", "sync before commit"),
    ]),
    ("S10", "kani", "reftable::stack::s10_compact", {"publish_compaction"}, [
        ("publish_compaction", STACK, "let name = table()?;", "let name = None;", "table before list"),
    ]),
    ("S10", "kani", "reftable::stack::s10_range", {"replacement_names", "publish_compaction"}, [
        ("replacement_names", SRC + "reftable/stack/publication.rs", "&names[last + 1..]", "&names[last..]", "replace only compacted range"),
    ]),
    ("S11", "kani", "reftable::stack::s11_retry", {"retry_snapshot", "load_snapshot", "open_snapshot"}, [
        ("retry_snapshot", STACK, "        drop(fd);\n        pause();",
         "        drop(fd);\n        pause();\n        let mut stale = names; stale.truncate(1);\n"
         "        let (next, fresh) = read(stack)?; stale.extend(fresh); load(stack, &stale)?; return Ok(next);",
         "merge only second generation"),
    ]),
    ("S11", "kani", "reftable::stack::s11_deadline", {"retry_snapshot"}, [
        ("retry_snapshot", STACK, "tries > 3 && now >= deadline", "tries >= 3 && now >= deadline", "deadline before fourth attempt"),
    ]),
    ("S11", "kani", "reftable::stack::s11_read", {"parse_names", "open_snapshot"}, [
        ("parse_names", SRC + "reftable/basics.rs", "names.push(p[..next].to_vec());", "names.insert(0, p[..next].to_vec());", "open the parsed list exactly"),
    ]),
    ("S11", "kani", "reftable::stack::s11_retire", {"open_snapshot", "load_snapshot"}, [
        ("load_snapshot", STACK, "let reused = if reuse_open {", "let reused = if false {", "open only new listed table"),
    ]),
    ("S11", "kani", "reftable::stack::s11_snapshot", {"open_snapshot"}, [
        ("open_snapshot", STACK, "for name in names {\n        tables.push(open(name)?);", "for name in names.iter().rev() {\n        tables.push(open(name)?);", "open in list order"),
    ]),
    ('U02', 'kani', 'cache_entry::proofs::u02_worker', CE_POOL | {'get', 'clone', 'preload_skip', 'preload_thread', 'apply_valid'}, [
        ('preload_thread', SRC + 'preload_index.rs', '        let left = nr;',
         '        ce.mark_uptodate();\n        ce.clear_flags(CE_UPTODATE);\n        let left = nr;', 'no setter during worker'),
    ]),
    ('U02', 'kani', 'cache_entry::proofs::u02_views', CE_POOL | {'get', 'clone', 'preload_skip'}, [
        ('preload_skip', SRC + 'preload_index.rs', '    ce.stage() != 0 ||', '    ce.mark_uptodate();\n    ce.stage() != 0 ||', 'read only'),
        ('get', CE, '        &self.0[i]\n', '        &self.0[0]\n', 'selected entry'),
    ]),
    ('U01', 'kani', 'cache_entry::proofs::u01_layout', {'entry_size', 'chunk_size', 'fits', 'chunk_layout'}, [
        ('entry_size', CE, '(NAME_OFFSET + namelen).next_multiple_of', 'NAME_OFFSET.next_multiple_of', 'name fits'),
    ]),
    ('U01', 'kani', 'cache_entry::proofs::u01_lifetime', CE_POOL | {'clone'}, [
        ('release_chunk', CE, 'if refs == 0 {', 'if refs == 0 && false {', 'last owner frees'),
    ]),
    ('U01', 'kani', 'cache_entry::proofs::u01_retained', CE_POOL | {'swap', 'alloc_after', 'into_entries', 'clone'}, [
        ('clone', CE, 'head.refs.set(head.refs.get() + 1);\n        CeRef(self.0)', 'CeRef(self.0)', 'no live chunk freed'),
    ]),
    ('U01', 'kani', 'cache_entry::proofs::u01_rollover', CE_POOL, []),
    ('U01', 'kani', 'cache_entry::proofs::u01_transfer', CE_POOL | {'swap', 'alloc_after', 'into_entries'}, [
        ('alloc_after', CE, '&ce.name()[..copy_len]', '&ce.name()[..0]', 'prefix retained'),
    ]),
    *(('U03', 'kani', 'alloc::proofs::u03_' + name,
       {'node', 'deref', 'alloc_object_node', 'alloc_commit_node', 'alloc_tree_node', 'alloc_tag_node', 'alloc_blob_node', 'set_type'},
       [('set_type', SRC + 'alloc.rs', 'self.set_type_field(ty);', 'self.set_type_field(ObjectType::Blob);', 'node type')]
       if name == 'orders' else []) for name in ('orders', 'commit', 'tree', 'blob', 'tag', 'unknown')),
    ("S01", "kani", "tempfile::proofs::s01_lock_step", {"hold", "create_tempfile_mode", "close", "reopen", "commit", "rename", "rollback", "delete", "drop"}, [
        ("rename", TEMP, "if rename(&self.filename, path) != 0", "if rename(path, &self.filename) != 0", "single rename to target"),
    ]),
    ("S02", "kani", "tempfile::proofs::s02_handover", {"hold", "resolve_symlink", "create_tempfile_mode", "close", "rollback", "delete"}, [
        ("close", SRC + "lockfile.rs", "self.tempfile.as_mut().is_none_or(Tempfile::close)", "self.rollback()", "closed lock excludes competitor"),
    ]),
    ("S02", "kani", "tempfile::proofs::s02_exclusive_hold", {"hold", "create_tempfile_mode"}, [
        ("create_tempfile_mode", TEMP, "let flags = libc::O_RDWR | libc::O_CREAT | libc::O_EXCL;",
         "let flags = libc::O_RDWR | libc::O_CREAT;", "exclusive creation"),
    ]),
    ("S14", "kani", "tempfile::signal_proofs::s14_interrupt", {"activate", "deactivate", "release_name", "nodes", "remove_tempfiles_in_signal", "rename", "delete", "close"}, [
        ("remove_tempfiles_in_signal", TEMP, "libc::unlink(name);", "if fd >= 0 { libc::unlink(name); }", "all registered names exactly once"),
    ]),
    ("S05", "verus", "compat/verify/refs_dispatch.rs", set(), [
        ("prepare", SRC + "refs/dispatch.rs", "    tx.stage()?;", "", "postcondition not satisfied"),
        ("commit", SRC + "refs/dispatch.rs", "        prepare(tx)?;", "        let _ = prepare(tx);", "precondition not satisfied"),
        ("abort", SRC + "refs/dispatch.rs", "tx.cancel()", "Ok(())", "postcondition not satisfied"),
    ]),
    ("S05", "kani", REF_NAMES + "s05_permitted", TX_GUARDS, [
        ("prepare_before_commit", REFS, "Self::Open => true,", "Self::Open => false,", "prepare exactly once"),
    ]),
    ("S05", "kani", REF_NAMES + "s05_rejected", TX_GUARDS, [
        ("abort_backend", REFS, 'Self::Closed => BUG!("abort called on a closed reference transaction"),', "Self::Closed => false,", "it goes on"),
    ]),
    ("S05", "kani", PACKED_REFS + "s05_packed_prepare_abort", {"transaction_prepare", "transaction_abort", "cleanup"}, [
        ("transaction_prepare", PACKED, "Ok(()) => transaction.state = RefTransactionState::Prepared,", "Ok(()) => (),", "prepared on success"),
    ]),
    ("S09", "kani", "refs::files_backend::locked::s09_split", {"split_symref_update", "check_locked_oid", "check_old_oid", "compare_old_oid", "needs_old_oid"}, [
        ("check_locked_oid", SRC + "refs/files_backend.rs", "let old_oid = held_lock(locks, lock_idx).old_oid;", "let old_oid = held_lock(locks, 0).old_oid;", "compare under appended lock"),
    ]),
    ("S09", "kani", PACKED_REFS + "s09_target", {"check_old_target"}, [
        ("check_old_target", REFS, "if referent == old_target {", "if referent.len() == old_target.len() {", "target equality"),
    ]),
    ("S09", "kani", REF_NAMES + "s09_old_value", {"needs_old_oid", "compare_old_oid"}, [
        ("compare_old_oid", REFS, "if current == old {", "if current != old {", "only matching old value"),
    ]),
    ("S09", "kani", REF_NAMES + "s09_read_order", {"read_after_hold", "prepare_after_locks"}, [
        ("prepare_after_locks", REFS, "for idx in 0..count {", "for idx in 1..count {", "all stacks locked before read"),
    ]),
    ("E01", "kani", INTEGERS + "e01_varint_round_trip", {"encode_varint", "decode_varint"}, [
        # The offset of one per byte is forgotten.
        ("encode_varint", VARINT, "        value -= 1;\n", "", "value"),
        ("decode_varint", VARINT, "*bufp = &buf[i + 1..];", "*bufp = &buf[i..];", "consumed length"),
    ]),
    ("E02", "kani", INTEGERS + "e02_varint_decode_is_total", {"decode_varint"}, [
        ("decode_varint", VARINT, "val == 0 || val >> 57 != 0", "false", "longest integer"),
        ("decode_varint", VARINT, "return 0; // overflow", "return 1; // overflow", "failure"),
    ]),
    ("E03", "kani", INTEGERS + "e03_pack_object_header_round_trip", {"encode_header", "unpack_header"}, [
        ("encode_header", WRITE, "        size >>= 7;\n        n += 1;", "        size >>= 8;\n        n += 1;",
         "type, size and length"),
        ("unpack_header", PACK, "    let mut shift = 4;\n    while c & 0x80", "    let mut shift = 5;\n    while c & 0x80",
         "type, size and length"),
    ]),
    ("E04", "kani", INTEGERS + "e04_pack_object_header_is_total", {"unpack_header"}, [
        ("unpack_header", PACK, BAD_HEADER, BAD_HEADER.replace("buf.len() <= used || ", ""), OUT_OF_BOUNDS),
        ("unpack_header", PACK, BAD_HEADER, BAD_HEADER.replace(" || usize::BITS - 7 < shift", ""),
         "attempt to shift left with overflow"),
    ]),
    ("E05", "kani", INTEGERS + "e05_ofs_delta_round_trip", {"encode_ofs_delta", "parse_ofs_delta"}, [
        ("encode_ofs_delta", WRITE, "        ofs -= 1;\n", "", "base"),
        ("parse_ofs_delta", PACK, "distance.checked_add(1)", "distance.checked_add(0)", "base"),
    ]),
    ("E06", "kani", INTEGERS + "e06_ofs_delta_is_total", {"parse_ofs_delta"}, [
        ("parse_ofs_delta", PACK, "distance >> 57 == 0", "true", OUT_OF_BOUNDS),
        ("parse_ofs_delta", PACK, "distance.checked_add(1)", "Some(distance + 1)", "attempt to add with overflow"),
        ("parse_ofs_delta", PACK, "0 < base && base < delta_obj_offset", "base < delta_obj_offset", "the base precedes the delta"),
        # Signed arithmetic, as in C.
        ("parse_ofs_delta", PACK, "let distance = i64::try_from(distance).map_err(|_| BadOfsDelta::OutOfBound)?;",
         "let distance = distance as i64;", "attempt to subtract with overflow"),
    ]),
    ("E07", "kani", INTEGERS + "e07_reftable_varint_round_trip", {"put_var_int", "get_var_int"}, [
        ("put_var_int", RECORD, "        value -= 1;\n", "", "value and length"),
        ("put_var_int", RECORD, "let mut varint = [0; 10];", "let mut varint = [0; 9];", "attempt to subtract with overflow"),
    ]),
    ("E08", "kani", INTEGERS + "e08_reftable_varint_is_total", {"get_var_int"}, [
        ("get_var_int", ENTRIES, "val == 0 || val & (!0 << (64 - 7)) != 0", "false", "consumed length"),
        ("get_var_int", ENTRIES, "c = *buf.get(n).ok_or(Error::General)?;", "c = buf[n];", OUT_OF_BOUNDS),
    ]),
    ("E09", "kani", TREES + "e09_tree_entry_sha1", {"decode_tree_entry", "parse_mode"}, [
        ("decode_tree_entry", TREE, "if len == 0 {\n            return Err(tr!(\"empty filename", "if false {\n            return Err(tr!(\"empty filename", "a name"),
        ("decode_tree_entry", TREE, "path: &rest[..len],", "path: &rest[..len + 1],", "the name ends with a NUL|no NUL within the name"),
        ("parse_mode", OBJECT, "&s[i + 1..]", "&s[i..]", "the name follows the mode"),
    ]),
    ("E09", "kani", TREES + "e09_tree_entry_sha256", {"decode_tree_entry", "parse_mode"}, []),
    ("E10", "kani", TREES + "e10_tree_sha1", {"append_tree_entry", "decode_tree_entry", "parse_mode"}, [
        ("append_tree_entry", TREE_WRITE, "    buf.extend_from_slice(name);\n    buf.push(0);", "    buf.push(0);\n    buf.extend_from_slice(name);", "refused|the first entry"),
    ]),
    ("E10", "kani", TREES + "e10_tree_sha1_of_other_modes", {"append_tree_entry", "decode_tree_entry", "parse_mode"}, []),
    ("E10", "kani", TREES + "e10_tree_sha256", {"append_tree_entry", "decode_tree_entry", "parse_mode"}, []),
    ("E10", "kani", TREES + "e10_any_name", {"append_tree_entry", "decode_tree_entry", "parse_mode"}, []),
    ("E10", "kani", TREES + "e10_any_mode", {"append_octal", "parse_mode"}, [
        ("append_octal", TREE_WRITE, ".div_ceil(3)", " / 3", "round trip"),
    ]),
    ("E20", "kani", PACKED_REFS + "e20_jumps", {"next_record", "parse_ref_line", "parse_peeled_line"}, [
        ("next_record", PACKED, "                self.pos = end;\n                trace2::counter_add", "                self.pos = buf.len();\n                trace2::counter_add", "read after jump"),
    ]),
    ("E20", "kani", PACKED_REFS + "e20_records_have_bounds", {"find_start_of_record", "find_end_of_record"}, [
        ("find_start_of_record", PACKED_RECORDS, "while first > start && (buf[first - 1]", "while (buf[first - 1]", "attempt to subtract with overflow|the record has the position"),
        ("find_end_of_record", PACKED_RECORDS, "let mut next = p + 1;", "let mut next = p;", "the record has the position"),
    ]),
    ("E20", "kani", PACKED_REFS + "e20_search_is_total", {"find_start_of_record", "find_end_of_record", "find_location"}, [
        ("find_location", PACKED_RECORDS, "let mut lo = begin;", "let mut lo = 0;", "position in the file"),
        ("find_location", PACKED_RECORDS, "find_start_of_record(buf, lo, mid)", "mid", "start of a record"),
    ]),
    ("E20", "kani", PACKED_REFS + "e20_ref_line_sha1_is_total", {"parse_ref_line"}, [
        ("parse_ref_line", PACKED, "let eol = next_eol(p).ok_or(BadLine::Unterminated)?;", "let eol = next_eol(p).unwrap_or(p.len());", "the end of the line"),
    ]),
    ("E20", "kani", PACKED_REFS + "e20_ref_line_sha256_is_total", {"parse_ref_line"}, []),
    ("E20", "kani", PACKED_REFS + "e20_peeled_line_is_total", {"parse_peeled_line"}, [
        ("parse_peeled_line", PACKED, "Some((peeled, [b'\\n', ..])) => Some(peeled),", "Some((peeled, _)) => Some(peeled),", "the end of the line"),
    ]),
    ("E19", "kani", PACKED_REFS + "e19_sequence", PACKED_SEQUENCE, [
        ("next_record", PACKED, "self.pos += 1 + snapshot.hexsz + 1;", "self.pos += snapshot.hexsz + 1;", "second start"),
    ]),
    ("E19", "kani", PACKED_REFS + "e19_record_sha1", {"write_packed_entry", "parse_ref_line", "parse_peeled_line"}, [
        ("parse_ref_line", PACKED, "Ok((oid, &p[..eol]))", "if eol + 1 == p.len() { return Err(BadLine::Invalid); } Ok((oid, &p[..eol]))", "it is read"),
        ("write_packed_entry", PACKED, "put(to_hex(peeled.raw(), &mut hex)", "put(to_hex(oid.raw(), &mut hex)", "the peeled value"),
    ]),
    ("E19", "kani", PACKED_REFS + "e19_record_sha256", {"write_packed_entry", "parse_ref_line"}, []),
    ("E19", "kani", PACKED_REFS + "e19_record_with_peeled_value_sha256", {"write_packed_entry", "parse_ref_line", "parse_peeled_line"}, []),
    ("E24", "kani", BITMAPS + "e24_ewah_round_trip", {"serialize_to", "read_mmap"}, [
        ("serialize_to", EWAH_IO, "word.to_be_bytes()", "word.to_ne_bytes()", "the same bytes"),
        ("read_mmap", EWAH_IO, "self.rlw = get_be32(rlw) as usize;", "self.rlw = 0;", "the same bytes"),
    ]),
    ("E26", "kani", BITMAPS + "e26_ewah_iterates_in_bounds", {"checked_len", "ewah_iter"}, [
        ("checked_len", EWAH, "if pointer == self.buffer.len() { words.checked_mul", "if true { words.checked_mul",
         "assertion failed: self.pointer < self.buffer.len\\(\\)"),
        ("ewah_iter", EWAH, "if self.pointer == self.buffer.len() {\n                return;", "if false {\n                return;", OUT_OF_BOUNDS),
    ]),
    ("E26", "kani", BITMAPS + "e26_ewah_length_is_total", {"checked_len"}, [
        ("checked_len", EWAH, "words.checked_mul(BITS_IN_EWORD)", "Some(words * (BITS_IN_EWORD << 40))", "attempt to multiply with overflow"),
    ]),
    ("E27", "kani", NAMES + "e27_hex_sha1", {"to_hex", "hex_to_bytes", "hexval"}, [
        ("to_hex", HEX, "HEX[usize::from(v & 15)]", "HEX[usize::from(v & 7)]", "round trip"),
    ]),
    ("E27", "kani", NAMES + "e27_hex_sha256", {"to_hex", "hex_to_bytes", "hexval"}, []),
    ("E27", "kani", NAMES + "e27_not_hex_sha1", {"hex_to_bytes", "hexval"}, [
        ("hex_to_bytes", HEX, ".is_some()) && enough", ".is_some())", "refuses anything else than hex digits"),
    ]),
    ("E27", "kani", NAMES + "e27_not_hex_sha256", {"hex_to_bytes", "hexval"}, []),
    ("E27", "kani", NAMES + "e27_hexval", {"hexval"}, [
        ("hexval", HEX, "b'A'..=b'F' => Some(c - b'A' + 10)", "b'A'..=b'F' => Some(c - b'A' + 9)", "value of a digit"),
    ]),
    ("E28", "kani", LOOSE_OBJECTS + "e28_loose_header_is_total", {"parse_loose_header"}, [
        ("parse_loose_header", LOOSE, "digits.is_empty() || !digits.iter()", "!digits.iter()", OUT_OF_BOUNDS),
        ("parse_loose_header", LOOSE, "!digits.iter().all(u8::is_ascii_digit) || ", "", "attempt to subtract with overflow|the number is at the end"),
    ]),
    ("E28", "kani", LOOSE_OBJECTS + "e28_loose_header_round_trip", {"parse_loose_header", "format_object_header"}, [
        ("format_object_header", LOOSE, "    header.push(b' ');\n", "", "round trip"),
    ]),
    ("E28", "kani", LOOSE_OBJECTS + "e28_loose_header_too_large", {"parse_loose_header"}, [
        ("parse_loose_header", LOOSE, 'die!(raw "size_t overflow: {} + {}", size, digit)', 'panic!("not die")', "not die"),
        ("parse_loose_header", LOOSE, 'die!(raw "size_t overflow: {} * {}", size, 10)', 'return None', "overflow returned"),
    ]),
    ("E29", "verus", "compat/verify/delta.rs", set(), [
        # The count of the literals is one too high.
        ("", DELTA_CREATE, "    out[slot] = inscnt as u8;", "    out[slot] = inscnt as u8 + 1;", "postcondition not satisfied"),
        # A match goes one byte back, but the offset does not.
        ("", DELTA_CREATE, "                    moff -= 1;\n", "", "invariant not satisfied at end of loop body"),
        # The offset has 24 bits.
        ("", DELTA_CREATE, "i = put_param(out, i, 0x08, ", "i = put_param(out, i, 0x04, ", "precondition not satisfied"),
        ("", DELTA_APPLY, "cp_size = 0x10000;", "cp_size = 0xffff;", "postcondition not satisfied"),
        ("", DELTA_APPLY, "size |= bits << i;", "size = bits << i;", "invariant not satisfied at end of loop body|postcondition not satisfied"),
        # The sentinel points beyond the entries, even for an empty index.
        ("", DELTA_INDEX, "packed_hash.push(packed.len() as u32);\n\n    Index", "packed_hash.push(u32::MAX);\n\n    Index", "postcondition not satisfied"),
        ("", DELTA_CREATE, "if trg.is_empty() {", "if trg.is_empty() || max_size != 0 {", "postcondition not satisfied"),
        # Lose the current buffer at the in-loop size check.
        ("", DELTA_CREATE, "*progress.borrow_mut() = (out@, data as int, inscnt as int);", "", "postcondition not satisfied"),
        ("", DELTA_CREATE, "\n    if max_size != 0 && out.len() > max_size {", "\n    if false {", "postcondition not satisfied"),
        ("", DELTA_INDEX, "        acc += excess;\n", "        acc += excess + 1;\n", "invariant not satisfied.*|precondition not satisfied"),
    ]),
    ("E29", "kani", "diff_delta::proofs::e29_hash_has_31_bits", {"rabin", "rabin_without"}, [
        ("rabin", DELTA_OUT, "0x18fd9e54, 0xb3a42a85,", "0x98fd9e54, 0xb3a42a85,", "with one more byte"),
    ]),
    ("E30", "kani", DELTAS + "e30_patch_delta_is_total", {"patch_delta", "apply"}, [
        ("apply", DELTA_APPLY, "if pos != delta.len() || left != 0 {", "if pos != delta.len() {", "announced size"),
        ("apply", DELTA_APPLY, "if cp_off + cp_size > src.len() || cp_size > left {", "if cp_size > left {", r"panic in core::slice::index::slice_index_fail\b.*"),
    ]),
    ("E17", "kani", PACKETS + "e17_packet_length", {"packet_header", "hexval"}, [
        ("packet_header", PKT, "[size >> shift & 15]", "[size >> shift & 7]", "round trip"),
        ("hexval", SRC + "hex.rs", "b'a'..=b'f' => Some(c - b'a' + 10)", "b'a'..=b'g' => Some(c - b'a' + 10)",
         "accepts hex digits only"),
    ]),
    ("E11", "kani", COMMITS + "e11_names_sha1", {"append_commit_header", "parse_tree_line", "parse_parent_line"}, [
        ("append_commit_header", COMMIT, "    for parent in parents {\n        append(b\"parent\", to_hex(parent.raw()", "    for _ in parents {\n        append(b\"parent\", to_hex(tree.raw()", "the parent"),
    ]),
    ("E11", "kani", COMMITS + "e11_names_sha256", {"append_commit_header", "parse_tree_line", "parse_parent_line"}, []),
    ("E11", "kani", COMMITS + "e11_commit_without_parents", HEADER, [
        ("parse_buffer", COMMIT, "        self.set_maybe_tree(Some(tree));\n        let mut tail", "        let mut tail", "the tree"),
    ]),
    ("E11", "kani", COMMITS + "e11_merge", HEADER, [
        # Each parent takes the place of the one before it.
        ("parse_buffer", COMMIT, "return error!(\"bad parent {} in commit {}\", parent, name);\n            };\n            tail = ", "return error!(\"bad parent {} in commit {}\", parent, name);\n            };\n            let _ = ", "the parent"),
        # The end of the name in place of that of the address.
        ("parse_commit_date", COMMIT, ".rposition(|&c| c == b'>')", ".position(|&c| c == b' ')", "the date"),
    ]),
    ("E11", "kani", COMMITS + "e11_commit_sha256", HEADER, []),
    ("E12", "kani", COMMITS + "e12_date_is_total", {"parse_commit_date"}, [
        ("parse_commit_date", COMMIT, "let date = &buf[gt + 1..eol];", "let date = &buf[gt + 2..eol];", SLICE),
    ]),
    ("E12", "kani", COMMITS + "e12_date_of_anything_is_total", {"parse_commit_date"}, []),
    ("E12", "kani", COMMITS + "e12_tree_line_is_total", {"parse_tree_line"}, [
        ("parse_tree_line", COMMIT, "if buffer.len() <= tree_entry_len + 1 || ", "if ", "the rest|" + OUT_OF_BOUNDS + "|" + SLICE),
    ]),
    ("E12", "kani", COMMITS + "e12_parent_line_is_total", {"parse_parent_line"}, [
        ("parse_parent_line", COMMIT, ".filter(|_| rest.len() > parent_entry_len + 1 && ", ".filter(|_| ", "the rest"),
        ("parse_parent_line", COMMIT, "if rest.len() <= parent_entry_len || ", "if ", "what is too short is another line"),
    ]),
    ("E13", "kani", ON_DISK + "e13_fields_sha1", {"append_fields", "parse_fields"}, [
        ("parse_fields", DISK, "uid: field(7),", "uid: field(8),", "the fields"),
        ("append_fields", DISK, "*mode, sd.uid,", "sd.uid, *mode,", "the fields"),
    ]),
    ("E13", "kani", ON_DISK + "e13_fields_sha256", {"append_fields", "parse_fields"}, []),
    ("E13", "kani", ON_DISK + "e13_name_sha1", {"append_name", "ondisk_flags", "parse_entry"}, [
        ("append_name", DISK, "ondisk.resize((ondisk.len() + 8) & !7, 0);", "ondisk.resize((ondisk.len() + 7) & !7, 0);", "padding|refused|length"),
    ]),
    ("E13", "kani", ON_DISK + "e13_name_left_out", {"append_name", "ondisk_flags", "parse_entry"}, []),
    ("E13", "kani", ON_DISK + "e13_name_sha256", {"append_name", "ondisk_flags", "parse_entry"}, []),
    ("E13", "kani", ON_DISK + "e13_all_extended_flags", {"append_name", "ondisk_flags", "parse_entry"}, [
        ("append_name", DISK, "((flags & CE_EXTENDED_FLAGS) >> 16) as u16", "(flags >> 16) as u16", "refused|the flags"),
        ("append_name", DISK, "((flags & CE_EXTENDED_FLAGS) >> 16) as u16", "if flags & 0x3000 == 0x1000 { 0 } else { ((flags & CE_EXTENDED_FLAGS) >> 16) as u16 }", "the flags"),
    ]),
    ("E13", "kani", ON_DISK + "e13_extended_intent", {"append_name", "ondisk_flags", "parse_entry"}, []),
    ("E13", "kani", ON_DISK + "e13_extended_skip", {"append_name", "ondisk_flags", "parse_entry"}, []),
    ("E13", "kani", ON_DISK + "e13_extended_neither", {"append_name", "ondisk_flags", "parse_entry"}, []),
    ("E13", "kani", ON_DISK + "e13_all_flags", {"append_name", "ondisk_flags", "parse_entry"}, []),
    ("E13", "kani", ON_DISK + "e13_name_with_extended_flags", {"append_name", "ondisk_flags", "parse_entry"}, []),
    ("E13", "kani", ON_DISK + "e13_name_of_unknown_length", {"append_name", "ondisk_flags", "parse_entry"}, []),
    ("E13", "kani", ON_DISK + "e13_length_of_any_name", {"ondisk_flags"}, [
        ("ondisk_flags", DISK, "name_len.min(CE_NAMEMASK as usize) as u16", "(name_len as u16 & 0xfff)", "length of the name"),
    ]),
    ("E14", "kani", ON_DISK + "e14_first_name", {"append_name", "ondisk_flags", "parse_entry"}, []),
    ("E14", "kani", ON_DISK + "e14_longer_name", {"append_name", "ondisk_flags", "parse_entry"}, [
        ("append_name", DISK, "encode_varint((len - common) as u64, Some(ondisk));", "encode_varint(common as u64, Some(ondisk));", "refused|length of the name"),
    ]),
    ("E14", "kani", ON_DISK + "e14_previous_name", {"replace_name", "common_part"}, [
        ("replace_name", DISK, "    previous.truncate(common);\n", "", "the name"),
        ("replace_name", DISK, "    previous.truncate(common);", "    if previous.len() < name.len() { return; } previous.truncate(common);", "the name"),
    ]),
    ("E14", "kani", ON_DISK + "e14_name_with_nothing_in_common", {"append_name", "ondisk_flags", "parse_entry", "common_part"}, []),
    ("E14", "kani", ON_DISK + "e14_common_part", {"common_part"}, [
        ("common_part", DISK, "previous[n] == name[n]", "previous[n] <= name[n]", "the same bytes"),
    ]),
    ("E14", "kani", ON_DISK + "e14_shorter_name", {"append_name", "ondisk_flags", "parse_entry"}, []),
    ("E14", "kani", ON_DISK + "e14_name_left_out", {"append_name", "ondisk_flags", "parse_entry"}, []),
    ("E15", "kani", ON_DISK + "e15_entry_sha1_is_total", {"parse_entry"}, [
        ("parse_entry", DISK, ".filter(|&n| n < rest.len())", ".filter(|&n| n <= rest.len())", SLICE),
        ("parse_entry", DISK, "if rest[..=suffix_len].iter().position(|&c| c == 0) != Some(suffix_len) {", "if rest[suffix_len] != 0 {",
         "no NUL in the name"),
    ]),
    ("E15", "kani", ON_DISK + "e15_entry_sha256_is_total", {"parse_entry"}, [
        ("parse_entry", DISK, ".filter(|&n| n < rest.len())", ".filter(|&n| n <= rest.len())", SLICE),
    ]),
    ("E15", "kani", ON_DISK + "e15_fields_are_stored_sha1", DISK_ENTRY, [
        ("store_entry", DISK, "    ce.set_oid(&fields.oid);\n    size", "    size", "the hash"),
    ]),
    ("E15", "kani", ON_DISK + "e15_fields_are_stored_sha256", DISK_ENTRY, [
        ("store_entry", DISK, "    ce.set_oid(&fields.oid);\n    size", "    size", "the hash"),
    ]),
    *[("E15", "kani", ON_DISK + "e15_prefix_" + layout, DISK_ENTRY, [
        ("store_entry", DISK, "    let ce = out.alloc_after(algo.null_oid(), copy_len, &ondisk[suffix]);\n"
         "    let fields = parse_fields(ondisk, algo);\n    ce.stat_data.set(fields.stat_data);\n    ce.set_mode(fields.mode);",
         "    let fields = parse_fields(ondisk, algo);\n    out.last().unwrap().set_mode(fields.mode);\n"
         "    let ce = out.alloc_after(algo.null_oid(), copy_len, &ondisk[suffix]);\n    ce.stat_data.set(fields.stat_data);",
         "previous mode unchanged"),
    ]) for layout in ("same", "roll")],
    ("E15", "kani", ON_DISK + "e15_name_is_stored", STORED_ENTRY, [
        ("CePool::alloc", ENTRY, "dst.add(base.len()).copy_from_nonoverlapping(", "dst.copy_from_nonoverlapping(", "the name"),
    ]),
    ("E15", "kani", ON_DISK + "e15_name_is_stored_in_a_new_chunk", STORED_ENTRY, [
        ("CePool::alloc", ENTRY, "_ => self.new_chunk(size),", 'Some(_) => panic!("no room for another entry"), None => self.new_chunk(size),',
         "no room for another entry"),
    ]),
    ("E16", "kani", ON_DISK + "e16_offset_table_is_total", {"read_ieot_extension"}, [
        ("read_ieot_extension", DISK, "break &map[start..map.len().min(start + size)];", "break &map[start..start + size];", r"panic in core::slice::index::slice_index_fail\b.*"),
    ]),
    ("E16", "kani", ON_DISK + "e16_end_of_entries_is_total", {"read_eoie_extension"}, [
        ("read_eoie_extension", DISK, "if offset < HEADER_LEN || offset >= eoie {", "if offset >= eoie {", "within the file"),
    ]),
    ("E16", "kani", ON_DISK + "e16_extension_is_total", {"extension_at"}, [
        ("extension_at", DISK, "start..map.len().min(start + size), start + size", "start..start + size, start + size", "the extension is in the file"),
    ]),
    ("E18", "kani", PACKETS + "e18_empty_and_cut_off", {"packet_read_with_status", "packet_length"}, []),
    ("E18", "kani", PACKETS + "e18_packets_in_6_bytes", {"packet_read_with_status", "packet_length"}, []),
    ("E18", "kani", PACKETS + "e18_packets_in_6_bytes_that_need_more", {"packet_read_with_status", "packet_length"}, []),
    ("E18", "kani", PACKETS + "e18_packets_in_8_bytes", {"packet_read_with_status", "packet_length"}, [
        ("packet_read_with_status", PKT, "    if len < 4 {", "    if len < 3 {", "attempt to subtract with overflow"),
    ]),
    ("E18", "kani", PACKETS + "e18_packets_in_8_bytes_with_a_line", {"packet_read_with_status", "packet_length"}, [
        ("packet_read_with_status", PKT, "    if len >= size {", "    if len > size {", "length of the packet"),
    ]),
    ("E18", "kani", PACKETS + "e18_packets_in_8_bytes_with_a_long_line", {"packet_read_with_status", "packet_length"}, []),
    ("E18", "kani", PACKETS + "e18_packets_in_8_bytes_with_a_newline", {"packet_read_with_status", "packet_length"}, []),
    ("E18", "kani", PACKETS + "e18_other_lengths_are_refused", {"packet_read_with_status"}, [
        ("packet_read_with_status", PKT, "    let len = len - 4;", "    let len = (len - 4) & 0xff;", "refused"),
    ]),
    ("E21", "kani", REFTABLE_RECORD + "e21_key_round_trip", {"encode_key", "decode_key"}, [
        ("encode_key", RECORD, "(suffix.len() as u64) << 3 | u64::from(extra)", "(suffix.len() as u64) << 2 | u64::from(extra)", "length and type|the key"),
        ("decode_key", ENTRIES, "last_key.truncate(k.prefix_len as usize);", "", "the key"),
    ]),
    ("E21", "kani", REFTABLE_RECORD + "e21_key_is_total", {"decode_key"}, []),
    ("E22", "kani", REFTABLE_RECORD + "e22_ref_sha1", {"RefRecord::encode", "RefRecord::decode"}, [
        ("RefRecord::encode", RECORD, "e.bytes(&target_value[..hash_size])?;", "e.bytes(&value[..hash_size])?;", "the record"),
    ]),
    ("E22", "kani", REFTABLE_RECORD + "e22_ref_sha256", {"RefRecord::encode", "RefRecord::decode"}, []),
    ("E22", "kani", REFTABLE_RECORD + "e22_symref", {"RefRecord::encode", "RefRecord::decode"}, []),
    ("E22", "kani", REFTABLE_RECORD + "e22_empty_symref", {"RefRecord::encode", "RefRecord::decode"}, []),
    ("E22", "kani", REFTABLE_RECORD + "e22_obj", {"encode_obj_offsets", "decode_obj_offsets"}, [
        ("encode_obj_offsets", RECORD, "e.var_int(off.wrapping_sub(last))?;", "e.var_int(off)?;", "the record"),
    ]),
    ("E22", "kani", REFTABLE_RECORD + "e22_obj_8", {"encode_obj_offsets", "decode_obj_offsets"}, []),
    ("E22", "kani", REFTABLE_RECORD + "e22_obj_7", {"encode_obj_offsets", "decode_obj_offsets"}, [
        ("encode_obj_offsets", RECORD, "offsets.len() >= 8", "offsets.len() >= 7", "there was room|length|the record"),
    ]),
    ("E22", "kani", REFTABLE_RECORD + "e22_obj_9", {"encode_obj_offsets", "decode_obj_offsets"}, []),
    ("E22", "kani", REFTABLE_RECORD + "e22_index", {"IndexRecord"}, []),
    ("E22", "kani", REFTABLE_RECORD + "e22_log_hashes_sha1", {"LogRecord::encode", "LogRecord::decode", "LogRecord::key"}, []),
    ("E22", "kani", REFTABLE_RECORD + "e22_log_hashes_sha256", {"LogRecord::encode", "LogRecord::decode", "LogRecord::key"}, []),
    ("E22", "kani", REFTABLE_RECORD + "e22_log_texts", {"LogRecord::encode", "LogRecord::decode", "LogRecord::key"}, [
        ("LogRecord::decode", RECORD, "assign(&mut u.email, d.string()?);", "assign(&mut u.name, d.string()?);", "the person"),
    ]),
    ("E22", "kani", REFTABLE_RECORD + "e22_log_without_a_message", {"LogRecord::encode", "LogRecord::decode", "LogRecord::key"}, []),
    ("E22", "kani", REFTABLE_RECORD + "e22_log_numbers", {"LogRecord::encode", "LogRecord::decode", "LogRecord::key"}, [
        ("LogRecord::encode", RECORD, "e.var_int(u.time)?;", "e.var_int(u.time >> 1)?;", "the time"),
    ]),
    ("E22", "kani", REFTABLE_RECORD + "e22_log_deletion", {"LogRecord::decode", "LogRecord::key"}, [
        ("LogRecord::key", LOG_KEY, "(!update_index).to_be_bytes()", "update_index.to_be_bytes()", "the record"),
    ]),
    ("E22", "kani", REFTABLE_RECORD + "e22_log_keeps_to_the_room", {"LogRecord::encode"}, []),
    ("E23", "kani", REFTABLE_RECORD + "e23_obj_is_total", {"decode_obj_offsets"}, [
        ("decode_obj_offsets", RECORD, "    if count > d.remaining() as u64 {\n        return Err(Error::General);\n    }\n", "", ".*"),
    ]),
    ("E23", "kani", REFTABLE_RECORD + "e23_ref_is_total", {"RefRecord::decode", "Decoder::bytes"}, []),
    ("E23", "kani", REFTABLE_RECORD + "e23_ref_hashes_are_total", {"RefRecord::decode", "Decoder::bytes"}, []),
    ("E23", "kani", REFTABLE_RECORD + "e23_log_is_total", {"LogRecord::decode", "Decoder::bytes"}, []),
    ("E23", "kani", REFTABLE_RECORD + "e23_log_hashes_are_total", {"LogRecord::decode", "Decoder::bytes"}, [
        ("Decoder::bytes", RECORD, "let b = self.src[self.pos..].get(..len).ok_or(Error::Format)?;", "let b = &self.src[self.pos..][..len];", SLICE),
    ]),
    ("E23", "kani", REFTABLE_RECORD + "e23_index_is_total", {"IndexRecord"}, []),
    ("E23", "kani", REFTABLE_BLOCK + "e23_block_init_is_total", {"Block::init"}, [
        ("Block::init", BLOCK, "if block_size > bytes.len() {", "if block_size > bytes.len() + 3 {", SLICE),
        ("Block::init", BLOCK, ".filter(|&off| off >= header_size + 4)", ".filter(|&off| off >= header_size)", "a sound block"),
    ]),
    ("E23", "kani", REFTABLE_BLOCK + "e23_block_next_of_index_first", {"BlockIter::next", "decode_key", "Decoder::bytes"}, [
        ("BlockIter::next", ENTRIES, "self.next_off += n;", "", "it goes on within the block"),
    ]),
    ("E23", "kani", REFTABLE_BLOCK + "e23_block_next_of_index_behind_1_byte", {"BlockIter::next", "decode_key", "Decoder::bytes"}, []),
    ("E23", "kani", REFTABLE_BLOCK + "e23_block_next_of_index_behind_2_bytes", {"BlockIter::next", "decode_key", "Decoder::bytes"}, []),
    ("E23", "kani", REFTABLE_BLOCK + "e23_block_next_of_refs_first", {"BlockIter::next", "decode_key", "RefRecord::decode", "Decoder::bytes"}, []),
    ("E23", "kani", REFTABLE_BLOCK + "e23_block_next_of_refs_behind_1_byte", {"BlockIter::next", "decode_key", "RefRecord::decode", "Decoder::bytes"}, []),
    ("E23", "kani", REFTABLE_BLOCK + "e23_block_next_of_refs_behind_2_bytes", {"BlockIter::next", "decode_key", "RefRecord::decode", "Decoder::bytes"}, []),
    ("E23", "kani", REFTABLE_BLOCK + "e23_block_restart_points_are_total", {"restart_needle_less", "restart_offset"}, [
        ("restart_needle_less", ENTRIES, "let key = buf[k.consumed..].get(..suffix_len).ok_or(Error::Format)?;", "let key = &buf[k.consumed..][..suffix_len];", SLICE),
        ("restart_offset", ENTRIES, "let p = self.restart_off + 3 * idx;", "let p = self.restart_off + 3 * idx + 3;", "the restart point is in the block"),
    ]),
    ("E25", "kani", BITMAPS + "e25_ewah_returns_one_word", {"ewah_add", "ewah_iter"}, []),
    ("E25", "kani", BITMAPS + "e25_ewah_returns_what_was_added_to_equal_bits", {"ewah_add", "ewah_iter"}, [
        ("ewah_add", EWAH, "if no_literal && self.current().run_bit() == v &&", "if no_literal &&", "the words"),
    ]),
    ("E25", "kani", BITMAPS + "e25_ewah_returns_what_was_added_to_zeros", {"ewah_add", "ewah_iter"}, []),
    ("E25", "kani", BITMAPS + "e25_ewah_returns_what_was_added_to_ones", {"ewah_add", "ewah_iter"}, []),
    ("E25", "kani", BITMAPS + "e25_ewah_returns_what_was_added_to_one_word", {"ewah_add", "ewah_iter"}, []),
    ("E25", "kani", BITMAPS + "e25_ewah_returns_what_was_added_to_two_words", {"ewah_add", "ewah_iter"}, []),
    ("E25", "kani", BITMAPS + "e25_ewah_returns_what_was_added_to_one_negated_word", {"ewah_add", "ewah_iter"}, []),
    ("E25", "kani", BITMAPS + "e25_ewah_returns_what_was_added_to_two_negated_words", {"ewah_add", "ewah_iter"}, []),
    ("E25", "kani", BITMAPS + "e25_ewah_joins_full_words", {"ewah_add", "ewah_set", "ewah_iter"}, []),
    ("E25", "kani", BITMAPS + "e25_ewah_returns_the_bits", {"ewah_add", "ewah_set", "ewah_iter"}, []),
    ("E25", "kani", BITMAPS + "e25_ewah_returns_bits_with_a_gap", {"ewah_add", "ewah_set", "ewah_iter"}, [
        ("ewah_set", EWAH, "self.add_empty_words_1(false, dist as u64 - 1);", "self.add_empty_words_1(true, dist as u64 - 1);", "the bits"),
    ]),
    ("E26", "kani", BITMAPS + "e26_ewah_reader_is_total", {"read_mmap"}, [
        ("read_mmap", EWAH_IO, "rest.split_at_checked(data_len)", "Some(rest.split_at(data_len))", ".*"),
    ]),
    ("E26", "kani", BITMAPS + "e26_ewah_reader_refuses_more_words", {"read_mmap"}, []),
    ("E26", "kani", BITMAPS + "e26_ewah_bits_are_in_bounds", {"each_bit", "checked_len"}, [
        ("each_bit", EWAH, "literal &= literal - 1;", "literal -= 1;", "ascending, within the bitmap"),
    ]),
    ("E26", "kani", BITMAPS + "e26_ewah_bits_of_two_literal_words", {"each_bit"}, []),
    ("E26", "kani", BITMAPS + "e26_ewah_bits_of_a_literal_word_and_a_run", {"each_bit"}, []),
    ("E26", "kani", BITMAPS + "e26_ewah_bits_of_a_run_and_a_literal_word", {"each_bit"}, []),
    ("E26", "kani", BITMAPS + "e26_ewah_bits_of_a_run", {"each_bit"}, []),
    ("I05", "kani", "prio_queue::proofs::i05_all_out", {"ByCompare"}, [
        ("ByCompare", QUEUE, ".then(a.ctr.cmp(&b.ctr))", ".then(b.ctr.cmp(&a.ctr))", "the first one"),
    ]),
    ("I05", "kani", "prio_queue::proofs::i05_all_out_after_a_look", {"ByCompare", "flush_get"}, [
        ("flush_get", QUEUE, "&& std::mem::take(&mut self.get_pending)", "&& self.get_pending", ".*"),
    ]),
    ("I05", "kani", "prio_queue::proofs::i05_replaced", {"ByCompare", "PrioQueue::put"}, [
        ("PrioQueue::put", QUEUE, "        if std::mem::take(&mut self.get_pending) {", "        if self.get_pending {", ".*"),
    ]),
    ("I02", "kani", HASH_SEARCH + "i02_fanout", {"objects_of_fanout"}, [
        ("objects_of_fanout", LOOKUP, "        if n < nr {\n", "        if n.checked_add(1) == Some(nr) {\n", "it does not decrease"),
    ]),
    ("I02", "kani", PACK_INDEX + "i02_index_version_1", {"load_idx", "object_offset", "object_name_at"}, [
        ("load_idx", PACK, "if idx.len() != 4 * 256 + hashsz + hashsz + n * (hashsz + 4) {", "if idx.len() < 4 * 256 + n * (hashsz + 4) {",
         "the name is in front of the hashes"),
    ]),
    ("I02", "kani", PACK_INDEX + "i02_index_version_2", {"load_idx", "object_offset", "object_name_at"}, [
        ("load_idx", PACK, "if idx.len() < 4 * 256 + hashsz + hashsz {", "if idx.len() < 4 * 256 + hashsz {", "room for the fanout"),
        ("load_idx", PACK, "let min_size = 8 + 4 * 256 + hashsz + hashsz + n * (hashsz + 4 + 4);", "let min_size = 8 + 4 * 256 + hashsz + hashsz + n * (hashsz + 4);",
         "the checksum of the object|the name is in front of the hashes|" + SLICE),
        ("object_offset", PACK, "    index_has_offset_at(at, idx.len()).then(|| get_be64(idx, at) as i64)", "    Some(get_be64(idx, at) as i64)", SLICE),
        ("object_offset", PACK, "    if n >= nr {\n        return None;\n    }\n", "", "no such object|" + SLICE + "|attempt to .* with overflow"),
    ]),
    ("I02", "kani", HASH_SEARCH + "i02_search_in_names", {"bsearch_hash", "name_stage_search"}, [
        ("bsearch_hash", LOOKUP, "Ok(i) => Ok(lo + i as u32)", "Ok(i) => Ok(i as u32)", "the name is there|" + SLICE),
        ("name_stage_search", INDEX_ORDER, "first = next + 1,", "first = next + 2,", "a position in the range|the name is not in the range|" + SLICE),
    ]),
    ("I02", "kani", HASH_SEARCH + "i02_search_in_names_from_the_first", {"bsearch_hash", "name_stage_search"}, []),
    ("I02", "kani", HASH_SEARCH + "i02_search_in_names_with_offsets", {"bsearch_hash", "name_stage_search"}, []),
    ("I03", "kani", CHUNK_TABLE + "i03_table_of_contents_with_few_chunks", {"read_table_of_contents"}, [
        ("read_table_of_contents", CHUNKS, " || next_chunk_offset > end {", " {", "in front of the hash"),
        ("read_table_of_contents", CHUNKS, "if next_chunk_offset < chunk_offset || ", "if ", "a range"),
    ]),
    ("I03", "kani", CHUNK_TABLE + "i03_table_of_contents", {"read_table_of_contents"}, [
        ("read_table_of_contents", CHUNKS, "if chunks.iter().any(|(id, _)| *id == chunk_id) {", "if false {", "each once"),
    ]),
    ("I03", "kani", MULTI_PACK + "i03_midx_fanout", {"midx_read_oid_fanout"}, [
        ("midx_read_oid_fanout", MIDX, "if chunk.len() != 4 * 256 {", "if chunk.len() < 4 * 256 {", "the size"),
    ]),
    ("I03", "kani", MULTI_PACK + "i03_midx_version_1", {"midx_layout", "midx_object_offset", "midx_object_pack"}, []),
    ("I03", "kani", MULTI_PACK + "i03_midx_version_2", {"midx_layout", "midx_object_offset", "midx_object_pack"}, [
        ("midx_layout", MIDX, "chunk.len() == n * MIDX_CHUNK_OFFSET_WIDTH", "chunk.len() <= n * MIDX_CHUNK_OFFSET_WIDTH", SLICE),
        ("midx_object_offset", MIDX, "if i >= chunk.len() / 8 {", "if i > chunk.len() / 8 {", SLICE),
        ("midx_object_offset", MIDX, "let offset32 = get_be32(offsets,", 'if get_be32(offsets, pos as usize * MIDX_CHUNK_OFFSET_WIDTH) == u32::MAX { panic!("bad pack blocks offset"); } let offset32 = get_be32(offsets,', "bad pack blocks offset"),
        ("midx_object_pack", MIDX, "if pack_int_id >= num_packs {", "if pack_int_id > num_packs {", "one of the packs"),
    ]),
    ("I03", "kani", COMMIT_GRAPH + "i03_graph_fanout", {"read_oid_fanout"}, [
        ("read_oid_fanout", GRAPH, "if fanout.len() != GRAPH_FANOUT_SIZE {", "if fanout.len() < GRAPH_FANOUT_SIZE {", "the size"),
    ]),
    ("I03", "kani", COMMIT_GRAPH + "i03_graph_layout", {"graph_layout", "commit_fields"}, [
        ("graph_layout", GRAPH, "c.len() / width == num_commits as usize", "c.len() / width <= num_commits as usize",
         "the name of the commit|the data of the commit|its generation|its filter|" + SLICE),
        ("commit_fields", GRAPH, "graph_data_width(algo) * lex_index as usize + algo.rawsz()", "(graph_data_width(algo) + 1) * lex_index as usize + algo.rawsz()", SLICE),
    ]),
    ("I03", "kani", COMMIT_GRAPH + "i03_graph_generation", {"corrected_date"}, [
        ("corrected_date", GRAPH, "if overflow.len() / 8 <= offset_pos {", "if overflow.len() / 8 < offset_pos {", "wide word in chunk"),
        ("corrected_date", GRAPH, "get_be32(data, 4 * lex_index as usize)", "get_be32(data, 4 * lex_index as usize + 1)", "word in chunk"),
    ]),
    ("I03", "kani", MULTI_PACK + "i03_midx_position_in_layer", {"midx_position_in_layer"}, [
        ("midx_position_in_layer", MIDX, "(pos < total)", "(pos <= total)", "one of the layer"),
    ]),
    ("I03", "kani", COMMIT_GRAPH + "i03_graph_position_in_layer", {"graph_position_in_layer"}, [
        ("graph_position_in_layer", GRAPH, "(u64::from(pos) < u64::from(num_commits) + ", "(u64::from(pos) <= u64::from(num_commits) + ", "a commit of the layer"),
    ]),
    ("I03", "kani", COMMIT_GRAPH + "i03_graph_extra_edges", {"extra_edge"}, [
        ("extra_edge", GRAPH, "(pos < edges.len() / 4)", "(pos <= edges.len() / 4)", "word in chunk|exactly those that are there"),
    ]),
    ("I06", "kani", REF_NAMES + "i06_names_of_up_to_4_bytes", {"check_refname", "check_refname_component"}, [
        ("check_refname", REFS, "if len > 0 && refname[len - 1] == b'.' && sanitized.is_none() {", "if false {", "as documented"),
        ("check_refname_component", REFS, "3 => last == b'@',", "3 => false,", "as documented"),
    ]),
    ("I06", "kani", REF_NAMES + "i06_names_of_6_bytes", {"check_refname", "check_refname_component"}, [
        ("check_refname_component", REFS, "if refname[..len].ends_with(LOCK_SUFFIX) {", "if refname[..len] == *LOCK_SUFFIX {", "as documented"),
    ]),
    ("I06", "kani", REF_NAMES + "i06_names_of_7_bytes", {"check_refname", "check_refname_component"}, []),
    ("I06", "kani", REF_NAMES + "i06_names_of_8_bytes", {"check_refname", "check_refname_component"}, []),
    ("O01", "verus", "compat/verify/orders.rs", set(), [
        ("", INDEX_ORDER, "stage1.cmp(&stage2)", "stage2.cmp(&stage1)", "postcondition not satisfied"),
        ("", INDEX_ORDER, "match name1.cmp(name2)", "match name2.cmp(name1)", "postcondition not satisfied"),
    ]),
    ("O02", "verus", "compat/verify/orders.rs", set(), [
        ("", INDEX_ORDER, "last = next,", "last = next - 1,", "invariant not satisfied at end of loop body"),
        ("", INDEX_ORDER, "Err(first)\n", "Err(last + 1)\n", "postcondition not satisfied"),
        ("", INDEX_ORDER, "first = next + 1,", "first = next,", "decreases not satisfied at end of loop"),
    ]),
    ("O03", "verus", "compat/verify/index.rs", set(), [
        # Higher stages stay beside stage 0.
        ("", INDEX_ENTRIES, "    if ce.stage() == 0 {\n", "    if ce.stage() == 1 {\n", "postcondition not satisfied"),
        # After expansion, insert at the start instead of searching again.
        ("", INDEX_ENTRIES, "    index.ensure_full();\n    name_stage_pos(index, name, stage, expand_sparse)",
         "    index.ensure_full();\n    Err(0)", "postcondition not satisfied"),
        # Another stage of the last entry is put behind it.
        ("", INDEX_ENTRIES, "matches!(ce.name().cmp(last.name()), Ordering::Greater)", "!matches!(ce.name().cmp(last.name()), Ordering::Less)",
         "precondition not satisfied"),
        ("", INDEX_ENTRIES, "if ce.is_sparse_dir() && ce.name().len()", "if ce.name().len()", "postcondition not satisfied"),
    ]),
    ("O04", "verus", "compat/verify/index.rs", set(), [
        ("", INDEX_ENTRIES, "    cache.remove(pos);\n", "    cache.swap_remove(pos);\n", "postcondition not satisfied"),
        ("", INDEX_ENTRIES, "        if ce.is_removed() {\n            removed.push(ce);", "        if !ce.is_removed() {\n            removed.push(ce);",
         "invariant not satisfied at end of loop body"),
        ("", INDEX_ENTRIES, "cache_name_stage_compare(a.name(), a.stage(), b.name(), b.stage())",
         "cache_name_stage_compare(b.name(), b.stage(), a.name(), a.stage())", "postcondition not satisfied"),
        # The entry with the old name stays.
        ("", INDEX_ENTRIES, "    index.remove_entry_at(nr);\n", "", "postcondition not satisfied"),
    ]),
    ("O03", "kani", IN_CORE + "o03_an_entry_is_put_in_its_place", INDEX_REFS | {"insert_entry_at"}, [
        ("insert_entry_at", INDEX, "self.cache.borrow_mut().insert(pos, ce.clone());", "self.cache.borrow_mut().push(ce.clone());",
         "in its place, and nothing else has changed"),
    ]),
    ("O03", "kani", IN_CORE + "o03_an_entry_is_replaced", INDEX_REFS | {"replace_entry_at"}, [
        ("replace_entry_at", INDEX, "self.cache.borrow_mut()[nr] = ce.clone();", "self.cache.borrow_mut()[0] = ce.clone();",
         "in the place of the old one, and nothing else has changed"),
    ]),
    ("O03", "kani", IN_CORE + "o03_entries_are_left_alone", INDEX_REFS | {"invalidate_cache_tree", "CacheTree::invalidate"}, [
        ("invalidate_cache_tree", INDEX, "        self.cache_tree_invalidate_path(ce.name());\n    }",
         "        self.cache_tree_invalidate_path(ce.name());\n        self.cache.borrow_mut().reverse();\n    }", "nothing has changed"),
    ]),
    ("O03", "kani", IN_CORE + "o03_valid_path_has_no_empty_component", {"verify_components"}, [
        ("verify_components", INDEX, "                Some(b'/') => return VerifyPath::Invalid,\n", "", "no empty component"),
    ]),
    ("O04", "kani", IN_CORE + "o04_dense_rename", INDEX_REFS | {"refresh_cache_ent", "renamed", "refreshed"}, [
        ("refresh_cache_ent", INDEX, "let updated = self.make_empty_entry(ce.name());", 'let updated = self.make_empty_entry(b"aaa");', "rename key"),
    ]),
    ("O04", "kani", IN_CORE + "o04_an_entry_is_removed", INDEX_REFS | {"IndexState::remove_entry_at"}, [
        ("IndexState::remove_entry_at", INDEX_ENTRIES, "    cache.remove(pos);\n", "    cache.swap_remove(pos);\n", "only this one is gone"),
    ]),
    ("O04", "kani", IN_CORE + "o04_an_unmerged_entry_is_removed", INDEX_REFS | {"IndexState::remove_entry_at", "record_resolve_undo"}, [
        ("IndexState::remove_entry_at", INDEX_ENTRIES, "    cache.remove(pos);\n", "    cache.remove(0);\n", "only this one is gone"),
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
    ("O08", "verus", "compat/verify/packed_refs.rs", set(), [
        ("", PACKED_RECORDS, "if c2 == b'\\n' || c1 > c2 { Ordering::Greater }", "if c1 > c2 { Ordering::Greater }", "postcondition not satisfied"),
        ("", PACKED_RECORDS, "return if i < refname.len() { Ordering::Less }", "return if i < refname.len() { Ordering::Greater }",
         "postcondition not satisfied"),
        # The rest of the record is compared as one of its own.
        ("", PACKED_RECORDS, "let rec = find_start_of_record(buf, lo, mid);", "let rec = mid;", "invariant not satisfied at end of loop body"),
        # The record in the middle is left out.
        ("", PACKED_RECORDS, "find_end_of_record(buf, mid, hi)", "hi", "invariant not satisfied at end of loop body"),
    ]),
    ("O09", "verus", "compat/verify/packed_refs.rs", set(), [
        # The old record is written behind the new one.
        ("", PACKED_MERGE, "                s.skip_old();\n", "", "invariant not satisfied at end of loop body"),
        # An update without a new value deletes the reference.
        ("", PACKED_MERGE, "(!both || s.has_new_value(i))", "(!both || true)", "invariant not satisfied at end of loop body"),
        ("", PACKED_MERGE, "(Some(old), Some(new)) => old.cmp(new)", "(Some(old), Some(new)) => new.cmp(old)", "invariant not satisfied at end of loop body"),
        # The update behind a rejected one is left out.
        ("", PACKED_MERGE, "            continue;", "            if s.update_name(i).is_some() {\n                i += 1;\n            }\n            continue;", "loop invariant not satisfied"),
    ]),
    ("O09", "kani", PACKED_REFS + "o09_sequence_error", PACKED_SEQUENCE, []),
    ("O09", "kani", PACKED_REFS + "o09_sequence_check", PACKED_SEQUENCE, []),
    ("O09", "kani", PACKED_REFS + "o09_sequence_delete", PACKED_SEQUENCE, []),
    ("O09", "kani", PACKED_REFS + "o09_sequence", PACKED_SEQUENCE, [
        ("merge", PACKED_MERGE, "            continue;", "            if both { s.skip_old(); }\n            continue;", "merged length"),
    ]),
    ("O09", "kani", PACKED_REFS + "o09_old_record_is_kept", {"next_record", "keep_old", "skip_old", "find_start_of_record", "find_end_of_record", "parse_ref_line", "parse_peeled_line"}, [
        ("next_record", PACKED, "self.pos += 1 + snapshot.hexsz + 1;", "self.pos += snapshot.hexsz + 1;", "length|died"),
        ("keep_old", PACKED, "buf[self.iter.record_start..self.iter.pos]", "buf[self.iter.record_start..self.iter.record_start + 43]", "length"),
    ]),
    ("O09", "kani", PACKED_REFS + "o09_old_record_is_left_out", {"next_record", "skip_old", "find_start_of_record", "find_end_of_record", "parse_ref_line", "parse_peeled_line"}, []),
    ("O09", "kani", PACKED_REFS + "o09_check_of_the_old_value_first", {"check_old_value", "maybe_set_rejected", "next_record", "find_start_of_record", "find_end_of_record", "parse_ref_line", "parse_peeled_line"}, [
        ("check_old_value", PACKED, "} else if update.old_oid != self.iter.oid {", "} else if false {", "nothing changed"),
        ("maybe_set_rejected", REFS, "        self.refnames.remove(&update.refname);\n", "", "the other one is left"),
    ]),
    ("O09", "kani", PACKED_REFS + "o09_check_of_the_old_value_second", {"check_old_value", "maybe_set_rejected", "next_record", "find_start_of_record", "find_end_of_record", "parse_ref_line", "parse_peeled_line"}, []),
    ("O09", "kani", PACKED_REFS + "o09_new_record", {"write_update", "write_packed_entry"}, [
        ("write_packed_entry", PACKED, "&& put(refname)", "&& put(if refname == b\"a\" { b\"b\" } else { refname })", "the record"),
        ("write_update", PACKED, "        if !update.new_oid.is_null() {\n            let peeled", "        {\n            let peeled", "the record"),
    ]),
    ("O10", "verus", "compat/verify/orders.rs", set(), [
        ("", LOG_KEY, "(!update_index).to_be_bytes()", "update_index.to_be_bytes()", "postcondition not satisfied"),
        ("", LOG_KEY, "dest.push(0);", "dest.push(1);", "postcondition not satisfied"),
        ("", LOG_KEY, "update_index2.cmp(&update_index1)", "update_index1.cmp(&update_index2)", "postcondition not satisfied"),
    ]),
    ("O11", "verus", "compat/verify/orders.rs", set(), [
        ("", LOG_KEY, "if !matches!(last_key.as_slice().cmp(key), Ordering::Less) {", "if matches!(last_key.as_slice().cmp(key), Ordering::Greater) {",
         "postcondition not satisfied"),
        ("", LOG_KEY, "    last_key.clear();\n", "", "postcondition not satisfied"),
    ]),
    ("O11", "kani", "reftable::writer::proofs::o11_second_key_is_greater_or_refused", {"Writer::add_record", "BlockWriter", "encode_key"}, [
        ("Writer::add_record", WRITER, "        if !take_next_key(&mut self.last_key, &self.scratch) {\n            return Err(Error::Api);\n        }\n",
         "        take_next_key(&mut self.last_key, &self.scratch);\n", "a greater key"),
    ]),
    ("O12", "verus", "compat/verify/reftable.rs", set(), [
        ("", SEARCH, "if f(mid)? {", "if !f(mid)? {", "invariant not satisfied at end of loop body"),
        ("", SEARCH, "return Ok(hi);", "return Ok(lo);", "postcondition not satisfied"),
        # The record itself is passed.
        ("", ENTRIES, "if !matches!(self.last_key.as_slice().cmp(want), Ordering::Less) {",
         "if matches!(self.last_key.as_slice().cmp(want), Ordering::Greater) {", "invariant not satisfied at end of loop body"),
        ("", ENTRIES, "Ordering::Less) {\n                self.next_off = prev_off;\n", "Ordering::Less) {\n", "postcondition not satisfied"),
        # From the restart point behind it.
        ("", ENTRIES, "matches!(needle.cmp(key), Ordering::Less)", "matches!(needle.cmp(key), Ordering::Greater)", "postcondition not satisfied"),
    ]),
    ("O12", "kani", REFTABLE_BLOCK + "o12_written_block_with_a_shared_byte", {"BlockWriter", "BlockIter::next", "BlockIter::seek", "restart_needle_less", "restart_offset", "encode_key", "decode_key"}, [
        ("BlockWriter", BLOCK, "self.restarts.push(self.next as u32);", "self.restarts.push((self.next + n) as u32);",
         "a restart point is at a record"),
    ]),
    ("O12", "kani", REFTABLE_BLOCK + "o12_written_block_with_two_restart_points", {"BlockWriter", "BlockIter::next", "BlockIter::seek", "restart_needle_less", "restart_offset", "encode_key", "decode_key"}, [
        ("BlockWriter", BLOCK, "self.restarts.push(self.next as u32);", "self.restarts.push((self.next + n) as u32);",
         "a restart point is at a record"),
    ]),
    ("O12", "kani", REFTABLE_RECORD + "o12_ref_has_its_key", {"RefRecord::decode", "Decoder::bytes"}, [
        ("RefRecord::decode", RECORD, "assign(&mut self.refname, cstr(key));", "assign(&mut self.refname, &key[1..]);", "its own key"),
    ]),
    ("O12", "kani", REFTABLE_RECORD + "o12_log_has_its_key", {"LogRecord::decode", "Decoder::bytes"}, [
        ("LogRecord::decode", RECORD, "assign(&mut self.refname, cstr(name));", "assign(&mut self.refname, &name[1..]);", "its own key"),
    ]),
    ("O12", "kani", REFTABLE_RECORD + "o12_index_and_obj_have_their_key", {"IndexRecord", "decode_obj_offsets"}, [
        ("IndexRecord", RECORD, "assign(&mut self.last_key, key);", "assign(&mut self.last_key, &key[1..]);", "its own key"),
        ("ObjRecord::decode", RECORD, "assign(&mut self.hash_prefix, key);", "assign(&mut self.hash_prefix, &key[1..]);", "its own key"),
    ]),
    ("R03", "verus", "compat/verify/paint.rs", set(), [
        ("", SRC + "commit_reach/paint.rs", "let common = flags == PARENT1 | PARENT2;", "let common = flags == PARENT1;", "requires not satisfied"),
        ("", SRC + "commit_reach/paint.rs", "flags |= STALE;", "flags |= PARENT1;", "requires not satisfied"),
        ("", SRC + "commit_reach/paint.rs", "(common, flags)\n", "(common, flags & !PARENT2)\n", "postcondition not satisfied"),
        ("", SRC + "commit_reach/paint.rs", "ps.put(p, mask);", "return None;", "postcondition not satisfied"),
        ("", SRC + "commit_reach/paint.rs", "return Some(p);", "ps.put(p, mask); return Some(p);", "postcondition not satisfied"),
    ]),
    ("R01", "verus", "compat/verify/discover.rs", set(), [
        ("", SRC + "revision/discover.rs", "w.enqueue(p);", "return true;", "postcondition not satisfied"),
        ("", SRC + "revision/discover.rs", "if !w.seen(p)", "if w.seen(p)", "precondition not satisfied"),
        ("", SRC + "revision/stream.rs", "w.expand(mode, c);", "", "postcondition not satisfied"),
        ("", SRC + "revision/stream.rs", "if w.show(c)", "if !w.show(c)", "postcondition not satisfied"),
        ("", SRC + "revision/stream.rs", "return Some(c);", "return None;", "postcondition not satisfied"),
    ]),
    ("R02", "verus", "compat/verify/limit.rs", set(), [
        ("", SRC + "revision/limit.rs", "w.append(c);", "continue;", "loop invariant not satisfied"),
        ("", SRC + "revision/limit.rs", "if w.mark_and_check(c)", "if !w.mark_and_check(c)", "precondition not satisfied"),
        ("", SRC + "revision/limit.rs", "if w.filtered(c)", "if !w.filtered(c)", "loop invariant not satisfied"),
    ]),
    ("R04", "verus", "compat/verify/traverse.rs", set(), [
        ("", SRC + "list_objects/traverse.rs", "if t.schedule(commit)", "if false", "invariant not satisfied at end of loop body"),
        ("", SRC + "list_objects/traverse.rs", "\n    t.flush(&mut csp);", "", "postcondition not satisfied"),
    ]),
    ("O13", "verus", "compat/verify/merged.rs", set(), [
        # The oldest table first.
        ("", PQ, "Ordering::Equal => a.index > b.index,", "Ordering::Equal => a.index < b.index,", "postcondition not satisfied"),
        # The same key of the next table is not passed.
        ("", MERGE, "if matches!(top.rec.compare(&entry.rec)?, Ordering::Greater) {", "if !matches!(top.rec.compare(&entry.rec)?, Ordering::Less) {",
         "loop invariant not satisfied"),
        ("", MERGE, "self.advance_index = Some(entry.index);", "self.advance_index = None;", "precondition not satisfied"),
        ("", MERGE, "if !(suppress_deletions && rec.is_deletion()) {", "if !rec.is_deletion() {", "invariant not satisfied at end of loop body"),
    ]),
    ("O13", "kani", "reftable::merged::proofs::o13_refs_are_ordered_by_name", {"Record::compare refs"}, [
        ("Record::compare refs", RECORD, "(Record::Ref(a), Record::Ref(b)) => a.refname.cmp(&b.refname),", "(Record::Ref(a), Record::Ref(b)) => b.refname.cmp(&a.refname),",
         "the order of the names"),
    ]),
    ("O13", "kani", "reftable::merged::proofs::o13_logs_are_ordered_by_key", {"Record::compare"}, [
        ("Record::compare", RECORD, "(b.update_index.wrapping_sub(a.update_index) as i32).cmp(&0)", "(a.update_index.wrapping_sub(b.update_index) as i32).cmp(&0)",
         "the order of the keys"),
    ]),
    ("S12", "verus", "compat/verify/reftable.rs", set(), [
        ("", SEGMENT, "seg.end = i + 1;", "seg.end = i;", "loop invariant not satisfied"),
        # The tables that were passed are forgotten.
        ("", SEGMENT, "bytes = bytes.wrapping_add(sizes[i - 1]);", "bytes = sizes[i - 1];", "invariant not satisfied at end of loop body"),
    ]),
    ("I01", "verus", "compat/verify/window.rs", set(), [
        # No room for a hash.
        ("", WINDOW, "rawsz <= win.data().len() as i64 - (offset - start)", "0 < win.data().len() as i64 - (offset - start)", "postcondition not satisfied"),
        ("", WINDOW, "let window_align = (window_size / 2) as i64;", "let window_align = window_size as i64;",
         "postcondition not satisfied"),
        ("", WINDOW, "[(offset - win.offset()) as usize..]", "[(win.offset() - win.offset()) as usize..]",
         "postcondition not satisfied"),
    ]),
    ("I04", "verus", "compat/verify/index.rs", set(), [
        ("", INDEX_ENTRIES, "        if invalidate {\n", "        if invalidate && i + 1 < removed.len() {\n",
         "invariant not satisfied at end of loop body"),
        # The parts above the path stay valid.
        ("", TREE_COUNTS, "        self.entry_count = -1;\n", "", "precondition not satisfied"),
        ("", TREE_COUNTS, "                    self.down.remove(pos);\n", "", "precondition not satisfied"),
        ("", TREE_COUNTS, "        it.down[pos].count = subcnt; // to be used in the next loop\n", "        it.down[pos].count = 1;\n",
         "invariant not satisfied at end of loop body"),
        ("", TREE_COUNTS, "self.down[pos].cache_tree.invalidate(path, end + 1)", "self.down[pos].cache_tree.entry_count = -1",
         "precondition not satisfied"),
        # The cache tree is not told of the change.
        ("", INDEX_ENTRIES, "    if !keep_cache_tree {\n        index.invalidate_cache_tree(ce);", "    if keep_cache_tree {\n        index.invalidate_cache_tree(ce);",
         "postcondition not satisfied"),
    ]),
    ("I05", "verus", "compat/verify/heap.rs", set(), [
        ("", HEAP, "            child += 1; // use right child\n", "", "invariant not satisfied at end of loop body"),
        ("", HEAP, "&array[parent], &array[ix]), Ordering::Greater", "&array[parent], &array[ix]), Ordering::Less", "invariant not satisfied at end of loop body"),
        ("", HEAP, "    array[0] = entry;\n", "", "postcondition not satisfied"),
    ]),
    ("I07", "verus", "compat/verify/revindex.rs", set(), [
        ("", REVINDEX, "pos[b] += pos[b - 1];", "pos[b] += pos[b - 1] & 0xffff;", "invariant not satisfied at end of loop body"),
        ("", REVINDEX, "        to[pos[b] as usize] = e;", "        to[pos[bucket(&entries[0], bits)] as usize] = e;",
         "invariant not satisfied at end of loop body|precondition not met: index in bounds for this access"),
        # Not all digits.
        ("", REVINDEX, "while bits < i64::BITS &&", "while bits < 48 &&", "postcondition not satisfied"),
    ]),
    # Specifications of protocols. They are no properties of docs/verification.md: a model proves nothing about the code.
    ("E12", "kani", COMMITS + "e12_buffer_is_total", {"parse_buffer", "parse_tree_line", "parse_parent_line"}, [
        ("parse_buffer", COMMIT, "g.parents.is_none() || !GRAFTS_KEEP_TRUE_PARENTS.get()", "g.parents.is_none() || true", "exact parent list length"),
        ("parse_buffer", COMMIT, "if hide_parents {", "if hide_parents && false {", "exact parent list length"),
        # It reads the same line again and again.
        ("parse_buffer", COMMIT, "rest = next;\n                    parent", "parent", r"unwinding assertion loop \d+"),
        ("parse_buffer", COMMIT, "        self.object.set_parsed(true);\n        0\n    }\n\n    /// `repo_parse_commit_internal()`",
         "        0\n    }\n\n    /// `repo_parse_commit_internal()`", "parsed exactly if there was no error"),
    ]),
    ("U04", "kani", "reftable::system::mapping::u04_file", {"mmap_file", "map", "deref", "mmap_drop"}, [
        ("mmap_file", SRC + "reftable/system.rs", "Mmap::map(fd.0, 0, size)", "Mmap::map(fd.0, 0, size.saturating_sub(1))", "map entire file before close"),
    ]),
    ("U04", "kani", "mmap::proofs::u04_mapping", {"map", "deref", "mmap_drop"}, [
        ("mmap_drop", MMAP, "self.data.cast_mut().cast(), self.len)", "self.data.cast_mut().cast(), self.len - 1)", "exactly what was mapped"),
        ("deref", MMAP, "from_raw_parts(self.data, self.len)", "from_raw_parts(self.data, self.len + 1)", "the length of the mapping"),
        ("map", MMAP, "libc::MAP_PRIVATE, fd, offset)", "libc::MAP_PRIVATE, fd, 0)", "the requested file range"),
        ("deref", MMAP, "from_raw_parts(self.data, self.len)", "from_raw_parts(self.data.wrapping_add(1), self.len)", "the mapping address"),
        # The result is not looked at.
        ("map", MMAP, "(data != libc::MAP_FAILED).then(", "true.then(", "a mapping belongs to a value"),
        # It is unmapped while the value is still there.
        ("map", MMAP, "        (data != libc::MAP_FAILED)", "        // SAFETY: a broken copy.\n        if data != libc::MAP_FAILED { unsafe { libc::munmap(data, len) }; }\n        (data != libc::MAP_FAILED)",
         "a mapping belongs to a value"),
    ]),
    ("U06", "kani", ZSTREAM + "u06_stream_begins", STREAM, [
        ("zstream_new", ZLIB, "strm: Box::new(MaybeUninit::zeroed()),\n            gzhead", "strm: Box::new(MaybeUninit::uninit()),\n            gzhead",
         "the default allocator.*"),
        # What was opened is not freed.
        ("zstream_new", ZLIB, "        s.mode = mode;\n", "", "after the call"),
    ]),
    ("U06", "kani", ZSTREAM + "u06_inflate", STREAM | {"zstream_run", "zlib_buf_cap"}, [
        ("zlib_buf_cap", ZLIB, "len.min(ZLIB_BUF_MAX)", "(len + 1).min(ZLIB_BUF_MAX)", OUTSIDE),
    ]),
    ("U06", "kani", ZSTREAM + "u06_deflate", STREAM | {"zstream_run", "zlib_buf_cap"}, [
        ("zstream_run", ZLIB, "        ZIo { status, consumed, produced }", "        self.total_out += 1; ZIo { status, consumed, produced }", "totals stay in range"),
        # The second round begins at the start again.
        ("zstream_run", ZLIB, "&mut output[produced..]);", "&mut output[..]);", "within the buffers"),
    ]),
    ("U06", "kani", ZSTREAM + "u06_inflate_pair", STREAM | {"zstream_run", "zlib_buf_cap", "zstream_reset"}, [
        ("zstream_run", ZLIB, "(*strm).next_out = next_out.as_mut_ptr();", "if self.total_out == 0 { (*strm).next_out = next_out.as_mut_ptr(); }", "current output range"),
    ]),
    ("U06", "kani", ZSTREAM + "u06_deflate_pair", STREAM | {"zstream_run", "zlib_buf_cap", "zstream_reset"}, [
        ("zstream_run", ZLIB, "(*strm).next_out = next_out.as_mut_ptr();", "if self.total_out == 0 { (*strm).next_out = next_out.as_mut_ptr(); }", "current output range"),
    ]),
    ("U06", "kani", ZSTREAM + "u06_run_after_the_end", STREAM | {"zstream_run", "zlib_buf_cap"}, []),
    ("U06", "kani", ZSTREAM + "u06_reset_and_end", STREAM | {"zstream_reset"}, [
        ("zstream_end", ZLIB, "        self.mode = Mode::Ended;\n        status\n", "        status\n", "between two calls|after the call"),
        ("zstream_end", ZLIB, "Mode::Inflate => z::inflateEnd(strm)", "Mode::Inflate => z::deflateEnd(strm)", "a stream of this kind"),
        ("zstream_reset", ZLIB, "Mode::Deflate => z::deflateReset(strm)", "Mode::Deflate => z::inflateReset(strm)", "a stream of this kind"),
    ]),
    ("U06", "kani", ZSTREAM + "u06_gzip_header", STREAM | {"set_gzip_header_os"}, [
        ("zstream_new", ZLIB, '"deflateInit2", level, 15 + 16', '"deflateInit2", level, 15', "gzip window bits"),
        # It is freed while zlib refers to it.
        ("set_gzip_header_os", ZLIB, "self.gzhead = Some(head);\n    }\n\n    /// Number", "drop(head);\n    }\n\n    /// Number",
         "dereference failure: deallocated dynamic object"),
    ]),
    ("U06", "kani", ZSTREAM + "u06_message_and_version", STREAM | {"zstream_msg"}, [
        ("zstream_msg", ZLIB, "if msg.is_null() {", "if false {", "dereference failure: pointer NULL|null pointer dereference occurred"),
    ]),
    ("U06", "kani", ZSTREAM + "u06_checksums", {"checksum"}, [
        ("checksum", ZLIB, "chunk.len() as z::uInt", "data.len() as z::uInt", "the next bytes"),
    ]),
    ("U06", "kani", REFTABLE_ZLIB + "u06_reftable_deflate", {"reftable_deflate"}, [
        ("reftable_deflate", SYSTEM, "libz_sys::deflateBound(s,", "libz_sys::deflateBound(std::mem::MaybeUninit::zeroed().as_mut_ptr(),", "open deflater for bound"),
        ("reftable_deflate", SYSTEM, "(*s).avail_out = bound;", "(*s).avail_out = bound + 1;", OUTSIDE),
        ("reftable_deflate", SYSTEM, "libz_sys::deflateEnd(self.0", "libz_sys::inflateEnd(self.0", "a stream of this kind"),
    ]),
    ("U06", "kani", REFTABLE_ZLIB + "u06_reftable_inflate", {"reftable_inflate"}, [
        ("reftable_inflate", SYSTEM, "(*s).avail_out = dst_len;", "(*s).avail_out = src_len;", OUTSIDE),
    ]),
    ("U06", "kani", REFTABLE_ZLIB + "u06_reftable_checksum", {"reftable_crc32"}, [
        ("reftable_crc32", SYSTEM, "data.len() as u32) as u32", "(data.len() as u32).wrapping_add(1)) as u32", OUTSIDE),
    ]),
    ("U07", "kani", PCRE2 + "u07_pcre2_pattern", PATTERN, [
        ("pcre2_new", PCRE, "pcre2_compile_8(pattern.as_ptr(), pattern.len(), options", "pcre2_compile_8(pattern.as_ptr(), pattern.len() + 1, options", OUTSIDE),
        ("pcre2_new", PCRE, "let code = NonNull::new(code).ok_or_else", "if code.is_null() { unsafe { pcre2_compile_context_free_8(compile_context); } } let code = NonNull::new(code).ok_or_else", "handles on failure"),
        # The tables are gone before the pattern is compiled.
        ("pcre2_new", PCRE, "pcre2_set_character_tables_8(compile_context, tables);",
         "pcre2_set_character_tables_8(compile_context, tables);\n                    pcre2_maketables_free_8(null_mut(), tables);",
         "dereference failure: deallocated dynamic object"),
        ("pcre2_drop", PCRE, "            pcre2_compile_context_free_8(self.compile_context);\n", "", "all is freed once"),
    ]),
    ("U07", "kani", PCRE2 + "u07_alternate", PATTERN | {"pcre2_exec", "pcre2_clone"}, [
        ("pcre2_clone", PCRE, "match_data: MatchData::new(&self.code)", "match_data: MatchData(self.match_data.0)", "distinct live match blocks"),
    ]),
    ("U07", "kani", PCRE2 + "u07_pcre2_match", PATTERN | {"pcre2_exec", "pcre2_clone"}, [
        ("pcre2_exec", PCRE, "line.len(), 0, flags", "line.len() + 1, 0, flags", OUTSIDE),
        # Without machine code.
        ("jit_compile", PCRE, "jitsize != 0", "true", "there is machine code"),
        # Any subject is given to the machine code.
        ("pcre2_new", PCRE, "PCRE2_UTF | PCRE2_UCP | PCRE2_MATCH_INVALID_UTF", "PCRE2_UTF | PCRE2_UCP", "any subject is allowed"),
        ("pcre2_new", PCRE, "Ok(Pcre2 { code: Arc::new(code), match_data, jit_on })",
         "// SAFETY: a broken copy.\n        unsafe { pcre2_code_free_8(code.code.as_ptr()) };\n        Ok(Pcre2 { code: Arc::new(code), match_data, jit_on })",
         "dereference failure: deallocated dynamic object"),
    ]),
    ("U07", "kani", PCRE2 + "u07_pcre2_jit_is_tried", {"try_jit"}, [
        ("try_jit", PCRE, "        pcre2_code_free_8(code);\n        working", "        working", "all is freed once"),
    ]),
    ("U07", "kani", PCRE2 + "u07_pcre2_message", {"pcre2_error_message"}, [
        ("pcre2_error_message", PCRE, "buf.as_mut_ptr(), buf.len())", "buf.as_mut_ptr(), buf.len() + 1)", OUTSIDE),
    ]),
    ("U07", "kani", POSIX + "u07_regex_pattern", EXPRESSION, [
        ("regex_new", REGEX, "if err != 0 {", "if err != 0 && err != libc::REG_BADPAT {", "there is an expression"),
        ("regex_drop", REGEX, "unsafe { libc::regfree(&mut *self.preg) };", "{};", "freed once"),
    ]),
    ("U07", "kani", POSIX + "u07_regex_match", EXPRESSION | {"try_exec_buf"}, [
        ("try_exec_buf", REGEX, "buf.len() as libc::regoff_t", "buf.len() as libc::regoff_t + 1", OUTSIDE),
        ("try_exec_buf", REGEX, "eflags | REG_STARTEND)", "eflags)", "the text has a length"),
        ("try_exec_buf", REGEX, "pmatch.len(), raw.as_mut_ptr()", "pmatch.len() + 1, raw.as_mut_ptr()", OUTSIDE),
    ]),
    ("U07", "kani", POSIX + "u07_regex_message", EXPRESSION | {"regex_error_text"}, [
        ("regex_error_text", REGEX, "String::from_utf8_lossy(&buf[..len]).into_owned()", "String::from_utf8_lossy(&buf[..len.min(2)]).into_owned()", "exact message before conversion"),
        ("regex_error_text", REGEX, "buf.as_mut_ptr().cast(), buf.len())", "buf.as_mut_ptr().cast(), buf.len() + 1)", OUTSIDE),
    ]),
    ("U14", "kani", "proofs::expat::proofs::u14_expat", {"expat_parse", "cdata"}, [
        ("expat_parse", "crates/githttp/src/expat.rs", "XML_SetUserData(parser, (&raw mut handler).cast());",
         "let mut other = Handler { f: &mut |_| {} }; XML_SetUserData(parser, (&raw mut other).cast());",
         "registered closure receives data before free"),
    ]),
    ("O07", "verus", "compat/verify/orders.rs", set(), [
        # The slash is taken for a part of the name.
        ("", LEVEL, "Some(i) => (&path[..i], Some(&path[i + 1..])),", "Some(i) => (&path[..i + 1], Some(&path[i + 1..])),", "postcondition not satisfied"),
        ("", LEVEL, "Some(i) => (&path[..i], Some(&path[i + 1..])),", "Some(i) => (&path[..i], None),", "postcondition not satisfied"),
    ]),
    ("O07", "kani", "builtin::mktree::proofs::o07_mktree", {"mktree_sorted_tree", "base_name_compare", "append_tree_entry"}, [
        ("mktree_sorted_tree", MKTREE, "base_name_compare(&a.name, a.mode, &b.name, b.mode)", "a.name.cmp(&b.name)", "sorted"),
        ("mktree_sorted_tree", MKTREE, "ent.mode, &ent.name, &ent.oid", "if ent.mode == 0o100755 { 0o100644 } else { ent.mode }, &ent.name, &ent.oid", "each complete entry once"),
        # Written before they are sorted.
        ("mktree_sorted_tree", MKTREE, "    qsort_by(entries, |a, b| base_name_compare(&a.name, a.mode, &b.name, b.mode));\n", "", "sorted"),
    ]),
    ("O07", "kani", "merge_ort::proofs::o07_merge", {"merge_sorted_tree", "base_name_compare", "append_tree_entry"}, [
        ("merge_sorted_tree", MERGE_ORT, "version.mode, name, &version.oid", "version.mode, name, &infos[0].result.oid", "each complete entry once"),
        ("merge_sorted_tree", MERGE_ORT, "base_name_compare(a, infos[*a_at].result.mode, b, infos[*b_at].result.mode)", "a.cmp(b)", "sorted"),
    ]),
    ("M01", "verus", SPEC + "lock.rs", set(), [
        # No O_EXCL.
        ("", SPEC + "lock.rs", "require(pre.fs.can_create(Name::Lock, file));", "require(!pre.fs.data.dom().contains(file));",
         "could not show invariant `one_holder` on the `post` state"),
        # The contents are not synchronized before the rename.
        ("", SPEC + "lock.rs", "require(pre.synchronized ==> pre.fs.synced.contains(file));", "",
         "could not show invariant `target_was_complete` on the `post` state"),
        # A lock is removed while its owner lives.
        ("", SPEC + "lock.rs", "require(pre.holders.dom() =~= Set::empty());", "",
         "could not show invariant `holder_has_the_file` on the `post` state"),
    ]),
    ("M02", "verus", SPEC + "index.rs", set(), [
        # A shared index goes that was used lately.
        ("", SPEC + "index.rs", "require(!pre.new.contains(hash));", "",
         "could not show invariant `index_is_sound` on the `post` state"),
        # The time passes while a command runs.
        ("", SPEC + "index.rs", "require(pre.writer.is_none() || !pre.writer.unwrap().alive);", "",
         "could not show invariant `writer_has_its_files` on the `post` state"),
    ]),
    ("M03", "verus", SPEC + "objects.rs", set(), [
        # The index of a pack comes first.
        ("", SPEC + "objects.rs", "require(pre.fs.has(Name::Pack(pack)));", "",
         "could not show invariant `index_of_a_pack_comes_last` on the `post` state"),
        # The pack goes before its index.
        ("", SPEC + "objects.rs", "require(!pre.fs.has(Name::Idx(pack)));\n        update fs = pre.fs.unlink", "update fs = pre.fs.unlink",
         "could not show invariant `index_of_a_pack_comes_last` on the `post` state"),
        # The name is given while the file is still written.
        ("", SPEC + "objects.rs", "== file && !pre.open.contains(file));\n        require(!pre.fs.has(Name::Loose(object)));", "== file);\n        require(!pre.fs.has(Name::Loose(object)));",
         "could not show invariant `files_stay` on the `post` state"),
    ]),
    ("M04", "verus", SPEC + "stack.rs", set(), [
        # A table goes before the list that has it.
        ("", SPEC + "stack.rs", "require(pre.gone.contains(table));", "require(pre.used.contains(table));",
         "could not show invariant `lists_name_only_tables` on the `post` state"),
        # The compaction does not look for its tables again.
        ("", SPEC + "stack.rs", "require(list.subrange(first, first + tables.len()) =~= tables);", "",
         "could not show invariant `holder_has_its_tables` on the `post` state"),
        # The names of tables can come again.
        ("", SPEC + "stack.rs", "is Adding);\n        require(!pre.used.contains(table));", "is Adding);",
         "could not show invariant `holder_has_its_tables` on the `post` state"),
    ]),
    ("M05", "verus", SPEC + "gc.rs", set(), [
        # What was marked may be in an old pack only.
        ("", SPEC + "gc.rs", "pre.stores.last().has_beside(o, old));\n        update gc", "pre.stores.last().has(o));\n        update gc",
         "could not show invariant `gc_keeps_what_is_used` on the `post` state|assertion failed"),
        # prune does not look at the time of the file.
        ("", SPEC + "gc.rs", "        require(!pre.new.contains(object));\n", "",
         "could not show invariant `nothing_is_missing` on the `post` state"),
        # A6 does not hold.
        ("", SPEC + "gc.rs", "Gc::Removing(_, marked) => marked.contains(object) || pre.new.contains(object),", "Gc::Removing(_, _) => true,",
         "could not show invariant `gc_keeps_what_is_used` on the `post` state|assertion failed"),
    ]),
    ("E28", "verus", "compat/verify/decimal.rs", set(), [
        ("", DECIMAL, "if rest == 0 {", "if rest < 10 {", ".* not satisfied.*"),
        ("", DECIMAL, "value.checked_mul(10)", "value.checked_mul(8)", "invariant not satisfied at end of loop body|postcondition not satisfied"),
        ("", DECIMAL, "b'0' + (rest % 10) as u8", "b'1' + (rest % 10) as u8", ".* not satisfied.*"),
    ]),
]
