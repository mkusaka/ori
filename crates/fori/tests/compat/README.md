# fori compatibility tests

Run from the repository root with Python 3.9+ and a built upstream Git. Use a non-root account for permission tests. No Python dependencies.

```sh
d=crates/fori/tests/compat
g=.work/upstream-install
python3 -m py_compile "$d"/*.py "$d"/scenarios/*.py
python3 "$d/run.py" --upstream "$g" --fori "$g" --jobs 2 --filter '^first$'
python3 "$d/verify.py" --upstream "$g"
python3 "$d/controls.py" --upstream "$g"
python3 "$d/ignore_matrix.py" --upstream "$g" --fori "$FORI_BINARY"
python3 "$d/operands.py" --upstream "$g/bin/git" --fori "$FORI_BINARY" --quick
python3 "$d/option_matrix.py" --upstream "$g/bin/git" --fori "$FORI_BINARY" --quick
python3 "$d/run.py" --upstream "$g" --fori "$FORI_BINARY" --jobs 2 --json results.json
python3 "$d/together.py" --upstream "$g" --fori "$FORI_BINARY" --seed 41 --writers 2
python3 "$d/faults.py" --upstream "$g" --fori "$FORI_BINARY" --command add --seed 42
```

`verify.py` lists the registered scenarios and checks the snapshot against known fixture contents on all four kinds. It also checks child arguments, environment, stdin bytes, lock presence and the index read by a reference-transaction hook and a clean filter. `controls.py` runs deliberate mutations and checks both rejection and permitted differences. `first` follows rev-parse → edit → status → add → cached diff → commit → cat-file → status → index-pack, then upstream reads the incoming objects and continues with add and commit before another status.

Either binary argument accepts an executable, a directory containing `git`, or its install prefix. For full self-comparison in CI use `--fori "$g"` without a filter. The default matrix covers `sha1-files,sha1-reftable,sha256-files,sha256-reftable`; `--kinds` takes a comma-separated subset. `--filter` searches scenario names as a regular expression. `--keep` prints the directories of both fixtures and their recorded output. Otherwise temporary directories are removed. JSON is an array with `kind`, `scenario`, `steps`, `result`, `detail`, and `fsck` (status and text for both sides). `steps` counts command pairs that returned, including a final failure or refusal. It excludes fixture setup and does not count native successes. A scenario that runs no commands fails unless the fixture explicitly does not apply: `checkout.null-head` requires a loose HEAD and `names.pack-missing-tip` checks a loose ref against `packed-refs`. Both report `not exercised` on reftable, never `equal`. The final strict fsck findings and exit status must match, not necessarily be empty or zero. The log lists differences and failures, then counts and unsupported scenario names per kind. Differences and harness failures exit nonzero. Unsupported commands require a diagnostic, empty stdout and no visible changes, including inode replacement or changed ctime/mtime. After both repositories have been initialized, the runner attempts both final strict checks even if a scenario assertion or the first check fails. It records the original failure and any observer failure separately. A signal is a failure even if both clients die the same way. `--keep` retains the checks. The runner stops each scenario at its first discrepancy.

To check a CI artifact offline, use the scenario registry and environment of the tested revision. For example, `python3 "$d/results.py" upstream-self-sha1-files.zip sha1-files --self-test` checks the full Git self-comparison. For a filtered run pass the original `--filter` and `run.json` or its ZIP. The checker rejects duplicate, missing and unexpected scenarios, incomplete successful checks and refusals in self-comparison. A valid report with differences still exits nonzero. Older artifacts without `steps` cannot establish command coverage.

Machine stdout and exit status are exact. For `-h` usage, commit summaries, verbose add output and client diagnostics, presence matters but wording is free (`equal, other wording` is counted separately). Observer stderr witnesses must match byte-for-byte. `patches.am-hg-dates` also records the first 256 bytes of each normalized first stderr line in `hg_date_errors` for diagnosis, without changing the verdict. A failed command may leave fewer unpublished `tmp_pack_*`, `tmp_idx_*` or `tmp_obj_*` files than upstream, never extra ones.

Fixtures disable automatic maintenance (`maintenance.auto=false`, `gc.auto=0`). `commit.maintenance` enables it synchronously, forces a commit-graph write and verifies that the graph chain exists. When the parent did not supply `GIT_EXEC_PATH`, child comparisons ignore the default helper directory that upstream adds to `GIT_EXEC_PATH` and prepends to `PATH`. Explicit settings are compared.

`index-pack.bytewise` feeds a small pack through one-byte writes. `cat-file.stalled` withholds reads on a large blob once output starts. The runner terminates the command's process group on timeout. State includes worktree hard-link groups as well as symlink targets.

`ignore_matrix.py` compares ignored and untracked status, check-ignore return codes and output for root and directory spellings, negations and tracked paths, newline and NUL input, and negative check-attr warnings. Supply `--kind` to run one format instead of all four.

`operands.py` uses actual executable paths and case-sensitive Git configuration (`core.ignorecase=false`) on every fixture. Omit `--quick` for the discovery matrix and pass `--json differences.jsonl` to keep the mismatches. The comparison uses exit status, exact stdout, diagnostic classes and state (files, index rows, refs and metadata; not index stat refreshes or unreachable objects). Use `--command 'reflog show'`, `--site subdir`, or `--recheck differences.jsonl` to rerun a subset. `--self-check` requires equality in discovery mode too.

`option_matrix.py` uses the same comparison. Discovery requires `--docs /path/to/git/Documentation` from the reference version. It combines option definitions and `-h` output across 40 high-usage commands, tests values, repeats, negation, abbreviations and pairs in both orders, then fills a fixed-seed 20,500-case panel. `--inventory options.tsv` saves the discovered spellings. Both scripts accept `--baseline /path/to/old-fori --baseline-json before.jsonl` for a paired comparison. The two `--quick` panels require equality and share one two-minute Linux CI step; discovery is not a CI gate.

`unverified-progress` is a refusal, never equality. Only `sequence.todo-lock` step 2 and `sequence.range-nil-reset` step 1 can report it. Git must continue to the expected tail and fori must refuse `cherry-pick --continue` with status 128, the exact diagnostic and unchanged raw state. Verify abort and skip independently on copies. Missing proof, changed files or mismatched strict fsck results remain failures. Git self-comparisons cannot use this class.

Scenarios are paired generators. Each `scenarios/*.py` module whose name does not start with `_` exports `cases`, a dictionary mapping unique scenario names to generator functions. Import helpers with `from . import seed, step`. Use `r.setup` for upstream fixture maintenance, yield `step(...)` for a compared command, and restore deliberate corruption before final fsck. `events` captures hook/filter input, environment, lock and decoded index; `state.py` documents normalizations. Reftables are compared by update range and decoded ref/log records including tombstones. Filename salts, blocking and compression are not significant; stack topology and extra tables are. Malformed tables fall back to raw bytes. The unreadable fixture keeps an open descriptor for byte comparison after permission changes. The broken object fixture falls back to raw object storage.

`together.py` checks both alternating schedules against upstream, then concurrent disjoint adds against a serial replay of successes. It also pauses status in a clean filter, stages `b` with upstream and verifies the refresh does not lose the concurrent add. Raise `--writers` and `--steps` in CI. `faults.py` uses timed process-group kills on macOS and Linux. Linux also needs `strace` with syscall injection and permission to trace children. It injects at traced mutation syscall entry for the main writer, not its descendants. Use `--command commit` or `--command index-pack` for commit or pack recovery. Stale locks in the disposable fixture are reported and removed before upstream recovery. Both scripts take `--kind` for one repository kind.

## Verify a saved branch check

From this directory at the tested revision, use an original `fori-ci/check` run's numeric directory containing the full `jobs.json`, `artifacts.json` and the named ZIP from the same run. Supply the full tested commit ID independently. For example:

```sh
python3 -B check_results.py "$run" self sha1-files --head "$head"
python3 -B check_results.py "$run" ubuntu-24.04-arm sha1-files --head "$head"
python3 -B check_results.py "$run" ubuntu-24.04 --head "$head"
python3 -B check_results.py "$run" macos-26 --head "$head"
```

For the direct `fori` workflow on `main`, add `--main`. This requires the direct job names, `main` on every job and the matching artifact, and the same run, first attempt and full commit checks. A branch-check job cannot substitute for a direct job or vice versa. `main` does not run the independent Git control. Both modes review the damage report even if a stopped writer or another overlap check failed. Neither a clean damage report nor a clean writer log overrides a failed job.

For a Linux overlap job after the helper split, add `--require-helper-times`. The two durations come from consecutive groups of helper checks in the same successful job. Both intervals must be positive, ordered, non-overlapping and inside the job. The reader reports each against its own 600-second limit only after checking the archive. Do not infer a budget from a missing step, an earlier combined job, or the no-op steps on macOS.

