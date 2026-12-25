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
* Every proof has a negative control: the same harness is run on a deliberately
  broken copy of the function and must fail with the expected message.

Tools: K = Kani (bit-precise, bounded), V = Verus (unbounded, deductive), M =
Miri (undefined behaviour in the executions of a test), F = fault injection
(the process is stopped, or a system call fails, at every step in turn, and the
repository is then examined).

## Tools

`compat/verify/run.py` runs the proofs, each followed by its negative controls.
Everything is installed below `$ORI_WORK/tools`, and nothing outside of it is
used or changed, except for the `rustup` command itself.

| Tool | Version | Compiler | File of the release | SHA-256 |
|------|---------|----------|---------------------|---------|
| Kani | 0.69.0 (CBMC 6.11.0) | 1.102.0-beta.1 (`beta-2026-12-22`) | `kani-0.69.0-aarch64-apple-darwin.tar.gz` | `88de8afd40f652852bf5062621d5f0d71a9f2bac3fc70e40a2372ac96ad3eaeb` |
| `cargo kani` | 0.69.0 | the same | `kani-verifier` on crates.io | `29fd63cf2359e36fcc7ec9fa0c9ff882feb07b8e2b51464df678ff4533fcef1c` |
| Verus | 0.2026.12.20.7c69201 (Z3 4.16.0) | 1.100.1 | `verus-0.2026.12.20.7c69201-arm64-macos.zip` | `2b4d17369c8e8e19d20455cda8ac057685c0f0735483ea964f99f4c7ba56627c` |

The releases are those of `model-checking/kani` and `verus-lang/verus` on
GitHub. After the checksums were compared:

```sh
cd "$ORI_WORK/tools"
export RUSTUP_HOME=$PWD/rustup CARGO_HOME=$PWD/cargo KANI_HOME=$PWD/kani-home
mkdir -p kani-home verus
tar xzf kani-0.69.0-*.tar.gz -C kani-home
unzip -q verus-*.zip -d verus
rustup toolchain install --no-self-update --profile minimal \
    -c rust-src,rustc-dev,llvm-tools beta-2026-12-22
rustup toolchain install --no-self-update --profile minimal 1.100.1
cargo +beta-2026-12-22 install --locked --version =0.69.0 kani-verifier
ln -s "$RUSTUP_HOME"/toolchains/beta-2026-12-22-* kani-home/kani-0.69.0/toolchain
```

