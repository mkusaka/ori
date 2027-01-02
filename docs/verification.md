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
| | | | `kani-0.69.0-x86_64-unknown-linux-gnu.tar.gz` | `1e1085ea784c153027bc0160b37fc530efbebad31751158f2a8063684de23e35` |
| `cargo kani` | 0.69.0 | the same | `kani-verifier` on crates.io | `29fd63cf2359e36fcc7ec9fa0c9ff882feb07b8e2b51464df678ff4533fcef1c` |
| Verus | 0.2026.12.27.fb52791 (Z3 4.16.0) | 1.100.1 | `verus-0.2026.12.27.fb52791-arm64-macos.zip` | `9aa31006c93e010339b03eabcee58125ea1e92fdf31816a2d50788462eb720cd` |
| | | | `verus-0.2026.12.27.fb52791-arm64-linux.zip` | `ddbe77ddad5d4b790c0cad567b45a1445baab3bc12335178791467f7e223f7a2` |
| | | | `verus-0.2026.12.27.fb52791-x86-linux.zip` | `5ba9497f2f90cf652b3aced4b5cb259cac6345b69f47c4c704c6a8702e78ac75` |
| verus-tla | 0.1.1 | pinned Verus above | `verus_temporal_logic-0.1.1.crate` | `3d6d7fb2a33a24f405117e94fdf1e6297df160e25374a1e941baa58c253b07be` |
| Loom | 0.7.2 | 1.100.1 | verification-only Cargo package | checksums in `compat/verify/loom/Cargo.lock` |

The releases are those of `model-checking/kani` and `verus-lang/verus` on
GitHub. The script compares the checksums before it unpacks anything.
For Miri, `tools.sh --miri` installs the `miri` and `rust-src` components from
`nightly-2026-12-27` (Rust `1.103.0-nightly`, `087137af9`); rustup checks the
component digests from the dated distribution manifest. Only shares containing
Miri items install this nightly.
`compat/verify/tools.sh --check-releases` checks for newer stable releases without
installing them. The workflow runs this advisory check even on a tool cache hit.

### Where the proofs run

In GitHub Actions (`.github/workflows/proofs.yml`), Linux jobs use `FORI_LINUX_ARM`
when set, otherwise `ubuntu-24.04-arm`. Each run schedules at most eight shares at a
time without reducing the number of shares. The tools cache is keyed by
architecture and the contents of `tools.sh`. The weekly schedule runs all items; a manual run
runs all of them or those named. The workflow's path filters decide which main pushes qualify.
Main pushes share a queue without cancelling the running job. A newer pending push can replace
an earlier pending push, so the workflow leaves `BEFORE` empty and checks the full inventory
on each surviving push. Check the actual head SHA: arrival order need not match commit order.
Manual and scheduled runs have independent queues.

For a local comparison, `BEFORE=<commit> sh compat/verify/ci.sh list` selects new or changed
proof rows and items whose recorded inputs in `compat/verify/costs.tsv` changed. For Verus the runner also reads
each current harness's direct `#[path]` and sibling modules, so adding a module does not require
refreshing the timing table. Keep those imports at the root: the runner selects the harness on
every comparison if it finds nested file imports or an unsupported include. Workspace Kani
builds `gitcore`; `kani-file` checks direct fori imports in its own temporary tree
and uses the same import discovery as Verus. Miri selects on any fori change,
builds only the named library tests and reports `tested`, not `proved`.

For Kani, CBMC reports locations of checks, not a complete list of called functions.
For example, E30 can report the check in `patch_delta.rs` without naming the
implementation in `patch_delta/apply.rs`. Changing the implementation must run
both the original harness and the two controls, not just the broken copies.

The planner combines the recorded locations for a harness and its controls, the
crate root, its mutation targets and the targets of functions it declares in
`proofs.py`. A function label can point to several files; all count. Even when
selecting one ID, one harness or `--no-controls`, the planner uses the full table
for those dependencies. A table edit that changes the set also selects the user.
Without a nonempty file list for the original, Kani runs unless changes are confined
to `crates/fori`, Verus Rust sources under `compat/verify`, the proof table and this
document. Changed rows and known inputs still run. These sources of evidence can
miss undeclared calls, types and constants. Run everything for each candidate.

Each proof and each control has its own result. The planner divides them among machines
by the recorded times. IDs verified by the same unmodified Verus root stay on one machine;
the planner charges the largest recorded time in the group, not their sum. Shares without workspace Kani
skip the system libraries needed by its Cargo build scripts. The last job checks that each item
has exactly one result. Workspace Kani runs one harness at a time with limits of 14.5 GB and one hour.
Standalone Kani also runs sequentially with the time cap; it does not sample per-harness memory.

Kani controls can share a compilation only if they have distinct harnesses and
neither changes a function or file the other is known to use. The check works in
both directions, including when a share contains only controls. For example,
changing how `ObjRecord::decode` copies the hash prefix for O12 can independently
break the E22 object round trip's record comparison. Both mutations are in
`reftable/record.rs`; run them in separate copies even though they target different
functions. Unrelated files can still share a build. This is isolation against known
dependencies, not a guarantee that every transitive call has been identified.

Verus checks an entire root in one invocation. Within one runner process, a successful proof
can serve another ID with the same root and byte-for-byte identical source inputs. A hit
copies the log, reports zero additional verifier seconds and identifies the earlier log in
the job output. There is no reuse of verdicts across runs. Incomplete input lists, failures
and negative controls never use this cache. Each Verus control gets a fresh directory with
just the root and its imports, or the whole source tree if imports could not be enumerated.
It must exit with a verification failure and the expected diagnostic. A timeout or crash
is not a refutation even if the log already contains that diagnostic.

A Verus result needs exactly one summary line. A proof needs exit zero, at least one
verified query and no errors. A control needs exit one, a positive error count and
at least one diagnostic matching its registered expression. **Every** error must
be a recognized proof failure. One failed query can emit several diagnostics, so
their count need not equal the summary count. A failed postcondition alongside a
solver resource limit is inconclusive, not a successful control. The share fails
and records both messages. Only clean proofs can enter the reuse cache.

`run.py` lists the accepted diagnostics for the pinned verifier. A new error form
requires checking the log before adding it. A compiler error, panic or unknown
error is not evidence that the mutation broke its contract.

`count.py --total` checks the current plan and result format, not just the `ok`
prefix. It checks Verus control messages again against the current proof table,
including results uploaded by an older runner. Kani diagnostic matching stays in
the share because a CBMC message can contain the separator used in the summary.
Duplicate requests, missing, repeated or unplanned results and malformed rows fail
the total. A cancelled run with missing shares is incomplete, not a counterexample.
Use the matching checkout to total an older inventory. `--compare` and `--costs`
are historical reporting tools, not substitutes for the total gate.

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
  A structure of which the functions that are shown only pass the address on can be memory without defined contents (`never_read` in
  `crates/gitcore/src/proofs.rs`). Kani lets such a reference exist, and gives any value to what is read there.
* **T2** The standard library behaves as documented. Kani does run its code;
  Verus uses a specification of it.
* **T3** The kernel and the file system: `rename(2)` replaces atomically,
  `open(2)` with `O_CREAT|O_EXCL` creates at most once, `fsync(2)` makes the
  data durable, and a mapped file is not changed by others.
* **T4** Foreign code: zlib, PCRE2, libcurl, expat, libc.
* **T5** SHA-1 and SHA-256 have no collisions. The hash crates are correct.
* **T6** 64-bit targets. `usize` has 64 bits everywhere.

## fori production checks

These checks are separate from the fixed `gitcore` list below. The result that counts
is the Linux run of `compat/verify/run.py` with the indicated ID and its controls.
The full Linux Proofs run `52602841709` at `766b2f8e` passed all 328 proofs and 413
controls (aggregate job `162796281542`). That revision predates the fori checks;
it confirms the upgraded toolchain on the previous suite only.

### F01 — cruft traversal roots

`compat/verify/fori_cruft.rs` imports `commands/src/repack/cruft/selection.rs` from
`crates/fori`. Verus checks `root` for any ID, `u32` modification time and `u64` cutoff.
A live object is not queued. Otherwise a time strictly above the cutoff selects the
original ID. At or below the cutoff the selection agrees with the tip callback's
postcondition. This requires that the callback can be called in that case and that its
contract describes membership. The harness also proves the full decision table for an
arbitrary fixed membership answer by calling `root`. The controls admit equality,
ignore tips or queue live IDs.

`Ages::remember_loose` passes false for both live and tip. `Ages::collect_inner`
uses the live set and, for standalone packing, the tip set. These callers are inspected,
not verified. The proof does not cover the zero-cutoff bypass, recorded times, traversal
of older dependencies, pack installation or deletion. Linux confirmation is pending.

### F02 — loose duplicate and pack eligibility

`compat/verify/fori_prune.rs` imports the production functions and `Verification` enum
from `crates/fori/commands/src/prune_packed/decision.rs`. Verus checks these decisions:

* `old` compares signed modification seconds with an unsigned cutoff as mathematical
  integers, including pre-epoch times and equality. `candidate` accepts an old copy or
  the live callback's answer for a younger copy.
* `Verification::verified` accepts only `Full` or `RepackOutput`, and only if the
  unchanged callback agrees. In particular a source scan cannot certify a replacement.
* `Verification::source` accepts `Full` or `RepackSource`. It also accepts `Prepared`
  if the catalog check succeeds. This is a source permission, not a replacement check.

Callbacks must be callable on the indicated branches. The harness supplies arbitrary
fixed answers and proves the combined candidate and replacement condition, and the
separate source table. Eight controls change signedness handling, cutoff equality,
mark handling, source versus replacement permissions, or required rechecks.

In `prune_packed.rs`, `duplicates_with` skips marking when all candidates are old and
clears the live set on walk failure. `Pack::verified_unchanged` supplies the pack and
index identity check; `Pack::source_unchanged` still requires identity after source
permission. These callers are inspected, not verified. The proof assumes correct
marks, timestamps, verification states and callback answers. It does not establish
object membership, receipt validity, other file guards or atomicity between the last
check and unlink. Linux confirmation is pending.

### F03 — geometric selection and retirement checks

`compat/verify/fori_retirement.rs` imports the functions in
`crates/fori/commands/src/repack/retirement.rs`. Verus checks the decisions used
by `commands/src/repack.rs` and `multi_pack_index.rs`:

* `geometry` classifies a pack by inventory slot before sorting. `borrowed` starts
  at the local count; `protected` covers borrowed and marked packs. After sorting,
  `geometric` selects ranks strictly below the cut for copying. Only selected local,
  unmarked packs with retirement enabled qualify for removal. The harness composes
  these functions for arbitrary inventory positions, ranks and cutoffs.
* `sidecar`, used by the multi-pack-index sidecar cleanup, never removes the active
  layer's file or a marked pack's, and abandons the cleanup as soon as another index
  or a chain appears.
* For `Repacked` and `Retained`, `ReplacementProof::current` uses `replacement` for
  each pack. A matching source path always fails. A different path requires a
  successful verification callback.
* After index removal, `Old::retire` calls `unpublished` before removing the pack
  and again for each applicable sidecar. It requires a current replacement and
  successful absence checks for the index and bitmap, in that order. A refusal
  stops the checks; a queried error propagates rather than becoming a refusal.

The callback contracts assume calls are valid when reached. The harness supplies
arbitrary fixed answers, including errors with copyable payloads; the production
function is generic over the error type. Controls change the ownership and prefix
boundaries, drop individual guards, allow self-replacement or swallow an error.
Rust tests also check that skipped callbacks are not invoked.

The callers and filesystem are not verified. The proof assumes correct inventory,
marker and verification results, and that sorting preserves each protection flag.
It does not prove the cut calculation, replacement coverage, path identity beyond
the supplied comparison, or exclusion of a concurrent writer between a check and
unlink. Linux confirmation is pending.

### F04 — worktree registration ownership and lock override

`compat/verify/fori_worktree.rs` imports the production decisions from
`crates/fori/commands/src/effects/registration/ownership.rs`. Verus checks:

* `same` rejects either metadata error, even two errors. With two successful reads
  it compares both parts of the identity returned by the supplied projection.
  `registration::unchanged` supplies the path's symlink metadata, the open file's
  metadata and the `(device, inode)` projection.
* `pending` requires the registration, root, lock and gitfile checks to agree that
  the pins are current. It can call each check only after its predecessors succeed.
  `Pending::owned` treats an optional pin not yet acquired as satisfied. This check
  guards checkout publication, finishing the registration and cleanup on drop.
* `blocked` preserves the lock probe's answer or error below two force flags. At
  two or more flags it returns `Ok(false)` without requiring a probe. The same
  rule is used when checking a stale destination, moving or removing a worktree,
  and rechecking the registration under the gitdir lock.

The harness composes the identity and override checks for arbitrary identity pairs,
force counts and lock results with copyable errors. Even double force cannot make a
changed directory pass that conjunction. A second check supplies all combinations
of pin answers. The callbacks must satisfy their contracts when reached. Eleven
controls drop identity or pin checks, accept failed metadata, probe a pin eagerly,
change the override threshold or swallow a lock error.

These proofs cover the decisions, not the callers, filesystem or lock protocol.
They assume accurate metadata, pin selection and force counting. Equal device and
inode do not imply unchanged contents. A path could change after the final check.
Linux confirmation is pending.

### F05 — lock cleanup and metadata retries

`compat/verify/fori_lock.rs` imports the production functions from
`crates/fori/core/src/files/ownership.rs`. Verus checks three decisions:

* `inspect` returns the first successful observation unchanged. A failure reaches
  the retry callback only if the error classifier accepts it. The callback can
  run at most once per invocation; its result, including a second error, is final.
  `OwnedFile::check_identity` and `OwnedFile::unlink` classify only `EIO` for retry.
* `same` requires both device and inode to match. It compares the signed observation
  with the unsigned device ID without narrowing. In particular a negative device
  number cannot match a large unsigned one.
* For directory-relative cleanup, `may_unlink` allows the original file in the
  selected directory. A replacement requires an explicitly editable name and a
  parent that has not moved. The parent callback is needed only in that case.

The harness combines the decisions for arbitrary observations, error numbers and
parent answers. A failed final observation propagates even for an editable name.
Ten controls drop or narrow identity checks, alter the editable or parent rules,
probe the parent eagerly, or change which observations trigger another read.
A Rust test moves a directory containing a replacement editable lock and creates
a peer lock at the old path. Unlock must fail and leave both files intact.

The proof assumes accurate identity, error and parent observations. It does not
verify path resolution, directory pinning, the caller's choice of editable names,
publication, or the interval between the last check and `unlinkat`. A caller may
attempt cleanup again with a fresh identity check; the retry bound is per inspection,
not per operation. Linux confirmation is pending.

### F06 — reftable publication and rollback handoff

`compat/verify/fori_reftable.rs` imports `finish` from the production module
`crates/fori/refs/src/table/write/publication.rs`. `Publication::publish` calls it
for one stack after attempting to install and check the immutable tables. The
transition depends on the installation result and the final list-lock check:

| State | Next action | Result |
| --- | --- | --- |
| Installation or table check failed | Run the pre-commit abort callback | Installation error |
| Installation succeeded but the list lock changed | Run the pre-commit abort callback | Validation error |
| Both checks succeeded | Transfer the lock to `commit_or_rollback` | Commit result, including any failure |

The abort callback attempts guarded cleanup and returns the original error even if
cleanup fails. After handoff, `finish` must not try a second rollback. The Rust test
records validation, abort, commit and release of a captured lock for all four paths.
A transaction test replaces `tables.list.lock` after preparation and checks that the
peer lock survives, the list is unchanged and no committed hook is reported.

Verus checks the generic callback contract. The harness supplies arbitrary fixed
outcomes and tags errors by phase, so the pre-commit and commit paths must remain
distinct even for equal error values. Seven controls accept failed installs or
validation, commit too early, bypass validation or commit, or discard a commit error.

The proof starts with the installation result. It does not establish which links
exist after a partial failure, whether the rollback inventory is complete, whether
the caller still owns any path, or whether cleanup succeeds. Callback effects,
lock lifetime, crash recovery and ordering across stacks are not verified. Linux
confirmation is pending.

### F07 — index commit and shared-base retirement

`compat/verify/fori_index.rs` imports the production `finish` from
`crates/fori/commands/src/effects/index/publication.rs`. `CheckedIndex::finish`
uses it after writing, closing and checking a replacement index. `Held::publish`
uses the same transition with a successful edit, mandatory commit and no-op
notification: the hook already ran at close.

| Input | Action | Result if notification succeeds |
| --- | --- | --- |
| Edit failed | Stop without commit, retirement or notification | Edit error |
| Commit failed | Keep the old base; notify | Commit error, or success for an optional refresh |
| Commit succeeded | Pass any retirement candidate to `after_commit`, then notify | Success |

The contract makes retirement permission depend on the actual commit result,
not the result reported to the caller. Notification requires the commit outcome
and, when applicable, the retirement callback's postcondition. A notification
error takes precedence even for an optional refresh. The current hook wrapper
reports hook errors separately and returns success.

Verus checks the generic callback obligations and result for arbitrary fixed
answers with copyable errors and a numeric base identity in the harness. Twelve
controls break edit handling, commit, retirement eligibility or ordering,
notification, or error propagation. Rust tests trace calls and check that an
unused commit closure releases its captured lock on edit failure.

This does not prove closure effects or destruction, index encoding, shared-base
installation, or the filesystem checks in `Retired::after_commit`. That callback
still reacquires the index lock and compares the published bytes before attempting
removal. No claim is made about successful removal or crash recovery.

### F08 — pack sidecar order and keep permissions

`compat/verify/fori_pack.rs` imports `crates/fori/odb/src/receive/publish/order.rs`.
`install_index_files` uses these functions for both in-memory and spilled indexes.

* `sidecars` preserves every existing file/path pair and appends exactly the
  optional cruft ages, optional reverse index, then the index, in that order.
  Its return value tells the caller whether to consume an ages entry after the
  optional pack. The harness checks all combinations using distinct file and
  path labels. The production contract is generic over both types.
* `wait` requests coordination only if this receiver did not publish the pack
  and the output index is absent. A first publisher skips that probe.
* `keep` decides whether to attempt a pending keep link. An explicit request
  needs no further index checks here. A temporary keep requires this receiver
  to have published the pack and both the selected and canonical indexes to
  be absent. The canonical probe runs only after the selected probe reports
  absence. Both decisions propagate errors from required probes.

The harness checks the decisions with arbitrary fixed probe results. The two
calls in production do not share a cached observation. Fourteen controls change
file order or membership, misreport ages, break the wait or keep conditions,
swallow an error, or probe early. Rust tests consume the ordered entries and
check short-circuit behavior.

This proves the private sequence and decisions, not the filesystem operations
that consume them. The caller supplies publication status, paths, probe results
and the distinction between explicit and temporary keeps. Lock coordination,
path stability, adoption, marker and keep ownership, durability and visibility
to other processes are outside the proof.

### F09 — delta instruction bytes and output bounds

`compat/verify/fori_delta.rs` imports the production functions in
`crates/fori/odb/src/delta/segment.rs`. `delta::apply` uses them when reading
packed objects, resolving received deltas and applying binary patches.

* `literal` accepts exactly opcodes 1 through 127 with enough input. The two
  returned slices are the indicated prefix and the remaining instructions.
  Together they reproduce the input, and the remainder is strictly shorter.
* `masks` separates the four offset flags and three count flags. A bit-vector
  assertion connects the shifts and masks to division and remainder. For every
  copy opcode, the two masks and the high bit reconstruct the original byte.
* `copy` treats a decoded count of zero as 65,536 bytes. It succeeds exactly
  when the mathematical end is within the base, and returns that exact range.
  Splitting at the offset and then at the count avoids forming a machine-sized
  sum that could wrap.
* `fits` accepts exactly when the mathematical sum of bytes already produced
  and the next segment length is at most the declared target. This includes
  equality and excludes machine overflow, even at the largest target. The
  harness composes two accepted lengths and checks their exact cumulative end.

Fourteen controls change literal boundaries or consumption, corrupt copy masks,
select the wrong source bytes, lose the zero-count convention, or mischeck the
output limit. Rust tests also exercise truncated instructions, a full 64 KiB
copy ending at the source boundary, and rejection before an oversized append.

The proof covers one decoded instruction, not the complete interpreter. It
assumes the caller supplies the correct input, base, decoded offset and count,
current output length and target. F15 below connects the offset and count to
the encoded operands, and F16 checks the size headers. Dispatch, buffer
allocation, append, final length validation and object identity are not proved.

### F10 — shared pack and multi-pack index lower bound

`compat/verify/fori_search.rs` imports `lower_bound` from
`crates/fori/odb/src/table/search.rs`. Both the scalar and cached paths of
`Fanout::search` call this loop. `Index::lower_bound` and the multi-pack index
layer lookup use the same fanout search.

The caller supplies a half-open bucket `[start, end)` with `start <= end` and a
comparison callback callable on every row in that bucket. The loop terminates,
uses only in-range probes and computes the midpoint without overflow. A returned
error must be an error the callback permits for an in-range row. If every
comparison fails with the same error, a nonempty bucket returns that error.

For a successful lookup, assume there is a cut such that every successful
comparison before it is less than the key and none at or after it is less.
At the cut, successful comparisons must agree on equality. The answer is the
absolute cut row and its equality bit, or `(end, false)` if all rows are smaller.
The harness checks arbitrary runs of equal IDs, including empty runs and empty
buckets. The loop remembers the comparison that set the upper bound; the Rust
test checks that it does not fetch the same row twice.

Twelve controls break the initial bounds, overflow the midpoint, probe the
exclusive end, swallow a read error, skip equal rows, fail to shrink the search
interval, lose or retain a stale match, or return a wrong row or flag. Rust tests
also cover a failed read after a match, bounds ending at `usize::MAX` and
nonzero buckets in contiguous and strided layouts.

The callback contract is an assumption about the answers for one snapshot.
This does not verify the fanout parser, file stability, row-to-byte arithmetic,
comparison implementation, object offsets or multi-pack layer selection.

### F11 — reftable block boundaries, keys and index descent

`compat/verify/fori_seek.rs` imports the production functions in
`crates/fori/refs/src/table/decode/seek/block.rs`. The cursor and the full
snapshot decoder both use `records_end` and `rebuild`.

* After excluding the two-byte count, the restart trailer occupies exactly
  three bytes per entry. `records_end` rejects zero entries, multiplication
  overflow and a trailer larger than the block body.
* Given a records end within that body, `restart` converts a block-relative
  offset to a body position. The first position must be zero, later positions
  must increase strictly, and each must point before the trailer at a zero
  prefix byte. The harness composes the boundary check with two restarts.
* `rebuild` accepts exactly a prefix of the previous key and a suffix whose
  combined length fits in 65,536 bytes. Success produces their concatenation;
  rejection leaves the previous key unchanged. A zero prefix discards it all.
* `descend` rejects a child at or beyond the current block before calling the
  comparison. A smaller child replaces the cursor's block position if its last
  key compares equal to or greater than the requested key. Otherwise the position
  stays unchanged and the caller continues scanning. Every descent strictly
  decreases the position, including a descent to block zero.

The original seventeen controls break key bounds or contents, trailer sizing, restart order
or location, child validation, equality handling or position updates. The proof
assumes decoded fields and a comparison for the correct keys. It does not prove
that a restart is a record boundary, that index keys are sorted or describe the
right children, or that the whole cursor returns the first matching reference.
File reads, varints, block padding and target decoding are outside the proof.
F136–138 below extend the same root to the entire restart trailer.

### F12 — cache-tree invalidation and reuse boundaries

`compat/verify/fori_cache.rs` imports the production functions from
`crates/fori/index/src/cache/decision.rs`. They operate on one level of the
`TREE` extension or one candidate directory range, not on a model of the index.

`CacheTree::invalidate` passes a component lookup to `invalidate`. The current
node loses its cached count and object ID even if there is no matching child.
Given an in-range match, the rest of the path determines the next action:

| Lookup | Children after this step | Recursion request |
| --- | --- | --- |
| No match | Unchanged | None |
| Exact component, no slash | Remove just the matched subtree, preserving sibling order | None |
| Component followed by a slash | Unchanged | Matched row and the exact remaining bytes, even an empty suffix |

`Splice::covers` uses `covers` before the tree builder reuses a non-root cache
entry. A zero count, overflowing end or end beyond the index fails the check
without reading a row. Otherwise the last claimed row must have the directory
prefix. Only then, if a following row exists, must that row lack the prefix.
Errors from required probes propagate. Assuming the starting row and a contiguous
prefix run, the harness proves acceptance exactly for the positive run length.

Fifteen controls retain stale entries, skip or misdirect recursion, remove the
wrong child, accept invalid counts, probe the wrong boundary or hide a read
error. Rust tests exercise component lookup and recursion, including similar
sibling names, and record the boundary probes. Verus does not check the path
split, binary search, recursive caller, edit classification, prefix comparison,
index ordering, or whether a cached object exists and has the right contents.

### F13 — merge-base painting

`compat/verify/fori_paint.rs` imports `crates/fori/history/src/reach/paint.rs`,
used by `Frontier::add` and `History::paint` in `reach.rs`. Verus checks three local decisions:

* `Side::joined` combines marks independently of arrival order, grouping and duplicates.
  Opposite sides meet at `Common`. An `Older` mark (a strict ancestor of an already
  discovered common commit) dominates even an earlier `Common` mark.
* `Side::parents` records only a live common commit as a candidate. It propagates
  `Older` from that commit and preserves other marks. Only a first-base search
  strictly below the generation ceiling can finish on the candidate instead.
* `Goal::stop` cannot stop with common work pending or with both sides pending.
  Below the ceiling a base search needs both sides to continue in the absence of
  common work; counts need either side. At or above the ceiling even stale work
  can change counts or eliminate a candidate. Only a base search with at most
  one live candidate and no pending non-stale work can stop there.

The harness composes opposite arrivals with propagation to a previously marked
parent and proves it cannot become another candidate. It assumes the caller supplies
accurate pre-pop counts, live candidate count, generation and ceiling. This is not a
proof of heap order, requeuing, graph validity, termination or the final set of bases.
`stale_paint_retracts_a_newer_dated_ancestor` exercises the walk against Git on a
five-commit graph where stale paint must pass through an intermediate parent.
Controls change the join, candidate and inherited marks, stopping goals, counts and
strict generation comparisons.

### F14 — three-way merge regions

`compat/verify/fori_region.rs` imports the production helpers in
`crates/fori/diff/src/text/merge/region.rs`. They operate on half-open **line** ranges,
not byte offsets. Verus checks the following arithmetic in `merge.rs`:

* `combine` uses `extend` to accept an edit starting at or before the current end.
  A contained edit cannot shrink the component, a gap leaves it unchanged, and a
  touching edit can bridge the gap to a previously ineligible edit on the other side.
* `project` preserves the unchanged gap from the preceding component on each side.
  With no edit it preserves the entire base length. Otherwise the unchanged tail starts
  at the last edit's postimage end and has the length remaining after its base end.
  The harness checks consecutive components, insertion and deletion boundaries, and
  derives both output bounds for a one-sided change from available line counts.
* `refine` uses `absolute` to translate a relative edit into its enclosing conflict.
  Translation preserves lengths, ordering and the gap between two edits, including
  empty edits at either boundary.

The contracts require ordered ranges, accurate cursors and last-edit coordinates,
representable postimage endpoints and refinement edits contained in the local input.
They do not prove the diff scripts satisfy these conditions, that `combine` consumes
exactly the right edits, or that rendering selects the right bytes. Controls alter
boundary inclusion, growth, cursor and tail arithmetic, and refinement offsets.
The `touching_edits_bridge_a_conflict_after_an_insertion` test checks the full diff3
output, including the following independent edit, against a Git 2.98.0 example.

### F15 — sparse delta copy operands

`compat/verify/fori_operand.rs` imports the production `operand.rs` and `segment.rs`
from `crates/fori/odb/src/delta/`. `delta::apply` calls `operand::decode` with the
masks from F09, advances to the returned suffix and passes the two values to `copy`.

* `selected` consumes one byte for a set flag and fails if that byte is missing.
  A clear flag contributes zero without reading or advancing, even at end of input.
* `field` assigns the supplied bytes to their selected little-endian positions.
  The specification indexes the original input by the number of lower flags set,
  independently of the successive slice splits in the implementation.
* `decode` reads the offset before the count. It succeeds exactly when both fields
  fit and leaves the entire remaining input unchanged. For every copy opcode the
  harness proves a total width of at most seven bytes, a 32-bit offset and a 24-bit
  count. For example, `0xa5` reads offset bytes 0 and 2, then count byte 1.
* Composing decoding with F09 proves that a decoded copy selects precisely the
  indicated source range if it fits, interpreting a zero count as 65,536. This
  includes the case where neither field consumes any bytes.

The caller must already have read a copy opcode and supplied the following bytes
and correct base. This is not a proof of the interpreter loop or output writes.
Controls alter flag handling, truncation, byte weights, field order and remainders.
The Rust regression checks all 128 copy opcodes, every shorter operand prefix and
the next literal instruction against independently assembled little-endian words.

### F16 — delta size headers

`compat/verify/fori_header.rs` imports the production decoder in
`crates/fori/odb/src/delta/header.rs`. `delta::sizes` translates its `None` to the
existing corruption error. The same decoder serves delta application, pack size
queries, receive work estimates and binary patches.

* `size` consumes through the first byte with the high bit clear. Earlier bytes
  contribute seven payload bits each, least significant first. The loop invariant
  relates the shift, accumulated value and unread suffix to the original input.
  The harness proves that taking the value modulo 128 recovers the first payload
  and dividing by 128 gives the value of the remaining digits.
* A tenth byte can only be zero or one. Larger values, including another
  continuation, fail after exactly ten bytes. A shorter unterminated prefix fails
  at exhaustion. The proof permits non-minimal encodings, including zero extended
  to ten bytes, and shows that no shift reaches 64.
* `sizes` reads source before target. Success consumes two to twenty bytes and
  leaves the complete instruction suffix. Failure consumes exactly the failed
  first size or a complete first size followed by the failed second one.

The input can be any byte slice; the proof does not require a valid pack. It does
not check that the header starts at the right offset, that the declared sizes match
real objects, or how callers handle estimates and allocation. Controls change
continuation tests, shifts, cursor advancement, the overflow guard, accumulation
and pairing. A Rust test checks a maximal source, extended zero target, all shorter
prefixes and invalid tenth bytes in either field.

### F17 — index name spans and row boundaries

`compat/verify/fori_name.rs` imports the production helpers from
`crates/fori/index/src/layout/name.rs`. `layout.rs` uses them for both borrowed
names in the index image and expanded names in the version 4 arena.

* `Span::path` uses `path` to select exactly the requested bytes. It rejects
  an invalid start or length, including a mathematical end beyond `usize::MAX`,
  without first adding the two machine integers.
* For a plain row, `next` requires one through eight zero bytes after the name,
  up to the next eight-byte boundary measured from the start of the header.
  An already aligned name still needs eight bytes. Success leaves exactly the
  subsequent input. The harness recombines name, padding and remainder and
  checks rejection of a nonzero byte anywhere in the padding.
* For a compressed row, `expanded` checks the retained prefix and suffix length
  against the remaining arena capacity. It distinguishes arithmetic overflow or
  a missing previous span from a representable length exceeding the storage
  limit. The harness checks that the source range starts at the previous name,
  ends before the stripped bytes and yields the exact new length with the suffix.
  With the caller's 32-bit arena limit, both the offset and end fit in 32 bits.

The plain header and remaining input must fit together in the image. The caller
supplies the resolved name length, a retained length no larger than the previous
name and an arena already within its limit. F18 covers the strip-count varint.
Delimiter decoding, the actual vector extension, directory ordering and path
validity are not proved here.
Controls change span selection, prefix arithmetic, capacity and error decisions,
alignment, zero checking and the returned cursor.

### F18 — index strip counts and untracked-cache integers

`compat/verify/fori_varint.rs` imports the production encoder and decoder from
`crates/fori/index/src/varint.rs`. Version 4 path compression and the `UNTR`
extension share these functions. Unlike the delta sizes in F16, these integers
put the most significant group first. Each continuation adds one to the decoded
prefix before the next multiplication by 128. For example, `80 00` represents 128.

* `encode` appends exactly the specified groups without disturbing the previous
  output. Its final flag is zero for a complete integer and 128 for a prefix.
* `decode` terminates on any input. The loop invariant relates the remaining
  slice and accumulator to a mathematical parser that checks representability
  before conversion to `usize`. Truncation exhausts the input; overflow consumes
  the offending byte but leaves the following bytes untouched.
* The harness proves both directions. Every `usize` followed by any suffix
  round-trips with that suffix intact. Conversely, re-encoding any successful
  result reproduces precisely the nonempty prefix consumed. It also checks
  unfinished encodings, overflow of the continuation increment and overflow at
  the next multiplication.

The proof assumes successful vector allocation. It does not prove that a caller
supplied the right offset, that a strip count fits the previous path or that the
untracked-cache counts describe a valid tree. Controls change the recursion,
bias, flags, payload, overflow handling, termination test and cursor update.
Rust tests check fixed encodings across group boundaries and the error cursor.

### F19 — index EWAH markers and literal boundaries

`compat/verify/fori_bitmap.rs` imports `crates/fori/index/src/bitmap/marker.rs`.
The index bitmap reader serves split-index deletions and replacements, filesystem
monitor state and the untracked cache. The writer uses the same marker layout.

* `pack` encodes one fill bit, a 32-bit run length and a 31-bit literal count.
  The harness derives the field bounds from the writer's 32-bit bit count, given
  that the run and literals fit in the supplied words and at most 64 trailing bits
  were discounted. It checks both counts and the fill through `decode`.
* `capacity` rounds the bit count up to whole words without adding 63 in machine
  arithmetic. `decode` accepts exactly when the current word count, run and
  literals fit that budget and the encoded input has eight bytes per literal.
  It returns the run end, fill word, exact literal bytes and unconsumed suffix
  before any expansion. The harness composes two such steps separated by the
  next eight-byte control word and checks the cumulative bound and byte spans.
* `complete` requires the recorded last marker to match the observed position,
  exact word count and zero unused high bits in a partial final word.

The caller supplies the marker values, positions, bounded bitmap input and bit
limit. The proof does not cover byte-order conversion, run discovery, vector
operations, the entire stream loop or which index rows the bits represent.
Controls change field boundaries, overflow and capacity checks, literal slicing,
fill selection, final marker position and partial-word handling.

### F20 — split-index base slots and replacement names

`compat/verify/fori_slot.rs` imports `crates/fori/index/src/bitmap/slot.rs`.
After F19's marker checks, split-index expansion uses `action` at the original
base position, not the number of rows already emitted. An absent word reads as
zero. Neither bit keeps the row, deletion alone skips it, replacement alone
selects an update and both bits together are invalid. `inherited` accepts only
an unnamed update and returns the original path bytes.

The split writer and untracked-cache builder share `mark`. They visit positions
in ascending order: the vector must not extend past the word being marked,
since resizing a longer vector would truncate it. Given that bound, the harness
proves the bit is set and every other position keeps its previous value,
including positions in a zero-filled gap and beyond the vector. It composes a
mark with selection: deletion preserves any other slot's decision, and marking
either bitmap at a position already marked in the other makes selection fail.
Controls change word and bit indexing, growth and write semantics, individual
decisions and path inheritance.

The caller supplies the original position, decoded bitmaps and the next update.
F20 alone does not cover cursor advancement, population counts, path ordering,
addition merging or monotone writer traversal. F68 connects the writer walk
to these slot decisions. A v4 expansion test exercises deletion
and re-addition immediately before replacements at slots 63 and 64.

