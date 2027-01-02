# Power-loss ordering

This compares file-system writeback in the two clients, not recovery after a
process kill and not a guarantee about a drive's volatile write cache.
A checked close, lock, link, or rename is not a barrier. A file barrier does
not cover the name used to look up that file. None of the publication paths
below issues a parent-directory barrier for its final name or for deleting
its predecessor. In particular, neither `core.fsync=all` nor atomic rename
makes any of these whole operations a durable transaction.

By default both clients flush pack, pack metadata and commit-graph data;
not loose objects, refs or index data. The default method on macOS requests
filesystem writeback (`fsync`); elsewhere on Unix it is `fsync` with the
platform's ordinary hardware-flush semantics. Explicit `fsync` uses the full
barrier on macOS. For loose transactions with `batch`, both write out private
files, finish a barrier on a separate file, then move/link the private objects
into the main store. The native client uses regular `fsync` in place of the
Linux writeout-only request. A component barrier below means *only* when
that component is enabled. `all` does not add a worktree, state or standalone
reflog component. The reference defines the masks in `write-or-die.h` and
its platform method in `git-compat-util.h` and `wrapper.c`. The native
policy lives in `repo/src/storage.rs` and `core/src/sync.rs`.

| File data | Component | Default | `all` (default method) |
|---|---|---|---|
| Loose object | `loose-object` | none | before link/migration |
| Newly written pack | `pack` | before publication | same |
| Index of a pack, reverse index, ages, bitmap, multi-pack-index layer | `pack-metadata` | before publication | same |
| Commit-graph layer or flat graph | `commit-graph` | before publication | same |
| Index and newly written split-index backing file | `index` | none | before publication |
| Direct files ref, packed refs, reftable table and list | `reference` | none | before publication |
| Worktree, stopped-operation state, append-only files reflog | none | none | none |

These are the components used by the audited operations. The reference also
has an object-map component for a separate compatibility object-ID format.
Explicit `writeout-only` matches the macOS default; on Linux the native
client uses a stronger regular barrier in place of that writeout request.
No method adds a directory barrier to these publication paths.

| Data | Native order | Reference order and source |
|---|---|---|
| Loose objects | Draft in the fanout or private transaction; write compressed bytes, loose barrier, checked close; link into fanout, verify collision if already present, remove draft. Batch joins before publication. | `odb/source-loose.c` and `object-file.c`: write temp, loose barrier, close, link (rename for configured creation mode/fallback), remove temp. Batch migrates the private directory after its barrier. |
| Pack and indexes | Write `.pack`, `.idx`, `.rev` and, when present, `.mtimes`; respective data barriers and checked closes; link pack, marker/sidecars, `.idx` last. Repack verifies and flushes the selected existing inode if a link adopts it. Revalidate replacement and victim before retirement. | `builtin/index-pack.c:final`, `pack-write.c`: pack barrier and metadata barriers before publication; pack and optional reverse index before index, using the object finalizer. `builtin/repack.c` and `repack.c`: completed temporary pack/sidecars renamed into the output names, then remove obsolete packs and loose duplicates. |
| Files refs | Direct ref: write lock, ref barrier, close; append applicable reflogs; publish ref by rename/link. Symbolic ref writes target text via lock/install. Deletion rewrites the packed layer where needed and unlinks the corresponding loose entry/log with checks. | `refs/files-backend.c:write_ref_to_lockfile`, `create_symref_lock`, transaction finish: direct lock data barrier then close, reflog append before commit of loose lock. Symbolic target text is not itself synced. Delete packed entries and unlink loose refs/logs. |
| Packed refs | Buffer packed draft writes, flush the buffer; ref barrier, close, rename; verify installed generation before removing each redundant loose ref. | `refs/packed-backend.c`: write buffered draft, flush stdio, ref barrier and close; rename, then files backend prunes loose refs. |
| Reftable refs and logs | Write ref/log records and barrier in new table; prepare list lock and barrier; install table before list rename. A compaction verifies the installed list before old-table cleanup. | `reftable/stack.c` / `system.c`: table write and ref barrier, close and rename; list write, ref barrier and rename; remove obsolete tables after list installation. |
| Standalone reflogs (files backend) | Append writes and close, no append barrier; rewrites use a lock/rename. Configured ref barrier is used by some native rewrite paths. | `refs/files-backend.c`: append and close; expiry writes a reflog lock and renames it, without a standalone reflog barrier. |
| Index | Write image and checksum to lock, index barrier, checked close and install. Write/flush any new shared index before linking a split index to it. | `read-cache.c`: finalize hashfile with index component, close and commit index lock; shared backing index is installed before dependent index. |
| Commit-graph | Write, graph barrier, close, publish split layers before replacing chain; flush adopted layer data and the chain lock, commit flat lock or chain lock, expire obsolete layers. | `commit-graph.c`: finalize graph hashfile with graph barrier, close and rename layer or commit flat lock; publish chain after layers without syncing the chain; expire old layers. |
| Multi-pack-index | Write and flush metadata draft/layers and optional sidecars; flush adopted output layers, publish flat index or layers then synced chain; retire obsolete files after checking. | `midx-write.c`: finalize hashfile with metadata barrier, close and publish flat or layer; commit chain lock without syncing it, then expire old metadata/packs. A current flat index can be left unchanged by both clients. |
| Stopped-operation state | Checked writes to protected drafts and lock/rename where applicable (merge messages, sequencer state, fetch state and linked checkout registration); no state-file data barrier. Pseudo-refs written by the ref backend get its policy. | `builtin/merge.c` and `builtin/rebase.c` write several state files directly; `sequencer.c:write_message` writes lock then renames. No state-file barrier. Ref API updates use normal ref rules. |
| Worktree files (checkout, merge, stash, restore) | Verify observed preimages; unlink/replace old entries, create regular files or symlinks and write/close; the related index/ref updates have independent policies. | `entry.c:checkout_entry` / `write_entry` and `unpack-trees.c`: unlink old entry, create/write/close replacement (or create symlink); no worktree barrier. Merge and restore use the same checkout machinery; stash applies/cleans with merge, reset and checkout. |