For an [incomplete join](../../ci/README.md#diagnose-incomplete-comparison-joins), keep every original part ZIP. `check_results.py` reports each available part and any failed scenarios independently. Even clean partial reports cannot establish a successful comparison.

For [native macOS](../../ci/README.md#join-native-macos-comparisons), keep all three `compat-macos-26-KIND-part-N.zip` archives and `compat-macos-26-KIND.zip`. The reader requires client restoration on each Mac job and checks the joined rows against the three sources in order.

For [split Git controls](../../ci/README.md#join-git-self-comparisons), save the two `upstream-self-KIND-part-N.zip` archives alongside `upstream-self-KIND.zip`. Each part needs its own completed Git-only job and upload. The joined rows must match both parts in order. `--against-self` checks the Git and native joins separately, not just the matching totals.

For [split Linux ARM comparisons](../../ci/README.md#join-native-linux-arm-comparisons), also save both `compat-ubuntu-24.04-arm-KIND-part-1.zip` and `compat-ubuntu-24.04-arm-KIND-part-2.zip`. The reader checks both assignments and requires the complete report to match the two archives in order. Both primary ARM jobs must restore the clients before checking the writers. Only the separate SHA-256 reftable sample alongside the corresponding x64 job builds clients locally. Neither part is a complete comparison. Use `--part 1` or `--part 2` with `run.py` or `results.py` only for a single unfiltered timed part.

The first two commands check `upstream-self-sha1-files.zip` and `compat-ubuntu-24.04-arm-sha1-files.zip`. Replace the format with `all` to check all four formats from one pair of metadata snapshots. Without a format the last two check `overlap-ubuntu-24.04.zip` and `overlap-macos-26.zip`. The matrix assignment selects the expected log set. The platform name is not evidence of the CPU model or case folding.

After the stopped branch test separates early table replacement from second-link failure, add `--require-table-replacement` to `check_results.py` for an overlap job or to `overlap_results.py` for its ZIP. The third line of `names-stopped.txt` must confirm the early refusal, the manifest check and two actual second-link errors: one with a peer replacement and one with clean rollback. An early refusal cannot demonstrate rollback. Without this flag the reader can still review the older seven-line log, but does not report the new control.

For a claim about folded names, add `--require-folded` to the overlap command. The same option works with `overlap_results.py` for a directory or ZIP, without verifying the job. Require all three logs from one job:

- `names-stopped.txt`: `files folding protected` for SHA-1 and SHA-256. The reftable controls must still treat the names as distinct.
- `switch-stopped.txt`: both interrupted directions and the competing destination preserved the original.
- `checkout-publication.txt`: recovery and retry passed in both directions.

Without this option the reader accepts complete distinct-name controls and reports the skipped cases. Do not count those as passes on a folding volume.

The reader verifies each assigned job, archive size and digest and reads the same open file. It rejects reruns because the artifact manifest identifies the run but not the attempt. It prints the job and artifact IDs with the **job** conclusion before reviewing the contents. A successful job can still have an incomplete archive.

A failed comparison or overlap verification can supply diagnostics only if setup and upload succeeded in order. A failed job always fails review, even with a clean archive. For a failed comparison, the reader lists the affected scenarios and steps with up to 512 characters of escaped detail. For an interrupted reference schedule, count the validated prefix, not the number of log lines: a traceback can replace several rows.

`all` continues after a missing, corrupt or failed panel and returns an error listing the affected formats. With `--against-self` it reviews all eight assignments independently. Only two successful reviews for the same format can establish a paired result. This does not cover overlap jobs or the whole workflow.

For comparisons the reader checks the full registry, worker intervals and the five `patches.am-hg-dates` errors followed by the final `show` and both strict fscks. Add `--require-gnu-hg` only for a native GNU Linux comparison that should emit `error: invalid Date line` on both sides at every step. It also requires two exit statuses of 128 and unchanged raw candidate state per refusal. Missing observations cannot establish that result. This optional diagnostic check does not change ordinary wording classification or the paired repository checks. Do not apply it to macOS or Git self-comparisons.

For reports with `reader_exits`, add `--require-reader-exits` to check 27 paired commands across six configured browser scenarios. These include a missing path, a non-executable file, a broken interpreter, a later executable in the search path and a reader returning 17. `web--browse` and `help --web` must agree for each lookup. Some shells reject a non-executable file at lookup (1); others find it and fail to run it (126). Both clients must report the same exit at each step. With `--against-self`, both reports must also agree on the whole sequence. Do not infer these exits from an old summary that only reported equality.

For a Linux native comparison, `--against-self` also verifies the same run's independent Git self-comparison for that format. Keep both ZIPs in the numbered run directory. Each must match a different successful job and upload in the same two metadata snapshots. Use the tested registry. For example:

```sh
python3 -B check_results.py "$run" ubuntu-24.04-arm all --head "$head" \
    --against-self --require-diff-usage --require-gnu-hg
```

This checks command counts by scenario, not total commands or report order. The Linux SHA-1 files job runs 500 `names.config-edits` seeds (4,000 steps); the Git control and other formats run one seed (8 steps). Both native-job `fsck` exits must match the control. A damaged-repository fixture may intentionally return nonzero in both jobs.

The reader reports unsupported operations separately. It rejects new or displaced refusals relative to Linux checks 31 and 32: `nested.partial-mapping` and `official-ci.fetch-helper` stopped at step 1 of 1, and only reftable stopped at step 5 of 11 in `update-ref.linked`. A formerly unsupported operation that now matches Git must complete the full control schedule. The two `unverified-progress` cases still need their own evidence and do not count as equality.

With both strict diagnostic flags, the reader also checks the Git control's five Hg errors and exit pairs, and compares all 58 usage digests across jobs. This catches a same-length change shared by both clients in only one job. Only the native candidate must supply the unchanged-state proof. Do not pair a macOS comparison with the Linux Git control.

On revisions that record `group_push_exits`, add `--require-group-push` for the 15 remote group lease cases and 14 signing cases. Require 12 paired exits of 0 and 17 paired exits of 1 at their assigned cases, including both jobs when using `--against-self`. Exit 1 in `push.group-includes-mixed` still requires the unrelated creation on both receivers. The command comparison checks their actual inputs and tips.

On revisions that save `destination_exits`, use `--require-push-destinations` for 48 paired commands per format. With `--against-self` require the same exits in both assigned archives. Check all four families:

- `push.atomic-last-*`: 16 fatal exits (128), six final hook vetoes (1) and one `--no-atomic` reset (0). A veto at the first URL does not prevent the last receiver from reporting a fatal capability error.
- `push.atomic-urls-*`: six fatal exits at the first or middle URL. Check that no later receiver publishes.
- `push.tracking-hook-*` and `send-pack.tracking-hook-*`: both stale leases exit 1. The other 17 exit 0. A dry run and an untracked publication can both succeed without updating a tracking ref; the scenario state checks distinguish them.

On revisions that save `atomic_push_exits`, use `--require-atomic-push` for `push.atomic-skip-*` and `push.atomic-demand-*`. Require both clients to exit 128 in each of eight signing cases with `--no-verify`, twelve recursive previews and four live pushes with an already published child. Equal exits alone would also accept two successes. With `--against-self` the rule applies to both archives.

On revisions that save `includes_exits`, add `--require-includes-exits` to check every step of the `push.includes-*` cases. The 50 original cases require 32 paired successes and 24 paired rejections across 56 commands. Where the tested registry includes discovery, also require all 16 discovery cases (14 successes and two rejections), even if the archive omits the entire group. The missing branch case must reject three attempts before accepting the explicit expectation. Deletion, policy and time window each require a rejection followed by success. With `--against-self`, require these sequences in both assigned archives.

Use `--require-lease-exits` on revisions that record `lease_exits`. Check one command per `push.lease-series-*` and `push.lease-source-*` case in each requested archive, including both sides of `--against-self`. Eight destination cases require paired exits of 1. The other ten and all fourteen source cases require paired exits of 0. The separate `push-leases.txt` probes test native protection against later changes, not paired exit parity.

On revisions that record `flush_exits`, add `--require-flush-exits` to check the 13 single-command scenarios selected by `^(push|send-pack)\.flush-`. Require eleven paired exits of 1, exit 0 for `push.flush-only` (unused parent) and exit 17 for `send-pack.flush-exit`. With `--against-self`, require the same evidence in the separate Git control. The [receiver logs](#check-receiver-shutdown) test pipe ownership and real updates independently.

Add `--require-child-push` to verify the 18 recursive signing and 23 capability scenarios on revisions that record `child_push_exits`. With `--against-self`, both jobs must supply the receipts. Each scenario must complete one command with matching state and two clean fscks. The paired exit codes must match Git's expected outcome for that case:

- Six signing scenarios succeed: fallback, reset, dry run, already covered, only dry run and only fallback.
- Four parent vetoes exit 1: signing, missing signing support, missing push options and both capabilities missing.
- The other 31 scenarios exit 128, including child vetoes and dry runs with a missing capability.

The live scenarios check hook input and order, signing attempts, receiver and tracking refs. The saved exit codes distinguish the refusal paths without treating wording differences as failures. Older archives cannot establish these codes. The separate Linux overlap checks below exercise changes **after** preview.

Add `--require-diff-usage` to a self or native comparison from a revision with all five scenarios and `diff_usage` observations. It can be combined with `--require-gnu-hg` on Linux native jobs. The strict check requires exact comparison results and two clean fscks per scenario. It checks both statuses at every step. At each exit 129 it requires empty stdout, the expected stderr byte count and matching SHA-256 digests of the complete raw diagnostics before path normalization. In particular, matching only the first 231 bytes of a 1,755-byte `diff-tree` usage message is not sufficient. A short option diagnostic is not a truncated usage message.

| Scenario | Paired commands | Exit 129 | Exit 128 | Exit 0 |
| --- | ---: | ---: | ---: | ---: |
| `patches.stream-render-errors` | 12 | 12 | 0 | 0 |
| `patches.stream-binary` | 7 | 1 | 0 | 6 |
| `patches.pair-arguments` | 12 | 10 | 1 | 1 |
| `patches.plumbing-usage` | 26 | 23 | 0 | 3 |
| `patches.plumbing-revisions` | 25 | 12 | 4 | 9 |

These observations do not change the ordinary wording classification. Older archives cannot establish the strict result. When updating the pinned Git version, check the command order and byte counts against Git itself before changing the schedule.

## Inspect recursive update tables

For `submodule.recursive-names` on reftable, `results.py` shows the parent module's stack in `tables.list` order before and after the first command. The corresponding `run.json` row contains `parent_tables.before` and `parent_tables.after`, each with `upstream` and `candidate` arrays. Each table has its update range, physical bytes, geometric weight, references `[update, name, type]` and logs `[update, name, message]` in record order. A null message marks a deletion. Clone messages use `<ROOT>`; sizes come from the original bytes, not the normalized message.

Compare the starting stacks first. Equal-length clone URLs can compress differently. Git excludes the footer and all but one header byte from each weight. For two tables with the default factor, the older weight must be **less than** twice the newer weight to trigger compaction. A combined final table does not reveal the size of an intermediate write. Different sizes alone are not a failure; differing ranges or records still are. Use the original revision's reader for reports without these diagnostics.

## Compare writer I/O failures

For runs that emit `site targets`, use `python3 -B io_delta.py BEFORE AFTER --require-targets` at the later revision. The flag rejects a missing target inventory in AFTER, including a log with every target line removed. Without the flag, logs containing target lines are still checked, but older logs without them remain readable.

For `trailers-in-place`, require 26 trials: two persistent writes and two errors at each of 12 targets. Each pass needs the interrupted prefix (`empty` through the first rename, `first` afterwards) and a separate successful retry. The persistent trials also need status 128 then 0 at the same HEAD. A deleted native draft is valid only as the final cleanup close after input close 5 or 7, never as a baseline or fault target.

Each target list records the uninterrupted operation, ordinal and destination before replay. Expect a persistent full disk at each write, then one ENOSPC and one EIO per target in trace order. The reader checks leaf-specific ordinals, operation counts, fault receipts and totals. A missing or shifted positive site from BEFORE is a `lost receipt` if the writer still has a baseline, otherwise a `lost baseline`. Both require review. A new plan may legitimately move a site; do not infer damage or repair from the count alone.

Save each `fori-ci/mixed-io-*` run's `writer-errors-*.zip` artifacts in a separate directory. Verify the revision, digests and expected archive inventory first. From this directory run `python3 -B io_delta.py BEFORE AFTER`. A nonzero exit reports later failures, unresolved earlier failures or malformed evidence. By default, a zero exit covers only the supplied writer logs. Two runs missing the same shard can agree. The tool does not verify the volume trials, durability matrix or workflow status.

For a complete platform at the AFTER revision, run:

```sh
python3 -B io_delta.py BEFORE AFTER --require-plan ubuntu-24.04-arm --details
```

`--require-plan` checks the numbered shards, formats, successful writer baselines and target lists against `mixed_jobs.io_jobs` for that platform in AFTER. A writer in the wrong shard cannot prove a repair. Other platforms present in the directories are still compared. Check BEFORE separately at its own revision: assignments and writer lists can change. Use `macos-26` for the numbered Mac archives, not the paired job numbers.

`--details` prints one JSON object per site alongside the summaries. The `key` contains the platform, format, writer, fault mode and printed site tuple. `before` and `after` are null when the corresponding receipt is absent. A `new receipt` is a positive result without an earlier observation at that key, not a repair. A `still passed` site matched both times. For example, when several config updates become one, review the new lock writes, closes and renames alongside every missing old site. The additional rows do not change the exit status.

The per-platform pending-compaction count is a subset of AFTER's ordinary retry differences, not a deduction from the failures. `pending_retry: true` requires the published-image and maintenance receipts for the same trial, or an explicit pending filter pair. A completed-list guard failure is separate. False can also mean the producer did not report the first image. Even if maintenance on a copy restores the expected stack, compare the actual command retries from equivalent interrupted images.

For newer logs, `verified_git_retry` gives the Git fault tuple only when `late counterpart` and `verified late Git retry` agree and the matching ordinary site passed. The reader checks the writer, native site, errno, persistence and verified count. A later failure of the ordinary trial still counts as a failure. Neither a missing marker set in an older log nor a zero matched count proves that every expected fault was compared. Verify coverage against the tested producer's selection.

A baseline describes one writer in one format. A site also identifies the platform, fault mode, operation, ordinal, exact path and errno. Full-disk writes stay separate from one-shot ENOSPC. A changed ordinal or path may describe the same purpose, but is not evidence that the old trial passed. `now passed` requires a positive receipt after the live trial and its recovery checks. It means the trial met its policy, not necessarily that the interrupted command or retry returned zero.

Earlier logs recorded failures without individual passes. `not reported` means the later baseline ran but the old failure disappeared without a matching positive receipt. `newly reported` does not prove the earlier trial passed. Missing baselines, failed setup and dedicated multi-fault probes need separate review. The comparison retains those failures without assigning them to an ordinary single-fault site. A truncated log is reported as invalid and contributes no sites, even if its sibling format completed.

### Verify private-volume recovery

From the tested checkout, run `python3 -B volume_results.py RUN_ID --head FULL_SHA` on a numbered cache directory containing `jobs.json`, `artifacts.json` and `writer-errors-ubuntu-24.04-volume.zip`. Check the original attempt, Linux x64 setup, all four trial steps and publication. A complete log cannot prove that unmount succeeded. Passing the ZIP alone checks its contents but not the job, revision or digest.

For successful retries of `reset-keep`, `reset-merge` and `smudge`, check the complete checkout, not just the new tip. Both resets must save the previous tip in `ORIG_HEAD` and append one entry each to the branch and HEAD logs. The filtered checkout switches HEAD, appends only its log and reports the edit to `two`. Require the original local file and unrelated files to keep their identities, and the private new file to match its filter. The index must preserve both old entries, stage `three` without extra flags and describe the published tree. These are live checks; prior archives cannot prove them.

Separately, run `python3 -B -m unittest test_volume_transition` with both clients configured. A pre-existing empty, untracked `three` must block both reset modes and filtered checkout without losing that file or the edit to `two`. Check success on fresh unobstructed checkouts, never by removing a file from a failed trial. This control does not simulate a full filesystem or count as a kernel retry.

Require a `kernel retry` receipt for each actual client, candidate first, immediately before `PASS kernel ENOSPC <writer> retry 0 {}`. The first invocation must fail and the same command must succeed after releasing the filler. Expect 13 candidate recoveries and five Git controls (both resets, dirty sparse checkout, smudge and module absorption). The eight native recovery cases are not Git comparisons. Matching refusals do not count. Older summaries with empty counters cannot identify individual client retries; inspect those with the reader at the tested revision.

The sole exception to the Git success requirement is `Git retry refused`. It replaces the Git success and group PASS lines only when the candidate recovered from 128 to 0 with the expected final state. Require Git 128 then 128 for `reset-keep` or `reset-merge`, or 128 then 1 for `smudge`. The live check must verify released space, the exact refusal and preservation of the empty untracked target, local edit, HEAD and index. Count these separately, never as equality or successful Git retries. Raw statuses alone are insufficient. Older archives cannot acquire these receipts retroactively.

Review the ordered blob interruptions for add, commit and stash separately. Worker counts determine link offsets. The volume cases check failure and surviving edits, not a successful retry. An interposed full write is not a kernel ENOSPC trial. A writer can refuse while the collector succeeds.

## Compare clone tracking updates

After checking archive digests and shard assignments, run `python3 -B clone_results.py BEFORE AFTER ubuntu-24.04-arm` here on the separate `mixed-io` directories from before and after batching. Repeat on a Mac only with both Mac inventories. Require `8/8 clone config selections verified`: both writers in all four formats. The reader lists lost and new config keys, including ordinals that shift outside the batch. A shared key is not proof that the edits were the same. Changes to the config operation sequence outside tracking need separate investigation.

Between publication of `refs/heads/main` and checkout, require the writable config probe, lock write, lock close and config rename, twice before batching and once after. For the recursive clone check the child separately, before relocation writes its own config lock. Each batch has nine fault trials: ENOSPC and EIO at all four sites, plus persistent ENOSPC at the write. New logs need both `verified clone tracking` and ordinary `verified site` evidence. A failed update must leave no destination or private stage. Retry must publish the exact upstream settings, not just a checkout at the correct commit.

## Compare late reftable retries

For native `--io-errors --effects` trials, check `late retry counts` separately from `verified site`. The selected commands are `gc-full`, `commit-amend`, `import-checkpoint`, `merge-pending`, `merge-driver`, `pull`, `revert` and `push`. Count only trials with a `verified late Git retry` and an ordinary pass for the same fault. The extra checks apply to late sites, not to every failure or to a push that needs no compaction.

`late counterpart` identifies both real injections, with the same errno and persistence. Match the installed range and the operation within that transaction. Multiple native list writes can correspond to one Git write, and a table link can correspond to a rename. For GC, also match the output being written after expiry. A missing counterpart is a failure, not evidence from a nearby write.

Compare first and retry statuses, references, ordered reflogs and complete table records. Require strict fsck and successful `pack-refs --auto` on separate copies of the interrupted repositories. Compare each copy before and after maintenance: only the table stack may change. Check the raw index too, since two stale stat entries can look identical after normalization. For a fast-forward `pull`, compare both clients' complete interrupted and retried snapshots against the uninterrupted checkout, including `FETCH_HEAD` and the source repository. Only the verified table changes and the retry's `ORIG_HEAD` update are expected. Only a matching Git retry that itself differs from clean Git can replace the uninterrupted reference and table expectations. Every unrelated native field still uses its clean baseline. These disposable retries do not recommend repeating a published command.

For `gc-full`, also compare the non-table outputs of both clients after the fault, after isolated maintenance and after retry. The object set alone cannot distinguish loose storage, a published pack and a leftover draft. The fixture has at most one installed pack; verify its index and reverse index, component modes, membership and exact advertisement before comparing different pack encodings. Preserve unrelated files and incomplete outputs in the comparison. Maintenance must leave them untouched, and the retry must match the uninterrupted outputs. A verified expiry prefix alone says nothing about this comparison.

Distinguish equivalent outputs from identical recovery inputs. For the small `gc-full` fixture, the ordinary maintenance and same-state Git retry copies and the supplemental next-GC copies must start with the exact names, modes and bytes of the interrupted checkout, including compressed loose objects, packs, drafts and the original table names with their random suffixes. Require separate inodes, single-link files and no symlinks. Recheck the source identities and bytes before and after the command. In the ordinary maintenance copy only the manifest and table members may move; the existing layer checks still apply. A different encoding can be a valid result of a separate repack, never a side effect of `pack-refs --auto`.

For a failed pending merge, verify the published `AUTO_MERGE` tree, original index, absent merge markers and untracked `three` before retry. Both clients must refuse the retry with status 2, name `three` as the obstruction and preserve its inode and the entire interrupted image. Count this as `paired merge refusal`, not a successful merge. For a driver rollback require the original native index bytes; only the restored `two` entry may have stale ctime correspondence. A different checkout or retry remains a failure.

For `commit-staged`, the update appends table 9 without compaction. Match the final absent `AUTO_MERGE` guard to Git's close after discarding the draft for update 10. Require each client's exact close sequence ending at the hit, the native cleanup warning naming the failed lock and errno, both first statuses zero and both disposable retries refusing with status 1 and a clean worktree. Both images must match the uninterrupted commit, including its tables and ordered logs. Expect two `verified late Git retry` pairs and `paired cleanup refusal` twice. This is not advice to repeat a published commit.

For native staged and amended commits, require the index refresh followed by write 2 and close 2 on `COMMIT_EDITMSG.lock` and rename 2 to `COMMIT_EDITMSG`. A fault at any of those three message sites must preserve the previous draft and report the failed operation before any ref update. `trace_gates.py` also checks peer changes during pre-commit and at draft close, including hard links, a competing message and a disputed lock.

For both staged guards, require the original manifest bytes followed by one new member name for update 9. The index may be published. Native commits install a new message even when the bytes match; require the exact device and inode recorded from the private lock at close, with unchanged mode and content. Require a separate close receipt and exact publication sequence on the refused native retry. All other files and older members must keep their identities. Git retains the message inode. Check `pack-refs --auto` on a private copy: neither the copy nor the original should change because no compaction is due. A matching normalized image alone can hide a replacement with identical bytes.

The preceding native list close checks whether compaction is needed. Git takes no corresponding lock here. Require status 128, the published HEAD warning with both object IDs, the recovery hint and the same unchanged state after maintenance on a copy and a refused disposable retry. Count these two cases as `unmatched idle guard`, not as Git pairs.

An amend or pull can finish before closing the final absent `AUTO_MERGE` guard. Identify that close from the complete reftable trace after the last manifest install. Require the specific native close warning, both statuses zero, complete clean first images and matching retry images. Count `paired cleanup warning` separately from required compaction errors; an earlier lock close is not this guard.

For mixed runs that include the separate GC recovery controls, add `--require-gc-recovery` to `--require-plan PLATFORM`. In each reftable format, match 36 one-shot faults where the native command stops earlier than Git and six private pin faults with no Git counterpart. The reader checks the two printed sites, errno and persistence against the expected mapping and the native writer targets. The summary must follow the individual receipts before the ordinary baselines. Neither class is a matching Git retry. Keep the ordinary failure counts and inspect both interrupted states independently. The standalone upkeep step cannot substitute for this evidence.

For runs with `driver_recovery.py`, add `--require-driver-recovery` to `--require-plan PLATFORM`. In each reftable log assigned `merge-driver`, require the three `Driver recovery preserved output` records and their count before the ordinary baselines. Native persistent writes 17, 18 and 19 pair with Git writes 16, 19 and 19 respectively. The last two interrupt the same Git list write. These controls test recovery with the driver's output present. They do not turn an ordinary retry difference into a pass or count as verified late Git retries. Do not require them from earlier runs.

## Check GC expiry before retry

In the Git reftable control, verify the pack, index and reverse index against Git's own uninterrupted run. Each has a body write followed by a separate checksum write on the same temporary path. Check the lengths of both writes, the checksum and the full sizes at sync and close. In the filtered trace, verify the selected operation through the actual failure. The first body writes (17, 19 and 21) are the comparison sites, not their checksum writes. Check the interrupted bytes and the retry inventory separately. Matching a site never makes different outputs equal.

The native reftable fixture collapses four pack drafts to the same `tmp` site. Before accepting a fault there, check the raw trace. `OV_IO_GC_DRAFTS` records attempted write lengths, even for failed calls, and file sizes at sync and close. The clean pack, reverse index and index must have distinct lengths, in that order at writes 24–26, syncs 1–3 and closes 20–22. The private pin uses writes 27–28 (message and newline) and close 23. Check the original draft names across operations in the clean trace and the selected operation through the actual hit in each filtered trace. These lengths distinguish the fixture's operations, not file contents; the publication, pin and retry checks remain mandatory. No file data is logged.

For a failed native close 20 or 21, also require the remaining drafts to close in order after unlink. `OV_IO_GC_DRAFTS=close` tracks the three original writable descriptors, device and inode, name and size. Only after the injected close fails may the tracer emit `close:unlinked` with the original name. It requires zero links and the exact descriptor path (on Linux, the original name plus the procfs ` (deleted)` suffix). A literal suffixed name, an unverified cleanup or a missing tail is not evidence.

Run `python3 -B gc_results.py RUN_ID PLATFORM --head FULL_SHA` from the tested revision with `jobs.json`, `artifacts.json` and the two assigned writer ZIPs in the numbered run directory. The reader verifies the original attempt, workflow, revision, shard ownership, client restore, trial and publication order, size and SHA-256 before reading each log from the same open file. A failed trial with a successful upload can still show where recovery stopped. A missing or damaged archive does not establish the other hash's result. Without `--head`, verify the job and archive provenance separately.

The reader checks the 26 storage operations after expiry against the expected schedule, not just the trace printed by the same run. Require `prefix=True passed` on each of the four ENOSPC and EIO results for closes 20 and 21 per hash. A verified prefix by itself does not prove recovery. The pack, keep, reverse index and index links must publish in that order and name the same pack, with a 40- or 64-digit ID as appropriate. The server files and commit graph follow the pack.

The reader checks the first expiry image at each of the 189 ordinary sites per reftable hash, including pack counts before and after a persistent full disk. It also checks each successful late retry against its expected Git target. Native graph write 31 must pair with Git write 27, not 23. If publication evidence is missing or out of order, the reader reports the number of affected sites and lists the first four with their verdicts. Late counts cover only writes: a missing close receipt is a separate gap. The command exits nonzero for incomplete evidence, ordinary failures or classified differences.

A classification is **not a pass**. Check all four groups separately for each reftable hash. Each row needs the exact expiry image and clean fsck. For persistent writes 8–28, require zero packs and indexes before recovery and one of each after it.

| Receipt | Writes | Trials | Initial and retry exits (native/Git) |
| --- | --- | ---: | --- |
| `GC stopped earlier` | One-shot EIO and ENOSPC at 8–23, 29 and 30 | 36 | `128/0`, then `0/0` |
| `GC stopped before repack` | Persistent ENOSPC at 8–23 | 16 | `128/128`, then `0/0` |
| `GC draft retired` | All three modes at 24–26, paired with Git 17, 21 and 19 respectively | 9 | `128/128`, then `0/0` |
| `GC no Git counterpart, failed before publication` | All three modes at 27–28, no Git target | 6 | Native `128`, then `0` |

For this schedule the GC writer has 122 passes in 189 trials, including five verified late retries. The other 67 are classified in both the late counts and the writer summary. The 36 earlier stops and six private recovery controls must still appear separately. Older logs may classify only the first 36 and report 31 failures. Never infer a classification from a failure message.

`io_delta.py --require-plan PLATFORM --require-gc-recovery` reports missing or misplaced controls separately. Require the server write control, the 36 earlier stops in native trace order, the six private trials and the final counts per hash. Use the reader from the tested revision for older logs.

The reader checks the recorded Git target even when the comparison failed. Each successful write trial needs a retry-state check, and successful pairs also need the verified Git retry. Of the 72 late write trials, six private writes have no Git counterpart. Report these separately from comparisons that ran and disagreed. Neither counts as a matched retry.

Run `python3 -B faults.py --upstream "$FORI_GIT" --fori "$FORI" --kind sha1-reftable --io-errors --effects gc-full` here and repeat with `sha256-reftable`. In native runs, `verified GC expiry prefix` checks the first attempt, not recovery. The current fixture has 189 trials per hash: 13 startup, two pack-refs, 60 append, two idle guard, 52 compaction and 60 object maintenance. Each must still pass its ordinary retry checks.

For all 189 native trials, require status 128, empty stdout and the exact error for the failed operation. For close, sync, link and rename, match the traced path. For writes, check the entire write sequence through the hit. A table write reports the planned member range, not the temporary path. Check pack component lengths even when the fault comes later, in a server file or the graph. Reject every write after the failed native write, including a repeated flush of the same private pack body at write 24.

Check the log named in the diagnostic. A failed expiry append names the next log if earlier edits were published; a compaction failure names the edit already published. Compare the interrupted files again immediately before the disposable retry. `gc --quiet` must then exit zero without output and preserve the original worktree, index and configuration generations. If zero, one, two or three expiry edits were published, expect `[1-4,5-7]`, `[1-5,6-8]`, `[1-6,7-9]` or `[1-10]` respectively. Check the records as well as the ranges and compare all non-table fields to the clean run. A matching pack alone does not prove recovery.

For each cut, compare native storage to the same native fixture, not to the independently encoded Git pack. Before the index link, the original loose objects must retain their contents and generations. A failed pack link leaves no pack; failed keep and reverse-index links leave only the pack; a failed index link leaves the pack and reverse index. No temporary keep may remain. Check the exact bytes and modes even when no index makes those files visible to object readers. After the index link the fixture has one complete pack and no loose copies. Require only the server refs, pack listing and commit graph whose renames preceded the fault. A successful retry must restore all three outputs and the complete pack, including for non-write faults.

For the persistent expiry pairs, trace the Git attempt through its final pack write. Check the intervening update number, if any, and the pack body length against Git's own clean pack. Match the raw draft name to the error, require the empty private file and verify its generation after retry. These observations explain first-state differences; they do not count as successful comparisons.

An installed table does not change the active stack until the list rename succeeds. Starting at `[1-4]`, the three expiries append 5, 6 and 7; automatic compaction replaces the suffix first with `[5-6]`, then with `[5-7]`. Even at the same final update number, the split and compacted images differ in their records. Check the expected layers, tombstones, marker bytes, original table and manifest generations before a retry can hide a misplaced publication. A matching retry by Git from the same interrupted state does not prove this first image was correct.

The Git baseline must trace two `info/refs` writes (23–24) and two `objects/info/packs` writes (25–26) before the graph (27–28). The opt-in server tracer covers formatted output (including fortified calls) and the buffered comparison against an existing file. `PASS Git server writes existing 4 forced 4` requires a real failed update at each row in both modes. Also exercise an empty previous file (comparison then formatted output) and an extra trailing newline (equal rows but stale length). Each trial starts from an isolated copy. Verify the failed file's original inode and bytes, the other file's independent publication or preservation, the exact error and the rest of the checkout. These controls are not GC retry receipts. A missing or doubled call invalidates the supplemental schedule; do not renumber the remaining writes.

Before the ordinary `gc-full` trials, the native reftable run prints separate `GC recovery` records. Expect `GC recovery counts stops 36 private 6` per hash. These are **not equality or ordinary pass receipts**. Supplemental success alone never changes an ordinary verdict.

For each GC classification, check refs, surviving logs, ordered layers and storage after the fault, after maintenance on a copy and after the quiet retry. The retry must recover all objects and outputs; its update numbers must follow that client's actual publication prefix. Require `planned = passed + failures + classified`. A missing check is a failure, not evidence for a class.

For `GC stopped before repack` (persistent ENOSPC at writes 8–23), Git reaches the pack writer but cannot publish any further expiry edits. For `GC draft retired` (writes 24–26), both commands reach the pack writer. Match pack, reverse index and index to Git body writes 17, 21 and 19 respectively, not to a checksum or merely the same ordinal. Both commands must fail with 128 and recover with 0. Require identical expiry records and visible logs at each stage. Only Git's exact private files may differ: a zero-length failed component and any earlier complete components, with the same bytes, modes and identities after retry.

`GC no Git counterpart, failed before publication` applies only to the two private protection writes 27 and 28. No pack component or temporary protection file may remain. Verify the completed expiry, byte-identical loose inputs and native 128 then 0. Check an independent Git replay from the interrupted image without inventing a Git fault. For all three classes require strict `fsck` and keep the one-shot EIO, one-shot ENOSPC and persistent ENOSPC trials distinct.

The 36 one-shot stops cover expiry writes 8–23 and server information writes 29–30 with EIO and ENOSPC. They map to 20 distinct Git injections because three native list writes share one Git counterpart. Before maintenance, require the Git diagnostic and the exact first image, including graph, pack membership and both advertisements except the specific output that failed. A later successful GC can regenerate missing files and cannot prove they were present after the fault.

Hold the original manifest open across each injection and each paired next GC. Require the old file to be unlinked with its bytes and mode intact. Check the interrupted checkout before inspection and again before maintenance. For each next GC, compare the private copy before and after reading its input, require silent success, and verify both the result and the interrupted source through the final inspection.

Only members entering or leaving the stack may change. Before packing, keep every non-table file and directory. After packing, check the three pack components by mode, checksum, verified index and object membership, not by cross-client compressed bytes. Git can repack a packed input; the native retry retains that pack. An unchanged advertisement must keep its generation, whereas the graph can be rebuilt. These live generation and diagnostic checks cannot be recovered from earlier summaries.

Check which reflog survived, not just the last update number. If the second append fails, `keep-tip` remains live and `main` expires at index 6. If the third fails, `main` remains live and `keep-tip` expired at 6. Both have the same `[1–4, 5–6]` ranges. The final compaction failure retains `[1–4, 5–6, 7]` until maintenance. Require the predicted records and modes separately for each first image, automatic compaction and next GC. Require status 128, the exact interrupted edit or output, and the predicted expiry prefix before any recovery. For each independently interrupted input, compare both clients' `pack-refs --auto` and next GC on separate copies. The six private trials cover writes 27–28 with both errors and persistent ENOSPC. An inode witness identifies the pack pin before index publication; there is no paired write. Check the unchanged source objects, empty pack directory, surviving peer lock and both recovery paths. Only disposable tests run another GC.

## Check full-disk merge-driver recovery

Run `python3 -B faults.py --upstream "$FORI_GIT" --fori "$FORI" --kind sha1-reftable --io-errors --effects merge-driver` here and repeat for `sha256-reftable`. Before the ordinary baselines, require three `Driver recovery preserved output` pairs and `Driver recovery counts preserved 3` per hash. These are **not equality receipts**. The ordinary trials must repeat the checks on their own interrupted repositories. A missing ordinary target is not a pass.

Only persistent ENOSPC on native reftable writes 17, 18 and 19 can produce `persistent ENOSPC merge-driver <site> Git <peer> status 128/128 retry 2/2 preserved output`. Pair the temporary table with Git write 16 and both list writes with Git write 19. Require both `before status 128` lines with matching HEAD and exactly the native `lost clean merge preimage` finding `changed` at that site, never `missing`. Verify the complete resolution separately; a changed file alone proves nothing. Neither retry succeeds. The original checkout differs, so compare retries on each input, not across the two inputs.

For this writer alone expect `I/O writers 1 planned 159 passed 156 failures 0 classified 3` and late counts of 24 verified and three classified. No classified site gets a `verified site` or `verified late Git retry` receipt. One-shot faults at the same paths remain ordinary comparisons. Historical failures without the new ordinary evidence stay failures.

The fixture starts clean. Each client must hit the paired final compaction write, exit 128 and preserve the original index, the input in `HEAD` and the resolution in `AUTO_MERGE`. Compare the writes through the hit with that client's clean trace, then check the subsequent failed writes separately. Require empty stdout and the complete interruption diagnostic for each client. The final attempted path alone cannot establish how the checkout was left. The native worktree must retain the complete driver output. Check both maintenance clients on separate copies, then compare both clients' refused retries from copies of **each** interrupted repository with its own original retry. Require the same files, refs, ordered logs and physical tables for the same input. This is not a test of pre-existing edits or advice to retry a real merge.

Compare the first interrupted checkout to the physical seed, not just to a successful merge. Predict the resolution blob and tree from the original index and the fixture's driver output. The manifest must append updates 10 and 11 to the original list. Keep the old table files and loose objects intact, even if a replacement has identical bytes. The index can be refreshed, but its bytes must match the original. During maintenance only the manifest and the members entering or leaving it may change. Check the stopped, compacted and retried files again after inspecting each result.

Use `OV_TABLE_PUBLICATIONS` to record successful reftable links and renames outside the checkout during merges. Match both member installations to the corresponding list renames. A clean run then compacts to 1–11. At Git write 19 the compacted member has already been renamed, but the list has not changed again. Require that transient rename and no leftover member. Match each surviving publication to its recorded device and inode, not just its bytes.

Both maintenance clients must replace the entire four-member stack with 1–11. A refused retry with an empty `two` appends 12 and compacts to 1–12; with the resolution still present it must publish nothing. Keep the old list and members open across each command to check their bytes, modes and expected link counts after retirement.

Before any retry, check each disposable copy against the interrupted checkout, including raw file contents, modes and distinct inodes. Verify the source again after each copied command. Hold the original index and `two` open across each merge and check their bytes and link counts afterward. The initial merge replaces `two`. On refusal, Git restores `two` from the saved state; the native command must keep its original inode. Both must publish a private replacement index. A matching final file alone cannot show whether the command overwrote an earlier version before replacing it.

Check the two index transitions separately. On another isolated copy, run Git's `stash create` to predict the objects saved by the merge strategy and the tree expected at `AUTO_MERGE`. A refusal must leave exactly that object inventory. The save control refreshes `one` against the copy and leaves the dirty entry and cache tree intact. Check the complete refusal diagnostic and empty stdout. Predict the refused merge's entire v2 index, including refreshed stat fields for `one`, cleared stat data for `two`, unchanged modes, object IDs and flags, zero padding, invalidated cache tree and checksum. Matching retries alone cannot detect a change common to both clients.

Within each refused retry, compare the identities and bytes of retained files, including existing loose objects. Verify each new loose object against the saved type, size and contents, not the compression chosen by another client. Only the input with an empty `two` needs a new `AUTO_MERGE` table. The index and `two` have separate content checks because restoration can replace them. Older receipts do not establish these physical checks.

## Check the reftable publication boundary

Run `python3 -B trace_gates.py` here with dynamic `FORI_GIT` and `FORI` clients. For each hash, require `PASS compaction boundary` from Git (26 late injections) and fori (23). Setting both clients to Git runs the oracle alone. The clients write and install tables differently, so check their own schedules, not matching syscall numbers.

An error moving the first manifest must preserve the initial stack. Holding an input lock lets the ref update succeed but prevents compaction. That gives an independent `[1-3,4]` image, including both reflogs, for every error during automatic compaction. Each such failure must exit 128 with that exact image; only `pack-refs --auto` may then restore the uninterrupted `[1-4]` image. The probes cover ENOSPC and EIO at each late operation plus persistent ENOSPC at each late write. They do not contribute to ordinary writer counts or excuse a failed command retry.

## Check saved filter recovery

Add `--require-filter-recovery` to `io_delta.py BEFORE AFTER --require-plan PLATFORM` for the new reftable schedule. Without the flag, historical failures remain readable. Any new classification still requires all 66 trials, even without the flag. Use the platform of the assigned archive, not the computer reading it.

Require 33 unchanged images before publication, each with a matching successful retry. For each of the other 33 trials, verify the rewritten tip and backup in order. The native command failed with 128, retry refused with 1, and the recovery check recorded 0 and clean fsck. These are **not passes**. They contribute to the writer summary, not the late retry counts.

| Native site | Git on Linux | Git on macOS | Trials |
| --- | --- | --- | ---: |
| List lock writes 9–12 | Write 17 | Write 13 | 12 |
| List lock closes 7 and 8 | Closes 23 and 25 | Closes 7 and 9 | 4 |
| First lock close for each member 6, 5 and 1–4 | Same member | Same member | 6 |
| List rename 2 | Rename 5 | Rename 5 | 2 |

For those 24 pairs, Git failed with 1 and retried with 0. Require both full-disk images for each client on the mapped persistent writes. Nine sites lack a Git counterpart: temporary write 8, temporary close 3 and link 3 of member 1–6 left compaction pending (seven trials); list lock close 10 found an already compact stack (two trials). Require only the native images for persistent write 8. A missing peer is not a successful Git retry.

## Review paired filter-branch publication

For the reftable `filter-branch` fixture, require the full 27-site schedule and the actual operation prefix through each injected hit. The first 13 sites prepare a rewrite and a backup for one manifest installation. Failure here must preserve the original files and generations, then succeed on a disposable retry. The next 13 sites compact only the rewrite prefix. The final list close guards an already compacted stack.

Derive the pending and compacted records from the original stack, including the rewrite actor, the previous logs, the relative update offsets and the backup at 7. Check the uninterrupted result against that prediction too. A failed table write reports the intended member (6, 7 or 1–6), not the temporary path; other errors must name the exact traced leaf. Only published errors may carry the compaction warning and recovery hint.

Record each successful link and rename outside the checkout. At each cut require exactly the publications before the failed call, even if cleanup removes a linked member. Match the live manifest and members by name, device and inode: the first list installs 6 and 7; the second replaces the rewrite prefix with 1–6 but keeps the same 7. A failed member-lock close must name a member that actually exists in that stack. Apply the same checks to the clean run and successful retry. A refused retry must publish nothing.

Keep the original manifest and its two or four members open across the command. Check their bytes and modes even after unlink. An append retires only the manifest; a completed rewrite retires it and both original members. Deferred compaction on a copy retires the list and the first three members, never the backup. A failed preparation, no-work maintenance or backup refusal must retain every input at its original path with exactly one link.

A successful retry after a preparation failure must report the three original commits in order and the rewritten topic, with no error output. Check the progress format but not the elapsed time. A row may reuse the preceding sample verbatim. Require private table files and preserve the native checkout's index and unrelated file identities. Git's clean-worktree check can refresh the index, so compare its reference records separately from this native generation check.

`verified filter pair before retry` identifies the rewritten topic and the original tip in its backup. Only the disposable fixture attempts the original command again. Require status 128 at the original fault, the exact backup refusal with status 1 on retry and unchanged files, including raw index, table names and identities. Never force a rewrite over the saved original.

After correcting the I/O error, verify both tips before using `pack-refs --auto` to finish pending compaction. Check both tips again and run `fsck --full --strict`. The harness runs this recovery after the refusal with each client on an independent copy. Check the source before copying and both generations before maintenance. Each command must succeed silently, produce layers `[1–6, 7]`, preserve the backup member and leave the source unchanged. Match the new compacted member to Git's rename or the native link, followed by the manifest rename. If compaction was already complete, require no publication and no change even to the manifest.

Count `filter-branch published with its backup` separately from ordinary passes. The 24 mapped cases require an independently injected Git failure with status 1, the rewritten topic at 6 and no backup. Its plain retry must report an unchanged topic, exit 0 and preserve that image. Match the actual clean trace as well as the platform ordinals: list writes 9–12 map to 13 on macOS or 17 on Linux, list closes 7 and 8 to 7 and 9 or 23 and 25 respectively. Member closes retain their leaf ordinal 1; list rename 2 maps to 5.

The `no Git counterpart` variant requires the same native evidence and no corresponding Git operation. Only draft write 8, draft close 3 and member link 3 (seven pending cases) and list close 10 (two already compacted cases) qualify. The full reftable panel has 66 trials: 33 ordinary passes before publication and 33 classifications after publication. Neither maintenance nor an unchanged refusal counts as a successful rewrite retry.

## Review loose filter-branch publication

For each files format, `faults.py --io-errors --effects filter-branch` needs 25 ordinary trials: five persistent writes and both errors at ten sites. Require topic log write 5 and close 3, backup link 1 and topic rename 1 in that order. The older backup rename and topic rename 2 do not prove this protocol. Each `verified site` needs `verified loose filter unchanged before retry normal` and `PASS retry state` for the same fault. A surviving backup, duplicated log, empty directory or successful retry over a different initial image fails the check.

With `FORI_GIT` and `FORI` set, run `python3 -B filter_files_controls.py` here for independent checks against Git's two reference updates. Per hash expect 8 normal, 14 always-log, 12 existing-log and 8 packed recoveries. These checks include persistent log writes and rollback closes; they do not contribute to ordinary totals. Setting both executables to Git checks the clean update oracle and damage controls only. Reftable publication has a different schedule and recovery contract.

## Check explicit hook inputs and job counts

Use `--filter '^hook\.(empty-input-|number-)'` for paired scenarios. Empty input filenames must not start configured or traditional commands. Missing and disabled hooks still skip the open, and a later reset or valid replacement wins.

Compare `--filter '^push\.transport-colour-'` for active slot errors, including group members, deletion and dry runs. Run `python3 -B tests/compat/hook_jobs.py --transport-colours --upstream "$FORI_GIT" --fori "$FORI" --kind sha1-files` and repeat with `sha256-reftable`. The 27 literal comparisons per format check exit status, receiver and hook markers, ordering and raw bytes in invalid values and displayed URLs.

Compare `--filter '^(ordinary\.advice-color-default-config$|(push|send-pack)\.colour-(config|rejected)-)'` for push color settings and declaration order. Run `python3 -B tests/compat/hook_jobs.py --colours --upstream "$FORI_GIT" --fori "$FORI" --kind sha1-files` and repeat with `sha256-reftable`. The 27 push comparisons per format require byte-identical diagnostics, clean machine output and the expected receiver and hook calls. An invalid earlier `color.push` must stop a deletion even if a later setting is valid. An inactive transport slot must not block a valid update.

Compare `--filter '^(hook|push|send-pack)\.advice-(config-|reset$)'` to check which commands validate advice settings, including superseded declarations, ignored keys and disabled hints. Run `python3 -B tests/compat/hook_jobs.py --advice --upstream "$FORI_GIT" --fori "$FORI" --kind sha1-files` and repeat with `sha256-reftable`. The 34 literal comparisons per format check hook and receiver markers, ref updates and hint colors. A separate `send-pack --stdin` check keeps the writer open until the invalid configuration is rejected.

Compare `--filter '^hook\.byte-list-'` for explicit custom event names containing non-UTF-8 bytes. Run `python3 -B tests/compat/hook_jobs.py --byte-events --upstream "$FORI_GIT" --fori "$FORI" --kind sha1-files` and repeat with `sha256-reftable`. The 20 literal comparisons check distinct event keys, registration order, scope, disabled labels, missing events, separators and absence of launches. Linux also checks executable and ignored files with byte names in the hook directory.

Compare `--filter '^hook\.(input|ignored)-path-'` for hook input failures and ignored executable advice. Run `python3 -B tests/compat/hook_jobs.py --paths --upstream "$FORI_GIT" --fori "$FORI" --kind sha1-files` and repeat with `sha256-reftable`. These 42 literal comparisons per format cover the filename and OS error on stderr, including missing non-UTF-8 names, reopening after an earlier hook changed the path, and hint prefixes on blank lines in a configured hooks directory.

Compare `--filter '^hook\.group-warning-'` for repeated and nested remote members, multiple URLs, vetoes and changing hook executability. Run `python3 -B tests/compat/hook_jobs.py --groups --upstream "$FORI_GIT" --fori "$FORI" --kind sha1-files` and repeat with `sha256-reftable`. The 22 literal comparisons per kind include the tracking job limit check. Ignored-hook advice must follow the actual lookup, not the earlier count of possible jobs.

Compare `--filter '^hook\.warning-'` to check warning order alongside actual tracking updates, transaction feeds, aborts, and hooks removed or replaced between phases. Use `python3 -B tests/compat/hook_jobs.py --warnings --upstream "$FORI_GIT" --fori "$FORI" --kind sha1-files` and repeat with `sha256-reftable`. The 39 comparisons per kind check the full output of push, push without verification, tracked send-pack and explicit hook runs, including duplicate declarations and non-UTF-8 configuration bytes.

Run `python3 -B tests/compat/hook_jobs.py --upstream "$FORI_GIT" --fori "$FORI" --kind sha1-files` from `crates/fori` and repeat with `--kind sha256-reftable`. This compares the complete stderr for malformed and overflowing global, event and command-line job counts. Expect 52 exact diagnostics per format, no command marker and clean fsck.

## Check direct push refusals

Use `--filter '^push\.demand-(dry|live)-'` to check on-demand child hooks before parent diagnostics. Check that a child veto suppresses the parent’s optional signing warning and that neither receiver gets update commands during a dry run.

Run `python3 -B tests/compat/push_dry.py --upstream "$FORI_GIT" --fori "$FORI" --kind sha1-files` and repeat with `--kind sha256-reftable`. This candidate-only check requires six exact multi-URL hook sequences per format, including a skipped parent hook, each veto and a successful pair. It checks each feed, the porcelain receipts and all receiver and tracking tips. Repeat with `--atomic-boundary` for real on-demand pushes. Neither the child nor the next URL may receive even a discovery request after an atomic refusal at the first parent. A fresh invocation after repair must deliver all three updates. Compare `push.atomic-demand-*` and `push.atomic-skip-*` against Git for dry-run child verdicts, covered children and signing diagnostics with verification disabled.

Use `--filter '^push\.check-(wire|last)-'` to exercise recursive check failures. The receiver records EOF without a flush on an uncovered child, even on a dry run. A parent veto instead sends `0000`. Check the path list, including both missing siblings, before any unsupported capability message. The last atomic URL must run its hook without losing the earlier URL’s receipt or reviving a failed preview.

Use `run.py --filter '^(push|send-pack)\.refused-'` with both Git and the candidate. The receiver records its input before running the normal protocol. Missing required capabilities must leave the input empty, not `0000`, even during a dry run or when a wrapper masks the receiver exit. A local hook veto still sends `0000`. A failed child closes the parent connection, while a parent veto skips the child. A fatal URL stops its remaining URLs, not independent members of a remote group.

Use `--filter '^(push|send-pack)\.flush-'` to check a receiver that exits 17 after just `0000`. Compare local and SSH status, output and tracking, including `-u`, dry runs, vetoes and the unused parent in child-only mode. Plumbing preserves the receiver code.

Use `--filter '^push\.includes-(blob|diag-)'` to compare object diagnostics for tracking leases. Check the original tag ID and peeled type, receiver order, reverse reflog order, and the absence of extra messages from group previews or final authorization. Some successful sends have diagnostics; check the actual receiver feed and tip as well as the exit status.

Compare `--filter '^push\.includes-discovery-'` for custom receivers with existing integration evidence, absent or stale leases, explicit expectations and force overrides. Run `python3 -B tests/compat/push_includes.py --discovery --upstream "$FORI_GIT" --fori "$FORI" --kind sha1-files` and repeat with `sha256-reftable`. Its 14 candidate-only checks per kind require rejection of newly granted integration evidence without an extra receiver launch, including remote groups and multiple push URLs.

Compare `--filter '^push\.includes-refresh-'` for valid reflog changes, explicit expectations, force overrides, veto and dry run. For late loss of integration evidence, run `python3 -B tests/compat/push_includes.py --upstream "$FORI_GIT" --fori "$FORI" --kind sha1-files` and repeat with `sha256-reftable`. These candidate-only checks require a flush without commands after revocation, including after SSH signing, and distinguish an already delivered child from a child that must not start.

Compare `--filter '^push\.lease-series-'` with Git and the candidate. Check earlier receipts, later stale rejections and surviving sibling commands, explicit expectations, forced updates and per-URL tracking. For the candidate-only preflight checks, run `python3 -B tests/compat/push_leases.py --upstream "$FORI_GIT" --fori "$FORI" --kind sha1-files` and repeat with `sha256-reftable`. All twelve trials must reject newly authorized sends without dropping valid commands or running extra receivers. A fresh invocation can use the changed tracking tip.

For custom receivers, compare `--filter '^push\.lease-source-'` on both clients. Repeat the candidate-only command above with `--sources` for twelve cases where the first receiver changes the later source selection. Verify that only the requested receivers run, that a missing wildcard source cannot authorize a prune deletion, and that non-atomic siblings and earlier receipts survive.

Compare `--filter '^push\.group-(includes|sign)-'` with Git and the candidate. Check each member’s hook feed, actual receive commands, peer refs and tracking refs, including a mixed batch where only the unrelated creation may proceed. Single-member groups must still honor explicit overrides.

Run `python3 -B tests/compat/push_signing.py --groups --upstream "$FORI_GIT" --fori "$FORI" --kind sha1-files` and repeat with `sha256-reftable`. The candidate must refuse a signing conflict at the second member before either member runs a hook or signer. On a fresh push both clients must produce two independently verified certificates with the expected options and commands.

Use `--filter '^push\.child-wire-'` to check a failed recursive selection before any child command is sent. The parent receiver must see EOF, including when a wrapper exits 42 or masks the failure. A veto still sends `0000`. Check the failing sibling’s path, both hook feeds and the unchanged peer tips. Creating a missing excluded name during the parent hook can allow the checked update; removing one must stop it.

Use `--filter '^(push|send-pack)\.atomic-'` with `receive.advertiseAtomic=false` fixtures to distinguish empty selections from current or rejected refs. Check that an incapable URL stops later publications without undoing earlier receipts. The `push.atomic-last-*` scenarios also check the last URL’s pre-push feed, veto and earlier tracking updates. In child-only mode, the parent must receive no commands and the child must receive the requested push option, not an atomic request inherited from the parent.

In recursive failures, the child receiver’s EOF diagnostic can arrive before or after the parent reports the failed submodule. Inspect the two raw stderr files from `--keep` alongside the recorded input, hook feeds, exit status and tips.

## Check late receiver exits

From `crates/fori`, run `python3 -B tests/compat/push_atomic.py --upstream "$FORI_GIT" --fori "$FORI" --kind sha1-files` and repeat with `--kind sha256-reftable`. This candidate-only guard changes the final receiver’s capabilities during the first hook. A veto, concurrent deletion or already-delivered update must not revive the failed preview. A fresh invocation can use the new capability. Repeat with `--intermediate` to append an SSH receiver. Its four result lines say `preserved intermediate atomic refusal` instead of the default `preserved original atomic refusal`. The SSH receiver must see no connection, even for discovery or after a veto. A fresh push after repair must reach it. The paired `push.atomic-first-*`, `push.atomic-boundary-*` and `push.atomic-uncovered-*` scenarios check hook feeds, existing receipts and coverage diagnostics at the first incapable URL.

Use `run.py --filter '^send-pack\.reset-'` to check receiver replacement across aliases and abbreviations, late errors, literal operands, push options and receiver exits. A cleared program must not run. A replacement must run once and preserve actual receipts even on late failure. `send_stdin.py` also checks both completion helpers against Git’s ordered tokens, excluding only positive stateless RPC and the two receiver resets for the candidate. A final reset must return 129 without waiting for stdin or launching a fallback.

Use `run.py --filter '^send-pack\.record-'` to check bytewise stdin, command-line precedence and receiver and tracking updates. Run `python3 -B tests/compat/send_stdin.py --upstream "$FORI_GIT" --fori "$FORI" --kind sha1-files` and repeat with `--kind sha256-reftable`. Run with Git itself first. The producer holds its pipe open until the client exits on a malformed record. The candidate must also reject binary records and read errors before starting a receiver.

Compare `--filter '^(push|send-pack)\.tracking-hook-'` for pushes with verification skipped, including untracked destinations, rejected leases, disabled or cleared registrations, and reference-transaction feeds. Run `python3 -B tests/compat/push_exit.py --tracking-config --upstream "$FORI_GIT" --fori "$FORI" --kind sha1-files` and repeat with `sha256-reftable`. The 17 candidate-only checks per kind require a flush without commands or local changes on bad hook configuration. After repair, a fresh invocation must publish exactly the requested updates.

Compare `--filter '^push\.(current-receipt|destination-error)-'` and run `python3 -B tests/compat/push_exit.py --current-receipts --upstream "$FORI_GIT" --fori "$FORI" --kind sha1-files` and repeat with `sha256-reftable`. These 28 literal checks cover default destination failures, unchanged tips and tracking vetoes. An accepted remote row can survive a local veto, but neither `Done` nor `Everything up-to-date` may announce completion after that veto. Check both the original remote tip and the local tracking refs, including the successful first update when a second one fails.

From `crates/fori`, run `python3 -B tests/compat/push_exit.py --upstream "$FORI_GIT" --fori "$FORI" --kind sha1-files` and repeat with `--kind sha256-reftable`. A wrapper exits 42 after a real receive-pack. Both clients must keep the accepted receipt and update tracking for a creation, advance, up-to-date branch or deletion. A separate candidate check changes the tracking ref before the wrapper exits. The local conflict must take precedence without losing the receipt, retrying the command or overwriting the competing edit.

The probe also filters a real receiver’s report after publication. For one pending ref with an unknown status token, `send-pack --helper-status` must return 255 and name the missing report without echoing the token. The other malformed cases must fail without exposing partial receipts. Each check compares the original receiver rows, resulting peer tips, unchanged tracking refs and invocation count.

## Verify recursive push certificates

From `crates/fori`, run `python3 -B tests/compat/push_signing.py --upstream "$FORI_GIT" --fori "$FORI" --kind sha1-files` with Git 2.98.0, the candidate binary and an OpenSSH `ssh-keygen` that supports signing. Repeat with `--kind sha256-reftable` to check the longer object IDs.

The probe uses disposable keys. Because signatures, timestamps and nonces vary, the receiver checks the signature and nonce instead of comparing certificate files byte for byte. Both clients must sign the exact parent command and push option in `check` and `on-demand` modes. When the child also requests signing, each receiver trusts only its own key. In `only` mode the child signs but the parent sends nothing.

Separate candidate checks change the child policy, signing program or receiver capability from the parent hook. The push must stop without invoking either child program. Moving the child tracking tip during parent signing must block the parent without undoing the child update or the tracking edit.

Run the same command again with `--capability-refusals` for twelve separate checks of unavailable signing and push-option support. A parent hook that adds the missing capability or moves tracking must not turn a rejected preview into a send. A fresh invocation can use the new capability. With sibling pushes, multiple parent or child URLs, or further recursion the refusal must precede both hooks.

## Audit saved push faults

Run `python3 -B push_results.py RUN_DIRECTORY ubuntu-24.04-arm` from this directory after checking the archive digests and ordinary `io_delta.py` results. Use `ubuntu-24.04` or `macos-26` for a complete run on that platform. Run the reader at the tested revision: the numbered assignments and the tracking schedule belong to that revision.

Require four results, one per format. Each needs two `rejection` and two `maintenance` checks in addition to the tracking counts below. The reader matches the ordered receipts to the next ordinary pass, including the initial and retry statuses for persistent tracking writes. A failed receiver close is not a local tracking failure. Matching compaction retries cannot replace the two receiver rejections. The logs cannot repeat the live checks of the held files or prove that an unrelated writer passed.

## Check push rejection at the receiver

Run `faults.py --io-errors --effects push` with the client and format arguments above. For each format require ENOSPC and EIO at the external receiver's `../source/.git/logs/refs/heads/published` close. Check `push receiver counterpart`, `PASS retry state push`, `verified push receiver retry` and `verified site push` together for each fault. Neither a sender close nor a successful retry by itself covers this boundary.

The test locates the log close separately in both uninterrupted traces and injects it in fresh pushes. Both must report rejection without publishing a branch or tracking ref. Compare the transferred objects, both repositories and the exact log prefix before the next invocation. A disposable retry must preserve any existing log file, append just one creation, and match the independent Git retry. Keep the uninterrupted expectation for all unrelated state. This does not authorize a client to repeat a push.

## Check push tracking after receiver publication

Run `python3 -B faults.py --upstream "$FORI_GIT" --fori "$FORI" --kind sha1-files --io-errors --effects push` here. Separate local tracking faults from faults in `../source`. The native schedule must publish the receiving branch first. The disposable receiver runs automatic maintenance in the foreground. Require one close of `../source/.git/objects/maintenance.lock` after the receiver publishes its branch and before the sender starts local tracking. A detached process could otherwise hold the lock when the trial checks for stale locks, even after a rejection. For each local injection require a new-branch acknowledgement followed by the tracking error, an exact receiver image and the expected local state. A failed list rename is not a published tracking update; a failed idle guard after it is.

For a `tables.list.lock` close, compare the entire close sequence through the hit against that client's uninterrupted push. A delayed receiver close can shift the second of two consecutive list closes onto the first one's ordinal without changing the pathname. `tracking close trace` prints the global positions of maintenance and the list closes through the hit, not cleanup afterward. On the current native fixture expect `maintenance 6 list [7]` for the append, `[7, 9]` for the idle guard or `[7, 11]` and `[7, 11, 12]` for compaction. Check Git's own order separately. Path-local injections still count only matching paths. A pre-existing injection marker, a shifted prefix or a missing target is a failure. Neither the control nor the trace line is a retry or site verdict.

`verified push receiver unchanged through tracking retry` means the disposable retry kept both receiving files, not that the entire trial passed. Require 17 such checks per files format (eight ref, nine log), 43 for SHA-1 reftable (20 append, 23 compact) and 22 for SHA-256 reftable (20 append, two guard) on this fixture. Verify ordinary site results separately. Successful maintenance on a copy cannot substitute for an exact retry image. These tests do not recommend repeating a push after an error.

## Review message and receiver writes

`trailers-in-place` edits two messages with `interpret-trailers --in-place`. Native traces must have four input closes before publishing either message, then a draft write, input close, draft close and rename per message. Require 26 `verified site` receipts, including both persistent writes. `checked trailer prefix` must report `empty` 17 times and `first` nine times. Each fresh invocation must match the clean image: the default neighbor policy does not repeat the added trailer. This does not imply that arbitrary trailer commands are safe to retry. Git self-comparison has its own six-site trace and 14 trials.

On macOS a successful local `send-pack` trace must include both socket events and receiver links for the new commit, tree and blob at each quarantine level and in the final object directory. Check the `optional in both` lines for actual paired paths and errors; a missing receiver trace is not evidence of a successful fallback.

## Review hard reset publication

`reset --hard HEAD` keeps the same tip. Its publication receipt is one new HEAD log entry, an unchanged branch log and the original tip in ORIG_HEAD. Check the index and worktree too. For `faults.py --io-errors --effects reset-hard`, expect 37 ordinary trials with files and 86 with reftable, including persistent failures at every write. Require `verified site` for each trial.

Files need 33 exact retries and four `verified hard reset final image without replay cleanup` lines. Reftable needs 56 exact retries, four cleanup lines and 26 `compact` final images. After HEAD publication only `pack-refs --auto` can run for a failed compaction; Git checks the same recovery on a separate copy. A late cleanup failure must already match the uninterrupted image. Neither case gets credit for a second reset.

Run `python3 -B reset_controls.py` here with `FORI` and `FORI_GIT` set. It deliberately repeats the command on separate copies to prove the duplicate HEAD log is rejected. Setting both variables to Git checks clean images only.

## Review staged mail writers

After verifying digests and shard assignments, run `python3 -B mail_results.py RUN_DIRECTORY ubuntu-24.04-arm` here. Repeat separately for `macos-26`. Require 8/8 selections per platform: `mailinfo` and `mailsplit` in each of the four formats. Use `io_delta.py` for the ordinary comparison as well. The older first writes to `out/patch` and `out/0001` are not passes at `out/tmp`, or vice versa.

The subject-only letter has an empty message. `mailinfo` writes one draft, closes two and links `out/message` then `out/patch`; `mailsplit` writes and closes one draft and links `out/0001`. Expect 11 and 7 ordinary trials respectively, including persistent full disk on write #1 and both ENOSPC and EIO at every site. Check the output directory before retry, then compare each fresh retry to the uninterrupted image. Only the empty message may already be visible when the second close or link fails.

A separate letter with a nonempty body checks both clients' clean bytes and stdout. Expect 8 and 4 additional `checked mail body` lines for draft writes and cleanup unlinks. After a failed unlink the complete output and its named draft must still share one inode. These checks never retry an already published letter and do not replace any ordinary site. A run without these checks cannot certify staged mail coverage.

## Review incremental MIDX closes

After checking the run revision, digests and writer shard inventory, run `python3 -B midx_results.py RUN_DIRECTORY ubuntu-24.04-arm` here and repeat for `macos-26`. Require four complete format selections per platform. Each `repack-rollup` selection needs 14 write, 10 detached and 18 compact receipts, distinct from its ordinary site trials. The reviewer checks the ordered output names, close ordinals, paths and both ENOSPC and EIO. A new layer closes the index; adoption reuses it. Detached output has no chain replacement, and compact also closes the flat index guard.

A missing, failed or duplicate receipt cannot be replaced by a successful retry at another site. A complete selection records that the live checks passed, not the underlying syscalls or an independent comparison of the repository. Check ordinary retries, linked updates, retirement, volume, durability and workflow results separately. Git self-comparisons do not exercise the native close sites.

## Review durability traces

From this directory run `python3 -B durability_results.py RUN_DIRECTORY ubuntu-24.04-arm` after checking archive digests and assignments at the tested revision. Use `macos-26` separately, or `ubuntu-24.04` for older x64 writer runs. Never fill a missing partition with one from another run or platform.

In a native commit, the index rename must be followed by the write and close of `COMMIT_EDITMSG.lock` and its rename to `COMMIT_EDITMSG`, before the commit object. Git does not publish a message lock here. The message is not a separate `core.fsync` component and cannot supply a barrier for another draft.

Expect 284 `PASS durability` lines: all 64 combinations of loose objects, packs, pack metadata, commit graphs, indexes and references, plus the default and six named policies. Each runs with the default method, `fsync`, `writeout-only` and `batch`. The first five archives contain 48 rows apiece and the sixth contains 44. Additional writer shards and the volume job do not supply these traces. The reviewer counts only complete partitions, so a truncated log loses credit even for its valid prefix.

Each line records completion of the live checks with both clients on SHA-1 files and reftable repositories. It does not contain the underlying system calls. Check the producer revision: the live test now checks each command's publication sequence, not just the union of components. For example, the reftable fixture must install the 4–4 append and then the 1–4 compaction, each followed by its own manifest replacement. The buffered Git `packed-refs.new` write is observed at successful `fflush`, before the configured barrier. A sync of an unrelated file cannot satisfy a loose-object batch barrier. These checks test flush ordering, not survival of a power loss, SHA-256 coverage or general recovery from failed writes.

Before the first policy on shard 0, `sync_interrupts.py` interrupts `fsync` twice on an index, a loose branch, packed references and a commit graph. It selects `writeout-only` on macOS and `fsync` on Linux to exercise the same syscall. Each client must repeat the barrier without repeating writes or publishing early, then match the clean Git image. A subsequent native EIO or ENOSPC must instead stop publication, preserve the original image and report the storage error. On Linux only the terminal failed writer's close may have the procfs ` (deleted)` suffix. Require the same descriptor, device and inode as the interrupted barrier and zero links for that spelling. Only these disposable fixtures retry the command. This gate adds no policy rows; use the tested revision to distinguish older logs. A red writer job can still supply a complete durability partition, and a complete partition cannot clear a writer failure.

## Review linked reftable updates

After verifying the tested revision, archive digests and shard assignments, run `python3 -B linked_results.py RUN_DIRECTORY ubuntu-24.04-arm` here. Repeat for `macos-26` separately. Use a single native mixed-I/O run. Git self-comparisons supply clean baselines, not native publication faults. Earlier logs without draft checks cannot prove coverage.

Require 64 successful probes per hash. Each target (`HEAD` or `refs/heads/linked`) needs four draft changes, twelve relative-revision sites, five fixed-ID trials and eleven durability and backup sites. The target determines which stack moves first. Both racing writers must contend while that stack is visible. A single failed rename does not cover running out of space again while restoring the original list. A failure removing `tables.list.prev` after both lists moved is a separate no-replay case.

Before retrying an ordinary failure, require status 128, empty stdout and the exact operation, path and errno. A failed member write or sync names its intended destination range, not the temporary file. Racing Git writers must specifically report lock contention for the attempted ref and then succeed silently after release.

At the first rename gate, inspect both additions, both list locks, the original backup and the partially published stack before starting Git. A blocked peer may publish nothing and must leave the paused checkout identical. Require the first move and its rollback to name the observed first list and original backup in order. On persistent rollback failure, require the first move but no successful restore. The second member is gone by then; check its link name and range, not an invented final inode.

After release the common peer must append only update 6, pointing to the main tip with its creation log. The private peer must append only update 5, pointing to the linked tip without a log. Bind both Git renames to the new member and list, preserving all other files and generations through the final checks.

Reconstruct both compacted tables from the original records. The common stack gains the branch update and log at 5; the private stack gains only the HEAD log at 4. For native clean runs, completed retries and failed backup discards, `OV_LINKED_PUBLICATIONS` records the ordered links and renames outside both checkouts. Match the saved list to the original manifest and the four final files to their installed devices and inodes. Recheck both physical trees after inspecting them. These live checks cannot be inferred from older logs.

Before inspecting an ordinary failed update and again before retrying, compare both complete checkouts with their original files, including device and inode. This includes the reciprocal worktree pointers, configuration and indexes. A byte-identical replacement is not a restored file. For a failed restore, check which log gained the entry, which tip is visible and whether the warning identifies the saved list and all four generations. `offline copy restored; source unchanged` means the [offline procedure](../../COMMANDS.md#interrupted-linked-reftable-updates) restored both tips, logs and file contents on a separate disposable copy and both worktrees passed strict fsck. The interrupted repository must remain untouched. Track the copy's own file identities as the two pointers are relocated, the saved manifest replaces the live one and the unlisted member moves out of the stack. Check the quarantined member as well as the recovered checkouts through the final log reads. This detail on a `FAIL` line never earns a successful restore or retry.

The reviewer checks the first ordinal for each operation and path, not just the trial counts. Require generation 4 for the private addition and 5 for the common addition. The common temporary close is numbered by path; the other closes include it in their global count. The native clean trace must include the 19 calls through the second list rename, or 27 through backup removal with reference sync and unlink tracing enabled. Fault traces must match the selected operation through the hit, before any cleanup.

If backup removal fails, the retained file must be the original manifest inode with its original bytes and mode and no other links. Require the warning and fatal error to name that exact backup, plus the old and new IDs in the HEAD warning for a HEAD update. For a split, distinguish the failed second publication from the failed restoration of the first list. Only the live checks see these diagnostics, both stacks, reflogs and strict `fsck` results. Older logs cannot establish those checks retrospectively. A green linked review does not cover ordinary retries, interrupted maintenance or other writers in the archive.

## Review retirement probes

From this directory, run `python3 -B retirement_results.py RUN_DIRECTORY ubuntu-24.04-arm` or select `macos-26` separately. Use native mixed-I/O archives from one tested revision. Check job ownership, the planned shards and archive digests first. Do not combine platforms, revisions or reruns to fill gaps. Git self-comparisons do not run the native peer races.

Add `--require-migration-reservation` for runs with the post-switch reservation. In addition to the 32 retirement probes, require seven ordered peer checks and all 41 files or 48 reftable trials. The second `.git/config.lock` close (6 or 7) must follow the `.git/config` rename and precede old-store retirement, with separate ENOSPC and EIO passes. Check the unmatched retry totals (8 or 4). These receipts do not record individual retry statuses. Omit the flag for older traces.

When crossing the exclusive lost-found publication change, use `io_delta.py BEFORE AFTER --require-plan PLATFORM --require-lost-found-transition`. Both `fsck` and `fsck-objects` must pass the seven trials per format on each side: write and close the private draft, then rename before the change or link after it. This does not waive lost rename receipts or turn a nonzero delta green. The normal trace does not inject cleanup unlink faults here; verify simultaneous collision and cleanup failure separately.

The reviewer requires nine writer selections in each of the four formats. It checks commit redirects, preview and partial indexes, stash reservations before and after publication, both marks exports, merge and sequencer cleanup, ordinary and peer submodule removal, legacy remote migration and merge input compensation. Fault ordinals can change across builds. ENOSPC and EIO must target the same occurrence within a probe; the second marks export must target a later occurrence than the first. Clean hook and log comparisons cannot substitute for missing injections. Older logs without these probes cannot establish coverage.

The result covers retirement only. An ordinary writer retry can still differ even with 36/36 selections verified. Check `io_delta.py`, durability, linked transactions and the workflow outcome separately.

## Review upkeep recovery

For a `fori-ci/upkeep-*` run, save the complete `jobs.json` response in a directory named by the numeric run ID. Use the original attempt only. Save `artifacts.json` and each `recovery-<kind>.zip` under its artifact name. For runs without recovery archives, save the corresponding raw job logs as `<job-id>.log` instead. This also covers older matrices with one job per command. Run `python3 -B recovery_results.py RUN_DIRECTORY FULL_COMMIT` from this directory. The reviewer checks the run, revision, command step outcomes and archive digests. It does not fetch missing evidence or fall back to a job log after an archive fails verification.

For runs with `upkeep_late_gc.py`, also save both reftable recovery job logs as `<job-id>.log` and add `--require-late-gc`. This step runs after the recovery archive upload. Require six native private pin faults per hash (writes 27 and 28, each with one-shot EIO and ENOSPC and persistent ENOSPC), 32 maintenance checks and the repeated reflog edit control. These receipts establish neither matching fault sites in Git nor coverage of the mixed writer run. A successful native step does not clear a failed command.

Each command needs both clients' baselines, contiguous site numbers, the baseline operation set and both reader completion records for the four faults. The site counts can differ between clients. A paired pass requires a successful step and its matching terminal verdict. `FAILED CONTROL` and `UNPAIRED` are not regressions measured against a passing control. `WORSE` records additional effects; `BOTH INCOMPLETE` still blocks acceptance. A retained pack pin can pass its diagnostic check and still count as `WORSE`. Do not add diagnostic counts or control status subtotals to failure counts.

A linked table draft requires separate pre-retry rollback evidence for ENOSPC, EIO and EACCES. Earlier logs without these records cannot prove rollback. SIGKILL has no cleanup opportunity and remains a separate comparison. Exit zero covers only the five recovery commands in all four formats, not the rest of the job or the workflow. Review expiry and late-root checks separately.

## Deterministic overlaps

Review a new CI archive from the tested checkout with `python3 -B overlap_results.py ARCHIVE.zip` (or pass the extracted directory). Verify the run revision, runner OS and archive digest separately. The reviewer checks 49 Linux logs independently, each at most 8 MiB. Pass `--runner-os macOS` only for macOS jobs, which produce the eleven shared logs. In `overlap.txt` it expects the lost-ref control, every registered pair in order, and the zero-failure summary after cleanup. A detached HEAD must produce exit 1 and no symbolic name; a failed observer cannot stand in for it.

The CI reviewer requires `path-overlap.txt` even when the reader runs outside a full checkout. Before the local sibling checks, require 23 retained submodule peer receipts per backend, including the unchanged controls for initialization, connection, checkout and fetch. The producer prints `False` for files and `True` for reftable. Each of the 16 schedules announces its baseline stop count before replay. Require exactly that many contiguous checkpoints starting at one, a pass for the schedule and a final cleanup verdict. Checkpoint lines are printed before the attempted stop for diagnosis; a line without the corresponding verdict does not prove the stop succeeded. The replay must hit the same phase and, for renames, the same destination leaf. Temporary names used during cleanup can change between runs.

The path checks also require the CI descriptor workload, sparse refresh, all 13 stash cleanup peers and both index reservation close errors. The close ordinals come from the live trace and must increase across stash publication. Check each worktree retirement and submodule peer on both backends. Before each retirement summary, require the five destination changes for both `worktree add` and `worktree move`, then the three move-only lock and final rename races. At the late retirement gate a loose private ref must survive at the recovery path, while a reftable writer must be blocked. The small local nested-move fixture is not CI coverage. Read older archives with the reader from their tested revision; missing receipts are not evidence that a peer lost data.

`interrupt.txt` must show the complete ordered cut list and positive control for all 12 transport groups, then a successful process exit for each scheme. These checks do not replace the workflow verdict, the live repository assertions or the separate checkout and mail-abort tests.

Run `FORI_GIT=/path/to/git FORI=/path/to/fori python3 overlap.py -j 3` from this directory. Give case names to select individual pairs. This requires `cc` and dynamically linked, locally built binaries on Linux or macOS. On Linux the overlap job requests a separate dynamic build (`RUSTFLAGS='-C target-feature=-crt-static'`); ordinary comparisons, races and strace kills use the shipping binary. A loader probe rejects binaries that ignore the tracer before any pair runs. The same check applies to `faults.py --sample` when interposing. For the full set (including `remote-http`), install `fori-http` beside the resolved `fori` binary: build `-p fori-net --features plain-http --bin fori-http` in the same target and profile. This fixture fetches a fixed binary response from a loopback server. The shared CI action enables the helper with `http: true`. A temporary file-operation tracer pauses one writer at a named checkpoint while another finishes. Missing checkpoints fail the test. Each pair compares Git/Git with Git/fori and checks receipts, locks and upstream verification. The negative control removes a branch and its log without breaking fsck.

`writers.py` supplies publication fixtures to both `overlap.py` and `faults.py`. When adding a command, give it a series recipe in `mixed_steps.py` and classify its effects in `writers.py`. A writer needs a successful native invocation, a paused pair with an observable result and a recovery probe. Only commands without their own file publication belong in `NO_FILE_EFFECT`; IPC and writes by arbitrary external tools are outside this check. Run `sequences.py --controls` with the usual binary arguments to catch missing or stale rows. Each overlap runs the upstream/upstream control and the mixed pair in independent directories. To replay one pair use `python3 overlap.py clone-claimed`. Run the whole set in parallel with `-j 3`.

For Linux write-site coverage, select `effects` in the mixed workflow or use a `fori-ci/mixed-effects-*` branch. Two Linux jobs partition the writer list without sampling. `writer-sites-1` runs all four `refs-migrate` formats, which together took about as long as all other writers in `writer-sites-0`. Each baseline stays with its full set of replays. To repeat individual writers run `python3 faults.py --upstream "$FORI_GIT" --fori "$FORI" --effects graph-expire import-checkpoint`. The default fixture is SHA-1/files. Each successful baseline supplies the syscall numbers for fresh-fixture kills. As with the original strace suite this traces the main writer, not arbitrary descendants; for `config --edit` the writer is the fixture editor. Pipe calls count toward occurrence numbers but are not file writes. For `send-pack`, also interrupt writes to non-standard pipe descriptors: the client publishes over a pipe to `receive-pack`. Check the receiving branch, allowed old or new tip and strict upstream fsck on the receiver for both `send-pack` and `push`. An empty trace, missed kill or failed recovery fails the job. `--probe` exercises the fixture and recovery without injection and does not count as a kill.

## Mixed schedules

Sequence interruptions share one verified client download per shard. The six full Linux shards each run four format/case pairs. `SEQUENCE_GROUPS` in `mixed_jobs.py` balances the same layout against both Linux pools. Each shard has two pairs from `am`, `cherry-pick` and `rebase`, so recovering their missing continue phases won't concentrate that work on one machine. For a subset or changed inventory the planner instead packs the longest estimated pairs first, using `SEQUENCE_COST` and a default weight for new cases.

The first pair on four different shards is `detach`, one per format. This
puts all four native FG guard checks near the start without separating them
from their GF controls. The first two pairs on every shard cover `detach`,
`apply` or `rebase`: these were the three cases with failing steps in both
mixed-sequence-5 and mixed-sequence-6. This can delay initial feedback for
other cases. Run every slot even when the first pair fails.

To check a proposed placement against a saved full run, use the numeric run directory containing `jobs.json`:

```sh
python3 replay_sequence_jobs.py DIRECTORY FULL_HEAD_SHA
```

The replay sums GF and FG step seconds, including each composite's trace publication but excluding shared setup. Compare the trial spread and the span from plan creation through the last finish. The model holds actual queue times and non-trial overhead fixed by shard number. Real assignment order can change, and a short failed trial can understate the cost of a future success.

The `observed` and `model` rows for each case show when the first step,
half the steps (rounded up) and the last step finish, in seconds from plan
creation. Both directions count. The `failed` row follows just the steps
that failed in that snapshot; it is omitted for a green sample. The replay
keeps delays between steps with their original slots and moves each step's
own duration and verdict with its identity. The last step can finish before
job cleanup. These times do not include any wait before plan creation, or
tell you when an archive became available to a reviewer.

Compare all cases and the full span before changing placement. A faster
machine may not repeat, and moving its trials does not move the machine.
Check the traces separately for the actual guard receipts and recovery
outcomes. An earlier failed step is not proof of earlier diagnosis.

The replay requires the original attempt, successful prerequisites, six assigned shards and all 48 named trial intervals. It returns 0 for successful jobs, 1 for a complete timing sample with failed trials, and 2 for invalid or incomplete input. It checks scheduling, not archive contents or recovery. Review traces and setup failures separately before refreshing weights; never treat missing trials as zero-cost.

Before moving pairs based on a fast shard, also run:

```sh
python3 replay_sequence_jobs.py DIRECTORY FULL_HEAD_SHA --workload
```

This requires the matching `artifacts.json` and 48 original trace ZIPs.
Add `--require-guards` for runs with native detach receipts. Do not compare
rates from these runs without verifying all four receipts.
It runs the sequence reviewer below and rejects incomplete traces, mismatched
verdicts and site exceptions before computing rates. Ordinary unclassified
differences still return 1. `sites` counts injections across both directions,
not individual recovery actions. `ms/site` includes setup inside each trial
and its upload. The peer is the opposite hash with the same backend and case.
`relative-ms/site` divides this pair's rate by its peer's. `site-key-delta`
counts keys found on only one side (direction, phase, ordinal, target and
fault). Even equal counts need not mean equal work. Use the two job IDs to
compare `Sequence CPU:` in their client restore logs. An unknown model, or
a missing line in an earlier run, is not evidence of identical hardware.
These ratios neither measure product speed nor change placement automatically.

Each trial reserves a fresh directory. Even a failed trial can publish from
that directory, but a failed reservation has no upload path. A successful
process with an empty trace fails the step. Empty stderr is normal.

Each GF and FG trial has a separate ten-minute step, process, temporary repository and `sequence-<kind>-<case>-<producer>` artifact containing `sequence.jsonl` and, for new runs, `sequence.stderr`. If the first baseline is absent, inspect stderr for setup, guard or producer failures before attributing the result to recovery. A failed trial does not skip later steps, but a failed client verification stops the shard. Check all 48 trial steps and traces, not just the first failing step of each job. Manual kind selections may leave slots unused.

For full runs use `python3 -B tests/compat/sequence_results.py RUN_ID --before OLD_RUN_ID` from `crates/fori`, with the two numeric directories containing `jobs.json`, `artifacts.json` and the original ZIPs. For older one-job-per-trial runs use `jobs.json` and timestamped `JOB_ID.log` files. Use the original attempt and complete job and artifact lists. The reviewer checks the run, revision, step verdicts and trace inventory. It expects both faults at every advertised write and all recovery actions in every phase. Missing or contradictory traces are excluded and fail the review. An exception is a failed site, not an action result. Unclassified actions fail the current run; a later classification is distinct from equality. A missing action on either side proves neither repair nor regression. The reader cannot repeat live checks of the repository. For runs that emit `PASS native sequence guards`, add `--require-guards`. This requires a readable `sequence.stderr` in every current archive and one matching completion line in each native detach FG trial, nowhere else. A failed guard emits no completion line. The earlier run may predate these receipts.

A classified refusal needs the matching diagnostic in the saved native stderr excerpt. A nonzero status or the same message from Git is not enough. For `foreign-lock`, require `Before retrying` in the native excerpt. A long temporary path can push this marker past an older producer's 140-character limit. The reader identifies the phase, write, fault and action; an incomplete excerpt still leaves the trace unverified. This check can reject a contradictory label but cannot establish that a refused command left the repository untouched. For revisions with separate replay and ambiguity controls, use `--require-guards --require-ambiguous` with both readers. This includes the `--require-replay` checks. Inspect the tested revision to see which actions the guards exercise; a marker shared by successive revisions does not prove they tested the same cases.

For the hosted macOS replay subset, push `fori-ci/mixed-sequence-mac-1` at the revision under test. Use `python3 -B tests/compat/sequence_results.py MAC_RUN_ID --mac-replay --before FULL_LINUX_RUN_ID --details` from `crates/fori`. This mode requires a successful plan, a `macos-26` producer and four `macos-26` shards, each with its assigned format and trial order. It checks 32 traces: detach, rebase, cherry-pick and revert in both orders in all four formats. Both runs must include all four replay, ambiguity and native guard sets. Compare the same cases from a complete Linux baseline. The `recovery exits` rows count successes in each direction separately, even for unchanged actions. Two nonzero exits do not establish equal state. Investigate any shifted writes or changed outcomes before transferring the Linux advice. This is not evidence for the apply backend, `am`, persistent disk exhaustion or hooks that rewrite sequencer files.

For full grouped runs, both readers require successful planning and tools jobs and six distinct shards. Each shard must restore the clients successfully before running four adjacent GF/FG pairs. Its verdict must agree with those eight steps. The placement can differ between runs. A failed setup or an extra failed step invalidates the job evidence even if every trace is present.

With `--before`, `coverage` counts shared, lost and new action keys. The `recovery` lines group transitions by case, phase, action and both clients' statuses after joining individual actions. An equal 0/0 means both recovered successfully; an equal 1/1 means both refused. A classified difference is neither. The comparison exits nonzero if **any** earlier action disappears or a previous site raised an exception, even when the current run has no failures. A new action cannot replace a lost one. Investigate a changed write plan rather than treating missing evidence as a repair.

Add `--details` to print one `action ` line followed by JSON for each missing or new action, changed verdict or exit status, unclassified action or exception. The key is `[format, case, producer, phase, ordinal, path, fault, action]`. `before` and `after` are verdicts; `old` and `new` hold `[producer exit, Git recovery exit, fori recovery exit]`. A missing side has null verdict and statuses. An exception has its own key and no recovery statuses. Only complete traces with matching step verdicts contribute rows.

The reference-pair step writes `names-pairs.txt`, including standard error. Require all 340 ordered rows, not just the four shards covering rows 181–340. Each row reports both command orders with each client paused in turn. All eleven `submodule set-url` pairs require `(0, 0)` in every order: the peers leave the mapping alone. In cases 138 and 260 the last result must be `(0, 1)`: native rebase completes while Git pull or merge fails. The producer checks the actual failed peer, index, worktree, references, logs and journals. The archive cannot repeat those live checks.

`switch-stopped.txt` records both directions of the case-folded directory/file change under SIGKILL and a competing destination during directory-to-file checkout. `checkout-publication.txt` records recovery and retry in both directions. Require the completion lines as well as the individual markers. `SKIP distinct names` reports a filesystem where the spellings are distinct, not a successful folding test. Do not infer folding from the runner OS.

### Check damaged repositories

After the overlap checkpoints, a separate release build check runs six distinct read commands per damaged copy. Use `python3 -B damage_results.py ARCHIVE.zip --seed FIRST` with the workflow run number times 100,000, not the run ID. The saved branch reviewer also checks these three logs on both platforms. Earlier archives without `damaged-cases.jsonl` cannot show complete coverage.

`damaged-cases.jsonl` records the seed, file and triples of command index in `damaged.READ`, Git exit class and native exit class. Workers finish out of order. Require every seed from the first through the last exactly once. Match each difference to `damaged.jsonl` in completion order, then reconcile the totals in `damaged.txt`. An empty findings file alone does not establish equality. Count unpaired commands separately. A native crash or hang fails the check; a difference between ordinary exit classes remains a finding.

### Check receiver shutdown

The Linux overlap job runs `ssh_push.py` and `receive_close.py` with Git first, then the native client. Both use disposable receivers and cover SHA-1 and SHA-256. A commandless push must send just the flush packet and close the pipes before waiting. The peer checks EOF and closure of the stdout reader; the timeout only breaks a deadlock.

- `ssh-push.txt`: 16 pairs per client and two native custom echoes. Require all three protocol settings, the late failure, a truncated greeting, the traced receiver, the untraced close and a real update.
- `receive-close.txt`: 50 pairs per client and eight native custom echoes. Check paths, file URLs and SSH separately. An explicit path ending in `git-receive-pack` still names a custom program. The two local transports also test a receiver that exits 17 after accepting the update. Require the committed failure and clean retry in order, not just a successful retry.

The scripts check the receiver's raw Trace2 exit. For the late failures, require `child=17 CLI [1, 1]` for push and `child=17 CLI [17, 17]` for send-pack. A nonzero push exit does not establish rollback or authorize automatic replay. These logs do not count as evidence for earlier runs.

### Check helper transfers

On Linux, `push-signing.txt` requires eight ordered SHA-1 files receipts from `push_signing.py` with OpenSSH `ssh-keygen`. Check parent signing in `check` and `on-demand`, independent child keys in `on-demand` and `only`, and stale coverage after a signed child update. The last three controls must block a changed child policy, provider and capability. The live probe checks certificates and repository state; the archive records completion, not the private keys.

`push-groups.txt` requires four ordered `push_signing.py --groups` receipts: SHA-1 files then SHA-256 reftable, each with `true` and `if-asked`. A conflict at the second member must stop the candidate before either member runs a hook or signer. Verify both receivers' certificates on fresh pushes. These checks do not substitute for the group exit comparisons.

`push-includes.txt` records `push_includes.py` separately from lease changes. Each format (SHA-1 files, then SHA-256 reftable) needs 14 revocations, four recursive cases and 14 `--discovery` checks, in that order. A child hook can revoke the parent’s evidence after the child has published. Discovery cannot supply missing evidence for the current push. The mixed case can still publish an unrelated ref. Earlier 36-line logs do not cover discovery.

In `push-dry.txt`, require six `push_dry.py` previews and six live `--atomic-boundary` checks per format. A preview can run child hooks without publishing. A live atomic refusal must keep both the child and later receivers untouched until a fresh invocation.

In `push-exit.txt`, require four competing tracking edits and ten invalid report cases per format from `push_exit.py`, followed by 17 `--tracking-config` checks. A receiver can publish even when the sender reports failure. Check the receiver and local tracking refs separately. The configuration checks require an initial refusal before sending updates, then a fresh push after repair. An older 28-line log does not establish that behavior.

In `push-atomic.txt`, require `push_atomic.py` with the default final receiver and then `--intermediate`, first for SHA-1 files, then for SHA-256 reftable. Each group checks repair, veto, deletion and prior delivery. A hook changing the receiver’s advertised capability must not erase the earlier refusal or undo a completed update. The intermediate cases also check that no later SSH receiver is contacted. Two copies of the original markers do not prove this.

`push-leases.txt` contains 48 candidate-only checks: SHA-1 files then SHA-256 reftable, each with 12 default `push_leases.py` cases followed by 12 `--sources` cases. A pre-push hook or custom receiver changes the inputs before the second destination runs. Require the later stale rejection, exact peer and tracking tips, the unrelated creation in mixed batches, and no later creation in the atomic case. A fresh grant is a separate push. These controls complement, not replace, the 14 paired `push.lease-source-*` comparisons.

A separate Linux step runs `push_signing.py --capability-refusals` and saves `push-capabilities.txt`. Require SHA-1 files then SHA-256 reftable, each with six signing and six push-option refusals in order: `repair`, `tracking`, `urls`, `parent-urls`, `sibling`, `nested`. A failed first format must not hide the second. Neither log substitutes for the other, and neither is required for macOS overlap.

On both Linux and macOS, `helper-archive.txt` records two independent workflow steps: Git against itself and Git against the candidate. Each must report 13 sessions and eight routes in order. The fallback and protocol v1 refusals carry no archive bytes; the other sessions must return data. Compare the size of the same uncompressed `HEAD` archive across wire, RPC, named and file output within each run. The live producer compares the bytes. Require the native pre-contact refusals, failed sessions, preservation of an edited draft and a competing destination, and the final clean retry.

Check the Linux-only client runs in order: Git against itself, then Git against the candidate. A paired rejection is not a successful transfer. The following counts include the final successful retries. A missing or repeated guard invalidates its log even if all the paired lines are present.

| Log | Git pairs | Native pairs | Additional evidence |
| --- | ---: | ---: | --- |
| `helper-options.txt` | 7 | 7 | Late push output and exit, malformed thin replies, trailing preview data, rejected late list and fetch, then clean retry |
| `helper-ref-bytes.txt` | 22 | 24 | Both hash formats, quoted and opaque leases, status length boundary, oversized names, rejected leases and mismatched status without replay |
| `export-branches.txt` | 8 | 10 | Per hash, six failed reports without tracking or replay and six denied batches plus preview without export |
| `export-shared.txt` | 18 | 18 | Per hash, six invalid reports, five invalid exchanges with existing tracking refs, four denied batches and a preview, one repeated source with three targets, then a clean retry |
| `helper-push-options.txt` | 20 | 22 | Per hash, twelve refusals before hooks, no options for a no-op, a hook veto after negotiation and a fallback retry |
| `export-options.txt` | 16 | 18 | Per hash, eleven ineligible exports, four option failures, one hook veto, four failed reports without tracking or replay and a clean retry |
| `import-guess.txt` | 80 | 92 | Per hash, 14 failed imports, eleven unresolved imports, four failures before ref preparation with a witnessed retry, and four private peer checks with retries |
| `import-exact.txt` | 46 | 56 | Per hash, eight failed imports each for HEAD, branch and tag, eleven mappings rejected at capabilities, eleven selections refused before import, and two private peer checks with retries |
| `import-exact-set.txt` | 30 | 36 | Per hash, twelve invalid mapping sets, twelve rejected selections or streams, a clean retry, and private peers on both backends with retries |
| `import-exact-guess.txt` | 48 | 56 | Per hash, infer a direct HEAD across exact and mixed mappings, refuse fifteen invalid selections or streams and retain four private peers with retries on both backends |
| `import-exact-default.txt` | 40 | 50 | Per hash, fifteen refused snapshots, a clean retry and four retained private peers with retries for full and single-branch clones on both backends |
| `import-mixed.txt` | 52 | 60 | Per hash, twelve invalid mapping sets refused before listing. Each branch and tag group has nine refusals and two private peer checks with retries. |
| `import-selected.txt` | 16 | 18 | Per hash, eleven failed selections without publication or replay |
| `import-default.txt` | 16 | 18 | Per hash, ten rejected snapshots without publication or replay |
| `import-branches.txt` | 14 | 16 | Ordinary bundle, refusal of invalid, incomplete and selective snapshots, then a clean full retry |
| `import-tags.txt` | 18 | 20 | Single-branch tag selection and full imports without tags, eleven refused snapshots per hash and a clean retry |
| `import-bare.txt` | 24 | 32 | Per hash, six refused snapshots each for bare and mirror clones, a retained files branch and a retained reftable private tag, each group followed by a clean retry |
| `import-unknown.txt` | 30 | 32 | Per hash, nine invalid snapshots refused without publication or replay, then a fallback retry |
| `import-revision.txt` | 24 | 30 | Per hash, 16 revision refusals, a tag retry and private peer protection before detached checkout on both backends |
| `import-local-revision.txt` | 20 | 24 | Per hash, 12 revision refusals, single-source object ID fallback and local branch protection with retries on both backends |
| `import-direct-head.txt` | 28 | 30 | Per hash, 14 refused selections and a successful explicit reftable retry |
| `import-unresolved-head.txt` | 52 | 60 | Per hash, no implicit tag fallback, eight malformed listings, 14 failed snapshots each for unknown and dangling HEAD, then retained private peers and retries |
| `import-tag-checkout.txt` | 22 | 24 | Per hash, distinguish a selected tag from a same-named branch, then verify 15 refused selections and a clean fallback retry |
| `import-namespaces.txt` | 16 | 20 | Per hash, 17 invalid imports, then a retained peer tag and clean retry for both files and reftable |
| `import-private.txt` | 16 | 20 | Per hash, 21 failed clones and a refused mapped fetch, then a preserved private peer and clean retry on each backend |
| `import-duplex.txt` | 6 | 6 | Per hash, five refused batches and separate native input EOF and retry checks at 4,096 and 65,536 bytes |

For mixed mappings, the twelve refusals precede both groups. The branch group must finish both peer retries before the tag group starts. A matching total cannot replace a missing or displaced retry. If the reader reports a helper line number, compare the first mismatch with the schedule at the tested revision. The diagnostic quotes the expected receipt, not the helper's output.

For implicit selection, check the branch chosen as well as the number of pairs. The mixed listing selects `alias` for `--single-branch`, but a full import can resolve `main` from the stream. The shifted listing selects `alias` after import. Check both immediate and deferred private ref updates on files and reftable. The reference-transaction witness must observe the successful retry after observing no preparation on the four failures.

The push-option logs report the mode and number of values. Keep repeated rows: distinct quoting and configuration cases can print the same summary. The live tests compare option bytes, hook calls and publication. The archive alone cannot distinguish two identical summary lines.

For an explicit selection, distinguish a missing branch from an unresolved default `HEAD`. Check both the branch and revision forms, including a branch that shadows a tag. The unresolved-HEAD controls retry the failed snapshots before testing competing updates. Require the files peer with unknown `HEAD` and the reftable peer with dangling `HEAD`; one cannot stand in for the other.

`import-format.txt` must contain 14 Git and 16 native pairs in order. Check both opaque branch names, the empty-stream and mismatched-destination controls, and four SHA-1 and eight SHA-256 refusals. `helper-export.txt` must contain 10 Git and 12 native pairs, or 12 and 14 when the tested producer includes plain `--no-thin`. Check guarded fallback, dry run, push precedence and five export failures without replay per hash. Use the checkout that produced the archive: missing rows must not select a smaller schedule.

`clone-recursive.txt` must contain the clean and failing-hook pairs followed by 11 checked native retries per reference backend. These include a competing public destination, a swapped private checkout and a sibling created by a hook. The paired Git controls do not test native preservation of those edits. Check the workflow exit separately from the archived output.

Check `storage-closes.txt` against the schedule at the tested revision. The 12 Git baselines and 108 native injections are ordered, not interchangeable. Require exit 128 at the recorded operation, ordinal, path and error, then the expected publication state and retry result. In particular:

- Publishing a pack retires five private files; adopting it retires four. Both tag-return index releases (unlink 5 and 9) must preserve receipts under EIO, ENOSPC and EACCES.
- Discarded split attempts must leave the donor intact. Private spools must publish nothing, while loose object retirement must preserve the publication.
- The final import pack closes after the checkpoint. Its unlink 10 and close 12 must keep the checkpoint, unlike the earlier input faults. An ordinary private close cannot stand in for either one.

A changed ordinal needs review against the producer trace, not a change to the expected total alone. Older archives have no separate storage log. Review them with their own reader and check the delayed-close step separately.

`names-stopped.txt` must include the linked draft damage, replacement and obstruction counts for both hashes and the final four-format verdict. In `trace-gates.txt`, require both sets of 14 damaged rebase controls, five damaged directory controls per submodule layout and eight checked unlink or directory removal errors. Each must report exit 128, a preserved peer and retry 0. Git-only removal baselines are not native receipts. Check both path clients and both linked collector orders with and without injection, plus the separate unlink and rename errors. The reader also requires the native draft, index preimage, hook, graft, journal and marker reservation controls before both clients' compaction checks for each hash. Review independent step outcomes too; a receipt does not cover later cleanup.

For editable commit indexes, require `PASS hook indexes regular 4 rejected 6 veto 6` in `trace-gates.txt`. A `commit-msg` hook replaces a full or partial commit index. Normal private replacements must work, including cleanup on veto. A hard-linked index, symlink or FIFO must survive either a failed seal or a veto without publishing HEAD or changing the real index. Only the fixture releases the disputed path before a retry against a clean Git baseline. `Git only regular 4` checks regular replacements and vetoes only.

For revisions with the recovery and packed draft gates, pass `--require-publication-drafts recovery` to `overlap_results.py` or the overlap mode of `check_results.py`. Between the install collisions and config checks require both recovery lines (four collisions, eight close checks and six linked cases per hash), then three packed draft closes. Once direct lock checks are included, use `--require-publication-drafts locks` to also require `PASS direct lock commits clean 4 disputed 16 close 8` immediately after the packed draft receipt. This does not cover deferred lock publication. A partial recovery group fails even without the flag. These are native controls; an ordinary successful retry or Git-only baseline cannot replace them.

For configuration updates, require `PASS config drafts: disputed 14 exclusive 2 clean 6` in `trace-gates.txt`. Change the empty reservation during the write-access check or the completed draft at close. Edits, aliases, mode changes and replacements must survive refusal, including close errors and a repository format switch. Verify the old checkout before releasing the disputed name and retrying. For an absent target, create the destination immediately before installation, both directly and through a dangling config symlink. Neither the new file nor the symlink may be replaced.

Require `PASS migration switch` for `sha1` and `sha256`, each with `retained 9 writer 1`. After publishing config, the migrator must reacquire an empty reservation and verify the selection and stores before retiring old entries. A competing Git config writer must be blocked during cleanup and succeed after release. A changed selection, damaged store or disputed lock must stop cleanup and identify the retained stage. This does not repair damage a peer has already made. Migration still requires exclusive use.

In the mixed I/O fixture the reservation closes at 6 (files to reftable) or 7 (reftable to files). For both EIO and ENOSPC require exit 128, the published format, the old entries intact and the named stage. The disposable repeat must refuse the already selected format with 255 and leave the entire image unchanged. Do not pair this empty reservation with a Git config writer close of the same ordinal.

For `refs migrate`, require `PASS migration drafts` for `sha1` (files to reftable) and `sha256` (reftable to files), each with `creation 8 close 4 retries 12 clean 2 preview 2`. Compare the dry-run files and decoded table records with Git, then check `HEAD` and a nested file. A peer's edit, hard link or replacement after exclusive creation must survive without receiving any migration bytes. At close, check that an alias prevents publication and that a failed close does not erase an edit or hide an earlier refusal. The command must name the retained stage. Move it aside, compare the entire live tree to its original, then verify that a clean retry preserves refs, reflogs and the saved stage. Existing loose refs may already share an inode.

For direct lock commits require `PASS direct lock commits clean 4 disputed 16 close 8` after `PASS packed draft close 3`. Compare a stash drop, bundle, fast-export marks and commit graph with clean Git runs. At the writer's close, edits, aliases, replacements and mode changes must prevent publication. Also inject EIO and ENOSPC with a peer edit. Require the exact original repository and output, the disputed draft generation, both stash entries on refusal, and no rename. The fast-export stream can already have reached stdout even when its marks were not installed.

For direct temporary files, require `PASS recovery drafts` for `sha1` and `sha256`, each with `collision 4 close 8 linked 6`, and `PASS packed draft close 3`. Both `fsck --lost-found` and `fsck-objects --lost-found` must accept a matching concurrent winner only after releasing the private draft. With an injected unlink error require 128, both errors and both generations intact. An edit, alias or mode change during close must stop the link; a failed close must not discard the edit. After linking, a disputed public file or extra alias must stop cleanup without rolling back the public name. For `pack-refs`, check that a disputed `packed-refs.new` cannot replace the previous packed file or disturb loose refs, even if the command reports failure.

For a late collision at a vacant destination, require `PASS install collisions clean 2 disputed 8 unlink 6` in `trace-gates.txt`. Pause `mailsplit` before linking the message or `config --file` before the exclusive rename. A matching peer must keep its inode and bytes. A clean loser removes only its draft and reports the original collision. If the draft changed or unlink failed, require both errors, the exact remaining files and no second cleanup attempt. An existing target alone does not prove successful cleanup.

For exclusive draft creation, require `PASS draft creation edit 5 link 5 close 10` in `trace-gates.txt`. Each writer stops immediately after creating its file: config, index, packed refs, graft conversion and a generated reftable. A peer writes to the new file or adds a hard link before its first inspection. Require the writer to refuse without changing the peer or repository, including on injected close errors. Only after the test releases the name should the retry match a clean Git run. `Git only 5` is a baseline, not race coverage.

On a hard-linked close, Darwin can report either name for the descriptor. The fault probe records the exact original name at the gate, looks up the peer last and checks both names without following symlinks. Both must be regular files with two links and the descriptor's device and inode. A different inode or a symbolic link must stop the probe without recording or injecting a close.

For `replace --convert-graft-file`, require `PASS graft retirement` for `sha1-files` and `sha256-reftable` in `trace-gates.txt`, each with `reservation 1 initial 1 hooks 14 faults 6`. A peer change before publication must leave neither replacement ref. A change after publication must keep both, preserve the peer and report that the refs were published. The clean Git controls alone do not cover these boundaries.

For empty retirement locks, require `PASS marker reservations sha1-files quit 6 commit 6 graft 4` and the matching `sha256-reftable` line in `trace-gates.txt`. The peer writes to or links the reservation at checked close, including EIO and ENOSPC. Merge cleanup also tests an edit while taking the next lock and a blocked final lock. All markers and disputed locks must survive. After HEAD moves, require the exact warning and the clean Git commit image; the fixture releases its own locks and runs `merge --quit`, never a second commit. Git-only lines are clean baselines, not race coverage.

For `rebase --quit`, require `PASS journal reservations merge created 3 moved 2 close 2` and the corresponding `apply` line. Before the move, a written or linked reservation must survive alongside the original journal, even on a failed close. After the move, a disputed autostash reservation or newly arrived receipt must leave all recovery files in the reported private directory. Check the conflict, index, refs and logs independently. The clean Git-only runs do not exercise native reservations.

For quick diagnosis, replay the reduced JSON first, then the `.full.json` prefix if the result depends on timing. A refusal followed by an upstream retry is not a native pass. In a delete/modify conflict `mergetool` can leave four files when the prompt reads EOF. If exactly the four new `a_{BACKUP,BASE,LOCAL,REMOTE}_PID` names share a PID, the fixture replaces that suffix with the step number on exit 1. Contents, modes, missing files and pre-existing paths still participate in the comparison.

To check a writer-site redistribution offline, run `python3 replay_effects.py DIRECTORY` here with a single attempt's complete `jobs.json` and timestamped `JOB_ID.log` files for the writer jobs. Use the same writer inventory as the run. The replay checks both the original eight-way and current two-way assignments against the selected writers, baseline site counts, per-format recoveries and summaries. Exit 1 flags a failed job or incomplete recovery; exit 2 flags missing or inconsistent evidence. The model adds the observed median non-trial time to each new job. It excludes queue time and the unchanged build. It cannot establish that two different revisions exercise identical syscalls.

Pushes to `fori-ci/mixed-series-*` run only series on Linux (170 seeds per kind). The `mixed-effects-*`, `mixed-io-*` and `mixed-sequence-*` branches select writer sites, I/O errors and sequence interruptions respectively. Other `fori-ci/mixed**` pushes run races and kills on Linux and macOS for all four kinds, reftable first. Linux defaults to ARM64. When `FORI_LINUX_X64` is set, races, kills and series run all four kinds on x64 and repeat SHA-256/reftable on ARM64.

The ARM layout reserves two of four concurrent machines for macOS and one
for ARM writer shards 0, 1 and 3. The fourth runs the standalone x64 volume
check, then ARM shards 2, 4 and 5. Both ARM queues require a successful
Linux build. A volume failure stays red but releases its slot; it does not
suppress the second queue. A delayed volume can delay those three shards.
Neither ARM queue waits for the other or for macOS.

Run `python3 replay_arm_io.py DIRECTORY` with the saved `jobs.json` from a
mixed I/O run to compare the two layouts. The observed Linux tail runs from
ARM build completion through the last ARM writer or x64 volume completion.
The model keeps the observed volume delay and each writer job duration,
but assumes no new queue waits. It excludes macOS and is not a prediction
of total workflow time. Exit 1 means a measured job failed. Exit 2 means
the sample cannot be timed, including pending or interrupted jobs. Check
`io_assignments.py` separately for complete artifacts.

For a run using the current split and named steps, add `--split FULL_HEAD_SHA`
and use a directory named by the numeric run ID. The reader checks both
single-slot queues in actual pickup order. `delay` is the time the second
queue waits for volume completion after the ARM build. `idle` sums the
remaining gaps before the next job starts, not the time all pending rows
spent behind earlier jobs. `trials`, `publish` and `other` divide execution
seconds. The sum of these five fields is the queue tail. Gaps can include
orchestration and assignment latency; they do not establish provider downtime.
Failed trials with successful publication still count and stay red. Do not
use split attribution on earlier serial runs or another partition.

To investigate a fast or slow ARM shard, add `--workload` to `--split
FULL_HEAD_SHA`. Use the writer plan from the tested revision and save
`artifacts.json` and all six numbered ARM ZIPs alongside `jobs.json`.
The reader checks the digest, log inventory, ordered writer baselines and
summary for every format before printing rates. A missing ZIP, failed
baseline, inconsistent trial or changed selection makes the workload
comparison unavailable (exit 2). Job timing alone still works without
these files. Failed injections stay in the denominator and the job verdict
stays red (exit 1).

`approx-seconds` uses the gaps between final log modifications, starting
with the end of `durability.log` and following the workflow's serial format
order, not ZIP member order. ZIP times have two-second resolution and no
time zone. Use them only when they fit the UTC trial and the last log ends
within two seconds of trial completion. Gaps include process startup,
controls and cleanup. `relative-ms/planned` divides the group's time per
planned trial by that of the opposite hash with the same backend and
ordered writers. A ratio below one indicates less time per planned trial,
not fewer failures or a faster CPU. The actual injection sites can differ.
Use the separate site, durability and retirement reviews for coverage.

If the Mac build was cancelled before fan-out, the jobs response can include
a single cancelled matrix expression instead of numbered jobs. The readers
report this unassigned row without giving it any shard or time. Its creation
and start must coincide. Completion can match that instant or precede it by
one second, as seen in the cancelled matrices for runs 52749984632 and
52761800335. There must be no runner, labels or steps. ARM review can still
proceed. Mac coverage remains missing and the full handoff cannot
pass. A conflicting Mac assignment or archive is not a valid substitute.

Run 52869671843 also left an unexpanded Linux matrix. Both Linux groups use
the same job name. Attribute it to the post-volume group only if the x64 volume
job was cancelled, all initial ARM shards were assigned, and no deferred shard
has an owner, manifest entry or local ZIP. Apply the same no-runner and timing
checks. The deferred shards remain missing.

The `mixed-io-*` volume check needs Linux x64. When Linux writers use ARM, the volume job builds its own x64 client alongside the native producers. When they use x64, the volume is listed first in the single-slot Linux matrix to avoid waiting behind all six writer shards. Matrix order is a scheduling preference, not proof of pickup. Check actual job starts.

The Mac I/O matrix runs 24 numbered shards in 12 jobs. The planner pairs
long and short shards by measured trial time. Each runs its own controls,
including a durability partition for shards 0–5, and uploads its original
`writer-errors-macos-26-N` archive before continuing. A failed first step
or upload does not suppress the second shard after successful client setup.
A lost runner can still leave an incomplete pair. Each trial first reserves
its own directory in the runner's temporary area and publishes only from
that directory. A failed reservation has no upload path. Never substitute
checkout logs, the other trial's directory or an archive from a retry.
Partial logs from a failed trial still help locate the first missing site.

Use `python3 io_assignments.py DIRECTORY` before attributing a writer error
to a job. Supply one run's complete `jobs.json` and `artifacts.json` API
responses and the cached `writer-errors-*.zip` files. Use the matching
shard layout. Job and artifact order are unrelated: `writer errors OS N`
owns `writer-errors-OS-N`, and `writer errors macos-26 N and M` owns both
numbered Mac archives. New trial and upload steps name their own shard;
older jobs show only their combined status. On named runs, the checker
requires trial then publication, in primary then peer order. The volume
row must show successful kernel, add, commit and stash steps in that order
before publication; the shared matrix skips its numbered writer step.
The four steps share a fresh log directory but not a filesystem. Each must
add output even when a previous step has already written to `blobs.log`.

The report checks run and head, unique ownership and each available ZIP
digest. It refuses reruns because the manifest has no per-artifact attempt.
A verified ZIP beside a queued job suggests stale metadata, not a pass.
Exit 1 requests review of incomplete or unsuccessful assignments. Exit 2
indicates invalid or ambiguous input. Exit 0 checks the handoff only, not
the writer receipts, durability or recovery verdicts.

For the expanded retirement suite, check each numbered matrix separately:

```sh
python3 io_platform.py DIRECTORY ubuntu-24.04-arm FULL_HEAD_SHA --require-writer-evidence
python3 io_platform.py DIRECTORY macos-26 FULL_HEAD_SHA --require-writer-evidence
```

Use `ubuntu-24.04` instead of ARM for a numbered x64 matrix. Use the tested
revision's `mixed_jobs.py` and `writers.py`: the head argument checks the
saved metadata, not your local source tree. The native matrix may finish
before the other platform has any assigned jobs. This check requires its
own named trial and publish steps, the planned Mac pairings, matching ZIP
digests and byte lengths, exact per-format baseline order and trial totals.
Use the original artifact manifest with integer `size_in_bytes`. The reader
checks size and digest on the open file used to read the ZIP, even when a
cache refresh replaces its path. It excludes the
standalone x64 volume and the other platform. Run the full assignment check
as well once all metadata is available.

For shards 0–5 the platform reader checks the [durability partitions](#review-durability-traces)
inside the same verified ZIP. `durability=284/284` counts complete partitions;
`assigned=284/284` also requires a completed, assigned job with a completed
trial and successful publication. A failed writer can retain its complete
durability evidence, but not a successful handoff. A traceback or interrupted
partition contributes no rows. The ordinary trial and retirement totals remain
visible even when the partition is invalid. A missing or duplicate member
is an inventory error.

The 36 retirement selections are nine writers in four formats per platform.
The report counts distinct `verified retirement` lines, not ordinary retry
successes. Older layouts without the additional commit and stash probes
will remain incomplete. In addition to eight merge-driver retirement labels,
require four separate `verified merge cleanup without replay` lines, one
per stage suffix and error combination.
`--require-writer-evidence` adds two checks on the same verified archive:

- `writer-evidence` counts shards whose ordinary site receipts match the
  recorded targets in order and whose retirement checks are complete. Require
  6/6 on Linux or 24/24 on macOS. Matching summary totals are not enough.
- `ordered-retirements` requires 36/36 exact selections, including the
  [migration reservation](#review-retirement-probes). An older log with all
  32 retirement markers but no post-switch close cannot pass that selection.

A rejected shard cannot count as a successful handoff. Its independently
assigned durability partition can still count. A reconciled log can contain
failed or classified trials; neither is a pass. Check the other recovery
reports separately for peer contents, linked damage and compensation.

Omit the flag only for an inventory and reported-outcome check, including
older runs. Exit 0 covers the requested checks, exit 1 indicates missing,
failed or incomplete evidence, and exit 2 indicates invalid inputs.

Run `python3 replay_io.py DIRECTORY` here on the tested revision with the
24 Mac ZIP files from one attempt. It checks log names, baseline order and
writer totals against that revision's plan. Both Mac replay and ARM workload
replay require the exact durability rows before using the archive. Exit 1
requests review of failed baselines or trials; exit 2 indicates missing or
inconsistent evidence. Mac replay does not verify job outcomes or artifact
provenance. Check those separately, along with Linux and volume results.

Inspect `writer-errors-ubuntu-24.04-volume` separately from the numbered writer archives. `volume.log` covers kernel ENOSPC and `blobs.log` covers add, commit and stash. Each step uses a fresh private loop filesystem. A failed step leaves the job red but does not suppress later trials after successful setup. Require all four outcomes and actual recovery records; a partial archive is not a pass. Keep the volume checks on CI machines, not a local worktree or a shared filesystem.

Race and interruption jobs share one regular release per selected platform. On Linux, selecting the SHA-256/reftable race also starts `stopped-*-tools` in parallel. Only that race downloads `stopped.tar` for the stopped-stash checkpoint. It must pass the loader probe; the dynamic executable never replaces the release used by the timed seeds or interruptions. macOS uses its native release for both. Interruption jobs need only `writer-*-tools` and can start before the checkpoint build finishes.

If a whole platform is missing receipts, check its `writer-*-tools` job first.
The two timed seeds need a verified release client, Linux tracing tools where
applicable, fresh evidence directories and successful shared controls.
A missing checkpoint artifact fails the affected race rather than falling
back to the static executable. Check `stopped.jsonl` in the seed 2002 archive
separately from the timed receipts.

Each seed runs in new disposable repositories. The packed seed (2002) requires
the stopped checkpoint on SHA-256/reftable. The ordinary seed (2001) can still
run after a failed checkpoint, packed trial, receipt check or upload. Such a
failure keeps the job red. Inspect both `Trial concurrent seed` steps and
both publications: an archive may contain only failure diagnostics. Each
ten-minute trial has a 25-minute step limit. Job cancellation, runner loss or
the shared 60-minute timeout can still prevent later evidence.

Dispatch `fori-mixed.yml` with `part` set to `races`, `kills`, `series`, `all` (those three), `sequence` or `effects`. `systems` and `kinds` accept space-separated runner labels and kind names; empty means all three systems and all four kinds. `seeds` is the series count per kind on each chosen system, starting at zero. The default 170 creates 36 series jobs across the full matrix. Each race job runs seeds 2002 and 2001 for ten minutes each with separate artifacts. Each interruption job requests 250 recovered kills.

Each series job runs up to 60 independent seeds with four workers. Seeds with historically long reductions start first. As soon as a worker finishes, it takes another seed. A failed seed fails the job without stopping later seeds. The artifact still identifies the original range, not the first seed to start. `series-N.log` now covers just seed N. `run.log` includes per-seed exit status and elapsed time including reductions, then the individual logs in seed order. Look for `reducing` to identify the command, step, field and checkpoint path, then the before/after step counts and reduction time.

To check downloaded push archives, run `python3 tests/compat/replay_series.py --x64 DIRECTORY` from `crates/fori`. Omit `--x64` for an ARM-only push. Keep one run per directory. The script requires all expected seed summaries, full history names and reduction witnesses. It reports differences, not a pass verdict on the comparisons. It models both schedules using recorded trial and reduction times, excluding startup, artifact transfer and queueing. Compare the same run's job timestamps separately for actual savings.

```bash
d=crates/fori/tests/compat
args=(--upstream .work/upstream-install --fori "$FORI_BINARY" --kind sha256-reftable)
python3 "$d/sequences.py" "${args[@]}" --seed 41 --steps 100 --artifacts "$TMPDIR/failures"
python3 "$d/concurrent_mixed.py" "${args[@]}" --seconds 300 --log "$TMPDIR/receipts.jsonl"
python3 "$d/faults.py" "${args[@]}" --sample 50 --seed 41
```

Add `--controls` to each invocation to run the five deliberate losses instead. The sequence controls check the command recipes against the current dispatch table and require every registered command to be scheduled on both clients across seeds 0–169 at 100 steps. The quilt dry run reads a real patch series outside the worktree. `filter-branch` uses the disposable fixture with its warning suppressed; its progress observer validates positions and totals while ignoring elapsed-time estimates. `--count` runs consecutive seeds; a short smoke test can lower `--steps`. Each step includes its original timestamp, worktree, edit, client and arguments. An explicit unsupported refusal is counted separately and must leave the fixture unchanged before upstream can perform the step.

For short, write-heavy, all-upstream versus all-candidate pairs, run:

```bash
python3 "$d/sequences.py" --writes --upstream .work/upstream-install --fori "$FORI_BINARY" \
  --seed 0 --count 20 --jsonl "$TMPDIR/write-sequences.jsonl" --fail-on-difference
```

This runs 15–40 steps per seed per backend (override with `--kinds`). Add `--wide` for submodules, alternating linked worktrees, clean/smudge and process filters, CRLF, rerere, hooks, rename/delete conflicts, rebase exec/update-refs, and local shallow and promisor clones. Each pair has separate worktrees and local bare remotes. The observer compares worktree bytes/modes, logical index entries, refs and ordered reflogs, stopped-operation files, strict fsck, and command output with fixture paths normalized. Re-run the reported seed to reproduce a workload. `--shrink` caps reduction work; `--exact-attempts` caps the exhaustive search after chunk reduction. A witness is marked `shortest` only if shorter subsequences retaining the triggering step were ruled out; otherwise it is `1-minimal`.

The proposed `fori-sequences.yml` uses eight shards on the configured ARM runner (or `ubuntu-24.04-arm`). Two disjoint ranges of 150 seeds cover each backend, starting at 300 times the run number. It builds the clients once, verifies the same-run archive on each shard, and retains raw results and reduced cases even when replay reports differences.

### Replaying a difference

The first discrepancy saves the original failing prefix (`*.full.json`) and a deletion-minimal replay (`*.json`). Use `--replay FILE` **only with trusted scenarios**: these contain commands and filesystem edits. Shrinking tries short suffixes and chunk deletions down to one step. It checkpoints each reduction and preserves the failing step number, comparison field and affected state key. The oracle is printed first. Each run records every completed step in `KIND-SEED.full.refs.jsonl.gz` under `--artifacts` (default `mixed-failures`; for `--replay` specify an output directory to record). Each JSON line contains the step and both `oracle` and `mixed` ref maps, backing records including linked HEADs, reflogs and stash, and decoded reftable records. Each side also records `index_times` before and after the command in the active worktree. Index file ctime and mtime are [seconds, nanoseconds]. Each entry's `cached` and `disk` arrays contain ctime and mtime seconds/nanoseconds, device and inode, in that order. These raw observations diagnose clock-boundary failures and are not compared across fixtures.

### Clock and storage comparisons

Before `mv a`, both fixtures wait out the source ctime second. Before `commit -am`, both wait out `a`’s mtime second so that staging freshly written conflict markers does not make only one index racy. Paired `stash push`, `stash pop`, `cherry-pick` and `revert` runs start early in a second to reduce asymmetric racy-index cutoffs. `blame` and `annotate` also start early because uncommitted lines use wall time. Before collection, loose files and regular packs receive paired input timestamps; existing cruft ages are never rewritten. After successful `stash pop`, the final barrier can rebuild a stale commit graph only for matching missing IDs from the popped worktree, index or untracked commits, never the branch parent. Both sides must pass graph validation, renewed state comparison and strict fsck. The reduced witness has a separate `KIND-SEED.refs.jsonl.gz`. Object-set differences include both sides' object type, reachability from refs, reflogs or index, and exact ref tips. A valid cache-tree row where only upstream invalidated it is accepted only after independently reconstructing the tree from index entries and checking its ID and stored object. The reverse direction remains a difference. Successful `fsck` and `fsck-objects` output consisting solely of dangling-object lines is compared as a multiset. Series give `prune -n` both clients' identical active `AUTO_MERGE` tips, including linked worktrees, and compare stdout exactly. Histories record these extra arguments as `prune_tips`. A separate plain `prune -n` control checks that fori protects exactly the conflict tree and its otherwise unreachable blob, not an unrelated loose object. For a successful `bundle create ../bundleN --all` on both sides, only that output file is eligible for the bundle observer. It validates the pack records and compares exact headers and the object inventory obtained by upstream verification and a fresh fetch. Pack order and delta selection may differ; later changes invalidate the comparison. `merge-index` runs in the resolution worktree to avoid embedding random temporary path labels from an unrelated unfinished merge. Clone and init share the upstream installation's template directory when available.

Pack output is verified by upstream and compared by object IDs, not encoding. A complete server-info pack list must name exactly the indexed packs on disk. A strict subset (for example after `index-pack`) retains each verified advertised pack's object IDs and cannot compare equal to a complete list. An unchanged, formerly complete list keeps its unordered comparison; rewritten subsets are compared in listing order. Sequence sidecars referring to differently encoded packs require upstream pack verification and matching pack, index and filename checksums. Cruft sidecars retain every age in object ID order, pack grouping and mode. For a v1 multi-pack index with disjoint members the harness rebuilds the full file from the verified indexes, including pack selectors and offsets, and requires upstream verification before comparing groups of object IDs. Unknown or malformed sidecars remain byte comparisons. A different interleaving of background maintenance can make a failure non-reproducible.

Check each ten-minute concurrent CI artifact separately with `python3 "$d/mixed_receipts.py" concurrent-ubuntu-24.04-arm-sha256-reftable-seed-2002.zip sha256-reftable 2002` or replace the ZIP with its directory. The checker reads `receipts.jsonl` once and reconciles the operations per epoch, successful receipts, stash cuts, elapsed time, delays and client exit counts with `run.log`. The depth, deepen and unshallow prelude must complete before the first epoch. Each epoch must include both distinct `add` targets and both clients. Its fetch must target the tip frozen before that epoch's concurrent commit. Traced runs need a reached delay, not just an injection request. At least one pair of calls must overlap in time. This is not proof that the writes raced at a particular syscall. A stash acknowledged before a failed reset is counted separately. Seed 2002 on SHA-256 reftable also needs all four ordered `stopped.jsonl` records. The final `verified` line follows the live state checks and cleanup. Older logs, truncated runs and short local probes cannot establish completion. This check does not replace live repository inspection. Check the workflow revision and artifact digest before comparing runs.

For interrupted writers use `python3 "$d/mixed_receipts.py" interrupted-ubuntu-24.04-arm-sha1-files-seed-3001.zip sha1-files 3001`. The checker matches each numbered trial to its actual kill site, including the parked checkpoint when interposed. It reconciles retries and per-command counts before accepting 250 recoveries. Do not add these recoveries to concurrent writer receipts.

`concurrent_mixed.py --pack-race` (CI seed 2002) starts with packed history, adds cruft and duplicate objects, and alternates collector pairs with full collisions: fori gc, repack, prune-packed and maintenance alongside the usual writers. In both race modes the single upstream collector alternates between repack and gc. Linux traces collector file calls during the full collision. On failure, the directory beside the log with suffix `.failure` preserves the latest traces, both repositories' refs, reflogs, indexes, pack inventory and upstream checks.

The race log records start/end, command, output, exit, collector pack inventories and expected writer results. Only successful writers receive credit. Branch names and staged paths are unique; the linked recording branch advances by commits with predictable parents, trees, authors and dates. A second linked worktree pushes stashes with independently predicted index and worktree commit IDs. A third races `drop` or `pop` against that push. Each cut must name the old or racing tip consistent with the observed timing, and pop must restore that exact edit. Each barrier checks the remaining stack in order and retains surviving pushes under separate refs. A simultaneous `reflog delete --rewrite --updateref` at position 1 races an append to a separate branch. The appended tip must survive; the log must reflect one legal ordering of the two actions. A graph refresh before strict fsck is allowed only when every missing graph member is an explicitly dropped stash or its index commit and all other lookups and diagnostics are accounted for. A `Saved` acknowledgement followed by a failed reset still requires publication, all prior stash reflog entries and a consistent worktree and index. It does not count as a successful exit. Each epoch pushes a fresh peer tip and fetches a frozen tip of the recording branch. Linux records whether the selected delayed calls were reached; `faults.py --sample N` also traces file and descriptor calls, selecting a syscall occurrence from a successful baseline, including reads. To interrupt another driver, use e.g. `--sample 10 --recipe 'add -A'` with an exact invocation from `mixed_steps.py`. This runs in a linked worktree with a protected stage in the main worktree. Linux alternates sampling mutation sites and all file/descriptor calls. Repeat a logged injection with `--command commit --site renameat:1` (substitute the recorded command, syscall and occurrence) instead of `--sample`. A peer lock must survive the kill unchanged. Linked add and commit edits must survive in the worktree; a reset by stash must have published the edit with the original parent. On macOS (also with `--interpose` on Linux), `--sample` uses the overlap tracer to count calls in a fresh fixture, then parks the writer with SIGSTOP at the selected occurrence of a file operation, including immediately before or after publication. The parent observes the stop before sending SIGKILL to the writer’s process group. Every hit needs a matching checkpoint record, an observed stop and the terminal signal. The run lists counts by command, operation and occurrence. A miss is logged separately; after five misses retries use the full trace, with at most ten attempts per sample. Only actual kills with successful recovery count toward N. A missed explicit `--site` fails. Recovery checks a protected branch and stage before and after an upstream continuation.
