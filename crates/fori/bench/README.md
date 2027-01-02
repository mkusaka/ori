# Measuring fori

Use absolute paths to the pinned Git 2.98 (`$FORI_GIT`) and the candidate (`$FORI`).
From this directory, a fixture and plumbing check, **not** a speed result:

```sh
export FORI_BENCH=tiny
python3 test_measure.py
python3 bench.py --a "$FORI_GIT" --b "$FORI" --json samples.json
python3 join.py samples.json
python3 ab.py --a "$FORI_GIT" --b "$FORI_GIT"
python3 count.py --sizes small --a "$FORI_GIT" --b "$FORI" --json counts.json
```

Run `python3 join.py --design <full-commit-sha>` from this checkout to
read uploaded raw bench and upkeep samples via `gh` (including finished
shards of unfinished runs). The required rows follow this checkout's
panel plan, not the subset requested in a run. The overlap table lists rows
with valid samples on both systems for the same storage and reference, even
when there are too few jobs for a verdict. Keep OS, storage, reference
and cold controls separate. Only the applicable status/add controls have
cache and watcher rows. A panel needs five jobs of at least 20 pairs per
row, successful preflights and applicable upkeep checks. A lower bound
below 1.2 or a row median below 0.95 fails a complete panel. Incomplete
intervals use available valid rows only; a passing panel cannot compensate
for missing panels. A missing server observation invalidates a network row.

### Path selection

Run `python3 -B pruning.py --git "$FORI_GIT" --before "$BEFORE" --fori "$FORI"`
with two release builds. It compares stdout with Git, reports seven alternating
wall/CPU samples in milliseconds, and checks the sort/merge comparison count
on 40k and 80k tracked files. On macOS it also uses `darwin.c` to bound the
metadata calls for one file and for a dry-run removal with a racy index, directory
opens for a root-only glob, and bytes read by reset and stash with unrelated edits.
Use Git for all three binaries to check fixtures without applying candidate-only
gates. For worktree and index comparisons run `path_selection.py` and
`refresh_selection.py` from `../tests/compat` with `--git "$FORI_GIT" --fori "$FORI"`.

To isolate process overhead, build `cargo build -p fori-commands --example read_batch`
and run `read_batch 10 head` in a fixture. Compare its output and elapsed time with
ten separate `fori --no-optional-locks rev-parse HEAD` calls. `version`, `config`,
`log`, `index`, and `status` select the other queries in `commands/examples/read_batch.rs`.
Each dispatch rediscovers the repository; the benchmark shares no index snapshot.

### Checking loopback HTTP setup

Run `python3 -B test_measure.py LoopbackHTTP -v` from this directory. These
checks bind real loopback sockets without starting a benchmark or building
clients. A reverse lookup fails the check immediately, even if the host
resolver normally answers quickly.

`net.py` serves bodies serially. `http_profile.py` and `net/tls/clone_cost.py`
use threaded listeners so an idle keep-alive connection does not block a
second client. All three bind `127.0.0.1` on an ephemeral port and retain the
numeric address and assigned port, including after wrapping a TLS listener.
This only removes name resolution during server setup. It does not change
client DNS, TLS verification, helpers, request accounting or time limits.

### Reading cached jobs

`python3 join.py raw-ubuntu-*.zip` reads one root `samples.json` per archive
(up to 16 MiB) without extracting files or contacting the network. Plain JSON
inputs still work. Use one revision and platform per invocation; local files
do not prove provenance. Supply each job once, not both its ZIP and its JSON.
Repeated files, duplicate operation names within a job and inconsistent group,
reference or cold flags for the same name are errors. Job numbers in the
additional tables start at one in argument order. These are diagnostics, not
`--design` verdicts. Both joins exclude untracked-cache rows without evidence
of fewer directory opens on reuse, including older samples without a probe.

The diagnostic intervals use 2,000 seeded resamples of pairs **within one
job**. Their units are milliseconds, not ratios. Positive gaps mean more wall
time for fori. They do not estimate variation across machines. Keep the
original ratio and its job-level bootstrap for performance decisions.

### One-hour diagnostic

Dispatch `fori-bench.yml` with `operations: hour`, or use a branch such as
`fori-ci/bench-hour-perf10-1`. Both select exactly ten warm SHA-1/files rows:

- Kernel: `log`, `log-path`, `rev-list-count`, `show`, `staged` distinguish
  history output, tree comparisons, traversal, one patch and index reads.
- Go: `status-clean`, `commit-a`, `switch-far`, `fetch-ssh-little`, `clone-ssh`
  cover the worktree, recording, sibling writes, loose receive and a full checkout.

The ten rows do not measure Asked by tools, Worktrees or Upkeep. For a separate
warm hour supplement, use `fori-ci/bench-groups-hour-1` at the same commit.
From `bench/`, preview the plan with:

```sh
GITHUB_REF_NAME=fori-ci/bench-groups-hour-1 python3 shards.py bench --runners
```

This selects two small SHA-1/files
shards per replica, five replicas per OS, 20 pairs per operation:

- Worktrees: add, list, remove and simultaneous status, add and commit in
  20 linked worktrees. The list row batches five starts per arm.
- Upkeep: gc, repack and commit-graph write, not pack plumbing. The summary
  excludes unfinished checkpoints and failed pack-size or peak-memory checks.

Read the final workflow summary by OS and machine. Do not pass these archives
into the ten-row preview or `hour_compare.py`; they have different schedules.
A missing or invalid replica makes the run incomplete. Even a complete small
panel lacks Go worktrees, larger upkeep fixtures and other storage formats;
`join.py --design` excludes the supplement. Use the DESIGN batches for acceptance.

On standard `fori-ci/bench-hour-*` pushes, the `hour-linux` job publishes
`hour-linux.md` as soon as the Linux matrix succeeds, without waiting for
Mac runners. It checks the ten Linux receipts, operation and pair counts,
then uses the same sorted inputs and `join.py` as the final summary. It
lists the CPU model per replica and reports different machines separately.
This is a diagnostic subset, not a complete speed verdict. The final
`join` still reads both platforms' raw artifacts and does not depend on the
preview. Manual runs and the wider `bench-hour-perf13-*` panel skip it.

Two shards × five replicas × two systems = 20 sample jobs, 20 pairs per row.
Allow five minutes to plan, up to 45 for the two parallel hosted builds,
two 20-minute waves at five slots per system and 15 minutes to join,
excluding queue delays. Check both per-system summaries for ten
valid rows. The plain-only selection is not a complete DESIGN verdict.

### Linux ARM placement pilot

Keep ordinary sampling on hosted ARM until the configured pool passes a
matched pilot. On Linux sampling steps only, set `FORI_ARM_SAMPLE=hosted`
or `pool` to match the actual runner source. Hour samples, transfer profiles
and depth replicas support this control. The hour preview requires the
matching control on `fori-ci/bench-hour-pilot-{hosted,pool}-*` runs.
The scored candidate and its receipt are still fori. In a separate warm-up
and 20 unscored pairs the same launcher runs the reference `git --version`
on **both** sides, reversing order every pair. `host.arm_sample` retains
both wall times in ns, the reference SHA-256, source and logical CPU count
available to this process (affinity); `host.cpu` records the model.

From `bench/`, use two complete hour caches at the same revision:

```sh
python3 hour_compare.py --arm-pilot --pool-label "$FORI_LINUX_ARM" ubuntu-24.04-arm HOSTED POOL
```

Supply the configured runner label independently, not a value inferred from
the samples. Each cache needs the trusted artifact manifest, ten raw ZIPs
including `client.json`, and a complete `jobs.json` snapshot. Refresh stale
snapshots after `hour-linux` succeeds. Pilot mode checks the branch family,
job attempt, hosted producer, restoration and receipt steps, sample hashes,
ARM executable identity and preview. All hosted samples must be in group 0;
the pool samples must use the supplied label and one positive runner group.
The `ubuntu-24.04-arm` panel names the artifact schema on **both** sides,
not the pool's actual placement. `--jobs` remains a hosted-only check, not
a substitute for pilot mode. Separately corroborate the producer download
and binary digests with `ci/arm_handoffs.py` and the job logs. The control
needs one Git binary digest throughout. Compare corresponding artifact slots,
not pooled machines: print each median ratio and the median and nearest-rank
p95 of `max(a/b, b/a) - 1`. Keep hosted if either deviation widens in any
slot, controls are missing, or placement cannot be verified. This conservative
screen can reject equally noisy runners by chance; a short process probes
launch noise, not sustained I/O or network contention. It never changes a
score, filters a pair or moves jobs automatically. Profiles without this
control must stay on hosted. Do not use pilot subsets as DESIGN evidence.

### Compare two completed runs offline from `bench/`
`python3 hour_compare.py ubuntu-24.04-arm BEFORE AFTER` (or `macos-26`).
Each directory needs the run's artifact list (`artifacts.json`, with an
`artifacts` array) and the named `raw-*.zip` files for the selected system.
Use trusted manifests. The tool checks SHA-256 digests, one run and revision
per set, distinct artifact IDs, the exact two shards and all five replicas,
start counts, valid pairs and network observations. It rejects incomplete
or expanded schedules. Change is the new Git/fori ratio divided by the old;
above one favors the new result. Resample jobs then pairs independently for
each run, not by matching replica numbers across runners. Read both clients'
absolute times too. A ratio change alone does not isolate a patch's effect.
Compare median CPU and peak RSS in the second table, especially on short
walks where reduced CPU need not mean lower elapsed time. Service details
follow each run in shard order (kernel then Go, replicas 1–5).