The drivers order those publications too. Add publishes blobs before the
index. Commit publishes the object closure before the ref; a plain index
refresh precedes the ref and a prepared commit index is installed after it.
Fetch installs the pack or loose objects before writing fetched refs. GC
composes ref packing, pack replacement, pruning and graph maintenance.
Worktree add writes registration and HEAD, then initializes checkout and index.

| Operation | Native ordering | Reference ordering |
|---|---|---|
| Branch checkout | `switch.rs`: update worktree entries without a barrier, publish the index, then move HEAD using its ref policy. Path checkout, like restore, does not move HEAD. | `builtin/checkout.c`: unpack/write worktree, write and commit the locked index, then update branch HEAD; worktree writes are not flushed. |
| Merge | `merge/checkout.rs` publishes worktree and index changes; a successful commit publishes objects before the ref. A stopped merge writes merge messages and state without a state-file sync. | `builtin/merge.c`: unpack or merge into the worktree and index; update the ref after the merge commit, or write `MERGE_HEAD`, `MERGE_MODE`, and `MERGE_MSG` (`write_merge_state`) without a state-file sync. |
| Rebase | Checkout/replay publishes worktree and index changes during each step; sequencer state changes and ref updates are separate. No directory barrier links them. | `sequencer.c`: checkout/replay and update refs step by step; state messages written under locks or directly do not gain a barrier even when the index/ref components are enabled. |
| Stash push / pop | `stash.rs`: push writes closure, publishes stack ref/log, then resets or cleans worktree/index; pop applies through `stash/apply.rs`, then drops on success. Worktree writes have no barrier. | `builtin/stash.c`: `do_push_stash` writes closure and ref before reset/cleanup; pop calls `do_apply_stash` before `do_drop_stash`. A persistent drop need not imply persistence of restored files. |
| Restore | `restore.rs`: write, replace or remove selected worktree entries without a barrier; install the index separately when restoring staged state. Does not move HEAD. | `builtin/checkout.c`: `checkout_paths` writes selected paths via `entry.c`, then commits an affected index lock; `--staged` alone does not write the worktree and `--worktree` alone does not move HEAD. |

The ordering hazards are separate from those write sequences:

- A ref, index or state file can survive while an object name (even for
  flushed bytes) is lost. At default settings loose data can also disappear.
- Repack and packed refs can lose an old copy even when a later publication
  name is lost. File fsync alone cannot close that namespace window. Before
  the adoption fix, repack could also retire a durable loose copy after
  flushing only a disposable draft rather than the selected pack and index.
- A split graph rewrite or incremental multi-pack-index publication used to
  skip the data barrier when it adopted a byte-identical existing layer. The
  reference installs a freshly flushed layer in these cases. The native
  client now flushes the adopted inode before publishing the chain.
- Stash push writes the stash closure, updates its ref/log, then resets or
  cleans; pop applies before dropping the stash. Neither ordering forces
  the prior namespace writes to disk. Reset can survive when the new stash
  does not, or a drop can survive when applied worktree writes do not.
- A compacted table or graph chain can survive without its new layer, or an
  old list can survive with some predecessor entries deleted. Derived graph
  and pack indexes can be rebuilt if the required refs and object data remain.

## Parity fixes

