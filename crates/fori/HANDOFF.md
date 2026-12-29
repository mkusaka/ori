# fori handoff

Start with [setup and CI history](RESUME.md) and [current evidence](STATUS.md). Use disposable repositories. **Do not run fori beside another Git on important data.**

[DESIGN.md](DESIGN.md) takes precedence. Match Git's repository state, machine output and exit status. Keep wording differences separate. Refuse unsupported requests before mutation. Never invoke Git as a substitute client. Keep unsafe Rust out.

## First investigations

Start with the [open safety problems](STATUS.md#open-safety-problems). For `fetch --depth`, compare complete and incomplete trees. A missing blob must not advance a reference or publish a new shallow boundary. Check connectivity with lazy fetching disabled.

The stash loss and late loose-object freshening were addressed in `eb1851f7`. Keep [the overlap regressions](tests/compat/overlap.py) and verify successful receipts against stored objects. See [the repair list](STATUS.md#safety-repairs) for partial clones, reftable switch, journal cleanup and torn reflogs.

## Next checks

- Inspect [writer baselines](tests/compat/writers.py) and [fault injection](tests/compat/faults.py). The [later writer run](STATUS.md#finished-ci-evidence) reached both `send-pack` sites. Recheck migration close errors and the missed `pull` interruption on a build containing `baacacf7`.
- Verify [overlap controls](tests/compat/overlap.py) actually stop both executables. Rerun the fresh-object cases and the untracked rebase obstruction. Compare bytes and journal state, not just the exit code.
- Check which commits the [CI backlog](RESUME.md#ci-backlog) covers. Compare upstream failures and native counts on the same parts. Recheck sparse operations, failed ref updates, submodules and transport helpers after integration.
- Follow the [work order](PLAN.md#now). Keep raw paired timings and slower cases. A passing benchmark job does not establish safety or the group speed target.

For each result record the commit, run, job, system, hash and reference backend. Label local checks separately. Before publication review the diff and confirm that the tested tree is the one being published.