For fetch rows with exactly one nested service in every arm, the comparison
also prints the mean paired fori minus Git differences before, during and
after service. Unlike separate medians these add up to the mean wall gap
(before rounding). Compare the median and maximum paired after-service
gaps to spot a long tail without dropping any pairs from the mean or ratio.
The median of `fori wall − Git wall / 0.95` computed
within pairs estimates the typical reduction needed at fixed Git time.
It is not the threshold test, a confidence bound or removable CPU time.

For `fetch-ssh-little`, check how many pairs fall strictly below 0.95 and
how often those misses coincide with both higher CPU and longer post-service
wall time for fori. These counts distinguish a persistent gap from an isolated
stall; they do not replace the job-level estimates or establish causation.
Then inspect both ends of the paired after-service gap.
The comparison names the source archive and one-based pair even in CPU
subsets. Each extreme shows wall, service, after-service and total CPU for
both arms of **that pair**, not independent extremes. Ties show the first
occurrence. These diagnostics do not remove samples or change the estimates.

New warm single-start rows retain `fetch_first`: one `a` (Git first) or
`b` (fori first) per pair. Each two-pair block reverses the initial random
order. Compare median paired wall and after-service gaps by order to check
whether going second matters. Old rows report unknown order; JSON member
order is not evidence. The hour reader rejects incomplete or unbalanced
order records and missing or mixed resource evidence within a run.

The launcher already collects `wait4` counters. Both arms now keep system
CPU (part of total CPU), minor and major faults, input blocks and voluntary
and involuntary context switches. These describe the whole command and
waited children, not just its post-service work. CPU can exceed wall time.
A long wall interval with little extra CPU does not identify a scheduler,
storage or network cause. Compare against other pairs on the same CPU
model before investigating; do not subtract CPU or service to infer idle time.

#### Group comparisons

The `Hour subset` lines compare geometric means only when every scheduled
member of the group is present in both panels. The CPU report combines
matching fixtures within each machine type so Looking includes both Go
status and the four kernel operations. Operations measured together share
job resamples; different fixtures and runs are drawn independently. Missing
fixtures never borrow rows from a different machine. The operation table
shows both runs' intervals and the interval for the change. Network includes
both SSH little fetch and SSH clone. A strong clone result can lift the
mean while fetch still misses the floor; the report names every operation
below 0.95. The short revision count is a diagnostic, not one of the six
Asked by tools operations. Neither hour schedule gives that group a score.
The summary keeps diagnostic rows but excludes them from group means, even
when they ran alongside DESIGN operations. A group with no valid DESIGN
operation has no score. A measured subset is not a full group verdict.

#### Short revision counts

The warm `rev-list-count` row starts each client twice after one restore.
The score still uses each arm's mean wall time. CPU remains the mean and
RSS the maximum. The two starts are not independent pairs. For each pair the row
keeps `count_first` (`a` for Git first or `b` for fori first, reversed on
the next pair in the block). Each arm's `count_starts` lists the two
launcher results in execution order, including the `wait4` counters above.
No extra commands or tracing run between starts. The hour reader checks
that both starts reproduce the reported means and peak. Older jobs without
these fields provide aggregate comparisons only; mixed coverage is invalid.

`hour_compare.py` shows the median paired excess over Git/1.2 for wall and
CPU, in microseconds. Positive wall excess is how much faster fori would
need to be at fixed Git time. For new panels it also counts pairs missing
1.2 on the first start only, second only, both or neither. Exactly 1.2 is
not a miss. Compare the first Git launch with the first fori launch and
likewise for the second, separately by which client ran first. Resource
gaps are fori minus Git, not divided by the target. A gap on both starts
is not explained by a first-start penalty alone. This cannot separate
process startup from traversal. Do not filter pairs or treat this short
shallow workload as the full Asked by tools group.

#### Transfer profiles

For the corresponding ARM transfer profiles use
`python3 hour_compare.py transfer BEFORE AFTER` with the manifests and all
three `transfer-profile-*.zip` files per run. These are ratios of full-command
medians (five independent starts per client, not paired samples). Compare
fori's process-tree `pread64` totals separately from successful receiver
pack/index reads, repeated bytes and untimed closure visits. Each field
shows old → new. A dash means unavailable, not zero. The reader checks
both clients before separating CPU models. All fetch rows from one run must
have the same receiver fields. The receiver's successful call count must fit
inside the process-tree count, and the range unions must fit the number of
calls and bytes. These checks can reject inconsistent summaries; they cannot
recover missing events from a trace.

Mixed panels and transfer comparisons split automatically; use `--by-cpu`
to also show subsets for a homogeneous panel. Controlled samples must match
on model, logical CPU count and source. Legacy rows with only the model
stay separate from controlled samples. Check runner labels and hosting class in job metadata
separately. Unmatched and unknown models, including older transfer archives
without `host.cpu`, get no model-specific estimate. Subsets with fewer than
five independent jobs cannot establish a speed verdict. A job must report one
consistent model across all operations and both clients, even in a transfer ZIP.
For unmatched fetch profiles only, a separate table retains work counters
without ratios or durations. Those counts can still vary with the environment.

`bench.py` and `transfer_profile.py` hash the candidate executable once before
measurement. `hour_compare.py` requires a single `host.candidate_sha256` across
all rows for the selected system in each run. Older runs with no digests are
marked `not recorded`. Compare the reported SHA-256 with the build log; matching
consumer files alone do not prove the producer or identify a revision. The ZIP
digest is a separate check. Different systems and revisions need not match.

Add `--jobs` when each directory also has a complete `jobs.json` from the
same run. This checks the selected hosted matrix (exact label, group 0), shared
build and restore steps when present, and successful setup and upload. Use a
fresh snapshot for completed samples, not a list saved while they were queued.
Wait is job creation to start, not time blocked by dependencies. The CI action
includes the build on older runs but only control setup with shared builds.
First job creation to last selected upload includes dependencies and queueing,
not dispatch delay or the final join. These durations describe scheduling,
not command performance. Check both systems and the workflow inventory before
calling a whole run complete.

For all seven groups and the shortfalls from run 52509511730, use
`fori-ci/bench-hour-perf13-1` instead. Preview with
`GITHUB_REF_NAME=fori-ci/bench-hour-perf13-1 python3 shards.py bench --runners`.
It keeps the ten warm rows, adds the short kernel tools and `log-20`, Go
`head`, `staged`, `status-untracked`, `add-all`, `stash` and `worktree-list`, a larger SSH fetch
and small upkeep. Include the Git-primed cache controls and Linux cold rows.
The four shards use two jobs per OS, 20 pairs each: 16 samples plus plan,
two builds and join, with the same two-wave budget. This is diagnostic, not
five hosts.

Each system builds its own native release once. A queued or failed build
on one system does not block samples on the other. Check that the SHA-256
printed by each restore matches that system's producer. Each sample still
installs its own Git and runs on a separate hosted machine. Compact runs
use three Linux and two Mac slots. The APFS-only plan omits Linux entirely.
The join checks the exact artifact names and both platform verdicts before
reporting. It includes only planned, nonempty sample files. If one platform's
join fails, its partial table is discarded and the other join still runs.
A failed download suppresses both tables because files may be truncated.
Missing or extra artifacts, a failed matrix or a failed join keep the job
red and mark the summary as diagnostic. The APFS-only plan does not require
a Linux table. A successful join is not a performance acceptance result.

### Complete revision

For Asked by tools, `fori-ci/bench-design-local-sha1-files-1` already
schedules `head` (`rev-parse HEAD`), `branch`, `for-each-ref`, `ls-files`,
`batch` (`cat-file --batch`) and `merge-base` on small, Go and Linux.
Check all 18 operation and fixture combinations per system, separately
for each storage format, cache condition and runner model. `local` means
non-network operations on hosted runners, not a workstation benchmark.

Point all twelve `fori-ci/bench-design-{local,net,upkeep}-{sha1,sha256}-{files,reftable}-1`
branches at **one** commit. Each combination runs both systems, five jobs per
shard per system and 20 pairs per job. Preview any one with `GITHUB_REF_NAME=`
set to its full branch name and `python3 shards.py bench --runners`. Use
`join.py --design` above for the combined verdict, not a single run's summary.
Do not mix exploratory samples at this revision with the acceptance run.

|Batch per storage combination|Jobs|Planning minutes per job|Runner minutes|
|---|---:|---:|---:|
|local (compact panels and many files)|110|10–25|1,100–2,750|
|net (full and paced)|80|10–25|800–2,000|
|upkeep (small, Go, kernel)|30|10–30|300–900|

These are estimates excluding queues, not measured bounds. Stage the batches;
each allows ten concurrent jobs and 90 minutes per job. Public sources stay
pinned SHA-1 in the cache. SHA-256 jobs stream the same snapshots through
fast-export/import and compare paths and modes before checkout. They measure
re-encoded objects, not the identical compressed bytes. The many-file diagnostic
changes every path in 100 directories of 100 files (10 by 10 for tiny); checkout
starts clean and replaces every file. It is separate from the DESIGN means.
Git's watcher control primes its built-in daemon and restores the watched
index without replacing the socket. Like the cache control it compares to
plain fori, not to a separately primed candidate.

Network pairs include upstream service wall time. The summary shows the sum
of service lifetimes separately; raw pairs also retain invocation counts and
maximum service RSS. A complete local clone can copy directly without a service.

With exactly one nested service on each side, `join.py` shows the paired wall
gap outside the service. Subtract the service lifetime from each command first,
then compare fori to Git within the pair. Separate medians need not add up.
Both launchers use the same monotonic clock. `before_server_ns` ends just before
spawning the service; `after_server_ns` starts when its wait returns. The two
plus `server_ns` must equal `wall_ns`. These spans include wrapper work and
scheduling, not just negotiation or verification. Old jobs lack the split;
zero or multiple calls have no single interval to subtract.