Kani compiles the whole of `gitcore` with `cfg(kani)`; the harnesses are in
`crates/gitcore/src/proofs.rs`. The functions that report an error or die are
replaced there: the first by one that returns -1 as documented, the second by a
panic, so that reaching it fails the proof. Kani turns off the checks of CBMC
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
| E09 | `tree_walk.rs` `TreeDesc::decode`, `object.rs` `parse_mode` | TOTAL for any buffer | K | unproved | | |
| E10 | `builtin/mktree.rs` `write_tree`, `cache_tree.rs` (tree writer), `merge_ort.rs` `write_tree` with `tree_walk.rs` `TreeDesc` | RT of a list of entries | K | unproved | | |
| E11 | `commit.rs` `commit_tree_extended` (header), `CommitRef::parse_buffer` | RT of tree, parents and committer date | K | unproved | | |
| E12 | `commit.rs` `CommitRef::parse_buffer`, `parse_commit_date` | TOTAL for any buffer | K | unproved | | |
| E13 | `read_cache/disk.rs` `ce_write_entry`, `create_from_disk`, versions 2 and 3 | RT of an entry with padding, extended flags and names above 4095 bytes | K | unproved | | |
| E14 | the same, version 4 | RT of a sequence of entries with compressed names | K, V | unproved | | |
| E15 | `read_cache/disk.rs` `create_from_disk` | TOTAL for any map, version and position | K | unproved | | |
| E16 | `read_cache/disk.rs` `read_eoie_extension`, `read_ieot_extension`, `load_index_extensions` | TOTAL for any map | K | unproved | | |
| E17 | `pkt_line.rs` `packet_header`, `packet_length` | RT for sizes up to 65535; `packet_length` accepts exactly four hex digits | K | proved | all sizes, all inputs of 4 bytes; unwinding limit 6, asserted | |
| E18 | `pkt_line.rs` `packet_read_with_status` | TOTAL for any source buffer; lengths 0 to 2 have their special meaning, 3 and lengths above the buffer are refused | K | unproved | | |
| E19 | `refs/packed_backend.rs` `merge_updates`, `next_record` | RT of a list of references with peeled values | K | unproved | | |
| E20 | `refs/packed_backend.rs` `next_record`, `find_start_of_record`, `find_end_of_record` | TOTAL for any snapshot that ends in a newline | K | unproved | | |
| E21 | `reftable/record.rs` `encode_key`, `decode_key`, `decode_keylen` | RT for all previous keys, keys and value types | K, V | unproved | | |
| E22 | `reftable/record.rs` `encode` and `decode` of `RefRecord`, `LogRecord`, `ObjRecord`, `IndexRecord` | RT of each kind of record, both hash sizes | K | unproved | | |
| E23 | `reftable/record.rs`, `reftable/block.rs` readers | TOTAL for any block | K | unproved | | |
| E24 | `ewah/ewah_io.rs` `serialize_to`, `read_mmap` | RT of the words, the bit size and the position of the last run length word, below 2^32 bits and words | K | unproved | | |
| E25 | `ewah/ewah_bitmap.rs` `add`, `add_empty_words`, `add_dirty_words`, `set`, `iter` | the iterator returns the words that were added | K, V | unproved | | |
| E26 | `ewah/ewah_bitmap.rs` `iter`, `each_bit`, `checked_len` | TOTAL for a bitmap read from any file: no access out of bounds | K | unproved | | |
| E27 | `hex.rs` `to_hex`, `get_oid_hex` | RT for both hash sizes; anything else than hex digits is refused | K | unproved | | |
| E28 | `object_file.rs` `format_object_header`, `parse_loose_header` | RT for the four types and all sizes; TOTAL | K | unproved | | |
| E29 | `diff_delta.rs` `diff_delta`, `patch_delta.rs` `patch_delta` | RT: applying the delta to the source gives the target | K, V | unproved | | |
| E30 | `patch_delta.rs` `patch_delta` | TOTAL for any source and delta; the result has the announced size | K | unproved | | |

### Order and uniqueness

| ID | Production function | Property | Tool | Status | Bounds | Trust |
|----|---------------------|----------|------|--------|--------|-------|
| O01 | `read_cache.rs` `cmp_cache_name_compare`, and the comparison in `IndexState::name_stage_pos` | both are the lexicographic order of (name, stage): total, antisymmetric and transitive, and equal only for equal name and stage | V | proved | names of any length, all stages | `<[u8] as Ord>::cmp` is lexicographic (T2) |
| O02 | `read_cache/order.rs` `name_stage_search`, used by `IndexState::name_stage_pos` | in a sorted index, `Ok` is the entry asked for, and `Err` the only position that keeps the index sorted | V | proved | any number of entries, names of any length. Precondition: the index is sorted | T2 as for O01 |
| O03 | `read_cache.rs` `IndexState::add_entry` | without `ADD_CACHE_JUST_APPEND` a strictly sorted index stays strictly sorted, and no name has both stage 0 and a higher stage | V, K | unproved | | |
| O04 | `read_cache.rs` `remove_entry_at`, `remove_marked_entries`, `rename_entry_at`, `sort_entries` | the index is strictly sorted afterwards | V, K | unproved | | |
| O05 | `tree/order.rs` `base_name_compare` | a total order on the names of a tree (without NUL and slash), in which a directory sorts as if its name ended in a slash | V | proved | names of any length, all modes | T2 as for O01 |
| O06 | `tree/order.rs` `df_name_compare` | equal for a file and a directory of the same name; otherwise the same as `base_name_compare` | V | proved | names of any length, all modes | T2 as for O01 |
| O07 | tree writers of E10 | the entries of a written tree are strictly sorted by `base_name_compare` | V | unproved | | |
| O08 | `refs/packed_backend.rs` `cmp_packed_refname`, `Snapshot::find_location` | a total order; the search finds a record exactly if there is one | V, K | unproved | | |
| O09 | `refs/packed_backend.rs` `merge_updates` | the file written is strictly sorted, each name occurs once, and names without an update keep their value | V | unproved | | |
| O10 | `reftable/record.rs` `LogRecord::key`, `compare_key`, `RefRecord::key` | the order of the keys is the one of (name, update index descending) | V | unproved | | |
| O11 | `reftable/writer.rs` `Writer::add_record` | refuses a key that is not greater than the last one; the keys of a table are strictly increasing | V, K | unproved | | |
| O12 | `reftable/block.rs` `Block` seek, `reftable/basics.rs` `binsearch` | the search finds the first record with a key not less than the one asked for | V, K | unproved | | |
| O13 | `reftable/merged.rs`, `reftable/pq.rs` | the merged iterator returns each key once, in order, from the newest table that has it | V | unproved | | |