### F21 — moving filesystem-monitor dirty bits

`compat/verify/fori_dirty.rs` imports `crates/fori/index/src/bitmap/dirty.rs`.
`Monitor::copy` uses this loop for unchanged runs in `Splice::emit`. Changed
rows use F20's `mark` when their monitor flag is invalid.

For every nonnegative position, `copy` leaves the old destination bit set if
it was already set. It adds exactly the dirty bits of the source run at the
new offset. Missing source words read as zero. This is an OR, not a replacement:
the harness proves exact copying when the destination tail was clear, then
composes two runs around an arbitrary deleted interval, including an empty
interval or removal of the entire input.

Each step consumes the largest positive chunk fitting both current words and
the remaining length. A bit-vector lemma relates every bit of the shifted mask
to its source. The loop invariant tracks the relocated prefix, untouched bits,
word bounds and remaining distance to both endpoints. Mutations change chunk
bounds, masks, zero filling, merge operators, indexing and cursor advancement.

Both run endpoints must fit `usize`. The output vector must not extend beyond
the word containing the starting destination, so resizing cannot discard earlier
words. Allocation success, piece construction, monitor freshness, token handling
and serialized extension integrity are outside this proof.

### F22 — monitor evidence belongs to one index image

`compat/verify/fori_monitor.rs` imports `crates/fori/index/src/bitmap/evidence.rs`
and F20's `bitmap/slot.rs`. The production predicates used by `Slot::belongs_to`
and `Splice::with_monitor` require the issuing image and an in-range ordinal for
a slot, and matching image and row count for a complete update. Equal counts
alone are not enough, even when two images have identical bytes.

`inherit` copies the common word prefix and clears the remaining destination
words. Omitted source words therefore read as clean on an incremental answer.
`update` sets a dirty bit on invalidation or clears it after checking. A missing
word returns failure without mutation. The harness uses the actual slot reader
to show that after inheritance, one event and one subsequent check, an arbitrary
probe is dirty exactly when it was dirty or reported, and was not checked. This
includes the case where the check and event concern the same slot. Controls
alter owner and size comparisons, tail clearing, prefix copying, bit indices,
update direction, neighbor preservation and the return value.

The caller supplies unique image identities, applies the guards, chooses when
inheritance is allowed and maps events to slots. The low-level update checks
word availability, not the logical end of the last word. The proof does not
establish token freshness, event completeness, worktree observations or whether
a particular slot may be declared checked.

### F23 — monitor event boundaries and conservative fallback

`compat/verify/fori_event.rs` imports `crates/fori/index/src/changes/event.rs`,
F19's `bitmap/marker.rs` and F20's `bitmap/slot.rs`. `Image::after_monitor`
charges a whole-image scan for each folded event, or the exact and descendant
row counts for an ordinary event. `charge` accepts an exact fit, subtracts
both costs and leaves the bitmap unchanged. If their mathematical sum exceeds
the remaining budget, even on machine overflow, it leaves the budget unchanged
and replaces all inherited evidence with a fresh dirty bitmap. The caller stops
processing events and keeps the new token.

The harness composes two charges, checks the folded scan cost and proves with
the production bit reader that the fallback marks exactly positions below the
row count. `prefix` supplies a candidate for case-insensitive comparison only
when the name ends at the requested length or the next byte is a slash. Its
returned bytes are exactly that prefix. Controls alter charges, skip the reset,
change component boundaries or corrupt the word count, fill and final mask.

The proof assumes the caller supplies the correct count, costs and event length.
It does not prove case folding, path validation, directory search, initial budget
selection, token handling, allocation success or the event loop itself.

### F24 — index cursor movement and exact matches

`compat/verify/fori_cursor.rs` imports `crates/fori/index/src/cursor.rs`.
The path-only cursor and full row reader share `advance`. Given a position at
or before the end, the callback needs permission only for the current ordinal
strictly below the row count. End of input returns no row without a read.
A successful read consumes exactly one row; an error preserves its value and
the original position. `seek` accepts the end position but rejects anything
larger without moving the cursor.

`Cursor::get` and the edit planner share `exact`. A different stage rejects
the candidate without consulting the path. Otherwise the comparison result
decides. A successfully decoded lower-bound candidate has already been consumed
even if it does not match. The harness composes the transitions for a retry,
an exact lookup and the two cursors on either side of a split-index replacement
prefix. Controls move on failure, change the requested ordinal, drop a row,
reject a valid seek or bypass the stage and path checks.

The proof assumes the row count, lower bound, path comparison and replacement
count supplied by callers. It does not prove the partition search, byte decoding,
shared-index guards, cursor loop in split expansion or the resulting edit plan.

### F25 — ordering keys for index and directory searches

`compat/verify/fori_bounds.rs` imports `crates/fori/index/src/layout/bounds.rs`.
`Index::lower` uses `before` to break equal path comparisons by stage. The
harness proves that the predicates for stages 0 and 4 differ exactly on the
requested name for valid stages. Consecutive stage bounds select just one
name and stage.

`Layout::directory` compares stored directory prefixes and ordinary rows to a
virtual key: the directory bytes followed by one slash. `directory` passes only
the leading span of at most the directory length to the native comparator.
Given its lexicographic answer, the harness proves the result against the
materialized key using the first differing byte or a proper prefix. The separate
`below` predicate accepts exactly names beginning with that key, including the
key itself. It needs a prefix equality test only if the boundary byte is a slash.
Controls change stage ties, prefix length, slash ordering and suffix handling.

These are predicate proofs. They assume correct slice comparison and equality,
valid path spans and the caller's normalized directory length. They do not prove
sorting, the standard library's binary searches, directory table construction
or the resulting range for a malformed index. F87 checks partition monotonicity
and range selection for valid inputs.

### F26 — index row validation and directory components

`compat/verify/fori_validate.rs` imports `crates/fori/index/src/layout/validate.rs`
and F25's `layout/bounds.rs`. `Span::stage` extracts exactly flag bits 12–13.
For consecutive named rows the reader accepts increasing paths, or equal paths
with strictly increasing nonzero stages. The harness relates this rule to the
search predicate: stage zero cannot precede another row of the same name, and
three accepted conflicts must have stages 1, 2 and 3 with no possible fourth.

The full directory builder and compact scan share `separator`. Given a NUL or
slash at a valid offset, NUL and empty components are malformed even at the
depth limit. The 128th nonempty directory component is allowed, the 129th is
unsupported. Success gives the absolute position just past the separator.
The harness checks that this prefix length fits a 32-bit row for a bounded name.
`sparse` admits directory mode only with skip-worktree, stage zero and a trailing
slash, and rejects a trailing slash on other modes. Controls alter stage bits,
ordering, component bounds, error selection and sparse flags.

These are local checks. They assume correct name comparison, retained prefix,
separator positions, current depth and decoded fields. They do not prove the
active directory stack, the full traversal, split-index unnamed rows, sparse
extension presence or exclusion of subsequent rows under a collapsed directory.

### F27 — closing index directory spans

`compat/verify/fori_stack.rs` imports `crates/fori/index/src/layout/stack.rs`,
used by `layout::directories` in the full reader. `open` appends the directory
with its first row, provisional end and prefix length. It pushes the previous
**table length**, not the row number or stack depth. Closed siblings remain in
the table, so the active indexes need not be consecutive.

`close` checks the deepest prefix first. Given valid table indexes and a total
prefix predicate, the loop terminates and returns the length of the deepest
retained prefix, or zero for an empty stack. Only entries indexed by the popped
suffix change, and only their exclusive ends change, to the current row.
For a predicate accepting exactly the ancestors no longer than a common prefix,
the harness proves the exact retained stack and composes a sibling transition.
Controls substitute row ordinals and stack depths, change the selected field or
prefix decision, overwrite the wrong span, or discard all ancestors at once.

The caller supplies sorted rows, correct positions, prefix comparisons and
component lengths. This does not verify the enclosing scan, allocation, the
compact reader or binary search over the completed directory table. F83
checks the loop that opens new ranges after this close.

### F28 — compact prefix reuse and sparse directory overlap

`compat/verify/fori_prefix.rs` imports `crates/fori/index/src/layout/prefix.rs`
and F26's `layout/validate.rs`. In the compact reader, `reuse` keeps a matching
nonempty directory prefix and its depth together. A mismatch resets both to
zero. With no saved prefix, the comparison need not be callable. Given a valid
saved boundary, the retained bytes are equal, end at a slash if nonempty and
fit the new path. Composition with `separator` checks the first separator after
reuse, including an empty component and the nesting limit. F82 extends this
check through the entire compact component loop.

Both readers use `overlap`. Following an admitted row, a prefix match rejects
the next row exactly when the previous row is a collapsed directory. Even if an
earlier directory was sparse, an ordinary file may prefix another name. For
bytewise ordered keys `dir <= next <= later`, the harness proves that if `later`
begins with the slash-terminated `dir`, `next` does too. Thus a later descendant
cannot hide behind a nonmatching neighbor. Controls break the comparison guards,
reset, returned offset, slash test and match polarity.

The contracts assume correct native prefix answers. Composition assumes a valid
saved state, correct sparse flag accumulation and lexicographic order; it does
not verify the entire scan, `sdir` extension validation or sparse expansion.

### F29 — index extension ranges and monitor deferral

`compat/verify/fori_extension.rs` imports `crates/fori/index/src/extension.rs`.
`Index::decode` uses F36's `sections::read` to call `payload` after each header. Given a suffix
of the body without its checksum, success consumes exactly the declared bytes
and gives their absolute half-open range. Truncation leaves the suffix unchanged.
The harness checks the returned slice against the body and composes two payloads
separated by an eight-byte header, including empty payloads.

`admit` requires `link` for unnamed rows and `sdir` for collapsed directories.
A missing required extension is malformed. Otherwise a nonempty `sdir` is
unsupported, even with a short `link`. A link needs at least one full object ID;
any remaining bytes are left for split-index decoding. Only an admitted plain
index can parse its monitor immediately. A split index must wait for merged row
ordinals. Controls change the offset, consumed slice, required markers, error
class, hash width and monitor permission.

F36 checks header decoding, assuming the correct body boundary. Layout flags
remain caller inputs. F35 checks tag dispatch and first-match lookup. F29 does not verify
checksum computation, base identity, bitmap contents or the expansion loop.

### F30 — split index base and bitmap handoff

`compat/verify/fori_link.rs` imports `crates/fori/index/src/split/link.rs` and
F29's `extension.rs`. `Index::shared_id` and `Index::expand_at` use `parts` to
separate the exact identifier prefix from the remaining link bytes. For either
20 or 32 bytes, F29 admission with a link and no sparse rows agrees with this
boundary. `accepts` requires an equal stored trailer and a base that is not
itself split. The nested-link lookup need not be callable on a mismatch.

`maps` returns empty deletion and replacement vectors for an empty suffix.
Otherwise it passes the first successful decoder's remainder to the second,
propagates either error, rejects trailing bytes and preserves deletion then
replacement order. The harness also exercises distinct decoder results and
arbitrary positive frame lengths. Controls change the identifier width, bypass
base checks, reuse the original input, discard or swap maps and accept residue.

This assumes accurate native equality and extension lookup. A matching stored
trailer does not prove the base contents, freshness or checksum validity. The
callback contract describes result and remainder flow, not the bitmap decoder,
its side effects, or the subsequent merge of base rows and additions.

### F31 — split index merge order and output header

`compat/verify/fori_merge.rs` imports `crates/fori/index/src/split/merge.rs`
and the production predicates in `layout/{bounds,validate}.rs`. For a pending
addition and a surviving base row, `Index::expand_at` compares paths once.
`addition_first` selects the lower path, breaks ties by stage and rejects an
identical key. The harness checks both directions against F25 search order.
For path ranks preserving byte order and stages 0–3, the chosen key extends a
strictly ordered prefix and stays below the other head. Equal paths can mix
nonzero conflict stages. A stage-zero row beside a conflict is not an identical
key; F26's reader predicate rejects that combination on reparse.

`Plain::push` uses `header` before encoding. Empty names and count overflow
fail. Each admitted row increments the count once. Intent-to-add or skip-worktree
promotes version 2 to 3, never downgrading 3 or changing compressed version 4.
The harness composes two rows. Controls invert ordering, allow duplicates, drop
flags, change versions, miscount rows or remove the overflow check.

These local transitions assume correct path comparisons, decoded fields and
ordered input streams. They do not establish cursor progress through the entire
merge, completeness of replacement maps, byte encoding or final reparse.

### F32 — index bitmap frames and trailer boundaries

`compat/verify/fori_frame.rs` imports `crates/fori/index/src/bitmap/frame.rs`
and F19's `bitmap/marker.rs`. The shared EWAH reader for split indexes, file
system monitors and the untracked cache calls `frame::read` before expansion.
The first two big-endian fields give the logical bit count and encoded word
count. A frame fits exactly when the bit count is within the caller's limit,
the word count is positive and the input has room for both fields, eight bytes
per word and the four-byte final marker position. Extra bytes stay available
for the next frame. This does not require a valid marker stream.

The contract gives the exact borrowed word region, trailer bytes and remainder.
On failure only complete fields have been consumed: a truncated word region is
not consumed, and a partial trailer remains after a complete word region. The
harness composes consecutive frames and checks the expansion capacity and final
marker word offset against F19. Controls alter byte weights, sizes, limits,
field order, trailer bytes and the cursor on both success and failure.

Assumes slice length fits `usize`, native big-endian conversion of the trailer,
and a nonempty word-aligned suffix at the final marker. The frame proof does
not verify the entire expansion loop, allocation or the caller's choice of limit.

### F33 — index bitmap expansion

`compat/verify/fori_expand.rs` imports `crates/fori/index/src/bitmap/expand.rs`
alongside F32's `frame.rs` and F19's `marker.rs`. The shared bitmap decoder
passes only the encoded word region to `expand`. Both the marker and literal
loops terminate. On success the entire region decomposes into consecutive
blocks. Each block consumes one control word, extends the previous output by
the designated run of zero or all-one words, then appends the exact literal
words in order. Literals are not interpreted as controls. Even an empty run
with no literals advances the marker position.

The last marker must match the trailer. The result has exactly the rounded-up
word count and no set bits above the logical end. The harness composes the frame
limit with this bound and proves acceptance for a nonempty sequence of zero
controls with zero logical bits and the correct final position. Controls change
fill, literal values, input progress, output accounting and final validation;
an unconditional refusal also fails.

The word callback must accept eight-byte slices. Interpreting the result as
EWAH assumes accurate big-endian conversion of controls, literals and trailer.
The backward `stream` predicate describes successful expansions. The forward
acceptance result below adds the converse for exact reads. Neither proof covers
allocation success or the caller's choice of bit limit.

### F34 — exact bitmap acceptance (same F33 proof root)

`bitmap/expand.rs` also specifies `fits`, a forward interpretation of the
encoded bytes. It reads each big-endian control, checks its literal span and
output budget, appends mathematical sequences of fill and literal words and
continues at the next control. At the end it checks the last marker position,
word count and unused high bits. For a nonempty whole-word region and an exact
eight-byte reader, production `expand` returns `Some` **if and only if** this
interpretation accepts. Each loop step preserves the answer for the remaining
bytes, including when a later marker will fail.

`compat/verify/fori_expand.rs` instantiates this contract with a checked
arithmetic decoder and proves the acceptance boundaries for one literal,
a truncated literal region and two opposite runs. Production still uses native
`u64::from_be_bytes`; its agreement with the mathematical byte weights is a
caller assumption, not a new trusted specification. The F33 runner row covers
both results. Additional controls reject valid streams selectively, including
zero or all-one literals, partial final words and later markers, so a decoder
that only accepts the empty-output examples cannot pass.

### F35 — index extension dispatch and first-match lookup

`compat/verify/fori_dispatch.rs` imports `crates/fori/index/src/dispatch.rs`
and F29's `extension.rs`. After validating a payload, `sections::read` calls
`record`. It appends exactly one unchanged tag and range for `TREE`, `REUC`,
`UNTR`, `FSMN`, `EOIE`, `IEOT`, `link` or `sdir`, preserving all earlier
entries. Other tags leave the list unchanged and are accepted exactly when
the first byte is ASCII `A` through `Z`. In particular an unknown mandatory
tag cannot silently disable split or sparse handling.

`Index::extension` calls `first` through F81's `metadata::get`. The scan
terminates and returns the earliest
row matching all four bytes, or `None` exactly when there is no match. The
harness composes two payload splits with two records of the same known tag:
even an empty first payload wins. This describes the existing lookup policy,
not a claim about how other readers interpret duplicates. Controls change tag
bytes, optional boundaries, retained ranges and search order.

F35 starts with a decoded tag and range. F36 verifies the enclosing loop.

### F36 — entire index extension suffix

`compat/verify/fori_sections.rs` imports `crates/fori/index/src/sections.rs`
with the production F29 payload and F35 dispatch modules. `Index::decode`
passes `read` the suffix after the index rows and the length of the body
excluding the checksum. Given this boundary, the loop terminates and its
result agrees with a recursive interpretation of the bytes. Each header is
four tag bytes and a big-endian 32-bit payload length. A partial header or
short payload is malformed, even for an unknown mandatory tag. A complete
unknown mandatory extension stops the scan as unsupported.

Success requires consuming the whole suffix. Known tags retain their exact
absolute ranges in order; skipped optional payloads cannot supply headers.
At most one range is retained per eight bytes. Each range lies inside the
suffix with at least eight bytes between consecutive payloads. The harness
checks optional skipping, refusal precedence, two complete records followed
by a partial header, and the bounds of every successful F35 lookup.

The proof does not locate the start of the suffix, verify the checksum,
model allocation failure, or check the caller's final slice operation or
individual payload parsers.

### F37 — split index replacement count and cursor boundary

`compat/verify/fori_rank.rs` imports `crates/fori/index/src/split/rank.rs`,
F20's `bitmap/slot.rs` and F24's `cursor.rs`. `Index::expand_at` uses `count`
to seek past the replacement prefix before reading named additions. The loop
terminates and sums the mathematical population counts of all words, using
vstd's `u64::count_ones` specification. It requires a representable total.

The harness derives that bound from the bitmap contracts: the bit length
cannot exceed the base row count, the word count is rounded up exactly and
unused high bits are clear. The rank before an original slot is the count
through its word minus the bits still unvisited. It starts at zero and rises
by one exactly at a set replacement bit, including across word boundaries.
Missing words contribute nothing. At the base end the rank equals the total.

The additions cursor can seek to that total exactly when the delta has enough
rows. Starting at the correct rank, one slot decision either rejects an
overlap, consumes no replacement, or reads the next replacement strictly
before the additions. This step assumes a successful ordinal reader. It does
not prove the caller's full merge loop, entry decoding, or output encoding.

### F38 — split index extension forwarding

`compat/verify/fori_forward.rs` imports `crates/fori/index/src/split/forward.rs`
with the production dispatch, payload and section modules. `Index::expand_at`
and `Index::encode_split` use the same `copy` loop. Both omit `IEOT` and
`EOIE`, whose offsets describe the previous layout. Expansion also drops
`link`. The writer starts with a plain index and has already emitted its new
link. Given F35 lookup finds no source link, the two filters are equivalent.

For ranges with room for an eight-byte header and an end inside the source,
the loop terminates successfully, preserving the existing output and appending
exactly the retained header and payload bytes in order, including duplicates
and empty payloads. The harness derives the range preconditions from F36 and
bounds the appended length by the parsed suffix length, excluding the trailer.
It checks that a skipped record between duplicates cannot remove either copy.

The proof assumes the supplied ranges refer to the same immutable image. It
does not cover allocation failure, payload semantics, construction of the new
link or checksum, or the surrounding merge and publication steps.

### F39 — split index writer admission and base rollover

`compat/verify/fori_policy.rs` imports `crates/fori/index/src/split/policy.rs`.
`Index::encode_split` uses `plain` to reject a split or sparse input. Only a
candidate shared base must also have a non-null stored checksum. The sparse
probe is conditional on no link and the checksum probe on neither marker.

`select` bypasses comparison when there is no candidate or the threshold is
zero. Otherwise the callback must validate and compare the supplied base.
Its errors propagate rather than authorizing a new base. On success the
returned identifier is reused exactly when `100 * added <= rows * percent`.
The products fit in 64 bits for a 32-bit index row count and an admitted
percentage (0–100). The harness checks both endpoints, equality and one more
addition, monotonicity, admission on empty indexes and the default 20% rule.

The caller checks the percentage and supplies the decoded flags, current row
count and comparison result. The endpoint at 100% assumes additions do not
exceed current rows. F40 checks local row decisions and counters. Neither
proof establishes checksum integrity, installation of a fresh base or
retirement of an old one. F66 covers reset of discarded changes.

### F40 — split writer row decisions and counts

`compat/verify/fori_tally.rs` imports `crates/fori/index/src/split/tally.rs`
alongside F31's `merge.rs` and F39's `policy.rs`. `Changes::compare` uses
`step` while both inputs have a row. A previously deleted slot stays deleted
without comparing paths, so a recreated key cannot replace its old slot.
Otherwise the smaller path and stage is an addition on the logical side or
a deletion on the base side. Only identical keys match. The writer and reader
share the same ordering decision but handle equal keys differently.

F69's `emit::push` uses `increment` after encoding either kind of row.
Both advance the delta count; only an addition advances the rollover count.
Overflow returns no pair. For any sequence of encoded row kinds fitting the
32-bit count, the harness checks that the total partitions into additions
and replacements. It composes one increment with the F39 threshold decision.

Path comparison and the removed bit are caller inputs. F65 covers traversal.
Neither proof establishes that matched entries have identical metadata or
that the emitted bytes are valid.

### F41 — index entry flag words

`compat/verify/fori_flags.rs` imports `crates/fori/index/src/flags.rs` and
F26's `layout/validate.rs`. `encode::entry_at` uses `Flags::encode` for the
primary word and optional extension. For stages 0–3 the low twelve bits are
the path length capped at 4095. Stage, assume-valid and the extension marker
occupy distinct bits. Only skip-worktree and intent-to-add set the extra word;
monitor validity is not serialized there.

`Layout::read` uses `extended`, `supported` and `expected`. Only the four
combinations of the two supported extra bits are admitted. `Span::entry`
uses `decode` with the separately supplied monitor state. The harness proves
round trips for arbitrary lengths, stages and flags in this domain. Starting
from supported words, re-encoding preserves every bit except that a redundant
extension marker with a zero extra word is cleared. An absent extension is
represented by zero in memory.

The caller supplies the stage, path length, byte order and monitor evidence.
The proof covers the words, not the surrounding byte writes, version choice,
path encoding, or whether the entry is semantically valid for a given mode.

### F42 — compressed index names (same F18 proof root)

`encode::entry_at` uses `crates/fori/index/src/compress.rs` for version 4.
`common` terminates at the first differing byte or the end of either name.
At a block restart it returns zero instead, even for equal names. `write`
preserves the existing output and appends F18's encoding of the **previous**
length minus the retained length, the current suffix and one zero byte.
A restart therefore carries the full previous length as its strip count,
not necessarily zero.

`compat/verify/fori_varint.rs` checks maximal prefix reuse outside restarts.
For a NUL-free current path and arbitrary following bytes, it calls the
production varint decoder and proves the location of the first suffix NUL
and preservation of the following bytes. Given an arena within its limit
ending in the previous name, F17's `expanded` accepts exactly when the new
name fits. Its retained range, read with `name::path`, followed by the
suffix reconstructs the original path.

F71 connects these bytes to the production reader. The F18 runner row
covers the varint, compressed writer and reader controls.

### F43 — index entry offset table runs and prefix reuse

`compat/verify/fori_block.rs` imports `crates/fori/index/src/offsets/block.rs`
and F42's compressor and varint dependency. `Blocks::new` uses `width`:
cap the requested block count at the entry count, disable the table for at
most one block, otherwise round the entries per block up. The harness checks
that this width covers all entries and one less would not.

`Blocks::run` uses `run` and `rows`. For a nonempty piece within the output,
the run advances, never contains an interior output boundary and, if clipped,
ends at the next boundary. Only a block start signals a restart. Its table
record counts the **whole** block, even if the piece ends earlier, and the
last block stops at the entry count. Disabled tables do not split pieces.

For a v4 raw run, `Splice::emit` uses `rewrite` on the first source row.
A changed predecessor requires rewriting, as does moving on or off a restart
except at source row zero, whose old predecessor is empty. Given correct
predecessor equality and an old prefix satisfying F42's `shared` relation,
reuse preserves that relation, the strip count and reconstructed path.
This is conditional on the supplied boundary flags. It does not check old
IEOT parsing, the caller's search for old boundaries, noncanonical input
prefixes, table byte offsets, or the complete splice loop.

### F44 — existing index entry offset tables

`Index::blocks` passes a present IEOT payload to `read` in
`crates/fori/index/src/offsets/table.rs`. `compat/verify/fori_table.rs`
imports that production parser. Its contract specifies both acceptance and
rejection by a recursive interpretation of the big-endian bytes. Version 1
must be followed by one or more complete eight-byte records. Each count is
positive and fits the remaining rows; each offset must match the first row
of its block. The counts must cover the entire index.

The loop terminates and returns exactly one strictly increasing start per
record, beginning at zero. For an arbitrary accepted record the harness
connects its wire offset to the row at that start and its count to the next
start or the final entry count. The parser only asks about in-range rows.
It requires a deterministic offset predicate; the harness instantiates it
with a slice lookup. Production compares the supplied offset with a layout
span. The proof does not establish that layout's offsets, extension selection,
absence handling, allocation, or independent decodability of the paths at
these boundaries. In particular, it does not verify the splice loop's
search for the next old boundary.

### F45 — raw splice boundaries and offset relocation

`compat/verify/fori_raw.rs` imports `crates/fori/index/src/offsets/raw.rs`,
F43's `block.rs` and F44's `table.rs`. `Splice::emit` uses `before` to
partition old block starts at the first ordinal strictly beyond the source
cursor. Given this partition and F44's adjacent ordering, `clip` recognizes
an exact restart and stops at the earlier of the piece end and the next old
boundary. With F43's output run cap, a nonempty piece advances without
crossing an old boundary. The standard library search itself is assumed.

When the caller requests offsets, `relocate` visits the remaining raw rows
in order. It preserves the existing vector prefix and appends each source
offset minus the copied range's start plus the new DIRC-relative base.
The loop stops at the first negative relative offset or result above
`u32::MAX`, without appending that row. An empty run needs no representable
base. The harness checks that distances between relocated rows are unchanged.

The offset projection must be callable for every row. Production reads
`Span::offset`; the harness instantiates the contract with offset values.
The proof does not establish the caller's ranges, base, source spans,
byte copies or rollback. The partial vector on failure is internal to
`write_with_offsets`, which returns offsets only on success.

### F46 — plain index path encoding and length resolution

`compat/verify/fori_plain.rs` imports `crates/fori/index/src/plain.rs`,
F41's `flags.rs` and F17's `layout/name.rs`. For v2 and v3 rows,
`encode::entry_at` calls `write` with the start of the current entry.
It preserves the whole existing buffer, appends the path unchanged and
adds the smallest positive number of zero bytes that aligns the row to
eight bytes. Alignment is relative to the entry, not the buffer. An
already aligned name therefore needs eight more bytes.

`layout::plain` uses `length` with the low twelve bits of the flag word.
Only 4095 permits a delimiter search. A missing delimiter or a result
below 4095 then fails. The harness proves that for a NUL-free path the
first zero occurs exactly at its length. Given that search result, the
flag length resolves to the original length, and `name::next` consumes
exactly the path and padding, leaving arbitrary following bytes untouched.
Removing one through eight bytes from the row alone, when present, makes
`next` reject it at that length.

The caller supplies a valid row start and header, stage 0–3 and the
first-zero search. This does not verify `memchr`, header serialization,
allocation or the validity of a path as an index entry.

### F47 — index object ID and flag boundaries

`compat/verify/fori_fixed.rs` imports `crates/fori/index/src/fixed.rs` and
F41's `flags.rs`. `Layout::read` and `Span::entry` use the same `split`
to separate the first 40 bytes, exactly the supplied object ID width and
the remaining bytes. This keeps the ID used for the null check and the ID
projected on demand at the same position. The splitter needs no flag bytes.

`encode::entry_at` uses `write` to append the ID and big-endian flag words.
`read` consumes the primary word and, only when marked, the extra word.
Truncation consumes only complete words. Unsupported extra bits are reported
after both words, independently of the following path. An explicitly marked
zero extra word is accepted. With F41's encoder and a valid stage, the
harness proves exact ID and flag recovery, preservation of the preceding
buffer and stat bytes, and an untouched arbitrary suffix. It also checks
that a row shorter than the stat fields, ID and primary word cannot pass
both steps.

The caller supplies the width, row start, stat bytes and path length.
The proof does not verify the stat values, hash type selection, ID conversion,
null test, allocation or complete layout scan.

### F48 — index stat cache decisions

`compat/verify/fori_stat.rs` imports `crates/fori/index/src/stat.rs`.
`StatData::stored_size` checks its computed value before returning: only
zero bytes yield zero. A nonzero multiple of 2³² maps to `0x80000000`;
other sizes retain their low 32 bits. This is not an injective encoding.

`matches` always checks size and modification seconds. Its contract lists
which additional fields matter under the stat, device, ctime and nanosecond
options. Enabling checks cannot turn a mismatch into a match. `compare`
checks type and owner-execute policy, symlink emulation, gitlink changes,
smudged zero sizes and the choice between `Clean` and `CheckContent`.
A regular file with saved size zero and a nonempty blob cannot be `Clean`.
Gitlinks backed by directories depend on the supplied HEAD comparison.

`is_racy` excludes gitlinks and zero index seconds. Otherwise the saved
mtime must be at least the index timestamp at the selected precision.
The harness checks the tie case and combines the regular-file decision
with this separate guard. A clean stat comparison by itself does not
exclude a racy timestamp or prove content equality. The proofs assume
the supplied metadata, modes, policies, timestamps and blob/HEAD facts;
they do not verify filesystem sampling, object reads or caller decisions.

### F49 — index stat words and mode

`compat/verify/fori_stat_words.rs` imports the production `index/src/stat_words.rs`
used by `encode::entry_at`, `Layout::read` and `Span::entry`. One mapping
serves both the scan (mode and mtime for racy slots) and full projection.
The first 40 bytes are ten big-endian words: ctime seconds and nanoseconds,
mtime seconds and nanoseconds, device, inode, mode, uid, gid and size.

`write` preserves the output prefix and appends exactly those words. Its
bounded loop fills a fixed-size buffer before a single append. `read` accepts
exactly inputs of at least 40 bytes and returns the corresponding fields.
`rewrite` proves the reverse direction too: decoding and writing an arbitrary
complete prefix reproduces its bytes. With F47's ID/flag writer and splitter,
`round_trip` recovers the supplied ID, stat data and mode and preserves F48's
racy decision at either timestamp precision.

The decoder takes a four-byte conversion with a big-endian contract. The
harness verifies an arithmetic instance; production supplies the standard
`u32::from_be_bytes`, whose agreement is assumed. This does not verify
allocation, metadata collection, the choice of hash width or the entire
layout loop and its slot list.

### F50 — splice offset records and IEOT framing

`compat/verify/fori_records.rs` checks the production `offsets/records.rs`
used by `Blocks::run` and `Blocks::write` for changed and raw pieces.
F43 supplies the run geometry. A positive request advances by at most its
length and stops at the next output boundary. Only a restart emits a pair:
the supplied byte offset and the row count of the **whole block**, clipped
to the remaining entries, not the length of the piece. Both conversions
must fit before either field is appended. A rejected pair leaves the prior
record bytes intact. Interior offsets are not converted.

The writer omits an empty table. Otherwise it appends `IEOT`, a checked
payload size including the version word, version 1 and the unchanged record
bytes. The proof uses F49's big-endian encoder. `append` checks any aligned
restart with a one-row piece and an arbitrary existing prefix. `split`
feeds the actual output to F44's reader for two blocks, with the first
split across calls and a possibly shorter final block. The reader checks
both supplied offsets and returns exactly the two expected row ordinals.

This assumes the requested ordinals, offsets and total row count describe
the splice. It does not verify the outer piece loop, arbitrary sequences
of calls, allocation, EOIE hashing or publication.

### F51 — EOIE header scan and relative offset

`compat/verify/fori_eoie.rs` imports `index/src/offsets/eoie.rs`, used by
`Index::eoie` after splice emission, cache replacement and index rewriting.
`scan` terminates and returns a state exactly when its input is a complete
sequence of eight-byte headers followed by their declared payloads. It
interprets the last four header bytes as a big-endian length. An empty
payload still advances by eight bytes; a partial header or payload fails.

The successful state follows the supplied transition on each header in
wire order, starting from the supplied state. The harness instantiates the
transition with byte concatenation and proves the resulting stream equals
the ordered headers without payloads. Production passes a mutable file
digest by reference. The proof does not check the digest implementation,
its side effects or the state of a discarded accumulator on failure.

`write` checks the supplied image start and entry end against the buffer,
the relative offset and the payload size before appending anything. It
preserves the existing bytes and appends `EOIE`, the big-endian size,
the entry end relative to the image start and the supplied digest bytes.
The caller chooses the image boundaries and digest width. This is a
framing proof, not extension admission, checksum validation or publication.

### F52 — raw splice run traversal

`compat/verify/fori_runs.rs` imports the production loop in
`index/src/offsets/walk.rs`. `Splice::emit` uses it for each raw piece,
including pieces converted between plain and compressed index versions.
The loop supplies the source position, corresponding output ordinal and
remaining source length to the emitter. The emitter returns the run length
or an error. The recursive `path` contract describes contiguous steps over
both intervals. `coverage` proves that success reaches the exclusive end;
on failure the error belongs to a permitted step at the terminal cursor.
Every preceding source row is covered at the corresponding output position.

The proof requires an ordered range, a representable output endpoint and a
callback permitted at each position whose successful lengths are positive
and fit the remaining range. The plan's checked count provides the endpoint.
`progress` combines F45's old-boundary clipping and F50's output-block
writer to establish the length bound given a valid partition index with
its next start strictly beyond the cursor. With no old boundary the same
argument uses an empty slice.

The proof concerns the cursor and callback contracts, not a trace of side
effects. It does not verify the caller's partition search, that the closure
writes the promised rows, byte copying, rollback or the outer piece loop.

### F53 — splice byte ranges and candidate rollback

`compat/verify/fori_output.rs` imports `index/src/emit/output.rs` and F45's
`offsets/raw.rs`. `Index::offset` uses `boundary` to select a row start,
return the entry region's exclusive end at the row count, or reject a
larger ordinal. Given strictly increasing row starts before that end, the
selected half-open interval contains exactly the requested row starts.
The boundary at the row count excludes extensions, even for the last run.

`Splice::emit` uses `copy` to append exactly the checked source range or
leave the buffer unchanged. `position` and `mark` measure offsets from the
image start, not the start of the output buffer. `mark` rejects an offset
above the 32-bit limit without changing the offset list. The harness checks
adjacent copies against one combined copy and proves that each successfully
relocated row start addresses the corresponding source byte in the output.

`Splice::append` passes the emission result to `finish`. Given a saved
prefix followed by any candidate bytes, success retains both and failure
restores exactly the prefix and propagates the original error. This assumes
emission did not change or remove earlier bytes. The proof does not cover
all emission paths, row decoding, allocation, panics or on-disk publication.

### F54 — splice version conversion and predecessor handoff

