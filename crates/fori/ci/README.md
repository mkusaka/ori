# Runner outages

A failed job with no failed step is **not** a passing comparison. Keep the
run red until all required results have been collected. Do not retry a test
failure merely because another job lost contact.

## Check a full main Proofs run

Use the tested checkout, including its `compat/verify/costs.tsv`. Save the
complete, paginated jobs and artifacts responses as `jobs.json` and
`artifacts.json` under a directory named for the run ID. Keep the original
`results-N.zip` archives there. The log uploads must be listed, but there
is no need to download every prover log.

```sh
python3 -B crates/fori/ci/proof_results.py "$run" --head "$head"
```

Use the full commit ID from the run listing, not a branch tip. This checks
original main runs of `Proofs`, not selected IDs or pull request subsets.
It uses the tested planner to assign the proofs and negative controls to
shares. It checks the trial and both publication steps, the archive digest,
size and member name, and every result's assignment. Two shares cannot
exchange items even if their combined totals still match.

`assigned` counts verified inventories, not successful proof verdicts.
The last line from `count.py` covers **only those inventories**. The reader
also requires both header jobs, the plan, every share and the aggregate
`All items, each with a result` to finish successfully. A missing upload,
an uncached ZIP, a rejected control or an unfinished job keeps the exit
nonzero. If a share finished after the artifact listing was saved, refresh
that listing and look for **both** `logs-N` and `results-N` before requesting
a rerun. Neither an older listing nor a missing local ZIP proves that the
upload failed. No prover is run locally.

## Reconcile queue snapshots before counting demand

A saved jobs response can still say `queued` after the run finished or was
cancelled. Use the latest saved run listing and existing per-run cache:

```sh
python3 crates/fori/ci/runner_status.py --queue runs.json
```

`runs.json` is an array in `gh run list --json` format with `databaseId`,
`headSha`, `workflowName`, `headBranch`, `status` and `conclusion`. Include
`attempt` when available. Put each jobs response at `RUN_ID/jobs.json`
beside the listing. Use one listing, not overlapping pages. Run and head
must match exactly. A listing without attempt numbers cannot rule out a
later rerun, even when each jobs file contains only one attempt.

- `reconcile` excludes open job rows for terminal runs. An active run with
  no assignments but matching entries in `RUN_ID/artifacts.json` also needs
  review: the files may come from different observations or attempts. No
  artifact proves a job verdict. `excluded-open` counts the omitted rows.
- `no-open-snapshot` means an active run has no observed open jobs. Check
  concurrency and downstream fan-out before inferring idle capacity.
- Within each label set, `waiting` counts queued jobs without runner IDs;
  `oldest-created` is a queue candidate, **not** a measured wait. Other
  unassigned states stay separate. `progress` requires an assignment, start
  and successful step; `assigned` lacks that evidence. Neither establishes
  current occupancy. One run can mix queued and executing jobs.

For `fori mixed` writer jobs, a newer artifact listing can disagree with
only part of the job snapshot. If the run has assignments, an explicit
first attempt and a full head, `--queue` checks open writers against the
complete `artifacts.json` when present. It uses the same exact shard and
paired Mac assignments as `io_assignments.py`, not artifact order. It
checks metadata, not ZIP contents.

- An unassigned writer with even one matching publication cannot still
  be awaiting its first pickup in that snapshot. `reconcile` excludes
  just that row from pool counts and oldest queue candidates. Other
  waiting jobs on the run remain visible.
- An assigned open writer with all its outputs listed is `published-open`.
  It may still be cleaning up. A single upload from a paired Mac job leaves
  the job in its usual assigned state: the other trial may still be running.
  The diagnostic prints the matching artifact IDs in trial order.
- Never infer success or a finish time from an upload. Run-level artifacts
  do not distinguish retries, so missing attempt numbers and later attempts
  disable this per-writer check. Revisit the job verdict on the next sweep.

These counts cover only the supplied listing, not a synchronized fleet
sample. Exit 1 flags active runs or inconsistent observations. Exit 0 means
no open queue to investigate in this view, **not** that tests passed.
Cancelled runs may have no jobs. Invalid inputs exit 2. Use the job-based
modes separately for verdicts and elapsed time. Never retry from this view.

## Check the existing evidence first

Use one complete Actions jobs response per run and attempt. Reuse saved
responses when possible. For a run with at most 100 jobs, one request is
enough (`RUN_ID` is the numeric run ID):

```sh
gh api "repos/{owner}/{repo}/actions/runs/$RUN_ID/jobs?per_page=100" > "$RUN_ID.json"
python3 crates/fori/ci/runner_status.py "$RUN_ID.json"
```