### Reachability

| ID | Production function | Property | Tool | Status | Bounds | Trust |
|----|---------------------|----------|------|--------|--------|-------|
| R01 | `revision/walk.rs` `get_revision_1`, `process_parents` | without limits, exactly the commits reachable from the tips are returned, each once | V | unproved | | T5 |
| R02 | `revision/walk.rs` `limit_list` | with negative tips, no commit that is reachable from a positive tip only is dropped | V | unproved | | T5 |
| R03 | `commit_reach.rs` `paint_down_to_common` | the commits marked are exactly the common ancestors, stale ones marked as such | V | unproved | | T5 |
| R04 | `list_objects.rs` `traverse_commit_list` | every tree and blob of a returned commit is shown, unless it is marked uninteresting | V | unproved | | T5 |
| R05 | `reachable.rs` `mark_reachable_objects` | the roots include all references, reflogs, HEADs of all worktrees, the indexes and the files of a running rebase | F | unproved | | T5 |
| R06 | `builtin/prune.rs` `prune_object`, `prune_packed.rs` `prune_packed_objects` | an object is deleted only if it is unreachable and older than the limit, or is also in a pack that exists | F | unproved | | T3, T5 |
| R07 | `repack.rs`, `builtin/repack.rs`, `builtin/gc.rs` | at every moment, each reachable object is in a complete pack or a loose file; old packs go only after the new ones are in place | F | unproved | | T3, T5 |

### Changes of state

| ID | Production function | Property | Tool | Status | Bounds | Trust |
|----|---------------------|----------|------|--------|--------|-------|
| S01 | `lockfile.rs` `LockFile::hold`, `commit`, `rollback`, `close`, `reopen`; `tempfile.rs` | the states are unlocked, open, closed; the target is changed by `commit` only, and nothing is left behind by `rollback` | K, F | unproved | | T3 |
| S02 | `lockfile.rs` `LockFile::hold` | of several processes at most one holds the lock | F | unproved | | T3 |
| S03 | `read_cache/disk.rs` `write_locked` | the index is the old one or the complete new one after an interruption at any step, and a lock file is all that can remain | F | unproved | | T3 |
| S04 | `read_cache/disk.rs` `write_split_index`, `write_shared_index` | as S03; an index never names a shared index that does not exist | F | unproved | | T3 |
| S05 | `refs.rs` `RefTransaction` (prepare, commit, abort) | only the transitions open to prepared to closed, and open to closed, are possible; others are a `BUG` | K, V | unproved | | |
| S06 | `refs/files_backend.rs` `do_prepare`, `do_finish`, `transaction_cleanup` | if prepare fails, no reference has changed and no lock remains | F | unproved | | T3 |
| S07 | the same | after an interruption each reference has its old or its new value, and never a broken one | F | unproved | | T3 |
| S08 | `refs/packed_backend.rs` transaction | `packed-refs` is the old or the new file after an interruption; a deleted reference does not reappear with its packed value | F | unproved | | T3 |
| S09 | `refs/files_backend.rs` `check_old_oid`, `refs/reftable_backend.rs` `prepare_single_update` | an update with an old value succeeds only if the reference has this value while it is locked | K, F | unproved | | |
| S10 | `reftable/stack.rs` `Addition::commit`, `compact_range` | `tables.list` names only tables that exist and are complete, after an interruption at any step | F | unproved | | T3 |
| S11 | `reftable/stack.rs` `reload_once` | a reader sees the list before or after a change, and none of the states between | F | unproved | | T3 |
| S12 | `reftable/stack.rs` `suggest_compaction_segment` | the segment lies in the list, and the sizes form a geometric sequence after it was compacted | K, V | unproved | | |
| S13 | `object_file.rs` (loose objects), `pack_write.rs` `stage_tmp_packfiles`, `rename_tmp_packfile_idx` | an object or pack appears under its name only when it is complete and synchronized as configured; the index of a pack comes last | F | unproved | | T3 |
| S14 | `tempfile.rs` `remove_tempfiles_in_signal` | a signal at any point removes the active temporary files and no others | F | unproved | | T3 |