`compat/verify/fori_convert.rs` imports the production loop in
`index/src/emit/convert.rs`. `Splice::emit` calls `rows` when a raw run
changes between plain and compressed path encoding. The loop supplies
successive source ordinals and the preceding path to the row writer. Only
the first row gets the run's restart flag. Even a restart needs the prior
path to compute the strip count. An empty range retains the incoming path.

The recursive `chain` contract relates the result to the writer's allowed
transitions. Given an ordered range and a writer callable at those ordinals,
the loop terminates. If the writer returns the source path on each correctly
formed call up to a designated failure, the harness proves that the result
is that error when in range, otherwise the last path or the initial path.
A concrete writer rejects stale predecessors and incorrect restart flags;
the proof covers arbitrary path identifiers, including repeated ones.

This checks the loop and error propagation, not the writer's side effects.
Row lookup, offset recording, encoded bytes, the caller's choice of run
boundaries and rollback of the complete candidate are outside this proof.

### F55 — splice piece construction and logical row lookup

`compat/verify/fori_plan.rs` imports `index/src/splice/plan.rs`, used by
`cuts::build` and `Splice::entry`. `advance` skips a late stat smudge
when its original row was already consumed, but keeps ordinary edits at
the same position (including multiple conflict stages). Accepted cuts
move the source cursor to the greater of its old position and the cut end.

`push` extends a contiguous partition of output ordinals by one changed
row or a nonempty raw range. It leaves both count and pieces unchanged on
`usize` overflow. The harness proves strictly increasing starts, so the
production `before` predicate is partitioned. Given the standard library's
partition point for an in-range ordinal, `select` finds the unique covering
piece. `entry` returns the changed row without needing a source lookup, or
passes through the lookup result at the corresponding original ordinal.
The harness instantiates this contract with a bounded source slice.

This assumes ordered range endpoints, nonempty raw pieces and source bounds.
It does not verify cut generation or sorting, the entire compile or emission
loop, the separate on-disk row count limit, allocation or index decoding.

### F56 — splice cuts and retention of untouched rows

`compat/verify/fori_cuts.rs` imports `index/src/splice/{cuts,plan}.rs`.
`Splice::compile` uses `cuts::build` to traverse cuts in original row
coordinates. The loop terminates and produces the exact piece sequence and
row count specified by `prefix` and the final `gap`. Each accepted cut
keeps any preceding gap, advances past consumed input and appends its
optional replacement. A late smudge of a consumed row contributes nothing.
The resulting pieces satisfy F55's partition invariant. The promotion bit
is set exactly when the supplied classifier identifies an extended piece
in the output, not merely in the input.

For cuts sorted by start with one-row smudges, `coverage` proves that every
original ordinal appears in a raw piece exactly once if no cut covers it,
and never otherwise. This counts source references, not edits with equal
values. The proof assumes bounded, ordered endpoints, a representable sum
of input length and cut count, and a total deterministic classifier. It
does not verify cut generation, sorting, the classifier's flag lookup,
allocation, the separate on-disk count limit or the outer emission loop.

### F57 — splice emission order and agreement with logical lookup

`compat/verify/fori_visit.rs` imports `index/src/splice/{visit,plan}.rs`.
For a changed image, `Splice::emit` uses `visit` to pass the previous path,
output start ordinal and source to the piece writer. Given permission to
call the writer for each piece and state, the loop terminates. Success is
related to a sequence of successful transitions in slice order, starting
with the supplied state. An error must come from a transition following a
successful prefix. An empty plan returns the initial state.

The harness instantiates this driver with a writer that appends row IDs
and fails when a piece would exceed a row limit. Given the F55 partition
and bounded raw ranges, it succeeds exactly when the total fits. Otherwise
it reports the start of the piece containing the first over-limit row.
`projection` and `agree` connect the successful sequence to production
`plan::entry` at any ordinal in its covering piece, using a slice lookup.

This verifies the outer driver, not a trace of arbitrary callback side
effects. The row-ID writer is not the byte encoder. The actual closure's
path updates, offset and monitor writes, raw-run handling and subsequent
extension publication are not proved together here.

### F58 — split expansion across all original base slots

The F37 runner (`compat/verify/fori_rank.rs`) also imports `split/base.rs`.
`Index::expand_at` uses `base::scan` after checking the shared index and
loading the first named addition. The driver reads in original slot order,
skips deleted slots without consuming a replacement, and passes each
survivor and its optional replacement ordinal to the merge callback.
The callback retains the pending named addition for the next survivor.

The loop terminates. A failed read, overlapping marks or callback error
must follow a successful prefix. On success the replacement count equals
the number of set bits below the base length. F37 connects that count to
the seek boundary under the bitmap size and padding assumptions. With an
infallible ordinal reader and collecting callback the harness proves the
exact sequence of surviving slots and dense replacement indices, or the
first overlapping delete and replace marks.

The driver assumes the reader is callable for every base slot and the
callback accepts each state, row and optional ordinal. It does not prove
actual entry decoding, the callback's path inheritance and named addition
loop together, the trailing additions or the encoded result.

### F59 — bitmap writer length and marker groups

`compat/verify/fori_stream.rs` imports `index/src/bitmap/{stream,marker,slot}.rs`.
The split and file monitor writer trims only trailing zero words. Otherwise
the run encoder could include more words than the declared bit length
allows. The proof shows that trimming preserves every membership query.
`length` accepts the trimmed slice exactly when the length fits in a `u32`.
Using vstd's `u64::leading_zeros` specification, the harness proves that
the length is zero for an empty set and otherwise one past the highest set
bit. The trimmed words satisfy F19's capacity and padding check.

For a slice bounded by that capacity, `next` emits a maximal run of zeros
or ones followed by maximal literal words. An empty slice gives a zero
marker. Both scans terminate and nonempty input strictly shrinks. With
the correct remaining capacity, F19's `decode` accepts the marker exactly
when all literal bytes are available; it recovers the fill, run end and
exact byte span, leaving the following bytes untouched.

This checks the length and individual group boundaries, not the complete
serialization loop, big-endian byte conversion, allocation or backpatching
of the encoded word count and final marker index.

### F60 — complete bitmap serialization and reader acceptance

`compat/verify/fori_ewah.rs` imports `index/src/bitmap/{encode,stream,marker,
frame,expand}.rs`. The shared split and monitor writer calls `encode::write`
with native big-endian conversions. Assuming those conversions have their
usual byte values and allocation succeeds, the writer succeeds exactly when
F59's trimmed length fits the bit field. Rejection leaves the output unchanged.
Success preserves its existing prefix and appends a frame with the exact bit
length, encoded word count, marker and literal bytes, and final marker index.
Both counts are relative to the body after the eight-byte header. The empty
set still has one control word.

The loop invariant relates the emitted prefix to every valid encoding of the
remaining words. It bounds the encoded size by two words per consumed word
plus one for the empty case, so the count and trailer conversions cannot fail.
`read_back` checks F32's actual frame reader on that frame with a sufficient
bit limit. Induction over the groups proves F34's `fits` acceptance condition:
expanding each group reconstructs the corresponding trimmed prefix, and the
last position and padding match. This is not a proof of the native conversion
implementations, allocation, enclosing extension lengths or file publication.

### F61 — exact bitmap recovery and round trip (F60 runner)

`compat/verify/fori_ewah.rs` also imports `index/src/bitmap/decode.rs`.
The production reader `decode::bitmap` calls F32's frame reader and F33's
expansion loop. Given exact big-endian conversions, it succeeds exactly
when the frame and F34's `fits` checks pass. The contract specifies the
remaining bytes even on error. An excessive bit count stops after the two
header fields; a malformed group in a complete frame consumes that frame,
not a following bitmap.

For every accepted frame, the returned vector equals `unpack` of its body,
including explicit clean words. The proof works backwards through F33's
consumed groups: the output so far followed by expansion of the unread
bytes equals expansion of the original body. This also covers noncanonical
encodings that the writer would not produce.

`round_trip` calls both production functions with arbitrary conversions
satisfying the numerical contracts. Writing and reading succeeds exactly
when the trimmed bit count fits both the wire field and the supplied limit.
The result is the unique F59 trimmed prefix of the input, and any bytes
appended after the frame remain unread. Allocation must succeed. This does
not verify the native conversions or the enclosing split and monitor parsers.

### F62 — file monitor token and dirty bitmap boundaries

`compat/verify/fori_fsmn.rs` imports `index/src/bitmap/{fsmn,frame,decode,
expand,marker}.rs`. `Monitor::parse` calls `fsmn::parse` before copying the
version 2 token or formatting the version 1 timestamp. The parser borrows
exactly eight timestamp bytes or the bytes preceding the first NUL. Only a
complete version field other than 1 or 2 produces the unsupported-version
error. All other failures are malformed payloads.

Success requires the declared bitmap byte count to match the entire
remainder, F61 acceptance at the supplied entry limit, and consumption of
exactly one frame. These conditions and a valid token header also suffice.
The returned dirty words equal F61's expansion of that frame. The harness
shows that both token formats give the same bitmap boundary relative to
the size field, and that appending bytes to a complete bitmap is invalid
even if the declared byte count is increased to match.

This assumes a first-NUL search (`memchr`), exact native big-endian
conversions and successful allocation. It does not check timestamp decimal
formatting, the source of the entry count, the outer extension directory,
or whether a monitor's token is current.

### F63 — file monitor writer and payload round trip (F60 runner)

`compat/verify/fori_ewah.rs` also imports `index/src/bitmap/{extension,fsmn}.rs`.
`Monitor::write` calls `extension::write` with the current token and the
relocated dirty words. The writer appends `FSMN`, the payload size, version 2,
the exact token, a NUL, the bitmap size and the F60 frame. The outer size
excludes the tag and its own field; the inner size counts the frame in bytes.
Both are checked before conversion. Success preserves any existing prefix;
on failure the writer restores the original byte sequence.

F60 now exposes its size bound: at most 20 bytes plus 16 per trimmed word.
For NUL-free tokens within the 65,535-byte baseline limit and a trimmed bit
count fitting both `u32` and the supplied entry limit, the harness proves the
writer succeeds. It passes the appended payload to F62's production parser
and checks recovery of the exact opaque token and trimmed dirty words.
The size cap is a sufficient condition for this proof, not a new restriction
on tokens read from disk. F60 and F62's conversion, search and allocation
assumptions still apply. This does not establish the origin of the dirty
bits, outer index publication or rollback of filesystem writes.

### F64 — split-index named additions

`compat/verify/fori_additions.rs` imports `index/src/split/{additions,merge}.rs`.
`Index::expand_at` checks the replacement count against the delta length,
then calls `load` at that ordinal. It calls `drain` before each surviving
base row and once more without a stopping key after F58's scan.

Given a pending row from the reader or EOF, the loop consumes consecutive
ordinals whose comparison allows emission. It stops at EOF or retains the
first row that must follow the base row. A comparison, emission or next-read
error must follow a successful prefix. The caller discards the cursor and
partial output on error. The contract describes permitted callback results,
not a trace of side effects.

With an ordinal reader, collecting emitter and arbitrary path comparisons
and stages, the harness uses F31's `addition_first` to prove the exact
emitted interval. An equal path and stage at the stopping boundary yields
an error, not a replacement. After a successful stop, draining the tail
recovers all ordinals from the initial boundary to EOF exactly once. This
does not prove the supplied path comparisons or the bytes written by
`Plain::push`. F91 composes the drains across successive survivors.

### F65 — split writer traversal

`Changes::compare` calls `index/src/split/walk.rs` after `encode_split`
excludes linked inputs. The loop keeps one pending row per side. An addition
consumes only the logical row, a deletion only the original slot, and a
match both. If one input ends, every remaining row is an addition or every
remaining slot is a deletion. Each step decreases the total remaining length.

`compat/verify/fori_compare.rs` imports this loop, F40's `tally.rs` and
F31's `merge.rs`. Success gives a path of permitted reader, comparison and
emitter results from both starts to both ends. An error is a permitted
read or emission failure after a valid prefix, not a guarantee of rollback.
With ordinal readers and a collecting emitter the proof projects both inputs
back out of the edits in order, exactly once. For arbitrary path comparisons
and supplied stages, matched pairs increase strictly on both sides, have
equal stages and never use a previously deleted slot.

The proof does not check `Index::row`, the supplied path order or deletion
bitmap, metadata equality, or the side effects of the production emitter.
In particular it does not prove that serializing and expanding the edits
recovers the logical index.

### F66 — split rollover and delta framing

`Index::encode_split` uses `index/src/split/delta.rs` after F39 selects
whether to reuse a shared index. `resolve` preserves the entire comparison
result on reuse. Otherwise it clears both bitmaps, both row buffers and
both counters, and returns the fresh builder's identifier
and base together or propagates its error. `compat/verify/fori_rollover.rs`
composes this with F39 for a supplied comparison result. A comparison error
cannot authorize rollover. A tie with a positive threshold retains the base.

`payload` starts with the identifier and threads the deletion writer's
result into the replacement writer. Given exact frame appends, F30's
`parts` recovers the identifier and the two frames in order. `entries`
rejects a link length outside `u32` and otherwise emits `DIRC`, version,
total count, replacement bytes, addition bytes and the length-prefixed
`link` extension. The harness reads all three numeric fields with F32's
`field`. After rollover the link starts at byte 12 and both maps are empty.

This assumes successful allocation and native big-endian conversion. F67
instantiates the bitmap callback with the production codec. Neither proof
establishes that the supplied row bytes agree with their count or that the
builder returns the right checksum. Further extensions, the trailer and
publication are outside these proofs.

### F67 — split link bitmap pair round trip (F60 runner)

`compat/verify/fori_ewah.rs` calls F66's `delta::payload` with F60's
`encode::write` on the deletion and replacement vectors. It then calls
F30's `link::parts` and `link::maps` with F61's `decode::bitmap`, using the
same identifier width and one shared entry limit. This is the two-frame
form, not the identifier-only form also accepted by the reader.

The writer succeeds exactly when both independently trimmed bit lengths
fit `u32`. The identifier survives unchanged. The first frame leaves the
entire second frame and any extra bytes unread. Either length exceeding the
entry limit yields a read error. Otherwise the pair is accepted exactly
when there are no extra bytes, and each result equals its input without
trailing zero words. For every original slot, F20's `action` agrees before
and after encoding, including refusal when both maps mark that slot.

The proof assumes successful allocation and F60–61's native conversion
contracts. It does not prove identifier authenticity, that the caller passed
the correct base length, or the assignment of edits to the input vectors.

### F68 — split writer edit routing (F20 runner)

`Changes::compare` passes F65's edits to `index/src/split/record.rs`.
`route` sends additions to the named stream without touching either map.
A deletion marks only its original slot and emits no row. A match runs the
supplied change test: unchanged rows leave both maps intact, while changed
rows mark only the replacement map and select the logical row, not the old
one, for anonymous encoding.

`compat/verify/fori_slot.rs` calls `walk::compare` with arbitrary comparison
decisions, infallible readers of `u32` values and an emitter that calls
`route` with inequality. The harness independently records the expected
action for each original slot. Induction over the walk proves that each
mark meets F20's vector length bound. Both maps agree with the action
history after every successful prefix and have no bits beyond that prefix.
The walk cannot fail under these assumptions. At every base position,
`slot::action` returns the recorded keep, deletion or replacement decision,
never a conflict.

The history and reachability checks exist only in the harness. The proof
does not establish the semantics of `Entry` equality, comparison order,
encoding of selected rows or the resulting counters and checksum.

### F69 — split writer predecessor and counts

`Changes::compare` threads `index/src/split/emit.rs` state through F65's
walk. `start` has an empty predecessor and zero counts. `push` accepts
F68's selected row. An addition passes its name and the previous addition's
name to the writer, then borrows its own name as the next predecessor.
A replacement passes an empty path and empty predecessor without disturbing
the addition chain. A skipped row needs neither callback. The path slice
borrows the immutable logical index and does not survive the comparison.

`compat/verify/fori_split_emit.rs` checks the callback arguments and error
propagation, including writer failure before a possible count overflow.
With a successful writer and at most `u32::MAX` input events in any order,
the total counts all non-skipped rows, the rollover numerator counts only
additions, and the predecessor is the last added name or empty. The harness
calls F42's `compress::write` for the v4 name field. The shared prefix and
suffix reconstruct the addition's name; an anonymous replacement writes
exactly a zero strip count and a zero terminator.

These are callback contracts, not a trace of buffer writes. They do not
prove the caller's stream selection, the rest of the entry bytes, or a full
index round trip. A failed comparison discards its scratch buffers.

### F70 — complete index row serialization

`encode::entry_at` passes the entry fields to `index/src/row.rs::write`.
At any append offset the writer preserves the existing bytes and emits
F49's ten stat and mode words, the supplied object ID, F41/F47's flags
and the name. The flags record the **full** path length capped at 4095,
not the suffix length. The optional second word changes the header width
by two bytes. In v2/v3, F46 pads relative to this row's start with one
to eight zero bytes. In v4, F42 emits the biased strip count, unshared
suffix and one zero. A restart strips the entire predecessor.

`compat/verify/fori_row.rs` appends arbitrary following bytes, splits the
result at the proved boundaries and runs the production fixed-field readers.
It recovers the stat data, mode, ID, stage and stored flags, taking monitor
validity separately. The readers leave the name and all following bytes
untouched. The harness checks v4 path reconstruction and plain alignment.

This assumes a stage in 0–3, successful allocation and exact big-endian
conversion as in F49. The caller supplies the field values, ID width,
format, predecessor and restart decision. F73 connects the plain name reader.
This does not verify path validity, stream selection, checksums or whole-index
round trips.

### F71 — compressed name consumption (same F18 proof root)

`layout::compressed` uses F75 to call `index/src/layout/compressed.rs::read` before
appending anything to the name arena. For an arena within its limit, the
reader verifies the following decisions under a first-NUL search contract:

* F18's varint parser determines the cursor on overflow or truncation. A
  strip larger than the previous name is invalid and consumes no suffix.
* A missing terminator is invalid and leaves the suffix untouched. Otherwise
  the reader advances through the first NUL, even if expansion then fails.
* F17 checks the reconstructed length and previous span. Length overflow is
  invalid; a representable length beyond the remaining budget reports the
  storage limit before checking the previous span. F74 then checks the
  declared length. Success selects exactly the retained prefix of the last
  name and the suffix before the NUL.

`compat/verify/fori_varint.rs` proves a linear instance of the search
contract. It passes F42's output through `read` for NUL-free names, including
restarts and empty suffixes. Given the correct previous name at the end of
the arena and matching length bits, success is equivalent to fitting the
budget. The two selected
slices concatenate to the original path and arbitrary following bytes remain
unread. The proof assumes production `memchr` returns the first match. It
does not cover the subsequent arena copies, allocation, path validation or
block scheduling.

### F72 — plain name consumption (same F46 proof root)

`layout::plain` calls `index/src/layout/uncompressed.rs::read` with the
remaining input, low twelve flag bits and actual header width. For lengths
below 4095 the reader needs no delimiter search. At 4095 it uses F71's
first-zero contract and rejects both a missing zero and a first zero before
byte 4095. In either case F17 checks one through eight zero bytes up to the
next row boundary. Failure leaves the cursor unchanged. Success returns the
resolved length and skips exactly the path and padding.

`compat/verify/fori_plain.rs` connects F41's flags and F46's writer to this
reader. For NUL-free paths the borrowed bytes equal the original path and
all following bytes survive. Conversely, for arbitrary input and flag bits,
rewriting an accepted field at the same header width reproduces exactly the
consumed bytes. This is a framing property: a short declared length does
not establish that the bytes before the padding form a valid path.

The header and remaining input must fit together in `usize`. The caller
supplies the header width and production `memchr` is assumed to return the
first match. Allocation and validation of the whole row are not covered.

### F73 — index header scan and plain row recovery (same F70 proof root)

`Layout::read` calls `index/src/layout/header.rs::read` before choosing the
name format. It reads the stat words, mode, borrowed ID and flag words at
F70's offsets. The ID width plus 42 must fit in `usize`. For arbitrary
input the proof distinguishes three failure positions:

* A short primary header leaves the input untouched.
* A missing or partial extended word leaves the cursor immediately after
  the primary word, including any lone byte in the unread input.
* Unsupported extended bits consume both complete words before rejection.

Success leaves the first name byte, if present, and all following bytes
unread. The primary flag, not the value of the extended word, determines
whether the reader consumes that word.

`compat/verify/fori_row.rs` passes the entire emitted row and arbitrary
following bytes to the header reader. For plain rows it uses the actual
bytes consumed and the decoded length bits to call F72's reader. For a
NUL-free path, the borrowed name equals the input path and the final cursor
contains exactly the following bytes. F70's assumptions apply, along with
the first-zero search contract. This checks the field readers together,
not the enclosing scan loop, version selection, v4 arena updates, null-ID
classification or validation of path order.

### F74 — v4 row recovery and declared length (F18 and F70 proof roots)

`Layout::read` passes the low twelve bits from the primary flags to
`layout/compressed.rs::read`. After F71's range and budget checks, the
reader compares those bits with the **reconstructed** length capped at
4095. A mismatch is invalid even when the declared length matches the
suffix. It consumes through the suffix terminator but returns no parts to
append to the arena. A storage-limit failure still takes precedence.

`compat/verify/fori_row.rs` passes the remaining bytes and length from
F73's header reader directly to the compressed reader. The F18 and F70
harnesses share `compat/verify/varint_inverse.rs` to establish the strip
count and exact start of the suffix. For a NUL-free path and an arena
within budget with room for the predecessor, the next cursor contains
exactly the following bytes, even on a budget refusal. Success is equivalent
to fitting the reconstructed path in the remaining budget. The returned
slices concatenate to that path if the arena ends in the supplied previous
name. At a restart only its length must agree, not its contents.

F70's field and conversion assumptions and F71's first-zero contract apply.
F18 separately checks arbitrary incorrect length declarations on writer
output, including limit-error precedence. F75 covers arena growth.

### F75 — v4 name arena growth and span stability

`layout::compressed` uses `index/src/layout/arena.rs::expand` to read a
field and append its name. Starting within the storage limit, a failed read
leaves the arena unchanged and preserves F71/F74's error and cursor. On
success the returned span starts at the old arena length and ends at the
new length, within budget. The old bytes are unchanged. The appended bytes
are the preceding name minus the strip count, then the suffix up to (but
not including) the first NUL.

`compat/verify/fori_arena.rs` runs this production step over an arbitrary
sequence of name fields and declared lengths. Starting with no predecessor,
it checks that each successful step uses the last reconstructed name and
that all earlier spans still select their original bytes via `name::path`,
even after a subsequent failure. Empty names can share a start offset.

Production passes `Vec::extend_from_within` as the in-place prefix copier.
Its contract requires a valid source range and sufficient remaining budget;
it must append exactly that range. The harness verifies a bytewise instance,
not the standard library implementation. The suffix append is checked directly.
The first-zero search and successful allocation are assumed. The harness
supplies the field boundaries and threads the previous length; this does not
verify the surrounding `Layout::read` loop or its ordering checks. F76
checks the loop separately.

### F76 — sequential index row collection

`Layout::read` calls `index/src/layout/scan.rs::admit` before allocating
row storage. For a remaining slice of at most `u32::MAX` bytes and a hash
width that fits with the 42 fixed bytes, admission is equivalent to room
for the declared count times that minimum. The returned `u32` count is
exact. This bound alone does not guarantee enough space for the names.

`scan::collect` drives the production scan. Starting with empty rows,
each successful transition appends one row at the next ordinal, with no
predecessor at zero and the last appended row thereafter. The mutable
cursor passes from one transition to the next. Success requires exactly
the admitted count, even for an empty index. On error the returned error
and final cursor belong to the next read after the retained successful
prefix; no failing row is appended. The loop terminates assuming the
reader returns and allocation succeeds.

`compat/verify/fori_scan.rs` instantiates the driver with a reader that
checks the previous ordinal and consumes one token per row. It proves
exact values and untouched suffix on success, and distinguishes exhaustion
from a consumed invalid token at the first failure. Tokens are not a wire
format. The generic proof uses the reader's result and cursor contract,
not a trace of arbitrary side effects. It does not establish the real
closure's field boundaries, validation or auxiliary tables, or compose
F73–F75 across a complete index image. F77 and F78 compose the plain and
compressed field readers with this driver independently of the validation
closure.

### F77 — plain index row boundaries and object association

`compat/verify/fori_fields.rs` calls `scan::admit` and `scan::collect`
with a reader that runs `header::read`, `flags::expected`,
`uncompressed::read` and `name::path` on the same cursor. It verifies
big-endian conversion and first-NUL search witnesses for the native
callbacks. Inputs are arbitrary post-header slices of at most `u32::MAX`
bytes, a byte-sized object ID width and a declared row count.

On success the rows partition a prefix of the input in ordinal order.
Each interval starts at the preceding end, has positive length divisible
by eight and contains the recorded object ID at byte 40. The primary
flags determine whether the name starts after two or four flag bytes.
The full name length, sentinel rule and zero padding determine the next
boundary. The exact suffix is left unread. Looking up any recorded name
by its input-relative `u32` offset and length recovers those same bytes.
On a field error the completed rows partition the prefix preceding the
failing ordinal. Its cursor is the header reader's rejection position or
the start of a name field with no acceptable length and padding.

This is a composition of production functions, not verification of the
`Layout::read` closure itself. It does not check the initial image offset,
ordering, path validity, sparse flags, extension contents or v4. In
particular, short names are framed by length, not validated for internal
NULs here. Allocation is assumed to succeed.

### F78 — v4 row boundaries and predecessor chains (same F77 proof root)

`compat/verify/v4_fields.rs` runs `scan::admit` and `scan::collect` with
`header::read`, `flags::expected` and `compressed::read`. It reuses F77's
conversion and search witnesses. The input starts at the first row, is at
most `u32::MAX` bytes long and has a byte-sized object ID width. The count
and expanded storage budget are arbitrary.

For each completed row the proof relates the object ID and flags to the
current input, accounts for both header widths, and follows the strip
varint to the first NUL in the suffix. The next read starts immediately
after that NUL. The strip count cannot exceed the immediately preceding
name length, even when the arena contains longer names. Each reconstructed
name satisfies the declared length rule and the accumulated bytes fit the
budget. The resulting spans still select every earlier name, including
empty names and repeated paths. On a read error the proof identifies the
first failing ordinal and header or compressed field rejection cursor;
the completed prefix still satisfies the storage invariant.

The scan threads the arena length, not a second vector of bytes. Induction
shows that the logical concatenation of decoded paths satisfies F75's
`arena::step` at every successful transition. F75 separately checks the
actual append under its prefix-copy contract. This does not verify the
`Layout::read` closure, version selection, native callbacks, initial image
offset, path validation, stage ordering or extension contents. Allocation
is assumed to succeed.

### F79 — index header, checksum boundary and extension offsets

`Index::decode` uses `index/src/envelope.rs::read` to split the stored
checksum from the body before inspecting `DIRC`. The production reader
checks the signature, accepts versions 2 through 4 and reads the exact
big-endian entry count. A bad signature or incomplete version is invalid.
A complete unsupported version takes precedence over a truncated count.
Success leaves exactly the bytes from offset 12 up to the trailer for the
row and extension readers. This checks the stored trailer's position and
length, not its digest.

`compat/verify/fori_envelope.rs` passes the remaining size and count to
F76's `scan::admit` for bodies fitting `u32` and widths that fit with the
42 fixed bytes. For any consumed prefix of that post-header slice, the
first extension offset equals 12 plus the prefix length. The harness runs
F36's `sections::read` through `envelope::finish` on the remaining suffix.
Induction over its parse
shows that every retained range has its own matching tag and big-endian
length in the original image, including after skipped optional records.
F35's `dispatch::first` selects a matching payload after the rows and
before the trailer. Allocation is assumed to succeed. This does not prove
that the actual row scan picks a particular boundary, check payload
semantics or verify the enclosing `Index::decode` error mapping.

### F80 — from declared rows to extension payloads (F77 and F79 roots)

`Index::decode` passes the body length and the cursor left by `Layout::read`
to `index/src/envelope.rs::finish`. This production function computes the
absolute end of the rows and parses extensions with the same body length.
Given a cursor no longer than the body, its result is the exact F36 parse
or the same extension error. On success every retained payload lies after
the row boundary and within the body. F79 checks the matching wire headers.

`compat/verify/handoff.rs` starts with `envelope::read` and uses its
version, count and post-header bytes to run the F77 or F78 field scan.
The v4 budget is eight times the body length capped at `u32::MAX`.
For every successful field scan, the same suffix witnesses the completed
plain partition or compressed predecessor chain and feeds `finish`.
The image splits exactly into the 12-byte header, consumed row bytes,
extension input and stored trailer. A zero count always reaches the
extension parser at byte 12; its success is equivalent to acceptance of
that suffix. This proof uses byte-sized hash widths, bodies fitting `u32`
and the field readers' allocation and callback assumptions.

This checks the production components in sequence with the harness field
readers, not the `Layout::read` validation closure or `Index::decode` as a
whole. It does not imply that framing alone makes an index valid, verify
payload contents or authenticate the stored checksum.

### F81 — extension payload selection and monitor admission

`Index::extension` uses `index/src/metadata.rs::get` to return a checked
slice of the original image for the first matching tag. Missing tags and
out-of-bounds first ranges yield `None`; lookup does not fall through to a
later duplicate. `Index::decode` calls `metadata::monitor` to apply F29's
policy to the selected `link` and `sdir` before parsing a monitor.

`compat/verify/fori_metadata.rs` runs `envelope::read` and
`envelope::finish` and proves by induction that, for any known tag, the
selected bytes equal the first matching payload in the serialized extension
suffix. This holds across ignored optional records and repeated tags,
including an empty first payload. The proof assumes the consumed row length
and the unnamed and sparse flags are supplied correctly.

For a successfully framed suffix, absent required markers take precedence
over nonempty sparse metadata, which in turn takes precedence over a short
link. An admitted split index returns no monitor to parse, even if `FSMN`
precedes `link`. An admitted plain index selects exactly the first `FSMN`,
if present. This checks selection, not parsing that payload (F62), validating
the linked base, or applying dirty bits after expansion. It describes this
reader's policy, not another reader's behavior on duplicate extensions.

### F82 — compact component validation after directory reuse

`Layout::read` without directory ranges calls `layout/components.rs::scan`
on the tail after F28 prefix reuse. The production loop searches for NUL or
slash, checks each hit with F26 `validate::separator`, and returns the absolute
start of the final component and the resulting directory depth. Its contract
compares the loop with a byte-at-a-time walk. NUL or a slash starting an
empty component is malformed, even at depth 128. Only a slash after a
nonempty component at that depth gives the nesting-limit error. The first
error wins. An empty name or a final slash needs separate row policy checks.

`compat/verify/component_check.rs` proves that replacing everything after
the last completed directory preserves the walk up to that boundary. Given
the preceding path's successful result, calling `prefix::reuse` and scanning
the remaining tail gives exactly the same result as starting the new path at
byte zero. This covers both success and refusal. On success the new boundary
is zero or immediately after the last slash, with no NUL or slash remaining.
The empty initial path gives boundary and depth zero.

The proof assumes correct native prefix equality and first-hit search
(`memchr2`); the harness verifies a bytewise search witness. It does not
verify the range-building loop, ordering, sparse flags or the entire row
reader. Controls change the starting state, searched slice, hit handling,
error class, progress, result and depth passed after reuse.

### F83 — opening directory ranges and agreement with compact scans

After F27 closes unshared directories, `layout::directories` passes the
remaining path to `layout/ranges.rs::scan`. The production loop calls F26
`validate::separator` and F27 `stack::open`. On success it preserves the
existing directory table and active stack as prefixes. For every slash in
the tail, in byte order, it appends one record and pushes that record's
table index. Each record starts at the current row, has the total row count
as its provisional end and stores the absolute prefix length through the
slash, not the offset within the tail.

`compat/verify/fori_ranges.rs` proves that the new lengths increase strictly,
no slash is missed and the resulting stack still indexes the table. On the
same tail, initial offset and depth, F82 `components::scan` and the range
loop agree on success or the exact first error. On success the compact depth
is the final stack size and the compact boundary is the last new directory
length, or the initial offset if none opened.

This assumes a valid retained stack of depth at most 128, a path length
fitting `u32`, correct compact first-hit search and successful allocation.
It does not establish that the two readers chose the same starting prefix.
Failure can leave partial local records; the caller discards the failed
layout. Global directory ordering, final range membership and binary search
are separate obligations.

### F84 — active directories across rows (F83 root)

`compat/verify/ancestors.rs` composes the production F27 `stack::close`
and F83 `ranges::scan` calls from `layout::directories`. Starting with an
empty table and stack, each successful row leaves exactly one active table
index per slash in its path, in increasing prefix-length order. Every active
index is in bounds, its record still ends at the provisional row count and
the depth stays at most 128. This holds for arbitrary successive paths of
representable length and count, without assuming consecutive table indexes.

The `retained` lemma proves that the surviving stack covers the shared
prefix through the last retained slash. The `extended` lemma joins those
records to the new suffix records. Each previously active record keeps its
index, position on the stack and contents if its entire prefix matches.
Otherwise its exclusive end becomes the current row ordinal, even when a
new directory opens at the same byte length. A shorter next path cannot
share a prefix longer than itself.

The harness supplies a verified bytewise comparison in place of native
slice equality, which must give the same answer at these in-bounds previous
prefixes. It stops on the first failed component scan. This checks the
stack transition, not full row decoding, global path ordering, the absence
of later re-entry into a closed directory, or binary search of the table.

### F85 — completed directory intervals for sorted rows (F83 root)

`compat/verify/intervals.rs` extends F84's `ancestors::rows` proof over
production `stack::close` and `ranges::scan`. For any record in the final
table, `first < end <= count` and the stored length selects a slash-terminated
prefix of row `first`. If paths are in nondecreasing bytewise order, a row
belongs to `[first, end)` **if and only if** its path starts with that prefix.
Equal paths are allowed. This covers records still active at end of input
as well as those closed earlier.

The proof follows an arbitrary table index. Before a new record opens, the
preceding row, if present, cannot have its prefix. Every row in an open
range shares the prefix. The first nonmember closes the range and later
steps preserve the closed record. A separate byte-order lemma shows that
two matching paths cannot straddle a nonmember, ruling out both earlier
matches and later re-entry for sorted input.

F84's input and callback assumptions apply. Membership is conditional on
successful completion and sorted paths; this does not prove that the decoder
establishes that order, that the table itself is sorted for binary search,
or that a lookup finds the right record.

### F86 — strict directory table order (F83 root)

`compat/verify/directory_keys.rs` connects F85's exact intervals to the
production F25 `layout/bounds.rs::directory` comparison. After a successful
scan of nondecreasing byte paths, comparing any stored prefix to another
record's key gives the same ordering as comparing their table indexes.
The target omits its final slash; `directory` supplies it virtually. Thus
different records cannot compare equal, even with repeated input paths.

The proof follows two arbitrary records through F27 closure and F83 range
creation. Records first opened in the same row have increasing prefix
lengths. Otherwise the earlier opening row is outside the later record's
interval. By F85 it cannot already have the later prefix. Truncating those
two sorted paths to their respective directory lengths therefore preserves
strict order, including the case where one directory contains the other.
Comparing the names without their slashes would not suffice: `a-/` sorts
before `a/` even though `a-` sorts after `a`.

The harness verifies a bytewise comparison witness for the native slice
comparison and uses the actual directory comparator in both directions.
F84–85 assumptions apply. This establishes table order, not the enclosing
binary search, fallback for missing directories, or decoder row ordering.

### F87 — directory hits and row insertion points (F25 root)