Pass multiple files together to correlate different workflows. Don't mix
snapshots of the same run. The tool rejects duplicate jobs and partial pages.
For larger runs, combine all pages into one `jobs` array with the original
`total_count`. It reads files only; it never retries or changes jobs.

- `interrupted?` means an assigned job failed with a step still open and no
  failed step. Check the runner annotation, last log entry and artifacts.
  A completed trial followed by a lost upload can still lack required results.
- `failed-step` takes precedence, even if cleanup also lost contact. Inspect
  the failure, including any aggregate reporting missing prerequisites.
- `unexplained` needs investigation. A missing log alone is not a diagnosis.
- `unassigned` means there is no runner ID. Queued jobs can already contain
  a start timestamp. Look for new assignments **and completed steps** on
  each affected platform before assuming recovery.

Exit 1 requests review of non-successful jobs or an empty selection. Skipped
jobs do not count as executions. The peak and minutes use only closed,
assigned job intervals, not live machine counts or billing. A disconnect can
leave an interval open long after execution stopped. Check actual memory and
disk diagnostics before attributing a loss to resource exhaustion.

## Find mutation controls in a check run

Find `Run bash crates/fori/ci/compare.sh controls` and `controls-<os>` at
**the exact head revision**. The owner depends on the event:

- A push to `main` starts two primary Linux jobs. **lint** runs controls
  after its checks, in parallel with the independent **tests** job. Its
  second native action (`oracle`) installs the pinned Git and runtime
  dependencies without reinstalling Rust or restoring the Rust cache.
  An ordinary lint failure does not skip controls. A checkout failure,
  failed Git setup, cancellation or loss of this runner can leave them
  missing. A failed combined job is not necessarily a compiler failure.
- Dedicated `fori-ci/check*` pushes and scheduled runs keep controls in
  **tests**, before the workspace command on each selected platform.
  A failed shared native setup leaves both kinds of evidence missing.
- Pull requests retain the standalone hosted **controls** check. Manual
  work counts run no mutation controls.

The shared jobs reserve a 30-minute control step and five-minute upload.
A failed control can still produce a partial `controls.txt`. Require a
successful step and upload; neither a green workspace test nor a file alone
proves detection. Check workspace and optional HTTP results independently.
The Linux configuration diagnostic is for setup or workspace failures,
not a control mismatch or artifact delivery failure.

When comparing old and new main runs, include time waiting for assignment
and the last job to finish. A later control result can be hidden behind a
longer workspace run. `runner_status.py --timings` uses the number of native
steps in the job snapshot to distinguish the two setup intervals in a saved
lint log. It does not charge intervening lint commands to Git setup.

### Measure the main check from saved runs

Run `python3 -B crates/fori/ci/fast_main.py runs.json` on the same listing
and adjacent job files as `--queue`. Include `event`, `attempt` and `createdAt`
in the ordinary listing when available. No extra request per job is needed.
The reader accepts the two-job fast check and the preceding three-job layout
with separate mutation controls. It verifies successful, ordered step names,
including both setups on combined lint, control publication and optional HTTP.
It does not check the contents of the control archive or compare Cargo cases.
Use the test profile comparison below for the latter.

Compare like labels, platforms and time origins. `run` starts at workflow
creation and includes `pre_jobs`, the interval before the first active job
was created. `jobs-only` starts at that job and can miss a long wait behind
another run. Neither measures push delivery. `event-unknown` marks listings
without the event type; do not assume these prove push coverage. Explicit
non-push events are excluded. A successful run must have all expected jobs
and steps; ordinary failed, cancelled and active runs are listed separately
rather than charged zero seconds. Exit 0 means every selected run was
measured, 1 means exclusions or no sample, 2 means inconsistent input.

`span` ends at the last job completion. `control_finish` ends at the control
upload, `oracle` measures its preceding Git setup, and each role's `wait`
runs from job creation to pickup. `machine` sums assigned seconds per run;
`longest_run` is the longest individual execution without queueing. Compare
both with `span` before attributing changes to the workflow. Percentiles
use nearest rank for p90. The ten-minute count uses the indicated origin
and includes runs exactly at the limit.

## Compare integrated work-count jobs

At the tested revision, run `python3 -B crates/fori/ci/count_jobs.py
RUN_DIRECTORY FULL_HEAD_SHA` on a numeric run directory containing
`jobs.json`, `artifacts.json` and any cached `counts-PANEL-SHA.zip` files.
Use a default `fori-ci/check-integrated-*` run, not a manual selection.
No download or extraction is needed to see job times.

- The reader matches the original attempt and exact head, one label set,
  static restore and parent download, then the ordered comparison and
  publication steps. It accepts the old eight-job layout and the current
  batches. Truncated old job names only confirm the visible prefix.