### Invariants of data structures

| ID | Production function | Property | Tool | Status | Bounds | Trust |
|----|---------------------|----------|------|--------|--------|-------|
| I01 | `packfile.rs` `PackedGit::use_pack` | the slice starts at the offset asked for and has at least the size of a hash, or the function dies | K | unproved | | T3 |
| I02 | `packfile.rs` `nth_packed_object_offset`, `find_pack_entry_one`, `hash_lookup.rs` | for any `.idx` that passed `load_idx`, positions are in bounds; an object is found exactly if it is in the table | K, V | unproved | | |
| I03 | `midx.rs`, `chunk_format.rs`, `commit_graph.rs` readers | TOTAL for any file: chunk offsets, fanout and parent positions are checked before use | K | unproved | | |
| I04 | `cache_tree.rs` | the entry counts of a valid cache tree cover exactly the entries of the index below its path | V | unproved | | |
| I05 | `prio_queue.rs` | a heap: the smallest element first, and insertion order among equals | V, K | unproved | | |
| I06 | `refs.rs` `check_refname_format` | accepts exactly the names described in git-check-ref-format, for names up to the bound | K | unproved | | |
| I07 | `pack_revindex.rs` | the reverse index is the permutation that sorts the objects by offset | V, K | unproved | | |

### Preconditions of unsafe blocks

Each property covers the uses of `unsafe` that [unsafe.tsv](unsafe.tsv) assigns
to it. That file is written by `compat/verify/unsafe_inventory.py`, which takes
the preconditions from the SAFETY comments; `--check` tells whether it is up to
date.

| ID | Production function | Property | Tool | Status | Bounds | Trust |
|----|---------------------|----------|------|--------|--------|-------|
| U01 | `cache_entry.rs` `CePool`, `CeRef`, `SendEntries` | an entry is in bounds and aligned, a chunk is freed exactly once and after its last handle | K, M | unproved | | |
| U02 | `cache_entry.rs` `UnchangedEntries`, `preload_index.rs`, `parallel_checkout.rs` | entries that threads share are not changed meanwhile | M | unproved | | |
| U03 | `alloc.rs` | a handle points to an initialized node of its type, in every order of `alloc_*` and `set_type` | K, M | unproved | | |
| U04 | `mmap.rs`, `reftable/system.rs` | a slice has the length of its mapping and does not outlive it | K | unproved | | T3 |
| U05 | `tempfile.rs`, `sigchain.rs`, `progress.rs` and other signal handlers | handlers use only memory that stays valid and functions that are safe in a signal handler | M, F | unproved | | |
| U06 | `git_zlib.rs`, `archive/archive_zip.rs` and other uses of zlib | pointers and lengths given to zlib describe live buffers, and a stream is ended once in the right mode | K | unproved | | T4 |
| U07 | `grep/pcre2.rs`, `regex.rs` | pattern, subject and match data are alive and have the lengths given | K | unproved | | T4 |
| U08 | system calls with a buffer (`read`, `write`, `getcwd`, `readlink`, ...) | the length given is not more than that of the buffer, and only the part that was filled is read | K | unproved | | T3 |
| U09 | system calls with a path or string | the string ends in NUL and is alive during the call | K | unproved | | T3 |
| U10 | system calls that fill a structure (`stat`, `tm`, `termios`, `sockaddr`, ...) | the pointer is valid for the structure, which is read only after success | K | unproved | | T3 |
| U11 | system calls with plain values (`getpid`, `close`, `umask`, `kill`, ...) | no memory is accessed; a descriptor is closed by its owner only | review | unproved | | T3 |
| U12 | calls that need a single thread (`setenv`, `unsetenv`, `localtime`, `fork`) | no other thread runs, or the called function is reentrant | review | unproved | | |
| U13 | `run_command.rs` between `fork` and `exec` | only functions that are safe after `fork` are called, and nothing is allocated | review, F | unproved | | |
| U14 | `../../githttp/src/curl.rs`, `http.rs`, `expat.rs`, `imap_send.rs` | handles are live, the types of the options match, and callbacks get the pointer they were registered with | K | unproved | | T4 |
| U15 | other blocks: `Send`/`Sync`, lifetimes extended, raw descriptors adopted | the reason given in the comment of the block holds | K, M, review | unproved | | |
| U16 | `unsafe extern` declarations in `daemon.rs`, `exec_cmd.rs`, `utf8.rs`, `fsm_listen_darwin.rs`, `../../githttp/src/curl.rs`, `expat.rs` | names, types and constants match the headers of the library | review | unproved | | T4 |