`fori-ci/bench-push-*` runs a separate warm diagnostic: up-to-date push,
one-commit push and no-change fetch over local and SSH transports on small
and Go. Each of five jobs per OS and fixture includes both transports, with
20 pairs per row. The summary subtracts the local median paired fori − Git
gap from the SSH one within each job, then takes the median across jobs.
For the wall interval it resamples jobs jointly and pairs independently
within each transport. A positive gap is a relative SSH penalty, not an
estimate of SSH startup alone. Transport order is fixed; wrappers and
scheduling also affect the result. These jobs do not enter the DESIGN gate.

The loopback script rejects a different host, service or repository and
never evaluates the remote command. For service-accounted pushes, restore
both clients and receivers separately after the timed pairs and record the
client stream sent to a live upstream receiver. `push_wire.a` and `.b`
contain counts, not the raw stream. An up-to-date push must send exactly
`0000`; the tip alone would also match if nothing ran. Updates must have
one expected old/new/ref command, a flush and a nonempty pack with a valid
trailer. Check the receiver tip and connectivity as well. Compression and
capabilities need not match. The transfer replay uses the same recorder.

For `fetch origin` with service accounting, restore the candidate snapshot
once more after the native pairs. Record Trace2 `fetch/closure_objects` from
this untimed client only. Require the same output, successful exit and expected
remote tip. The service table lists each completed walk separately. A count
includes distinct (object, expected kind) visits within that walk, not bytes,
unique objects across walks or a duration. `no event` means a successful client
without a reported walk; `0` means an observed empty walk. A dash means the
probe is unavailable. Never infer closure time from these counts, or compare
ordinary fetch to a depth request with different connectivity boundaries.
The transfer profile records the same list in its untimed receive probe.
`boundary_blob_edges` counts blob entries in verified negative subtrees
checked in a sorted batch rather than by individual `stored_header` calls.
`boundary_headers` counts distinct entry headers parsed in a successful
batch, including delta bases. It can exceed the edge count (extra bases)
or be smaller (repeated IDs). The scan resolves kinds without inflating
bodies; requested deltas still require a valid compressed size prefix.
A whole blob already in the ordered buffer needs only a type check and a
size terminator within nine bytes. Split or longer headers go through the
full parser, including the tenth-byte overflow check. Both paths count as
one header. Neither proves that the body is readable.
A failed batch retries ordinary checks. Those visits appear in
`closure_objects`, but the abandoned batch is not counted as successful.
These counters are not additive. Older rows without header counts are not
proof that the client performed a batched type check.

`fetch_phases_us` records the client's main-thread Trace2 regions in the
separate restored fetch probe, not in a native pair. `hour_compare.py`
prints individual probes in execution order. For each matched CPU, the
warm hour comparison also ranks median phase durations for one-commit SSH
fetches when every job has the same seven loose-install phases. A retry,
missing trace or different path suppresses that ranking. With `--by-cpu` no phase
durations are printed for unmatched jobs. Look for these labels:

- `verify_received` drains pending work, resolves deltas and checks existing
  objects and links. `install_loose` or `install_pack` publishes objects.
- `negative_trees` verifies an excluded parent and its root. A kept pack can
  also connect the wanted commit to this parent through a short chain of
  received single-parent commits. A merge, shallow cut, missing edge or
  full 64-entry table prevents the chain shortcut. `walk_objects` checks
  the ordinary closure and collects excluded blob edges. A many-commit
  fetch can therefore move work from the walk into the three batch phases
  below; compare the complete paths, not the walk times alone.
- `boundary_lookup` finds packed offsets, `boundary_sort` orders and
  deduplicates them, and `boundary_parse` checks headers, delta prefixes
  and pack identity. `boundary_retry` means individual checks were needed.

These regions can repeat; a failed fast path still costs work. They omit
streaming, ref and receipt updates and other command overhead. Trace2 itself
costs time. Do not subtract them from a service gap, infer a missing phase
cost zero, or compare them to untraced Git durations.

`closure_reused_lookups` counts resident pack-index searches skipped on
verified non-blob reads after an exact header lookup, one count per successful
`closure_objects` walk. This excludes the negative-parent witness and the
separate batched blob scan. A skipped search is not a skipped body, hash,
pack read or syscall. Zero means no reuse; older probes omit this field.

`collision_index_bytes` lists index lengths for early bulk reads during
incoming collision checks. Such a read requires more than 48 distinct
nonempty buckets among the first 96 items, excluding possible loose hits.
Only the first index is eligible, and only above 64 KiB through 1 MiB.
This avoids preliminary page reads, not the fresh catalog after publication.
Look for fewer receiver index calls and repeated bytes, not necessarily
fewer large prefix reads. Ordinary promotions do not emit this event.

A verified negative tree walk samples the first 96 deferred blob edges
once. With one already opened pack, no temporary pack or MIDX routing,
and more than 48 distinct nonempty fanout buckets, the reader can promote
a paged index of at most 1 MiB before walking the remaining trees. Trace2
`odb/boundary_index_bytes` records the prepared image size, not the number
of bytes saved. `odb/boundary_index_retry` indicates a failed hint; the
normal lookups still determine success and error order. Compare receiver
`.idx` calls and repeated bytes, not just the final full-image read.

`boundary_direct_rows` and `boundary_direct_hits` cover the selected index
of each successful boundary batch. The first edge selects a pack normally.
If its index is already resident, has 4,096 to 65,535 rows and the remaining
requests number at least half the rows, a temporary 16–128 KiB table records
the exclusive end of each occupied 13–16 bit name prefix. It uses twice the
row count rounded up to a power of two, capped at 65,536 slots. Construction
checks strict name order and fanout. Only exact full-name matches in the
last four rows ending there bypass binary search; other requests fall back
to normal lookup. Earlier versions tried one candidate per two-byte prefix.
A skipped or rejected table reports zero rows and zero hits. Older traces
omit both fields.

`hour_compare.py` shows rows indexed, hits and ordinary searches in the
selected index. Repeated edges count again; this does not include probes
of other packs or lookups for delta bases. Compare `boundary_lookup` on
matching CPUs: building the table costs time even when many searches hit.
No object or type check is removed, and none of these are syscall counts.

`boundary_scan_reads` and `boundary_scan_bytes` report successful reads and
returned bytes from the ordered header stream of each completed batch. They
include continuation reads for long delta prefixes. Out-of-order base lookups
can borrow unconsumed bytes already in this buffer without moving the scan.
A separate window handles misses and continues split headers and prefixes.
These counters exclude that window, ordinary walks, framing and index reads.
Compare them with the receiver totals below, not by subtracting across probes.
Older rows omit both fields. The read planner groups offsets within 64 KiB,
skips gaps over 16 KiB and asks for 128 bytes past the last offset. That
allowance is not a validation limit; a slow-to-inflate prefix can need more.
Within a cluster the scanner can move the split between two planned reads
to skip a larger gap. Both reads must still cover their last header plus
128 bytes. It keeps the original split if the first read could already
include the next header. Compare `boundary_scan_bytes` and `boundary_scan_reads`
together: long prefixes and short reads can still require extra calls.

For `fetch-ssh-little`, `transfer_profile.py` records a `timeline` for each
client in a separate restored fetch. `spans_us` uses Trace2 timestamps
relative to the client's start on this loopback host, not the order in
which buffered events reach the file. Use upload-pack's own start and exit:
its parent may wait for unpack-objects before reaping the server. The three
intersections use upload-pack, install (Git unpack-objects or native receive
verification and loose installation), and check (Git rev-list or native
object walk and boundary parse). They exclude process launch and gaps between
regions. Do not add them to child durations or to the paired observations.

`receiver` describes a second Git fetch, not the post-fetch connectivity
replay. The server disables packed-access logging. Map each receiver pack
and offset through its index, then ask Git for the requested object types
and logical sizes. `before` is the parent before connectivity, `update` is
the parent after rev-list until consume_refs returns, and `after` is the
rest. On Linux, require each process's packed trace writes to agree with
these assignments and report successful read-only loose object opens by
process (`loose-*`). Smoke mode omits that check and loose counts. Within
each group and type, `requests` and `bytes` include repeats; `unique` and
`unique_bytes` count each object ID once. These are not physical reads,
mapped pages, delta base decodes, or proof that an entire body was used.
An absent loose group in smoke mode is unknown, not zero. The one-behind
fixture expects unpack-objects and full connectivity; a different receive
path needs a new comparison, not a relabeled index-pack interval.

`hour_compare.py --by-cpu transfer BEFORE AFTER` checks both clients
before splitting by CPU, including jobs with no match. For current
receiver profiles, both timelines and the PID check must be present.
The reader recomputes all three intersections from the intervals, checks
that pack-objects runs inside upload-pack, and validates per-kind request
and byte totals. All little-fetch jobs in one run must have the same
probe generation. Older panels may have just the replay, or neither probe.

Read the replay's emitted count and distinct offsets separately from the
receiver's actual `rev-list` tree and blob requests. Do not sum unique
counts across phases: the same object can occur in several. Compare Git's
logical tree totals with the native verified walk, not with receiver
`pread64` bytes. Unmatched CPU models retain those counts but omit durations
and intersections.

For `fetch-ssh-little`, `transfer_profile.py` restores the fori receiver
again for a separate `FORI_TRACE_PACK_RANGES=1` Trace2 probe. It checks the
new tip, the ordinary and batched counts and ordered read totals against
the normal probe. Per-read events would distort phase times, so the detailed
probe supplies `pack_overlap` and counts of verified whole packed trees
that fit the decoder scratch buffer, not durations. `below_260` counts the
subset smaller than the output space needed to enter the current inflater's
fast loop. The decoder can offer up to 260 bytes of existing spare space;
this does not guarantee fast decoding (input length and stream state also
matter). No padding enters the object hash or output.