| Weaker data ordering before the change | Corrected production path | Regression |
|---|---|---|
| Repack flushed a draft but could select a different inode, then retire durable source copies | `receive/publish.rs` compares, flushes and rechecks the adopted pack and sidecars before returning the replacement receipt; normal receive still follows the object finalizer's adoption semantics | `repack adoption` |
| A generated graph layer already present at its final name skipped the graph barrier | `effects/commit_graph.rs` verifies and flushes the pinned layer before committing the chain | `graph adoption` |
| An existing detached multi-pack-index layer or sidecar skipped the metadata barrier | `multi_pack_index.rs` verifies and flushes the existing layer; repack rollup uses the same gate before committing the chain | `midx adoption` |
| Packed-ref drafts used separate writes for fragments of each record; retaining a subset could corrupt even a tiny file written by the reference as one buffered write | `refs/src/pack.rs` buffers the draft and checks flush before syncing or installing it | Tiny packed-ref trace |

The other hazards listed above arise from a barrier neither implementation
provides for these paths. The replay therefore does not treat them as a
native-only guarantee or add barriers to change the reference behavior.

## Replay

Run `power_loss.py --scratch DIRECTORY` with the two binaries configured as
for the other compatibility tools. Use `--backend` and `--policy` to shard.
The interposer records successful calls and the simulator rejects a trace
whose no-loss replay does not match the final tree. File data and same-parent
namespace operations have separate loss decisions; cross-directory moves
have one decision per parent. Directory fsync commits that directory's
entries, not writes to files inside it. `replay` takes a prefix and a selector
for arbitrary subsets of the remaining effects: the selector receives the
record number and the individual effect. Its self-test enumerates all 16
subsets of two writes and two directory entries. The matrix samples evenly
spaced cuts and the cuts adjacent to completed barriers by default. Use
`--cuts -1` to check every completed-operation prefix under the six modeled
policies: keep everything, keep only covered effects, keep data only, keep
names only, or keep data with only namespace removals or only installations.
Additional seeded masks (`--samples`) select individual effects independently.
These trials do not exhaust every subset on large traces or cover torn
sectors, volatile caches, or every filesystem.
The comparisons use full `fsck`, object-existence checks, ref resolution and
`status`. Match the live ref milestone (old, final or a particular intermediate
value) and stash worktree position rather than the syscall ordinal. Compare actual
ref values with no-loss replay at every sampled prefix, so rollback to an
older tip counts even when the ref name survives. A loss at return needs a
reference witness at return; a native prefix can also match
reference return at the same milestone. Unmatched native prefix losses
are checked against all reference prefixes under the same loss policies.
The adoption case starts with durable loose copies, records an unflushed
pack installation, then repacks with the tested policy. Keeping all directory
edits and only flushed data must leave that repository readable. Layer
adoption uses the same policy to check exact graph and multi-pack-index
layer bytes, independently of the chain's durability.

## Disk-call faults

Run `disk_faults.py --scratch DIRECTORY --backend files OPERATION` (or
`reftable`) with interposable clients. Each fixture traces successful calls
once per class, then injects each selected fault at every observed ordinal in
that class. Use `--errors`, `--call`, `--offset` and `--limit` to select a batch.
Successful positive short writes modify only a prefix, and a simulated late
close error still consumes the descriptor. The runner reports missed sites,
publication differences, retained locks and the outcome of a fault-free
retry. It pairs client results by class, not raw ordinal. `--reject OUTCOME`
turns a named native outcome into a regression assertion. An interrupted
operation can already have published, or legitimately require continue or
abort; the direct retry does not mutate that state to make it pass. `--recover`
then probes merge/rebase abort, or quit for an already-published result, before
one more retry. `--details` emits JSON
records keyed by client, backend, command, call, fault and file, with the
original, retry and recovery diagnostics. `checkout` and `switch` refresh
the copied index before the trial and test an executable deletion, symlink
removal and a converted input in addition to a plain replacement. Use `--plain`
for same-name replacements that must not allocate an inode backup.

`reported success` counts call faults, not necessarily incomplete commands.
The interposer counts calls that would have returned ENOENT too. A clean
publication followed by a recovered unlink, removal of a redundant loose
object or old reftable, or a close of an unused lock is not a failed
publication. `incomplete reported success`, `left lock`, and `left
initializing marker` are independent checks. A retry that finds the intended
result already present is distinct from a live journal requiring abort.

Branch checkout reconstructs non-racy, stat-proven raw inputs from the old
index only after removing verified outputs. Inputs with conversion or special
flags or modes retain their inode backups. Restoration uses the observed
parent and exclusive creation; if a peer owns the name, the error names the
path instead of overwriting it.

On Linux the hosted quick replay uses `--cuts 1 --samples 1`: both backends,
both policies, starts/returns and barrier-adjacent cuts, with deterministic
additional masks. Use a dynamic client so the interposer can see its calls.
The fixtures disable case folding on both systems.

`directory_cost.py` alternates recording commands with and without one
post-command parent-directory `fsync`, using fresh copies and excluding
setup. This measures a syscall cost, not a proposed ordering or hardware
power guarantee.

Verify `odb/tests/pack_replacement_proof.rs` as a library. In separate copies,
retain the replacement `Result` without `?` and return it after discard,
or change `!same_path && verified()` to `!same_path || verified()`. Both
controls must fail verification.