For a nonempty normalized directory, `Layout::directory` passes the native
table search result and two lazy row searches to `layout/lookup.rs::range`.
An in-bounds hit returns the stored half-open range without calling either
search. Otherwise the start comes from partitioning **rows**, not from the
insertion index in the directory table. With a nonempty table a miss gives
an empty range there. With no table, a second partition on the remaining
rows supplies the width, not the absolute end.

`compat/verify/fori_bounds.rs` proves that F25's actual predicates partition
nondecreasing byte paths: names less than the virtual slash key form an
initial segment, then names beginning with the key form an initial segment
of the remainder. This includes equal paths and a row equal to the key.
Given the standard library's partition points, the harness proves both
directions of membership for an arbitrary row and the insertion point for
an empty result. It also checks that a stored hit requires no callable
fallback and a nonempty table miss requires no callable width search.

The proof assumes valid spans, native slice comparisons and searches, a
correct stored range on a hit and no matching rows on a nonempty table
miss. F85 and F86 check record membership and table order separately. The
proof does not cover normalization, the root shortcut or the standard
library implementations. F88 discharges the full-table membership and
completeness assumptions for successful scans of sorted paths.

### F88 — complete directory keys and lookup membership (F83 root)

`compat/verify/coverage.rs` follows every successful `stack::close` and
`ranges::scan` step in `ancestors::rows`. Every slash in every processed
path has a table record whose key is the prefix through that slash. For the
new row, the active stack supplies the record and its interval history ties
the opening path to this row. For earlier rows, a close may change the end
but neither the opening row nor the key length. This preserves even keys
whose whole ancestor chain was popped.

For any nonempty slash-terminated byte key, the completed table contains
the key **if and only if** some row starts with it. This equivalence does
not require sorting. `find` witnesses the equality part of the search
contract with F86's verified `bounds::directory` probe. `select` accepts
any result satisfying that contract, including an arbitrary insertion slot
on a miss. It calls production `lookup::range` and checks bounds and
nonemptiness. For nondecreasing paths, membership of any row in the result
is equivalent to the row starting with the key. A miss returns an empty
range at the supplied row cut, even if the entire full table is empty.

The witness is linear and proof-only. Production still uses native binary
search, slice comparisons and path extraction. F87 checks the row cuts and
compact fallback separately. The zero width in F88 is for a complete table
with no records, not a compact layout with omitted records. As in F84–86,
these claims concern a successful full scan of supplied paths, not index
admission, normalization or search library internals.

### F89 — global row order from adjacent comparisons (F83 root)

`compat/verify/row_order.rs` connects the order check in `Layout::read`
to the `intervals::sorted` predicate used by F85–88. `pair` calls production
`layout/prefix.rs::reuse` with a verified bytewise equality callback. For
any saved length within the preceding path, a retained prefix is shared
and a mismatch restarts comparison at zero. Removing the shared prefix
preserves strict byte order in both directions and equality. The harness
feeds the resulting tail comparison to production `validate::ordered`.

`scan` accepts exactly when every earlier/later pair is in order. Paths
are nondecreasing, and equal nonempty names have strictly increasing
nonzero stages, even for nonadjacent rows. Empty split replacement names
may repeat without a stage constraint but cannot follow a named row.
`agree` shows that zero saved lengths and any admissible compact lengths
agree on success or the first offending ordinal. Stage extraction uses
the production flag decoder, not a comparison of entire flag words.

This is a composition proof over supplied paths, flags and saved lengths.
The loop and empty-name branch are harness witnesses; the native slice
operations, `Layout::read` closure, source of saved lengths, split link
admission, sparse overlap and precedence of other parse failures are not
proved here. A successful ordering check alone does not admit an index.

### F90 — sparse directory exclusion and marker admission (F83 root)

`compat/verify/sparse_rows.rs` uses F89's ordering result and the actual
`layout/validate.rs::{stage,sparse}` and `layout/prefix.rs::overlap`
predicates. A slash-terminated row must have tree mode, skip-worktree
and stage zero. A non-tree row must not end in a slash. The harness
checks a prefix against a global condition: no later row starts with
any earlier tree's name. Checking only the preceding name suffices:
if a later row matched an older tree, sorted order would force the
intervening row to match it too. The proof also rules out an earlier
match, so a collapsed directory is its own only matching row.

The sparse scan succeeds exactly for legal rows with no such overlap.
On refusal it identifies the first invalid prefix. Its two summary bits
record whether **any** row was unnamed or a tree, even after unrelated
files. Passing them to production `extension::admit` requires a `link`
for unnamed rows and `sdir` for trees. Any supplied link must be at least
the hash width; any supplied sparse marker must be empty. This matches
the marker requirement in Git's `Documentation/gitformat-index.adoc`.

The harness uses separate passes on supplied fields, paths and extension
payloads. It proves the sparse policy after ordering, not the interleaved
parser's error precedence, the native prefix comparison, extension lookup,
shared-base expansion or the contents of the referenced tree.

### F91 — named additions across split-index survivors (F64 root)

`compat/verify/survivors.rs` passes one pending cursor through F64's
`step` for every surviving base row, then through `finish` at EOF. Both
call production `split/additions.rs::drain`; `step` uses the production
`split/merge.rs::addition_first` comparison. The harness records the
absolute pending ordinal just before emitting each survivor. Equal cuts
mean the same named addition waited across multiple survivors.

For ordered inputs, success is equivalent to the absence of a cross-stream
path-and-stage tie. Every named ordinal from the replacement boundary to
EOF appears once in order. The cuts are nondecreasing and characterize
**all** comparisons: an addition precedes a survivor exactly when its
ordinal is below that survivor's cut. On a tie the harness identifies the
first conflicting survivor and the first equal addition for that row.

`ranks` proves the comparison conditions from strictly increasing key
streams and supplied comparisons that reflect common path ranks and
stages. The survivor keys must reflect replacements, not stale base stages.
The comparison matrix, ordinal reader, cuts and collector are proof-only.
F58 checks how base slots survive; F92 connects them to these cuts.
This does not prove native
path comparison, the enclosing callback wiring, ordering of an arbitrary
malformed replacement stream, output bytes or final index admission.

### F92 — split-index output origins (F64 root)

`compat/verify/origins.rs` runs production `split/base.rs::scan` with an
ordinal reader. Its result contains each undeleted original slot in order,
paired with the rank of its replacement when marked. Conflicting marks
in the scanned range prevent success. Every replacement ordinal is below
the returned count. After checking that count against the delta length,
`resolve` uses production `bitmap/slot.rs::inherited`: a replacement must
have an empty name, retains the original path and supplies the new stage.
The original path comparisons and effective stages feed F91's `walk`,
starting named additions at the count returned by `scan`.

For a successful merge with representable length, `locate` checks any
output ordinal. Survivor `j` occupies `j + (cuts[j] - count)`. Between
survivors the output comes from the named suffix: subtracting the number
of preceding survivors gives the index into F91's emitted additions. Its
comparison with every survivor agrees with its position. The proof covers
empty input, consecutive survivors at the same cut and trailing additions.

The harness materializes the projections separately; production streams
them through a callback. It assumes F91's comparison conditions on the
effective keys and uses the scanned replacement count (F58 relates it to
population for padded bitmaps). It checks logical origins, not native path
comparison, callback wiring, object bytes, error precedence across passes,
`Plain::push` serialization or admission of the resulting index.

### F93 — serialize the expanded split-index rows (F70 root)

`Plain::push` passes each merged entry to `index/src/split/expand.rs::append`.
The previous name borrows from the immutable base or delta index instead of
copying every v4 name into a scratch buffer. This is the **merged** sequence:
base rows, inherited replacement paths and named additions all advance it.
It differs from the delta writer in F69, where replacements are anonymous.

`compat/verify/fori_row.rs` imports the production expansion helper,
`split/merge.rs::header` and F70's `row::write`. For valid stages, an empty
name or exhausted row count leaves the builder unchanged. Each accepted
entry increments the count once and appends the exact header and name
fields without disturbing earlier bytes. Version 2 promotes to 3 on the
first intent-to-add or skip-worktree row. Only version 4 compresses, using
the immediately preceding merged name and no block restart.

`expanded_rows.rs` checks arbitrary supplied streams starting at count zero
with an empty predecessor and versions 2–4. Ghost endpoints partition the
appended bytes into the fields for each row. On failure the ordinal is the
first empty path or the first row beyond the count limit. The proof assumes
allocation succeeds and inputs remain available. It does not establish the
selection of the input stream, validation of path contents, final DIRC
backpatch, extension forwarding, checksum or reparse.

### F94 — finish the expanded split-index body (F70 root)

`Index::expand_at` uses `split/expand.rs::start` and `finish` around F93.
The initial builder has a twelve-byte DIRC header, the requested version,
zero rows and an empty predecessor. `finish` checks the consumed replacement
count against the expected count, not the merged row count. A mismatch or a
short header leaves the bytes unchanged. On success it patches the version
and merged count with `stat_words::bytes`, preserves the signature and all
row bytes, and calls `split/forward.rs::copy::<true>` at the old end.

`compat/verify/expanded_rows.rs` feeds the builder through F93, using the
extension ranges returned by `sections::read` on a supplied source interval.
For successfully serialized streams, each field remains at its original
endpoints after the backpatch. Immediately after the last endpoint (byte 12
for zero rows) come exactly the recorded extensions in order, except `link`,
`IEOT` and `EOIE`. F35 skips unknown optional tags before forwarding.
Appending arbitrary trailer bytes and calling the real
`envelope::read` with their width recovers the promoted version, merged
count, body, post-header slice and trailer. This checks framing, not the
hash algorithm, row or extension reparse, or how the caller selects the
source interval, replacement counts and merged input stream. As in F93,
allocation is assumed to succeed.

### F95 — reparse forwarded split-index extensions (F38 root)

`compat/verify/reparsed.rs` checks the extension reparse left open in F94.
It calls production `sections::read`, `split/forward.rs::copy` and
`sections::read` again, starting at the end of an arbitrary destination
prefix. A successfully parsed source interval suffices. Bounds alone would
not: each recorded range must actually follow a header carrying its tag
and the exact payload length. `headers` derives that from F36's parser.

For either forwarding mode, `replay` proves that parsing the copied suffix
succeeds and returns exactly the ordered tag and payload pairs retained by
F38. This includes zero-length payloads and repeated tags. The destination
ranges refer to the new buffer, not the old absolute offsets. F35 already
skips unknown optional extensions. Both modes discard `IEOT` and `EOIE`;
only expansion also drops `link`. The proof covers the copied suffix, not
any fresh `link` the split writer puts in the destination prefix.

For every queried tag, production `metadata::get` on the reparsed records
returns the original first payload by value, or absence for a dropped tag.
This assumes successful allocation and the supplied extension boundaries.
It does not locate those boundaries by decoding rows, validate extension
contents, or check the checksum or enclosing split-index callbacks.

### F96 — recover the extension boundary from expanded rows (F70 root)

F94 supplies a finished body with ghost endpoints for each row. F96 passes
that body and an arbitrary trailer through production `envelope::read`.
`compat/verify/expanded_rows.rs::scan` starts with the returned post-header
slice, uses the decoded count and version, and passes the actual remaining
slice from one row to the next. For NUL-free supplied paths the final slice
is exactly F38's retained extension bytes, including when there are no rows.
This is the slice whose reparse F95 checks separately.

`advance` uses F70's `recover` to check the production header decoder against
the supplied entry. F70's plain and v4 name checks now return the cursor from
`layout/uncompressed.rs::read` or `layout/compressed.rs::read`. Their expected
field and following bytes are ghost arguments. The readers do not get the
expected row endpoint. Each returned slice starts at the next ghost endpoint,
including saturated lengths, repeated paths, extended flags and v2 promotion.
The proof assumes the same exact big-endian decoder and first-NUL finder as
F70, valid stages, the supplied ID widths and successful allocation.

This is a cursor theorem, not proof that the complete layout accepts the
image. The harness supplies the preceding merged path as the v4 history and
uses a maximal local budget. Even a length-budget error after a well-formed
v4 field leaves the cursor after its NUL. Actual cumulative arena admission,
path and order validation, input selection, callbacks and checksum checking
are outside this result. F94's framing checks still apply without the NUL-free
path assumption.

### F97 — cumulative v4 arena round trip (F75 root)

`compat/verify/arena_roundtrip.rs` starts with an empty arena and threads
its actual length and the preceding returned span length through production
`layout/arena.rs::expand`. Each name field comes from `compress.rs::write`
with the preceding original path, a supplied restart bit and arbitrary
following bytes. The harness supplies the full path length capped at 4095,
not the compressed suffix length. The F74 varint inverse and first-NUL
contract establish that the cursor leaves exactly those following bytes,
even for the first field over budget.

For NUL-free paths, every prefix fits exactly when the sum of its **full**
path lengths is at most the supplied limit. The returned arena contains the
concatenated originals for the longest fitting prefix. `name::path` reads
each successful span back, and `at` proves its bytes remain intact even if
a later field fails. An over-budget field returns `Failure::Limit` without
appending a partial path. Repeated names, empty names, multibyte strips and
restarts obey the same bound.

Allocation is assumed to succeed. As in F75, a verified bytewise copy
instantiates the contract for native `Vec::extend_from_within`. F97 checks
name fields, not intervening headers or the entire layout. F96 checks the
row cursor separately. `Layout::read` supplies the smaller of eight times
the body size and the 32-bit maximum; a regression checks exact fit and one
byte over in both full and compact layouts. The proof takes the limit as an
input and does not prove that every expanded split index fits it.

### F98 — body budget and compact row coordinates (F75 root)

`Layout::read` uses `layout/storage.rs::budget` before admitting the row
count. It rejects a body larger than `u32::MAX`; otherwise the v4 arena
limit is exactly the smaller of eight times the body length and `u32::MAX`.
`storage::span` stores the fixed-field offset, name start, full length and
both flag words without loss when the offset and name end fit in 32 bits.
`Span::path` and `Span::entry` use `storage::path` and `storage::fields`.
They check the name and fixed-field ranges against their respective buffers.
The ID always comes from the body, even when v4 names use a separate arena.

`compat/verify/arena_roundtrip.rs::image` uses `envelope::read` to exclude
the trailer. For F97's supplied v4 fields and a matching count, each prefix
fits exactly when its full name bytes fit both the eightfold body budget
and the 32-bit cap. For an accepted ordinal its cumulative start and length
therefore fit the stored representation. For plain fields, `name::next`
acceptance bounds the supplied name length after the flag words. `project`
checks that looking up a successfully split row through the stored offset
recovers the same stat bytes, ID, flag words and remaining slice, and that
the stored name selects the original range.

The proof takes the row ordinal and corresponding disk offset as inputs.
It does not prove their association, derive the v4 field stream from this
body, or validate stat semantics, path contents or the checksum. The limit
is an admission policy, not a guarantee that all Git indexes fit.

### F99 — associate v4 ordinals with stored IDs and names (F77 root)

`compat/verify/v4_fields.rs::image` starts from `envelope::read` and the
production F98 body budget. On a successful F78 field scan, `locate` derives
the fixed-field offset for any in-range ordinal from the cursor before that
read. The first row starts at byte 12. Each row ends immediately after its
suffix NUL, at the next row's start or the final unread slice. No disk
offset or separate v4 name stream is supplied by the caller.

`build` replays those same measured fields through production `arena::expand`
with the preceding measured length, the decoded length bits and the original
budget. Every replay succeeds, returns the recorded span and remaining bytes,
and builds exactly the concatenation of reconstructed paths. `project` calls
`storage::span`, `storage::fields` and `storage::path`. The stored offset
selects the original stat bytes, object ID and both flag words, and the name
range selects that ordinal's reconstructed path in the completed arena.

Only the harness uses a second pass. Production still fills the arena while
scanning. The result assumes successful allocation, F75's prefix-copy contract
and F77's word and first-NUL witnesses. It checks field decoding and storage,
not the enclosing `Layout::read` closure, component or order validation,
checksum verification, or the semantic interpretation of stat bytes. F98's
plain-row projection still takes an offset as input.

### F100 — project plain rows from absolute body offsets (F77 root)

`compat/verify/plain_projection.rs::image` checks v2 and v3 images accepted
by `envelope::read`, `storage::budget` and the F77 field scan. `locate`
translates the row-relative partition into absolute offsets in the body,
including the twelve-byte header. `separate` proves that an earlier row's
padding ends no later than any later row's start. An empty scan leaves the
cursor at byte 12. No disk or name offset is supplied by the caller.

For any in-range ordinal, `project` reads the header again at that offset,
constructs the production `storage::span` and checks `storage::fields` and
`storage::path` against the scanned ID and path. `stat_words::read` recovers
the same nine stat words and mode. `flags::decode` preserves the supplied
monitor-valid bit and interprets the primary and extended bits. `name::next`
consumes the row-relative padding and returns exactly the next row or the
extension suffix. If `envelope::finish` succeeds, the name ends before the
cut and before every recorded extension header.

The second read is proof-only. This uses F77's word and search witnesses,
not the enclosing layout callback or the native object-ID constructor. It
does not validate path order, monitor evidence, modes or checksums. As in
F99, the body and its declared rows come from the same input image.

### F101 — extension errors and monitor validity (F81 root)

`compat/verify/monitor_admission.rs` composes `envelope::finish`, F81's
`metadata::monitor` selection, `bitmap/fsmn.rs::parse` and `bitmap/slot.rs::set`.
The proof starts with the production envelope and a supplied row cut and
layout flags. A framing failure takes precedence over metadata and monitor
errors. `later` proves that prepending any completely framed sequence cannot
change a failing suffix's framing error, even when that prefix contains an
unsupported monitor version or invalid sparse metadata.

On a framed suffix, required markers, sparse payloads and link width are
checked before interpreting the first `FSMN`. An admitted link defers the
monitor; a missing monitor is distinct from one with no dirty bits. Otherwise
the selected payload and the envelope's entry count determine the result.
An unsupported version is distinguished from a malformed token, size or
bitmap. On success the token bytes match F62 and the monitor-valid bit at
any queried row is the complement of the corresponding bit in F61's unpacked
words. Later duplicate payloads cannot supply a fallback.

The harness checks this composition, not the enclosing `Index::decode` or
`Index::row` methods. It assumes the F81 row cut and layout flags, F62's
first-NUL and big-endian callbacks, and successful allocation. It does not
check timestamp formatting, filesystem freshness or post-expansion remapping.

### F102 — first compact row validation failure (F82 root)

`compat/verify/row_validation.rs` checks an arbitrary sequence of decoded
paths, primary and extended flags, and modes. Starting with an empty
predecessor, it threads the saved directory boundary, depth and cumulative
sparse flag through successful rows. The result is either the first
failing ordinal and check, with every earlier row accepted, or success
with the sparse flag set exactly when a tree occurred.

On each row, an empty name after a named row or a bad path/stage order
wins over component errors. F82's component scan then distinguishes a bad
separator from excessive depth. Only after that do sparse overlap and the
current row's tree constraints matter. These are check locations, not six
distinct public diagnostics. The harness calls production `validate::ordered`,
`prefix::reuse`, `components::scan`, `prefix::overlap`, `validate::stage`
and `validate::sparse`. It compares the result with a specification that
walks each full path from byte zero and derives prior tree presence from
the input prefix, not from the cached state.

A verified common-prefix loop supplies the full-path ordering, prefix match
and descendant test. It does not verify native slice routines or their
wiring in `Layout::read`. This composition starts after field decoding and
excludes failures in reading later fields, allocation, full directory-table
construction and extension admission.

### F103 — interleaved plain field and compact validation errors (F82 root)

`compat/verify/plain_validation.rs` starts at the first v2 or v3 row with
a supplied count and byte-sized object ID width. Production `scan::admit`
rejects an impossible minimum size without advancing the cursor. Otherwise
the harness calls `header::read`, `flags::expected`, `uncompressed::read`
and `name::path` before applying F102's `step` to the decoded path, mode
and both flag words. It uses verified big-endian and first-NUL witnesses.

A sequence of proof-only states records the unread bytes, predecessor and
sparse flag. Each transition consumes one complete field, including its
row-relative padding, and accepts that row under the full-path policy.
Success accounts for exactly the declared count. On failure, the reported
ordinal counts only accepted rows. A header failure leaves F73's partial
cursor, a name failure leaves the first name byte unread, and a validation
failure consumes the entire offending row but nothing from its successor.
A later field error cannot override an earlier policy failure.

The input is at most `u32::MAX` bytes and the initial predecessor is empty.
This checks the composition of production helpers, not `Layout::read`'s
closure or the `scan::collect` driver here. It excludes the envelope,
allocation, v4 expansion, full directory ranges and extension admission.

### F104 — interleaved v4 expansion and compact validation (F82 root)

`compat/verify/v4_validation.rs` starts with an empty arena, an empty
predecessor and a supplied expansion limit. After `scan::admit`, each
iteration reads the production header and calls `arena::expand` with the
last accepted length, not the arena length. After the append it borrows
both paths again with `name::path`. F102's `step` checks the prior flags,
new fields and reconstructed bytes before the next header can be read.

The proof records the unread slice, arena contents and last accepted row's
length, flags, directory boundary, depth and cumulative sparse state. Each
successful transition preserves earlier names and adds exactly one accepted
path. A refusal identifies the number of accepted rows and the first failed
check. Header errors leave the arena unchanged. Name errors follow F75's
cursor and budget rules without appending. A policy error leaves the cursor
after the complete field and the rejected path in the transient arena, but
that row is not an accepted predecessor. The enclosing reader discards the
failed layout; this is not a claim of rollback.

As in F103, the row region is at most `u32::MAX` bytes and the count and
byte-sized ID width are supplied. This uses F75's prefix-copy contract and
verified word and first-NUL witnesses. It does not verify allocation, the
native copy, `Layout::read` callback wiring, full ranges or extensions.

### F105 — plain validation through the production row driver (F82 root)

`compat/verify/plain_driver.rs` passes F103's interleaved field and policy
reader to `layout/scan.rs::collect` through a checked adapter. `trace` uses
the driver's callback history to prove that the stored records are exactly
an accepted prefix. For every collected ordinal, the record starts where
the preceding one ended, its decoded fields match those bytes and its
policy checks use the immediately preceding accepted row and cumulative
sparse flag. These properties hold for the retained prefix on error too.

Success accounts for the admitted count and leaves the last row's unread
suffix, or the entire input at count zero. A failure reports the next
ordinal, with no record appended for it. Its starting cursor follows the
last accepted row. Its final cursor and reason satisfy F103's header, name
or validation failure contract.

The generic driver requires a callable reader even for predecessor states
that cannot occur in a scan. The proof adapter rescans the previous path
to check its saved directory boundary and depth. Induction shows that the
adapter's invalid-state exit is unreachable. Production does not rescan.
The input bounds and witnesses are F103's. This verifies the actual driver
with the proof adapter, not `Layout::read`'s enclosing closure, allocation,
full directory ranges or the mutable v4 arena.

### F106 — v4 validation with an owned driver cursor (F82 root)

`layout/scan.rs::collect` now takes a `Clone` rather than `Copy` cursor.
The pre-read snapshot is a verified ghost value. The production loop
neither clones the cursor nor copies the arena. The stale-cursor and
error-rollback controls clone the cursor in deliberately broken copies.

`compat/verify/v4_validation.rs::driver` passes the unread slice and a
single owned `Vec<u8>` through the production collector. The callback
uses F104's interleaved reader, with a checked bytewise prefix copy.
As in F105, it rechecks predecessor state for arbitrary callback inputs;
`trace` proves the invalid-state exit unreachable from the empty arena.
Each accepted record carries its ordinal and a contiguous arena span.
Later appends preserve earlier paths and their directory boundary and
depth. On success an arbitrary stored span can be read with `name::path`.

The successful prefix satisfies F104's transition chain. On error the
next ordinal, remaining input and transient arena satisfy its first-error
contract. A policy failure can leave the rejected path in the arena but
never adds its record. The supplied width, count and budget, input bound
and allocation assumptions are F104's. This verifies the driver with a
checked adapter, not the enclosing `Layout::read` closure (which captures
its arena), native prefix copying, full directory ranges or extensions.

### F107 — named additions inside the split base walk (F64 root)

`compat/verify/streaming.rs` calls production `split/base.rs::scan` with
an adapter that runs F64's `step` inside each surviving slot callback.
That calls `split/additions.rs::drain` and `split/merge.rs::addition_first`.
The adapter passes the same pending addition from one callback to the
next. It checks replacement names with `bitmap/slot.rs::inherited` and
compares against the replacement stage, not the original one. Deleted
slots consume neither replacements nor additions.

`trace` relates every successful callback prefix to F92's original slot
and dense replacement ordinals. The cut recorded for each survivor is
the first unconsumed delta ordinal. Under F91's monotonicity conditions,
every earlier named addition sorts before that survivor and every later
one, including the cut itself if present, sorts after it. The final drain
completes the named suffix exactly once in ordinal order. Success is
equivalent to no cross-stream tie. An error identifies the first tied
addition at the first conflicting survivor, not a generic scan failure.

This assumes disjoint marks over the base, an exact replacement count
within the delta, anonymous replacements, successful ordinal reads and
allocation, and supplied path comparisons satisfying the stated order
conditions. The proof records sources and cuts instead of writing bytes.
It does not verify the capturing closure in `Index::expand_at`, actual
path comparisons, row serialization, or acceptance by the final parser.

### F108 — split source selection through serialized rows (F64 root)

`compat/verify/merged_bytes.rs` takes the successful F107 callback
history (survivors, cuts and named ordinals) and replays it in output
order. F92's `locate` identifies each source. `materialize` preserves all
fields of a kept or added entry. A replacement takes the original name
through `bitmap/slot.rs::inherited`, but the replacement stage, object
ID, mode, stat and flags all come from the dense delta ordinal.

`write` uses production `split/expand.rs::start` and `append`, which calls
`row.rs::write`. The recursive `history` starts with a twelve-byte DIRC
header and an empty predecessor. Each append preserves every previous
byte and writes the selected fields under the F70 wire contracts. A v4
name uses the immediately preceding merged path, even across a change of
source. The count is the number of surviving slots plus the named suffix.

In addition to F107's assumptions, the input payload arrays correspond by
ordinal to their key arrays, stages fit two bits, base and addition names
are nonempty, the version is 2–4 and the merged count fits `u32`. This is
a proof-only replay, not the capturing `Index::expand_at` closure. The
result precedes the header patch, extensions and checksum. F94–96 cover
separate finishing and recovery steps under their own assumptions.

### F109 — preserve split source history through the header patch (F64 root)

`compat/verify/merged_bytes.rs` now passes the F108 builder to production
`split/expand.rs::finish` after `sections.rs::read` accepts a supplied
extension interval. `header` derives the DIRC signature and minimum size
from the empty history and every subsequent append. `patch` works back
through the selected rows. For each one, `unchanged` separates the patched
header from the row prefix, fixed fields and name. Rebuilding the history
with those same sources preserves even the previous path used at each v4
boundary. This also covers an empty result with the cut at byte twelve.

The expected replacement count is the named suffix's starting ordinal.
The count written to the header is instead the number of surviving slots
plus named additions. Version 2 may become 3; versions 3 and 4 stay fixed.
The suffix beginning at the pre-finish length is exactly `forward::kept`
in expansion mode, excluding `link`, `IEOT` and `EOIE`. F64 and F70 share
`expanded_envelope.rs::recover_body`, which appends an arbitrary trailer
and calls `envelope.rs::read`. The decoded row region contains the same
patched history after accounting for the twelve-byte header, followed
by that suffix and no trailer bytes.

F108's input and replay assumptions still apply. The extension interval
is supplied, not derived from the source row decoder. F110 checks the
destination extension table. Neither proof verifies the checksum or the
capturing expansion closure.

### F110 — reparse the expansion at the recovered cut (F64 and F38 roots)

`compat/verify/merged_bytes.rs::extensions` takes F109's decoded body,
row region and pre-finish length. The row region starts twelve bytes into
the body. Subtracting twelve from the cut selects the unread extension
suffix there, but production `envelope::finish` needs the **whole body
length** to reconstruct absolute payload offsets. The result must be a
success with the same cut, even when no merged rows or no extensions
survive. Neither the checksum trailer nor the source's offsets contribute
to the new coordinates.

F38 and F64 share `compat/verify/reparsed.rs::destination`. It derives
header validity from the accepted source parse and replays the retained
records in order. In addition to F95's tag and payload equality, `packed`
proves that the first header starts at the cut, each following header
starts exactly at the preceding payload end and the final payload ends
at the body boundary. An empty table means the cut equals the body length.
The source table need not be contiguous: production `dispatch::record`
skips unknown optional tags, and expansion also removes `link`, `IEOT`
and `EOIE`. A header-shaped byte sequence inside a payload is not a record.

`preserved` connects those records to the first matching value. For an
arbitrary tag, production `metadata::get` on the destination body returns
the same first payload as on the source or no value for a removed tag.
An empty first payload still wins over later nonempty occurrences. The
regression checks the public lookup on checksummed images with and without
a surviving extended row, duplicate tags and gaps in the source table.

F110 by itself uses the writer's cut. F96 checks row cursor advancement
separately for supplied logical rows. F111 connects the recovered history
to this extension reader without supplying a list of destination rows.

### F111 — consume the merged count before reading extensions (F64 root)

`compat/verify/merged_bytes.rs::scan` starts with the entire row region
returned by `envelope::read`. Its executable inputs are that slice, the
recovered count, the object ID width and whether the recovered version
is 4. It receives neither an executable offset table nor the expected
extension boundary. `peel` takes the last witness out of F109's patched
history. `split_tail` shows that the shorter history is followed by the
last row **and** the original unread suffix. Induction on the count
therefore leaves the reader at the beginning of that row, even when
several successive stages have the same name. Count zero consumes nothing.

For each witness `selected_field` derives the name and ID constraints
from the base or delta entry. An anonymous update has the base path but
the replacement's ID and metadata. `compat/verify/merged_reader.rs` calls
production `layout/header.rs::read`, `flags::decode` and `flags::expected`.
It checks stat data, mode, ID, stage, assume-valid, skip-worktree and
intent-to-add against that witness. The header reader's actual consumption
determines the alignment argument to `layout/uncompressed.rs::read`.
For v4, `layout/compressed.rs::read` gets the previous **decoded** length;
F18's varint inverse and the first NUL identify the suffix. The retained
prefix and suffix reconstruct the selected name. Only ghost arguments
carry the expected field, path and following bytes.

The final cursor must equal all and only the retained extension bytes.
F110 calls `envelope::finish` with that cursor and must recover the same
absolute cut. The regression checks seven rows from two replacements,
four additions and three surviving base slots, then reads the relocated
extensions. The replacement count is not the number of rows to decode.

The scan assumes F108's inputs, a common ID width fitting `u8`, and
NUL-free input paths each at most half `usize::MAX`. That last bound lets
the v4 field reader use the preceding path length as local arena usage
without overflow. Omitting the width keeps F110's unconditional framing
check. The recursive driver and checked bytewise word and NUL callbacks
are proof harnesses, not the production loop or native callbacks. This
does not establish cumulative arena admission, path policy, checksum or
extension payload validity, monitor freshness, or the enclosing parser
and expansion closures.

### F112 — charge the merged v4 names against the recovered body (F64 root)

A split index and its base can each fit the name budget while their
merged image does not. Interleaving the paths can remove a second copy
of a long prefix on disk. The arena still needs every full name, including
those inherited by anonymous replacements. The `link` and stale offsets
no longer contribute to the budget.

For version 4 with F111's width and input assumptions, `merged_bytes.rs`
calls production `layout/storage.rs::budget` on the **recovered body**.
That includes the twelve-byte header and retained extensions but excludes
the checksum. Bodies larger than `u32::MAX` are refused separately. The
limit otherwise is eight times the body size, capped at `u32::MAX`.

`collect` reuses the same patched history, count and complete row region
as F111. It does not take another list of expected names. `start_row`
checks the header and supplies the actual name cursor and length bits.
`merged_reader.rs::store` calls production `layout/arena.rs::expand` with
one growing vector and the preceding decoded length. `strip` identifies
the copied prefix and literal suffix even when the latter is empty.
Each success preserves the previous bytes and appends exactly the full
selected path. `stored` relates this concatenation to the source ordinals.
On success the remainder agrees with F111's extension cursor. On failure
`refused` identifies the first over-budget ordinal: its predecessors fit,
adding this full path would exceed the limit, and none of it was appended.
F111's separate framing result does not imply parser success on refusal.

The regression interleaves two independently admissible inputs at the
exact limit and one byte beyond it. Retaining an empty `TREE` adds 64
bytes of budget; dropping an empty `IEOT` adds none. The extra scan is
proof-only. As in F75 the prefix copy uses a verified bytewise witness,
not a verification of native `extend_from_within`. This checks storage in
isolation from allocation failures, row policy and the enclosing closures;
an earlier policy error can stop the real parser first.

### F113 — project merged v4 rows after the arena grows (F64 root)

A v4 span uses two different offsets. Its stat words and object ID stay
in the index body, but its path starts in the expanded name arena. A
correct final arena and a correct byte cursor alone would not rule out
returning a neighboring row's object ID or stage.

`compat/verify/merged_bytes.rs::collect` now keeps the primary and extra
flag words read by `layout/header.rs::read`. Before reading each row it
subtracts the remaining row slice length from the recovered body length.
`locate` proves that this absolute offset is the start of the selected
writer append. The other offset and the full length come directly from
`layout/arena.rs::expand`. The body and arena bounds from F112 justify
the conversions in production `layout/storage.rs::span`.

`table` relates **every** stored ordinal to a source at F107's cuts.
`extend_table` proves that appending a path leaves all earlier projections
intact. On success there is one span per merged row. On budget refusal
there is one per accepted predecessor, none for the rejected name. The
prefix on refusal is transient, not a partial index returned to the caller.

After collection, `inspect` visits that table. `project` checks production
`storage::path`, `storage::fields`, `stat_words::read`, `flags::decode`
and `layout/validate.rs::stage` against the same source witness. The path,
ID bytes, stat words, mode, stage and persisted flags agree. Monitor
validity comes from the supplied boolean, not a persisted flag. The
regression revisits saturated names in reverse order with both validity
values, distinct IDs, metadata and an extended header.

F112's assumptions still apply. The table and traversal are proof adapters,
not additional runtime work. The proof uses the body for fixed fields;
`Span::entry` normally receives the whole image. The regression exercises
that wrapper, not a proof of its wiring, typed ID construction, native
callbacks, monitor selection or row policy.

### F114 — check merged row policy before reporting a name limit (F64 and F82)

A successful split merge comparison is not sufficient for valid stage
order. A stage-zero base row and a stage-two addition at the same path
have distinct keys. The two rows must not coexist in the expanded index.
If the second name exceeds the arena limit, its stage is never checked.
If both fit, their ordering error must outrank a later storage failure.

`merged_bytes.rs::project` returns F102's policy row using the path from
`storage::path`, the mode from `stat_words::read` and both stored flag
words. `inspect` proves that every projected ordinal corresponds to a
merged source, including inherited paths with replacement metadata.
F64 and F82 share `component_check.rs` and `row_validation.rs`. They check
production `layout/validate.rs`, `layout/prefix.rs` and `layout/components.rs`
with the same comparison and separator witnesses.

`decide` calls F102's scan on exactly F113's stored prefix. An error names
the first policy failure and its ordinal. Only if that prefix passes can a
short table report the budget refusal. `validate_prefix` ties the ordinal
to F112's first excessive full path. A complete successful scan reports
whether any projected mode was a tree. The regression places the stage
conflict first or last and changes only the retained extension budget to
make the last conflicting name fit.