A third restore sets `FORI_TRACE_FETCH_WORK=1` without range events.
`walk_work` combines the buffered counts with total verified tree count and
bytes and a separate walk duration in microseconds. Its nanosecond counters
cover stored header calls, verified non-blob body reads (including hashing),
and outgoing link traversal including queue and exclusion updates. The
remainder includes visited-set work, other checks and instrumentation.
The probes must agree on visits, reused lookups and boundary work. Never
subtract these timers from the ordinary phase sample or timed pairs. CPU
mismatches show counts only; older profiles may omit either diagnostic.
For matched jobs `hour_compare.py` ranks the three walk counters and the
unattributed remainder of that same clocked walk. The remainder is clipped
at zero for microsecond rounding. A large remainder is not body time.

The clocked walk also reports how the excluded parent covers subtrees:

- `walk_seed_trees` counts distinct trees in the initial witness set: the
  verified parent root and its direct directory entries. Some may not be
  visited in the new tip. This is not the total number of excluded trees.
- `walk_negative_edges` counts child directory edges queued from verified
  trees on the excluded side. Each now carries its marker on the stack
  instead of inserting the child ID into the witness set.
- `walk_inherited_trees` counts verified tree visits using that marker
  instead of probing the set. Repeated children, stops and subtrees first
  reached through a changed directory can make this smaller than the edge
  count. Neither number includes the batched blob edges.

For example, two names can point to one subtree. Both edges carry the
marker, but at most one visit inherits it. If a changed sibling reaches
that subtree first, its blobs still take the ordinary path. All tree
bodies must still verify, and batched blob kinds must still match before
publication. These counts describe avoided set operations, not saved
wall time. Older profiles omit the entire group; zero is an observation.

Within the same clocked walk, new profiles split `walk_body_ns` for verified
whole packed trees that fit the decoder buffer. `tree_decode_ns` measures
inflation including input refills, `tree_hash_ns` covers the canonical Git
object header and body check, and `tree_output_ns` covers inflater handoff
and output into the walk buffer. The rest of body time includes lookup,
pack headers, decoder setup, other kinds, deltas, loose reads and clock
overhead. These are nested intervals, not extra time to add to the walk.
The extra clock reads can change the outer diagnostic; compare native pairs
for speed. Neither the range probe nor native trials enable these clocks.

`tree_count` and `tree_bytes` must match the buffered counts from the
separately restored range probe. `tree_compressed` counts consumed zlib
bytes, not encoded pack headers, readahead or physical reads. No buffered
trees gives explicit zeroes. Profiles predating this split omit all six
fields; partial splits are rejected. Across different CPU models only the
work counts are compared.

To separate decoder work from crossing an input span, the same clocked
walk partitions these verified streams into five groups. Before decoding,
it notes how many compressed bytes remain in the current pack window and
the first DEFLATE block header, without filling or switching windows. Only
a successful, verified result contributes. If the consumed zlib stream
extends past that span it counts as `split`, even if another resident window
can supply the rest. This does not imply a syscall or disk read. Otherwise:

- `stored`, `fixed` and `dynamic` are single final blocks: uncompressed,
  fixed Huffman codes or dynamic Huffman codes respectively.
- `multi` starts with a non-final block, regardless of the later block types.

`tree_<group>_{count,bytes,compressed,decode_ns}` sum to the corresponding
four tree totals. Each contained stored stream has exactly 11 bytes of
framing in addition to its payload. These are the existing decode intervals
partitioned by stream, not new timers. Compare both counts and bytes before
attributing a large time share to a block type. `hour_compare.py --by-cpu`
shows only counts and bytes across unmatched CPUs. Older panels without the
whole partition remain readable; a partial or inconsistent split is invalid.

To tell a window switch from a read, `tree_refilled` counts verified
buffered trees that actually needed a positional read during decode.
Subtract it from `tree_split_count` for splits served entirely from
resident bytes. `tree_refill_calls` counts these refills, including
multiple reads in one tree. `tree_refill_bytes` counts the bytes retained
after clipping to the pack region, not consumed zlib input. A read can
bring in later objects. Neither a read nor a split proves a disk miss.

A verified whole tree that crosses an isolated 4 KiB page can keep that
page and read another 12 KiB (tree up to 11 KiB) or 28 KiB (up to 27 KiB)
instead of starting a 64 KiB scan. This applies only to the first exact
continuation with more than 64 KiB available from the page start. A longer
stream continues normally. The retained page is not counted again. Check
whole-walk calls and repeated bytes alongside refill bytes: reading less
now can move a later sibling's read out of the decode interval.

`tree_refill_ns` is inside `tree_split_decode_ns`. It includes buffer
resizing, the read and clipping, but not the earlier header lookup.
The comparison reports the remainder separately; it includes window
switches, compaction and clock overhead, not just inflation. A large split time alone
is not evidence of wasted reads: compare the share of output bytes too.
The four counters must appear together. Archived profiles without them
still show split totals, not an assumed zero refill cost.

The clocked fetch also records `parse_work` for the `boundary_parse`
region **after** the walk. Use its own `parse_us`, not the duration of
another restored fetch. `boundary_workers` includes the caller. Batches
of 8,192 through 65,536 distinct requested offsets can use up to four
contiguous ranges on one opened pack. Each requested header and delta
size prefix is parsed once. A single traversal then resolves base links,
including incidental objects and cycles across ranges. Unlike the serial
path it cannot borrow a worker's discarded buffer for incidental bases.
Compare base reads and total scan bytes as well as wall time. Range probes
report ordered reads by chunk, not in physical completion order.

The parallel table stores a kind or a full-width base offset at each
requested row. After all workers join, the resolver reuses the slot for
the offset of the chain that visited it. Revisiting the same chain is a
cycle; an earlier chain already ended in a blob. A root needs a mark only
when a REF can take the chain back to it or ahead of it, so a walk with
only backward OFS links does not rewrite any slots. The serial path has
no such table and still allocates requested-row marks only on a forward
or self REF. Incidental bases are tracked separately in both paths.
Compare `range_scope_ns` and `range_resolve_ns`: a smaller table can
still cost more to update.

Range boundaries need not divide the rows equally. Each header gets a
fixed weight equivalent to 2 KiB of reading, plus the gap from its previous
neighbor. Gaps over 16 KiB start a fresh probe and count only 128 bytes;
the first row gets the average weight. Each cut can shift by at most one
eighth of an equal chunk. Within eight rows of the weighted split, the
scanner prefers a natural break or the widest remaining gap. This is a
planning estimate, not a byte counter. Unknown delta placement, short
reads and scheduling can still make a smaller range finish last. Compare
`range_max_ns`, `range_scope_ns`, reads and total parse time together;
a smaller maximum at the expense of a longer scope is not a win.

For parallel scans `range_sum_ns` and `range_max_ns` are the sum and
maximum of worker elapsed times. They include the caller's chunk but not
the subsequent chain traversal. The maximum fits within `parse_us`; the
sum may exceed it. Neither measures CPU. Serial scans report both as zero.

The restored work probe measures `range_scope_ns` from before the entry
table allocation through all joins. Each range records `range_start_ns`
and `range_stop_ns` against that common monotonic origin, `range_bytes`
returned by the ordered scan and `range_prefixes` decoded. The caller
emits the intervals after all workers finish, in pack order (caller first),
not start order. `range_resolve_ns` separately measures the subsequent
single traversal of the dependency chains, including marks and incidental
base reads. Both clocks are zero on the serial path where parsing and
resolution are interleaved. Trace output and final file checks are outside
these two clocks but inside the enclosing phase.

The comparison shows wall time at each number of live ranges, counting
half-open intervals. Zero includes allocation, launch, gaps and join tail;
it is not a thread creation timer. Sum minus union counts each additional
live range once, so three simultaneous ranges for 1 µs contribute 2 µs.
This is elapsed overlap, not CPU utilization or a measured speedup: ranges
may be descheduled. A union much longer than the longest range indicates
staggered execution. Compare range sizes and prefix counts before blaming
launch order. For older parallel samples, the union lies between the
longest range and the smaller of the sum and the enclosing phase (allow
1 µs for rounding); report bounds only. Never compare clocks across
unmatched CPUs. Use the ordinary untimed-work probe for phase comparisons.

The following timers are accumulated across workers in parallel mode:

- `ordered_read_ns` measures the ordered scanner's bounded file reads,
  including continuations. It does not count separate base-window reads.
- `prefix_ns` measures the requested delta size checks, including inflater
  setup or reset, input refills and decoding both sizes. `prefix_read_ns`
  is the part spent in ordered reads inside those checks. Subtract it
  once before adding the two costs. Base-window refills inside a prefix
  remain in prefix time. The rest of the region includes header parsing,
  base searches, chain checks, final stability checks and probe overhead.
- `prefix_count` must match the separate range probe's `prefixes`.
  `prefix_compressed` counts zlib input consumed to produce up to 20 bytes
  per requested delta, not the size of the delta or the file reads.

For example, 7 µs in reads and 6 µs in checks with 3 µs of nested reads
account for 10 µs, not 13. That total must fit the worker sum in parallel
mode or the enclosing phase otherwise. The comparison prints reads and checks net of
those reads, and suppresses all clocks for unmatched CPUs. It rejects
partial records, mixed coverage and impossible overlaps. Older runs omit
`parse_work`. This is a diagnostic breakdown, not a speed estimate.

New `pack_overlap.sources` counters describe successful first-time parses
in the boundary scan, not visits to already marked offsets. `targets` counts
distinct requested offsets; `ofs` and `ref` include incidental delta bases,
while `prefixes` counts only requested deltas whose size prefix was checked.
For each requested OFS delta the range probe also records where its base
falls in the sorted, deduplicated list of requested pack offsets:

- `ofs_adjacent`: the immediately preceding row.
- `ofs_near`: two through eight rows earlier.
- `ofs_far`: nine or more rows earlier.
- `ofs_missing`: the base is outside the requested set. This is not a
  missing object: its kind still has to be resolved. Several deltas may
  share that base.

Distances are relative to the delta itself, including a later requested
entry reached early through a forward REF. These counts include links to
already checked bases, not just new parses. Their sum excludes incidental
OFS deltas and all REF deltas. Compare the distribution with `boundary_parse`
on matched CPUs; a distant base can require more comparisons than a full
binary search. Older profiles omit all four counts, not four zeroes.

`bases` counts headers first parsed while following a chain, including later
targets reached early. The report partitions these parses:

- `backward` and `forward` used only the current ordered span, before or
  after the chain's starting offset. A backward hit can reuse bytes that the
  ordered cursor has already passed.
- `split` started in the span and continued through the base window.
- `window` had no ordered prefix. The base window can itself hit a previous
  read, so none of these counts is a syscall savings estimate.

- `walk` covers pack windows during the ordinary object walk, including its
  delta bases. `ordered` covers the sorted boundary stream, and `base` covers
  that stream's separate window for out-of-order delta bases.
- `streams` counts calls and usable bytes, clipped to the pinned pack end.
  `coverage` partitions distinct bytes by the exact set of streams touching
  them, separately per pack checksum. Only aggregate counts enter the report.
  `walk+ordered` excludes bytes also in `base`. For total repeated bytes add
  each stream's internal repeats, each two-way bucket once and the three-way
  bucket twice. A missing bucket in a recorded probe means zero.
- `walk_repeats` separates repeats within the walk by read order. For
  each pack checksum, `immediate` counts bytes also in its preceding walk
  read. `alternating` counts bytes in the read before that but not in the
  preceding read. The remainder, `older`, last appeared at least three
  reads ago. A byte in three consecutive reads contributes two immediate
  repeats, not an alternating repeat. Reads from another pack do not move
  this history. The three values sum to the existing within-walk repeat
  total. Older archives have no split; the reader does not infer one.
- Alternation is a locality signal, not a count of avoidable reads. A
  partially overlapping range can include required new bytes, and a read
  that hits a resident span produces no new range event. Check total calls,
  usable bytes and repeat bytes alongside this breakdown.
- This is not process-wide `pread64` accounting. It excludes the parent
  witness, pack framing, index reads and other phases. A cross-stream overlap
  is not necessarily removable: widely separated reads might need different
  pinned snapshots or more memory to share a window.

For one-commit SSH fetches the Git arm also restores the old tracking ref
with an expected-tip check in the disposable receiver, keeping the new
objects. `connectivity` reports the three positive IDs from `rev-list
--objects` with the original exclusions, then traces a separate full quiet
connectivity replay. `pack_accesses` and `distinct_offsets` count Git's
pack-entry access log records and unique (file, offset) pairs. These include
boundary work but not loose objects, and are neither syscall counts nor all
objects considered by Git. The following restore discards the replay state.
Its separate strace pass reports `receiver_pread`: successful `pread64`
calls and returned bytes by `.pack` and `.idx` under the receiver's object
directory. `repeated_bytes` is returned bytes minus the union of returned
ranges per file, including partial overlaps, across all observed processes.
It counts a byte read three times as two repeated bytes. The `.pack` field
`over_4k` repeats the calculation using only calls returning more than
4,096 bytes. This excludes overlap with smaller calls from that subtotal;
it is not the difference between all reads and page reads. A clipped scan
can return less than a page. For `.idx`, `prefix_over_64k` counts only
reads starting at offset zero and returning more than 65,536 bytes. Repeated
prefix bytes can reveal a second bulk copy of an index after loose fetch
installation. An index promoted in several reads contributes only its first
read if that read qualifies. Short reads and small resident indexes can give
zero even when a file was reopened. Compare the subtotal with total index
traffic and the unchanged receiver object counts, not as a promotion count.

`Distinct B` is the union size for each file type. The comparison splits
repeats into three disjoint contributions:

- the repeated bytes in the large-read subtotal above;
- `other_repeated_bytes`, repeats within the remaining calls (for indexes
  this includes **all** nonzero offsets, even large reads);
- cross repeats, the bytes covered by both classes, counted once each.

The `other/cross` columns show the last two. For example, a byte returned
three times by large reads and twice by other calls contributes two large,
one other and one cross repeat. Subtracting only large repeats from the
total would conflate the last two. Equal distinct counts across revisions
need not cover identical offsets. The partition makes no assumption about
read order, the cause of a read or which header stream used the bytes.
Missing historical counts appear as dashes, not zero. This is a measure
of repeated copy work, not physical I/O or a cache miss count. Paths refer
to immutable pack names in the disposable receiver. Source reads, alternate
stores and mappings are excluded; a zero is not evidence of no object access.
The comparison table shows a dash when older archives lack range evidence.

The paced panel repeats the SSH loopback operations with 20 ms setup delay per
connection and a 16 MiB/s cap in the pack direction. This includes relay startup,
not a model of per-packet latency. Service time includes backpressure and can
overlap client work; do not subtract it to infer CPU. `profile-transfer-*` also
compares `pack.threads=1` and `4` on no-checkout SSH clone and larger
local and SSH fetches. A separate `FORI_TRACE_RECEIVE=1` run records `queues`
in the transfer JSON. `profile-http-*` prints the same diagnostic on preflight.
`send_ns` and `recv_ns` include channel overhead and scheduling for completed
pages; `join_ns` is the remaining drain at verification. Do not sum overlapping
intervals or compare traced HTTP durations to native runs. A direct local
clone or an inline receiver has no queue.

Unset `FORI_BENCH` for real runs. `fori-ci/bench**` runs five independent
replicates per OS. Each size and operation panel is scheduled separately,
with a 25-minute timeout. Immutable packs are cached by size, OS and Git base;
bump the workflow cache version when changing fixture revisions. Use a
case-sensitive volume for the kernel. `--cold` also drops Linux file caches
on a disposable runner. It requires sudo; don't use it on a shared machine.
Warm plain `status-clean` records `index_age` after restoring the original
snapshot following the pairs. At the default whole-second precision, a
regular entry whose stored mtime is at least the index mtime may need a
content check. `files`, `racy` and `racy_bytes` count regular entries,
eligible entries and their stored sizes, not actual reads. Neither client
is given an artificially aged index in this row. The summary shows each
job separately: even on the same CPU two checkouts can fall on opposite
sides of a timestamp boundary. Older archives lack these counts.

Equal counts and bytes can hide different files. `tracked_sha256` covers
all regular entries in index order and `eligible_sha256` the subset that
meets the timestamp test. Each record is the ASCII mode, object ID and
stored decimal size separated by spaces, a tab, the raw path and a NUL.
Absolute times are deliberately excluded: only eligibility matters here.
The empty subset hashes zero bytes. These are postflight observations,
not receipts for the executable or measurements of work performed.

`hour_compare.py` shows the raw counts and wall medians by job. Within
each table the same set number means the CPU model, operation and both
fingerprints match. A dash means insufficient evidence, including older
counts-only samples. The reader rejects partial evidence within a run.
Jobs need not share a host, and the same eligible entries do not imply the
same cache state or actual opens. With `--by-cpu`, unmatched CPU groups
show counts without times. Matching sets are diagnostic only and do not
filter or reweight the original estimates.

`fori-ci/bench-age-*` isolates this effect on small and Go. It rotates
three warm clean-status controls across five jobs per OS (20 pairs each).
`original` uses the checkout index unchanged. `settled` sets the disposable
index mtime one second beyond the newest regular entry. `racy` sets it to
the earliest regular entry's second. The tracked files and index contents
are identical across controls. The shifted times are synthetic, not a
model of how often an ordinary checkout is racy. On Linux a separate
postflight counts distinct regular tracked paths opened under `strace -y`;
Git must open more in the racy case. Paths not decoded by strace may be
missed. macOS has no open count here. Compare controls within the same
job; none of these diagnostic rows contributes to the DESIGN gate.

For HEAD and clean status with a cold control, both warm and cold `samples.json`
pairs include per-start `wait4` means: minor and major faults, system CPU seconds
(part of total CPU), input blocks and voluntary and involuntary context switches.
Input blocks are filesystem accounting units, not read calls or distinct pages.
Switch counts do not measure time blocked. Compare like jobs and reference modes;
these diagnostics do not enter the speed ratio.

For matching warm and cold rows in one job, `Extra ms` is the cold median of
paired (fori − Git) wall times minus the corresponding warm median. Resample
the two modes separately: pair numbers across modes are unrelated. Other
columns show cold minus warm medians for each client. Missing counters in
older jobs are dashes, never zero. Mismatched pair counts, inconsistent cache
probes and partial resource records do not produce a comparison.

All three scripts accept `--ops` followed by operation names, e.g.
`--ops diff log-20 fetch-ssh-little`. See `python3 shards.py bench` for the
panels, or `python3 shards.py counts` for the complete label set. For bench,
profile and work-count (`fori`) dispatches use the `operations` input. On branches put labels in
`select.txt` here (spaces, commas or newlines). Unknown names fail planning.
Branches `fori-ci/bench-apfs-*` check just the Linux kernel panels on
case-sensitive macOS, with one replica and the usual 20 pairs and cold run.
Use them to verify shard duration, not for the five-replica comparison.
An empty selection means all. Nonempty panels alone enter the matrix.

