# fori — a Git client built around ordered observations

The unit of optimization is a range of paths, object IDs or graph positions **between two observable actions**.
For example, read a directory once for both tracked and untracked changes, but finish any required clean
filter before deciding the blob ID. One coordinator per command owns order, publication and exit status.
Workers receive immutable ranges. They cannot publish through a stale repository singleton.

Historical proposal from December 29, 2026. [DESIGN.md](DESIGN.md) governs implementation.
G refers to Git 2.98.0, O to the contemporary ori checkout and P to the original experiments.
Line numbers refer to those snapshots. For P see [the published subset](https://github.com/mkusaka/ori/tree/a2b4fe6d37ca2cd3522c8585c67bf4ed557a7f89/proto/fast)
and [measurement notes](../../docs/FAST.md). Local result files are archival references only.
All architecture, thresholds and expected gains are proposals. No new timings or implementation are claimed.

**Assumptions.** First platforms are macOS and Linux, local filesystems with exclusive create and atomic
same-directory rename, cooperating Git writers, and ordinary Git retention periods. Files may change while
being read. Neither client can guarantee isolation against arbitrary worktree edits, broken filesystem locks,
or concurrent forced immediate pruning. Test those boundaries and document them.

Contract = identical machine bytes and status, object names, types and payloads, logical refs and logs,
index semantics including refresh and flags, worktree bytes, names, modes and links, and externally visible
effects. Match command-specific partial failures too. Human wording is free. Test patches by application
and preserve exact hunks wherever consumed as data. Pack layout and compressed bytes are implementation choices,
except when explicitly requested as machine data. Unsupported commands/options fail before mutation during rollout.
No gitcore dependency, legacy command fallback, global repository, universal transaction log, mandatory service,
virtual worktree, server implementation, SVN/CVS/P4 bridges, send-email or dumb HTTP. Retain client plumbing,
helpers, sparse/split indexes, partial clones, alternates, submodules and linked worktrees.

## Workspace and ownership

Independent stable Cargo workspace crates/fori/ (exclude from parent if needed), one lockfile, GPL-2.0-only.
Names below omit fori-. Each row is a crate and lists direct internal dependencies. Compose at the top.
Keep command modules small enough to see their effect order without tracing through a generic execution engine.

| Crate | Uses | Owns |
|---|---|---|
| core | — | byte names, validated paths/refnames, hash suites, checked cursors, error classes |
| host | core | file handles, lockfiles, child I/O, tracing, budgets, fault injection |
| repo | core, host | discovery, trust checks, path routing, format, config and environment |
| index | core, host | DIRC and extensions, sorted edits, stat rules and write guards |
| pack | core, host | streams, deltas, idx/rev, pack creation and verification |
| odb | core, host, pack | loose objects, catalogs, alternates, MIDX, batch reads and publication |
| refs | core, host | files and reftable cursors, logs, prepared transactions |
| tree | core, index | tree codecs, cache-tree, pathspec, ordered multiway walks |
| work | core, host, tree, index | tracked scan, ignores, attributes, conversion, checkout operations |
| history | core, odb, tree | revisions, graph, Bloom filters, reachability and bitmaps |
| integrate | core, tree | diff, xdiff semantics, rename scoring, merge-ort rules, apply |
| wire | core, host | packet lines, negotiation protocol, helpers, HTTP and ssh streams |
| commands | all above | per-command drivers including transfer, sequencer and maintenance |
| fori | commands, repo, host, core | argv, dispatch, output sinks, signal/exit mapping |
| watch | core, host | optional separate watcher executable and journal |

Signatures are sketches, R<T> carries a classified error with byte context. Pass narrow capabilities explicitly.

```rust
trait Suite { type Id: Copy + Ord + AsRef<[u8]>; type Digest: CheckedDigest<Id=Self::Id>; }
struct Entry<'a, I> { name: &'a [u8], id: I, stat: Stat, flags: Flags, stage: u8 }
struct Image { file: File, bytes: Box<[u8]>, stamp: Stamp }
fn discover(cwd: &Path, env: &Env) -> R<Layout>
fn open_index<H: Suite>(image: Image) -> R<Index<H>>
fn lock_index<H: Suite>(path: &Path) -> R<LockedIndex<H>>
fn publish<H: Suite>(base: LockedIndex<H>, edits: Edits<H>) -> R<WriteOutcome>
trait Objects<I> { fn read(&self, ids: &[I], into: &mut Batch<I>) -> R<Missing<I>>; }
trait RefStore<I> {
    fn scan(&self, prefix: &[u8], out: &mut RefBatch<I>) -> R<()>;
    fn prepare(&self, edits: &[RefEdit<I>]) -> R<Box<dyn Prepared + '_>>;
}
trait Prepared { fn finish(self: Box<Self>) -> R<()>; fn abort(self: Box<Self>) -> R<()>; }
trait Changes { fn since(&self, root: RootId, token: Token) -> R<Coverage>; }
fn compare<I>(range: RangeView<'_, I>, facts: &[Fact<I>]) -> Decisions<I>
fn receive<H: Suite>(input: impl Read, bases: &impl Objects<H::Id>, budget: &Budget) -> R<VerifiedPack<H>>
```

Only the driver resolves missing promisor IDs, invokes hooks and advances phases. A store can request
object checks via supplied batches. Return index hook arguments even for a failed final rename.
Edits refer to slots of one base generation, checked at the boundary. Buffers own bytes through the last
consumer. No borrowed entry survives image release. No allocation or trait call per path.

Choose H once at discovery (or protocol format selection for clone). Use [u8;20] or [u8;32], specialize
binary codecs, hashing and walks, share byte-oriented option, process and presentation code.
Use checked SHA-1 for objects and incoming integrity checks. Accept only try_finalize's Ok variant
(sha1-checked-0.10.0/src/lib.rs:92-105,126-135). Reject even Mitigated. SHA-256 uses the same streaming
contract. Hash canonical type, space, decimal length, NUL and body for object IDs. Separate file checksums.
Where dual formats are enabled, translate embedded IDs and maintain compatibility mappings before exposure.
Select one ref backend per store. Dynamic dispatch once per batch/transaction, concrete iterators inside,
flat sorted results or bounded pages for callers. No four-way specialization of entire commands.

## Observation and publication

Resolve gitfile, commondir, per-worktree HEAD/index/state, shared refs and objects, overrides including
GIT_INDEX_FILE, config precedence, includes and repository extensions. Capture invocation settings once,
with explicit rereads where Git does. Resolve attributes and ignores against the right direction, index,
tree and directory stack. Paths stay bytes. Handle case folding and Unicode aliases as filesystem questions.

Open lazily. Pin descriptors and read stable images with checked lengths and before/after metadata.
Use pread windows on large packs. Retry a changed read before effects. On a missing pack reopen the catalog
and retry by ID, never reuse an offset in another file. Recheck reftable lists around opening members.
An index, a ref scan and a pack catalog have separate lifetimes. No shared snapshot time is implied.

Index v2/v3 use offsets into bytes (compare P/core/src/lib.rs:133-165, fixed SHA-1 offsets there).
Decode v4 prefixes in blocks with restart names. Merge shared bases and expand sparse directories only
where necessary. Validate bounds, ordering, checksums when present and mandatory extensions before writing.
Regenerate or invalidate TREE, REUC, UNTR, FSMN, EOIE/IEOT and split links according to the edit and Git rules.
Preserve unrelated stages, intent, skip and assume flags. Publish new sharedindex before its referring index.
Handle timestamp granularity, core.checkStat and trustctime. Compare ambiguous contents and smudge racily
clean entries on rewrite (G/read-cache.c:2979). Never backdate or equate zero skipHash trailers.

Each driver documents reads, locks, irreversible effects, retry points and allowed residue per mode.
Pure decisions take facts, return edits or requests for more facts. Reorder independent reads by locality,
restore ordinal order before choosing errors, ties or output. Flush observable prefixes at Git boundaries.
No replay across a child call, published write or emitted record. Honor hook configuration, cwd, environment,
stdin, exit policy and reentrancy. Support long-running filter-process framing, delayed checkout, required
failure, EOL, encoding and ident in Git order. LFS runs as configured. Never cache filter results across calls.

* **Status/diff.** Merge HEAD tree and index ranges, prune valid cache-tree matches for staged comparisons
  only. Fuse worktree stat and untracked traversal where both need a listing. Honor ignore negation,
  gitlinks and pathspecs. Defer reading bodies to ambiguous stats, scoring and displayed hunks.
  Status collects before optional locking (G/builtin/commit.c:1628-1656). Try index.lock unless disabled.
  Compare the current file against the pinned base including identity, bytes and relevant timestamps under lock.
  Skip optional refresh on contention or change. Do not replay filters. Keep refresh for repeated racy files.
* **Add.** Take exclusive index.lock before pathspec processing as in G/builtin/add.c:536-545.
  Read current base under lock, resolve paths, clean and hash, install loose blobs via same-filesystem
  temporary files and no-clobber publication, verify existing objects as required. Merge sorted replacements
  and deletions in one pass, copy unchanged encoded spans when valid, write trailer, close and rename lock
  over index. Respect skip-if-unchanged and partial success options. Invoke post-index-change at the actual
  write boundary, including close-only writes (G/read-cache.c:3238-3251). Failure may leave loose blobs.
* **Commit.** Resolve expected parent. Plain staged commit refreshes and releases real index before hooks.
  With -a keep the candidate in index.lock. Partial commits stage a real candidate and a separate false
  index for the selected paths (G/builtin/commit.c:442-465,475-508). Expose the right GIT_INDEX_FILE.
  Run pre-commit, prepare COMMIT_EDITMSG and status, reread after the hook, build trees, prepare-commit-msg,
  editor if requested and commit-msg. Honor bypass flags and signing. Store commit, update HEAD via expected
  old value and reflogs, clear sequencer/merge state, finalize any held real index and discard false one,
  rerere, maintenance, post-commit and applicable rewrite hooks. A late index failure leaves the new ref.
  See G/builtin/commit.c:780,1101-1117,1133,1936-1968 and O/crates/gitcore/src/builtin/commit.rs:1847-1859.
* **Switch existing branch.** Check other worktrees, lock index, walk old/index/target together, reject
  local or untracked clobbers, recheck leading components without following replacement symlinks.
  Remove blocking paths deepest first, create parents and write/smudge files, finish delayed filters,
  update stats, publish index, update HEAD and logs, clean branch state and run post-checkout
  (G/builtin/checkout.c:962,1270-1327). No global worktree lock. Match partial checkout failures.
* **Merge.** Compute merge bases including recursive virtual bases. Share rename logic with diff.
  Preserve exact matches, basename preference, limits, similarity arithmetic, candidate truncation,
  tie order and directory counts. Parallelize score computation only. Ordered consumption matters
  (O/crates/gitcore/src/diffcore_rename.rs:387-400). Preserve conflict markers, modes, stages 1–3,
  custom drivers and renormalization. For ordinary conflicted ort merge record ORIG_HEAD, materialize
  result and AUTO_MERGE, publish unmerged index and merge state including MERGE_HEAD and MERGE_MSG.
  Clean auto-commit and fast-forward have separate hook/ref sequences. Validate each against traces.

**Ref protocol.** Validate duplicates, run reference-transaction preparing before backend locks, then
prepare and run prepared under locks. Honor veto, explicit aborted and successful committed paths including
initial-transaction exception (G/refs.c:2737-2758,2782,2812-2814). Preserve hook payload and rejection mode.
Lock affected names following Git backend order, resolve symrefs again, check namespace conflicts and
expected missing/value/target, respect timeouts. Do not retry a failed compare-and-swap as an unconditional set.

Files overlay loose on packed. Stage loose locks and required packed-refs.lock. For each update append
applicable logs then commit loose lock, remove deleted logs, commit packed deletions before unlinking loose
refs (G/refs/files-backend.c:3370-3474). Readers may see a prefix. Reftable locks tables.list.lock,
reloads stack, allocates update indices, writes sorted ref/log records and tombstones, syncs and renames
table, then syncs and replaces tables.list (G/reftable/stack.c:775-809,952). Atomic per list only
(G/refs/reftable-backend.c:1683). Compaction locks selected tables and revalidates range on list reacquisition.

**Failures.** Match Git file modes, shared permissions, component fsync and batch barriers. In durable mode
sync contents before publication and parent directories after, objects before pointers. Check short writes,
close and rename. Release only owned temporaries on failure or handled interruption. Never steal stale locks.
After SIGKILL tolerate orphan temporaries, locks, unreachable objects and partially applied multi-file changes.
Report last completed phase and recovery paths. Never roll back over another writer. Power-loss guarantees
depend on sync policy and filesystem. No private recovery step required for Git to understand published data.

## Where time should disappear

For a one-file change, carry a sorted vector of dirty prefix intervals, intersect pathspecs by binary search,
and stream matching index runs. Reuse valid subtree IDs up to the first touched ancestor. Rebuild only
changed tree nodes bottom-up at commit. A flat index rewrite still costs linear bytes. Measure those bytes
separately from file probes and hash work. Never promise sublinear cold status without coverage evidence.
For log, queue graph positions in revision order, materialize messages only for survivors. For diff and
switch, group missing bodies by pack then offset, share delta bases, and return by request slot. Bound
lookahead at the first output page so a short log or closed pager need not inflate the rest of history.
Keep startup small by loading only selected config consumers and keeping network and watcher linkage out
of the main executable. Include helper startup in end-to-end timings.

## Scheduling and reusable work

Run small commands inline. Use scoped threads over directory chunks and pack jobs, no async per file.
One coordinator polls child pipes and transport readiness, drains stderr independently, uses bounded
queues with item and byte credits. Reserve output space before dispatch, always allow the earliest item
to progress, spill oversized values to private files and run inline if no worker is available.
On cancellation close producer ends, drain/reap children and join workers before releasing guards.
Never hold a scarce worker permit while waiting for another permit or a reentrant hook.

Proposed initial limits per user per host on one local runtime directory (owner-only, verified owner and
file type, close-on-exec). Try nonblocking flock on numbered files for max(0, available CPUs minus one)
extra threads, at most three per command, and a separate 512 MiB pool in 8 MiB leases for optional caches.
Cap one receive cache at 128 MiB. Process death releases leases. Without safe shared locks use inline and
streaming paths. Bound queued FDs against the process limit. Measure mandatory arrays separately, use
external sorts for large pack indexes. These limits cover extra parallelism and caches, not all process RSS,
one foreground thread per invocation, Git or user programs. Test 1/20/150 processes including nested hooks.

**No daemon dependency.** First ship full scans and support configured Git FSMonitor. Then build an opt-in
per-user watcher with private peer-checked IPC, idle exit and bounded journal. It may answer only
Full or Changes(root identity, epoch, sequence, paths since token). Never answer clean, HEAD, config,
credentials or a command result. Keep its tokens outside .git, never masquerade as Git's FSMN provider.
Subscribe before baseline, retain a start token, scan and reconcile through a delivered barrier.
Advance only after consuming the covered range. Use separate cursors for simultaneous readers.
Match saved clean ranges to exact index image and relevant stat/config/ignore context. Recheck prior
dirty paths, ambiguous timestamps, changed paths, aliases and ancestors. Invalidate descendants on directory
or ignore changes. Exclude filters, nested repos and unsupported mounts from negative caching initially.
A gap, overflow, root replacement, new life, timeout or inconsistent context forces rescan. Linux recursive
watch installation must cover newly moved subtrees. Without reliable delivery through a cookie use hints
only for scheduling. P/core/src/journal.rs:50-66 rejects obsolete tokens. FAST.md:464-470 reports 11,414
comparisons but explicitly assumes event delivery. P/results/fuzz-watch.txt:1 records 27 losses in one seed.

## Transfer and maintenance

Implement v0/v1/v2 capability and object-format negotiation, refspecs, shallow boundaries, filters,
sideband and push reports. Local paths spawn installed Git upload-pack/receive-pack/upload-archive as
appropriate. Keep clone's local copy/hardlink rules separate. SSH uses configured command. Smart HTTP uses
a lazily started fori transport helper with libcurl multi, backpressure, TLS verification, proxies, redirects
and credential helpers. Pool only within one invocation and equivalent auth/origin policy. Batch missing
promisor requests by remote before consumption. No cross-command connection or credential broker.

* Receive into a temporary pack while parsing boundaries, computing CRCs and verifying trailer. Inflate
  whole entries, schedule OFS/REF children by offset/ID, wake forward references, resolve thin external
  bases locally and append/rechecksum as required. Bound sizes with checked arithmetic, detect unresolved
  dependencies, re-inflate evicted bases from disk (P/core/src/bin/recv2.rs:1-19). Account for live
  Arc buffers and metadata separately. Verify reconstructed IDs, collision policy, requested fsck and
  connectivity before refs. Preserve unpack limits for loose installation. No speculative checkout.
* Sync files, install applicable .keep/.promisor, .pack, optional .rev, .idx last
  (G/builtin/index-pack.c:1618-1639). Respect preexisting keeps and Git's transport unlock point
  (G/builtin/fetch.c:1464-1472). Follow shallow.lock negotiation and commit accepted shallow changes
  before exposing dependent tips. Unless appending or disabled, truncate FETCH_HEAD early. Stream ordinary
  entries during ref collection, handle per-ref rejection, buffer atomic entries until transaction success
  (G/builtin/fetch.c:1208-1224,1983-1988,2156-2166). Preserve pruning, tag backfill and maintenance order.
* Push checks leases, ancestry and pre-push, walks wants minus haves via graph/bitmaps, reuses validated
  compressed spans where bases permit, otherwise selects windowed deltas and streams ordered pack output.
  Respect thin/atomic capabilities. Update tracking refs from confirmed results. Never retry uncertain pushes.
* Share graph traversal with log and gc. Use generation numbers and changed-path Bloom negatives only
  for supported queries. Bind EWAH bitmaps to exact pack/MIDX checksum and reverse order. Extend hits
  by walking uncovered tips and loose objects. Fall back on mismatch, shallow or unsupported filters.
  Write pack and multi-pack bitmaps from verified closure and test set equality against full traversal.
* Honor gc.pid, maintenance locks, auto thresholds, hooks, reflog expiry and worktree pruning. Enumerate
  refs, reflogs, indexes of all worktrees and other Git roots. Respect kept, alternate, promisor and
  recent objects, cruft mtimes and reachability from retained objects. Repack from pinned inputs.
  Publish complete replacement packs, then dependent bitmap/MIDX and graph generations via their lock
  or chain protocols. Invalidate stale catalogs before deleting redundant inputs. Recheck keeps, identities
  and expiry before unlink. Never infer deletability from bitmap absence. Stop deletion on uncertainty.

**Dependency policy.** Local normalized Cargo.toml license fields checked at sha1-checked-0.10.0:35,
sha2-0.11.3:39, libc-0.2.192:46, crc32fast-1.5.6:40 and flate2-1.2.0:47 offer MIT. Select MIT.
Use zlib-rs-0.6.9:27 (Zlib) through flate2 with defaults off. curl-sys-0.4.91+curl-8.22.0:35
is MIT for the binding. Isolate native transport dependencies in the helper build. Require a reviewed
GPL-2.0-only compatible libcurl/TLS build (candidate GnuTLS under LGPL-2.1 with dynamic linking).
This native closure is an assumption pending audit. Pin actual resolutions and check all targets, features,
vendored sources, notices and source obligations before inclusion. Reject Apache-2.0-only and GPLv3-only
dependencies. No unchecked SHA-1 for object identity, git2, gix, Tokio or global Rayon pool. Copy narrow
Git/ori algorithms with attribution, upstream revision and differential fixtures.

## First executable slice and stop line

One owner builds this vertical slice before fan-out. Use two identical fresh fixtures per case, Git 2.98
as control and fori as candidate. Start with files/SHA-1, DIRC v2, no optional extensions except TREE,
ordinary tracked file a, clean branch main with one parentless commit, fixed identity, dates, TZ and config.
Git creates fixtures, including a valid small non-thin pack at ../in.pack containing distinct objects.
Run the following from each fixture, replacing fori with git in control. Compare after every line.

```sh
fori rev-parse --verify HEAD
printf 'second\n' > a
fori status --porcelain=v2 -z
fori add -- a
fori diff --cached --raw -z --no-abbrev
fori commit -m second
fori cat-file -p HEAD
fori status --porcelain=v2 -z
fori index-pack --stdin < ../in.pack
```

Also run Git cat-file on every incoming ID, git fsck --full and Git add/commit followed by fori status.
Repeat with a clean filter recording index.lock and transforming a, pre-commit editing the index,
reference-transaction veto, preheld lock, Git add of b between status read and refresh, truncated pack,
one-byte input chunks, stalled output and cancellation with zero extra workers. Force reverse completion.
Gate R0 requires zero unexplained byte/state/status or hook transcript differences on both platforms,
no lost b, duplicate effect, leaked live child or deadlock, no discoverable incomplete pack, reproducible
failure injection and working time/CPU/lock/byte counters. Require baseline paired reports even for losses.
This is a feasibility gate. No speed claim on restricted semantics.

## Evidence and release gates

Adapt O/compat/diff/run.py:127-172 and O/compat/state/snapshot.py:255,342,426 (index, pack, reftable)
outside the production dependency graph. Keep raw artifacts. Compare all object payloads including
unreachable additions, symbolic and peeled refs, logs, operation files, decoded index stages/stat validity,
extensions, worktree including ignored files, child inputs and exit/signal behavior. Normalize only recorded
fixture differences such as inode correspondence. Compare NUL streams bytewise. Apply patches with both
clients to independent bases. Include ambiguous renames, recursive merges, binary files, LFS and failures.

Freeze a client test manifest with explicit exclusions. Report pass/fail/unsupported/skip over the same
denominator per OS × hash × backend at one commit. Exercise Git→fori→Git and reverse, random command
sequences, invalid formats and real helper transcripts. Barrier-schedule competing Git adds, updates,
switches, repacks and gc against reads and writes. Compare to allowed Git/Git histories including lock
failure and partial visibility. Kill at each publication edge, inject short I/O, ENOSPC, EIO, failed sync,
hook edits and monitor drops. Reopen with Git, inspect residue before cleanup and check reachable closure.
Fuzz codecs, delta and path walks. Prove sorted splice preservation and token coverage on production
functions with failing mutants, state assumptions and bounds (O/docs/verification.md:3-16).

Benchmark original Git and fori release builds on the same runner, matched config, warmed and first-use
separately, stock and tuned Git, watcher off/on including daemon CPU and RSS. Reset equivalent fixtures
outside timing. Include startup through exit, clean/one edit/dense edits, small repos, Linux source,
large sparse trees, many worktrees and throttled loopback fetch through checkout. P/results/receive.txt:2-5,12-15
reports fast/1 vs Git medians 1.69/3.21 and 3.31/4.82 seconds under different rates. These motivate
rate sweeps only. Never count pack-ready time as finished clone.

Randomize balanced AB/BA pairs, batch short calls, run at least 20 pairs on each of five independent jobs
per platform. Report Git wall / fori wall (>1 wins), median paired log ratio exponentiated, p95 latency,
CPU, peak aggregate memory, bytes, syscalls, lock hold/wait and failures. Bootstrap whole jobs then pairs
for 95% intervals. Predeclare runner exclusions, publish all samples and seeds. Inconclusive means rerun
a fixed larger panel or leave undecided. Proposed gate per OS for status/add/commit/diff/log/switch/fetch
is lower bound ≥1.20 on equal-command geometric mean, ≥0.95 per primary workload, no hidden failures
and ≤1.10× aggregate CPU and memory on many-worktree runs. Freeze weights and budgets before measuring.

## Delivery and revision

Small imperative English commits directly to main. One integrator owns root manifests, lockfile, cross-crate
contracts, dispatch and CI. Register module slots before assignment. Each worker owns its crate directories,
commands/src/<feature>/ and tests/<feature>/ only. Additive interfaces first, consumers next, removal last.
Run focused checks per commit. Cut immutable validation branches at recorded main SHAs for heavy GitHub
Actions jobs. Link failures to first bad commit and fix or revert before widening support.

| Wave | Four disjoint work packages, in column order | Decision before next wave |
|---|---|---|
| R0 | Single slice above, record traces and freeze boundaries | Can each effect be explained and canceled safely? |
| R1 | index/tree/add · work/status · refs/commit · pack/odb/cat-file | Do both hashes and stores pass interchange? Are startup, copies or lock time dominant? |
| R2 | integrate/diff/merge · history/log · work/switch/worktree · wire/fetch/clone/push | Are tie order, checkout safety and transfer memory correct? Which repeated reads dominate? |
| R3 | watch/status · pack/odb/repack · history/bitmap/gc · sequencer/submodule | Do watcher savings survive full accounting? Does concurrent maintenance preserve every root? |
| R4 | plumbing · porcelain · transport matrix · differential and performance lab | Does the full fixed matrix justify release and each optional accelerator? |

Within a wave consume frozen interfaces. Split files by codec/backend/command before adding workers.
Keep FAST.md:78-94 batching and bounded receive, typed guards and optional refresh. Drop universal async,
fallback, fixed human prose, per-file clone, blind bulk stat and io_uring stat (FAST.md:324-337).
Reconsider combined read-only queries after startup profiles, dense-only bulk listings after alias tests,
and pre-lock pure hashing only with demonstrably equivalent revalidation. P/core/src/bin/add.rs:19-31
stores early and waits for a lock. FAST.md:486-491 reports extension loss and different contention outcomes.
Do not adopt those semantics. Defer nightly, private history formats and speculative pack-on-add.

## Five decisions most likely to change

| Bet | Early falsifier | Cost to reverse |
|---|---|---|
| Owned index images and offset scans | R1 allocation/copy time dominates clean status | Medium. Replace backing with paged ranges and restart tables, retest lifetimes and v4 |
| Hash specialization with batched ref dispatch | R1 instruction footprint hurts startup or ref pages dominate log | Medium. Erase cold generic drivers or specialize cursor consumers, rerun four formats |
| Scoped threads and shared leases | R0 backpressure stalls or R2 foreground starvation at 150 processes | High. Replace scheduler and transport pump, redo cancellation and resource tests |
| Watcher can safely skip work | R3 one false clean or barriers erase gains | Low correctness cost, high speed cost. Disable negative answers and retain full scans |
| Command-local ordering scales to sequencers | R2 repeated divergence in hook/index failure traces | High. Extract shared phase-specific commit and checkout routines, replay all failure schedules |
