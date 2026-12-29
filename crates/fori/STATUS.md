# Status

**Do not run fori and another Git at the same time in a repository that matters.** Use disposable copies. The [completion criteria](DESIGN.md#goal-fixed) remain open.

## Open: missing stash object

In [run 52476891664, concurrent writers](https://github.com/mkusaka/ori/actions/runs/52476891664/job/162356350591) at `26e4776f`, a stash succeeded on macOS with SHA-256 and reftable (seed `2002`). Its receipt names commit `6e11c80a`. Afterwards Git could not resolve its second parent's tree. `fsck` found a broken link from the stash to missing commit `7753aaea`. The cause is unknown. Investigation is under way. The repairs below do not establish that this loss is fixed.

## Open: found by review, repairs under way

Each was reproduced on small repositories with `5c658df2` on macOS.

- `gc` and `repack --cruft` can still remove a loose copy that another program freshens between the last check and the deletion. The object is unreferenced, and the next `gc` of either program may expire it. Avoid `gc` and `repack` of fori in a repository that matters.
- An ordinary fetch into a partial clone can advance a reference although a new blob is missing and was never promised.
- With reftable, `switch` does not see a cherry-pick or revert in progress when its message file is gone, and can discard a staged resolution. `checkout` during a merge with an autostash leaves the autostash behind.
- If removing the journal of a rebase fails half way, `rebase --abort` cannot be repeated.

## Implemented through `d4c7e6a2`

- fori reads and writes Git repositories with SHA-1 or SHA-256 and files or reftable references. Command support is partial. Check the [command inventory](COMMANDS.md) and [refusals](REFUSALS.md) before trying an operation.
- HTTPS clone, fetch, ls-remote and push use [both helpers](BUILD.md#http-and-tls-siblings) (`8e59e72d`). Direct `git://` connections and configured proxies are supported (`196bd2e3`). These are client transports, not servers.
- Reference listings support mapped identities, tracking information, trailer formatting, alignment, quoting and ancestry counts (`3d79cff7`, `d4c7e6a2`). Older suite counts below do not measure these changes.

## Repairs checked locally on macOS arm64

These focused checks covered the individual changes, not the integrated Linux build.

| Change | Regression and observed result |
|---|---|
| `d4e3fad5` | `rebase --abort` used to overwrite an untracked file. `sequence.rebase-abort-untracked` now stops and preserves both the file and the rebase journal. |
| `09afa809` | In `cruft-peer`, stale `gc` planning could overwrite newer object ages published by another writer. The fresh unreferenced object now survives. Publication stops if the existing age table differs. |
| `09afa809` | In `cruft-fresh`, `gc` could delete a loose copy freshened after planning. It now rechecks the loose file and its coverage in the cruft pack. The fresh unreferenced object survives. |
| `c20f6a4d` | Migration rollback continues after an undo fails. Injected operation errors exercised cleanup and diagnostics for retained files. This change came after the Linux interruption test. |

## Earlier CI measurements

### Reference migration

At `8836d71a`, [run 52499426751](https://github.com/mkusaka/ori/actions/runs/52499426751/job/162417749219) recovered **170 of 170** migration kill sites on Linux arm64. For each of SHA-1 and SHA-256, files recovered 41/41 and reftable 44/44. The job still failed. The `send-pack` baseline recorded no write sites, so it could not test interruptions there.

### Upstream suite

At `170b208b`, [run 52476726442](https://github.com/mkusaka/ori/actions/runs/52476726442) produced these Linux SHA-1/files case counts. The last row includes the final part.

| Parts | Passed | Failed | Of those passed, by fori alone |
|---|---:|---:|---:|
| First 15 of 16 | 30,938 | 1,185 | 20,448 |
| [Part 16](https://github.com/mkusaka/ori/actions/runs/52476726442/job/162358945264) only | 1,230 | 89 | 915 |
| All 16 | 32,168 | 1,274 | 21,363 |

Passed includes assisted cases. [Passed by fori alone](tests/official/README.md) requires a baseline pass, a passing comparison and at least one client call. Every client call must be fori's. Server-only and no-call cases earn no such credit.

### Upkeep speed

At `1cf4ba5f`, [run 52475342010](https://github.com/mkusaka/ori/actions/runs/52475342010) measured `gc` and `repack` at **1.14–1.38 times Git's speed** on Linux arm64. Each range spans five job medians per fixture. Each median uses 20 paired wall-time ratios (Git time divided by fori time).

| Fixture | `gc` | `repack` |
|---|---:|---:|
| Linux | 1.289–1.320 | 1.274–1.294 |
| Go | 1.205–1.382 | 1.140–1.313 |

These are not group confidence bounds. A [separate random check](https://github.com/mkusaka/ori/actions/runs/52475342010/job/162336614445) failed on SHA-256/files. Seed `159` showed extra objects, not missing ones. Recheck the revised `AUTO_MERGE` expectation (`feb984db`) before drawing conclusions about retention.