For work counts, `python3 shards.py counts --count-batches` prints the
original `shards` for baseline lookup and `batches` for job assignment.
By default four jobs restore the static tools once each. Fetch and parallel
run alone. Clone runs before read and linked; edits runs before original
and contents. Explicit operation lists and changes to the panel IDs keep
one job per panel. This does not group timing samples.

Check all eight `Compare work counts` and corresponding `Publish work
counts` steps, not just the four job names. Each comparison starts a new
process with its own fixtures, baseline input when available and private
`counts.json`. Expect a separate `counts-PANEL-SHA` artifact as before
(`manual-` prefix on dispatch). After successful setup, a failed comparison
or upload leaves the job red without suppressing later panels. A partial
report is diagnostic only; check the operation keys and job verdict.

`fori-ci/bench-compact-*` (push) and `fori-ci/ops-compact-*` (dispatch)
group the same labels into 14 instead of 25
panels (2 small, 4 Go, 1 Go-200, 7 kernel). This schedules 140 instead of
250 sample jobs, at most five concurrently. Each operation still receives
20 pairs in each of five jobs per OS, plus the same cold runs. Use a
compact branch to check duration before changing the default.
For a preliminary single-commit table, `fori-ci/ops-compact-status-*`
redistributes the same 100 pairs across three Linux jobs (34/34/32) and
only two Mac jobs (50/50) per panel. Its bootstrap intervals have fewer
independent hosts and do not meet the five-job acceptance rule.

`fori-ci/bench-formats-*` runs the fixed `format_panels()` selection on
small synthetic repositories for both hashes and both reference backends.
Leave `select.txt` absent. The harness checks the actual storage format and
keeps the four sets of results separate. Public packs remain SHA-1.
`fori-ci/upkeep-mac-*` selects macOS instead of Linux for the upkeep timing
jobs, including a case-sensitive volume for the kernel. The timing jobs stay
on hosted machines. Linked-worktree and recovery trials on this branch also
run on macOS, using the configured functional runner or the hosted fallback.
The producer and consumers print and verify the kernel name. Check the logs
rather than inferring the platform from an old branch name.

For each upkeep run, `bench-tools` makes one release on the same hosted
platform as the ten timing jobs. On ordinary Linux pushes with both Linux
runner variables unset, it also publishes the ARM functional bundle for
random and storage trials. Those trials keep the Git prefix check and
never share a measurement machine. Configured functional pools still build
separately. The x64 stress and interposable recovery clients are distinct.

Each Linux storage job also runs 50 random seeds on that verified release.
The random range starts at 150 for SHA-1 files, 0 for SHA-256 files, 100 for
SHA-1 reftable and 50 for SHA-256 reftable. The storage format only determines
placement; random trials still select their own formats. After successful
setup, a storage failure or failed upload does not skip random trials. Inspect
`storage-<kind>` and `random-<os>-<start>` separately, including partial logs
on red jobs. The Mac random sample still starts at 0 on its own machine.

On `fori-ci/upkeep-mac-*`, `scale` also restores that hosted release on a
separate Mac. With `FORI_MACOS` unset, `retention-hosted` does the same.
With it set, `retention` builds locally on the configured runner instead,
without waiting for the hosted producer. Only one retention job should run.
Both routes check out the pinned historical revision in `before`, check its
identity and build it separately. The trial prints the historical executable
hash first, then the current hash. On hosted Macs the second must match the
CLI hash from `bench-tools`.
The measurements still run on the consumer, never on the producer.

Check `upkeep-scale` for both idle modes, their stderr logs and the scaling
rows. A failed idle trial must not suppress the other checks. Inspect
`retention-counts` separately for all six operations on Git, the historical
client and the current client. A partial artifact is not a successful trial.
These count jobs need neither the timing sample results nor their summary.
A failed hosted client publication blocks its consumers, not the configured
retention job or the separate interposition build.

Check the two upload outcomes independently. A failed timing upload must
not skip functional trials that have a valid bundle, or vice versa. A
failed shared build blocks both groups. The job itself stays red if either
required upload fails.

For timing samples, check the SHA-256 printed when packing and
restoring the client. Each sample installs its own pinned Git, restores the
native release link and runs on a separate machine. Compare `sample-go-1`
through `sample-go-5` and `sample-linux-1` through `sample-linux-5`. Each
archive includes `client.json` binding the sample bytes to the run, commit,
replica and hosted producer. The summary excludes files with missing or
inconsistent receipts. It also rejects unfinished checkpoints: each replica
must report `gc`, `repack` and `commit-graph` for its size, with 20 pairs
per operation and successful pack-size and memory checks.

A successful timing row remains `unverified` until the untimed replays
finish. For `gc` and `commit-graph write`, Git verification alone is not
sufficient: it also succeeds without a graph. Require the fixture's single
graph to contain exactly the commits reachable before running either arm.
The explicit `--changed-paths` write must also produce both Bloom chunks.

The summary still shows available replicas after a failed matrix or a
missing file. A failed join discards its own table, not the other panel.
The job stays red in all three cases. Check the raw logs for failures;
require all ten jobs and the summary to pass.

Use a regular `fori-ci/upkeep-*` branch for Linux recovery, storage, stress
and all Linux random seeds. The Mac branch does not repeat that Linux work.
Both runs retain the macOS random sample. Compare the four formats and each
recovery command separately; a skipped or failed setup supplies no evidence.

`cherry-pick-packed` and `revert` use isolated, packed-only one-step histories
on the small panel. Restore the tracked file as well as the repository before
each arm. Untimed checks compare commit IDs, parent and clean checkout.
`add-sparse` stages an in-cone edit and checks the staged blob, resulting
tree and presence of collapsed directories. `reset` starts from the staged
snapshot each time and checks the index against HEAD and the unstaged file.

History panels add 128 linear revisions (24 for tiny) above each fixture,
including a bulk addition 24 commits before the tip. Near and far switches
start from the same tip. Fetch clients start zero, one or 24 revisions
behind. SSH uses a local transport script and the pinned upload-pack, not an
SSH daemon. Clone also runs on `--sizes go-200`: the latest 200 first-parent
Go trees at the pinned revision, committed as a fresh linear history so the
oldest snapshot is a real root. This is **not** a shallow clone or a history
with the original commit IDs. The 128 synthetic changes are not added here.
Both whole-clone transports check the history length and absence of a shallow
boundary before timing. Tiny mode substitutes four synthetic snapshots.
`clone-ssh-depth` and `clone-ssh-filter` use small and Go-200, not the shallow
Go source. Both require a clean checkout of the source tip. Depth one must
stop at that tip. The blobless clone must fetch the checkout, retain the full
history and still omit historical blobs. Verification disables lazy fetching.

Before timing `worktree add` or `worktree remove`, compare Git's NUL-separated
worktree listings after each arm. Add must register a clean detached checkout
at the requested path and commit. Remove must delete both the checkout and
its administrative entry. Matching stdout alone cannot establish either result.

`status-20`, `add-20` and `commit-20` launch all children before waiting.
The timing panel uses small to limit disk space. Each detached worktree gets
a distinct edit for add or a staged edit for commit. Restoring the common
repository resets all linked indexes, detached heads and new objects. The
untimed checks compare every index tree or commit and check each edit.
For counters only, advance the 20 linked indexes just like the primary
index so that the fraction of entries
requiring racy timestamp checks does not depend on checkout speed. This
leaves tracked file timestamps and all timing runs unchanged.
Network and linked checkout timing
panels omit the kernel for the same reason. Pack output is checked by indexing
and comparing object IDs, not by requiring identical compression.

`run.c` times spawn through wait4 from a small parent. Each pair randomizes
which arm starts first, reversing the order in the next pair. Setup, restoration,
output checks and the launcher build are outside the samples. Stock and
untracked-cache Git are compared to fori under the same configuration: with
`core.untrackedCache=true` each client starts from the cache it wrote itself.
Samples before 2027 gave only Git a cache. The launcher environment uses
normal optional locking for both clients. Before sampling a cache control,
each client primes the index after the directory timestamp second, then runs
status on a restored snapshot. `cache_probe` and `own_cache_probe` record both
untimed Trace2 directory counts; missing `UNTR`, changed output or no reduction in `opendir` fails
setup. This checks the starting index, not cache use by every command.
Ratios are medians of paired
Git/fori wall ratios; group means weight each measured row equally. The interval
resamples jobs, then pairs within each job. Groups with exclusions are partial,
not passes. Do not interpret old pre-launcher RSS or a one-job interval as
release evidence. JSON retains diagnostics for invalid operations.

`count.py` creates local small and middle repositories. Before measuring, it
checks each repository's `.git/info/exclude` against Git 2.98.0's template.
A missing template removes file reads from every linked status and add. If the
check fails, repair the Git installation and rerun both revisions with matching
templates; do not adjust the growth limits. In both repositories, `add-thousand`
adds paths whose blobs are already packed, while `add-thousand-new` writes new
blobs. Timing compares this pair on the synthetic small fixture; the downloaded
repositories have no guaranteed packed counterpart. Use `--ops head staged`
to select rows, `--previous counts.json --json next.json` for changes. CI checks
both binaries against each panel's newest available scheduled main ancestor,
falling back to the first parent. Only fori growth over `limits.json`'s threshold
fails unless that file changed. An individual call kind must also grow by more
than ten calls. Scheduling and allocator calls (`futex`, `munmap`, `madvise`,
`brk`, `sched_yield`) do not gate individually, but count toward total calls.
Compare like platforms,
compilers and tools. Linux uses Valgrind Cachegrind Ir and Memcheck heap allocation
counts in separate runs, plus strace process-tree calls and successful read/pread
family bytes. Darwin uses a trimmed mean of nine `/usr/bin/time -l` readings
and a separate DYLD probe for malloc/calloc/realloc, read/pread bytes, Unix and
Mach totals and selected libc file calls; named calls are not additive with
kernel totals. Use non-protected binaries. Neither backend counts mmap as reads.
Darwin counters include system work and can vary across individual invocations.
Darwin's retired-instruction counter does not include child processes. The
Git-relative instruction ceilings apply only to Linux's child-inclusive counts.
Hosted macOS runners can omit `instructions retired` entirely. Use Linux
Cachegrind in that case, as the search workflow does; an absent hardware
counter is not a zero or a measurement of just the main thread.
`--verify-threads` creates four threads in every control process and assigns a
fixed amount of work to zero, one or four of them. After subtracting the idle
cost, the four-worker count must be within 12.5% of four times the one-worker
count. The search workflow saves these controls in `counts.json`.
For grep and blame an additional, untimed invocation measures system libz
output on the Git side (including delta programs). Use `--probe PATH` with a
second fori built with `-p fori -p fori-odb --features fori-odb/inflate-count`.
This build appends decoder output sizes to `FORI_INFLATE_LOG` in the separate
pass. The ordinary binary supplied with `--b` is used for all other metrics.
A dash means no counter event was recorded; it does not mean zero.

