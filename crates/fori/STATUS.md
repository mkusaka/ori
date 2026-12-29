# Status

## December 29 checkpoint

[Resume work](HANDOFF.md) with forward-delta reuse integrated at `a0dd5ab9`. The macOS arm64 gate passed 351 tests including the regression for both hashes. Two tests were ignored. Performance against the pre-change baseline remains unmeasured.

Earlier checkpoint at [02372bc6](https://github.com/mkusaka/ori/commit/02372bc6). The macOS arm64 workspace gate passed formatting, source and workflow checks, Clippy and 350 tests with Git 2.98.0. Two diff tests requiring FORI_GIT_SOURCE were ignored. [Main CI](https://github.com/mkusaka/ori/actions/runs/52487884595) was cancelled. The inventory has 154 partial commands, five refusals and 19 exclusions. Plain HTTP requires the optional helper. HTTPS remains open.

- **Overlap test blocked.** On 47a5d2bf the [Linux arm64 job](https://github.com/mkusaka/ori/actions/runs/52488203763/job/162385508930) reported three failures in 166 pairs. The Git controls for read-pack-moved, read-loose-moved and read-moved-twice exited successfully without triggering the expected open stop. The harness returned before running fori in those three pairs. Check the interception mechanism and rerun both sides.
- **Partial official results.** On 170b208b, SHA-1/files shards 5, 9, 10, 11 and 14 of [official-daily-1](https://github.com/mkusaka/ori/actions/runs/52476726442) reported 7,087 native passes among 10,829 total passes and 333 failures. These five shards cannot establish overall coverage.
- **Recovery failure.** On 7aa8617f, [writer sites 0](https://github.com/mkusaka/ori/actions/runs/52478311530/job/162358232591) recovered 389/395 interruptions. All six failures were during migration to reftable. After renameat 2–5 Git could not open the repository. After 6–7 it could not resolve keep-tip. Permanent loss has not been established. Retest before relying on migration.
- [Mixed series](https://github.com/mkusaka/ori/actions/runs/52470695665) matched 532/680 series on 0c8bfc37. The worker replayed the 148 differences on later local builds. 140 matched natively and eight matched with refusals. Repeat all 680 on one commit.
- [Nested check](https://github.com/mkusaka/ori/actions/runs/52471781984) at 62a72132 had the same seven differences in each of four Linux arm64 configurations (1,096 scenarios each). Recheck look.short-history, notes-output.multipart, sequence.rebase-reschedule-merge, sequence.rebase-notes-fold, http.metadata and sparse.dirty-move.v2/v4. The SHA-1 files job recorded 1,035 exact matches, 37 wording differences and 17 refusals.
- [Linux repack profile](https://github.com/mkusaka/ori/actions/runs/52474350594) measured a 1.478 s median. Separate sync measurements were 0.831 s for fori and 0.845 s for Git. Measure again after the changes to pack verification and copying. Keep publication order intact.

## Earlier baseline (historical results and run states)

As of 2026-12-29, 17:00 JST, `main` at [`170b208b`](https://github.com/mkusaka/ori/commit/170b208b). Numbers name the commit they were measured at; most are older than `main`.

**In short:** the everyday commands work and are mostly faster than Git, `gc` and `repack` were 3 to 4 times slower when last measured. Several ways to lose data beside another Git were found and repaired today; the long runs that have to confirm the repairs are not finished. HTTPS is missing.

## Finished when (see [DESIGN.md](DESIGN.md))

| Condition | State |
|---|---|
| 1. Every command and option has a result, no unexplained difference | Open: 153 commands work in part, 6 are refused, 19 are out of scope ([COMMANDS.md](COMMANDS.md)) |
| 2. Mixed and simultaneous use with upstream loses nothing | Open: repairs made, long runs under way |
| 3. Each group at least 1.2 times as fast, no operation below 0.95 | Open: see Speed |

All three have to hold at one commit, on macOS and Linux, for SHA-1 and SHA-256, files and reftable.

## Compatibility

**Upstream's own test suite** on Linux arm64. A call that fori refuses is done by upstream, so that the rest of a script can run: "passed" contains that help, "alone" does not. *Alone* is the number that counts.

| Run | Commit | Passed | Alone | Calls done by fori |
|---|---|---:|---:|---:|
| [3](https://github.com/mkusaka/ori/actions/runs/52420095990) | `6dd5a5e7` | 87.6 % | 28 % | about 70 % |
| [4](https://github.com/mkusaka/ori/actions/runs/52428789118) | `9298705f` | 88.9 % | 36 % | 75 % |
| [5](https://github.com/mkusaka/ori/actions/runs/52463082193) | `e9e44918` | 94.5 % | 52 % | 81 % |

Run 5 covers three of the four kinds and 4 of 32 parts of the fourth.

**Own comparison** (state, exit status and output after every step): at `e9e44918`, 933 scenarios in each of the four kinds on Linux arm64: about 884 equal, 32 equal but for wording, 15 refused, 2 different. Both differences (fetch into submodules, form of the URL in `FETCH_HEAD`) were handed to be repaired; the check of `62a72132` is running.

**Damaged repositories** (a working state shortly before `7ff6da19`): 244 repositories with one damaged file, 1,464 commands that only read: no crash, no hang.

## Use beside another Git

Losses found by running fori and upstream at the same time, all repaired in `main`, each with a test that stops one program at the critical place:

| Found | Repaired in |
|---|---|
| `gc`, `repack`, `prune-packed`: objects lost when upstream repacked at the same moment | [`36e412cb`](https://github.com/mkusaka/ori/commit/36e412cb) |
| `stash drop`/`pop`, `reflog delete`: an entry that was added meanwhile was removed | [`b5f45c09`](https://github.com/mkusaka/ori/commit/b5f45c09) |
| `fetch --append`: one of two records in `FETCH_HEAD` lost | `b5f45c09` |
| An object that is only in an unfinished pack of another program was taken for stored and not written | [`170b208b`](https://github.com/mkusaka/ori/commit/170b208b) |
| `cherry-pick --skip`: went on although another Git had locked its steps | [`7ff6da19`](https://github.com/mkusaka/ori/commit/7ff6da19) |
| `remote add -f`, `fetch --multiple`: refused after the first change | `7ff6da19` |

| Check | Result so far |
|---|---|
| Simultaneous writers, 2 x 10 minutes for each kind | `7760d779`: 4 of 8 combinations of kind and system ran, all passed; 22,863 acknowledged changes checked, none lost. The others were stopped for a newer commit |
| Killed at a system call, then continued by upstream | `7760d779`: 250 kills for each of the four kinds on Linux, all recovered; macOS is running with a new way to stop at an exact place |
| 59 pairs stopped at chosen places | run in CI on every change |
| Simultaneous writers at `f38733aa` ([mixed-9](https://github.com/mkusaka/ori/actions/runs/52470274762)) | Linux, SHA-256 with files: 628 rounds passed. **macOS, SHA-1 with reftable: failed in round 204**, a commit that had been reported as made was missing afterwards. fori's handling of unfinished packs of other programs was tightened in `170b208b`; the run is repeated |

Until the runs at a newer commit have passed: do not use fori and another Git at the same time in a repository that matters.

## Speed

Time of Git divided by time of fori; above 1 fori is faster. Medians on Linux arm64, not yet with the 95 % interval that the goal asks for, and not at one commit.

| Group | Ratio | Lowest operation | Commit |
|---|---:|---|---|
| Recording | 1.52 | `reset`, small: 1.03 | `b38a796d` |
| `switch` | 1.39 | near, small: 1.13 | `b38a796d` |
| Looking | 1.39 | `show`, small: 1.05 | `b38a796d` |
| Asked by tools | 1.35 | `branch`, small: 1.22 | `b38a796d` |
| Network | 1.29 | local `clone`, fixture go-200: 0.97 | `7760d779` |
| Worktrees | 1.15 | `worktree add`, go: 1.00 | `7760d779` |
| `pack-objects` | 1.76 | small: 1.15 | `7760d779` |
| `rebase` / `revert` / `cherry-pick` | 1.48 to 1.57 / 1.00 to 1.16 / 0.97 to 1.09 | one `cherry-pick`: 0.97 | `abbbc368` |
| Sparse index: `status` / `commit` / `add` | 2.88 / 1.02 / **0.30** | `add` | `e3983507` |
| `gc`, `repack` | **0.22 to 0.31** | `repack`, linux: 0.22 | `7760d779` |

- `gc` and `repack` were rewritten after this measurement (`62a72132`: copy and prove by checksums instead of unpacking everything). The new time is not known yet. For the go repository the pack was as large as upstream's and peak memory about a quarter lower.
- macOS: single measurements at `7760d779` only: `fetch` and `push` 1.2 to 2.6, `worktree add` of the go repository 0.90.
- Linux programs are linked statically, which takes about 0.2 ms off every start.

## Known problems

| Problem | State |
|---|---|
| `https://` is refused | Waits for a decision, see [PLAN.md](PLAN.md) |
| `add` with a sparse index was three times slower than Git at `e3983507` | Changed in `93426d43`, not measured again yet |
| Beside a `repack` of another Git, `stash push` once stopped with "object is missing" although the object was there; nothing was lost | Repaired in `170b208b`: a reader looks once more |
| `reflog show --all` and other options are refused | [COMMANDS.md](COMMANDS.md) |
| Damage in some files stops reading commands where upstream warns and goes on | Repaired for pack indexes in `93426d43`, the rest is being compared |
| One test of the configuration fails on Linux x86-64 with the static program | Being looked for |
| Random repositories: fori keeps a few more objects than upstream after `prune` | Partly intended (what a merge under way needs); the rest is being explained |

Differences that are intended are listed with their reason in [COMMANDS.md](COMMANDS.md).

## Earlier runs

| Question | Run |
|---|---|
| Are the losses gone, for all kinds, on Linux and macOS? | [mixed-10](https://github.com/mkusaka/ori/actions/runs/52476891664) |
| 170 random series of 100 steps for each kind, by upstream and fori in turn | [mixed-series-1](https://github.com/mkusaka/ori/actions/runs/52470695665) |
| All scenarios, tests and counts of system calls | [check-nested-1](https://github.com/mkusaka/ori/actions/runs/52471781984) |
| Upstream's test suite | [official-daily-1](https://github.com/mkusaka/ori/actions/runs/52476726442) |
| Speed of `gc` and `repack` after the rewrite, by phase | [profile-upkeep-deltas-1](https://github.com/mkusaka/ori/actions/runs/52474350594) |
| The watcher against full scans, last run | [watch-5](https://github.com/mkusaka/ori/actions/runs/52463081920) |
