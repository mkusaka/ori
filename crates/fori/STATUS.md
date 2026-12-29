# Status

## Open safety problems

**Use disposable repositories. Do not run fori alongside another writer on important data.** On a case-insensitive filesystem, deleting `MAIN` while `main` is checked out removed the loose branch and left `HEAD` pointing to a missing ref in a disposable repository at `ae79a8b9`. Check aliases in every worktree, including linked worktrees. Interrupted writes also need more testing: a retry can succeed yet leave an extra reflog entry. Treat the repairs as unconfirmed until the runs for concurrent writers, random upkeep and injected errors pass at one commit.

The [completion criteria](DESIGN.md#goal-fixed) still require one commit to meet the compatibility, safety and speed targets on both systems, with both hashes and reference backends.

## Safety repairs

These are the checks for each repair, not a claim that every configuration passed CI.

| Fixed in | What changed and how to check it |
|---|---|
| `eb1851f7` | Duplicate cleanup retains loose copies of unpublished objects. [The original stash failure](https://github.com/mkusaka/ori/actions/runs/52476891664/job/162356350591) at `26e4776f` involved a missing second parent. The [pending-stash overlap](tests/compat/overlap.py) pauses publication and checks `refs/stash^2` after competing upkeep. |
| `eb1851f7` | A loose copy freshened after the cruft age was recorded survives cleanup. `cruft-late-new` and `cruft-late-reused` check its timestamp and read the blob after another `gc`. `9ac2af0d` also renews or refuses objects that cannot be freshened. |
| `ae3707f3` | Ordinary fetch requires evidence that a partial clone was promised a missing object. [Paired fetch cases](tests/compat/scenarios/transfer.py) check that only the promised blob permits the reference update, then run `fsck` without lazy fetching. |
| `aa4c05da` | [Switch checks](tests/compat/scenarios/switch.py) cover cherry-pick and revert references without a message file, including reftable. Both ordinary and forced switch must preserve the staged resolution. Checkout also checks for a merge autostash; `cc35c562` covers its handoff. |
| `f5ee6256` | Journal retirement moves the directory as a unit before deleting entries. [Retirement tests](commands/src/effects/sequence/cleanup.rs) check intact state on a failed move, foreign locks and interruption after each deletion. A partially deleted journal cannot be mistaken for an active rebase. |
| `925afb65` | A fetch with a depth walks the contents of the wanted commits before it publishes a boundary, `FETCH_HEAD` or a reference. Before, it could accept a commit whose tree was present but whose blob was missing and not promised. [Paired depth cases](tests/compat/scenarios/transfer.py) cover incomplete, complete, deepened and promised transfers. |
| `32d7fe7b` | A delayed `pack-refs` removes a loose reference only while the packed file it wrote is still installed and no other packer is at work. Before, it could revive a reference that another writer had changed. [Stopped packers](refs/tests/stopped.py) check changed, deleted, recreated and symbolic references with both programs in both roles. Concurrent runs on Linux have not confirmed this yet. |
| `c66248ec` | A hard reset leaves unchanged files alone, a failed write in `merge-file` leaves its input intact, and a worktree registration disappears in one step. [Injected write errors](tests/compat/io_errors.py) check each case. |
| `9ac2af0d` | Appending a reflog entry terminates a torn line first. [The interrupted-log check](refs/tests/stopped.py) verifies the fragment and the new tip after expiry and `gc`. |

On macOS arm64, focused checks on the tree based on `4c12982f` passed all three overlap pairs, the journal retirement test and the torn-log check. Across both hashes and both reference backends, `fetch.promised-blob`, `fetch.unpromised-blob`, `switch.operation-refs` and `checkout.autostash` matched state and exit status with clean `fsck`. The last three differed in human-readable messages.

## Implementation and checks

`38f5fa50` compares `HEAD` under its lock when switching and adds signature fields to reference formats. The [stopped-writer cases](refs/tests/stopped.py) check for a competing `HEAD` update during switch, branch rename and worktree creation.

Recent checks cover stash pop during delayed packing and expiry (`1a5bd26d`), persistent write failures (`434b8e69`) and failed journal lock closes (`665866be`). These changes still need confirmation on Linux.

- SHA-1 and SHA-256 repositories with files or reftable references. See [command coverage](COMMANDS.md) and [refusals](REFUSALS.md); support is partial.
- Bitmap reuse across packs and pseudo-merge groups (`1f530133`), batched promisor requests (`7a67a2fa`), recursive branch creation (`ce696ea7`) and partial bisect restarts (`ea745938`). Check multiple reflog targets with `e347db01` or later and fast-export copies, renames and anonymization with `d1d72b33`.
- `e229fe99` added sparse fast-forward pulls for replacements, merge continuation after `add --sparse` and locale-aware literal searches. `988acc44` extended this to in-cone additions and deletions and combined omitted directories during overlay restore. Sparse `pull --rebase` now checks one clean local pick against the private fetch store. Longer divergent series and excluded local edits remain unsupported. The apply backend is limited to fast-forwards (`9fa31c48`).
- The [sparse comparisons](tests/compat/scenarios/sparse_index.py) cover disjoint three-tree updates, excluded interactive edits and explicit source checkout of conflicted paths. On macOS arm64, t1092 cases 75 and 107 passed without fallback. Cases 21, 22 and 46 still use fallback for some materialized paths, excluded additions, structural conflicts and staged rename detection.
- `clone --sparse`, `clean` with absent collapsed directories and `log -g --grep-reflog` (`42f7ba2a`). Cleaning still refuses a materialized collapsed directory. On macOS arm64 at this commit, t7817, t3602 and t3705 passed 8, 13 and 21 cases respectively in each hash and reference format, without a client fallback.
- Sparse merge, stash, restore and reset (`4eb08952`), then switch, fast-forward and replay across matching collapsed directory boundaries (`84ae3931`). Interactive patches and scoped stashes also advanced (`19e31ca5`).
- Incremental multi-pack indexes, layered bitmaps and split cruft packs (`45f83bc7`, `bca8faab`); history walks with line ranges and rewritten parents (`61357a25`).
- Checkout resolves replacement trees (`44f1214c`), packed object reads share a read window (`685a57a4`) and ID-only logs can use the commit graph (`7da87ae1`). Remote queries and pruning, pull message options and filtered bundles landed in `f3cf312e`.
- HTTP/2 and pack URI downloads (`fe8f2569`), upstream tracking on push and remote branch selection (`4c12982f`). HTTPS needs [both helpers](BUILD.md#http-and-tls-siblings).

## Finished CI evidence

A row describes the named jobs only. A successful job does not certify the rest of its run or later commits.

| Commit and run | Observation |
|---|---|
| `ddcf7e36`, [52630309201](https://github.com/mkusaka/ori/actions/runs/52630309201) | Five warm arm64 jobs on the Linux repository measured `rev-list-count` at 1.084 times Git (95% interval 1.071–1.102; 20 pairs per job). Four jobs used Neoverse-N2 and one used V3. This clears the operation floor in this sample, not the 1.2 group target. |
| `807ff583`, [52629658728](https://github.com/mkusaka/ori/actions/runs/52629658728) | Across ten warm Linux arm64 jobs, the measured Network subset reached 1.102 (95% interval 1.092–1.117). `fetch-ssh-little` remained below the operation floor at 0.617 (0.608–0.624). Only one of its five jobs used the same CPU model as the five at `0183d1c4`. |
| `af2426ba`, [52627212723](https://github.com/mkusaka/ori/actions/runs/52627212723) | Linux x64 and arm64 each completed 292 overlap pairs without a reported failure. In the arm64 Git self-comparison on SHA-1 reftable, `trace.ignored-link` produced different cache-tree counts (3 and −1). Changing only the index timestamp reproduced this with Git. The macOS client packaging check failed before the comparison ran. |
| `0183d1c4`, [52623239119](https://github.com/mkusaka/ori/actions/runs/52623239119) | In ten warm Linux arm64 jobs, `fetch-ssh-little` measured 0.616 (95% interval 0.604–0.621) and `rev-list-count` 0.954 (0.944–0.974). The latter interval still crosses 0.95. The Network group measured 1.116, below 1.2. This is a subset, not a full performance result. |
| `894fe338`, [52617233736](https://github.com/mkusaka/ori/actions/runs/52617233736) | 800 of 850 random series matched. Seed 70 matched in all five combinations. Seeds 64 and 169 differed during `gc --quiet` at steps 46 and 85. The other eight differing seeds were 11, 43, 54, 71, 80, 93, 105 and 115. |
| `894fe338`, [52617205630](https://github.com/mkusaka/ori/actions/runs/52617205630) | All 14 parts covered the same 2,320 script and format pairs as `579a13c9`. Of 91,281 passes, 75,812 used fori alone and 4,985 included explicit fallback. Of 872 non-passes, 794 failed, 72 were missing and six skipped. Across all baseline outcomes, 84 candidate cases were absent. Compared by case, 306 failures became passes and 14 passes became failures. |
| `894fe338`, [52617296370](https://github.com/mkusaka/ori/actions/runs/52617296370) | Linux recovered 4,178 of 4,180 planned writer trials. The `am-apply` and `merge-pending` processes exited normally before the requested interruptions. |
| `894fe338`, [52617308040](https://github.com/mkusaka/ori/actions/runs/52617308040) | All four prune recovery checks passed, but the other 16 command and format combinations still failed. The recovery jobs in [52617322947](https://github.com/mkusaka/ori/actions/runs/52617322947) also ran on Linux, not macOS. |
| `21470392`, [52614607859](https://github.com/mkusaka/ori/actions/runs/52614607859) | On the same ten warm Linux arm64 operations as `108aeb4e`, `fetch-ssh-little` improved to 0.604 and `rev-list-count` fell to 0.921. Neither meets 0.95. |
| `7e1b5b28`, [52610074416](https://github.com/mkusaka/ori/actions/runs/52610074416) | Concurrent jobs completed 9,117 epochs across 18 seed runs. Separate interruption jobs recovered 2,250 kills. These counts do not measure coverage of edits made while a writer is stopped. |
| `5baed9ee`, [52612164781](https://github.com/mkusaka/ori/actions/runs/52612164781) | All four prune recovery steps passed. The other 16 command and format combinations failed. Maintenance reported eight retained pins after interruption per format, down from 47 failure rows per format in `52602586459`. |
| `7e1b5b28`, [52610271882](https://github.com/mkusaka/ori/actions/runs/52610271882) | Linux recovered 4,184 of 4,186 planned writer interruptions and errors. All 1,806 migration checks passed. `quiltimport` and `rebase-ff` each exited normally instead of hitting one planned kill. |
| `108aeb4e`, [52607538715](https://github.com/mkusaka/ori/actions/runs/52607538715) | In the ten warm Linux arm64 operations, five jobs of 20 pairs each measured Git/fori wall ratios of 0.467 for `fetch-ssh-little` and 0.932 for `rev-list-count`. Both fall below 0.95. This is not the full performance matrix. |
| `579a13c9`, [52602841709](https://github.com/mkusaka/ori/actions/runs/52602841709) | All 24 proof shares passed. The aggregate reported 328 proofs and 413 controls with the expected results. |
| `579a13c9`, [52602838511](https://github.com/mkusaka/ori/actions/runs/52602838511) | 795 of 850 random series matched. Each of five platform and repository combinations differed on the same 11 seeds, including missing `info/refs` on seed 64 and a cache-tree difference on seed 70. |
| `579a13c9`, [52602335097](https://github.com/mkusaka/ori/actions/runs/52602335097) | Nine interruption jobs recovered 2,250 kills. Nine checked seed archives on Linux and macOS account for 25,202 acknowledgments with no loss detected. Interruption trials are not acknowledgments. |
| `579a13c9`, [52602823017](https://github.com/mkusaka/ori/actions/runs/52602823017) | All 37 upstream comparison parts finished. Across 2,320 script and format combinations, 90,989 cases passed and 1,164 failed. Of the passes, 75,548 used fori alone and 4,960 included an explicit unsupported fallback. Compared with `25996d9b`, 39 previous failures passed on both clients and 56 other cases failed for the first time in this comparison. |
| `579a13c9`, [52602577714](https://github.com/mkusaka/ori/actions/runs/52602577714) | Linux recovered 4,166 of 4,167 planned writer interruptions and errors, including all 1,802 migration checks. The missed `merge-driver` interruption is not a successful recovery. |
| `579a13c9`, [52602318550](https://github.com/mkusaka/ori/actions/runs/52602318550) | Lint, workspace tests and controls passed on Linux x64 and macOS. The separate [sequence interruption run](https://github.com/mkusaka/ori/actions/runs/52602593411) has failing reftable jobs with both clients producing the interrupted state. |
| `25996d9b`, [52591525152](https://github.com/mkusaka/ori/actions/runs/52591525152) | All 37 upstream comparison parts finished. Across 2,320 script and format combinations, 91,006 cases passed and 1,147 failed. Of the passes, 75,433 used fori alone and 5,086 included an explicit unsupported fallback. |
| `1e3373ef`, [52593123140](https://github.com/mkusaka/ori/actions/runs/52593123140) | Linux x64 controls and workspace tests passed with the prefix-specific Git cache. The separate lint job failed on three large enum variants. |
| `b5cea692`, [52589275187](https://github.com/mkusaka/ori/actions/runs/52589275187) | The four Linux x64 interruption jobs recovered 250 kills each across both hashes and both reference backends. These are not concurrent writer acknowledgments. |
| `cb29f51a`, [52548926282](https://github.com/mkusaka/ori/actions/runs/52548926282) | All 24 executed upkeep jobs passed. This does not cover the separate macOS upkeep run or injected writer errors. |
| `21692056`, [52529389179](https://github.com/mkusaka/ori/actions/runs/52529389179) | All 17 executed jobs passed. No loss in 56,733 acknowledged operations across eight concurrent jobs on Linux arm64 and macOS, both hashes and reference backends. Strict `fsck` passed. Eight interruption jobs separately recovered 2,000 kills. |
| `bafc5c0a`, [52519403205](https://github.com/mkusaka/ori/actions/runs/52519403205/job/162485159947) | Concurrent Linux arm64 SHA-256/reftable passed seeds 2002 and 2001 (230 and 203 epochs). This is not the original macOS environment. |
| `a0bbd82d`, [52507757289](https://github.com/mkusaka/ori/actions/runs/52507757289/job/162447772427) | `send-pack` recovered both recorded sites. The job failed on migration close errors. [Another job](https://github.com/mkusaka/ori/actions/runs/52507757289/job/162447772358) missed a `pull` interruption. Recheck after the directory-close and interposition changes in `baacacf7`. |
| `3e255b9f`, [52505310082](https://github.com/mkusaka/ori/actions/runs/52505310082/job/162437304859) | Linux arm64 random upkeep passed seeds 150–199, including SHA-256/files seed 159 with both `gc` modes, both repacks and both prune cutoffs. |
| `cbaae498`, [52509513291](https://github.com/mkusaka/ori/actions/runs/52509513291) | Random grep and blame, the middle fixture and both startup jobs passed. |
| `93426d43`, [52474289706](https://github.com/mkusaka/ori/actions/runs/52474289706) | The `sparse-linux` timing artifact gives Git/fori median time ratios of 3.63 for status, 1.47 for add and 1.21 for commit. These are not allocation counts or group confidence bounds. |

### Earlier upstream suite

At `170b208b`, [run 52476726442](https://github.com/mkusaka/ori/actions/runs/52476726442) reported 32,168 passes and 1,274 failures across 16 Linux SHA-1/files parts. Only 21,363 passed [by fori alone](tests/official/README.md): a passing baseline and comparison, at least one client call, all client calls native. Do not count assisted, server-only or no-call cases as native.

### Earlier upkeep timings

At `1cf4ba5f`, [run 52475342010](https://github.com/mkusaka/ori/actions/runs/52475342010) measured Linux arm64 Git/fori ratios over five job medians of 20 pairs each. On the Linux fixture `gc` ranged from 1.289 to 1.320 and `repack` from 1.274 to 1.294. On Go the ranges were 1.205–1.382 and 1.140–1.313. The random retention check failed in that run; see the later seed 159 result above.