**Compare two commits on one Linux runner.**

From `crates/fori`, run:

```sh
printf '%s\n' 'repack -d' 'fsck --connectivity-only' 'rev-list --objects --all --count' \
  'write-tree' 'rev-parse HEAD~100^{tree}' > rows.txt
bash bench/compare_commits.sh BEFORE AFTER "$FORI_GIT" ../.. \
  --rows rows.txt --json compare.json --trace-dir traces
```

Use a full checkout containing both commits and a local Git reference binary.
The script builds ordinary releases serially, then rotates Git, BEFORE and
AFTER on the same disposable fixture with and without a commit-graph. It
reports median user/system CPU separately from child-inclusive Cachegrind Ir
(not hardware instructions). `--rows` accepts exact lines from `sweep.py`;
`--filter` also works. `--trace-dir` records separate pack and Trace2 traces,
and timed syscall traces when strace is installed. Trace runs are not CPU samples.

For worktree grep, zero is reported only after a separate positive control:
the same instrumented executable must inflate data for `grep -F needle HEAD
-- bench-history`. Its `control_bytes_inflated` are not part of the count.

For a separate scripted SSH tail-latency check, run `python3 fetch_tail.py
--a "$FORI_GIT" --b "$FORI" --size middle --mib 32 --rate 10485760`.
This adds unique 64 KiB blobs, paces upload-pack stdout in bytes per second,
checks the fetched tip and reports elapsed milliseconds from the last relay
write to process exit. This includes pipe drain, SSH wrapper exit and cleanup;
it is not a timer around just the delta resolver.

Dispatch **fori profile** with space-separated labels from `bench.py` (or push
`fori-ci/profile**` for the defaults). Linux records user CPU call stacks with
symbols and frame pointers. The summary filters to the candidate's comm, leaving
setup out of the ranking. The artifact includes raw data, text and the binary.

`fori-ci/profile-daily-trees-*` collects one Linux syscall trace per client for
clean status and staged commit on each pinned Go and kernel snapshot. It restores
the same stabilized index before each command and compares HEAD, staged entries
and status output. In `daily.json`, file triples are successful calls, bytes read
and mapped lengths, not page faults. This diagnostic does not measure timings.

For short, read-only commands select the `strace` dispatch option, push a
`fori-ci/profile-strace**` branch, or run `profile_ops.py --strace --size linux`
with `--a` and `--b` as above. The workflow runs `small` and `linux` separately.
Defaults: show, log-20, log, log-path, merge-base, rev-list-count, for-each-ref,
branch and head. Each command runs once per program under `strace -f -yy -ttt -T`.
Keep the `.strace` files for offsets, errors and durations. The paired `.tsv`
counts successful file calls with decoded paths, bytes returned by read-family
calls and file-backed mmap lengths (not bytes actually faulted in). Then perf
records 600 starts per program (`--starts` overrides), without repository setup,
resets or strace. The report excludes the repeat launcher by comm. To collect
only syscall traces, combine `--strace` with `--collect`.

### Where the time goes