This is a proof-only replay for F113's v4 inputs, not a change to the
single-pass parser. It establishes precedence between compact row policy
and name storage, not validation of the enclosing `Layout::read` closure,
full directory ranges, extension admission or allocation failures.

### F115 — admit the merged sparse marker before selecting the monitor (F64 root)

A base may contribute a sparse directory without contributing its `sdir`
extension. Conversely, deleting the last tree removes the need for that
marker. The input delta can also carry a deferred `FSMN`: after expansion
there is no `link` to justify deferring it again.

`merged_bytes.rs::named` proves that every projected row has a nonempty
path. A replacement takes its base name, and a direct addition is past
the anonymous prefix. On successful F114 validation, `validate_prefix`
returns the cumulative tree flag with a witness covering the entire
merged count. Storage and policy failures do not enter metadata admission.
The separate F110 extension framing check still runs independently.

`expanded_envelope.rs::recover_body` exposes the final buffer as the
recovered body followed by the supplied trailer. `trailer` proves that a
first matching payload bounded by the body is unchanged on that larger
slice. `admit` uses F110's actual destination table and calls production
`metadata::monitor` on the full image. All `link` records are absent.
The first `sdir` and `FSMN` payloads equal those in the delta. A missing
required marker gives `Invalid`; a nonempty first marker gives
`SparsePayload`. Otherwise the result is the first monitor payload or
absence, never a deferral caused by the old link.

The regression keeps or deletes an inherited tree, varies the marker,
and checks duplicate markers and monitors, including a deferred invalid
version. F114's input and callback assumptions still apply. The proof
ends at payload selection, not monitor bitmap decoding, token freshness,
checksum validation or the enclosing `Index::decode` closure.

### F116 — decode deferred monitor bits at merged ordinals (F64 root)

The delta length, replacement count and base length can all differ from
an expanded index's row count. `merged_bytes.rs::seal` passes the count
recovered by `envelope::read` and the same v4 spans accepted by F114 to
`merged_monitor.rs::read`. Its payload is F115's selection from the full
image. The result is checked against the first `FSMN` in the source
delta, not a supplied bitmap or a later extension.

Production `bitmap/fsmn.rs::parse` checks the version, token, declared
length and complete EWAH frame against that count. The proof uses the
checked first-NUL and big-endian word witnesses from `merged_reader.rs`
and combines two words for the eight-byte reader. It distinguishes
unsupported versions from malformed data. On success it checks the
borrowed timestamp or opaque token and every output row's monitor flag
against the decoded words. A missing monitor sets no validity flags;
an empty dirty map in a present monitor sets all of them.

`apply` calls production `bitmap/slot.rs::set` at the **output** ordinal
and `flags.rs::decode` with the negated dirty bit. `projected_flags`
relates the persisted flags of each result to its merged source. The
regression shifts an anonymous replacement from base slot 63 to output
64. Deleting the first base row makes the same bit out of range; a later
clean monitor cannot override it.

F115's preconditions still apply. The traversal and callbacks are proof
adapters, not a proof of native reads, timestamp formatting, token
freshness, how the producer chose dirty bits or the enclosing parser.
There is no extra traversal in production.

### F117 — relocate monitor evidence through a splice (F20 root)

`compat/verify/splice_monitor.rs` checks the producer side of a changed
index with a monitor update. The input is a valid F55 piece plan, with
changed entries reduced to their `fsmonitor_valid` boolean. Each raw
range reads the **update** bitmap at its original ordinals, not the old
index's persisted state. Each changed entry instead supplies its own
validity. Skipped source rows contribute nothing.

`remap` calls production `splice/visit.rs::visit` with an adapter that
calls `bitmap/dirty.rs::copy` for retained ranges and `bitmap/slot.rs::mark`
for dirty changes. `trace` proves that each reachable destination has no
set bits from its next output ordinal onward. This matters because copy
combines words with OR, and the clean changed-entry case writes nothing.
The bound on the vector length also rules out truncating earlier words
on a mark. The callback guard for arbitrary states is unreachable.

For every piece and every output ordinal in it, `agree` checks the final
bit through production `slot::set` against `splice/plan.rs::entry` with a
raw lookup into the update. The regression writes and reopens a splice
with a deletion, two replacement stages with opposite validity, an
insertion and a retained bit moving from position 63 to 64.

The proof assumes an applicable update, valid source ranges for actual
rows and successful allocation. It allows omitted clean words. It does
not verify the capturing `emit.rs` closure, the origin of changed-entry
evidence, bitmap serialization or token freshness. F116 checks the
separate split-expansion reader, not this writer's complete round trip.

### F118 — round-trip the remapped dirty bits (F60 root)

`compat/verify/splice_wire.rs::persist` passes the F117 result directly
to the F63 monitor round trip. It uses production `bitmap/extension.rs::write`
and `bitmap/fsmn.rs::parse` with the **output** row count. The token must be
NUL-free and at most 65,535 bytes. The result of the parser, rather than a
second trim of the input, is checked against every raw or changed piece.

F63 requires the bit length to fit the count. `bounded` derives that fact
for any valid plan with a `u32` count. Even a vector of the right word
length could have a dirty padding bit. For a nonempty trimmed map, the
highest set bit is located using the last word's leading zeros. F117's
clean tail puts that position below the count, so the length fits before
any conversion to `u32`. `minimal` also rules out set bits at or above the
encoded length and requires a set bit just below each positive length.
Removing zero words preserves membership, including a wholly clean map.

The regression removes the first of 66 entries, checks wire lengths 0,
1, 64 and 65 and reopens all 65 remaining rows for each case. An empty
bitmap still carries the new token. The proof uses F117's input and
allocation assumptions and F63's exact big-endian and first-NUL callback
contracts. F119 below extends the original single-extension check to
selection through the extension table.

### F119 — recover a spliced monitor through its neighbors (F60 root)

`compat/verify/splice_table.rs` starts at the supplied end of the rows,
not at the monitor header. F118 now passes the result of production
`envelope::finish` and `metadata::monitor` to the FSMN decoder. The proof
shows that this lookup returns exactly the newly written payload, so the
token and per-piece validity checks use the selected bytes. `alone` checks
that the original case still works for an arbitrary existing prefix.

`advance` follows `sections::parse` across framed uppercase records other
than `FSMN`. It advances the byte cursor even for an unknown optional tag
that adds no table entry. Payloads are opaque. The writer may place IEOT,
TREE, REUC or UNTR before FSMN and EOIE after it. The suffix may start
with an empty `sdir`; the proof checks admission with the sparse flag set
when the marker is supplied. The trailer is excluded from framing but is
present in the image passed to lookup. The regression replaces a stale
monitor, writes IEOT, FSMN, `sdir` and EOIE after an unrelated output
prefix, and checks ranges, checksum, token and shifted dirty position.

This assumes named rows, no split link or competing monitor, a correct
row cut and well-framed neighbors as above. F120 discharges framing for
the acceleration records. The capturing emitter, checksum itself and
freshness of the update remain outside the proof.

### F120 — frame the splice monitor with IEOT and EOIE (F51/F60 roots)

`compat/verify/splice_offsets.rs` calls production `offsets/records.rs::write`
at the supplied row cut. Empty record data appends nothing. Otherwise the
version-one IEOT and its supplied bytes form a complete optional record
before FSMN. The accelerated case starts directly at the row boundary;
F119's arbitrary preceding records remain available with empty record data.

When a digest is supplied, `seal` appends the supplied suffix (which may
start with an empty `sdir`) and scans the actual extension bytes with
`offsets/eoie.rs::scan`. F51 and F60 share `eoie_headers.rs`, whose
callback collects the bytes a digest would receive. The sequence is the
preceding headers, exactly eight bytes from the written FSMN, then the
suffix headers. Neither payloads nor EOIE itself contribute. Production
`eoie::write` appends the supplied digest and the image-relative row cut.
F119 then parses the extended body and selects the same FSMN payload.

Lengths must fit their wire fields. The proof uses a single image starting
at zero and does not derive the supplied record pairs, digest value or
row cut from the enclosing writer. The regression writes after a prefix,
checks IEOT against output offsets and hashes the expected headers. A
second token and dirty map of the same wire size leave EOIE unchanged.

### F121 — generate IEOT pairs across splice runs (F60 root)

`compat/verify/splice_records.rs` calls production `offsets/block.rs::width`
and `offsets/records.rs::run` on the same valid output plan as F117.
Changed entries offer one row. Raw pieces can be clipped at any positive
length before a run, so the proof does not require old and new restart
positions to agree. The returned length drives the next output ordinal.

`chain` partitions the record bytes into eight-byte pairs. The offset
comes from the supplied output position at the start of the block. The
count covers the whole block or the remaining rows, whichever is smaller.
While a piece ends inside a block, `boundary` tracks the end already
promised by its pair. More runs in that block append nothing. At the end
of the plan the pairs cover exactly the output count. Zero or one entry,
or at most one requested block, produces no table.

F120's supplied-byte case remains separate. In the generated case the
harness checks the payload size before framing and proves the chain on
the bytes after the IEOT version field. Only a generated payload exceeding
`u32` can take the size refusal. The proof assumes a `u32` row count and
one supplied `u32` offset per output row. It does not derive those offsets
from the entry encoder or verify the capturing run callbacks. F122 checks
reader acceptance below. The regression checks all four pairs
and reopens ten rows after a deletion, an insertion and two replacement
stages move a former v4 restart into a block interior.

### F122 — read back generated splice restart positions (F60 root)

`compat/verify/splice_restarts.rs` checks production `offsets/table.rs::read`
on the version and pairs emitted by F120–121. The proof uses two vectors:
the byte positions used to write the table and the positions observed by
the row lookup callback. For a generated nonempty table the reader succeeds
**if and only if** those vectors agree at every output block start. On
success the returned ordinals are strictly increasing and contain exactly
the multiples of the block width below the row count. Positions inside a
block need not match. Byte offsets need not be sorted for this statement;
it checks equality at the indicated rows, not the validity of either layout.

`replay` reconciles the writer's last-pair induction with the reader's
first-pair recursion by carrying an arbitrary unread suffix. A mismatch
in the prefix forces rejection regardless of the suffix. The splice
harness supplies matching positions for the successful round trip. Empty
tables are omitted as in F121. F123 extends readback to the completed
image. The observed vector is not derived from the encoded rows.

The regression substitutes a different real row offset in each of four
pairs separately and recomputes the image checksum. The image still opens
and EOIE is unchanged, but `Index::blocks` rejects each misplaced offset.

### F123 — select the generated IEOT from the completed image (F60/F81)

The F60 splice harness now reads the generated nonempty table **after**
writing FSMN, the supplied suffix, optional EOIE and the trailer. It uses
one production `envelope::finish` result for both `metadata::monitor` and
`metadata::get`. The latter selects IEOT from the full image. Neither the
record bytes kept by the writer nor an earlier slice of its buffer are
passed to the restart reader.

`retained_rows::resolve` connects the first matching wire header to its
absolute payload range. F81 and F60 share `retained_rows.rs`: parsing more records
cannot displace an earlier range, even if later records repeat the tag.
`splice_wire::written` establishes the header, length and version from
`records::write`. `readback` then applies F122's acceptance and exact
restart-set theorem to the borrowed selection. A valid later duplicate
cannot repair a disagreement at a restart in the first table.

This assumes the generated IEOT starts at the supplied row cut and uses
F119's framing assumptions for the remaining records. F124 covers disabled
generation. Neither proof derives row offsets or verifies the outer
checksum. The regression places good and misplaced tables in both
orders around a monitor and an unknown optional extension, rebuilds EOIE
and the checksum, and checks that only the first table controls acceptance.

### F124 — distinguish missing and empty restart tables (F60/F81)

A splice of an accelerated index can leave too few rows to justify a
restart table. For at most one output row or at most one requested block,
F121 produces no pairs and production `records::write` appends nothing.
F60 now checks what `metadata::get` returns in this case, rather than
skipping the lookup result when there is no generated table to read.

`splice_table::choice` gives the first IEOT payload among complete records
before FSMN, or the first in the supplied suffix if there was none before.
The generated case starts at the row cut, so omitting the table leaves only
the suffix as a possible source. No matching record means `None`; a real
zero-length IEOT means `Some` of an empty slice. This distinction matters:
`Index::blocks` accepts absence but rejects an empty payload.

The shared F81 wire search skips whole payloads. `concatenate` proves the
first-match rule across complete record sequences, and `splice_offsets::seal`
proves that appending EOIE leaves the result unchanged. Header-shaped bytes
in the monitor, digest or trailer cannot supply a restart table. The proof
checks lookup, not the enclosing `Index::blocks` branch. A Rust regression
reopens splices with acceleration disabled or zero or one surviving row,
then contrasts a nested IEOT header with a real empty record.

### F125 — check restart offsets against decoded rows (F44/F77)

`compat/verify/observed.rs` checks the reader side without a caller-supplied
position vector. It opens the envelope, uses the declared version and count
and the production name budget, and measures rows from the bytes after the
12-byte header. The same scan supplies both the observations and the cursor
for `envelope::finish`. The checksum trailer is not part of the body.

For v2/v3, `plain_projection::positions` takes the offset from each F100
compact span, including relative padding between rows. For v4,
`v4_fields::positions` uses F99's measured header and name boundaries and
`storage::span`. In both cases every observation equals the body length
minus the bytes remaining at that ordinal, not an offset into the names.

F81's wire search identifies the first IEOT returned by `metadata::get`.
F44 and F77 share `restart_lookup.rs`, which calls production `table::read`.
For every accepted pair its offset equals the scan observation at the sum
of prior counts. Starts increase from zero and the last count reaches the
header count. No generated block width or ordering of input offsets is
assumed. A regression checks hand-calculated plain and compressed positions,
including two stages of one path, and substitutes neighboring row starts,
the extension cut and a trailer-width displacement.

This is conditional on successful field and extension scans and a present,
accepted table. It checks the field-level scan adapters, not the enclosing
`Layout::read` or `Index::blocks`, path policy, independent decoding of a
v4 block, checksum validity or equality with a particular writer's offsets.
The observation vector is proof-only.

### F126 — recover v4 names from a full-strip restart (F75 root)

A correct byte offset alone does not make a block independently readable.
At a restart, `compress::write` stores the length of the previous path as
a biased varint and writes the **whole** new path, even if the two names
are equal. The sequential reader removes that many bytes. An isolated
reader must consume the varint but must not subtract it from zero.

`compat/verify/restart_names.rs` checks a nonempty sequence of F97 fields
whose first row requests a restart. `arena_roundtrip::serialize` produces
one wire field per step for both readers. The sequential side calls
`arena::expand` with the real preceding arena. The isolated first step
uses production `varint::decode`, `name::expanded` and `name::path` with
no preceding name or length. It recovers the full literal, consumes the
terminator and leaves exactly the supplied following bytes. Subsequent
fields use `arena::expand` on both arenas.

The isolated arena receives only the unused part of the image budget.
Both readers stop at the same first excessive row or accept the entire
block. Their accepted names agree byte for byte, and local offsets differ
from sequential offsets by the initial arena size. The proof assumes
NUL-free paths, matching length flags, the F97 search and copy contracts
and successful allocation. It checks name fields, not a parallel reader,
the choice of restart ordinals, or a contiguous block of fixed headers.
The regression reopens a generated second block after replacing only its
two-byte initial strip with zero for a standalone index.

### F127 — match reencoded v4 rows to their restart records (F70 root)

`compat/verify/restart_rows.rs` starts after a 12-byte image header at
an arbitrary offset in a caller's buffer. For each supplied row it calls
`output::mark` and `records::run` at the current position and passes the
returned restart flag to `row::write`. The block width comes from
`block::width`. Each run emits one row, but a restart pair counts the
whole block, capped by the number of rows left.

The proof relates the growing byte buffer, image-relative marks and raw
IEOT pairs after each append. Once all rows and an arbitrary suffix have
been written, `replay` reads from the first row using F96's header and name
readers. Only the reader cursor locates the next field. The endpoint and
pair history are ghost arguments, not inputs to the decoders.

Every measured start equals the corresponding mark. At each enabled block
boundary the stored offset equals that measured start, and the name field
contains the full preceding length as a varint, the complete current path
and a NUL. This gives F126's restart condition even for equal paths at
different stages. The cursor ends exactly at the supplied suffix.

The proof assumes clean supplied paths, valid stages, the supplied ID
widths and F96's conversion and search contracts. An unrepresentable mark
stops the check before that row. This covers reencoding, not raw copying,
block selection by the enclosing emitter, cumulative name admission,
IEOT framing or checksum verification. The regression converts a v3 index
with a stage group, adds an extended row, and checks all seven positions
and three block records after a caller-owned prefix.

### F128 — reuse and relocate a clipped v4 run (F70 root)

`compat/verify/raw_rows.rs` checks a nonempty source run with no old or
new restart in its interior. The first row can have a different predecessor,
a different restart flag, or both. Production `block::rewrite` chooses
between keeping the first row and calling `row::write` with the new
predecessor. At source ordinal zero, equal predecessors must both be empty,
so changing only the restart flag leaves the encoding valid.

`raw::relocate` shifts the remaining marks from the first byte actually
copied, not from the original run start. `output::copy` appends the raw
slice. The proof translates each header and name range, including the last
row whose end is not stored in the marks. A rewritten first row may change
length or leave an empty tail. On success the prior output is unchanged
and the complete run satisfies the new predecessor and restart conditions.
F96's sequential decoder checks every relocated mark against its cursor
and consumes exactly the appended bytes.

The source must satisfy F127's row encoding relation with matching marks,
valid stages, NUL-free paths and the stated header and search contracts.
The harness assumes exact predecessor equality, supplied boundary flags
and clipping. Its standalone decoder starts at zero and the offset callback
is the identity. It does not establish canonical encoding for
arbitrary accepted indexes, verify the enclosing emitter or prove rollback
after offset overflow. The regression keeps a restart but changes its
strip from one byte to two, moves two other boundaries, and checks both
reused byte ranges and all reopened rows and offsets.

### F129 — derive the v4 copy window from both block schedules (F45/F70)

`compat/verify/old_restarts.rs` shares F45's ordered-start argument with
F70. A checked binary search uses production `raw::before` to partition
starts at the source cursor. `raw::clip` reports an old restart exactly
on membership and caps the piece at the next strictly later start, if
one intervenes. The search witnesses the contract of `partition_point`;
it does not verify the standard library implementation.

`compat/verify/raw_selection.rs` combines that cap with `block::width`
and `records::run` at the output ordinal. The window is nonempty, has
no interior restart in either coordinate system, and ends at the piece
end or a restart in at least one system. This includes an empty old table,
uneven source blocks and disabled output blocks. From a source encoded
according to its own starts and offsets, `slice` proves F128's input
relation for the selected rows, predecessor and exact byte endpoint.
After a successful splice each row satisfies the output encoding at its
new ordinal. Only a new restart appends a pair: its offset is the first
returned mark and its count covers the remaining block even when an old
boundary shortens the copy.

This checks one step, with ordered old starts, canonical source fields,
valid stages, exact predecessor comparison, a fitting output count and
initial offset, and a piece that fits the remaining output rows. It does
not derive source encoding from parser acceptance, prove that successive
callbacks pass the right state, or establish rollback. The regression
rewrites source blocks of lengths 1, 1, 3 and 3 with and without output
restarts and compares the complete bytes against a source without IEOT.

### F130 — carry v4 state across successive copy windows (F70 root)

`compat/verify/raw_range.rs` checks a whole raw piece. Starting with
F127's output history, `write` advances through F129 windows until the
source range is exhausted. The output ordinal counts the preceding rows
plus the rows consumed from this range. After the first window the last
source path is also the output predecessor, even across a restart. Only
the initial path comparison is supplied by the caller.

`extend` adds every returned mark and field to the same history. A window
can add a record only at its first row. A block can span several windows
or begin in the preceding output. On success the old bytes and marks are
preserved, the mark count increases by exactly the range length, and the
history covers the resulting bytes and IEOT pairs. An offset failure in
this adapter implies the transient image length plus the source row cut
exceeds the 32-bit limit; this is not an exact size test or rollback proof.

`check` writes a prefix with F127, appends a raw suffix, then runs F127's
sequential reader over both in one pass. It checks every mark and restart
record and leaves the supplied extension bytes unread. The output row
sequence must match the selected source range at the indicated ordinals.
F129's source conditions and F127's path and reader contracts apply; the
standalone check starts at zero with a supplied 12-byte header. The loop is
an adapter, not the capturing closure in `emit.rs` or a proof of splice
planning. The regression compares a shifted staged range after two changed
rows with a full v3-to-v4 conversion, including the final short block.

### F131 — replay mixed v4 splice plans (F70 root)

`compat/verify/mixed_rows.rs` derives the logical rows from the production
`splice::visit::visit` traversal. Each changed piece contributes its entry;
each raw piece contributes precisely its source interval at the piece's
output ordinal. The result has the planned count and agrees with production
`plan::entry` for any ordinal in any piece. The harness materializes this
sequence for verification only; the emitter does not need an extra copy.

A second pass writes the pieces into one output history. Changed rows use
the same single-row writer as F127. For each raw piece the adapter compares
the original predecessor path with the last projected output path byte by
byte, then calls F130 with the result. An empty predecessor is used at
ordinal zero in each coordinate system. Successful replay checks all marks,
headers, names and restart pairs in sequence and stops at the supplied
extension bytes. A stage change alone need not change the predecessor name.

This requires a valid plan partition with in-bounds raw ranges, a 32-bit
count, valid stages and NUL-free paths, F129's encoded source, a supplied
12-byte header and F127's reader contracts. It does not prove edit-to-plan
construction, native slice equality internals, the capturing emitter
closure or extension contents. F135 checks in-memory rollback. The regression alternates
changed stages, deletions and raw ranges, including a two-byte strip after
a long insertion, and checks all rows against plan lookup and explicit
expected paths, stages and modes.

### F132 — derive the replayed v4 rows from source cuts (F56/F70)

`compat/verify/cut_rows.rs` calls production `splice::cuts::build` and
passes its pieces and count to F131. The comparison sequence uses only
original rows and ordered cuts, not the output plan. It keeps uncovered
gaps and the final tail, appends ordinary replacements in cut order, and
applies a stat smudge only if no earlier range covered that source slot.
An insertion consumes no source row. Equal-start replacements can emit
several stages even though their source ranges overlap.

`frontier` relates the compiler's source cursor to F56's `untouched`
predicate at or beyond the latest cut start. `compile` establishes the
exact sequence, count and admissible pieces at each step. `agree` connects
those pieces to the rows actually projected by the visitor. A count above
the 32-bit limit stops before replay. Otherwise the comparison uses the
same logical vector as F131, including on an offset failure; only successful
emission establishes the sequential readback result.

Cuts must be in bounds and sorted by start, smudges one row wide, and the
sum of source and cut counts must fit `usize`. Source and supplied entries
need valid stages and NUL-free paths. F131's source and decoder contracts
still apply. The extension-flag callback is total and deterministic; v4
replay does not depend on its result. This does not check how path edits
become sorted cuts, choose racy paths, or validate the edits. The regression
covers a directory deletion spanning several smudges, two replacement
stages, and an insertion immediately before a surviving smudge.

### F133–F135 — append a mixed v4 image, read its IEOT and roll back errors (F70/F60)

F133 generalizes the F132 path to an arbitrary caller buffer. `raw_rows.rs`
uses production `output::mark` and `output::position` relative to the saved
origin, including after a first-row rewrite. `raw_range::rebase` proves the
absolute field ranges and the same history on the DIRC suffix equivalent.
The prefix through the supplied header survives raw and changed pieces,
even when an offset fails after some bytes have already been written.

F134 connects F127's row history to F121/F122 without assuming an offset
vector or copy lengths. `appended_rows::blocks` advances the block proof
one field at a time using the actual marks and pairs. `records::write`
frames these pairs or emits nothing if the table is disabled. The sequential
reader records each observed position from its cursor, without seeking to
the marks. At the returned suffix, `inspect` decodes the IEOT length and
passes exactly that payload and the observed positions to the production
`table::read` adapter. The result contains precisely the restart ordinals.
The remaining supplied bytes are unchanged. This checks the generated
record at the row cut, not selection among duplicate extensions.

F135 calls production `output::finish` with the original append position.
Row offset failure, an oversized IEOT payload, or a supplied late error
restores all caller bytes and returns no marks. On success the buffer
remains intact and the complete mark vector is returned. A late error can
follow any supplied partial suffix. Earlier failures take precedence.
The regression appends after another index, forces invalid TREE data after
IEOT emission, then retries and checks both the prefix and the new table.

F132's input and reader contracts still apply. This is an in-memory result
for the checked adapter, not a proof of the full `emit.rs` closure, actual
extension or checksum failures, process interruption or filesystem writes.

### F136–F138 — reftable restart trailers and record boundaries (F11 root)

`refs/src/table/decode/seek/block.rs` supplies the functions checked by
`compat/verify/fori_seek.rs` and `restart_trailer.rs`. The input begins after
any file and block headers. Offsets on disk still count those header bytes.

* F136: `frame` reads the final big-endian count and splits the payload into
  records and exactly that many three-byte offsets. It rejects a missing or
  zero count or a trailer too large for the body. `take` returns the unsigned
  big-endian value and the exact unread suffix, or fails on a short field.
  Both the snapshot decoder and the seek cursor use these operations.
* F137: `Cursor::load` calls `validate`. Its loop accepts the framed trailer
  exactly when subtracting the supplied base gives a sequence starting at
  zero, strictly increasing, with each position in the records at a zero
  byte. This checks every offset, not just the first two.
* F138: `Snapshot::block` calls `advance` with the pending offset and the
  current record's position and prefix length. The verified walk requires
  the first offset to equal the base and no pending restart at the end.
  It accepts exactly when the offsets match distinct zero-prefix records
  in order, starting at the base. Such a trailer also passes `validate`.
  For any restart ordinal `locate` identifies the corresponding record;
  `rebuild` with its prefix and a supplied suffix of at most 65,536 bytes
  returns precisely that suffix regardless of the previous key. An oversized
  suffix leaves the key unchanged.

The converse is false: the regression moves a restart from a record start
onto the preceding record's zero update delta. The cheap seek check accepts
that byte, but the full walk cannot consume the offset. This does not mean
that the seek cursor uses it as a key. The walk assumes strictly increasing
in-bounds record positions, representable block offsets and decoded prefixes
that are zero exactly at a zero first byte. It does not derive this trace or
the suffix from varints, check key ordering or prove how a tombstone changes
the reference map. Three controls alter the count weight, forget the previous
restart or accept a one-byte prefix at a restart.

### F139–F141 — reftable record headers and deletion decisions (F11 root)

`compat/verify/reference_header.rs` checks the production functions in
`refs/src/table/decode/seek/block.rs` used by both `Snapshot::block` and
`Cursor::record` through `Input` and `next_key` in `decode.rs`.

* F139: `var` reads the most significant seven-bit group first and adds
  one after each continued group. The result and remaining cursor match
  mathematical accumulation with checked 64-bit bounds, including truncation,
  multiplication overflow and overflow of the continuation bias. `len` also
  checks host-size conversion. A successful zero consumes exactly one zero
  byte; a successful nonzero cannot start with zero.
* F140: `suffix` borrows exactly the byte count above the low three tag bits
  and leaves the value unread. On a short suffix the length has been consumed
  but no suffix bytes have. `ordered` compares only the tails. The proof
  shows this is equivalent to comparing the whole reconstructed key with
  the old key. A bad prefix, a duplicate or descending key, or a result over
  65,536 bytes leaves the old key unchanged. The native slice comparison is
  specified by bytewise lexicographic order; a checked witness implements it.
* F141: `update` requires the mathematical sum of minimum and delta to fit
  within the maximum. `reference` maps only tags 0–3 to deletion, direct,
  peeled and symbolic respectively. On the reference path, the checked
  composition returns a deletion only for tag zero and the exact reconstructed
  key, with the cursor immediately after the update delta. If a later check
  fails, an already reconstructed key is not rolled back.

The adapter assumes the record start and a name that passes stored-name
validation. It checks the header, not the enclosing restart walk, native
comparison implementation, target bytes, display filtering or map updates.
A snapshot regression exercises the map with a compressed tombstone sharing
128 bytes with a live key, and malformed variants. Controls drop the bias,
invert the order check or treat a direct reference as a deletion.

### F142–F144 — reftable targets and independent restart reads (F11 root)

`compat/verify/reference_records.rs` connects F141 to F138 for reference
blocks. It does not take record positions, prefix lengths or target sizes
from a separate decoder. The caller supplies the block base, update bounds,
initial key and object ID width.

* F142: production `bytes` and `payload` in `refs/src/table/decode/seek/block.rs`
  return borrowed slices. Deletions consume no bytes. Direct targets take one
  ID and peeled targets take two, in value then peeled order. Symbolic targets
  use a biased length followed by that many bytes. A short field leaves its
  bytes unread; previous fields, including the first ID or the length, stay
  consumed. Both readers use the same extraction before target conversion.
* F143: `one` checks success and failure against the header, delta, tag and
  available payload. On success it proves exact target bytes, update index,
  reconstructed key and unread tail. `progress` proves the cursor advances
  even on a deletion. `scan` measures each position from this cursor and
  proves that a successful walk partitions all record bytes, in order, with
  the previous decoded key carried into each following record.
* F144: on a successful walk the measured positions and decoded prefixes
  meet F138's trace conditions. The restart verifier checks those positions
  against the trailer. For any listed restart, decoding again from its
  measured position with an empty key recovers the same key and header and
  leaves the cursor at the following record or the end of the records.
  The strict order check succeeds because the restarted key is nonempty.

The checked walk assumes representable block bounds and F141's comparison
and stored-name contracts. It does not check ID conversion, symbolic name
validity, display filtering or map updates. It checks restart alignment after
reading the records, not the enclosing decoder's first-error order or partial
state. The production readers do not allocate the harness's position vector.
A snapshot test distinguishes the actual second restart from a zero byte in
a peeled ID, then checks a 128-byte symbolic target followed by a compressed
key. Controls exchange the two IDs, use ID width for a symbolic name, or
restart at the beginning of the block instead of the selected record.

### F145–F147 — pack entry sizes, OFS bases and buffered reads (F145 root)

`compat/verify/fori_entry.rs` imports `crates/fori/odb/src/pack/entry.rs`.
`pack::header` uses the same `size` and `ofs` loops for streaming and
resident bytes. Their contracts describe the reader by the sequence of
bytes available up to EOF or the first read failure. A call returns and
removes the first byte or reports failure on an empty sequence. This view
is verification-only. The harness supplies a checked slice reader.

* F145: `size` returns the three type bits and the four low size bits plus
  successive seven-bit groups in increasing significance. Only four bits
  fit in the tenth byte. If they fit but the continuation bit is set, the
  parser attempts an eleventh read before rejecting the size. The contract
  specifies the unread bytes on truncation and overflow as well as success.
* F146: `ofs` accumulates a big-endian distance, adding one before shifting
  in each subsequent group. It checks against mathematical integers and
  returns a base exactly when the distance is positive and subtracting it
  from the entry position leaves at least 12 bytes for the pack header.
  This proves strict backward movement, not that the location is an entry.
* F147: from a prefix of at least `SIZE_BYTES + H::LEN` bytes (30 or 42),
  adding any suffix cannot change the header decision or consumption.
  The size and distance each need at most ten bytes on success, eleven on
  malformed input. Even ten continued groups with zero payload force OFS
  overflow on the next group. A REF name still fits after the longest size.

The prefix proof uses a dispatch adapter for whole, OFS, REF and invalid
kinds. It does not verify `Read`, `BufRead`, retries, the enclosing match,
ID conversion, index membership or inflation. The regression exercises
stream splits and a contiguous buffer at the maximum size and a base of
12, including the exact cursor after overflow. Controls change the size
shift, omit the distance bias or allow a base inside the pack header.

### F148–F150 — commit-graph chunk offsets and row windows (F148 root)

`compat/verify/fori_graph.rs` imports `crates/fori/history/src/graph/bounds.rs`.
Offsets are local to one graph layer. The supplied body end excludes the
checksum; the input may cover just the header and directory.

* F148: `start` and `table` check the directory of `count + 1` entries
  after the eight-byte header. Every offset is at least the end of the
  directory, nondecreasing and at most the body end. The terminal entry
  has a zero tag and points exactly to that end. Equal offsets allow empty
  chunks. `select` proves that `span` on any adjacent pair at stride 12
  returns precisely the corresponding in-body range. Both production
  passes use `graph::wide` at index zero under a big-endian load contract;
  `read` is a checked bytewise witness, not a proof of `from_be_bytes`.
* F149: `row` checks the product and both additions. For a selected chunk
  of exactly `n` fixed-width rows, `lookup` proves acceptance exactly for
  indices below `n` and containment in that chunk. A width from 1 to 64
  fits the page record limit even at the last byte of a page.
* F150: `window` rejects empty or reversed byte ranges and overruns. For
  positive widths through 64, `batch` relates every row of a nonempty
  window to scalar lookup. A paged window requires the first and last
  row starts on the same 4096-byte page. All intervening starts then lie
  on it too; the final row may finish in the 64-byte overlap. The entire
  window fits the `record_limit` used by the page reader.

The enclosing tag dispatch, duplicate and required-chunk checks, hash and
file validation, page I/O, global parent positions and search algorithm
are outside this proof. Controls drop the terminal offset equality, check
only a row's start and use the last byte instead of the last row start.

### F151–F153 — extra edges and split graph parents (F148 root)

`compat/verify/fori_graph.rs` also imports `history/src/graph/parents.rs`.
`graph_edges.rs` connects its operations to the F149 row check.

* F151: `view` starts at the EDGE chunk origin plus four times the local
  word index, rejecting unrepresentable offsets. It returns only complete
  words, capped in paged images by the F150 record limit. Its flag says
  whether the view covers all remaining complete words, including when
  there are none. Missing a terminator in a shorter view is a fallback,
  not evidence of a corrupt pointer.
* F152: `list` returns the byte length through the first marked word, or
  no length if there is none. `scan` checks this on the visible prefix
  and derives the missing-terminator warning condition. `position` strips
  bit 31 from the CDAT pointer or an EDGE parent. For any included word
  `check` shows only the final one loses that bit.
* F153: `Graph::resolve_parent` shares `before` and `local` across parent
  reads, generation lookup, parent tree lookup and graph verification.
  For contiguous layers starting at zero, the first end strictly above
  the global position selects the unique containing layer, skipping even
  consecutive empty layers. Subtracting its start yields the local index.
  For exact 20- or 32-byte OID tables, a resolved EDGE parent selects
  the corresponding in-bounds row.

The harness supplies the complete chunk words from the pointer onward,
assumes successful reads and witnesses big-endian decoding and the native
`partition_point` contract. It does not verify those library calls, page
I/O, diagnostic emission, CDAT validation, ancestry or object identity.
Controls treat any view as complete, drop the terminal word and stop at
an end equal to the parent position.

### F154–F156 — parent admission and complete EDGE coverage (F148 root)

`graph_admission.rs` uses `history/src/graph/parents.rs` alongside the
F152 list decoder. `Layer::validate` and paged `Layer::entry` share the
same field and position checks. Only full validation has a cursor across
rows: a single paged lookup cannot detect a gap between other lists.

* F154: `header` accepts two absent fields, or a direct first parent and
  a second field that is absent, direct or an EDGE pointer. It excludes
  reserved values and a second parent without a first. `invalid` rejects
  positions at or beyond the layer end or equal to the current **global**
  position. Earlier layers are legal, as are later rows in this layer.
  `admit` checks these decisions for the two filtered fields and every
  decoded extra parent, given the same readable list in either mode.
