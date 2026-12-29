# fori handoff · 2026-12-29

Build a fast, independent Rust client that can safely alternate and run concurrently with Git 2.98.0 in the **same .git**. Match repository state, machine output and exit status. Refuse unsupported operations before mutation. Never substitute Git for client code.

[DESIGN.md](DESIGN.md) defines completion at one commit across macOS/Linux × SHA-1/SHA-256 × files/reftable. Account for every command and option, explain every difference, lose no acknowledged change and pass upstream fsck. Each group's speedup must reach 1.2× at the lower 95% confidence bound of the geometric mean, with no operation below 0.95×. All three gates remain open.

Read [FAST.md](https://github.com/mkusaka/ori/blob/a1b8fc1d7f59147a2b4294600574a9f806c9dbe4/docs/FAST.md) for earlier measurements and [the prototypes](https://github.com/mkusaka/ori/tree/a2b4fe6d37ca2cd3522c8585c67bf4ed557a7f89) for experiments. Those timings predate fori. DESIGN.md takes precedence where the designs differ. For per-command operation order see `.work/fast-design/fori-20261229/DESIGN-astra.md` locally.

FAST.md also proposed fuzzing, property tests, mutation tests and proofs. Track them separately from the three completion criteria. Keep human wording differences separate from machine output. Use smol for networking and child processes. Benchmark file I/O against threads before switching. Keep unsafe code out under the [Rust rules](DESIGN.md#rust-fixed).

## Resume here

Claude Code owns design, review and publication on main. Use headless pi workers in parallel with disjoint paths. On the original machine, read the ends of `.work/fori/{ask/lead,report/<worker>}.md` and check `brief.md`, `borders.md` and `pi/status.sh` under that directory. The previous runners were stopped. Verify PIDs before reusing a lane. A goal can resume after a worker reports completion. Send fresh assignments via `pi/renew.sh NAME NEXT_FILE` and updates via `pi/steer.sh`. Workers submit with `ready.sh`. Use `.work/upstream-install/bin/git` as the oracle. Keep local tests light. Run heavy comparisons on Actions from published main via fresh fori-ci branches. A local request file does not start CI.

Review revisions 2 and 3 with Astra using [the stage questions](DESIGN.md#order) and local `.work/fori/report/review4.md`. Update the design before restructuring. HTTPS still needs the [owner’s choice](PLAN.md#open-decisions). See the local helper protocol in `.work/fori/report/http-boundary.md`.

1. **mixed, names, upkeep** — Inspect [run results](STATUS.md#december-29-checkpoint) first. Restore the three Git control stops in overlap.py. Reproduce refs-migrate with tests/compat/faults.py --effects refs-migrate on Linux in the mixed workflow. Inspect commands/src/effects/migration.rs, extracted since the failing run. Verify repository discovery and keep-tip after each interruption. Rerun concurrent writers. Check fsck diagnostics in t7450.43–44 and the seed 159 AUTO_MERGE retention difference.
2. **sequence, http, nested/rest** — Recheck the last edits in the integrated build. Test failed ref updates and journal retention in t3404.133, apply recovery in t3428/t3436, fetch negotiation in t5702.87–89 and submodule guards in t7400.26/.75. In t5526.52 Git leaves a parent object after child fetch failure. Review the staging guarantee before changing it.
3. **sparse, names, look, tools, notes, streams** — Review the final sparse reapply and reflog edits, rerun t1092 and check the fast-export inventory. Refresh native-only counts from official-daily-1. Keep assisted passes separate.
4. **deltas, upkeep, search, daily, trace** — Check pending `.work/fori/ci-requests/` against published sources. Measure profile-upkeep-deltas-2 and upkeep-7 before integrating [the forward-delta prototype b59a0e8c](https://github.com/mkusaka/ori/tree/fori-wip/forward-family-20261229). The prototype preserves a delta chain when an ancestor is omitted. It is outside the main test result. Review pack metadata with patches and rerun strict fixtures. Startup, daily workloads and trace lookup costs remain open.

For each batch run the local gate on explicit paths, review the checked tree and push only those paths. Include new files such as check_commands.py and REFUSALS.md explicitly if using the older moment.sh path list. Keep unreported upstream defects private. Report progress, differences, speed ratios and next steps in Japanese after each stage. Refresh [STATUS.md](STATUS.md) and [PLAN.md](PLAN.md) with commit-specific evidence.

## Suggested skills

Use the local pi scripts for delegation and the handoff skill at the next transfer.