- `wait` starts at job creation. `setup` runs from pickup through the start
  of the first comparison. `span` covers earliest count job creation to
  last count job finish, not the producer or the rest of the workflow.
  Only a complete successful job set gets aggregate times. For standalone
  jobs `model` keeps each leading job's actual start and duration and adds
  the other panels' comparison and upload seconds. It assumes unchanged
  pickup and execution times and no additional inter-step delay.
- Artifact IDs come from exact names in the run manifest, not upload logs.
  Each cached ZIP must match its digest and contain only `counts.json`.
  Check both sizes and both clients for every planned operation. An error
  arm is not a measurement even if the job succeeded. Reports must match
  the checkout's limits, Linux x64 platform and static allocation probe.

Exit 0 means complete count evidence, 1 means missing reports, unsuccessful
jobs or error arms, and 2 means inconsistent inputs. A complete set does
not establish which previous counts were available, whether the comparison
threshold applied, or whether the entire workflow passed.

## Verify the macOS HTTP oracle

A successful `git version` does not exercise `git-remote-http`. In [run 52791604779](https://github.com/mkusaka/ori/actions/runs/52791604779/job/163406001698), the oracle omitted `Accept-Language` when `LANGUAGE` was empty and `LC_ALL` was `de_DE.UTF-8`. A build without gettext disables the locale fallback even if the executable has no non-system dynamic dependencies.

From the repository root, check the helper that belongs to the tested installation:

```sh
helper="$("$FORI_GIT" --exec-path)/git-remote-http"
python3 -B compat/upstream/mac_libraries.py "$helper"
python3 -B compat/upstream/mac_http.py "$helper"
```

The second check uses a temporary home and an empty repository advertisement on loopback. It requires one request and an empty ref list for each case. The German locale must supply the first header; an explicit Canadian French preference must replace it in the second. Look for `Git HTTP: LC_MESSAGES fallback and LANGUAGE override verified` on both the producer and the restored client. This checks the oracle, not native HTTP conformance.

## Read a failed compatibility job

The native client restore (or standalone ARM build) must succeed before a
comparison can start. After that, inspect the writer refusal probe, local
transport probes, public trust check and scenario report separately. Each
probe step has a five-minute timeout inside the 60-minute job. On SHA-1/files,
`Local transport exits: HTTPS=0 SOCKS=0` means both disposable tests passed.
The public repository check still needs successful earlier steps and runs
only on Linux. A failed local probe must not trigger a live request.

An ordinary probe failure keeps the job red but does not skip the comparison.
Check `compat-<os>-<kind>` against the registry at the tested commit with
`tests/compat/results.py`. A difference can leave a useful report. Conversely,
a matching report cannot clear an earlier failure, even if the upload was
successful. Cancellation, runner loss and a job timeout may prevent publication.
Keep upstream self-comparisons separate; those do not depend on native clients.

### Join native Linux ARM comparisons

Each format runs in two jobs on the same machine type. The single ARM
sample when x64 is primary also splits. Native x64 stays whole.
The first ARM part starts `patches.algorithms`;
the second starts `names.config-edits`. This keeps the two longest SHA-1
files campaigns apart. That format assigns the other names evenly by a
stable checksum. The others give the first part 48 of 100 buckets because
their configuration test runs one seed rather than 500.

A part is not a format verdict. The join downloads both `-part-1` and
`-part-2` artifacts for the format. To repeat it with the tested checkout:

```sh
python3 -B crates/fori/tests/compat/results.py run.json sha1-files --timings \
  --join part-1/run.json part-2/run.json
```

Use a new output path. A missing, repeated or misplaced scenario prevents
publication. A complete comparison with differences publishes diagnostics
and fails. The joined artifact keeps the original format name. Check each
part's clock separately; start times on different runners cannot be compared.

### Join native macOS comparisons

Each format uses three Mac jobs with the same 60-minute limit. Each job
restores the same clients and runs the names assigned by `1 + CRC32(name) % 3`.
Only part 1 of SHA-1 files runs the HTTPS and SOCKS probes. The configuration
case runs eight commands on macOS, including SHA-1 files.

Keep `compat-macos-26-KIND-part-N.zip` for N = 1, 2, 3 and the complete
`compat-macos-26-KIND.zip`. The join runs on Linux without executing the
clients. It checks the Mac assignments and three independent timing records
per format using the same reviewer as Linux. For example:

```sh
python3 -B crates/fori/tests/compat/results.py run.json sha1-files --timings \
  --parts 3 --join part-1/run.json part-2/run.json part-3/run.json
python3 -B crates/fori/tests/compat/check_results.py "$run" macos-26 all --head "$head"
```

For one timed part use `--parts 3 --part N` with `run.py` or `results.py`.
A diagnostic part is not a substitute for the joined report. The workflow
has no macOS Git self-comparison.

### Join Git self-comparisons

The independent Linux Git controls use the same two parts per format.
Each job runs Git on both sides. The SHA-1 files control still runs one
eight-command configuration seed, not the native 500-seed campaign. Keep
both `upstream-self-KIND-part-N` artifacts as well as `upstream-self-KIND`.
Use `--self-test` for each part and for the join. For example:

```sh
python3 -B crates/fori/tests/compat/results.py run.json sha1-files --self-test --timings \
  --join part-1/run.json part-2/run.json
```

A native result cannot fill a gap in the Git control. A missing part, a
repeated scenario, an unsupported command or a replay refusal invalidates
the control. Never combine worker clocks or reports from different runs.

### Diagnose incomplete comparison joins

Run `check_results.py` on the tested checkout with the original job and
artifact listings. Keep the source archives even when the joined report
is missing. For example, to inspect all four Linux ARM formats and the
corresponding Git controls:

```sh
python3 -B crates/fori/tests/compat/check_results.py "$run" ubuntu-24.04-arm all \
  --head "$head" --against-self
```

After a split panel fails review, the reader reports each part separately.
`partial` identifies the original job and artifact. Its scenario count,
failed steps and worker timings come from that part alone. `unavailable`
reports an absent, cancelled or unverified assignment. A failed comparison
can supply diagnostics only if setup succeeded and the report was published.
Check the first failure before requesting another run; for example, an
absent join can conceal a different result in the other completed part.

Readable parts do not substitute for a successful join. The command
still exits nonzero and does not compare partial panels against each other.
The joined rows must preserve the source values and their JSON types,
including nested exit codes. Extra part jobs or artifacts are not ignored.

### Diagnose long comparison steps

`compare.sh run` records the worker pool in the existing `run.json` for
both native and upstream self-comparisons. To replay a downloaded report,
use the registry from the tested revision. Add `--self-test` for Git versus
Git and pass the same `--filter` for a subset. For example:

```sh
python3 -B crates/fori/tests/compat/results.py compat-ubuntu-24.04-arm-sha1-files.zip sha1-files --timings
```

Each `timing` records the pool's `workers` limit, `start_ns` relative to
pool creation and `elapsed_ns` through fixture cleanup. Local `run.py` needs
`--timings --json FILE` with one kind and no `--keep` to collect these.
Older archives still support ordinary review but not timing replay.

- Last finish measures the pool, not checkout, queue, JSON encoding or
  publication. The last scenario need not be the longest. Summed worker
  seconds overlap and are **not** machine seconds.
- Compare the registry and longest-first models to each other. Both start
  with empty slots and use fixed observed durations, ignoring idle gaps and
  changes in contention. The lower bound is the larger of the longest task
  and total work divided by available slots. These are estimates, not a
  second measurement. The replay does not change scenario order.
- Check the slowest rows for early failures or refusals before planning
  work. Keep the extended Linux configuration-edit trial separate from its
  ordinary counterpart. A command count excludes setup and strict checks;
  it is not a duration. Do not use a short failed prefix as a success cost.

## Check the fast main test profile

Only a push to `main` selects `fast-tests`. It sets Cargo's test optimization
level to zero in the tests job, with a separate Rust cache key. It does not
change debug assertions, debug line tables, static linking, stress settings,
test selection or the optional HTTP feature run. PRs, scheduled checks and
`fori-ci/check*` keep the normal optimized test profile. Release clients and
timing measurements do not use the fast profile. Main alone does not prove
that the optimized binaries behave identically.

Compare saved full and fast test logs at the same head and on the same
runner labels. Use timestamped Actions job logs, named by numeric job ID,
each beside its complete `jobs.json` response:

```sh
python3 crates/fori/ci/compare_test_jobs.py full/101.log main/202.log
```

Check the printed build profiles as well as elapsed seconds. Compare warm
and cold cache cases separately. The tool counts Cargo targets, harness
summaries, and passed and ignored test names with multiplicity, separately
for workspace and HTTP. Interleaved output can put a new target header
before the previous test finishes, so these are independent inventories,
not a proof of which binary printed each name. Exit 0 means these rows
match, 1 lists changes, and 2 means missing, failed or incompatible evidence.
Do not infer a speedup from compiler time alone: compare queue plus whole
job time and check for slower tests or timeouts.

## Check hosted ARM handoffs offline

Use a trusted original-attempt cache with complete `jobs.json` and
`artifacts.json` responses, `logs.zip` or individual `JOB_ID.log` files,
and result ZIPs named `ARTIFACT_NAME.zip`. Do not mix runs or attempts.
If both log sources exist their handoff markers and completion evidence must
agree. Use the embedded job name, never the archive member number. Example:

```sh
python3 crates/fori/ci/arm_handoffs.py transfer DIRECTORY --require-hosted
```

A zero-byte `JOB_ID.log` is an empty download, not evidence. The reader
reports it and checks the full job log in `logs.zip` if present. Without
that log the handoff stays incomplete. Nonempty logs must still identify
the right job and checkout, and their handoff markers must agree with any
full log. Do not replace a failed or partial nonempty log with another source.

For ordinary and supplemental hour panels and `transfer`, `--require-hosted`
requires the producer and each measured job to have a runner assignment in
GitHub Actions group 0 and exactly the expected label (`ubuntu-24.04-arm`
or `macos-26`). A queued job's requested label alone does not establish
placement. The untimed plan and unrelated panels can run elsewhere. Without
this option the reader checks handoffs, not placement; use that mode to
review the intentional pool pilot.

For the Linux hour placement pilot, compare `fori-ci/bench-hour-pilot-hosted-1`
with `fori-ci/bench-hour-pilot-pool-1` at the same revision. Both build on
hosted ARM and run ten Linux samples. Only the latter samples on
`FORI_LINUX_ARM`; an unset or hosted default label invalidates the pool plan.
Require the actual job labels and the matching `FORI_ARM_SAMPLE` source in
`host.arm_sample`, including the unscored Git/Git controls. Keep the two
`hour-linux` reports separate. Neither pilot schedules Mac samples or the
cross-platform join. Do not use a pilot as a release timing result.

`transfer` checks the three transfer profiles. `hour` checks ten Linux ARM
hour samples. Run `hour-macos` separately on the same directory for the ten
Mac samples. Each panel requires its own producer, client path, digest and
restore logs. A missing panel cannot inherit the other's result.

For the ordinary warm subset, run these checks from the tested revision:

```sh
python3 crates/fori/ci/arm_handoffs.py hour DIRECTORY --require-hosted --require-samples
python3 crates/fori/ci/arm_handoffs.py hour-macos DIRECTORY --require-hosted --require-samples
```

A valid receipt binds the sample bytes to the client but does not establish
which operations ran. `--require-samples` checks the same bytes with the
benchmark readers. Each ordinary shard needs its own five operations, the
planned group and start count, a consistent runner model, and 20 warm pairs
per operation with positive wall times and SSH service observations where
applicable. Read `checked measurement inventories=10/10` separately from
`handoffs=10/10`: a complete set of samples cannot replace a missing restore
log or a failed job. The option also checks the assigned rows for supplemental
hour and upkeep timing jobs. Transfer profiles do not contain these samples.

For a `fori-ci/bench-groups-hour-*` supplement, run both checks on that
run's directory, not the ordinary hour directory:

```sh
python3 crates/fori/ci/arm_handoffs.py groups-hour DIRECTORY --require-hosted --require-samples
python3 crates/fori/ci/arm_handoffs.py groups-hour-macos DIRECTORY --require-hosted --require-samples
```

Each OS needs five replicas of both `hour-worktrees` and `hour-upkeep`
with the small fixture and 20 pairs. Check the job prefix through fixture
size; the runner may truncate the operation list. An extra sample job on
that OS is an error even if it uploaded nothing. All hour panels require
successful packaging before publication and download, restore, measurement,
binding and publication in order. Expect `receipts=10/10` and `handoffs=10/10`
for each OS. Neither count establishes benchmark validity or speed. Use the [benchmark
summary](../bench/README.md) for those; never pool the two schedules.

`upkeep` expects the shared hosted build
with both Linux variables unset: two uploads from `bench-tools`, ten timing
samples, four random and four storage archives on ARM, and the independent
Mac random job on the default label. Do not apply that inventory to configured
pools, earlier split builds or the companion Mac workflow.

For each paired Linux job, expect one functional download followed by two
uploads in order: storage, then random. The checker associates both artifacts
with the same job ID and requires both named trials and publications to have
succeeded for handoff credit. A failed job can still leave useful independent
results: inspect the separate step outcomes and logs. Older snapshots with
eight standalone functional jobs remain readable, but a mixture of paired
and standalone owners is ambiguous and rejected.

Compare the run and head with the intended revision. Each selected job needs
its exact checkout, job name, successful assigned metadata and cleanup. The
checker follows artifact IDs and digests from publication through download
and hashes the returned ZIPs without extracting them. For timing and transfer
clients it also checks the ordered executable digest and restored CLI hash.
For the functional Git bundle it checks archive identity, not individual
members. The independent Mac random job has no producer download.

Read the counts separately:

- `archives` counts exact result ZIP digests in the run manifest.
- `logged` counts those archives with matching closed logs and ordered
  publication, download and restore markers as applicable. A job missing
  from an older snapshot has `job=None`, never an inferred assignment.
- `receipts` counts timing archives with a matching `client.json` (at most
  4 KiB) and `samples.json` (at most 8 MiB). The replica, run, head, sample
  bytes and ARM client path must agree. All returned CLI hashes must match
  one another, any in-process candidate hashes and the logged producer if
  available. Consistency alone does not establish which producer ran.
- `handoffs` additionally requires successful assigned job metadata for
  both sides and a receipt for every timing result. Historical samples
  without receipts can still show logged transfers, not complete handoffs.

Exit 0 confirms these handoffs only. Exit 1 needs review (including missing
logs, receipts, unsuccessful jobs or changed action messages); exit 2
indicates invalid input. The logs are not signatures. Inspect trial results
separately; a successful upload does not certify performance or safety.

### Verify the Asked by tools measurements

Use the checkout from the tested `fori-ci/bench-design-local-sha1-files-*`
run. Save **all pages** of jobs and artifacts, not just the first hundred.
The local DESIGN batch has 110 sample jobs across both platforms. Combine
pages of each listing into one object with the original `total_count` and
one `jobs` or `artifacts` array. Keep the original attempt's `logs.zip` and
the 15 `raw-OS-N-local-SIZE.zip` files per platform (`N` from 1 through 5;
`SIZE` is `small`, `go` or `linux`). Other shards are not needed here.

```sh
python3 crates/fori/ci/arm_handoffs.py design-tools DIRECTORY
python3 crates/fori/ci/arm_handoffs.py design-tools-macos DIRECTORY
```

Both commands require hosted placement, successful measurement and handoff
steps, and the returned client receipts. Each selected ZIP must contain the
six warm operations for its fixture: `head`, `branch`, `for-each-ref`,
`ls-files`, `batch` and `merge-base`. Check the planned start counts and 20
positive paired wall times for each. Linux also measures `head` cold with
one start. Neither that control nor `rev-list-count` replaces a warm row.

Require `checked measurement inventories=15/15` and `handoffs=15/15` on
**each** platform. These are coverage counts, not a speed verdict. A shard
can contain unrelated operations, and a runner model can have fewer than
five replicas even if all 15 ZIPs arrived. Do not pool different machines,
cache conditions or storage formats. Use the [complete DESIGN report](../bench/README.md#complete-revision)
for acceptance.

## Measure logs when a job snapshot lags behind

Run `python3 crates/fori/ci/log_spans.py DIRECTORY` with a complete saved
`jobs.json` response and the corresponding original-attempt `logs.zip`.
The report leaves both files untouched. Use only trusted Actions archives;
the recorded markers are not signatures. It reads the top-level job logs,
not repeated step logs. The ZIP's numeric prefixes are not job IDs. Match
by the full `Complete job name` line, including any workflow prefix.

Only count a span with a matching initial checkout, an artifact run ID or
upload URL for this run, and an orphan-cleanup line. A missing job in the
snapshot can still have a measured span but has no inferred job ID. Likewise,
a log beside a queued job does not update its status. Compare the reported
peak and summed minutes with `--timings` once the job list is current. These
intervals cover first logged activity through cleanup, not queue time,
billing, complete machine occupancy or proof that a test passed.

Exit 1 requests review of annotations, missing evidence, unmatched or
unsuccessful jobs. Exit 2 means the input is invalid or ambiguous, including
reruns, conflicting run markers, wrong checkouts, duplicate job names, job
logs over 128 MiB or lines over 1 MiB. Exit 0 only reconciles observed logs
and successful job metadata. Verify the expected inventory separately.

## Measure an existing run

```sh
python3 crates/fori/ci/runner_status.py --timings first/jobs.json second/jobs.json
```

Use one run attempt per file. Compare the same workload IDs, not just the
number of green jobs. Each report lists closed assigned jobs longest first:

- `wait` is job creation to recorded start, in seconds. It does not include
  time before the job existed. The summary sums these waits across jobs;
  parallel waits overlap. `run` and total minutes exclude this wait.
- `span` is earliest non-skipped job creation to last observed finish. `last`
  identifies the finishing job, not necessarily the longest job. Check the
  run creation time separately when measuring push-to-result latency.
- `setup`, `native` (the local CI action), `cache/post`, `artifacts`, `build`
  and `checks` use known step names. For sequence interruptions the producer
  build includes packing, setup includes client restoration and checks include
  the nested trace uploads. Separate mixed and static archive packaging
  steps count as `artifacts`. Their restore steps include runtime setup.
  SHA-256 work is included in those steps, not a separate charge. The I/O
  compile counts as `build`, loader and volume trials as `checks`.
  `other` includes unrecognized trial steps. Inspect
  `longest` for the slowest closed step. Overlaps count once in step order;
  `gap` includes missing timings and any tail after a lost connection.
- Optional full timestamped logs named `JOB_ID.log` beside the JSON give
  estimates within the recorded native actions. These are **not additional**
  seconds. Recognized command groups end at the next group; the last group
  in a truncated log has no estimate. `git-hit`, `rust-hit`, `git-miss` and
  `rust-miss` are seconds in cache actions with explicit restore or miss
  messages matching the requested key. A lookup alone is not a successful
  restore. Unresolved groups remain `restore`. A hit does not imply a warm
  compiler, correct Git installation or successful test.
- On Linux, `packages` measures the start of `upstream.sh` through package
  installation, including index refresh. `git` measures the remaining build
  or verification. Older logs and failed installs without the completion
  marker keep both costs together under `git`.

`partial` excludes live or unassigned jobs from totals and requests review
(exit 1). `closed` describes timestamps, not success or coverage. A snapshot
can predate the creation of downstream jobs. The combined peak sweeps all
closed intervals together, not the sum of independent pool maxima.

### Native setup

Only lint needs the optional Rust formatter and linter. Linux functional
checks can set `FORI_FUNCTIONAL_ONLY: 'true'` to retain Git dependencies and
`strace` without installing Valgrind and kernel tools. This also applies to
Git setup after mixed client transfers. Leave it unset for work counts,
profiles, search measurements and overlap metrics, including consumers that
restore static clients. Git cache hits still require runtime dependencies
and verification. Changing `upstream.sh` invalidates the Git installation
cache; compare like-for-like cold and warm jobs separately.

## Replay a machine limit before launching a batch

```sh
python3 crates/fori/ci/runner_status.py --stagger 40 check/jobs.json upkeep/jobs.json official/jobs.json
```

Supply complete, finished jobs responses in **priority order**. Put the run
whose latency matters most first and compare several orders. Include all
competing pools, even hosted timing jobs. Check each printed head against
the intended workload revision. A run that has not created all its jobs yet
can look closed, so verify completion and the planned job IDs separately.

The replay leaves a run in place if its actual overlap fits. Otherwise it
finds the first window with room for the run's peak throughout its span.
This conservative window can miss a shorter delay that interleaves waves of
jobs. Later runs see the shifted jobs, not the reservation. A job can start
when another ends. Jobs within a run move together: execution
times, queue waits, gaps, dependencies and the job inventory stay fixed.
Priority is not launch order; a lower-priority run can fit in an earlier gap.
This is not a search for the globally shortest schedule.

- `delay` is added to the recorded run, not to the previous run's finish.
  `finish` and `span` are seconds since the earliest observed job creation.
- `observed above limit` counts wall seconds over the limit. `excess
  machine-minutes` counts only occupied slots above it, not potential savings.
  Total starts and machine-minutes do not change in this model.
- Skipped jobs never occupied slots. Failed steps still used machines and
  still require review (exit 1). Missing assignments, open or interrupted
  jobs, cancellations, mixed attempts or a run that exceeds the limit alone
  prevent a projection (exit 2). Use `--timings` alone for partial evidence.

No workflows are started, delayed or cancelled. Changing the real launch
order can change queue waits, cache hits and execution time. Recheck actual
intervals after the next independent batch; do not treat a modeled peak as
an enforced quota or a result for workflows absent from the inputs.

## Move new work to hosted runners

A repository administrator can temporarily **delete** the affected Actions
variables without editing workflows. Record the original values first.

| Variable to remove | Effect when unset |
| --- | --- |
| `FORI_LINUX_X64` | Use the fallback matrix, normally ARM for primary Linux and hosted x64 for x64-only jobs. |
| `FORI_LINUX_ARM` | Use `ubuntu-24.04-arm` for ARM jobs. |
| `FORI_MACOS` | Use `macos-26` for Mac jobs. |

Remove all three for the default hosted layout. Do not substitute hosted
labels as variable values: a nonempty x64 variable also selects the larger
x64 matrix, ARM repeat and concurrency settings. Record the resulting change
in coverage. Keep timing jobs on their prescribed machines. Already queued
jobs do not move. Check labels on new jobs and on each rerun attempt.

A hosted success does not prove the original pool recovered. Look for a
fresh assignment with a successful step on each original label. If no work
remains there, coordinate a controlled probe with the administrator. Check
architecture, native build and interposition in `fori-ci/runner-smoke*`.
Restore only verified pools and confirm the next jobs use the intended labels.

## Verify hosted measurement clients

`fori-bench`, `fori-upkeep` and the shared ARM jobs in `fori-profile` pass
an expected digest separately from `bench-client.tar`. The producer writes
its `digest` step output after packing succeeds. The consumer receives that
job output as `FORI_CLIENT_DIGEST` only during restore. For the split bench
matrix, `plan` has no digest; the only other direct dependency is the
matching native producer. Do not make one OS wait for the other.

The digest is SHA-256 of the ordered `shasum -a 256` lines including the
final newline. Paths are relative to `crates/fori` and include the Rust
host. The CLI is first, followed by `fori-http` only for HTTP profiles.
This compares the restored executables, not ZIP metadata or the archive
transport checksum. Existing link, executable and Linux static checks
still apply. The digest matches a build in this run, not a trusted release
signature or a guarantee of reproducibility between builds.

A missing or malformed expected digest stops before extraction. Changed
bytes or paths fail the restore step before measurement. Treat a failed
restore as missing evidence, never substitute a locally built executable.
When reviewing a run, check the producer output, every matching restore
step and the expected sample inventory separately. A successful download
alone is not a successful measurement.

### Check the client again after a hosted benchmark

Each `fori-bench` raw sample archive also contains `client.json`. After
measurement, `bench/client_receipt.py` resolves the release link, hashes the
CLI and compares its ordered manifest with the producer output. It checks
any `host.candidate_sha256` values in the returned rows and records the
relative client path, executable SHA-256, sample SHA-256, run ID, commit and
raw artifact name. Some panels do not record an in-process candidate hash;
the before and after checks cannot detect temporary changes during a trial.

The summary receives both producers' outputs directly. It verifies each
receipt against its own platform, replica, run, commit and sample bytes
before passing the file to `join.py`. A missing or inconsistent receipt
excludes that file and keeps the job red. The raw upload still runs after a
failed check so the original observations remain available for diagnosis.
Neither a receipt nor the archive digest is a signature. Only compare them
with the corresponding run and independently obtained producer evidence.

## Check the hosted x64 comparison

When ARM is primary, the additional hosted x64 overlap job needs two x64
producers. `static-tools` supplies the same release executable and pinned
Git used for faults and work counts. `overlap-hosted-tools` builds the
interposable executable with its HTTP and TLS helpers at the same time.
Neither producer waits for the ARM or Mac build. Check both downloads
before interpreting a failed checkpoint. `FORI` must select the dynamic
client for checkpoints; damage tests and size measurements still use the
release link. A failed producer leaves the comparison incomplete.

## Recover only missing evidence

Wait for the run to finish. Save the original job IDs, attempt, commit and
artifacts. Check architecture-specific dependencies first. For example,
Proofs shares require the matching `proof-tools` cache for the new runner
architecture and tool script hash. A failed-only rerun skips a successful
planning job, so it cannot warm a missing cache. Check for a compatible
entry from another plan before retrying those shares.

For shared functional builds, `archive.sh` hashes the finished tar and
publishes its SHA-256 as a step output. Compare the `Transfer SHA-256:`
lines for the **same filename** on both machines. The consumer requires the
corresponding job output from its direct producer before opening the tar
for extraction. A missing, different or concatenated value fails the
restore. Do not fill it in from the downloaded archive.

| Job output | Archive | Consumer |
|---|---|---|
| `transfer` | Mixed clients with Git, or `upstream.tar` | Mixed shards or static jobs |
| `release` | `compat-clients.tar` or `fori.tar` | Comparisons, overlap or static jobs |
| `dynamic` | `overlap-clients.tar` | Linux overlap only |
| `stopped` | `stopped.tar` | Linux stopped stash only |

Each job can receive multiple archives but only one of each role. Hosted
x64 overlap needs separate hashes for Git, the static CLI and interposable
clients. The optional stopped build cannot supply the ordinary race client.
Effects packs in the plan job alone. The standalone volume builds locally.
Timing jobs still use the ordered executable manifest described above.

A tar digest covers all members, including `client-origin` and Git when
present. It is not the Actions ZIP digest, a signature, a check on the
producer itself or a claim about test results. Compare exact run, head and
job identities separately. Earlier runs lack some or all transfer lines.

`transfer.sh` records the producer's OS,
architecture and a hash of its home directory in `client-origin`. If the
platform matches but the home directory changes, the consumer keeps the
native clients and builds the pinned Git locally. Its helpers and templates
must resolve inside the new installation. A different platform requires a
fresh producer, not just a consumer retry. A missing marker, missing Git on
a matching prefix, or an existing destination stops the restore. Older
workflow revisions do not have this protection: check both runner labels
and the Git helper path before relying on a cross-pool retry.

If every failed job was an infrastructure loss or a dependent
missing-result check, an authorized operator can rerun failed jobs once.
For mixed failures, select only the interrupted job IDs in Actions; rerunning
a producer may also rerun its dependents. Never retry the whole run to get a
green status. Verify the new attempt's labels, original workload IDs, logs,
artifacts and aggregate checks. If a dependency is unavailable or a real
failure remains, report it separately rather than counting a retry as proof.