* F155: `step` reads through the first marked word starting at the encoded
  pointer. `advance` requires that pointer to equal the previous cursor,
  then adds the consumed word count. Direct rows leave the cursor alone.
* F156: `complete` checks the final cursor in bytes, including rejection
  of partial trailing words. For a successful walk, `check` constructs a
  sequence of consecutive list boundaries. Every EDGE word belongs to
  exactly one pointer row and is a legal parent of that row.

The walk is a verification adapter over the layer's ordered CDAT parent
pairs and all complete EDGE words. It assumes representable layer bounds,
not well-formed pointers or valid parent values. It does not verify fanout
traversal, native iterator or byte conversion implementations, I/O, graph
acyclicity or agreement with commit bodies. Controls admit an orphaned
second field, compare a global parent with a local index, and skip a gap.

### F157–F159 — commit-graph fanout and clipped OID lookup (F157 root)

`compat/verify/fori_graph_search.rs` imports the production module
`crates/fori/history/src/graph/search.rs` used by `Layer::validate` and
`Layer::locate`. Graph lookup returns the first midpoint match it visits,
not the lower bound used for pack indexes.

* F157: `bucket` reads the current cumulative count and the preceding
  count (zero for byte zero). The validation adapter uses `valid` and
  `belongs` over all 256 buckets. Given the final count and exact table
  size, passing those checks puts every row in the interval for its first
  byte. Empty buckets, including those between nonempty ones, are legal.
* F158: `locate` checks the actual search loop against a scalar midpoint
  search. A window may be unavailable at any probe. Once a window is
  supplied, subsequent probes use its original base even as both bounds
  move. The selected bytes equal the absolute midpoint row. Equivalence
  does not require sorted or unique rows, or correct bucket membership.
* F159: the bytewise comparison witness proves that any returned row in
  a readable bucket equals the requested OID. Given a strict comparison
  partition around the key, the result is exactly its ordinal or a miss.
  The scalar lemma takes this partition as a hypothesis. F161 derives it
  from adjacent checks under the bytewise comparison contract.

The loop assumes an ordered in-bounds interval, 20- or 32-byte rows,
readable scalar rows, exact bytes for successful windows and consistent
comparisons. It does not verify page I/O or the native callback bodies.
An unsuccessful scalar read can still abort lookup; no completeness claim
applies to damaged input. Controls read the wrong fanout boundary, reuse
only the first cached row and report the lower endpoint on equality.

### F160–F162 — exact lookup after graph OID validation (F157 root)

`fori_graph_search.rs` now also imports `history/src/graph/bounds.rs`.
It checks a layer's fanout and OID rows, then runs production lookup on
that same table. For each ordinal `q` after successful validation, the
result is `Some(q)` if and only if `q` is in range and its bytes equal
those of the key. In particular, an absent key cannot produce a hit.

* F160: `Layer::validate` calls `search::accept` for bucket membership and
  strict predecessor order. The adapter carries the previous row through
  all 256 buckets, including empty ones. Native comparison is represented
  by the checked bytewise `compare` witness.
* F161: `graph_order.rs` proves that once a row is at least the key, every
  later row is greater. This constructs the F159 comparison cut for an
  arbitrary bucket. A matching row belongs to the selected bucket by F157
  and must be its unique equal position. Neither global sorting nor a
  precomputed cut is supplied to the validation adapter.
* F162: `graph_views.rs` replaces the row-count cap witness with F149
  `row`, F150 `window` and `record_limit` at an arbitrary OIDL origin.
  Successful reads project the exact bytes from a resident image. A paged
  window succeeds precisely for row starts on one page, even if the last
  row ends in the overlap. The production loop still permits extra window
  failures and falls back to scalar access.

This assumes the decoded 256 counts, exact OIDL size and stable readable
bytes. It does not turn lazy graph opening into eager validation or prove
native I/O, `memcmp`, other chunks or cross-layer uniqueness. Controls
accept a duplicate, drop the predecessor and force full reads through the
paged window limit.

### F163–F165 — commit-graph generation words and corrected dates (F163 root)

`compat/verify/fori_graph_dates.rs` checks production `history/src/graph/dates.rs`
with `bounds.rs`. The proof starts at decoded integer words, not file I/O.

* F163: `pack`, `time` and `level` separate the 30-bit topological level
  from the low 34 timestamp bits in CDAT. The level equals the high word
  shifted right twice. `offset` subtracts the **stored** time, rejecting
  underflow even when the original timestamp extends beyond 34 bits.
* F164: the writer uses `indirect` for both sizing and emission. Offsets
  below 2³¹ fit directly in GDA2. For larger offsets, `pointer` derives
  the high-bit-tagged GDO2 ordinal from the remaining bytes **before**
  writing the eight-byte delta. `index` recovers it. `missing` agrees
  with `bounds::row` even when the last word is truncated.
* F165: `corrected` needs no overflow read for a direct offset. Otherwise
  its callback must supply the selected word or report failure. Addition
  cannot wrap. The adapter writes one row after an arbitrary overflow
  prefix, appends an arbitrary suffix and recovers the original corrected
  date using the resulting table.

The round trip requires a representable level, a corrected date at least
as large as the stored time, and an exact overflow count below 2³¹ whose
byte size fits `usize`. It does not prove how the graph computes the date
or counts all rows, native byte conversion, error reporting or publication.
Controls shift the level by 33, count four-byte overflow rows and read the
first overflow word regardless of the pointer.

### F166–F168 — parent maxima and generation limits (F163 root)

`compat/verify/graph_generation.rs` checks the arithmetic used by the
commit-graph writer and verifier in `history/src/graph/dates.rs`.

* F166: given resolved parents, the adapter folds a prefix, resumes at
  any selected edge, then folds the suffix using production `merge`.
  It also checks the single-parent shortcut. Both maxima bound every
  parent and, for a nonempty list, each comes from an actual parent.
  The longest path and latest date can come from different parents.
* F167: `next_level` caps the successor at 2³⁰−1. `next_date` instead
  returns the greater of the original timestamp and the latest parent
  date plus one. It fails exactly when a parent date is `u64::MAX`.
  Roots start at level one and have a corrected date of at least one.
* F168: with 30-bit parent levels the adapter encodes and decodes the
  result through F163–F165 for a single child. It independently scans
  the parents in each mode and checks the production `invalid` predicate.
  Only topological levels may tie a parent at the saturation limit.
  The separate check for mixed zero and nonzero generations is outside
  this predicate.

F166–F168 take a resolved parent sequence. F172–F174 check the saved
continuations separately. Neither proof covers the entire traversal, cycle
detection, base-layer resolution, whole-table allocation or publication. Controls discard a saved date,
saturate instead of rejecting overflow, and allow a tie in corrected mode.

### F169–F171 — overflow sizing and ownership across row orders (F163 root)

`compat/verify/graph_overflow.rs` composes the production date helpers
from F163–F165 over a complete sequence of corrected-date rows. The writer
sizes GDO2 in discovery order but emits it in object-ID order.

* F169: sizing counts exactly the offsets of at least 2³¹ from the stored
  34-bit timestamp. Removing one matching pair at a time proves that a
  permutation preserves the count, even if several commits have identical
  timestamps and corrected dates.
* F170: after every output prefix, the number of wide words equals the
  number of indirect rows in that prefix. Each tagged GDA2 word names
  the rank **before** its row. Every GDO2 slot has exactly one referring
  row, and the slot holds that row's delta.
* F171: final emission fills exactly the discovery-order count. For any
  output ordinal the production bounds diagnostic accepts its word and
  corrected-date lookup returns that row's original corrected date.

The adapter takes two equal-length sequences with the same multiset of
valid timestamp/date pairs, fewer than 2³¹ rows and a representable GDO2
byte size. It does not assume an overflow count or distinct dates. Native
sorting, the enclosing writer loops, byte conversion and I/O are not proved.
Controls move the indirect threshold, clear a tag after emission and admit
an out-of-range pointer at the end of GDO2.

### F172–F174 — nested generation continuations (F163 root)

`compat/verify/graph_frames.rs` checks `history/src/graph/dates.rs` as
used by `Plan::generations` in `graph/write.rs`.

* F172: production `suspend` pushes the next absolute edge and both saved
  maxima only for a merge. `resume` pops exactly that frame, restores
  the upper bound from the child's edge range and merges the completed
  parent. A missing frame fails. A single-parent return leaves the stack
  and the exhausted cursor untouched.
* F173: `restore` starts with an arbitrary exhausted cursor, not necessarily
  one pointing into the child's edge array. For a merge the resumed range
  starts exactly after the suspended edge. Folding its suffix yields the
  maxima for the whole child and exhausts the cursor again.
* F174: `walk` nests these transitions along an arbitrary supplied path.
  Each completion fills the pending parent slot of the next row. Success
  restores the original stack and yields the F167 result at every level.
  Early failure identifies a parent date overflow in the next unfinished
  row; there is no rollback claim for the temporary stack on failure.

The path supplies valid absolute ranges, one in-range suspended edge per
row, the other resolved parents and a completed leaf. The proof does not
establish that DFS selects this path or that it visits every graph row.
Controls save the wrong edge, treat a merge as linear and lose the saved
maxima on return.

### F175–F177 — active generation paths and back edges (F163 root)

`compat/verify/graph_path.rs` checks local DFS transitions using production
`dates::{enter,follow,suspend,resume}` from `history/src/graph/dates.rs`.

* F175: `begin` marks an unseen root. `advance` descends only to a zero
  level, pushing the suspended child index. A completed local parent is
  reused without modifying the path, row table or merge stack.
* F176: active markers correspond exactly to the current row and suspended
  children. The proof links each suspended child to the next active row
  through its recorded parent edge. A cycle decision therefore witnesses a
  positive-length walk back to the same row, including a self-loop.
* F177: the full index path and the smaller stack of merge continuations
  stay aligned. On completion, `unwind` restores the immediate child and
  its remaining edges and maxima, or leaves no active markers or frames
  when the root finishes. A linear return retains the exhausted cursor.

These are inductive steps for valid local edge slots, an initially inactive
row table with 30-bit levels and a representable nonzero completed level.
They do not prove edge selection, translation of base-layer positions,
termination or coverage of the enclosing DFS. Controls confuse the active
marker with a completed level, reuse an active row and save the wrong child.

### F178–F180 — generation edge selection across split layers (F163 root)

`fori_graph_dates.rs` now also imports `history/src/graph/parents.rs`.
`graph_path.rs` connects the following steps to the F175 path transitions:

* F178: `dates::edge` selects the current absolute slot and advances the
  range by exactly one, leaving an exhausted range alone. `parents::local`
  separates earlier-layer positions from local indices. The first local
  position maps to zero; a past-end index cannot become a base lookup.
* F179: starting at a valid remaining range, `scan` folds base and completed
  local generations until exhaustion or the first non-reusable edge. The
  saved level and date are combined independently with the exact consumed
  prefix. The path does not change and the remaining length strictly
  decreases on each continuing iteration.
* F180: `segment` uses the consumed stop slot for rejection or descent.
  A bad local position leaves both stacks unchanged. A back edge gives a
  cycle in the local projection. Descent saves the cursor immediately after
  that edge and the maxima from before it.

The adapter models readable base generations as a dense prefix and derives
local edge indices from global positions. Its projection vector and scan
are proof-only. The cursor must belong to the row and end within the edge
array. This does not verify base I/O, the outer DFS loop or overall graph
coverage. Controls stop iteration prematurely, reverse the subtraction and
lose the previous maxima.

### F181–F183 — generation traversal progress and coverage (F163 root)

`graph_path.rs` composes the F175–F180 transitions in a verification-only
traversal. It uses the production entry, edge, translation, visit, merge,
suspend, completion and resume operations imported by `fori_graph_dates.rs`.

* F181: `budget` assigns two units to each unseen row and one to each
  active row. Entry and completion each spend exactly one unit. Neither
  can change a completed row, including its corrected date.
* F182: `traverse` terminates even if the graph is cyclic. Between scans
  it must descend, complete a row or stop. A linear return may leave the
  exhausted cursor at another row's end; a nonempty cursor must still
  refer to the resumed row. Success finishes the root and clears active
  markers. Failure identifies an out-of-range edge, a positive-length
  local cycle or a row whose accumulated date cannot be incremented.
* F183: `generations` projects the supplied global edges and visits roots
  in order. On success every local row has a positive 30-bit level, even
  across disconnected components. Initially completed rows are unchanged.

This assumes matching row, timestamp and range counts, in-bounds ranges,
readable dense base generations and initial levels of zero or completed
30-bit values. There is no acyclicity premise. Controls omit level
advancement, replay a merge prefix and stop the root loop early.

### F184–F186 — final generations from raw parent slots (F163 root)

With the same inputs, `graph_path::generations` now also checks each
initially unseen row against the **final** parent values on success:

* F184: `join` combines the two parts of a scanned prefix. The largest
  level and date need not belong to the same parent. `stable` preserves
  both witnesses because an already consumed local parent is complete.
* F185: `saved_prefixes` records exactly the slots before each suspended
  edge. `returned` relates its projected local index to the raw global
  position and adds the completed parent to that prefix. A linear return
  has an empty prefix, even if its exhausted cursor came from another row.
* F186: `completed` and `preserve` carry each new equation through later
  row updates and disconnected walks. For maxima L and D over all parent
  slots (zero for no parents), the final level is `min(L + 1, 2^30 - 1)`
  and the date is `max(row timestamp, D + 1)` in mathematical integers.
  Success therefore excludes increment overflow for these rows.

The adapter uses production `dates::merge`, `resume`, `next_level` and
`next_date`. Controls discard the saved depth, ignore the timestamp floor
and substitute the root timestamp for the current row's. Initially complete
rows are preserved, not revalidated. The proof does not verify the enclosing
`Plan::generations` implementation, partial state on error, allocation, I/O
or the mapping from commit IDs to supplied edge positions.

### F187–F189 — parent identity after sorting a split layer (F148 root)

`fori_graph.rs` imports `history/src/graph/parents.rs` directly. The
`graph_ordinals.rs` adapter follows new global positions from discovery
through the inverse permutation used by the writer:

* F187: `slot` admits exactly the sums below the absent-parent word
  `0x70000000`, including rejection on machine overflow. `discover` derives
  the final count bound and consecutive positions for a sequence of new
  rows. Base hits do not participate in this sequence.
* F188: given a permutation of discovery indices in output order, `assign`
  writes the result of production `sorted` back to the indexed row. The
  bound follows from discovery. Looking up that stored position in output
  order recovers the original row, regardless of the permutation.
* F189: `translate` passes earlier-layer positions through unchanged and
  delegates only local positions to the row lookup. `check` proves exact
  acceptance for a vector of positions, preservation of each endpoint in
  order, and equality of output positions if and only if the inputs were
  equal. An out-of-range local index is not a base hit.

The base size must not exceed the absent-parent word. This checks position
arithmetic and translation, not the native sort, object-ID interning,
base search, enclosing writer loops or CDAT/EDGE byte emission. The adapter
uses a position vector in place of the field in each production row.
Controls admit the reserved word, omit the base from a sorted rank and
redirect base parents to position zero.

### F190–F192 — commit-graph parent word round trip (F148 root)

`graph_ordinals::round_trip` takes F189's translated parents through one
row of CDAT and EDGE, using production `history/src/graph/parents.rs`:

* F190: `extend` adds no words for up to two parents, otherwise exactly
  the parent count minus one, with checked addition. `pointer` derives
  the tagged word index from the total and the remaining **byte** count
  before the list. `tagged` sets the high bit without losing the position.
* F191: the adapter encodes absent and direct fields or the first parent
  and a pointer. Its big-endian witness puts the high bit on only the last
  extra parent. Production `header`, `list` and `position` accept the
  fields, stop before any supplied suffix and recover every position.
* F192: `advance` ends at exactly the writer's next word. The returned
  vector has the original length and each endpoint still identifies the
  same discovery row or earlier-layer position in the same order.

This assumes the F189 permutation and valid input positions, a complete
readable list, fewer than 2^31 total EDGE words and a representable byte
length. It checks an arbitrary row at an arbitrary prefix length, not
whole-layer sizing, self-parent rejection, paged reads, native byte
conversion or the enclosing writer. Controls charge two-parent rows,
use an eight-byte stride and omit the high bit.

### F193–F195 — whole-layer EDGE sizing and ownership (F148 root)

`graph_ordinals::layer` composes F192 over the supplied discovery rows.
Each row is a vector of global parent positions. The output order must be
an in-bounds permutation of all rows; no order of parent counts is assumed.

* F193: `size` applies production `parents::extend` in discovery order.
  `erase` and `reorder` prove the same total in output order by removing
  one row index at a time, preserving repeated widths. EDGE sizing succeeds
  exactly when the word count is below 2^31 and four times that count fits
  in `usize`. This is not a bound on the rest of the file.
* F194: `rank` counts the words before a sorted row. `owner` proves each
  word belongs to exactly one row with at least three parents. Direct rows
  may share a cursor but cannot own a word.
* F195: `assemble` computes cursors forward and joins the byte witnesses
  on return. F192 now reads each list with the actual following lists as
  its suffix. Every word represents the corresponding non-first parent
  of its owner and only the last has its high bit set. The complete vector
  passes production `parents::complete` at the discovery total.

The recursive assembly and copying are verification-only. The same F189
position bounds apply. This does not verify native sorting, plan creation,
whole-file allocation, native byte conversions or the enclosing writer.
Controls count a direct first parent as extra, double the completion stride
and repeat the first suffix word instead of preserving following lists.

### F196–F198 — self-parent admission after sorting (F148 root)

`graph_ordinals::layer` now returns a separate parent-validation verdict
alongside the assembled EDGE words. Sizing failure remains distinct from
rejection of a row. Under the F193–F195 bounds and permutation premises:

* F196: `endpoint` proves the translated parent equals the global sorted
  child position exactly when the source position named that same child
  in discovery order. A base position can equal the child's local index
  without being a self edge.
* F197: `acceptance` relates the two CDAT fields and the independently
  decoded EDGE bytes to every source slot. `round_trip` calls F154's
  `graph_admission::admit` on the emitted fields and only the words read
  for this row. It uses production `parents::header`, `position` and
  `invalid`. A loopback rejects the row even at the tagged last word.
* F198: `verdict` gives the least rejected output ordinal, if any.
  `classification` proves that acceptance is equivalent to absence of
  self edges in all discovery rows and supplies a source slot on failure.

The proof concerns the parent checks for these generated fields, not all
of `Layer::validate`, the order of I/O or general cycle detection. Inputs
already have in-range parent positions. Controls omit the self check,
retain the marker bit and ignore a current-row rejection.

### F199–F201 — generation to parent admission

`fori_graph_handoff.rs` imports production `graph/{bounds,dates,parents}.rs`
and composes `graph_path::generations` with `graph_ordinals::layer` and
`graph_admission`. It uses the same raw parent array for both stages.

* F199: `earlier` derives an in-range, strictly earlier parent date for
  every slot of a successfully computed row, even at level saturation.
  `descent` bounds a local walk by its starting date: each step spends at
  least one unit. Such a walk cannot return to its start. Its final row
  may be precompleted, but every row it leaves must be initially unseen.
* F200: `split` takes the exact subrange for each discovery row. `transfer`
  derives the writer's position bounds and absence of self edges for the
  computed rows. Only precompleted rows need supplied position bounds.
* F201: `check` distinguishes generation failure, EDGE size refusal and
  the sorted parent verdict. After successful generation and sizing the
  parent checks pass exactly when no precompleted row names itself. A
  rejection identifies a sorted row and witnesses its raw self slot.

This assumes the F181 input shapes, a permutation of discovery rows and
base plus local counts at most `0x70000000`. It does not verify native ID
lookup, sorting, the enclosing writer or full graph validation. The walk
bound makes no claim about edges leaving precompleted rows. Controls omit
the date increment, compare against the layer start instead of the child
and turn an admission rejection into success.

### F202–F204 — generation checks at sorted parent positions (F199 root)

For any initially unseen row after successful generation, `validate` in
`fori_graph_handoff.rs` takes the F186 equation at the discovery index
selected by a sorted rank. It uses the original flat parent range, an
arbitrary fitting EDGE cursor and following words.

* F202: `arrange` puts generation pairs in output order. `resolve` uses
  production `parents::local` on each position from the F192 round trip.
  A base position selects the original base pair. A local one selects
  the same discovery row as the raw slot, even for forward references.
* F203: `maxima` folds these pairs with `dates::merge`. `graph_path::replay`
  proves agreement with the original recurrence by comparing independent
  witnesses for level and date in both directions. The witnesses may
  occur at different parents or at repeated slots.
* F204: the child passes parent admission and `dates::invalid` in either
  mode. Its corrected date strictly exceeds the maximum. Its packed CDAT
  level advances unless already capped, where equality is allowed.

This requires base levels within the 30-bit limit. Generation pairs are
at the decoded value boundary; the child level goes through `dates::pack`
and `dates::level`. Date offset encoding is proved separately in F163–171.
This does not check the enclosing graph verifier, storage reads or ID sort.
Controls substitute local row zero, minimize dates and drop the saturation
exception.

### F205–F207 — sorted generation checks after corrected-date readback (F199 root)

`fori_graph_handoff::readback` uses the F204 parent checks with a view
reconstructed from one complete set of CDAT, GDA2 and GDO2 values. F163
and F199 share `graph_words.rs` and `graph_overflow.rs`; both import the
same production `graph/dates.rs` and `graph/bounds.rs`.

* F205: `project` derives discovery and output timestamp/date pairs from
  one permutation. `multiplicity` removes one index at a time, proving
  the multiset premise of F169 even when entire pairs repeat.
* F206: `decode` uses the discovery size and sorted overflow assignments
  from F171. Every output row takes its level and low 34 time bits from
  the packed fields. `lookup` checks and reads the selected offset from
  the completed image, recovering the full date, not just the low bits.
* F207: `verify_view` now also runs on this decoded view. For a row with
  the F186 recurrence, the child and all local parents selected through
  direct and EDGE positions still satisfy the corrected generation check.

The additional premises are encodable dates (at least the stored time),
30-bit levels throughout the new layer, and room in `usize` for eight
bytes per row. Base generations remain supplied. The proof works at word
boundaries, not byte conversion, I/O or the entire file writer. Controls
subtract the unmasked timestamp, drop the offset on read and confuse
sorted rank with discovery index for the packed level.

### F208–F210 — generation and readback of a fresh layer (F199 root)

`fori_graph_handoff::complete` starts with every local level zero. It calls
`graph_path::generations` once and retains the F183 failure witness on
error. Success no longer requires a supplied recurrence for each child.

* F208: `floor` and `writable` derive the 30-bit level bound and a date
  at least as large as the original timestamp, hence also its low 34 bits.
  This establishes the input conditions of the corrected-date encoder.
* F209: `suffix` advances the EDGE cursor with production `parents::extend`
  and passes the actual following lists to `verify_view` on return. The
  combined word count matches the sum of list widths. The returned maxima
  are in reverse rank order; EDGE words remain in forward order.
* F210: all sorted ranks use the same decoded generation vector. For each
  rank the two parent maxima agree with the raw discovery slots, and the
  child satisfies the capped level and strict corrected-date equations.

The adapter assumes valid ranges, matching array sizes, a permutation,
30-bit base levels, a fitting EDGE total, at most `0x70000000` positions
and room for eight bytes per local row. It does not validate precompleted
rows, native sorting, byte conversion, I/O or resource availability. The
recursive assembly is verification-only. Controls advance dates by two,
undercount each indirect list and substitute the child for its maxima.

### F211–F213 — generation selection by object ID (F157 and F199 roots)

* F211: `graph_lookup::check` now proves the F157 result for every rank
  in one call. Both roots share the fanout validation, production
  `graph/search.rs` lookup and clipped OIDL view adapters.
* F212: `identify` transfers the result through the output permutation.
  After successful validation, a discovery ID matches the key exactly
  when lookup selects its discovery index. A miss excludes all rows.
* F213: `fori_graph_handoff::find` runs F210 and uses the resulting
  generation and maxima vectors. A hit selects the forward generation
  and reverse maxima at the same sorted rank, establishing the original
  discovery row's parent bounds and recurrence without a supplied rank.

This assumes an OIDL image of the discovery IDs in the same permutation,
20- or 32-byte keys, matching lengths and F210's premises. The result is
conditional on directory acceptance; it does not prove the native sort,
OIDL emission, filesystem reads or lookup across several layers. Controls
cover losing the predecessor, dropping a hit and reversing the wrong vector.

### F214–F216 — fanout and object IDs from discovery rows (F199 root)

`fori_graph_handoff::written` takes the F210 inputs, discovery IDs and a
query, not a fanout table, OIDL image or expected rank. It assumes fixed
20- or 32-byte IDs, a permutation in strictly increasing adjacent ID order,
and a representable total ID byte length.

* F214: `graph_directory::histogram` counts in discovery order. Each bin
  is the difference between two cumulative counts. `cumulative` recovers
  all 256 endpoints without overflow, including empty and final buckets.
* F215: `cut` removes one discovery index at a time to relate each endpoint
  to the sorted ranks. `directory` appends IDs in permutation order and
  proves every OIDL slice and bucket membership, including repeated first
  bytes. Production `search::valid` and `search::accept` accept the result
  through the shared F157 validation adapter.
* F216: after successful generation, this directory cannot be rejected.
  Production bucket and midpoint search return a miss exactly for absent
  IDs, or select the matching generation and checked parent maxima.

Histogram and byte emission are verification adapters for `Plan::encode`,
not verification of that whole Rust function, native sorting, fanout byte
conversion, I/O or cross-layer selection. Controls reject an empty bucket,
lose a histogram increment and emit IDs in discovery order.

### F217–F219 — newest-first split graph lookup (F199 root)

`graph_layers.rs` composes F215 directories with production `search.rs`
and `dates.rs`. The layers are supplied in base-to-tip order. IDs can
repeat across layers but each readable directory has F214's ordering.

* F217: `locate` identifies the exact matching rank and discovery ID or
  excludes all IDs in a readable layer. An observed directory read failure
  yields no rank, not evidence that the layer lacks the ID.
* F218: `entry` distinguishes global position, raw level, corrected date,
  ordinary fallback and the two missing-overflow diagnostics. A missing
  offset word differs from a readable pointer beyond the last full word.
  Position lookup never requires entry data.
* F219: `newest` returns the highest layer with a terminal outcome. `compare`
  proves that a generation result cannot be newer than a position hit.
  Passing over the newest matching position requires a nonterminal entry;
  a missing-overflow error cannot fall through to an older duplicate.

These are adapters for `Graph::find` and `Graph::position`. They assume
consistent layer starts, supplied record fields and availability outside
those fields, stable offset reads and readable complete overflow words.
They do not verify I/O, arbitrary damaged directories, graph opening or
error text. Controls change the overflow boundary, suppress its diagnostic
and return the base layer index for every hit.

### F220 — object closure for prune

`fori_prune_walk.rs` checks production `commands/src/prune/walk.rs`. For a
finite ID domain, if the initial marks are closed and `Walk` reports the
stored edges, `drain` succeeds only with a closed set containing the old
marks and every supplied root. Discovering a new ID consumes one of the
finite unmarked IDs; a duplicate consumes a pending entry. The harness's
`drain_keeps_reachable` calls `drain` and then applies path induction to its
actual postcondition, excluding the endpoint of any root path from the dead set. Failed
reads never return a successful walk. `has_links` uses the stored type, and
`commit_edge` cannot use a declared role to skip an edge of a real tree.
The prune adapter reads the type by ID, uses the body of each non-blob,
and passes tree children by ID, not their advertised type. `Walked` has a
private constructor that only runs this walk without placement shortcuts;
`Marks::Listing` cannot supply that type to the unlink path.

Status: `partial` (V). The worklist and the type decisions are proved;
root collection, reader and parser correctness, `HashSet` equality and
membership, and the adapter's contract are not proved. The graph must be
stable for a walk (and for reused marks). It is the locally stored graph:
gitlinks are not dependencies in this repository, and shallow or promisor
edges may be excused only when their targets are absent. Placement walks
using commit graphs, pack hints or packed commit cutoffs do not meet this
contract. This is not a proof of concurrent pruning or of root completeness.
Controls omit link expansion, invert the stored blob test and use a claimed
role without the real commit gate. `prune_blob_mode_tree` exercises the
conflicting modes against the real reader.

### F221–F223 — eligibility of deletion candidates

`fori_deletion.rs` imports production `commands/src/deletion.rs`. Status:
`proved` (V) for the pure predicates on the observations below; enumeration,
observation and deletion are outside the proof.

* F221: `temporary` follows `builtin/prune.c` (`remove_temporary_files`,
  `prune_tmp_file`) and `git-prune`: only at or below the cutoff. The caller
  supplies a root `tmp_` entry and the age comparison (F02). This client
  also disallows disabled expiry, staging areas whose owner may still be
  active, and ordinary entries unless they are single-link regular files
  within the byte limit and outside reserved namespaces. No process probe,
  age observation, claim or unlink is proved.
* F222: `branch` follows `builtin/branch.c` (`delete_branches`,
  `check_branch_commit`, `branch_merged`) and `git-branch`: reject an occupied
  branch and require the applicable ancestry result (upstream, otherwise
  HEAD). Remote, forced, symbolic and broken refs do not require ancestry.
  Expected-old equality is the condition in `git-update-ref`; this client
  rechecks the observed target and occupation under the deletion reservation
  without changing the hook's unconditional old ID. Ancestry, upstream
  selection and stability of the other branch evidence are not proved.
* F223: `registration` follows the valid, unlocked backlink case of
  `should_prune_worktree` in `worktree.c` and `git-worktree`: a missing
  checkout and either a missing index or one at or below the cutoff (F02).
  Present nonregular indexes are kept. Explicit removal uses the missing
  checkout check after removing the checkout, with no age gate. Ownership,
  locks, changed inventories and ambiguous paths are separate checks (F04).

Controls bypass disabled expiry, age, owner and ordinary-file checks; drop
occupation, expected old or ancestry checks; and relax the missing checkout
or index rule.

### F224 — one-file locked replacement with a peer

`fori_replace.rs` uses an inductive state machine (V, `partial`). Either of
two writers may take each enabled step. Both can stop at any point, leaving
an orphan lock, or abort while owning it. The invariants establish exclusion,
a visible image equal to the last complete commit, and a commit history in
which each update was read at the preceding generation and compared against
its value. A completed peer update cannot be superseded by a stale plan;
the model does not restrict what a deliberate update can write.

`take` represents `Lock::take` and the exclusive `openat` in
`TempFile::create` (`core/src/files.rs`). In `refs/src/table/write.rs`,
`prepare_inner` takes the list lock before `snapshot` (`read`) and `View::plan`
(`decide`). `Publication::prepare` writes `tables.list.lock` and closes it
only after the complete list (`write_part`, `seal`). `compare` represents
`Installed::check_tables`, including the freshly read bytes versus `original`.
`Installed::commit_with` passes this comparison and the draft check to
`publication::finish` (F06), which the harness verifies. Its rename callback
follows `ClosedLock::commit_or_rollback` to `Guard::publish` and `fs::rename`.

Exclusive creation must work (`O_EXCL` or its equivalent), rename must
atomically publish the complete draft and release the same name, and every
writer must use that name and preserve others' locks. Readers use the target,
not its draft. File I/O, snapshot/cache correctness, the syscall mapping,
noncooperating writers, paired stacks, machine crashes and durability are
not proved. A child-process test exercises visibility before and after
`Lock::commit` and checks that a cooperative peer sees the new base. Model
controls bypass exclusion, read a stale generation, skip the comparison or
expose a partial draft. A production control skips the final draft check.

### F225 — supply every observed retention root, or refuse the batch

`fori_roots.rs` imports `commands/src/prune/root_set.rs`. `record` adds
exactly one named source without losing an earlier root; `into_all`
concatenates the two sequences; `finish` does not return a partially read
batch when the scan failed. Controls drop each of the nine sources or
ignore the final scan error. `read_roots` enumerates the main and linked
registrations, collecting shared refs once, private refs and HEAD per
registration, both non-null reflog endpoints, checked index entries (also
undo and cache trees), and operation files/refs. Gitlink targets belong to
another object database and are not local roots. A broken reference does
not silently vanish from the retention walk: a readable dangling symref
has no object ID, a readable direct target is retained, and a failed or
inconsistent read refuses the scan. Sparse reconstruction errors are not
ignored by retention.

Status: `partial` (V). The batch decision is proved for observations
supplied by the adapter, not the completeness of filesystem enumeration,
ref pagination, reflog/index decoding or operation-file formats. Those
inputs must describe a stable readable repository; unrelated metadata
formats and concurrent root insertion are outside this proof. As in
`reachable.c`, reflogs protect both values and recent objects are roots
when expiration asks for them; hook IDs that do not exist are not roots.
GC can project log expiration for placement, checks the recent-hook closure
before retiring packs, and rereads surviving roots before loose expiration.
`repack -ad` selects a deleting `All` plan. It collects configured recent
hook roots before inventory, rejecting a failed or malformed response. Both
ordinary and shallow walks combine those observations with the shared root
batch. This intentionally retains hook-only packed objects that Git's
standalone `-ad` can remove. Kept dependencies are checked separately. Operation-only roots are
walked but not promoted for placement. Pack retirement still needs separate
verified replacements (F03).

### F226 — refuse an invalid object before trusting its links

`fori_object_admission.rs` imports `walk::checked_kind`. A failed read
preserves the error, and a type mismatch cannot be admitted. Controls
replace errors with successful reads or accept one direction of mismatch.
Prune's destructive `Walked` and retiring full/shallow repack use this
gate to compare each claimed edge kind with the stored kind. Commits,
trees and tags are decoded, hashed and parsed. A blob with a readable
stored header is kept without reading or reporting its body, as in Git;
a damaged blob body cannot shorten the mark set because a blob has no
links. For packed deltas the stored kind is the terminal base kind, not
the tree mode or a decoded size. The large single-pack fast path classifies
headers in offset order using the existing range workers, memoizes delta
base kinds, and checks the same pack and index generations after the walk.
Other layouts resolve headers on demand. Index records and cache trees also
check their declared kinds. GC uses the same walk for recent-hook roots.
Explicit shallow/promisor edges whose object is absent are outside the
local graph; other missing objects, wrong kinds, or invalid link-bearing
bodies prevent expiration. No bitmap or placement hint constructs
`Walked`. Regressions exercise wrong kinds, missing objects and damaged
commits, trees and tags, and confirm a damaged reachable blob is kept
when prune expires an unrelated object.

Status: `partial` (V). The gate and the F220 worklist error propagation
are checked. Content verification and parsing are assumed to report
failures from the object reader; directory and pack changes during a walk
are not modeled. Header-only listing and incremental placement authorize no
expiration. The no-expiry and empty-candidate paths can only remove verified
duplicates (F02). Incremental GC uses its header-only walk for placement;
its later loose expiration uses `Horizon::prune` and `Walked`. Full GC can
seed that walk with a closed pack only when the previous walk checked all
its members without an off-pack read or fallback. The pack and index must
still be the exact checked generations, including at unlink. GC still
collects fresh roots and walks everything outside that closed set. The marked-only
promisor repack path does not delete anything. Candidate bodies are still
verified before loose unlink, and their links are reused to order removals.
Pack retirement additionally checks replacement coverage (F03) for old
members outside the retention closure. An incomplete storage
inventory during GC keeps the remaining loose files.

Object reads that differ from Git's normal reachability walk:

* Prune checks stored blob headers on typed edges instead of relying on
  the declared mode, hashes link-bearing bodies, and inventories every
  retained pack so a loose dependency of a packed object cannot be lost.
  It also verifies loose candidates, reads their links for deletion order,
  and rereads roots and generations before unlink. The ordered header scan
  reads through nearby compressed bytes to avoid per-entry I/O; a packed
  blob already classified by this scan needs no second lookup. Loose
  inventory shares a preliminary fanout lookup between siblings. A second
  enumeration uses a matching directory-entry inode only to defer the full
  file stamp to candidate verification, not to authorize removal. That
  pass marks changed files and walks their dependencies before building the
  unlink order. The final name, keep marker and generation checks remain.
* Repack checks source digests and CRCs and verifies replacement bytes and
  index rows before retiring a pack. An already checked identical inode
  does not need a second digest. Where an omitted member needs a loose
  replacement, it is materialized and verified before the old copy goes.
  Configured recent hooks are read before selection; the no-hook path does
  not launch a child.
* GC additionally projects reflog expiry, checks recent roots, and runs a
  fresh loose-expiration plan after repack. It can skip rereading link
  bodies from the same previously checked closed pack, not a replaced pack.

### F227–F228 — multi-lock reference publication and compaction

Status: `partial` (V). `fori_files_transactions.rs` models two writers
and a point reader over two loose refs and a packed-refs lock. A final
check with all reservations records the generations being changed. A
packed rewrite clears the fallback before a loose unlink; a packed-only
ref is deleted at that rewrite. Each name is published at most once
from the checked version; the reader sees only the values published for
that name. A crash can leave locks held and a prefix of a batch visible.
Production `Prepared::commit` calls `order::after` for the check barrier,
and `Prepared::finish` uses it again to require packed publication before
loose deletion. Controls bypass the barrier, packed removal, or the
one-publication rule, or omit the lock for an early read. Ordinary atomic
multi-ref writes record old values under each lock and check them
only after holding all loose reservations and any required packed reservation,
before staging a packed rewrite. The model proves that these observations
still match at that barrier. Partial batches, verify-only commands and
relocation-specific preparation keep their early checks. Name and path validation is not deferred.
The proof does not imply atomic visibility of a batch.

`fori_table_transactions.rs` models a list reservation, two writers and a
reader pinned to one manifest, for an arbitrary reference. The last row
(including a tombstone) determines the value. Compaction replaces an
unchanged segment by an equivalent row and retains the latest prefix and
suffix, including appends since selection. The reader is coherent for
its pinned manifest. Production `compact_prefix` calls `order::segment`
for the located range and passes the checked splice to the existing
`publication::finish` (F06). Controls move the base, drop a suffix or
compacted row, or bypass final validation. The base rule and splice bounds
are proved, not name lookup, reftable encoding, or table reclamation.

Both models assume cooperative exclusive reservations, exact fresh
observations and atomic individual publications. They model process stops,
not disk loss: a machine can lose unsynchronized successful writes. An
in-flight deletion can become visible before the command returns, and a
reader of loose and packed refs across separate reads has no global
snapshot guarantee. Raw I/O, lock recovery, paired stacks, and full
refinement of the production backends are not proved.

### F229 — worktree file replacement with a peer

Status: `partial` (V). `fori_worktree_replacement.rs` models one regular file,
its private saved name, one peer and a process stop at any step. It tracks
one original and one peer payload. Moving the file transfers custody; an
exclusive create or restore cannot replace a peer at the destination.
Rollback removes only a verified checkout output. Release is authorized
only for the original generation the user asked to discard or a clean
input whose raw bytes match what the index names. A peer generation is
never authorized. The invariant holds at every step, including a stop
with only the kept name. A detected conflict is reported on return; a
killed process need not report. The model cannot undo deletions or
overwrites done by the peer itself.

Production `checkout/preimages.rs` compares the moved input to the
observed identity, size and times (accounting for rename-induced ctime).
It uses `order::release` for eligibility and `order::after` for the final
check before release or restore. `checkout/execute.rs` uses the same
check barrier for rollback and exclusive create for installation.
`checkout_index::merge_preimages` hashes the file against its index ID;
it does not read the corresponding blob to authorize release. Checkout
neither archives nor rereads a local discarded file as a Git object.
Controls bypass the barriers, generation or publication checks, exclusive
installation/restoration, or output identity.

The model covers the retained-input path, not every checkout mode,
hard-link group, alias or directory move. It assumes no peer substitution
or edit in the last-check-to-unlink window, and no peer write into our
new inode while our own writes could overwrite it. It assumes the
existing timestamp representation and filesystem observations distinguish
the changes in question, and trusts atomic no-replace operations. This is process-stop recovery, not
power-loss durability or an atomic multi-path rollback.

### F230 — stash and autostash cleanup admission

Status: `partial` (V). `fori_stash_cleanup.rs` proves the production
`stash::cleanup::ready` decision: it admits cleanup only if the saved commit
is readable, the matching receipt is present, and the live path still
matches the captured path. Dropping any one of those inputs fails a
control. Push rechecks `refs/stash` and its reflog; checkout and pull
recheck their direct marker; rebase checks its journal receipt. The
capture verifier runs under the index reservation before worktree writes.
Normal, staged, and interactive cleanup use original path observations
and the checkout executor rechecks removals; untracked cleanup rechecks
its selected paths. Stash and merge-autostash tests remove the saved commit
or edit a path in the committed hook. Object readers, reference/journal publication and file
identity observations are trusted; an outside mutation after the final
check is not excluded by the proof. It does not prove stash application
or the completeness of a captured tree.

### F231 — one index generation per reader

Status: `partial` (V). `fori_index_publication.rs` models one reader pinned
to a descriptor, one planned writer and a peer publication. Draft bytes
never enter the live name before seal and atomic installation. A reader's
head and tail are from the same old or new image; a writer cannot publish
against a different base generation. Production `stage::read_open_index`
uses `order::readable` to reject short or changed reads and accepts a
detached, otherwise unchanged descriptor. `effects/index::install` uses
`order::install` to require the final base check before rename (exclusive
for an absent base). Controls open the tail at the live name, admit an
unsealed image, or bypass base, read-length or absent-target checks.
The proof assumes a sealed draft, immutable published file generations,
a correct generation comparison and atomic rename under cooperative lock
ownership. It does not cover an uncooperative in-place write or rename
between comparison and publication, split-base reclamation, or disk loss.

### F232 — concurrent loose-object reuse and prune

Status: `partial` (V). `fori_prune_freshen.rs` allows arbitrary interleavings
of one loose-object writer and one sweep with a fixed cutoff. If the sweep
sees the published reference in its root scan, it marks the object. If the
writer refreshes the named object to a time strictly beyond the cutoff,
the sweep cannot plan it at that later time, nor can an earlier old plan
pass the final stamp check. A successful freshen on a detached descriptor
is not evidence for reuse. With grace, reuse is safe in the model unless
freshening falls between the last successful comparison and unlink.

Production `write::touch_open_loose` checks that the name still identifies
the inode after `futimens`, via `freshen::reused`. A successful loose hit
returns through `ObjectStore::freshen` before a caller such as stash
publishes its reference. `Stamp::older_than_or_equal` uses `decision::old`
for planning; `prune::execute` passes its final exact stamp comparison to
`race::after_stamp` immediately before unlink. Controls remove freshening,
the named-inode check, age, root marking, or the last comparison barrier.

The cutoff is fixed for the sweep, the clock is nondecreasing, and ordinary
loose objects are immutable except for their stamps. Grace helps only when
the renewed timestamp is strictly above the cutoff, not when a writer has
waited past the grace period. The model exhibits a late freshen/reference
followed by unlink in the last-check window; Git has that same separation
between `lstat` and `unlink_or_warn` in `prune_object`. It also exhibits a
same-second immediate expiry even without a late stamp change. Immediate
expiry and stopped-operation roots are unchanged. Pack retirement,
multiple objects, filesystem refinement and durable reference publication
are outside this model. Production no longer unlinks at the checked name;
F246 covers the move aside and the second look that follow this comparison.

### F233–F237 — packet framing and sideband parsing

`compat/verify/fori_packet.rs` imports `net/src/packet/frame.rs` and the
production invalid-data constructor. Kani checks these bounded properties with
overflow, bounds and unwind checks on. Each harness covers its end; F235 also
covers both results. The Kani assumptions only select the slice lengths and
control-code domain listed below, not any property of the production result.

| ID | Bounds and property | Broken control |
|---|---|---|
| F233 | Every four-byte header: exactly four ASCII hex digits, upper or lower case, interpreted in base 16, with 3 and values above 65520 rejected. | Allow 3. |
| F234 | Any slice of length 0–3: return unexpected EOF. | Report invalid data instead. |
| F235 | Header `0006`, input length 4–8, arbitrary trailing bytes: report unexpected EOF or split exactly at byte 6 and borrow the two payload bytes. | Subtract 5 rather than 4. |
| F236 | Headers `0000`–`0002`, input length 4–8, arbitrary trailing bytes: return the right control packet and consume only the header. | Decode delimiter as flush. |
| F237 | Every slice of length 0–8: distinguish sideband channels 1, 2 and 3, borrow exactly the tail, and report invalid data otherwise. | Change channel 3 to 4. |

The harness does not check every wire length, streaming `Read`, retries,
tracing, encoding, session negotiation or transport. Local confirmation only.

### F238–F239 — packed reference page and search bounds

`compat/verify/fori_packed_window.rs` imports `refs/src/packed/window/search.rs`.
F238 proves floor alignment and an in-page offset for every `u64` byte position.
Its control shifts the page by one byte. F239 proves that the production interval
search terminates and returns the full-parse cut on success if each probe either
returns an error or brackets that cut: the next boundary is strictly after the
pivot and at most the cut, or the current boundary is between the cut and the
pivot. For an ordered sequence of parsed record boundaries, the harness derives
these inequalities from which side of the cut the record belongs to. Changing
advancement to the pivot fails termination.

`View::lower_bound` supplies the probe; this proof does not establish that its
I/O, record parsing, name comparison, peel handling or fallback implements that
probe contract for every valid file. It does not check unsorted input, descriptor
generation, or the final record decode. Local confirmation only.

### F240 — checkout protection gate

`compat/verify/fori_checkout_protect.rs` imports `work/src/checkout/order.rs`.
Verus proves the protect-mode decision for every disk classification. Modified
and untracked paths refuse; an ignored path requires explicit permission;
missing, clean and separately vacated directories pass. Reversing ignored
permission fails. This proves the gate used by `PathState::decide`, not observation
accuracy, the three-way decision, planning over multiple paths, or effect-time
revalidation and publication. Index-only and discard are outside the gate.
Local confirmation only.

### F241 — in-memory unit tests under Miri

Status: `partial` (M). Nine explicitly named tests in `run.py` exercise repository
path components, tree mode/name decoding, incomplete commit parent fields, index
varints and in-memory pack header cursors. The runner requires each exact test to
pass under Miri. Accepting a parent traversal component makes the same path test
fail against a fresh build of the broken production source. The control checks
that the selected test exercises the implementation; it is not a demonstration
of undefined behaviour. These executions exclude file and process I/O and do not
cover other inputs, concurrency or unexecuted dependency paths. The experimental
broader selection hit an unsupported hardware-specific intrinsic; it is not part
of this result. Local confirmation only.

### F242–F243 — index lock and reftable file publication steps

Status: `partial` (V). The index machine separates reservation, final write,
optional flush, close, comparison, rename, abort and stop. Its two actors model
an optimistic fori edit and a Git writer reading under `index.lock`. It checks
that neither replaces a stale base. Recovery with the newest rename visible
cannot expose torn bytes if both actors fully flush before publishing. It does
not prove that rename persists, or cover a missing or split index, hook-substituted
bytes or a peer bypassing the lock. The gate lemma checks production `order::install`;
the link from `effects/index::write`, `Held::publish` and Git `commit_locked_index`
to these steps is by inspection, not an I/O refinement proof.

The reftable machine separates final writes, file flushes, install, manifest
rename, and retirement for one stack. With fresh immutable table names, exclusive
list reservations, validated draft names drawn from the unchanged live list or
fresh installs owned by the writer, and retirement respecting that ownership,
a process stop cannot leave the
current manifest naming a missing member. `publication::finish` is imported to
check the gate; the call order in `Publication::prepare`, `Installed::commit_with`,
`compact_prefix` and the Git stack is related by inspection. F228 separately checks
logical append and compaction. These are not composed proofs of reftable semantics,
reader reopen, object availability or directory persistence. Under an abstract
recovery that can lose one new directory entry while retaining the new list,
the machine admits a dangling member even if both files' bytes were flushed.
That is a model witness, not a measured power-failure result. Controls remove
index freshness/flush requirements or allow premature manifest publication/retirement.

### F244 — finite lock retry progress

Status: `partial` (verus-tla). The released 0.1.1 source verifies directly against
pinned Verus and its bundled vstd without using the older crates.io vstd pin. The
model projects `LockTimeout::take_with_mode` by inspection: a resumed failed
retry consumes at least one positive timer quantum or returns at expiry. With a
monotone advancing clock, returning system calls and weak fairness of attempts,
`n` remaining quanta permit at most `n + 1` attempts. Arbitrary occupancy by
Git, compaction or maintenance cannot prevent termination under those premises;
a continuously free lock is eventually acquired by a pending scheduled waiter.
Neither a wall-time scheduler bound nor unconditional acquisition, termination
of `-1` waits, or maintenance/task fairness is proved. Allowing a non-decreasing retry
refutes the rank step.

### F245 — watcher overflow is sticky

Status: `partial` (Loom). A two-thread model imports the production mark and read
operations for one callback and one observer. A seen gap stays seen, and a read
following the callback's join sees the gap. The control clears on read. No
preemption/permutation cutoff; queue delivery, multiple callbacks, daemon restart
and real event ordering are outside the model. No production dependency.

### F246 — object retirement with prune, repack and two writers

Status: `partial` (V). `fori_object_retirement_steps.rs` interleaves a fori and
a Git writer with loose expiry, duplicate removal and old-pack retirement.
Prune moves the checked loose copy to a private name in the same directory
(`prune_packed::retire_loose`), compares identity, size and mtime again and
removes it or gives the name back through `race::moved`; a later collector
restores a copy left aside. A writer that has confirmed a refresh keeps a
readable or restorable copy in every state. The last copy goes only at the
removal of a checked moved file. Controls drop the replacement index check,
the second look and the dispatch in `race::moved`.

Counterexample: publishing a root for an old object without writing it (a
reference or index entry naming an existing ID) renews nothing, so a root
published after prune's last root read is still lost. A copy left aside is
unreadable to Git, and to fori until its next prune, gc or fsck. Renaming and
syscall order are by inspection.

### F247 — checkout stopped between saving and publishing

Status: `partial` (V). `fori_checkout_stop_steps.rs` has four regular files
with edited bytes. Under a process stop every edit is at its path or in its
saved copy, and the index is published only when all outputs are in place.
`checkout::order::release` is the imported decision. Counterexample in the
model, not reproduced: after power loss the cross-directory move to the saved
name can persist its removal without the new name.

### F248 — objects and names under power loss

Status: `partial` (V). `fori_publication_power.rs` keeps bytes and names apart
and lets any unflushed one persist or not. Visible publication order keeps the
objects of every published name, and a durable object satisfies it after a
crash. It imports no production code. Counterexamples of the model: with
unflushed loose objects a reference can survive without its object; a flushed
pack can lose its name before the names that depend on it; a durable reftable
can name an unflushed object.

### F260–F261 — checkout effect admission and displacement

F260 checks `admit` in `work/src/checkout/order.rs` using F240, and the
production `collect` and `record` in `work/src/checkout/plan.rs`. For an
arbitrarily long finite stream, every accumulated leaf removal or file
write has a row supplied by the observer, and its disk classification
permits that effect. Index-only rows do not license worktree effects.
Absent leaves do not produce removals. An already-kept key cannot occur
in either output if the observer issues no replacement row for that key.
Controls remove the protection gate or drop the write from a replacement.

The callback contract consumes one observation at a time, can return no
replacement, and supplies only admissible replacements. The production
closure derives those from `PathState::decide`, which calls `admit`; the
harness composes this gate with `record`. The outer closure's resolution,
path ordering and observations are not mechanically checked. In particular
`VacatedDirectory` relies on the caller accounting for the children; the
proof does not establish that fact or prove the parent-prune and directory
creation logic. No claim is made about execution-time identity or races.

F261 checks the production append step for `Plan::displace`: only the
provided, preflighted pathname is added, without dropping earlier paths.
A control skips that append. The guarantee assumes the caller's selected
names are authorized; path parsing, sort/dedup and the caller's child walk
and final identity matching are not verified here.

### F262–F263 — direct worktree effect gates

F262 checks the decision in `work_path/guard.rs` used by
`apply/files.rs::write` when publishing a replacement. The expected target
must still match, and the private draft must still be owned. Only an
observed existing target permits replacement rather than a no-replace move.
The control ignores draft ownership. Unlink-only, gitlink and error-cleanup
paths do not use this gate.

F263 checks `move_after`, used in `mv.rs::rename` for files and in `batch`.
A source error is propagated before reopening the destination. A move can
succeed only with successful reopen observations, and replacement requires
force and a destination observed before the lock. The control omits the
pre-lock destination condition. Slot equality, pathname races, syscalls,
rollback and the ordinary directory path are not covered.

### F264 — forward the retained index payload to the writer

F56 and F132 establish ordered logical retention and replay for their cut
and row-image bounds. F264 checks `effects/index/order.rs::write_encoded`:
`CheckedIndex::finish` passes its exact encoded candidate to the split/index
writer and cannot substitute an absent payload. A witness writer receives
the result of production `cuts::build`, including its exact ordered piece
sequence. The control substitutes no payload. F231 separately checks the
install gate. This does not prove edit-to-cut conversion for every index,
the actual writer callback or the equality of published bytes across split,
hook and alternate publication paths.

### F265 — recover a missing loose name after publication

`odb/src/write/recovery.rs::recover` accepts an observed present name, or
requires a successful rebuild after moving the draft, or a successful
relink while the draft still has its original name. Reversing the moved
bit fails. `Transaction::commit_with` supplies the stat and operations; the
rebuild checks the recovered bytes' ID. This is a per-name dispatch proof,
not an end-of-batch presence guarantee. The stat, rename result, hash and
callback effects, pack reuse, and a peer pruning after the last check are
outside the proof.

### F266 — select an uncontested three-way entry

`diff/src/merge/select.rs` selects the shared side or the only changed side;
three distinct stages are unresolved. A selected absence requires deletion
on a side. The control chooses the wrong side when only ours changed.
Equality must describe the compared entry or field. This is not a proof of
the subsequent directory, rename or content handling: an unresolved triple
can still merge cleanly or be recorded as a conflict.

### F267–F269 — from checkout observations to admitted effects

F267 checks the actual `PathState::decide` logic in `checkout/decision.rs`.
Two-tree changes preserve an unrelated staged entry; three-tree decisions
require the expected stage or the fast-forward exception. Returned conflict
entries preserve all three inputs. Only a mode-authorized observation yields
a worktree replacement, composed with the production `plan::worktree` selector
and F260's collection contract. This does not verify that the driver observed
or classified the right inode; equality must compare whole index entries.

F268 checks the planner's adjacent comparison/state update, absent-leaf
parent-prune admission and slice prefixes. It verifies that parent-name bytes
come from the selected child and that a streamed checkout-index chunk consumes
exactly the matching-length prefix in writer order. Actual path comparisons,
slash discovery, name-to-index lookup, body-to-object retrieval, and final
mkdir/rmdir syscalls are not verified by these contracts.

F269 verifies the production `inspect` loop driver from `checkout/observe.rs`:
acceptance requires all visits to accept. The production visitor rejects on
a failed recursive descent before approving the directory itself. The proof
assumes complete enumeration with the intended exclusions and accurate
callback observations. It does not prove descriptor traversal, ignored-file
classification, or the switch driver's mapping of tracked descendants to
future deletions. A peer may change the directory after observation.

### F270–F271 — bypass effect admission

F270 verifies that a matched existing leaf alone selects unlink. An absent
leaf is either an already-completed removal or parent-prune-only. The gate
is shared by apply and `Siblings::remove_observed`; the enclosing commands
supply the equality comparisons and handle an already-absent leaf differently.
F271 checks directory device/inode/type admission for clean and parent-pruning
identity checks, and the existing replace versus exclusive-install dispatch
for apply and mv. Correct stat values, file contents, atomicity between stat
and syscall, unobserved paths, and the final held-prefix exclusion are not
proved here. The temporary checkout-index path uses exclusive creation rather
than overwriting a worktree pathname; its lifecycle is not proved here.

### F272–F273 — numbered cuts and encoded index count

F272 checks the production numbered-stage range. It consumes an existing
stage-zero row or the exact numbered row, otherwise inserts at an empty
range. The lower-bound and exact-match callbacks must identify that row.
F273 checks the changed-splice header and decodes its big-endian count back
to the production compiler's output ordinal count. F56/F57/F132 establish
separate cut retention, visitation and v4 row replay results. Cut generation
for other edit forms, path-to-ordinal correspondence, the real byte encoder's
callbacks, and extension data are not verified as one chain. The existing
index-entry and pack-header proofs include F42/F46/F47 and F145, respectively;
there is no duplicate parser harness in this round.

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
| E15 | `read_cache/disk.rs` `create_from_disk`, `store_entry`, `cache_entry.rs` `SendEntries::alloc_after`, `CePool::alloc` | TOTAL for any map, version and position | K | partial | The reader, `parse_entry`: entries of at most 70 (SHA-1) and 82 bytes (SHA-256) with any contents, versions 3 and 4 (all others take the path of 3), a previous name of at most 3 bytes or none; unwinding limit 12, asserted. It is given the rest of the map from the position on. Storing at offset 0 with fixed extended flags: checks consumed size, entry count, flags, name lengths and previous mode. With fixed names, `create_from_disk` checks both names and compares mode, stat and hash with `parse_fields` for arbitrary field bytes (SHA-1 v4: 4 bytes after 3, copying 2; SHA-256 v3: 3 after 1; unwind 34). Separately `store_entry` checks both names for arbitrary non-NUL bytes and zero field bytes (SHA-1 v4 same lengths, supplied parsed range and prefix length, after 1 entry or 2 with a 256-byte filler to force a new chunk; unwind 12). Unwinding asserted. Also SHA-1 v4 at offset 1: 65 bytes followed by a sentinel, flags 0x9003, arbitrary 60 field bytes, `old` to `ol` plus any one non-NUL byte with or without a preceding 256-byte filler. `create_from_disk` rejects missing flags; `store_entry` on the complete slice with supplied parsed range, flags, size and prefix length checks exactly one append across both calls, returned size and new fields, previous name, mode, flags, stat and hash preserved. Unwind 8, asserted. | the texts of reports are not made. A chunk of entries has 512 bytes in place of 64 KiB. Not shown: general storage histories, layouts and previous values. Reason: Combining a successful parse with variable fields and suffix exceeded memory even with a one-byte suffix; the storage proof supplies the parsed projection. Fixed layouts cannot establish unbounded pool or alias invariants. |
| E16 | `read_cache/disk.rs` `read_eoie_extension`, `read_ieot_extension`, `load_index_extensions` | TOTAL for any map | K | proved | all files of at most 100, 84 and 84 bytes, both hash sizes, any offset. Of `load_index_extensions` one step, `extension_at`, from any offset: it stays in the file and goes on. Unwinding limits 82 and 10, asserted | the hash of any data is any hash (T5); the contents of the extensions are read by other functions |
| E17 | `pkt_line.rs` `packet_header`, `packet_length` | RT for sizes up to 65535; `packet_length` accepts exactly four hex digits | K | proved | all sizes, all inputs of 4 bytes; unwinding limit 6, asserted | |
| E18 | `pkt_line.rs` `packet_read_with_status` | TOTAL for any source buffer; lengths 0 to 2 have their special meaning, 3 and lengths above the buffer are refused | K | proved | sources of 0, 3, 4, 6 and 8 bytes with any contents behind the length, each length 0 to 9, room for at most 8 bytes, with and without the options for the newline and the side band. The lengths from 10 to 65535, and digits that are not hex, with room for at most 6 bytes; unwinding limit 11, asserted | `packet_length` gives any other length there (E17); the trace is left out |
| E19 | `refs/packed_backend.rs` `merge_updates`, `next_record` | RT of a list of references with peeled values | K, V | partial | One `write_packed_entry` record read by `parse_ref_line` and, if present, `parse_peeled_line`. Both hash sizes, arbitrary values, arbitrary peeled value or none, three non-LF name bytes. Exact written length and recovered fields at EOF and with 1 or 2 arbitrary bytes following. Longer suffixes are not quantified in Kani: by inspection the ID decoder consumes a fixed width, the name scan stops at the first LF, and the peeled parser checks the LF immediately after the ID. O09 covers merge order under its contracts; the full iterator over arbitrary lists remains open. Unwinding limit 34, asserted. SHA-1 merge_stream updates a to a different ID and adds its peeled line before retained b, all IDs fixed. Fixed header and valid one-byte names; next_record recovers both records, starts, peeled fields and exact EOF. Unwind 43. | ASCII for hex; valid fixed names and repository SHA-1; successful stream and fatal diagnostic traps. Not shown: arbitrary sequences, SHA-256 composition and file setup. Reason: the symbolic sink and unwinding bound cover two SHA-1 records, not the iterator and repository contracts for all lists. |
| E20 | `refs/packed_backend.rs` `next_record`, `find_start_of_record`, `find_end_of_record` | for any snapshot that ends in a newline, iteration advances within bounds, reaches EOF or stops with a designated fatal diagnostic | K | partial | Accepted lines end with LF within the slice: `parse_ref_line` on 0–45 bytes (SHA-1) or 0–69 (SHA-256), `parse_peeled_line` on caret-prefixed slices of 1–43 or 1–67 bytes respectively. Unwinding limit 34. Navigation on 0–14 bytes, empty or LF-terminated, starting at zero or after any LF, any remaining byte position. `Snapshot::find_location` in both modes on 0, 3, 5 or 7 bytes with the same termination and start conditions, hex width 2 and queries of 0–2 bytes: result between the chosen start and EOF inclusive, at zero or after LF, hits strictly before EOF. Unwinding limits 16 and 9 respectively, all asserted. Kani checks next_record on fixed SHA-1 files with a peeled first record: skip to the second of two records, and skip the third of three to EOF with the first region expired. Unwind 43. | fixed valid names; precomputed ordered regions; trace counter omitted; fatal paths trap. Not shown: general iterator progress and designation of every fatal exit. Reason: ordered jumps are bounded, and Kani traps rather than classifies fatal paths, including a truncated peeled line. |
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
| O03 | `read_cache/entries.rs` `add_entry`, `has_file_name`, `has_dir_name`, `name_stage_pos` and what they use, used by `read_cache.rs` `IndexState::add_entry` | without `ADD_CACHE_JUST_APPEND` a strictly sorted index stays strictly sorted; initial exclusion of stage 0 alongside higher stages is preserved unless adding a higher stage beside stage 0 of the same name | V, K | partial | Any number of entries, names of any length, all stages and options under the Verus trait contracts. Entries here are projected to name, stage, removal mark and sparse-directory status. Stage exclusion is relative to the reference list: insertion of a higher stage can leave stage 0 of the same name in place. Only the new entry can be introduced. The only old entries that may disappear are the one with the same name and stage, all stages of the name if the entry has stage 0, and with `ADD_CACHE_OK_TO_REPLACE` but not `ADD_CACHE_SKIP_DFCHECK` and neither marked for removal, those of the same stage that are a file where the other one needs a directory. On success the entry is there (with `ADD_CACHE_NEW_ONLY`: the same name and stage), and otherwise it is not added. With `ADD_CACHE_JUST_APPEND` it is put at the end. Preconditions except for plain append: the index is strictly sorted. If it is sparse, the names of its sparse directories end in a slash and no other entry begins with such a name; the reference list is the strictly sorted expansion only when the new name does not sort after the last name and the preceding entry at its insertion point is a sparse directory strictly containing it. Otherwise it is the original list. Kani checks fixed SHA-1 examples without name hash, split index, untracked cache or fsmonitor: from `[b]` insert `a,d,c` at 0,2,2; in `[a,b]` replace 1 then 0; invalidate a root-only cache tree and notify the untracked cache for `d/b` in `[a,d/b]`, preserving the list. `verify_components`: accepted five-byte regular-file paths have no adjacent slashes, with arbitrary protection switches and HFS/NTFS `.git` answers. Unwinding limits 6 and 8 respectively, asserted. | T2 as for O01. In Kani a chunk of entries has 512 bytes in place of 64 KiB, and the tables have a fixed seed. Not shown: general concrete adapter contracts, including expansion to a sorted full index, path validation outside the stated bound, and establishment of the input invariants by all callers. Reason: The Verus projection assumes adapter contracts and the concrete harnesses use fixed lists and path lengths. |
| O04 | `read_cache/entries.rs` `remove_entry`, `take_marked`, `sort_entries`, `rename_entry_at`, used by `IndexState::{remove_entry_at, remove_marked_entries, sort_entries, rename_entry_at}` in `read_cache.rs` | the index is strictly sorted afterwards | V, K | partial | Any number of entries, names of any length. `remove_entry`: the others stay in their order. `take_marked` (`remove_marked_entries`): exactly those without `CE_REMOVE` stay, in their order. `sort_entries`: the same entries in order; strictly, if no two have the same name and stage. `rename_entry_at`: the entry is removed, then addition with the new name is attempted as in O03 (add and replace allowed; success not guaranteed). Removal and rename require an in-range position. Precondition, except for `sort_entries`: the index is strictly sorted; for `rename_entry_at` also those of O03. In Kani: `IndexState::remove_entry_at` removes this entry only, from `[a,b,c]` remove the first at stage 0, or the middle entry at stage 2, in an index as in O03; unwinding limit 6, asserted. Dense SHA-1 rename and refresh adapters with survivor `bbb` and a stage-0 executable `aaa` renamed to `d/e`. The allocation adapter asserts length three and forwards the three bytes to `CePool::alloc`. Checks survivor identity and name, new key, mode and removal bit. Refresh either fails on a leading symlink or replaces the entry after a changed stat with unchanged contents. Unwind 6, asserted. | T2 as for O01; `<[T]>::sort_by` sorts. Kani as in O03. Not shown: end-to-end concrete remove and add, general refresh effects, sparse expansion and side caches. Reason: Combined rename expanded nested addition and resolve-undo paths; even the two-survivor adapter with symbolic names and flags exceeded memory. The reduced harness fixes the list, stubs filesystem and stat comparisons and disables fsmonitor; Verus assumes the adapter contracts. |
| O05 | `tree/order.rs` `base_name_compare` | a total order on the names of a tree (without NUL and slash), in which a directory sorts as if its name ended in a slash | V | proved | names of any length, all modes | T2 as for O01 |
| O06 | `tree/order.rs` `df_name_compare` | equal for a file and a directory of the same name; otherwise the same as `base_name_compare` | V | proved | names of any length, all modes | T2 as for O01 |
| O07 | tree writers of E10 | the entries of a written tree are sorted by `base_name_compare`, strictly for distinct comparator keys | V, K | partial | From the index (`cache_tree/update.rs` `update_one`, `cache_tree/level.rs` `slash_from`, `split_at_slash`), Verus: two index paths representing distinct tree entries preserve strict order, any length; transitivity by O05. Preconditions: strictly sorted stage-0 index, no directory without a slash, nonempty names without NUL, subtree counts cover all entries below (I04). Kani: `mktree.rs` and `merge_ort.rs` pass a sorted permutation of three complete entries to the serializer, strictly sorted unless two have equal names and are both directories or both non-directories. Names of 1, 2, 1 bytes without NUL or slash, independent modes 100644, 100755, 120000, 40000 or 160000, any object IDs including repeats, one hash format per tree (SHA-1 or SHA-256). Unwind 34, asserted. | `qsort()` sorts (T4); `append_tree_entry` writes its arguments (E10). Not shown: `notes.rs`, longer concrete lists and uniqueness in `merge_ort.rs`. Reason: The level lemma assumes distinct projected entries and the concrete serializer harnesses cover only three entries, not the notes writer. |
| O08 | `refs/packed_backend/records.rs` `cmp_packed_refname`, `find_location`, used by `Snapshot::find_location` | a total order; the search finds a record exactly if there is one | V | proved | Lexicographic order; any sorted records (duplicates allowed), begin within the buffer or at EOF, buffer length plus hex width below `usize::MAX`. With `start = true` (`find_reference_location`: `read_raw_ref`, iterator `seek`, exclusion starts), `Ok` iff an exact name exists; `Err` gives the insertion boundary between smaller and larger names. With `start = false` (`find_reference_location_end`: exclusion ends), `Ok` is an exact match but is not guaranteed for a present name; `Err` lies after all smaller names and all names with the requested prefix, including equals, before all other larger names. Neither mode guarantees which duplicate is returned on a hit | |
| O09 | `refs/packed_backend.rs` `merge_updates` with `refs/packed_backend/merge.rs` `merge` | the file written is strictly sorted, each name occurs once, and names without an update keep their value | V, K | partial | Verus: arbitrary strictly sorted inputs and updates, names of any length. On success the loop under the `merge.rs` contracts applies accepted changes and keeps other records, including rejected and check-only updates. `RefTransaction::prepare` sorts updates and rejects duplicates; existing file order and uniqueness assumed. Kani (SHA-1): keep or skip on a fixed two-record file with a peeled first record; old-value checks and rejection for two fixed update names, arbitrary values and flags; for any one-byte name, values and flags compare the complete output independently with deletion (0 bytes), a 43-byte record or an 85-byte peeled record. Unwinding limit 43, asserted. SHA-1 merge_stream: fixed a and peeled c, check-only, deletion or mismatching old value at a, insertion at b. Every output byte including header checked for rejection, success and early error. Unwind 43. | stream, message texts and name checks replaced; lexicographic slice comparison (T2). Not shown: arbitrary adapter sequences and filesystem effects. Reason: the Verus proof assumes the adapter contracts and Kani fixes the names and snapshot. |
| O10 | `reftable/record.rs` `LogRecord::key`, `compare_key`, `RefRecord::key`; `reftable/key.rs` `append_update_index`, `compare_log_keys` | the order of the keys is the one of (name, update index descending) | V | proved | names of any length, all update indexes. Precondition: no NUL in the name, which `cstr` cuts off for the key. The key of a reference is its name, so that its order is that of the names | `<[u8] as Ord>::cmp` is lexicographic, `u64::to_be_bytes` gives the highest byte first (T2) |
| O11 | `reftable/writer.rs` `Writer::add_record`, `reftable/key.rs` `take_next_key` | refuses a key not greater than the retained previous key; keys increase strictly within each record section and index level, given strictly ordered input at comparison boundaries | V, K | partial | `take_next_key`: any two keys; takes and retains the candidate exactly if greater, otherwise preserves the previous key. `add_record`: first two records of an already active block of an index, any two-byte keys, unwind 6; a non-increasing second key is refused, and the number of entries, the position and the encoded bytes of the block stay as they are. | Lexicographic byte comparison (T2). Not shown: ordering across all blocks of each section and level, other kinds of records, and the state of the block writer besides its bytes after a refusal. Reason: the unbounded comparison proof has no writer state and the two-record harness does not traverse block transitions. |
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
| S01 | `lockfile.rs` `LockFile::hold`, `commit`, `rollback`, `close`, `reopen`; `tempfile.rs` | the states are unlocked, open, closed; the target is changed by `commit` only, and `rollback` releases the handles and attempts cleanup of each held lock and PID file; removal requires successful unlink | K, F | partial | `/x`, `LOCK_NO_DEREF`, PID off, no stream or timeout. Hold, optional close, one legal operation and drop, including syscall errors. Descriptors closed once; only commit attempts rename, once, and not if its own close fails (an earlier failed close does not count). Rollback attempts unlink; failure can leave the name. Drop defers removal to exit. | T3; close consumes fd even on error; failed rename/unlink preserve names; absolute path, permissions and registration abstracted. Not shown: PID and buffered cleanup, longer histories, exit and interruption. Reason: the bounded trace excludes streams and PID creation and does not model real process scheduling or exit. |
| S02 | `lockfile.rs` `LockFile::hold`, `tempfile.rs` `create_tempfile_mode` | of several processes at most one holds the lock | K, F | partial | S01 options: both opens including the EINVAL retry request exclusive creation. An existing name prevents acquisition. Success disables M01's `Fs::can_create` guard until removal. Also two LockFiles with dereferencing, `/a` linking to relative `x` and direct `/x`, PID off, successful permissions and unlink: close (even on error) excludes a competing hold until rollback, then retry succeeds. | T3 atomic exclusive creation; M01 A2, same stable name. Not shown: arbitrary aliases, concurrent opens and interruption. Reason: the trace has one stable entry and no external removal or scheduler. |
| S03 | `read_cache/disk.rs` `write_locked` | the index is the old one or the complete new one after an interruption at any step, and a lock file is all that can remain | K, F | partial | All flags, skip, alternate and Boolean write/finish results: finalize with checksum and conditional sync before close; commit only on write success. Open `index.lock` fd 7, no PID file, normal destination, unwind 24: successful seal and close before LockFile commit; through rollback and Tempfile rename/delete only rename can change `index`, cleanup attempts only the lock. Also `commit_locked_index` to `other` from `index.lock`, fd 7, no skip, all flags and Boolean data, close and rename outcomes. No sync request on alternate output. Only a sealed, closed file reaches rename; automatic rollback targets only the temporary, otherwise the caller retains the lock. Unwind 24, asserted. | T3, M01 A1/A2; index sync for durability. Assume write/finalize, hooks, signal registry and syscall effects. Not shown: full serialization, hook effects, actual stops, all names and durable publication. Reason: The trace supplies fixed paths and models syscalls and callbacks, not interruption or kernel persistence. |
| S04 | `read_cache/disk.rs` `write_split_index`, `write_shared_index` | as S03, provided the previous base remains available until index replacement; a newly referenced shared index is installed before publication and any referenced base remains available while in use | K, F | partial | S03 plus all base/fallback/split outcomes and u32 identity token. With `COMMIT_LOCK`: a caller that commits the lock itself asks for no synchronization, neither of the shared index. Successful write and chmod precede rename, recording follows success, required base precedes split. Open `sharedindex_123456` fd 7 to `sharedindex.a`, unwind 24: sync request, successful close and rename before split; unlink only the temporary. | T3, M01/M02 A1–A3; repository index with index sync. Assume hash/path binding, split encoding, existing base, expiry/freshening, full fallback and callback effects. Not shown: base retention, full serialization, crash recovery or persistence. Reason: The trace models publication calls, not filesystem lifetime, encoding or actual interruptions. |
| S05 | `refs.rs` `RefTransaction` (prepare, commit, abort), `RefTransactionState` guards and `refs/dispatch.rs` | only the transitions open to prepared to closed, and open to closed, are possible; others are a `BUG` | V, K | partial | All nine state/operation dispatch decisions: five permitted, four stop. Abort on Open does not ask for the backend. That it consumes the transaction is seen from its signature, not by Kani. Verus: under the guard, validation and backend state contracts, prepare succeeds only into Prepared, abort from Prepared closes, abort from Open leaves Open for consumption, and commit closes except on a pre-lock error. The prepared hook refusal calls abort before stopping. Packed prepare with an empty queue, existing or acquired lock, acquisition and staging errors, and abort after success. Checks state, backend data cleanup and lock ownership with I/O stubbed. Unwind 4. | `BUG` stops execution. Not shown: general transition closure through hooks, forwarding and all backend paths. Reason: the callback interface passes a mutable transaction without verified state preservation; bounded packed calls cannot establish that frame inductively. |
| S06 | `refs/files_backend.rs` `do_prepare`, `do_finish`, `transaction_cleanup` | if prepare fails, no reference has changed, every retained lock use is released and, if cleanup succeeds, no lock remains | V | partial | Ordinary transactions, any final update count. Every returned staging error runs cleanup over all lock uses and closes the transaction. Assumes staging publishes nothing and records each retained use, balanced counts, successful rollback, abort and packed unlock; not process exit or panic. Cleanup visits are proved, not counted releases. | T3. Not shown: no publication by staging, balanced releases and removal of the lock files. Reason: the Verus effect contracts abstract the shared count and filesystem outcomes. |
| S07 | the same | for regular lockfile replacements and explicit deletions, after an interruption each reference has its old or its new value, and never a broken one | V | partial | Any number of updates: ordered update and loose deletion passes, with reflog deletion and successful packed phase between. Per-name result assumes distinct effective writes, complete lock files, regular file refs and no `core.preferSymlinkRefs`, atomic rename or unlink and cooperating writers. Effect bodies and initial transactions not verified. | T3. Not shown: atomicity of individual writes, initial transactions and interruption inside callbacks. Reason: Verus orders callbacks but does not execute filesystem operations or model interruption. |
| S08 | `refs/packed_backend.rs` transaction and `refs/files_backend.rs` deletion callbacks | `packed-refs` is the old or the new file after an interruption; a deleted reference does not reappear with its packed value | V, K | partial | One replacement attempt before cleanup; every loose deletion follows packed success, any count. Assumes atomic replacement, complete prepared file, unique packed names, ordinary accepted deletions, correct packed omission or absence and exclusion through loose unlink. The unbounded order proof assumes the merge result. SHA-1 merge_stream deletes shadowed a with peeled c surviving. Both outcomes of one atomic rename, files finish with update and reflog effects omitted, and successful unlink if reached. Checks survivor bytes at unlink and no unlink on failed replacement. Unwind 43. | T3; name checks, stream, rename, commit dispatch and loose unlink effects replaced. Not shown: real filesystem visibility and general omission across transactions. Reason: the stream and rename are abstract, with a single deletion and fixed survivor; interference is outside the sequential proof. |
| S09 | `refs/files_backend.rs` `check_old_oid`, `lock_raw_ref`; `refs/reftable_backend.rs` `prepare_single_update`, `do_prepare`; `refs.rs` old-OID and order helpers and `check_old_target` | an update with an old value succeeds only if the reference has this value while it is locked | K, F | partial | Same-algorithm SHA-1 or SHA-256 OIDs, arbitrary flags, empty or one-byte referent. Required OID comparison accepts only equality, rejecting dangling no-deref creation. Callback order for one file lock attempt and 0–4 initial stack requests. Shared check_old_target: arbitrary three-byte expectation and 0–3 actual bytes, distinguishing equality, missing and mismatch. Unwind 8. Files split_symref_update appends B for A. With distinct supplied lock slots, check_locked_oid compares B against the expected SHA-1 ID (one match and one mismatch) and propagates only on success. Unwind 34. | T3; successful callbacks acquire and retain the requested lock. Not shown: lock acquisition and lookup, general missing-reference handling, shared lock reuse, reftable stack routing and interference. Reason: the two-name trace abstracts lock acquisition and does not model stack or process lifetimes. |
| S10 | `reftable/stack.rs` `Addition::commit`, `compact_range`, `stack/publication.rs` | `tables.list` names only tables that exist and are complete, after an interruption at any step | V, K, F | partial | Any valid inclusive range: exact prefix, optional replacement and suffix supplied to the iterator. Any old byte prefix and pending vector, with a publisher accepting every byte slice: the list is the prefix followed by every pending name and newline in order (that it is what the publisher is given is seen in the source, and checked by Kani for the names below); success empties the cleanup set, failure preserves it exactly. One old and one added byte name, unwind 8: rename before append, no published name left for Drop. Also `a` plus `b,c` after first rename succeeds, unwind 8: second rename failure leaves only `b` pending, list failure leaves both, success publishes exactly `a,b,c` as lines and leaves neither pending. Optional compacted u8 token before list, remove only on list failure. Every nonempty range of `[a,b]` replaced by `c` or nothing in the iterator, unwind 5. `tables.list.lock` fd 7, no PID file, one line, unwind 20: write/sync/close/rename through Flock, any first failure, only lock unlinked. | T3, M04 A1/A4; reference sync, held locks, complete table effect, valid replacement range, old-file cleanup, atomic failed commit and correct path bindings. Not shown: arbitrary old-name serialization and interruption safety. Reason: the iterator and I/O checks are bounded; kernel durability, name freshness and process stops are outside the sequence contracts. |
| S11 | `reftable/stack.rs` `reload_once`, `retry_snapshot` | a reader sees the list before or after a change, and none of the states between | K, F | partial | Parse and open `a` then `b` from a two-line file, unwind 4. One list of 0–3 u8 tokens, any first failure, unwind 6: ordered opens or abort. Two distinct tokens per old and new list, optional missing name and merge failure: exact merged snapshot, retire only old unlisted handles after success. Disjoint lists if reuse disabled. Retry, unwind 6: `ab` missing `b`, unchanged list fails; retry `bc` with reuse from `ac` or `cd` without reuse from `xy`. Merge error preserves old state; success installs exactly the second generation and retires only unused handles. With a deadline of 3000 ms and every attempt at that time, three changed-list misses precede the fourth check: `Ok(None)` if loaded, `NotExist` otherwise. | T3, M04 A1/A4; atomic list input, open/reuse binds immutable table, merge and retire implement their effects. Not shown: arbitrary concurrent reloads and stops. Reason: bounded token lists do not model process schedules or file-handle binding. |
| S12 | `reftable/segment.rs` `suggest_compaction_segment` | the segment lies in the list, and the sizes form a geometric sequence after it was compacted | V | proved | any number of tables, all factors. Preconditions: the sum of the sizes times the factor fits into 64 bits (the arithmetic wraps, as in C), and the new table is as large as those it replaces together | |
| S13 | `object_file.rs` (loose objects), `pack_write.rs` `stage_tmp_packfiles`, `rename_tmp_packfile_idx` | an object or pack appears under its name only when it is complete and synchronized as configured; the index of a pack comes last | K, F | partial | Buffered and stream end token (u32), sync/close before publication, any i32 result. Both pack callers stage before idx; all rev/mtimes subsets, distinct byte tokens, prefix `p.`, unwind 10: exact destinations, `p.idx` last. `place_object` on `tmp` and `final`, both strategies, EEXIST/EIO and collision outcomes, unwind 9: only link/rename from temporary, never unlink final. | T3, M03 A1; assume completed pack/metadata, correct name binding, sync/close incl. batch barrier, matching collisions, independent bitmap and timestamp effects. |
| S14 | `tempfile.rs` `remove_tempfiles_in_signal` | when the installed fatal handler runs, it requests cleanup of exactly the owned registered temporary files and their associated directories; removal requires successful system calls | K, F | partial | Kani `s14_interrupt`: one inherited foreign node, insert two local nodes, delete the second and reuse it with a directory, then delete or rename (close and rename may fail). One fatal interruption at shared steps, descriptor only, distinct one-byte names. Exact unlink requests, directory request and live name reads. | T3; one mutator, installed handlers, successful allocations, one-slot free pool, system calls stubbed. Registration runs from filename publication to withdrawal; reserve the old name through withdrawal even after rename/unlink. Not shown: arbitrary histories, buffered streams, concurrent mutation and actual removal. Reason: shared steps of one finite single-mutator trace have no filesystem or scheduler. |

