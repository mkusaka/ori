# Verification of properties

The list below was fixed before the first proof was written. It is the
denominator: a property is only added, split or dropped together with a line in
"Changes to the list" at the end, and never because it turned out to be hard.

This complements, and does not replace, the comparison with upstream described
in [PORTING.md](PORTING.md#verification): a proof shows that a function has the
property written down here, not that it does the same as the C function.

## Rules

* The subject is the production function itself, compiled from its source file
  under `crates/`. A model or a copy never counts as `proved`.
* Status is one of
  * `proved`: holds for all inputs in the column "Bounds", checked by the tool
    named, with a negative control that fails;
  * `partial`: a part of the property or of the inputs is checked. The bounds
    say which. Fault injection, tests and Miri runs are never more than
    `partial`, because they look at some executions only;
  * `unproved`: nothing is claimed.
* A run that times out, runs out of memory or reaches an unwinding limit is not
  a result. Unwinding assertions stay on.
* An assumption has to be a documented precondition of the function, and the
  callers have to establish it. It is listed under "Bounds". Checks of the
  tools (overflow, bounds, pointers, unwinding) are not turned off.
* Every harness of Kani shows by a cover property that its end is reached. Without
  that, an assumption that nothing meets would make everything behind it true.
* Every proof has a negative control: the same harness is run on a deliberately
  broken copy of the function and must fail with the expected message. Harnesses that
  repeat another one with other sizes or values of the same functions share its control.

Tools: K = Kani (bit-precise, bounded), V = Verus (unbounded, deductive), M =
Miri (undefined behaviour in the executions of a test), F = fault injection
(the process is stopped, or a system call fails, at every step in turn, and the
repository is then examined).

## Tools

`compat/verify/run.py` runs the proofs of `compat/verify/proofs.py`, each followed by its negative controls.
`compat/verify/tools.sh` installs everything below `$ORI_WORK/tools`, and nothing outside of it is
used or changed, except for the `rustup` command itself. The same versions are used on macOS and Linux:

| Tool | Version | Compiler | File of the release | SHA-256 |
|------|---------|----------|---------------------|---------|
| Kani | 0.69.0 (CBMC 6.11.0) | 1.102.0-beta.1 (`beta-2026-12-22`) | `kani-0.69.0-aarch64-apple-darwin.tar.gz` | `88de8afd40f652852bf5062621d5f0d71a9f2bac3fc70e40a2372ac96ad3eaeb` |
| | | | `kani-0.69.0-aarch64-unknown-linux-gnu.tar.gz` | `dbf9545e7a4d9c0daeb0e66ac095c3d9dd42aeb89acb976ccf942d41ea6925ec` |
| `cargo kani` | 0.69.0 | the same | `kani-verifier` on crates.io | `29fd63cf2359e36fcc7ec9fa0c9ff882feb07b8e2b51464df678ff4533fcef1c` |
| Verus | 0.2026.12.20.7c69201 (Z3 4.16.0) | 1.100.1 | `verus-0.2026.12.20.7c69201-arm64-macos.zip` | `2b4d17369c8e8e19d20455cda8ac057685c0f0735483ea964f99f4c7ba56627c` |
| | | | `verus-0.2026.12.20.7c69201-arm64-linux.zip` | `56a7e8e065e86b8fb0532f5543c7290061f8c86b0788d15df8b6a8b1f22bb8aa` |

The releases are those of `model-checking/kani` and `verus-lang/verus` on
GitHub. The script compares the checksums before it unpacks anything.

### Where the proofs run

In GitHub Actions, on Linux for arm64 (`.github/workflows/proofs.yml`). Started by hand it runs all of them, or
those named. A push runs what its changes can affect: proofs whose row in the table is new or changed, and those
with a function in a changed file, by the list of an earlier run in `compat/verify/costs.tsv`. Files that a proof takes only
constants or types from are not in that list, so everything is run again for each candidate.

Each proof and each control is an item of its own, divided among machines by the times in the same file. A machine has 16 GB and runs one harness at a time, with
limits of 14.5 GB and one hour. The last job checks that each item has exactly one result.

**The result that counts is the one from Actions.** Elsewhere only proofs that are being written are tried. No proof is about code that exists on macOS only, and none
has to run elsewhere because of its size.

A run of everything on macOS, to be compared with the one in Actions, was stopped on Dec 28 2026 as not needed. Of the 193 items at commit
103460f5 it had finished 119 (92 proofs, 27 controls). 118 of them have the same verdict in both. The other one, `e25_ewah_returns_what_was_added_to_ones`, was proved
in Actions with 6.9 GB and stopped on macOS at the limit of 14.5 GB, so that it has no verdict there. Two of the 118, `e22_obj_8` and `e22_obj_9`, were
stopped at this limit in both, and have been rewritten since; they are proved in Actions with less than 2 GB. The other 74 items were not compared.

Kani compiles the whole of `gitcore` with `cfg(kani)`; the harnesses are in
`crates/gitcore/src/proofs`, or in the module of the function if they need
its private parts. The functions that report an error or die are
replaced there: the first by one that returns -1 as documented, the second by a
panic, so that reaching it fails the proof. The texts of messages are not made. Kani turns off the checks of CBMC
for the arithmetic of C, and checks the operations of Rust itself.

For Verus a function has to be in a source file that does not need the rest of
the crate. The files in `compat/verify` include it with `#[path]`, and its
contract is an attribute in the production file that only Verus sees.

## Trust boundary

These are assumed by every proof and are not repeated in the tables.

* **T1** The compilers and the verifiers: rustc and LLVM, Kani with CBMC and
  its SAT solver, Verus with Z3 and the specifications in `vstd`. The verifiers
  use their own version of rustc, not the one that makes the release build.
* **T2** The standard library behaves as documented. Kani does run its code;
  Verus uses a specification of it.
* **T3** The kernel and the file system: `rename(2)` replaces atomically,
  `open(2)` with `O_CREAT|O_EXCL` creates at most once, `fsync(2)` makes the
  data durable, and a mapped file is not changed by others.
* **T4** Foreign code: zlib, PCRE2, libcurl, expat, libc.
* **T5** SHA-1 and SHA-256 have no collisions. The hash crates are correct.
* **T6** 64-bit targets. `usize` has 64 bits everywhere.

## Properties

Paths are relative to `crates/gitcore/src`.

### Encodings (round trips)

RT means: for every value the writer accepts, the reader returns the value and
consumes exactly the bytes that were written, whatever follows them. TOTAL
means: for every input the reader returns a value or an error, does not read
out of bounds, does not overflow, and on success consumes no more than there is.

| ID | Production function | Property | Tool | Status | Bounds | Trust |
|----|---------------------|----------|------|--------|--------|-------|
| E01 | `varint.rs` `encode_varint`, `decode_varint` | RT for all `u64`; the returned length is the number of bytes appended | K | proved | all values, with arbitrary bytes after the integer, up to 24 in all; unwinding limit 12, asserted |  |
| E02 | `varint.rs` `decode_varint` | TOTAL; on failure the input is not advanced | K | proved | all inputs of 0 to 24 bytes, of which at most 10 are consumed; unwinding limit 12, asserted |  |
| E03 | `pack_write.rs` `encode_in_pack_object_header`, `packfile.rs` `unpack_object_header_buffer` | RT for types 1 to 7 and all sizes | K | partial | shown for sizes below 2^60, with arbitrary bytes after the header, up to 24 in all. It does not hold above: the writer accepts sizes from 2^60 on and the reader refuses each of them (also shown), as the C code does; unwinding limit 12, asserted | `die!` is shown not to be reached |
| E04 | `packfile.rs` `unpack_object_header_buffer` | TOTAL for a non-empty buffer; a truncated or too large header gives length 0 | K | proved | all inputs of 1 to 24 bytes, of which at most 9 are consumed; unwinding limit 12, asserted | `error!` returns -1 |
| E05 | `pack_write.rs` `encode_ofs_delta`, `packfile.rs` `parse_ofs_delta` | RT for all offsets a pack can have | K | proved | all deltas and bases with 0 < base < delta < 2^63; unwinding limit 12, asserted | |
| E06 | `packfile.rs` `parse_ofs_delta` | TOTAL; a returned base lies in the pack and strictly before the delta | K | proved | all inputs and all offsets below 2^63; at most 10 bytes are asked for; unwinding limit 12, asserted. Precondition: the offset of the delta is not negative | |
| E07 | `reftable/record.rs` `put_var_int`, `get_var_int` | RT for all `u64`, or `EntryTooBig` and nothing written | K | proved | all values, a buffer of 0 to 24 bytes with any contents; unwinding limit 26, asserted | |
| E08 | `reftable/record.rs` `get_var_int` | TOTAL | K | proved | all inputs of 0 to 24 bytes, of which at most 10 are consumed; unwinding limit 12, asserted | |
| E09 | `tree_walk.rs` `TreeDesc::decode`, `object.rs` `parse_mode` | TOTAL for any buffer | K | proved | one entry, both hash sizes, all buffers of 0 to 48 bytes, with raw and canonical modes; unwinding limit 50, asserted | the text of the messages is not made; `memchr` of libc is replaced by a loop (T4) |
| E10 | `tree/write.rs` `append_tree_entry` and `tree_walk.rs` `TreeDesc` | RT of a list of entries | K | proved | Two entries and the end with arbitrary hashes: `100644 a`, `40000 b c` for both hash sizes; also `40000 a`, `100755 a.b` and `120000 7`, `160000 70` for SHA-1. One directory with a fixed SHA-1 and any NUL-free name of 1 or 3 bytes. Octal digits for all 16-bit modes. Unwinding limits 50 and 13, asserted. RT requires a nonempty name without NUL. The callers and ordering are outside this proof (see O07). `mktree` does not look at whether a name is empty, as in C; the readers refuse such an entry | libc `memchr` replaced by a loop (T4) |
| E11 | `commit.rs` `append_commit_header`, used by `write_commit_tree` for `commit_tree_extended`; `CommitRef::parse_buffer` | RT of tree, parents and committer date | K | proved | Tree and two parent lines with arbitrary object names for both hash sizes, read by `parse_tree_line` and `parse_parent_line`; no further parent is found. Full `parse_buffer`: fixed object names; SHA-1 with 0 parents and 1 date digit or 2 parents and 10 digits; SHA-256 with 1 parent and 1 digit. Each case has arbitrary decimal digits of the stated width, zone `+0130`, exactly one arbitrary message byte, two arbitrary non-LF author bytes and a committer of the form `N <E>` with one non-LF byte each for N and E. No later UTF-8 conversion or signing. Unwinding limit 34, asserted | fresh objects with the requested names instead of object tables; no grafts or commit-graph; ASCII check instead of UTF-8 validation |
| E12 | `commit.rs` `CommitRef::parse_buffer`, `parse_commit_date` | TOTAL for any buffer | K | partial | `parse_tree_line`: all buffers up to 48 bytes (SHA-1) and 72 (SHA-256); `parse_parent_line`: one step on up to 50 and 74 bytes respectively, including progress. `parse_commit_date` separately: all buffers up to 16 bytes and those up to 26 starting with `author`, newline and `committer`. `parse_buffer` on a fresh commit: all SHA-1 buffers up to 150 bytes, both settings of `keep_true_parents`, no graft, shallow, empty or one-parent graft. Returns 0 or -1, marked parsed exactly on success; on success has a tree and the traversed list has exactly the visible parent lines (at most two) plus graft parents (at most one). Unwind limits 34, 28, 18 and 9, asserted. Open: date parsing on longer suffixes in the composition | In the composition the date and hex conversions and repository lookups are replaced by arbitrary results; graph loading is omitted (I03); no error texts |
| E13 | `read_cache/disk.rs` `append_fields`, `ondisk_flags`, `append_name`, `parse_fields`, `parse_entry`; versions 2 and 3 | RT of an entry with padding, extended flags and names above 4095 bytes | K | proved | All fields for both hash sizes. Shared non-v4 branch via version 3. Arbitrary NUL-free names with arbitrary eight trailing bytes: without extensions SHA-1 lengths 0–8, SHA-256 1, 4, 5, 6; extended SHA-1 1, 3, 7, SHA-256 1, 3. Fixed flags there. Separately SHA-1 `ab`: every stage and valid bit, without extensions and with each combination of intent-to-add and skip-worktree, discarded bits all clear or all set. Only file flags return. Length field for any length; end search with a saturated field at actual lengths 4 and 8, not a full long entry. Unwinding limit 12, asserted. Storage see E15 | error texts omitted |
| E14 | the same, version 4, and `common_part`, `replace_name` | RT of a sequence of entries with compressed names | K | proved | Eleven single steps with old and new names of 0–4 bytes and 0–3 common bytes, including first, longer, shorter, equal and empty names. Both hash sizes and both extension settings represented, not every combination. Flags and compared bytes fixed, other bytes arbitrary. Separately `common_part` and replacement using that prefix for any two byte strings of lengths 0–4, including empty, with room for the result. Thus each checked step leaves the writer and reader with the same name. Multi-byte lengths see E01. Unwinding limits 6 and 12, asserted | error texts omitted |
| E15 | `read_cache/disk.rs` `create_from_disk` | TOTAL for any map, version and position | K | partial | The reader, `parse_entry`: entries of at most 70 (SHA-1) and 82 bytes (SHA-256) with any contents, versions 3 and 4 (all others take the path of 3), a previous name of at most 3 bytes or none; unwinding limit 12, asserted. It is given the rest of the map from the position on. Open: storing the entry | the texts of reports are not made |
| E16 | `read_cache/disk.rs` `read_eoie_extension`, `read_ieot_extension`, `load_index_extensions` | TOTAL for any map | K | proved | all files of at most 100, 84 and 84 bytes, both hash sizes, any offset. Of `load_index_extensions` one step, `extension_at`, from any offset: it stays in the file and goes on. Unwinding limits 82 and 10, asserted | the hash of any data is any hash (T5); the contents of the extensions are read by other functions |
| E17 | `pkt_line.rs` `packet_header`, `packet_length` | RT for sizes up to 65535; `packet_length` accepts exactly four hex digits | K | proved | all sizes, all inputs of 4 bytes; unwinding limit 6, asserted | |
| E18 | `pkt_line.rs` `packet_read_with_status` | TOTAL for any source buffer; lengths 0 to 2 have their special meaning, 3 and lengths above the buffer are refused | K | proved | sources of 0, 3, 4, 6 and 8 bytes with any contents behind the length, each length 0 to 9, room for at most 8 bytes, with and without the options for the newline and the side band. The lengths from 10 to 65535, and digits that are not hex, with room for at most 6 bytes; unwinding limit 11, asserted | `packet_length` gives any other length there (E17); the trace is left out |
| E19 | `refs/packed_backend.rs` `merge_updates`, `next_record` | RT of a list of references with peeled values | K, V | partial | One `write_packed_entry` record read by `parse_ref_line` and, if present, `parse_peeled_line`. Both hash sizes, arbitrary values, arbitrary peeled value or none, three non-LF name bytes. Exact written length and recovered fields at EOF and with 1 or 2 arbitrary bytes following. Longer suffixes are not quantified in Kani: by inspection the ID decoder consumes a fixed width, the name scan stops at the first LF, and the peeled parser checks the LF immediately after the ID. O09 covers merge order under its contracts; the full iterator over arbitrary lists remains open. Unwinding limit 34, asserted | ASCII check instead of `str::from_utf8` |
| E20 | `refs/packed_backend.rs` `next_record`, `find_start_of_record`, `find_end_of_record` | TOTAL for any snapshot that ends in a newline | K | partial | Accepted lines end with LF within the slice: `parse_ref_line` on 0–45 bytes (SHA-1) or 0–69 (SHA-256), `parse_peeled_line` on caret-prefixed slices of 1–43 or 1–67 bytes respectively. Unwinding limit 34. Navigation on 0–14 bytes, empty or LF-terminated, starting at zero or after any LF, any remaining byte position. `Snapshot::find_location` in both modes on 0, 3, 5 or 7 bytes with the same termination and start conditions, hex width 2 and queries of 0–2 bytes: result between the chosen start and EOF inclusive, at zero or after LF, hits strictly before EOF. Unwinding limits 16 and 9 respectively, all asserted. Open: `next_record` cursor arithmetic from arbitrary iterator states; O09 exercises it on a fixed file only | name validation and skip regions not checked here |
| E21 | `reftable/record.rs` `encode_key`, `decode_key`, `decode_keylen` | RT for all previous keys, keys and value types | K, V | proved | RT: all keys and previous keys of at most 4 bytes, all value types, any room up to 8 bytes. TOTAL: all inputs of at most 12 bytes; unwinding limits 12 and 16, asserted | |
| E22 | `reftable/record.rs` `encode` and `decode` of `RefRecord`, `LogRecord`, `ObjRecord`, `IndexRecord` | RT of each kind of record, both hash sizes | K | proved | names of 2 bytes, messages, persons and targets of at most 3 bytes without NUL, any numbers and hashes, both hash sizes. Of an update in the log one group of values is any at a time (hashes, texts, the times), as they do not depend on each other but for their places. Object records with 0 to 2 offsets of any size, and with 7 to 9 whose distances are below 128. The match over the kinds in `Record` is not part of it; unwinding limits 12 and 34, asserted | |
| E23 | `reftable/record.rs`, `reftable/block.rs` readers | TOTAL for any block | K | proved | Records: inputs of at most 12 bytes with hashes of 2 bytes, and the end within or right behind hashes of 20 and 32 bytes. Blocks of 12 bytes: `init` gives a sound block or refuses; from any offset, with any contents behind it and any key of at most 2 bytes, `next` stays in the block and goes on (index and references), and so does each step of the search over at most 4 restart points. Unwinding limits 8 and 14, asserted | zlib gives any contents of a block of the log (T4) |
| E24 | `ewah/ewah_io.rs` `serialize_to`, `read_mmap` | RT of the words, the bit size and the position of the last run length word, below 2^32 bits and words | K | proved | all bitmaps of at most 2 words with any contents, size and position; unwinding limit 30, asserted | |
| E25 | `ewah/ewah_bitmap.rs` `add`, `add_empty_words`, `add_dirty_words`, `set`, `iter` | the iterator returns the words that were added | K, V | proved | every two of 11 ways to add one or two words, with any contents, except that `add` of a word that is neither all zeros nor all ones is shown alone or second only; two bits at both sides of the ends of three words; all bits of two words; unwinding limits 12 and 129, asserted | |
| E26 | `ewah/ewah_bitmap.rs` `iter`, `each_bit`, `checked_len` | TOTAL for a bitmap read from any file: no access out of bounds | K | proved | `checked_len`: all inputs of at most 36 bytes (3 words). `iter`: all bitmaps of at most 3 words with runs of at most 2 words. `each_bit`: all orders of at most 3 words with any runs of zeros and literal words of at most 3 bits, and a run of 64 ones; unwinding limits 6, 9 and 66, asserted. `read_mmap`: it takes a bitmap of at most 3 words exactly if all of it is there, and refuses more | `each_bit` is only called for bitmaps that `checked_len` accepts |
| E27 | `hex.rs` `to_hex`, `get_oid_hex` | RT for both hash sizes; anything else than hex digits is refused | K | proved | all hashes of both sizes, and all inputs of 0 to 64 bytes; unwinding limit 34, asserted | `str::from_utf8` is replaced by one that checks for ASCII |
| E28 | `object_file.rs` `format_object_header`, `parse_loose_header`; `object_file/decimal.rs` `append_decimal`, `parse_decimal` | RT for the four types and all sizes; TOTAL | K, V | proved | Verus: all sizes produce canonical digits of that value; digit strings parse to their value or overflow exactly when it does not fit in 64 bits. Kani: commit 0, tree 9, blob 10 and 2^64 − 1, tag 4096. TOTAL for headers of 0–27 bytes. Canonical sizes above 2^64 − 1 reach `die!`, not an arbitrary panic; returning fails. Unwinding limits 24 and 34, asserted | On overflow `die_fl` covers the exit and stops the path. The maximum fitting blob size reaches the end. Error text not checked |
| E29 | `diff_delta.rs` `diff_delta` with `diff_delta/index.rs` `create_index` and `diff_delta/create.rs` `create`; `patch_delta.rs` `patch_delta` with `patch_delta/apply.rs` `begin` and `apply` | RT: applying the delta to the source gives the target | V, K | proved | Any nonempty source, any target and `max_size`. Each returned delta decodes to the target and fits a nonzero limit. `create` returns `None` only for an empty target or when the buffer already encoding a target prefix, including any pending literal run, exceeds a nonzero limit. An initially empty proof-only buffer records the actual bytes at each size check, together with the target cursor and pending count. This is not a lower bound on other encodings. `apply` follows gitformat-pack for arbitrary deltas. Index offsets are bounded and monotone, source pointers in range, chains long enough for culling above 64 entries. Kani checks the hash stays below 2^31 with the tables. Wrappers inspected, not proved here: `diff_delta` also refuses empty sources; E30 exercises `patch_delta` | no slice or vector longer than `isize::MAX` (T2) |
| E30 | `patch_delta.rs` `patch_delta` | TOTAL for any source and delta; the result has the announced size | K | proved | sources of 0 to 4 bytes and deltas of 0 to 9 bytes that start with two sizes below 128; unwinding limit 11, asserted | `xmallocz` is replaced by an allocation that does not fail |

### Order and uniqueness

| ID | Production function | Property | Tool | Status | Bounds | Trust |
|----|---------------------|----------|------|--------|--------|-------|
| O01 | `read_cache.rs` `cmp_cache_name_compare`, and the comparison in `IndexState::name_stage_pos` | both are the lexicographic order of (name, stage): total, antisymmetric and transitive, and equal only for equal name and stage | V | proved | names of any length, all stages | `<[u8] as Ord>::cmp` is lexicographic (T2) |
| O02 | `read_cache/order.rs` `name_stage_search`, used by `IndexState::name_stage_pos` | in a sorted index, `Ok` is the entry asked for, and `Err` the only position that keeps the index sorted | V | proved | any number of entries, names of any length. Precondition: the index is sorted | T2 as for O01 |
| O03 | `read_cache.rs` `IndexState::add_entry` | without `ADD_CACHE_JUST_APPEND` a strictly sorted index stays strictly sorted, and no name has both stage 0 and a higher stage | V, K | unproved | | |
| O04 | `read_cache.rs` `remove_entry_at`, `remove_marked_entries`, `rename_entry_at`, `sort_entries` | the index is strictly sorted afterwards | V, K | unproved | | |
| O05 | `tree/order.rs` `base_name_compare` | a total order on the names of a tree (without NUL and slash), in which a directory sorts as if its name ended in a slash | V | proved | names of any length, all modes | T2 as for O01 |
| O06 | `tree/order.rs` `df_name_compare` | equal for a file and a directory of the same name; otherwise the same as `base_name_compare` | V | proved | names of any length, all modes | T2 as for O01 |
| O07 | tree writers of E10 | the entries of a written tree are strictly sorted by `base_name_compare` | V, K | partial | From the index (`cache_tree.rs` `update_one`, `cache_tree/level.rs` `split_at_slash`), Verus: two index paths representing distinct tree entries preserve strict order, any length; transitivity by O05. Preconditions: strictly sorted stage-0 index, no directory without a slash, nonempty names without NUL, subtree counts cover all entries below (I04). Kani: `mktree.rs` and `merge_ort.rs` pass a sorted permutation of three complete entries to the serializer, strictly sorted unless two have equal names and are both directories or both non-directories. Names of 1, 2, 1 bytes without NUL or slash, independent modes 100644, 100755, 120000, 40000 or 160000, any object IDs including repeats, one hash format per tree (SHA-1 or SHA-256). Unwind 34, asserted. Open: `notes.rs`, longer lists, uniqueness in `merge_ort.rs`; `mktree` accepts duplicate names | `qsort()` sorts (T4); `append_tree_entry` writes its arguments (E10) |
| O08 | `refs/packed_backend/records.rs` `cmp_packed_refname`, `find_location`, used by `Snapshot::find_location` | a total order; the search finds a record exactly if there is one | V | proved | Lexicographic order; any sorted records (duplicates allowed), begin within the buffer or at EOF, buffer length plus hex width below `usize::MAX`. With `start = true` (`find_reference_location`: `read_raw_ref`, iterator `seek`, exclusion starts), `Ok` iff an exact name exists; `Err` gives the insertion boundary between smaller and larger names. With `start = false` (`find_reference_location_end`: exclusion ends), `Ok` is an exact match but is not guaranteed for a present name; `Err` lies after all smaller names and all names with the requested prefix, including equals, before all other larger names. Neither mode guarantees which duplicate is returned on a hit | |
| O09 | `refs/packed_backend.rs` `merge_updates` with `refs/packed_backend/merge.rs` `merge` | the file written is strictly sorted, each name occurs once, and names without an update keep their value | V, K | partial | Verus: arbitrary strictly sorted inputs and updates, names of any length. On success the loop under the `merge.rs` contracts applies accepted changes and keeps other records, including rejected and check-only updates. `RefTransaction::prepare` sorts updates and rejects duplicates; existing file order and uniqueness assumed. Kani (SHA-1): keep or skip on a fixed two-record file with a peeled first record; old-value checks and rejection for two fixed update names, arbitrary values and flags; for any one-byte name, values and flags compare the complete output independently with deletion (0 bytes), a 43-byte record or an 85-byte peeled record. Unwinding limit 43, asserted. Open: implementation of the contracts beyond these bounds | stream, message texts and name checks replaced; lexicographic slice comparison (T2) |
| O10 | `reftable/record.rs` `LogRecord::key`, `compare_key`, `RefRecord::key`; `reftable/key.rs` `append_update_index`, `compare_log_keys` | the order of the keys is the one of (name, update index descending) | V | proved | names of any length, all update indexes. Precondition: no NUL in the name, which `cstr` cuts off for the key. The key of a reference is its name, so that its order is that of the names | `<[u8] as Ord>::cmp` is lexicographic, `u64::to_be_bytes` gives the highest byte first (T2) |
| O11 | `reftable/writer.rs` `Writer::add_record`, `reftable/key.rs` `take_next_key` | refuses a key that is not greater than the last one; the keys of a table are strictly increasing | V, K | partial | The comparison, `take_next_key`: any two keys; a key is taken, and becomes the last one, exactly if it is greater than the last one, and else the last one stays. `add_record`, in Kani: the first two records of a block that has begun, any keys of 2 bytes; the second one is refused without a change of the block unless it is greater; unwinding limit 6, asserted. Open: that the keys of a whole table are strictly increasing | `<[u8] as Ord>::cmp` is lexicographic (T2) |
| O12 | `reftable/entries.rs` `BlockIter::next_entry`, `seek_entry` and what they use, down to `get_var_int`; `reftable/search.rs` `binsearch`; used by `reftable/block.rs` `BlockIter` | the search finds the first record with a key not less than the one asked for | V, K | proved | Blocks of any size with any number of records and restart points, any key: afterwards the iterator returns exactly the records from the first one on whose key is not less, or is at the end if there is none. `binsearch`: any number of positions; it returns the first position for which the answer is true, or an error that the comparison gave; precondition: the answers are ascending, and the same for the same position. Preconditions of the search: the block is as a writer makes it, that is, the bytes up to the restart points are records with strictly increasing keys (O11), each of which has the key that was read as its own (so names have no NUL), each restart point is at one of them that has its whole key, in their order, and all of it lies in the block (E23). In Kani: blocks of two index records that `BlockWriter` made are such, with one and with two restart points and one byte of each key fixed; a record that was read has the key it was read with, for each of the four kinds, with names of 3 bytes without NUL (objects and index: any 3 bytes), hashes of 2 bytes, and at most 6 bytes of value (log: 10); unwinding limit 14, asserted. The match over the kinds in `Record` is not part of it | `<[u8] as Ord>::cmp` is lexicographic (T2) |
| O13 | `reftable/merge.rs` `Merge`, `reftable/pq.rs` `MergedIterPqueue`, used by `reftable/merged.rs` | the merged iterator returns each key once, in order, from the newest table that has it | V, K | proved | Any number of tables below 2^63 with any number of records. After `seek` all is to come that the tables have from the wanted record on. Each step returns the record with the least key of all that remain, from the newest table that has it; the records with this key are then gone from all tables, all others remain, and their keys are greater. It ends only when nothing remains. With `suppress_deletions` those that are passed are deletions, and none is returned. After an error nothing is claimed. Preconditions: the iterator over each table returns strictly increasing keys, and after `seek` begins with the first one that is not less than the wanted one (O12 shows this within a block, not from block to block); the comparison of the records is a total order. The last in Kani: `Record::compare` is the order of the names for references and that of the keys (O10) for the log, names of at most 2 bytes, update indexes below 2^31; unwinding limit 6, asserted | `<[u8] as Ord>::cmp` is lexicographic (T2) |

### Reachability

| ID | Production function | Property | Tool | Status | Bounds | Trust |
|----|---------------------|----------|------|--------|--------|-------|
| R01 | `revision/walk.rs` `get_revision_1`, `process_parents` | without limits, exactly the commits reachable from the tips are returned, each once | V | partial | `stream::get`: any finite fixed effective graph, unrestricted streaming, arbitrary dates, successful parsing. From tips queued and nothing returned, each return is fresh, reachable and preserves coverage of tips and parents of prior returns; exhaustion implies exact least parent closure. `discover`: successful interesting-parent loop adds exactly visited parents to SEEN, calling enqueue only for unseen ones. Adapter composition and caller bookkeeping open; by a review, `RevInfo` keeps the contracts if no flags of an earlier walk are left (`reset_revision_walk`) and nothing is skipped (`--skip`) | T5; `Stream`: pop removes one occurrence, no age exclusion, expand preserves other work and adds only parents, covering every parent by queued, prior returns or current commit; repeats do not increase remaining queue length. Show iff not previously returned, caller records returns. `Walk`: finite iterator over selected parents, skips and parsing preserve SEEN, seen reads it and enqueue inserts just its argument |
| R02 | `revision/walk.rs` `limit_list` | with negative tips, no commit that is reachable from a positive tip only is dropped | V | partial | `limit::drain`: successful drain includes every vertex of any finite positive-tip path outside negative closure, before later list processing. Arbitrary dates, no filters or exclusions on the path, fixed effective parents. Not the flag, slop or parent-processing implementations; by a review, they keep the contracts if no commit is marked uninteresting by an earlier walk | T5; `Limit`: tip initially queued, pop preserves other work, decreases remaining steps and covers the next path parent by queued, appended or current. Negative and date tests spare the path; marking preserves queue and output, stopping only with no path vertex queued; append inserts the commit |
| R03 | `commit_reach.rs` `paint_down_to_common` | the commits marked are exactly the common ancestors, stale ones marked as such | V | partial | `paint::classify`, `propagate`: any flags, any finite effective parent list. Candidate iff both sides and not stale; pass just the two side bits and stale iff already stale or candidate. After successful propagation the set having the whole mask is exactly its old value union the parents; a returned failure names a parent still lacking the mask. Not the outer queue, result list or completeness across generation cutoffs and early exits; by a review, `PaintState` keeps the contracts for the flags that the queue lets in (stale only with both sides) | T5; `Parents`: next consumes one occurrence, preserving marks; has tests the full mask, parse preserves traversal state, put adds that parent to the fully marked set without changing the iterator |
| R04 | `list_objects.rs` `traverse_commit_list` | every tree and blob of a returned commit is shown, unless it is marked uninteresting | V | partial | `traverse::traverse`: any finite revision stream, either batching policy. Every returned commit's root obligation is covered by completed non-commit traversals on return. Not tree descent, object filtering or callbacks | T5; `Traversal`: next records each return and preserves coverage, schedule covers its root by pending or completed work without losing earlier coverage, flush completes all pending work and preserves completed coverage. For root coverage require that trees are asked for (`tree_objects`) and no missing commits are passed over; for object coverage also blob output, readable roots and contents, no suppressing filters, consistent SEEN and uninteresting subtrees, noninterfering callbacks |
| R05 | `reachable.rs` `mark_reachable_objects` | the roots include all references, reflogs, HEADs of all worktrees, the indexes and the files of a running rebase | V | partial | Exact call sequence for both reflog settings before either walk. All kinds with mark_reflog true and single_worktree false; rebase autostash and orig-head in both backends. Assumes readable valid inputs and complete enumerators; their results and traversal not verified. | T5 |
| R06 | `builtin/prune.rs` `prune_object`, `prune_packed.rs` `prune_packed_objects` | an object is deleted only if it is unreachable and older than the limit, or is also in a pack that exists | V | partial | Both decisions for all flags and unsigned 64-bit times; expiry includes equality. No dry-run deletion. Assumes accurate reachability, stat and pack lookup, stable files and a surviving pack. Dispatch to unlink inspected, not verified. | T3, T5 |
| R07 | `repack.rs`, `builtin/repack.rs`, `builtin/gc.rs` | at every moment, each reachable object is in a complete pack or a loose file; old packs go only after the new ones are in place | V | partial | Any generated pack count: all installs before refresh, successful refresh before retirement and then loose pruning. Assumes complete installs, correct retirement set, coverage outside that set and stable surviving copies. Pack contents, command dispatch, concurrent changes and durability not verified. | T3, T5 |

### Changes of state

| ID | Production function | Property | Tool | Status | Bounds | Trust |
|----|---------------------|----------|------|--------|--------|-------|
| S01 | `lockfile.rs` `LockFile::hold`, `commit`, `rollback`, `close`, `reopen`; `tempfile.rs` | the states are unlocked, open, closed; the target is changed by `commit` only, and nothing is left behind by `rollback` | K, F | partial | `/x`, `LOCK_NO_DEREF`, PID off, no stream or timeout. Hold, optional close, one legal operation and drop, including syscall errors. Descriptors closed once; only commit attempts a rename, once, and not if its own close fails (an earlier close that failed does not count, as in C). Rollback attempts unlink; failure can leave the name. Drop defers removal to exit. Longer sequences and registry open; real failures, exit and interruption for F. | T3; close consumes fd even on error; failed rename/unlink preserve names; absolute path, permissions and registration abstracted |
| S02 | `lockfile.rs` `LockFile::hold`, `tempfile.rs` `create_tempfile_mode` | of several processes at most one holds the lock | K, F | partial | S01 path and options. Both opens including the EINVAL retry request exclusive creation. An existing name prevents acquisition. Success disables M01's `Fs::can_create` guard until removal. Other paths and aliases open; real concurrent opens and interruption for F. | T3 atomic exclusive creation; M01 A2, same stable name |
| S03 | `read_cache/disk.rs` `write_locked` | the index is the old one or the complete new one after an interruption at any step, and a lock file is all that can remain | K, F | partial | All flags, skip, alternate and Boolean write/finish results: finalize with checksum and conditional sync before close; commit only on write success. Open `index.lock` fd 7, no PID file, normal destination, unwind 24: successful seal and close before LockFile commit; through rollback and Tempfile rename/delete only rename can change `index`, cleanup attempts only the lock. | T3, M01 A1/A2; index sync for durability. Assume write/finalize, hooks, signal registry and syscall effects; other paths and actual stops open. |
| S04 | `read_cache/disk.rs` `write_split_index`, `write_shared_index` | as S03; an index never names a shared index that does not exist | K, F | partial | S03 plus all base/fallback/split outcomes and u32 identity token. With `COMMIT_LOCK`: a caller that commits the lock itself asks for no synchronization, neither of the shared index. Successful write and chmod precede rename, recording follows success, required base precedes split. Open `sharedindex_123456` fd 7 to `sharedindex.a`, unwind 24: sync request, successful close and rename before split; unlink only the temporary. | T3, M01/M02 A1–A3; repository index with index sync. Assume hash/path binding, split encoding, existing base, expiry/freshening, full fallback and callback effects. |
| S05 | `refs.rs` `RefTransaction` (prepare, commit, abort), `RefTransactionState` guards | only the transitions open to prepared to closed, and open to closed, are possible; others are a `BUG` | K | partial | All nine state/operation dispatch decisions: five permitted, four stop. Abort on Open does not ask for the backend. That it consumes the transaction is seen from its signature, not by Kani. Backend state assignments, hooks and error propagation open; interrupted updates for F. | `BUG` stops execution |
| S06 | `refs/files_backend.rs` `do_prepare`, `do_finish`, `transaction_cleanup` | if prepare fails, no reference has changed and no lock remains | V | partial | Ordinary transactions, any final update count. Every returned staging error runs cleanup over all lock uses and closes the transaction. Assumes staging publishes nothing and records each retained use, balanced counts, successful rollback, abort and packed unlock; not process exit or panic. | T3 |
| S07 | the same | after an interruption each reference has its old or its new value, and never a broken one | V | partial | Any number of updates: ordered update and loose deletion passes, with reflog deletion and successful packed phase between. Per-name result assumes distinct effective writes, complete lock files, regular file refs and no `core.preferSymlinkRefs`, atomic rename or unlink and cooperating writers. Effect bodies and initial transactions not verified. | T3 |
| S08 | `refs/packed_backend.rs` transaction | `packed-refs` is the old or the new file after an interruption; a deleted reference does not reappear with its packed value | V | partial | One replacement attempt before cleanup; every loose deletion follows packed success, any count. Assumes atomic replacement, complete prepared file, unique packed names, ordinary accepted deletions, correct packed omission or absence and exclusion through loose unlink. Not a proof of the merge or of other writers. | T3 |
| S09 | `refs/files_backend.rs` `check_old_oid`, `lock_raw_ref`; `refs/reftable_backend.rs` `prepare_single_update`, `do_prepare`; `refs.rs` old-OID and order helpers | an update with an old value succeeds only if the reference has this value while it is locked | K, F | partial | Same-algorithm SHA-1 or SHA-256 OIDs, arbitrary flags, empty or one-byte referent. Required OID comparison accepts only equality, rejecting dangling no-deref creation. Callback order for one file lock attempt and 0–4 initial stack requests. Missing-ref paths, symbolic targets, appended updates, concrete stack identity and lifetime open; real interference and interruption for F. | T3; successful callbacks acquire and retain the requested lock |
| S10 | `reftable/stack.rs` `Addition::commit`, `compact_range` | `tables.list` names only tables that exist and are complete, after an interruption at any step | K, F | partial | One old and one added byte name, unwind 8: rename before append, no published name left for Drop. Optional compacted u8 token before list, remove only on list failure. Every nonempty range of `[a,b]` replaced by `c` or nothing in the name iterator, unwind 5. `tables.list.lock` fd 7, no PID file, one line, unwind 20: write/sync/close/rename through Flock, any first failure, only lock unlinked. | T3, M04 A1/A4; reference sync, held locks, complete table effect, valid replacement range, old-file cleanup, atomic failed commit and correct path bindings. |
| S11 | `reftable/stack.rs` `reload_once` | a reader sees the list before or after a change, and none of the states between | K, F | partial | Parse and open `a` then `b` from a two-line file, unwind 4. One list of 0–3 u8 tokens, any first failure, unwind 6: ordered opens or abort. Two distinct tokens per old and new list, optional missing name and merge failure: exact merged snapshot, retire only old unlisted handles after success. Disjoint lists if reuse disabled. | T3, M04 A1/A4; atomic list input, open/reuse binds immutable table, merge and retire implement their effects. Outer retry and concurrent stops not simulated. |
| S12 | `reftable/segment.rs` `suggest_compaction_segment` | the segment lies in the list, and the sizes form a geometric sequence after it was compacted | V | proved | any number of tables, all factors. Preconditions: the sum of the sizes times the factor fits into 64 bits (the arithmetic wraps, as in C), and the new table is as large as those it replaces together | |
| S13 | `object_file.rs` (loose objects), `pack_write.rs` `stage_tmp_packfiles`, `rename_tmp_packfile_idx` | an object or pack appears under its name only when it is complete and synchronized as configured; the index of a pack comes last | K, F | partial | Buffered and stream end token (u32), sync/close before publication, any i32 result. Both pack callers stage before idx; all rev/mtimes subsets, distinct byte tokens, prefix `p.`, unwind 10: exact destinations, `p.idx` last. `place_object` on `tmp` and `final`, both strategies, EEXIST/EIO and collision outcomes, unwind 9: only link/rename from temporary, never unlink final. | T3, M03 A1; assume completed pack/metadata, correct name binding, sync/close incl. batch barrier, matching collisions, independent bitmap and timestamp effects. |
| S14 | `tempfile.rs` `remove_tempfiles_in_signal` | a signal at any point removes the active temporary files and no others | K, F | partial | Kani `s14_interrupt`: one inherited foreign node, insert two local nodes, delete the second and reuse it with a directory, then delete or rename (close and rename may fail). One fatal interruption at shared steps, descriptor only, distinct one-byte names. Exact unlink requests, directory request and live name reads; not syscall success, arbitrary histories, buffered I/O or concurrent mutation. | T3; one mutator, installed handlers, successful allocations, one-slot free pool and system calls stubbed. Registration runs from filename publication to withdrawal. Reserve the old name through withdrawal even after rename/unlink; creation before publication is outside registration. |

### Invariants of data structures

| ID | Production function | Property | Tool | Status | Bounds | Trust |
|----|---------------------|----------|------|--------|--------|-------|
| I01 | `packfile.rs` `PackedGit::use_pack` | the slice starts at the offset asked for and has at least the size of a hash, or the function dies | K | unproved | | T3 |
| I02 | `packfile.rs` `load_idx`, `object_name_at`, `object_offset`; `hash_lookup.rs` `objects_of_fanout`, `bsearch_hash` | for any `.idx` that passed `load_idx`, positions are in bounds; an object is found exactly if it is in the table | K, V | partial | Four-byte hashes. Version 1 (non-signature prefix) through 1048 bytes and version 2 (fixed header) through 1072: at most two objects each. Fanout space checked at the call, arbitrary count or rejection; separately all 256 words, monotonicity and last value. Name bounds for any object, CRC bounds for v2, offset lookup for any index (may return `None`). Search separately in two increasing 20-byte names: any range for first byte 255 at stride 20 or 1 at stride 24, any prefix for 0 at stride 20. O02 supplies the unbounded sorted search core. Whole-table membership requires increasing names and a fanout giving exactly their buckets. `load_idx` establishes neither; unchecked callers can miss names. No proof of `find_pack_entry_one`, which also filters zero offsets. Unwinding limits 10, 22 and 258, asserted | T2 as for O01; error texts omitted |
| I03 | `midx.rs`, `chunk_format.rs`, `commit_graph.rs` readers | TOTAL for any file: chunk offsets, fanout and parent positions are checked before use | K | proved | TOC at offset 8 through 72 bytes: SHA-1 with 0, 1 or 3 chunks and alignment 4; SHA-256 with 1 and alignment 1. Fanout sizes through 1028; contents separately in I02. SHA-1 layouts with arbitrary chunk ranges before the trailer: 68-byte MIDX v1/v2 with pack names up to 5 bytes, pack and offset checked independently; 1160-byte graph with name, fields, generation and filter bounds. Separately `corrected_date` for 34-bit dates, any in-range u32 position and optional overflow chunk, and `extra_edge` at any usize position, all slice lengths. Layer positions for arbitrary counts and positions at least the base count; not termination of layer search. Refusal may end the process. Unwinding limits 5 (fanouts), 6 (graph layout and reads), 8 (MIDX layouts), 14 (TOC), asserted; 258 for I02's shared fanout loop | Layouts abstract TOC and fanout results. For generation and extra edges, arbitrary words after checking the full read range. Error texts omitted |
| I04 | `cache_tree.rs` | the entry counts of a valid cache tree cover exactly the entries of the index below its path | V | unproved | | |
| I05 | `prio_queue.rs`, `prio_queue/heap.rs` | a heap: the smallest element first, and insertion order among equals | V, K | proved | `heap.rs` (adding, removing and replacing the root): any number of elements up to 2^63 - 1; the result is a heap of the same elements, whose root is before all others. With the number of insertion as the second key, equal elements come out in the order in which they were added. The rest of `PrioQueue`, in Kani: three fixed sequences of at most 5 steps with 2 and 3 elements of any value (all out, with and without `peek`, an element added while a removal is put off); unwinding limit 7, asserted. Preconditions: the function of the caller is a total order (elements may be equal) and stays the same while the queue is in use | |
| I06 | `refs.rs` `check_refname_format` | accepts exactly the names described in git-check-ref-format, for names up to the bound | K | proved | all names of 0 to 8 bytes without NUL, all flags; unwinding limits 8 to 11, asserted | |
| I07 | `pack_revindex/sort.rs` `sort_revindex` | the reverse index is the permutation that sorts the objects by offset | V | proved | any number of entries below 2^32. Preconditions: the offsets are not negative and at most `max`. `create_pack_revindex` passes the size of the pack without a check of the offsets, as the C code does: for a damaged `.idx` only that the result is a permutation holds up to the point where the precondition is needed, and nothing is claimed here | `<[T]>::fill` sets all elements (T2) |

### Preconditions of unsafe blocks

Each property covers the uses of `unsafe` that [unsafe.tsv](unsafe.tsv) assigns
to it. That file is written by `compat/verify/unsafe_inventory.py`, which takes
the preconditions from the SAFETY comments; `--check` tells whether it is up to
date.

| ID | Production function | Property | Tool | Status | Bounds | Trust |
|----|---------------------|----------|------|--------|--------|-------|
| U01 | `cache_entry.rs` `CePool`, `CeRef`, `SendEntries` | an entry is in bounds and aligned, a chunk is freed exactly once and after its last handle | K | partial | 64 KiB layout helpers: total name length 0..=i32::MAX, aligned cursor FIRST_ENTRY through FIRST_ENTRY + maximum stride. Concrete 256-byte chunks: short names, two entries, either cloned, all four-owner drop orders; separate rollover, swap and batch merge. Arbitrary-length copies, unbounded lifetimes and thread transfer open. | 64-bit; successful aligned allocation, counted live owners, no leaks or count overflow. |
| U02 | `cache_entry.rs` `UnchangedEntries`, `preload_index.rs`, `parallel_checkout.rs` | entries that threads share are not changed meanwhile | K | partial | Two possibly aliased handles in a 256-byte chunk, either index, arbitrary flags/mode. Checks view selection and final flags/mode after preload_skip. No thread exclusion, transient-write or full worker proof. | Single thread; live borrowed slice. |
| U03 | `alloc.rs` | a handle points to an initialized node of its type, in every order of `alloc_*` and `set_type` | K | partial | All legal three-step orders from empty; separately five allocations of each kind across a four-slot slab, unknowns then typed independently in order. A new node has the ID, no flags and is not parsed; then casts, marks and selected body fields; one ID (SHA-1); not all fields or mixed histories at rollover. | Allocation succeeds; set_type only on unknown nodes, to a concrete type, which the callers see to. |
| U04 | `mmap.rs`, `reftable/system.rs` | a slice has the length of its mapping and does not outlive it | K | partial | `map`, `deref`, `drop` after the size-limit check, any length, descriptor and offset. A nonempty request passes the exact range for private reading. On success the slice has the returned address and length, readable at every index, and drop unmaps exactly that range once. No mapping for length zero. Lifetimes checked by the compiler. `reftable/system.rs` uses this wrapper. Open: thread safety of the two unsafe impls | Size-limit check omitted; `mmap` fails or supplies stable readable memory of the requested length up to 2^47 bytes (T3) |
| U05 | `tempfile.rs`, `sigchain.rs`, `progress.rs` and other signal handlers | handlers use only memory that stays valid and functions that are safe in a signal handler | review, K | partial | `compat/verify/signal_calls.py`: 16 callbacks, reviewed call sites and system interfaces; optional gitcore LLVM call inventory. S14 covers bounded tempfile reads. Findings in clone/worktree recursive cleanup and trace2 including pager: allocation, formatting, locks and possible panic. Terminal `xwrite` EAGAIN retry uses `poll` (review exception; may block indefinitely). Runtime, indirect calls and concurrent lifetimes open. | Native lock-free atomics; stable published storage, serialized terminal saves; see `compat/verify/signal_calls.md`. |
| U06 | `git_zlib.rs`, `archive/archive_zip.rs`, `reftable/system.rs` | pointers and lengths given to zlib describe live buffers, and a stream is ended once in the right mode | K | partial | `git_zlib.rs` (also used by `archive_zip.rs`): one call at a time, correct kind, stable stream address, single release and header lifetime; gzip header set or replaced before deflation with window bits 31. Entry totals below 2^62; for a run, each total plus its corresponding buffer length must stay below 2^62, checked again on exit for the resulting totals. Input up to 2^40, output and checksums up to 5 × 2^29 bytes. `reftable/system.rs`: buffers up to 2^33 bytes; compression and inflation reject lengths at least 2^32, simulated compression bound up to 16 or above 32 bits. CRC passes length modulo 2^32, so at and above 2^32 only that prefix is checked, not full consumption. Unwind limits 4, 18 and 12, asserted. Open: `Send`, sequences outside the totals precondition | zlib stubs (T4), synthetic compression bounds and results, one message or none |
| U07 | `grep/pcre2.rs`, `regex.rs` | pattern, subject and match data are alive and have the lengths given | K | partial | PCRE2: compile patterns up to 2^40 bytes, all wrapper options. On success the last clone releases code, context and tables; each match block is freed once. On compile failure no code or match block remains; a created context and allocated tables remain until the caller terminates the process. Execution uses pattern `x`, subjects up to 2^40 bytes, JIT only with code. Subjects must be what the documentation asks for the compiled pattern. POSIX: compile patterns up to 4 bytes, execute `x` on texts below 2^31 bytes, 1 or 32 groups, any flags, match within text. Both error texts separately: 0–3 arbitrary non-NUL bytes followed by NUL, checking the exact POSIX slice passed to lossy UTF-8 conversion, not the standard-library conversion itself. Unwind limits 6 and 34, asserted. Preconditions: library requirements on inputs and available memory. Open: callers and four unsafe thread impls | Library contracts (T4); match data may be freed after its pattern |
| U08 | system calls with a buffer (`read`, `write`, `getcwd`, `readlink`, ...) | the length given is not more than that of the buffer, and only the part that was filled is read | K, review | partial | `wrapper.rs`: read, pread and write on 0–4 bytes, writev on two slices splitting four bytes, at most one retry, poll with zero or one entry, getentropy on 257 bytes and gethostname on its 256-byte array. Foreign counts and data are symbolic; other callers and consumption beyond the wrappers by review only. | T3 |
| U09 | system calls with a path or string | the string ends in NUL and is alive during the call | K, review | partial | `open_once`, `mkdir`, `unlink`, `rmdir`, `rename`, `link`, `symlink`, `chmod`, `chdir`, `access`, `utime`: first argument 0–4 arbitrary bytes, second path four arbitrary bytes; embedded NUL included. Cache invalidation after successful rmdir omitted. Other sites by review. | T3 |
| U10 | system calls that fill a structure (`stat`, `tm`, `termios`, `sockaddr`, ...) | the pointer is valid for the structure, which is read only after success | K, review | partial | `stat_with` through stat and lstat on four arbitrary path bytes and fstat on any fd; assume zero return fills a native stat, no initialization promised on failure. Other structures by review. | T3 |
| U11 | system calls with plain values (`getpid`, `close`, `umask`, `kill`, ...) | no memory is accessed; a descriptor is closed by its owner only | K, review | partial | `Fd::drop` after one `open_once` on `f` read-only: failure or any nonnegative fd, sole ownership, one close attempt even on close error. Other raw-fd ownership and redirection rely on callers; reviewed, not proved. | T3 |
| U12 | calls that need a single thread (`setenv`, `unsetenv`, `localtime`, `fork`) | no other thread runs, or the called function is reentrant | review | partial | Six sites. Assumes startup and pre-request locale changes, environment changes and daemon fork are serialized before other threads, including foreign ones. No schedule proof. | |
| U13 | `run_command.rs` between `fork` and `exec` | only functions that are safe after `fork` are called, and nothing is allocated | review | partial | `compat/verify/signal_calls.py`: fork return through both exec attempts or error notification and `_exit`. No explicit allocation found. `child_die` via `xwrite`: `poll` on EAGAIN is a review exception; reachability and portability open. macOS gitcore LLVM direct calls checked; panic and OS error machinery remain, not a runtime or Linux proof. | Prepared live argument and environment arrays, shell and command slots, valid masks, raw OS errno and syscall contracts. |
| U14 | `../../githttp/src/curl.rs`, `http.rs`, `expat.rs`, `imap_send.rs` | handles are live, the types of the options match, and callbacks get the pointer they were registered with | review | partial | Source-pinned review including OpenSSL; callback declarations checked against header counterparts. Assumes library contracts, compatible pointer ABI, successful option installation, synchronous callback borrowing and slot retention through cleanup. Assumes OpenSSL input lengths fit C int (not enforced for IMAP literals) and a clean error queue for diagnostics. Handle histories and failure interleavings not proved. | T4 |
| U15 | other blocks: `Send`/`Sync`, lifetimes extended, raw descriptors adopted | the reason given in the comment of the block holds | review | partial | Per-block review in `compat/verify/unsafe_review.tsv`; assumes worker locking, stable object lifetimes, serialized terminal access, native callback and allocator contracts. No concurrency or aliasing proof. | |
| U16 | `unsafe extern` declarations in `daemon.rs`, `exec_cmd.rs`, `utf8.rs`, `fsm_listen_darwin.rs`, `../../githttp/src/curl.rs`, `expat.rs` | names, types and constants match the headers of the library | C, review | partial | `unsafe_headers.py` compares 65 extern functions by arity, scalar ABI class and pointer depth with hand-translated header probes; checks widths, selected record offsets, callbacks, environ and constants, including OpenSSL. LP64 Linux and macOS CI; version-gated curl symbols, opaque pointers, enum ABI and runtime linkage remain assumptions. | T4 |

`review` means that the condition is read and signed off for each block, which
never makes a property more than `partial`.

## Tools and methods to be evaluated for the proofs

Nothing here changes the list of properties, their status or the rules above. The
evaluation starts when phase 1 is complete (stage 1 of [PLAN.md](PLAN.md)). Until
then these are candidates: their present state, versions and licences have to be
checked first.

| Candidate | Possible use here | Priority |
|-----------|-------------------|----------|
| `vstd` (part of Verus) | order of the index and of references, heaps, reachability; perhaps the memory management of U01 and U03 | first |
| `state_machines_macros` (part of Verus) | the transitions of locks, reference updates, reftable stacks and `gc` | high |
| `verus-spec-check` | finds specifications that are too weak: it breaks the code on purpose and looks whether the specification notices. To be compared with our negative controls; perhaps for the Kani harnesses, too | high |
| Vest | binary formats (index, reftable, multi-pack-index) | later: it probably needs its own parsers in place of the production functions, which would end the correspondence with the C source. The fast version at the earliest |
| `verus-tla` | liveness ("some day it goes on") | low: nearly all properties of the list are about safety |
| `verified-memory-allocator` | an example for U01 and U03 | reading only |

The state of vostd, verusfmt and verus-analyzer is not known.

**The gap to close.** For 13 of the 87 properties fault injection is the only
tool: R05, R06, R07, S02, S03, S04, S06, S07, S08, S10, S11, S13 and S14. By the
rules above they can never be more than `partial`. For each of them it is to be
evaluated whether a state machine can prove it. The rule that a model alone never
counts as `proved` stays:

* each transition has to be tied to the production function that makes it, by a
  contract that is checked on this function;
* what `rename(2)`, `fsync(2)`, `open(2)` with `O_EXCL` and the end of a process at
  any step do is written down as an explicit assumption (T3). Fault injection then
  shows on the real systems whether the assumptions hold;
* a negative control breaks the production function, not only the model.

**Division of work.** Kani: limits, damaged input, integer arithmetic,
preconditions of unsafe blocks. Verus with `vstd`: properties without a bound on
number or length. State machines with fault injection: interruption and
concurrency.

## Specifications of the protocols

What locks, replaced files, objects, the tables of reftable and `gc` have to guarantee, as state machines for Verus in `compat/verify/spec`. Each has the
steps of the protocol, invariants that are proved for any number of steps and processes, and controls: changes that break the protocol
and have to fail. `run.py` runs them like the proofs, as M01 to M05.

**A model proves nothing about the code.** These are no properties of the list, and no status there changes by them. They are what the
present functions will be tied to in the [second part](#second-part), and those of the fast version later. Nor are the assumptions shown
for the code of upstream or ori. References in files (S05 to S09, O09) do not have a specification here yet.

All rest on `fs.rs`: a change of a name is seen completely or not at all; what is written is safe after `fsync`; a process can stop
between any two steps, and so can the machine. **A1**: after the machine stopped, the directory is one of the states that it had, in the
order of the changes. Journaling file systems keep to this, POSIX does not promise it, and neither upstream nor ori synchronizes
directories. So nothing here says that a change that was reported is still there after a loss of power.

| Machine | For | What it guarantees | Assumptions and limits |
|---------|-----|--------------------|------------------------|
| M01 `lock.rs` | S01, S02, S03 | one holder at most; the target changes by a commit only, and is complete at every moment; after the machine stopped it has the contents of some commit | with `index` or `reference` in `core.fsync`, neither of which is the default; A2: a process removes the lock file only while it holds it; a lock left behind is removed only when its owner is gone |
| M02 `index.rs` | S04 | the shared index that the index names exists and is complete | A3: `splitIndex.sharedIndexExpire` is longer than one command takes; for the index of the repository, not for others in `GIT_INDEX_FILE`; with `index` in `core.fsync` |
| M03 `objects.rs` | S13 | a name stands for a complete object or pack; an `.idx` has its pack | after the machine stopped for what was synchronized: packs by default, loose objects not |
| M04 `stack.rs` | S10, S11 | `tables.list` names only tables that exist; a reader that opens all of them has the state of one moment; a missing table means that the list has changed | A4: no name of a table is used twice; with `reference` in `core.fsync` |
| M05 `gc.rs` | R06, R07 | every reachable object is in a pack or a loose file at every moment | A5: an object is referred to within `gc.pruneExpire` after it was written or made new, and a `gc` takes less than that; A6: nobody begins to use an object that was unreachable and old when `gc` marked; A7: one program at a time removes objects. Upstream's notes on `git gc` say the same: without this there is a risk |

## Second part

Decided on Dec 28 2026. The fast version ([PLAN.md](PLAN.md), stage 5; its draft is `docs/FAST.md` on the branch `docs/fast-version`) replaces a large part of the code. What it needs as well is proved
first: specifications, reading and writing of formats, and parts without I/O that both can use. The 39 properties below, or the parts of
them named here, are about code that it replaces. **They are proved on the present code too, after the others**: the faithful version is
the reference, so its own guarantees count. Until its proof is there, each keeps its status, `unproved` or `partial`.

| Properties | What comes in the second part | What the fast version does with it |
|------------|-------------------|--------|
| E15 | storing the entry; the reader is shown | the pool of entries in memory is replaced |
| O03, O04, I04 | all | the index in memory is replaced. That it is sorted without duplicates is the precondition of O02, which stays |
| O09, S01 to S11, S13, R06, R07 | the proof on the present functions | locks, transactions, writers and `gc` are replaced. **What they have to guarantee is not**: the state machines above come first. In the second part the present functions are tied to them; until then no status changes, since a model alone proves nothing |
| R01 to R05 | all | walks over objects with flags in memory; history is read in another way |
| S14, U05, U13 | all | the list of temporary files, the signal handlers and the start of programs are written for the present structure |
| I01 | all | windows on packs in memory are replaced |
| U01 to U03 | all | memory of index entries and objects is replaced |
| U04, U06, U07 | blocks outside of the wrappers of `mmap`, zlib and PCRE2 | the wrappers can be shared and belong to the first part; their callers are replaced |
| U08 to U12, U15, U16 | all | conditions of single blocks of the present code. Each block is examined in stage 2 as well |
| U14 | all | libcurl and expat are to be replaced |

Until then these are covered by what phase 1 has: the comparison with upstream, fault injection and fuzzing.

## Changes to the list

No property was added, split or dropped.

* E05, E06: the offset was encoded and decoded within larger functions, and decoded
  in four places. The arithmetic is now in `encode_ofs_delta` and
  `parse_ofs_delta`, which all of them use. Before that, E06 did not hold: some
  offsets of 2^63 and more overflowed.
* E18: said that the lengths 1 to 3 have a special meaning; 0 to 2 have.
* E09, second control: it left out the check for a NUL before the last hash. That
  changes nothing in ori, where the range of the hash is checked again, and the
  proof held. The control breaks the end of the name now.
* O02, O05, O06: the functions moved to files of their own, which Verus can read.
* E18: after an empty line, a harness chose a position within the line, which there is none of, and all that followed counted as shown.
  Found by a cover property before the result was recorded. Since then each harness shows that its end is reached.
* Dec 28 2026: 39 properties, in whole or in part, were postponed because the fast version replaces their code, and taken up again on
  the same day. They come after the others (see [Second part](#second-part)). Their status did not change by this.
* I05, I07, O10, O12, S12: the functions moved to files of their own, which Verus can read. `binsearch` takes an `Fn` now instead of an `FnMut`; no caller needs more.
* E12, E19, E20: reading a line of a commit and of `packed-refs`, and writing a record, are functions of their own now.
* E10, E13, E14, E28: the bytes were made and read within larger functions, and with the formatting of the standard library. The functions that
  are named now have them alone, and all writers of trees share one.
* I02, I03: what looks at the contents of a file is in functions without I/O now, and one function checks the fanout of all three formats. The search
  for a hash is the one of O02.
* O11, O12, O13: the comparison of `Writer::add_record`, reading and searching the records of a block, and merging are in files of their own now, which
  Verus can read (`reftable/key.rs`, `entries.rs`, `merge.rs` and `pq.rs`). The last two are generic over the kind of record and the iterator over a table.
* O12: `binsearch` was only said to return a position before which no answer is true. That the answers at the position and before it were
  asked for is part of its contract now; the search in a block needs it.
* E10, E13, E14, E28, I02, I03: a review found rows that said more than was shown. The harnesses show more now, and the rows say what is left. I02 is
  `partial` again: that every object of the table is found needs a fanout that belongs to the names, which nothing checks when an index is loaded.
* S05: the three dispatch matches are now `RefTransactionState::{check_prepare,abort_backend,prepare_before_commit}` in `refs.rs`.
* S09: `needs_old_oid` and `compare_old_oid` in `refs.rs` are shared by both backends; `read_after_hold` sequences the files read and `prepare_after_locks` runs reftable's initial lock loop before `prepare_locked`, the rest of `do_prepare`.
* O07: sorting and writing the entries is a function of its own in `mktree.rs` and `merge_ort.rs`, without the database. `split_at_slash` of `cache_tree.rs` moved to a file of its own, which Verus can read.
* U04, U06, U07: Kani cannot replace foreign functions of other crates. With `cfg(kani)`, the names `libc`, `libz_sys` and `pcre2_sys` in these files stand for modules of the harnesses, which check what they are given and give any result that the documentation allows. The code is the same otherwise.
* U07: what tries the JIT is a function beside its `OnceLock`, which Kani cannot run.
* E12: with `cfg(kani)`, slabs of objects have 4 nodes in place of 1024.
* The inventory of `unsafe` counts the harnesses of proofs like tests, and does not list them.
* E12, O07, U04, U06, U07: a review found bounds that the first rows did not state, and controls that failed for another reason. Both are mended.
* U01, U02: the size of an entry and of a chunk, whether an entry fits, and which entries `preload_thread` passes over, are functions of their own.
* R03: moved candidate and parent mask selection and the parent loop of `paint_down_to_common` to `commit_reach/paint.rs` (`classify`, `propagate`).
* R01: moved the `get_revision_1` loop and the interesting-parent loop of `process_parents` to `revision/stream.rs` (`get`) and `revision/discover.rs` (`discover`).
* R02: moved the queue drain of `limit_list` to `revision/limit.rs` (`drain`).
* R04: moved the commit loop and final flush of `do_traverse` to `list_objects/traverse.rs` (`traverse`).
* S14: `activate` uses `take_unused` for installation and the free-list pop; `deactivate` uses `recycle` for the push. The registry and signal traversal remain in `tempfile.rs`.
* S06–S08: `refs/files_backend/order.rs` now drives preparation, cleanup and finish through `FilesEffects`; `refs/packed_backend/publish.rs` drives replacement and cleanup through `PackedPublication`.
* R06: loose object decisions moved to `prune_packed/decision.rs` (`prune`, `duplicate`).
* R07: `builtin/repack/order.rs` `publish` orders installation, refresh, retirement and pruning for `cmd_repack`.
* R05: the pending-root calls moved to `reachable/roots.rs` `collect` and `Pending` in `reachable.rs`.
* O08, O09, E20: the search, the starts of records and the comparisons of `packed-refs`, and the merge with the updates, moved to files of their own, which Verus
  can read. The merge calls what depends on the repository through the trait `Merge`, whose contracts are shown with Kani for the bounds named.
* E11: the lines that each commit has are written by a function of their own, without the formatting of the standard library.
* E29, E30: making the index of a delta, encoding it and applying it moved to files of their own, which Verus can read. `patch_delta` and
  `diff_delta` report the errors.
* E11, E19, E20, E29, O08, O09: a review found rows that said more than was shown. Some proofs show more now, and the rows say what is left. E20 is `partial` again: the iterator is not shown from any state.
* S03, S04: `with_index_lock`, `seal_index`, `finish_index`, `finish_shared`, `with_shared_temp` and `publish_split` take the order of effects from `write_locked`, `do_write_index`, `do_write_locked_index`, `write_shared_index` and `write_locked_1`.
* S13: `publish_loose` in `odb/source_loose.rs` orders both writers' tails; `place_object` contains `finalize_object_file`'s link/rename loop. `pack_destination` joins prefix and extension; `stage_names` and `publish_pack` order pack renames and both callers' staging and index publication.
* S10, S11: `record_table` and `commit_tables` handle pending additions. `write_list`/`publish_list` are common to addition and compaction, `replacement_names` splices the range, `publish_compaction` orders the table and list in `compact_range_1`, and `load_snapshot`/`open_snapshot` take the reuse, open, merge and retirement loops of `reload_once`.
* U08 to U12, U14 to U16: `compat/verify/unsafe_review.tsv` has a line for each of these blocks: what it needs, why that holds, and how it could go. A script compares it with
  the source. Three things were mended: a buffer that libcurl lends is initialized before Rust gets a reference to it, the lock for reading objects is initialized once,
  and `git maintenance start` with `crontab` stops if the present entries cannot be read, in place of writing a table without them.
