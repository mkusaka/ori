# Resume fori on a fresh clone

Start at the repository root on macOS or Linux. Read [HANDOFF.md](HANDOFF.md) before testing. Use disposable repositories: [the latest repairs](STATUS.md#open-safety-problems) are not confirmed on Linux yet.

## Check Shift-JIS before sharing a worktree

From the repository root, run `python3 -B compat/upstream/mac_iconv.py "$FORI_GIT"` and repeat with `"$FORI"` in place of `"$FORI_GIT"`. Use the paths to the two executables you intend to use. The probe makes a temporary SHA-1 repository, writes the attributed byte pair `81 5c` through `hash-object` and reads the stored blob. It expects UTF-8 `e28095` (U+2015), the mapping used by fori. A result of `e28094` (U+2014) means that Git and fori would stage different contents. Use one writer for those paths. Passing this one probe does not establish agreement for all input.

For the separate macOS gitcore comparison, run `python3 -B compat/upstream/mac_iconv.py "$FORI_GIT" --system` with its system-linked Git. Expect U+2014 and a passing `gitcore::files conversion_encoding`. Do not use `--system` for the fori comparison.

## Check the build and saved results

For saved hour runs, [check the hosted handoffs](ci/README.md#check-hosted-arm-handoffs-offline) with `--require-samples` on each platform. A matching client hash alone cannot show that every planned operation finished. An older hour summary may label `rev-list --count` as Asked by tools. Treat it as a diagnostic only. For that group, [verify the six tool measurements](ci/README.md#verify-the-asked-by-tools-measurements) on both platforms before reading the [DESIGN batch](bench/README.md#complete-revision) results.

For a rename timestamp difference, run `python3 -B crates/fori/tests/compat/controls.py --upstream "$FORI_GIT"`. The paired runner waits past the cached change-time second before `mv` when the file's modification second still matches. It compares each index with its own worktree, including nanoseconds. Do not round timestamps or replace a stale value with a match.

Before running the mixed I/O tests, check both binaries in one invocation from `crates/fori`: `cargo check --locked -p fori -p fori-net --bins --features fori-net/plain-http`. Separate builds missed a type error in `prune` that appeared only with the combined dependency graph. This checks types, not the Linux release link or the runtime interception of writes.

Save each joined report and all its original parts: two per format for [Git controls](ci/README.md#join-git-self-comparisons) and [native Linux ARM](ci/README.md#join-native-linux-arm-comparisons), three for [native macOS](ci/README.md#join-native-macos-comparisons). Check the whole registry, not the sum of the counts. A missing part is incomplete even when the other parts pass.

For the direct `fori` workflow on `main`, add `--main` to the saved comparison or overlap review. Do not use `--against-self` there: the workflow skips that control on `main`. A failed writer log still leaves the independent damage report available for diagnosis, not a passing overlap result.

For a [cached branch check](tests/compat/README.md#verify-a-saved-branch-check), run `python3 -B crates/fori/tests/compat/check_results.py RUN_ID ubuntu-24.04-arm sha1-files --head FULL_SHA` from the tested revision. Use `self` instead of the platform for Git self-comparisons. Replace `sha1-files` with `all` to review all four formats even if one fails. On a Linux native comparison, add `--against-self` to check both assignments together and detect lost commands, changed fsck exits and new unsupported operations. For a comparison with the five diff usage scenarios and raw diagnostic receipts, add `--require-diff-usage` to check all 82 paired commands, including 58 exit-129 diagnostics. For revisions with `child_push_exits`, add `--require-child-push` to verify all 41 recursive push outcomes. For revisions with `group_push_exits`, add `--require-group-push` for all 29 group lease and signing cases. For revisions with `flush_exits`, add `--require-flush-exits` to check all 13 commandless push and send-pack outcomes. Omit the format and comparison flags to verify the overlap job and its archive together. A successful review covers only the selected jobs.

For saved GC results, run `python3 -B crates/fori/tests/compat/gc_results.py RUN_ID ubuntu-24.04-arm --head FULL_SHA` at the tested revision. Check 189 publication prefixes per hash separately from the late write comparisons. Keep the [four GC classifications](tests/compat/README.md#check-gc-expiry-before-retry) and the three persistent `merge-driver` refusals separate from passes. A successful upload is not a successful retry. Use `macos-26` only for the corresponding paired Mac shards.

For [private-volume recovery](tests/compat/README.md#verify-private-volume-recovery), run `python3 -B crates/fori/tests/compat/volume_results.py RUN_ID --head FULL_SHA` from the tested revision. Inspect each client's initial and retry statuses. A failed Git control keeps the group red even when fori recovers. Report a separately verified `Git retry refused` outcome apart from successful retries. Older logs with only `retry 0 {}` cannot establish both results. For a failed group, read `all initial/retry statuses` in `volume.log` alongside the `volume refusal` diagnostics. Those rows describe the failure; they do not count as a pass.

For a recursive submodule update difference, [inspect the parent tables](tests/compat/README.md#inspect-recursive-update-tables) in `run.json`. The first differing filename alone cannot distinguish a changed reference from a different compaction decision.

For implicit helper clone selection, check `import-guess.txt`. Check direct HEAD inference with exact or mixed private mappings in `import-exact-guess.txt`, including all eight private peer retries. For exact mappings, distinguish one mapping (`import-exact.txt`), explicit selection from several (`import-exact-set.txt`) and default selection (`import-exact-default.txt`). For mixed exact and wildcard mappings, check the branch and tag groups separately in `import-mixed.txt`. For pushes, check `helper-push-options.txt`, `export-options.txt` and `export-shared.txt` separately. A direct push does not exercise export or its tracking updates.

For explicit helper clone selection, review `import-unknown.txt`, `import-revision.txt`, `import-local-revision.txt`, `import-direct-head.txt` and `import-unresolved-head.txt` separately on Linux. Each log starts with the Git control for both hashes. The candidate must also pass the refusal and retry checks. Older archives without these logs provide no evidence for these checks.

Check the release client's [damaged repositories](tests/compat/README.md#check-damaged-repositories) separately from the dynamic checkpoint logs. Use `damage_results.py ARCHIVE.zip --seed FIRST` from `tests/compat` with the workflow run number times 100,000. Require six distinct commands per seed and the matching findings, even when the summary reports no crashes.

For comparison archives with raw browser exits, use `check_results.py --require-reader-exits`. For overlap archives with separate table replacement and rollback controls, use `--require-table-replacement`. [Check which receipts the tested revision writes](tests/compat/README.md#verify-a-saved-branch-check) before applying either requirement.

For new overlap archives, run `python3 -B crates/fori/tests/compat/overlap_results.py ARCHIVE.zip` at the tested revision. Check the workflow result separately. The pair summary does not cover path writers, transport interruptions, stopped branches, reference pairs or trace controls. Require 49 logs for Linux. Check `push-dry.txt` for 12 previews and 12 live atomic boundaries. Require eight final and eight intermediate refusals in `push-atomic.txt`. Check `push-exit.txt` for eight competing tracking edits, 20 invalid reports after publication and 34 hook configuration checks with retries. Review the 48 paired `--require-push-destinations` cases separately. In `push-includes.txt` check 28 revocations, eight recursive publication boundaries and 28 discovery checks separately from the paired `--require-includes-exits` comparisons. Check `push-leases.txt` for 48 later-destination lease checks in two formats, including 24 custom source changes. Check `push-groups.txt` for four signing conflicts followed by successful pushes with certificates on both receivers. Check [receiver shutdown](tests/compat/README.md#check-receiver-shutdown) in `ssh-push.txt` and `receive-close.txt` separately from all eight ordered receipts in `push-signing.txt` and 24 failed previews in `push-capabilities.txt`. For a verified macOS job pass `--runner-os macOS` and require the eleven shared logs. On both systems check `helper-archive.txt` for route selection, refused sessions, preserved peer edits and a clean retry. Use `--require-folded` with either overlap reader to require both files-backend alias protections in `names-stopped.txt` and all five checkout checks in `switch-stopped.txt` and `checkout-publication.txt`. A complete `SKIP distinct names` set passes ordinary review but does not test case folding. On Linux, also check the 28 Linux-only [helper logs](tests/compat/README.md#check-helper-transfers) for ordered Git and native pairs, refusals and retries. In `clone-recursive.txt`, check both backends for all 22 hook and destination trials with retries. Transport interruptions alone do not exercise a peer replacing the checkout. Review `trace-gates.txt` separately. Require 21 controls after the two injected failures, 24 with `--require-publication-drafts recovery` on revisions with the recovery and packed draft gates, or 25 with `--require-publication-drafts locks` after direct lock checks land. `storage-closes.txt` must record 12 Git baselines and 108 native error and retry checks. A build, a baseline or a successful retry on its own does not establish what survived the first error. Compare each path schedule with its announced stop count and require the individual destination changes before the worktree retirement summaries. Earlier archives lack some of these records.

For [sequence interruptions](tests/compat/README.md#mixed-schedules), compare complete runs with `python3 -B crates/fori/tests/compat/sequence_results.py RUN_ID --before OLD_RUN_ID`. Add `--details` to inspect lost or new actions and distinguish successful recoveries from matching refusals at the same write. Check `coverage` even when all 48 traces are present. Use `--require-guards` for both the comparison and `replay_sequence_jobs.py --workload` when the current producer emits native guard receipts. Review both producer steps for every case and format, including all four native detach trials. A successful stash test does not cover the rebase redirect check. Verify which controls the tested revision runs before it prints the guard receipt. For producers that print `PASS replay evidence`, use `--require-replay` on both readers. Each native detach trial must report the reset, draft, manual and modify-delete checks in both orders before the original guard. When the producer also prints `PASS ambiguous replay refusals`, use `--require-ambiguous` instead. It requires both receipts before the guard, including cherry-pick and revert in both orders. Earlier archives, including `5ea85bf2`, lack these separate receipts; inspect the tested code before attributing coverage. Review `previously successful, now only Git succeeds` even when every difference is classified.

For runs that report `filter-branch published with its backup`, add `--require-filter-recovery` to `io_delta.py --require-plan PLATFORM`. Use the [saved filter schedule](tests/compat/README.md#check-saved-filter-recovery) for that platform. A verified backup and successful maintenance do not mean that repeating the rewrite succeeded.

Compare saved writer-error archives with `python3 -B crates/fori/tests/compat/io_delta.py BEFORE AFTER`. At the later revision, use `--require-plan ubuntu-24.04-arm` to check its full ARM writer assignment and `--details` to include new and unchanged positive receipts. For partial archives with `site targets`, use `--require-targets` instead of requiring the whole plan. Each write needs both a persistent full disk and two one-shot errors. [Review lost receipts](tests/compat/README.md#compare-writer-io-failures) even if both summaries are green. Match each directory to its tested revision and verify all expected shards independently. A vanished failure without an exact positive site receipt is not a confirmed repair. For new native push logs, also [verify the receiver and tracking evidence](tests/compat/README.md#audit-saved-push-faults) with `push_results.py AFTER PLATFORM`.

For [durability traces](tests/compat/README.md#review-durability-traces), run `python3 -B crates/fori/tests/compat/durability_results.py RUN_DIRECTORY ubuntu-24.04-arm` and repeat for `macos-26`. Expect 284 rows per platform, independently of the ordinary writer totals. Use `io_platform.py RUN_DIRECTORY PLATFORM FULL_HEAD_SHA --require-writer-evidence` from `crates/fori/tests/compat` for runs with migration reservations. Require all six Linux or 24 Mac archives and `ordered-retirements=36/36`. The inventory alone does not verify individual targets or retirement order. Require both `durability=284/284` and `assigned=284/284`; a nonempty log can contain only a traceback.

For [linked reftable updates](tests/compat/README.md#review-linked-reftable-updates), run `python3 -B crates/fori/tests/compat/linked_results.py RUN_DIRECTORY ubuntu-24.04-arm` and repeat for `macos-26`. Check both publication orders and both hashes before counting any repair.

For native mixed-I/O runs, check [retirement receipts](tests/compat/README.md#review-retirement-probes) per platform. Run `python3 -B crates/fori/tests/compat/retirement_results.py RUN_DIRECTORY ubuntu-24.04-arm` and repeat with `macos-26`. Keep missing probes separate from failed ordinary retries. For runs containing `868d9299`, add `--require-migration-reservation` to verify the close after the config rename. When comparing runs across `d587146b`, also use `io_delta.py BEFORE AFTER --require-plan PLATFORM --require-lost-found-transition`. Inspect the lost rename rows even if both exclusive-link schedules pass.

For upkeep recovery, run `python3 -B crates/fori/tests/compat/recovery_results.py RUN_DIRECTORY FULL_COMMIT` with the [saved jobs and logs](tests/compat/README.md#review-upkeep-recovery). Check the separate late GC and expiry steps even when all twenty command comparisons pass.

## Build and smoke test

Use Bash, Python, rustup and native build tools. Match the [CI toolchain](../../.github/workflows/fori.yml). Run Cargo inside `crates/fori` so it reads the [target configuration](.cargo/config.toml).

```bash
set -e
export RUSTUP_TOOLCHAIN=1.100.1
rustup toolchain install "$RUSTUP_TOOLCHAIN" --component rustfmt,clippy
cd crates/fori
python3 check_commands.py
python3 ci/check.py
cargo fmt --all --check
cargo build --locked -p fori
host=$(rustc -vV | awk '/^host:/ {print $2}')
export FORI_BINARY="$PWD/target/$host/debug/fori"
"$FORI_BINARY" version
```

Set `FORI_GIT` to the absolute path of the [pinned Git executable](../../compat/upstream/BASE) (Git 2.98.0). For a source build see [dependencies](ci/upstream.sh) and the [build script](../../compat/upstream/build.sh). On macOS run `bash compat/upstream/build.sh --fori` from the repository root in a separate `ORI_WORK` directory. Without `--fori`, the build targets the system Shift-JIS mapping used by gitcore. Keep the same shell.

```bash
"$FORI_GIT" version
python3 tests/compat/run.py --upstream "$FORI_GIT" --fori "$FORI_BINARY" --filter '^first$'
```

To audit a single comparison artifact, check out the tested revision and use its scenario selection. For example, run `python3 tests/compat/results.py upstream-self-sha1-files.zip sha1-files --self-test` for a full Git self-comparison. Older reports without paired command counts cannot establish coverage. A `not exercised` row is not a pass.

Check each [hash and reference combination](tests/compat/run.py). See [BUILD.md](BUILD.md) for the HTTP and TLS helpers and dynamic builds for Linux interposition. Run Clippy and focused tests for affected packages. Leave long mixed runs and benchmarks to CI.

## CI backlog

For [full main Proofs runs](ci/README.md#check-a-full-main-proofs-run), use `python3 -B crates/fori/ci/proof_results.py RUN_ID --head COMMIT` on the tested checkout. Distinguish a queued share, a failed trial, a missing upload and a missing local ZIP before deciding what needs another run.

Start with [finished jobs and their commits](STATUS.md#finished-ci-evidence). Check each job, not just the overall run. Match the commit, system, repository format, seed and test selection before comparing results.

- [Mixed writers](../../.github/workflows/fori-mixed.yml): use `21692056` (run `52529389179`) as the complete comparison for seeds 2002 and 2001. Run `52602335097` at `766b2f8e` adds Linux x64. Compare only matching platform, format and seed, not aggregate throughput across different matrices. Check receipts, object connectivity and the forced stash overlap. Check that both seed archives exist: macOS job `162586056659` on `cb29f51a` ran out of time during the second seed.
- [Sequence interruptions](../../.github/workflows/fori-mixed.yml): in run `52602593411` at `766b2f8e`, SHA-1/reftable cherry-pick passed with fori as producer (`162773447561`) but failed with Git as producer (`162773447694`). Run `52617250460` at `eb607d4a` still had 971 unclassified results, including eight `MERGE_MSG.lock` differences on skip. Compare the same producer, format, phase, write site, injected error and recovery action. Recovery results list Git first in both directions.
- [Writer injection](tests/compat/writers.py): on Linux check the Git helper and template installation before interpreting results. In job `162738205760` Git reported the pinned version but could not run `submodule`. At `766b2f8e`, job `162777684442` recovered all migration sites but missed `merge-driver` at `openat` 110. Check the writable open between the index and `AUTO_MERGE` writes, not just the syscall number.
- [Integration](../../.github/workflows/fori-branches.yml) and [upstream tests](../../.github/workflows/fori-official.yml): check the [repaired cases](STATUS.md#safety-repairs) together and compare by script, format and TAP number, not part. Run `52617205630` used 14 parts instead of 37. Check both plans and all wrapper alerts. Neither an absent case nor an explicit fallback counts as a native pass. Keep random series and performance results separate from safety checks.

For a mixed writer run, verify the producer jobs before counting trials. Check each [receipt archive](tests/compat/README.md) with `python3 tests/compat/mixed_receipts.py ARCHIVE KIND SEED`. Seeds 2002 and 2001 run concurrently competing writers in separate trials. Seed 3001 measures recovery from interruption, not concurrent acknowledgments. A partial upload can help diagnose a failure but cannot establish completion.

Inspect the matching [workflows](../../.github/workflows) and run history before choosing a fresh trigger. The default mixed push does not include writer-site injection or random series. Those use `mixed-effects-` and `mixed-series-` respectively.

```bash
gh run list --limit 50 --json databaseId,headBranch,headSha,status,conclusion
# Set RUN and JOB from the matching run and job list.
gh run view "$RUN" --json headSha,jobs
gh api --allow-escape-sequences "repos/{owner}/{repo}/actions/jobs/$JOB/logs"
```