`profile_compare.py GIT FORI DIRECTORY 'shell script'` records the script with both
clients under [samply](https://github.com/mstange/samply) and lists functions by CPU
time, alone and with their callees. It follows child processes, so bursts of short
commands add up; `--folded` also writes stacks for a flame graph. The first line
says how much of the kernel's CPU total was seen: threads that live for a few
milliseconds are partly lost, so compare details only when that share is high.
End each subshell of the script with `true`: a shell replaces itself by the last
command, and macOS then forgets the CPU time of the commands before it. The hosted
sweep keeps the profiles of its slowest commands in `sweep-*/profile`.

### Short commands

Dispatch **fori profile** with `startup` checked, or push `fori-ci/profile-start**`.
`startup.py --a "$FORI_GIT" --b "$FORI"` compares fresh processes on one small
fixture. `--ops` accepts `version`, `discover`, `head`, `log-1`, `show`,
`merge-base`, `for-each-ref`, `config-get`, `status-clean`, `symbolic-ref`,
`show-ref`, `branch`, `tag`, `log-20` and the opt-in `rev-list-count`,
`log`, `log-path` from the warm benchmark. Version and repository
discovery are controls, not quantities subtracted from command times. The panel
checks output equality, takes 20 alternating pairs (one for tiny), and counts
work in separate passes. Linux retains Cachegrind function reports, loader
statistics and per-file traces. Darwin reports dyld images, public `getenv`
calls, up to 128 Git variable names (no values), and attempts to open config
files via open/openat/fopen. Missing hosted Darwin instruction counters are
shown as a dash. The macOS call total is Unix plus Mach, not the sum of libc
calls. Tiny/debug timings are for validation only. `--counts-only` skips output
comparison and timing. On Darwin it invokes just one interposed process per
command and binary (no retired instruction or loader passes).

`fori-ci/profile-start-entry-*` adds Linux `entry-<label>-<client>.json`
for for-each-ref, show-ref, branch, tag, config-get and HEAD. Read `events`
in order: syscall names (open calls include the path) and public allocator
entries with requested bytes, from the debugger's initial exec stop to the
first instruction of `cmd_*` or the corresponding command's `run`. This is a
dispatch boundary: Git can still discover the repository inside the builtin.
Private loader allocators are not public calls. A separate Lackey pass lists
instruction and data pages of the executable's load segments up to that same
symbol, by ELF virtual page number, not page faults or shared library pages.
The probe rejects ambiguous relocation and checks guest output against Git.
Compare with the ordinary whole-process strace, not with debugged timings.

`fori-ci/profile-start-floor-*` also measures empty `cc -O2` and
`rustc -O -Cpanic=abort` binaries alongside `git --version` and `fori --version`
on each runner. `startup.py --floor` reports wait4 minor and major faults,
peak RSS, `floor.json` samples and ELF or Mach-O metadata in `images.json`.
Unlike the two-client panel, the floor includes up to five programs. Rotate
which starts first and reverse every other round. Finish complete cycles so
all images occupy each slot equally often and each pair starts in each order
an equal number of times. That takes 20 rounds for two or five programs and
24 for three or four (one for tiny). Sample `position` is zero-based within
the round. Keep the sample arrays in round order, not sorted by duration.
Faults are not distinct pages touched. The GNU jobs additionally compare a
non-PIE static image (`--static PATH`) against the production static PIE,
using a separate target directory. Memcheck cannot interpose static malloc:
for static images `count.py` instead counts Callgrind calls to public glibc
allocation functions, including internal calls to those entries. This differs
from the dynamic Memcheck metric. No allocator symbols is an error.
`checks.json` exercises `~user` in `core.hooksPath`, literal grep under C and
UTF-8, and a separate Rust localhost resolver linked with the same settings.
Those probes cannot establish support for remote NSS providers such as LDAP.
For local runs export `RUSTC=$(rustup which rustc)` before changing `HOME`.
Two separate branch experiments use `--floor --variant PATH` instead of
`--static`: `fori-ci/profile-start-layout-*` tests GNU packed relative
relocations or Apple chained fixups with unused dylibs stripped;
`fori-ci/profile-start-size-*` tests `opt-level=s`. The flags apply only to
the alternate build, not the baseline. Both GNU variants retain the static
PIE baseline's linkage. Check for a RELR section in the GNU layout result.

`fori-ci/profile-notes-graph-depth-*` adds a short count diagnostic after
the normal graph profile, using its five Linux ARM jobs and the same
restored executable. Each job builds the warm kernel history (SHA-1,
files, 128 commits on a shallow snapshot). The count command is always
`rev-list --count HEAD`. Move only the single shallow line in a disposable
copy to expose 1, 65 or 129 commits. This keeps HEAD resolution, the pack
layout and the unrestricted walk the same; `HEAD~128` would resolve the
ancestry before counting, and `--max-count` selects a different path.
Check the counts and exact reachable IDs against Git before and after.

Each of 20 blocks includes all three depths, `--version` and `rev-parse
HEAD`. Restore before each arm outside the clock. Keep both launches and
average them, as in the warm count. Reverse the block order and the first
client together on every second block. `revision-depth-1` through
`revision-depth-5` contain `depth.json`. Download them to separate folders
and run `python3 bench/count_depth.py --summary profiles`. Check the
candidate digest and history across jobs, then group by CPU. Intervals
resample jobs and then adjacent reversed block pairs, with 2,000 draws.
A single-job interval cannot capture differences between machines.

For a local cache containing `artifacts.json` and the five named ZIPs,
use `python3 bench/count_depth.py --cached RUN_DIRECTORY` instead of
extracting the files. It verifies the manifest digests, common run and
revision, distinct artifact IDs and replica numbers against the filenames
before applying the same checks as `--summary`. Compare the printed run
and revision with the requested build. Digest agreement among the five
samples does not establish the producer handoff; check that separately.

Read the signed differences within each block. The native 129 minus 1
contrast estimates incremental traversal, not the cost of every commit.
The one-commit case still does repository setup and a real commit read;
version and HEAD are controls, not additive phase clocks. If even the
one-commit case exceeds Git's full count divided by 1.2, reducing only
the additional 128 commits to zero cost would still miss that budget.
The four `budget gap` rows compare the version control and successive
increments on each client, subtracting the corresponding Git cost divided
by 1.2. They sum to the full shortfall within a block. A negative increment
offsets a positive one elsewhere. The halved-walk residual keeps the native
one-commit cost and half the measured 129 minus 1 difference, including
negative differences. A positive residual means even this hypothetical
speedup falls short. Do not add medians or substitute these diagnostics
for the hour score.
`python3 bench/count_depth.py --check --fori "$FORI"` uses a local
25-commit fixture without downloads or timings.

`fori-ci/profile-notes-count-*` compares unrestricted `rev-list --count HEAD`
with four controls on Linux ARM. Five jobs each run 20 warm pairs per row
with one process per arm, rotating the first operation across jobs. Each
repository has 19,999 reachable commits: a chain with changing trees or
6,666 consecutive diamonds sharing a root and using empty trees. Each
fork has two children and one merge with tied timestamps. Compare controls
within a fixture, not the two fixtures as a topology-only experiment.
Run on packed objects first, then with a verified commit graph. The limit
exceeds the reachable count by one, so the limited walk must finish with
exactly the unrestricted result. First-parent selects the full chain but
only 13,333 commits in the diamonds. `HEAD~12..HEAD` exercises exclusions;
`rev-list HEAD` checks exact ID order and includes output cost. These
commands test observable behavior; a ratio does not prove which internal
path ran. Keep the ordinary hour benchmark as the short shallow control.

`revision-count-1` through `revision-count-5` contain `samples.json` with
argv, expected counts, native pairs, CPU, RSS and fault counters. Run
`python3 bench/revision_count.py --summary profiles` after downloading
all five artifacts of one run into separate directories under `profiles`.
The summary rejects incomplete or duplicated replicas and resamples jobs
then pairs as in `join.py`. These are diagnostics, not additional DESIGN
rows. `python3 bench/revision_count.py --check --fori "$FORI"` checks
25-commit fixtures without timings or network access.

`fori-ci/profile-notes-log-*` profiles one 100,001-commit fast-import chain
on Linux ARM with no graph, an ancestry graph and changed-path filters.
The `log-walk` artifact pairs per-symbol CPU profiles with syscall counts,
bytes inflated in a separate counter build and Trace2 Bloom statistics.
The root changes every commit: `dense` changes every time and `rare` every
hundredth time. Comparisons are inferred from definite negatives, including
the root versus the empty tree. Compare plain log to decoration, raw date
and ID-only controls. `count` and `limit` profile the same full walk with
and without a nonbinding count limit. For graph-backed counts and ID-only
log, a missing inflation log requires a positive `log -1` body control
before it is recorded as zero. Do not treat these profiles as paired timings.
Before graph creation, `display-*` records five separate warm starts, inflation
and a CPU profile for `log -1001 -p`, `show`, `cat-file --batch` and its header-only
control over objects from the same range. These are diagnostics, not a hash-only
A/B: the header control also omits decoding and output of the body.

`delta-batch-check-*` and `delta-batch-*` isolate packed header traversal
from full-body reconstruction. Git strictly indexes a fixed pack with 32
independent chains of 16 intermediate deltas each, alternating offset and
ID links. Stored padding separates their headers. Each group requests 128
siblings sharing the chain, then requests ancestors directly to check that
a cached link never supplies a target size. Both clients must reproduce the
expected headers and bytes for all 4,608 requests. Compare `.pack` and
`.idx` pread calls, bytes and repeated bytes across revisions; these are
work counts, not timings or page faults. Git can use mappings instead.
The `--check` variant uses two short chains and makes no syscall trace.

`ref-{backward,forward,turn}-*` keeps the same 128 target IDs, base,
compressed delta programs and request order. Only the physical order of
entries changes. Each target needs 49 REF links. One layout always steps
toward lower offsets, one toward higher offsets, and one changes direction
partway through. The smaller `--check` uses 12 targets and nine links.
Git strictly indexes each pack. Both clients must match the reconstructed
headers and bodies. Compare Cachegrind instructions and allocator calls
across revisions within each layout and mode. A change in direction also
changes locality, so comparing two layouts on one revision cannot isolate
the cost of cycle checks. These work counts are not timings.

`index-{sha1-v1,sha1-v2,sha256-v2}-batch-check-*` exercises packed name
search with 16,384 distinct eight-byte blobs in shuffled query order.
The SHA-1 runs use identical packs, with offsets interleaved in the v1
index or separate in v2. The SHA-256 control changes the IDs and trailer
but keeps the same entries and physical offsets. Before measuring hits,
both clients must reject 16 absent IDs that differ from present names only
in the final byte. These misses run separately so catalog refresh does not
enter the counters. The small `--check` uses 256 names per layout.

Compare Cachegrind instructions, allocations and index reads **within**
each layout across revisions. These are whole `cat-file --batch-check`
counts including parsing, header reads and output, not isolated search
costs. The controls do not exercise a fetch or establish elapsed speed.

The same job checks two distant runs of whole objects in one strictly
indexed pack. `ascending`, `descending`, `interleaved` and `shuffled`
use the same 1,366 IDs, every third entry in each half of a 4,096-blob
pack. Only the order changes. Compare `*-batch-check-fori.json` and
`*-batch-fori.json` separately. A scan that survives a distant probe
should reduce calls on the alternating runs without increasing calls on
a single stream. Check bytes too: promoting a sparse header stream can
copy more even when calls fall. The small check uses 64 IDs.

`near-linear` and `near-alternating` isolate two groups closer together
in that same pack. Both request the same 15 objects, starting with the
first object and jumping 4,124 bytes to promote a scan. The two groups of
seven start 98,976 bytes apart, outside one 64 KiB span but inside the
128 KiB scan radius. One order finishes a group before the next, the
other switches after each object. Both groups fit in two resident spans.
Compare the `.pack` calls, bytes and repeats between orders, separately
for headers and bodies. Alternating should not reread each group on every
switch. The distant and shuffled controls above still matter: retaining a
nearby span must not displace a distant stream or widen isolated reads.

`gap-narrow`, `gap-middle` and `gap-wide` revisit the lower span and
advance to an object 448 bytes beyond it. There are 4,124, 32,992 or
63,922 bytes left before the upper span. When that span covers the rest
of the planned read, only the gap needs filling. Each order then revisits
both ends, including the last whole object in the upper span. Compare
`.pack` calls and repeated bytes against the same order before the change,
not against the total number of requested IDs.

The matching `overrun-*` orders move only that last object one row
higher. Its header still fits, but its body needs 448 bytes beyond the
upper span before both sides are revisited. Evicting the joined spans
on that refill can undo the savings. When the lower slot has room,
the reader moves data between the existing buffers once to make space
for the continuation. The move is not a file read. If little room is
left, a second refill may still be needed.

The `gap-cross` control walks through both joins and reads a body
extending past the upper span;
that last refill is necessary. `--batch-check` stops at the header.
The ordinary output check runs for both clients before tracing.

`shallow-{512,2000}-{count,log,path}-*` records work counts without CPU
sampling on a 2,500-blob snapshot plus 128 commits in another pack. With
512 extra blobs the history index fits in 64 KiB; with 2,000 it crosses the
threshold so that a full walk exercises promotion. Neither is a timing row.
`python3 bench/log_walk.py --check --fori "$FORI"` compares output with
pinned Git on both shapes and the 101-commit chain; it does not profile.

`fori-ci/profile-start-history-*` runs `log-1 log-20 show` on both the
small fixture and `--size linux` (artifacts in `startup/linux/`).
Check `images.json` and the raw
linker reports before attributing any difference to layout.

`fori-ci/profile-start-order-pages-*` also runs Go HEAD and clean status.
`cold-*.json` separates distinct guest virtual pages referenced under Lackey
(including data, excluding kernel and page-cache reads), successful strace path
keys and one native cold launch after dropping caches. `own-cache.json` records
fori priming and reusing its own untracked cache with 100 × 100 extra files,
then counts both clients with and without cache use on that same index.
This diagnostic leaves the ordinary benchmark's Git-only cache control intact.

`fori-ci/profile-start-order-*` isolates link order on Linux ARM64. Both
images use lld and static PIE. Cachegrind records symbol names for version,
HEAD, branch and log -1 on a separate tiny repository. The variant places
functions reached by more commands first, retaining address order within
bands. The workflow checks symbol coverage and order before timing on the
small fixture. Counts of 4 KiB pages containing function starts are layout
diagnostics, not measured page faults. No production build uses this order.

`fori-ci/profile-start-order-history-*` replaces the small measurement fixture
with the pinned shallow Linux snapshot and the warm panel's synthetic history.
The training commands remain unchanged. Compare version and HEAD controls to
held-out `rev-list --count HEAD`, `log`, `log -- bench-history` and `show`.
The profile uses single starts even where the hour benchmark batches starts.
For `--variant`, `paired.json` and the summary show medians of within-round
wall ratios (higher favors the denominator), plus variant minus baseline
wall and CPU in microseconds and fault counts. These are not ratios of
medians. Inspect raw samples by position, the independent instruction and
file probes, and linkage before attributing a difference to layout. A single
runner cannot establish the speed gate.
