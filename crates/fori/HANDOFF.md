# fori handoff

Start with [setup and CI history](RESUME.md) and [current evidence](STATUS.md). Use disposable repositories. **Do not run fori beside another Git on important data.**

[DESIGN.md](DESIGN.md) takes precedence. Match Git's repository state, machine output and exit status. Keep wording differences separate. Refuse unsupported requests before mutation. Never invoke Git as a substitute client. Keep unsafe Rust out.

## First investigations

Start with the [open safety problems](STATUS.md#open-safety-problems): the latest repairs need complete runs on Linux.

The stash loss and late loose-object freshening were addressed in `eb1851f7`. Keep [the overlap regressions](tests/compat/overlap.py) and verify successful receipts against stored objects. See [the repair list](STATUS.md#safety-repairs) for partial clones, reftable switch, journal cleanup and torn reflogs.

## Next checks

- Run the [stash overlap checks](tests/compat/overlap.py) added in `1a5bd26d`. After the pop and a delayed `pack-refs`, check the restored stash tip and log, not just the loose reference. Check the restored worktree and index too.
- Repeat the [sparse comparisons](STATUS.md#implementation-and-checks) on Linux. For t1092, check the trace for index expansion and the call log for fallback separately. In case 107, distinguish the first checkout and reset inside the cone from the later edits outside it. In case 75, inspect the physical rows and run strict `fsck` after `read-tree -mu base HEAD rename-base` and the prefix update. Check cases 14, 21, 22 and 46 for assisted calls even when the tests pass. For t7418, the superproject should advance its gitlink without updating the child until `submodule update` runs.
- Check the [sparse profile](../../.github/workflows/fori-profile.yml) artifact for `sparse-counts.jsonl`: expect 14 commands per client, 100,000 tracked files and 1,000 inside the cone. `sparse.json` alone contains timings, not work counts.

- Test `sparse.pull-divergent` with a new remote tip and one local edit. Verify both contents and the rewritten parent. A conflicting pick or obstructed addition must stop before publishing the fetched objects or refs. Check the merge and apply backends separately after `9fa31c48`.
- Inspect [writer baselines](tests/compat/writers.py) and [fault injection](tests/compat/faults.py). The [later writer run](STATUS.md#finished-ci-evidence) reached both `send-pack` sites. Recheck migration close errors and the missed `pull` interruption on a build containing `baacacf7`.
- Verify [overlap controls](tests/compat/overlap.py) actually stop both executables. Rerun the fresh-object cases and the untracked rebase obstruction. Compare bytes and journal state, not just the exit code.
- Check which commits the [CI backlog](RESUME.md#ci-backlog) covers. Compare upstream failures and native counts on the same parts. Recheck sparse operations, failed ref updates, submodules and transport helpers after integration.
- Follow the [work order](PLAN.md#now). Keep raw paired timings and slower cases. A passing benchmark job does not establish safety or the group speed target.

For each result record the commit, run, job, system, hash and reference backend. Label local checks separately. Before publication review the diff and confirm that the tested tree is the one being published.
