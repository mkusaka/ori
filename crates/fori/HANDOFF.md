# fori handoff

Start with [setup and CI history](RESUME.md) and [current evidence](STATUS.md). Use disposable repositories. **Do not run fori beside another Git on important data.**

[DESIGN.md](DESIGN.md) takes precedence. Match Git's repository state, machine output and exit status. Keep wording differences separate. Refuse unsupported requests before mutation. Never invoke Git as a substitute client. Keep unsafe Rust out.

## First investigation

Follow the [acknowledged stash loss](STATUS.md#open-missing-stash-object). Download the concurrent job's seed artifact. Match the successful entry in `receipts.jsonl` with `receipts.failure/shared/fsck.log`, the stash log and the pack inventory. Reproduce with [concurrent_mixed.py](tests/compat/concurrent_mixed.py) on the original system and repository format. Check which objects were published and when they ceased to be readable. Do not infer a cause from the other `gc` repairs.

## Next checks

- Inspect [writer baselines](tests/compat/writers.py) and [fault injection](tests/compat/faults.py). Find why `send-pack` exposed no writes. Check repository discovery, retained tips, rollback diagnostics and retry after migration errors.
- Verify [overlap controls](tests/compat/overlap.py) actually stop both executables. Rerun the fresh-object cases and the untracked rebase obstruction. Compare bytes and journal state, not just the exit code.
- Check which commits the [CI backlog](RESUME.md#ci-backlog) covers. Compare upstream failures and native counts on the same parts. Recheck sparse operations, failed ref updates, submodules and transport helpers after integration.
- Follow the [work order](PLAN.md#now). Keep raw paired timings and slower cases. A passing benchmark job does not establish safety or the group speed target.

For each result record the commit, run, job, system, hash and reference backend. Label local checks separately. Before publication review the diff and confirm that the tested tree is the one being published.
