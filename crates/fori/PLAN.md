# Plan

[DESIGN.md](DESIGN.md#goal-fixed) sets the goal. [STATUS.md](STATUS.md) separates measurements from later changes.

For the latest full main proofs, [check every share](ci/README.md#check-a-full-main-proofs-run) and the aggregate at the same commit. A partial count with no unexpected results does not cover queued proofs or their negative controls.

Use the [local DESIGN batch](bench/README.md#complete-revision) to measure all six Asked by tools operations on the small, Go and Linux fixtures. The hour schedule's `rev-list --count` diagnostic cannot score this group. Compare Go `fetch-ssh-little` with the [warm ARM results](STATUS.md#finished-ci-evidence) on each CPU model separately. Require all ten sample inventories and client handoffs per platform before interpreting the next hour run. Keep the supplemental groups separate.

Recheck `ordinary.advice-color-default-config` in both SHA-256 reftable comparisons. Require both steps, matching cached change and modification times after `mv`, and clean final checks. The `rename-ctime` and `rename-mtime` controls must detect a one-nanosecond error even within a single second.

Recheck `submodule.status-index-flags` against Git and against the candidate on both reftable hashes. Require all eight steps and both strict fscks, not just a matching checkout. Check the other registered child scenarios for changed URLs or physical table layouts.

Compare `restore.patch-zero-exec` against Git itself with a fixed original modification time. Require the empty executable and refreshed index timestamps. Recheck `revision.empty-head-log` after expiry and `sequence.guard-checkout-auto-directory` after the checkout refusal. Require exit 128, the same recovery refs and objects, staged deletion, worktree and cached tree. Report wording separately.

Check implicit helper clones with unknown tips and explicit selections with one or several exact mappings. For default selection, verify full and single-branch clones separately. For mixed mappings, reject overlapping destinations before listing refs and require each competing private ref to survive before checkout. Check option negotiation on both direct pushes and exports. A rejected sibling must retain its previous tracking value when another target shares its source.

Check explicit helper clone selections on Linux with unknown, direct and dangling `HEAD`. Verify each [helper log](tests/compat/README.md) against Git and the candidate. Distinguish refusals before import from failed snapshots, and require the competing ref to survive before crediting the retry.

Verify commandless pushes in all four formats with `--require-flush-exits`. Compare the receiver's raw exit with `push` and `send-pack` separately. For a failure after a real update, require evidence that the receiver kept the new tip before checking the retry.

Verify remote group lease and signing policy in all four formats with `--require-group-push`. A failed mixed batch can still publish the unrelated ref. Check the receiving and tracking refs in addition to the exit. Require the four Linux group signing controls separately.

Check `--require-includes-exits` on all 56 paired commands per format (72 with discovery), including the initial refusals before an explicit or newly supported push. Require separate native evidence for discovery, revoked integration and recursive publication. Do not infer parent success from a completed child.

Use `--require-atomic-push` for 24 paired fatal exits per format. Add `--require-push-destinations` for 29 atomic URL and 19 tracking hook cases. Check the native final and intermediate receivers separately. Distinguish tracking configuration refusals before sending updates from invalid reports after publication. Measure both helper selection steps before extending either schedule.

Check `--require-lease-exits` against both assigned comparisons in each format. The 18 later destination cases must include eight paired rejections. All 14 source cases must succeed. Keep the candidate-only preflight checks separate.

Verify recursive push signing and capability exits in all four formats with `--require-child-push`. Check Linux overlap separately for eight signing receipts and 24 failed previews. A parent hook repairing the receiver must not authorize a send in the same invocation.

Before adding Linux helper scenarios, check the two step durations separately with `check_results.py --require-helper-times`. Use successful overlap jobs with complete logs. A combined duration from the older single step cannot show how much time each group needs.

Check the configured browser regressions with `--require-reader-exits --against-self` on Linux. Compare the missing and denied paths separately and require the later executable to return 17. Only require `--require-table-replacement` once the stopped branch test prints the separate rollback receipt. The seven-line log cannot distinguish a refusal after the first link from an injected failure on the second.

For stopped branch writers, require both the early link refusal and a replacement after the staging name is gone. Check the retained peer inode, contents, reflog and strict fsck. The table replacement receipt alone does not cover the later `grown_stack` checks.

Check two Linux Git control parts, two native Linux ARM parts and three native macOS parts per format against their respective joins. Require every registered scenario exactly once. Only native Linux SHA-1 files runs 4,000 configuration steps; Git controls and macOS run eight. Check each Mac job against the 45-minute target, including setup. Measure the worker pools separately before adjusting the split.

Check the [five diff usage scenarios](tests/compat/README.md#verify-a-saved-branch-check) against Git itself and the native client in all formats. Require all 58 exit-129 diagnostics to match byte for byte, including the short option errors. For Linux ARM archives, use `ubuntu-24.04-arm all --against-self --require-diff-usage` to check all eight assignments. A failed Git control leaves that format unverified even if the native job passed. Verify malformed Hg dates separately on native GNU Linux; Git self-comparisons cannot establish unchanged candidate state.

Compare new interruption runs by exact action key with [the inverse-tree checks at `6caa20f1`](https://github.com/mkusaka/ori/actions/runs/52748669921). Require separate ambiguous replay refusals and check that an unrelated edit with the same attribution cannot advance a revert. Track the 162 lost `revert --continue` successes separately from matching refusals. Verify the earlier reset and repeated manual resolution controls in each native detach trial. Keep the four `done.lock` write errors (18 with files, 19 with reftable) separate: retaining the original total does not prove that a retry cannot skip a pick.

Verify [filter recovery](tests/compat/README.md#check-saved-filter-recovery) on both reftable hashes and both operating systems. Require 33 unchanged first images with successful retries and 33 published pairs with refused retries. Keep the latter separate from successes, including the two cases where the stack was already compact. Verify both tips before and after maintenance; do not force another rewrite.

Retain the [284 Linux ARM durability rows across six shards](https://github.com/mkusaka/ori/actions/runs/52781523400) and all four staged commit retry checks (native close 6 against Git close 5). Check whether the four SHA-1 reftable passes for GC pack closes 20 and 21 in [the writer run at `7cc28933`](https://github.com/mkusaka/ori/actions/runs/52811262243) also hold for SHA-256 reftable. Verify the two assigned archives against the original jobs and the full revision with `gc_results.py --head`. Require the exact fault prefix and identify the later cleanup closes by descriptor and inode, not by filename suffix. Verify all 189 publication prefixes per hash separately from the 67 late write failures. Keep the 26 trailer trials in each format and distinguish a failed comparison from a private write without a Git counterpart.

Retain the [passing Linux ARM](https://github.com/mkusaka/ori/actions/runs/52749984632) fast-forward rebase faults at write 15, close 1 and rename 15 in both files formats and at write 22, close 1 and rename 16 in both reftable formats. Check the interrupted journal, the explicit continuation, the restored branch and the original tip. Keep a separate obstruction control for the private-volume `reset --keep`, `reset --merge` and smudge trials. The [three refused retries](https://github.com/mkusaka/ori/actions/runs/52761800335) found a zero-byte untracked `three`. Check that both clients preserve a pre-existing file at that path and the local edit. Do not remove it just to make a retry pass. For GC, require the four Git server information writes before the commit graph. Compare the earlier stops and private writes separately from the ordinary retries.

Repeat the macOS packaging check from [job 162856264670](https://github.com/mkusaka/ori/actions/runs/52627212723/job/162856264670) using the system shell. Reject the wrong platform and Git version before testing restored clients. Verify `81 5c` maps to U+2015 before and after transfer, then repeat the [macOS Shift-JIS comparison](https://github.com/mkusaka/ori/actions/runs/52800129403/job/163435187201) without changing its expected blob. Check the separate [gitcore conversion matrix](https://github.com/mkusaka/ori/actions/runs/52829553308/job/163535491140) against the system mapping (U+2014). Keep the mixed-writer warning for installations that use different converters. Check both locale fallback and explicit language override with the actual HTTP helper. Require `--require-folded` on a saved overlap job before crediting a folding volume. Compare both index timestamp cases for `trace.ignored-link` against Git itself before interpreting native differences.

Recheck `MERGE_MSG.lock` after repairing `rebase --skip`. In [run 52617250460](https://github.com/mkusaka/ori/actions/runs/52617250460) at `eb607d4a`, eight skip trials still returned 0 for fori and 1 for Git. Check the peer lock and remaining picks with both clients as producers. Compare recovery actions by repository format, case, producer, phase, write number, path, fault and action. Track lost actions even when they previously matched. If a run lacks a trial, compare its successor against the last complete run as well. Keep exceptions, missing trials and classified differences separate from equality. For each previously unexplained action, check both recovery exits: a successful abort and a matched refusal to continue are different outcomes. Verify Git helpers and templates on runners that download the tools.

For injected errors, compare each ordinary site with the same platform, format, writer, fault mode, operation, ordinal, path and errno. Check the numbered archives against each revision's writer assignments. Reconcile new and missing receipts against the uninterrupted trace before comparing failure counts. Count late retries after reftable publication separately. Compare Git and native command retries from equivalent interrupted images, not just the results of maintenance. Separate a newly checked recovery image from a newly broken operation. Inspect linked-table damage and failed compensation separately: a successful single-fault retry does not test either failure.

For `submodule.recursive-names`, check both the Git self-comparison and the native comparison on each reftable format. Compare the parent update ranges and records before and after the recursive update. Keep the child checkout and integrity checks even when the final parent stack has one table.

Reconcile the [damage campaign](tests/compat/README.md#check-damaged-repositories) against individual command results. Separate crashes and hangs from ordinary exit differences. Check both directions and count unpaired reads separately.

Check path writers against each live baseline. A contiguous prefix of checkpoints is not enough: removing the last stop must invalidate the archive. Require both stash reservation failures and the individual peer outcomes before crediting the path checks.

For commands that consume standard input before writing a named file, hold the pipe open after the first read. Edit, replace or create the destination before EOF and check that the peer's bytes survive. Test both option orders and implicit standard input.

Verify the assigned archives with `io_platform.py --require-writer-evidence` on revisions with the migration reservation. Compare each recorded target with its ordered site receipts and check all 36 retirement selections. Track incomplete shards separately from failed trials.

Check all six durability partitions on each platform. Require the exact policy and method sequence, not just a nonempty log. Recheck the [failed commit trace](https://github.com/mkusaka/ori/actions/runs/52869671843/job/163682160855): the native client must finish and install the message draft after the index and before the commit object. Keep Git's publication sequence separate. Inspect the live trace on a mismatch: a flush must follow the final write and precede publication. Keep these results separate from interrupted writes and failed retries.

For paired reftable updates, test both orders of publication. Check each damaged member and the second list draft after the first rename. Keep the failed restore separate from the failed removal of a backup after both lists have moved. Never replay a partial update just to see whether it completes.

Verify native retirement probes separately from the ordinary fault totals. Check the exact hook phase, checkout state and peer change. For two marks exports, require a distinct later fault site for the second generation. A maintenance-only repair does not establish that a fresh retry is safe.

For interrupted maintenance, check both readers before and after retry in each format. Verify rollback at the first temporary table unlink after the final link. Count failed controls and unpaired trials separately from differences against Git. A successful rollback after an I/O error says nothing about a kill at that site.

In the next mixed run, separate attempted writers from acknowledged changes and count overlapping `add` calls. Verify actual publication order with stopped writers: overlapping call intervals alone cannot show that two writes reached the same lock. For `am`, stage an unrelated file while the mail pipe remains open and require refusal with the original HEAD and the peer's exact index bytes.

Test `am --abort` separately after an outside-cone file appears. At the first index lock, change the sparse rules, tracked file, index or HEAD. Each refusal must preserve the peer change and the mail journal. Check promised checkout batches with the remote offline before measuring fetch counts online.

Stop checkout after it creates the index lock and edit a destination. Replace the packed reference file or its lock during publication. Check the exact peer bytes, not just the exit status. After injected push failures, distinguish a rejected remote update from a successful one followed by a local tracking error. For a rejection, compare the log prefix and the retry with independently faulted Git. For a tracking error, check that the retry preserves both acknowledged receiver files. Verify the receiver maintenance close separately.

## Now

Verify all 22 recursive clone destination and hook retries on Linux and macOS. These exercise the parent checkout, not a failure while populating a child module. Check the next overlap archives for all 26 worktree destination changes, both linked draft controls and all 340 reference pairs. Check the paused rebase results against the independent damaged-receipt controls. Keep successful submodule removal retries separate from failed private-directory cleanup and from interrupted maintenance.

1. **Confirm the latest repairs.** Run concurrent writers, random upkeep, injected errors and the complete matrix at one commit that contains the shallow fetch repair (`925afb65`) and the journal lock close checks (`665866be`). See [open safety problems](STATUS.md#open-safety-problems).
2. **Check every writer.** Repeat migration errors on writable descriptors, the missed `pull` interruption after `baacacf7` and the missed `merge-one-file` interruption from job `162586009703`. Keep directory sync errors in the replay. Verify rollback, overlap, concurrent writers and random series on one commit. Require the controls to fire. Include the [stash and late freshening regressions](STATUS.md#safety-repairs), the stash pop overlaps in `1a5bd26d` and the competing `HEAD` updates in `38f5fa50`.
3. **Close compatibility gaps.** Compare stored state, exit status and machine output before wording. Start with recovery after failed operations, sparse worktrees and transfers. Rank failures by distinct upstream case, then count client fallbacks separately. Extend disjoint sparse `read-tree -mu` to overlapping changes and handle populated paths in file/directory transitions. Check staged renames after conflict resolution. Before accepting a longer divergent sparse pull, validate each intermediate checkout against the private fetch store. Rejections must leave refs, objects, the index and working files unchanged.
4. **Measure the slow paths.** Keep scored ARM samples on hosted runners. The [pool pilot](https://github.com/mkusaka/ori/actions/runs/52749996842) showed wider Git-against-Git timing variation; compare controls on matched CPUs before changing placement. Use the [benchmark matrix](bench/README.md) from `3edbc9b9` or later. Use [sparse work counters](bench/sparse_counts.py) to compare allocations, reads and file lookups separately from timing. On Linux include no-follow directory-relative lookups, not just `lstat`. Check index shape and file contents before comparing counts. Check single picks and reverts, checkout, clone, short history and startup. Separate walk, copy, indexing and sync costs in upkeep. Do not trade publication safety for speed.

## Then

- Review the [order of changes](DESIGN.md#order). Carry validated requests across the first write. Centralize publication in typed effects. Share read logic before splitting the commands crate.
- Demonstrate compatibility, concurrent safety and speed at one commit on macOS and Linux, with both hashes and both reference backends. Apply the [group and per-operation limits](DESIGN.md#goal-fixed), not just the best sample.
- Before release, verify installation, helper discovery, [licence notices](BUILD.md#distribution) and warnings for unsupported operations.

## Later

- Prove the invariants for locks, references, pack retirement and the index.
- Evaluate packing new objects together and optional waiting for the index lock.

## Open decisions

None.

## Decided on the way

| Decision | Reason |
|---|---|
| Keep HTTPS in a separate `rustls` and `ring` program without Git code, under its own licence. | Keep the cryptography provider out of the GPL-only client. See [the helper boundary](BUILD.md#http-and-tls-siblings). |
| Never add a `.keep` to an already visible pack. | Another program may already have selected it for removal. |
| Remove a reflog entry only if its position and bytes still match under lock. | Writers can append meanwhile. |
| Check all parts of a compound command before changing anything. | A refusal must not leave partial work. |
| Use threads for `checkout.workers`. Do not invent process traces. | Trace only work that happened. |
| Compare object contents and IDs, not deflate bytes or delta selection and order. | Encodings can vary with the compressor. |
| Do not rely on bitmaps when retiring packs. | They omit links outside the pack. |
| Keep GNU/Linux builds static. | Reduce startup cost. See [build constraints](BUILD.md). |