`review` means that the condition is read and signed off for each block, which
never makes a property more than `partial`.

## Order of the work

Decided on Dec 25 2026. ori will be provided in two versions:

- **Faithful version:** the structure and the processing of Git 2.98.0 in C, moved
  to Rust as they are. This is the present code. It is finished when `unsafe` is
  reduced as far as possible and the proofs are done.
- **Fast version:** split off from the finished faithful version. Seen from outside
  it behaves like upstream, but algorithms and design may change, for performance
  and for proofs. It is not started before the faithful version is finished.

Phase 1 (full compatibility) stays as it is. After it:

1. **Reduce `unsafe` in the faithful version**, by the rules below.
2. **Prove** the properties in this file, on the code that results.
3. **Check compatibility again:** the whole final check of phase 1, from the start,
   with one build of the resulting commit. The faithful version is then finished.
4. **Split off the fast version.** Work on performance and large changes of the
   design are done there only.

In steps 1 to 3 each function keeps its counterpart in C
([porting-map.tsv](porting-map.tsv)).

### Does this block have to be unsafe?

This is asked for every entry of [unsafe.tsv](unsafe.tsv), including those that
look obvious. A block is removed unless a reason to keep it is shown; that C does
the same, or that the present comment is correct, is no reason. In this order:

1. Can safe Rust or the standard library do it with the same result (`IsTerminal`
   for `isatty`, `try_clone` for `dup`, `parent_id` for `getppid`)?
2. Can other types or ownership do it, with the C function still recognisable
   (indexes instead of pointers, `Arc`, `Mutex`, `OnceLock`, scoped threads)?
3. Can one small safe function hold it for all its callers?
4. Can a maintained general crate do it? This moves the `unsafe` and does not
   remove it, so it is counted separately, with the crate as a trust boundary.

What is kept gets a recorded reason: which of the four were tried, and why each
fails (behaviour, order of system calls, signal safety, or a measured cost that is
not acceptable). "Faster" without a measurement is no reason. Code outside of the
files that need it is then compiled with `unsafe_code` denied, so that no new block
comes in unnoticed.

The number of blocks alone is no goal: no check gets weaker, and behaviour, order of
system calls and errors stay as they are.

## Tools and methods to be evaluated for the proofs

Nothing here changes the list of properties, their status or the rules above. The
evaluation starts when phase 1 is complete and `unsafe` has been reduced (see
"Order of the work"). Until then these are candidates: their present state,
versions and licences have to be checked first.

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

## Changes to the list

No property was added, split or dropped.

* E05, E06: the offset was encoded and decoded within larger functions, and decoded
  in four places. The arithmetic is now in `encode_ofs_delta` and
  `parse_ofs_delta`, which all of them use. Before that, E06 did not hold: some
  offsets of 2^63 and more overflowed.
* E18: said that the lengths 1 to 3 have a special meaning; 0 to 2 have.
* O02, O05, O06: the functions moved to files of their own, which Verus can read.