### Invariants of data structures

| ID | Production function | Property | Tool | Status | Bounds | Trust |
|----|---------------------|----------|------|--------|--------|-------|
| I01 | `packfile/window.rs` `use_window`, `window_at`, `covers`, used by `packfile.rs` `PackedGit::use_pack` | the slice starts at the offset asked for and has at least the size of a hash, or the function dies | V | proved | Nonnegative `i64` pack sizes (0 for unknown), any `i64` offset, hash sizes 20 through 32, windows with nonnegative starts and lengths fitting `i64`. The slice is what a window has from the offset on, up to the end of the window. A new window lies in the pack and is not longer than `core.packedGitWindowSize`. Preconditions: the configured window size is at least twice as large as a hash (it has two pages or more), and a pack that is open has at least the size of a hash (`open_packed_git` reads the hash at its end). The adapter uses file sizes, keeps known pack sizes and hash size stable, returns only windows passing `covers` from `find`, and terminates on access errors | T3: a mapping has the length and the place in the file that were asked for |
| I02 | `packfile.rs` `load_idx`, `object_name_at`, `object_offset`; `hash_lookup.rs` `objects_of_fanout`, `bsearch_hash` | for any `.idx` that passed `load_idx`, positions are in bounds; with sorted names and exact fanout, an object is found exactly if it is in the table (offset lookup additionally requires decodable nonzero offsets) | K, V | partial | Four-byte hashes. Version 1 (non-signature prefix) through 1048 bytes and version 2 (fixed header) through 1072: at most two objects each. Fanout space checked at the call, arbitrary count or rejection; separately all 256 words, monotonicity and last value. Name bounds for any object, CRC bounds for v2, offset lookup for any index (may return `None`). Search separately in two increasing 20-byte names: any range for first byte 255 at stride 20 or 1 at stride 24, any prefix for 0 at stride 20. O02 supplies the unbounded sorted search core. Whole-table membership requires increasing names and a fanout giving exactly their buckets. `load_idx` establishes neither; unchecked callers can miss names. No proof of `find_pack_entry_one`, which also filters zero offsets. Unwinding limits 10, 22 and 258, asserted | T2 as for O01; error texts omitted. Not shown: whole-table membership for arbitrary sizes or the offset-filtering caller. Reason: The bounded loader and two-name bucket harnesses do not compose the fanout mapping with the unbounded search proof. |
| I03 | `midx.rs`, `chunk_format.rs`, `commit_graph.rs` readers | TOTAL for any file: chunk offsets, fanout and parent positions are checked before use | K | proved | TOC at offset 8 through 72 bytes: SHA-1 with 0, 1 or 3 chunks and alignment 4; SHA-256 with 1 and alignment 1. Fanout sizes through 1028; contents separately in I02. SHA-1 layouts with arbitrary chunk ranges before the trailer: 68-byte MIDX v1/v2 with pack names up to 5 bytes, pack and offset checked independently; 1160-byte graph with name, fields, generation and filter bounds. Separately `corrected_date` for 34-bit dates, any in-range u32 position and optional overflow chunk, and `extra_edge` at any usize position, all slice lengths. Layer positions for arbitrary counts and positions at least the base count; not termination of layer search. Refusal may end the process. Unwinding limits 5 (fanouts), 6 (graph layout and reads), 8 (MIDX layouts), 14 (TOC), asserted; 258 for I02's shared fanout loop | Layouts abstract TOC and fanout results. For generation and extra edges, arbitrary words after checking the full read range. Error texts omitted |
| I04 | `cache_tree/update.rs` `update_one`, `CacheTree::invalidate` and what they use, used by `cache_tree.rs`; `read_cache/entries.rs` `add_entry`, `rename_entry_at`; `read_cache/entries.rs` `take_marked`, `finish_marked` used by `remove_marked_entries` | the entry counts of a valid cache tree cover exactly the entries of the index below its path | V | partial | Any index and cache tree with less than 2^31 entries. Each valid part has as its count the number of entries whose names begin with its path. `update_one`: if this holds before, it holds afterwards, also if no tree could be written, and on success it returns the number of entries under the base. The final skip count is zero. `invalidate` (called with base 0; recursively at most the path length) preserves the invariant for any index whose prefix counts differ only at prefixes or extensions of the path followed by a slash. `add_entry` (without `ADD_CACHE_KEEP_CACHE_TREE` and `ADD_CACHE_JUST_APPEND`) and `rename_entry_at` preserve the invariant under the adapter contracts, including correct counts after expansion. The initial tree has correct valid counts and strictly ordered, slash-free child names. Preconditions of `update_one`: `verify_cache` rejects unmerged entries, the index is strictly sorted with nonempty names, the base is empty (root call) or ends in a slash and prefixes the first name, no entry is marked with `CE_REMOVE`, and exactly the sparse directories end in a slash, with no other entry below them; for add and rename see O03 and O04. Bulk removal with invalidation: for any strictly sorted list with correct valid counts, the two filters of `take_marked` establish the initial condition for `finish_marked`. The tree fits a ghost list retaining exactly the pending removals until the last path is invalidated. Assumes the adapter exposes the compacted items, preserves the tree during compaction and satisfies the invalidation and cleanup contracts. | T2 as for O01; the object database is not looked at. Not shown: concrete adapters, initial counts from `cache_tree_read` or `prime_cache_tree`, callers suppressing invalidation, single removals, sparse expansion and `cache_tree_verify`. Reason: Verus uses abstract entry and tree contracts; the traversal does not establish the input counts or verify the callers. |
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
| U01 | `cache_entry.rs` `CePool`, `CeRef`, `SendEntries` | an entry is in bounds and aligned, a chunk is freed exactly once and after its last handle | K | partial | 64 KiB layout helpers: total name length 0..=i32::MAX, aligned cursor FIRST_ENTRY through FIRST_ENTRY + maximum stride. Concrete 256-byte chunks: short names, two entries, either cloned, all four-owner drop orders; separate rollover, swap and batch merge. A batch with 256-byte chunks rolls over on `abc` after `a,ab`. Transfer the new cursor to an empty pool, retain a clone of `a` beyond the first two drops and vary which chunk dies first and whether the pool or handle releases the second. Checks live offsets, alignment, names and each released address and count. Unwind 8, asserted. | 64-bit; successful aligned allocation, counted live owners, no leaks or count overflow. Not shown: arbitrary copy lengths, pool and drop histories, provenance and thread transfer. Reason: Finite traces and layout arithmetic do not quantify over all raw-pointer aliases or lifetimes. |
| U02 | `cache_entry.rs` `UnchangedEntries`, `preload_index.rs`, `parallel_checkout.rs` | entries that threads share are not changed meanwhile | K | partial | Two possibly aliased handles in a 256-byte chunk, either index, arbitrary flags/mode. Checks view selection and final flags/mode after preload_skip. `preload_thread` over two regular `CE_VALID` handles, aliased with both matched or distinct with only the first matched; no progress, no leading symlink, successful stat. No instrumented setter calls during the worker; after return `apply_valid` sets up-to-date on the selected handles. Unwind 8, asserted. | Single thread; live borrowed slice. Not shown: general worker inputs, other aliases, parallel checkout and thread exclusion. Reason: Sequential Kani observes entry setters, not direct cell writes or interleavings; fsmonitor application is disabled. |
| U03 | `alloc.rs` | a handle points to an initialized node of its type, in every order of `alloc_*` and `set_type` | K | partial | All legal three-step orders from empty; separately five allocations of each kind across a four-slot slab, unknowns then typed independently in order. A new node has the ID, no flags and is not parsed; then casts, marks and selected body fields; one ID (SHA-1); not all fields or mixed histories at rollover. | Allocation succeeds; set_type only on unknown nodes, to a concrete type, which the callers see to. |
| U04 | `mmap.rs`, `reftable/system.rs` | a slice has the length of its mapping and does not outlive it | K | partial | `map`, `deref`, `drop` after the size-limit check, any length, descriptor and offset. A nonempty request passes the exact range for private reading. On success the slice has the returned address and length, readable at every index, and drop unmaps exactly that range once. No mapping for length zero. Lifetimes checked by the compiler. `mmap_file`, unwind 4, successful read-only open of `t` on fd 7: failed stat or any negative i64 size gives I/O error; zero returns an empty slice without a mapping; sizes 1 through 2^47 request exactly that many bytes at offset zero, with mapping failure propagated. On success check an arbitrary byte of a nonempty mapping after descriptor close, then one matching unmap. | Size-limit check omitted; `mmap` fails or supplies stable readable memory of the requested length up to 2^47 bytes (T3). Not shown: `Send` and `Sync` safety. Reason: the single-threaded stubs cannot establish concurrent backing-file stability. |
| U05 | `tempfile.rs`, `sigchain.rs`, `progress.rs` and other signal handlers | handlers use only memory that stays valid and functions that are safe in a signal handler | review, K | partial | `compat/verify/signal_calls.py`: 16 callbacks, reviewed call sites and system interfaces; optional gitcore LLVM inventory. S14 covers bounded tempfile reads. SIGTERM: empty pop, two pushes of ignore/default, first push or restore failure, retry, exact disposition and restore before raise; full depth 64 reaches the BUG report without calling signal or changing depth. | Native lock-free atomics, stable published storage, serialized saves and disposition updates. Not shown: async safety of all callbacks and lifetimes across interruptions. It does not hold for those of clone, worktree, trace2 and the pager, which allocate as in C (`compat/verify/signal_calls.md`). Reason: the stub records raise without delivery; call inventory cannot prove indirect or runtime effects. |
| U06 | `git_zlib.rs`, `archive/archive_zip.rs`, `reftable/system.rs` | pointers and lengths given to zlib describe live buffers, and a stream is ended once in the right mode | K | partial | `git_zlib.rs` (also used by `archive_zip.rs`): one call at a time, correct kind, stable stream address, single release and header lifetime; gzip header set or replaced before deflation with window bits 31. Entry totals below 2^62; for a run, each total plus its corresponding buffer length must stay below 2^62, checked again on exit for the resulting totals. Input up to 2^40, output and checksums up to 5 × 2^29 bytes. Also two `Z_NO_FLUSH` calls from fresh inflate or level-1 deflate initialization, unwind 4, zero-filled buffers of 2 in/3 out then 3 in/2 out, first pair dropped before the second: exact replacement ranges and cumulative wrapper deltas, including `Z_NEED_DICT` without matching library input total. Reset clears totals on success and leaves them intact after end; one mode-correct teardown. `reftable/system.rs`: buffers up to 2^33 bytes; compression and inflation reject lengths at least 2^32, simulated compression bound up to 16 or above 32 bits. CRC passes length modulo 2^32, so at and above 2^32 only that prefix is checked, not full consumption. Unwind limits 4, 18 and 12, asserted. | zlib stubs (T4), synthetic compression bounds and results, one message or none. Not shown: `Send`, internal pointer retention and arbitrary histories outside the totals precondition. Reason: bounded single-thread calls exercise the wrapper, not zlib internals. |
| U07 | `grep/pcre2.rs`, `regex.rs` | pattern, subject and match data are alive and have the lengths given | K | partial | PCRE2: compile patterns up to 2^40 bytes, all wrapper options. On success the last clone releases code, context and tables; each match block is freed once. On compile failure no code or match block remains; a created context and allocated tables remain until the caller terminates the process. Execution uses pattern `x`, subjects up to 2^40 bytes, JIT only with code. Also `x` without ignore-case, locale tables or UTF, unwind 6: original, clone, original on `a`, `bx`, `xxx`, independent results and either drop order, shared live code, distinct live match blocks and exact subject ranges with or without JIT. Subjects must be what the documentation asks for the compiled pattern. POSIX: compile patterns up to 4 bytes, execute `x` on texts below 2^31 bytes, 1 or 32 groups, any flags, match within text. Both error texts separately: 0–3 arbitrary non-NUL bytes followed by NUL, checking the exact POSIX slice passed to lossy UTF-8 conversion, not the standard-library conversion itself. Unwind limits 6 and 34, asserted. Preconditions: library requirements on inputs and available memory. | Library contracts (T4); match data may be freed after its pattern. Not shown: caller input validity, foreign matching semantics and four unsafe thread impls. Reason: the single-threaded stubs check wrapper lifetimes and ranges, not callers, the foreign engine or interleavings. |
| U08 | system calls with a buffer (`read`, `write`, `getcwd`, `readlink`, ...) | the length given is not more than that of the buffer, and only the part that was filled is read | K, review | partial | `wrapper.rs`: read, pread and write on 0–4 bytes, writev on two slices splitting four bytes, at most one retry, poll with zero or one entry, getentropy on 257 bytes and gethostname on its 256-byte array. Foreign counts and data symbolic. `readlink(x)`: capacities 256–32768 doubling on exact fill, all counts including error, last index in bounds, exact length or rejection, one arbitrary byte at 256 and first byte thereafter for nonempty returns. | T3. Not shown: all later bytes, other callers and downstream consumption. Reason: the unrestricted probe across growing allocations was slow in SAT; the foreign writes themselves are outside Kani. |
| U09 | system calls with a path or string | the string ends in NUL and is alive during the call | K, review | partial | `open_once`, `mkdir`, `unlink`, `rmdir`, `rename`, `link`, `symlink`, `chmod`, `chdir`, `access`, `utime`: first argument 0–4 arbitrary bytes, second path four arbitrary bytes; embedded NUL included. Cache invalidation after successful rmdir omitted. Set/unset `AB` with any two value bytes: live C prefixes including embedded NUL; failed set of `A` with empty value reaches the fatal report with ENOMEM. | T3. Not shown: other lengths, sites and retained pointers. Reason: fixed-size stubs check synchronous arguments only; the mixed-length harness did not verify. |
| U10 | system calls that fill a structure (`stat`, `tm`, `termios`, `sockaddr`, ...) | the pointer is valid for the structure, which is read only after success | K, review | partial | `stat_with` through stat and lstat on four arbitrary path bytes and fstat on any fd; zero return fills a native stat, no initialization promised on failure. `gmtime` and `localtime` on any i64, exact input and destination, success iff filled, two fields checked on success. `display_calendar`: times 1–2^32, timezone +0100, local or UTC branch, first conversion success or retry at epoch, first calendar fields and resulting timezone. | T3, native layout T4; time stub returns null without writing or fills a complete sentinel tm; UTC epoch conversion succeeds. Not shown: other consumers and structures. Reason: callers that ignore status require separate invariants, and Rust verifiers cannot establish native initialization. |
| U11 | system calls with plain values (`getpid`, `close`, `umask`, `kill`, ...) | no memory is accessed; a descriptor is closed by its owner only | K, review | partial | `Fd::drop` after one `open_once` on `f` read-only: failure or any nonnegative fd, sole ownership, one close attempt even on close error. `start_command` requesting three pipes: failure of stderr creation or spawn, consecutive fds from 3, checked handoff and ordered close attempts including close errors. Tracing, flush and spawn stubbed. | T3. Not shown: other redirections, reuse or child-side ownership. Reason: the parent trace creates all pairs before closing and models no other process. |
| U12 | calls that need a single thread (`setenv`, `unsetenv`, `localtime`, `fork`) | no other thread runs, or the called function is reentrant | review | partial | Six sites: startup and pre-request locale changes, environment changes and daemon fork. | Caller serialization, including foreign threads. Not shown: process-wide exclusion. Reason: Kani and Verus cannot observe foreign threads or OS scheduling; assuming quiescence would assume the claim. |
| U13 | `run_command.rs` between `fork` and `exec` | only functions that are safe after `fork` are called, and nothing is allocated | review, K | partial | `compat/verify/signal_calls.py`: fork return through both exec attempts or notification and `_exit`. No explicit allocation found; macOS gitcore LLVM direct calls checked. Kani: stdin pipe, shell and command, empty env, default dispositions, silent mode. Dup or first pipe-close failure, ENOENT or ENOEXEC then EACCES: fd order, exec slices, error bytes, direct write or one EAGAIN/poll retry and exit status. | Prepared live arrays, shell and command slots, valid masks, raw errno and syscall contracts. Not shown: other setups, actual poll reachability and portability, arbitrary retries, Linux runtime or panic safety. Reason: the forked OS, scheduler and allocator are outside the bounded syscall trace. |
| U14 | `../../githttp/src/curl.rs`, `http.rs`, `expat.rs`, `imap_send.rs` | handles are live, the types of the options match, and callbacks get the pointer they were registered with | K, review | partial | Expat `parse` and `cdata`, unwind 6: null creation gives an error without delivery or free. Otherwise the stub invokes the registered text callback once with the registered user data and three arbitrary bytes. The original closure receives that exact range before a single free, on parse success or error (null error string). Source-pinned review including OpenSSL; callback declarations checked against header counterparts. Assumes library contracts, compatible pointer ABI, successful option installation, synchronous callback borrowing and slot retention through cleanup. Assumes OpenSSL input lengths fit C int (not enforced for IMAP literals) and a clean error queue for diagnostics. | T4. Not shown: curl option/slot histories, OpenSSL handle protocols or arbitrary callback and failure interleavings. Reason: source and header checks cannot establish temporal behavior inside the foreign libraries. |
| U15 | other blocks: `Send`/`Sync`, lifetimes extended, raw descriptors adopted | the reason given in the comment of the block holds | review, K | partial | Per-block review in `compat/verify/unsafe_review.tsv`. One synchronous save on stdin or tty fd 7 and two restores, job control disabled, capture and set may fail. Checked fd, saved flag token, restore attempts and ownership. | Worker locking, stable lifetimes, serialized terminal access, native callback and allocator contracts. Not shown: signal exclusion, other Sync assertions or extended lifetimes. Reason: the single-threaded trace has no handler delivery or foreign alias model. |
| U16 | `unsafe extern` declarations in `daemon.rs`, `exec_cmd.rs`, `utf8.rs`, `fsm_listen_darwin.rs`, `../../githttp/src/curl.rs`, `expat.rs` | names, types and constants match the headers of the library | C, review | partial | `unsafe_headers.py` compares 65 extern functions by arity, scalar ABI class and pointer depth with hand-translated header probes; checks widths, selected record offsets, callbacks, environ and constants, including OpenSSL. LP64 Linux and macOS CI. | T4. Not shown: opaque pointee identity, full enum ABI, version-gated curl symbols and runtime linkage. Reason: Rust verifiers see neither target C preprocessing nor the loaded libraries. |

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

* F220–F224: added object closure, stale-temporary eligibility, branch deletion,
  worktree registration eligibility and one-file replacement with two writers.
* F225–F228: added root admission, object-read acceptance, files publication
  ordering and reftable compaction preservation.
* F229–F232: added retained worktree preimages, stash cleanup admission,
  single-generation index publication, and concurrent loose-object pruning.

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
* E15: both hash formats now have their own reader and storage controls. O03 and O04 also check that reordering during invalidation and removing the wrong unmerged entry are detected.
* O01, O02: what the order of the index is has a file of its own (`compat/verify/index_laws.rs`), since the proofs of `index.rs` use it too.
* O03: said that no name has both stage 0 and a higher stage. Adding an entry of a higher stage does not remove one of stage 0, as in C.
* O03: `verify_components` checks the path after the configured length limit. E15: `store_entry` stores what `parse_entry` returned. Both can now be checked separately.
* O04: `sort_entries` can only be strict if no name and stage occurs twice.
* O03, O04: adding, removing, sorting and renaming entries are in a file of their own (`read_cache/entries.rs`), which Verus can read. They are
  generic over the index.
* I01, I04: choosing a window of a pack, and updating and invalidating the cache tree, are in files of their own now (`packfile/window.rs`,
  `cache_tree/update.rs`).
* I01: with `core.packedGitWindowSize` of 2^63 and more no window could be mapped, and reading a pack died. Now the window ends with the pack, as in C.
* O07, I04: `update_one` finds the slash with `slash_from` now, which `split_at_slash` uses too, so that both proofs speak of one function.
* O11: “refuses a key that is not greater than the last one; the keys of a table are strictly increasing” → “refuses a key not greater than the retained previous key; keys increase strictly within each record section and index level, given strictly ordered input at comparison boundaries”. Git uses separate key spaces for record sections and starts a new index sequence at each level.
* S10, S11: the split of a list around the replaced tables and the end of an addition are in `reftable/stack/publication.rs`, which Verus can read, and the loop of
  `reload_retrying` is a function of its own (`retry_snapshot`).
* E20: “TOTAL for any snapshot that ends in a newline” → “for any snapshot that ends in a newline, iteration advances within bounds, reaches EOF or stops with a designated fatal diagnostic”. Git treats malformed records as fatal input errors; a final LF does not guarantee a valid record or a normal return.
* S06: “if prepare fails, no reference has changed and no lock remains” → “if prepare fails, no reference has changed, every retained lock use is released and, if cleanup succeeds, no lock remains”. Git rolls back on the last counted release; unlink can fail, so returning a prepare error cannot guarantee removal.
* S07: “after an interruption each reference has its old or its new value, and never a broken one” → “for regular lockfile replacements and explicit deletions, after an interruption each reference has its old or its new value, and never a broken one”. With core.preferSymlinkRefs Git unlinks before creating a symlink; the name may be absent between these calls.
* S05: `prepare`, `commit` and `abort` of a transaction take the order of their steps from `refs/dispatch.rs`, which Verus can read. E19, O09, S08: `merge_updates` gives its
  stream and iterator to `merge_stream`. S08, S09: `publish_packed`, `delete_loose` and `check_locked_oid` in `refs/files_backend.rs` are functions of their own.
* O03: Old: without `ADD_CACHE_JUST_APPEND` a strictly sorted index stays strictly sorted, and no name has both stage 0 and a higher stage. Git removes other stages on insertion of stage 0, not on insertion of a higher stage (`read-cache.c:1432`). New: without `ADD_CACHE_JUST_APPEND` a strictly sorted index stays strictly sorted; initial exclusion of stage 0 alongside higher stages is preserved unless adding a higher stage beside stage 0 of the same name.
* O07: Old: the entries of a written tree are strictly sorted by `base_name_compare`. Git `mktree` sorts and emits every input entry, retaining equal keys (`builtin/mktree.c:54–59`). New: the entries of a written tree are sorted by `base_name_compare`, strictly for distinct comparator keys.
* S04: Old: as S03; an index never names a shared index that does not exist. Git manages shared-file lifetime separately from index publication; retention of referenced bases is an environmental precondition. New: as S03, provided the previous base remains available until index replacement; a newly referenced shared index is installed before publication and any referenced base remains available while in use.
* I02: Old: for any `.idx` that passed `load_idx`, positions are in bounds; an object is found exactly if it is in the table. Git checks layout and monotone counts at load time and relies on the format for ordering and bucket correspondence. Name lookup precedes the separate zero-offset filter. New: for any `.idx` that passed `load_idx`, positions are in bounds; with sorted names and exact fanout, an object is found exactly if it is in the table (offset lookup additionally requires decodable nonzero offsets).
* I04: what `remove_marked_entries` does with each removed entry is `finish_marked` in `read_cache/entries.rs`. U02: `preload_thread` gets its progress as a function, and
  `apply_valid` marks the entries after the threads have ended.
* S01. Old: “the states are unlocked, open, closed; the target is changed by `commit` only, and nothing is left behind by `rollback`”. Git releases both handles even when the filesystem denies unlink. New: “the states are unlocked, open, closed; the target is changed by `commit` only, and `rollback` releases the handles and attempts cleanup of each held lock and PID file; removal requires successful unlink”.
* S14. Old: “a signal at any point removes the active temporary files and no others”. Git installs handlers for selected signals; SIGKILL cannot invoke them and unlink can fail. New: “when the installed fatal handler runs, it requests cleanup of exactly the owned registered temporary files and their associated directories; removal requires successful system calls”.
* U05. Keep “handlers use only memory that stays valid and functions that are safe in a signal handler”. No design exception; state serialization of disposition updates as a precondition.
* U10: the conversion of a time and what `show_date` reads first is `display_calendar` in `date.rs`.
* U01, U04, U07, S05, S14, U13, O09, O11, S10: a review of the second pass found a layout that was checked with the small chunk of the proofs, models of libraries that other harnesses could have
  used without notice, controls and stops that did not tell their reason, and rows that said more than was shown. The proofs check it now, and the rows say what is left.
