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
python3 "$d/run.py" --upstream "$g" --fori "$FORI_BINARY" --jobs 2 --json results.json
python3 "$d/together.py" --upstream "$g" --fori "$FORI_BINARY" --seed 41 --writers 2
python3 "$d/faults.py" --upstream "$g" --fori "$FORI_BINARY" --command add --seed 42
```

`verify.py` lists the registered scenarios and checks the snapshot against known fixture contents on all four kinds. It also checks child arguments, environment, stdin bytes, lock presence and the index read by a reference-transaction hook and a clean filter. `controls.py` runs deliberate mutations and checks both rejection and permitted differences. `first` follows rev-parse → edit → status → add → cached diff → commit → cat-file → status → index-pack, then upstream reads the incoming objects and continues with add and commit before another status.

Either binary argument accepts an executable, a directory containing `git`, or its install prefix. For full self-comparison in CI use `--fori "$g"` without a filter. The default matrix covers `sha1-files,sha1-reftable,sha256-files,sha256-reftable`; `--kinds` takes a comma-separated subset. `--filter` searches scenario names as a regular expression. `--keep` prints the directories of both fixtures and their recorded output. Otherwise temporary directories are removed. JSON is an array with `kind`, `scenario`, `result`, `detail`, and `fsck` (status and text for both sides). The final strict fsck findings and exit status must match, not necessarily be empty or zero. The log lists differences and failures, then counts and unsupported scenario names per kind. Differences and harness failures exit nonzero. Unsupported commands require a diagnostic, empty stdout and no visible changes, including inode replacement or changed ctime/mtime. Both fixtures get a final strict fsck even after a difference; `--keep` retains these checks. The runner stops each scenario at its first discrepancy.

Machine stdout and exit status are exact. For `-h` usage, commit summaries, verbose add output and client diagnostics, presence matters but wording is free (`equal, other wording` is counted separately). Observer stderr witnesses must match byte-for-byte. A failed command may leave fewer unpublished `tmp_pack_*`, `tmp_idx_*` or `tmp_obj_*` files than upstream, never extra ones.

Fixtures disable automatic maintenance (`maintenance.auto=false`, `gc.auto=0`). `commit.maintenance` enables it synchronously, forces a commit-graph write and verifies that the graph chain exists. When the parent did not supply `GIT_EXEC_PATH`, child comparisons ignore the default helper directory that upstream adds to `GIT_EXEC_PATH` and prepends to `PATH`. Explicit settings are compared.

`index-pack.bytewise` feeds a small pack through one-byte writes. `cat-file.stalled` withholds reads on a large blob once output starts. The runner terminates the command's process group on timeout. State includes worktree hard-link groups as well as symlink targets.

`ignore_matrix.py` compares ignored and untracked status, check-ignore return codes and output for root and directory spellings, negations and tracked paths, newline and NUL input, and negative check-attr warnings. Supply `--kind` to run one format instead of all four.

Scenarios are paired generators. Each `scenarios/*.py` module whose name does not start with `_` exports `cases`, a dictionary mapping unique scenario names to generator functions. Import helpers with `from . import seed, step`. Use `r.setup` for upstream fixture maintenance, yield `step(...)` for a compared command, and restore deliberate corruption before final fsck. `events` captures hook/filter input, environment, lock and decoded index; `state.py` documents normalizations. Reftables are compared by update range and decoded ref/log records including tombstones. Filename salts, blocking and compression are not significant; stack topology and extra tables are. Malformed tables fall back to raw bytes. The unreadable fixture keeps an open descriptor for byte comparison after permission changes. The broken object fixture falls back to raw object storage.

`together.py` checks both alternating schedules against upstream, then concurrent disjoint adds against a serial replay of successes. It also pauses status in a clean filter, stages `b` with upstream and verifies the refresh does not lose the concurrent add. Raise `--writers` and `--steps` in CI. `faults.py` uses timed process-group kills on macOS and Linux. Linux also needs `strace` with syscall injection and permission to trace children. It injects at traced mutation syscall entry for the main writer, not its descendants. Use `--command commit` or `--command index-pack` for commit or pack recovery. Stale locks in the disposable fixture are reported and removed before upstream recovery. Both scripts take `--kind` for one repository kind.

## Mixed schedules

```bash
d=crates/fori/tests/compat
args=(--upstream .work/upstream-install --fori "$FORI_BINARY" --kind sha256-reftable)
python3 "$d/sequences.py" "${args[@]}" --seed 41 --steps 100 --artifacts "$TMPDIR/failures"
python3 "$d/concurrent_mixed.py" "${args[@]}" --seconds 300 --log "$TMPDIR/receipts.jsonl"
python3 "$d/faults.py" "${args[@]}" --sample 50 --seed 41
```

Add `--controls` to each invocation to run the five deliberate losses instead. The sequence controls also check the command recipes against the current dispatch table. `--count` runs consecutive seeds; a short smoke test can lower `--steps`. Each step includes its original timestamp, worktree, edit, client and arguments. An explicit unsupported refusal is counted separately and must leave the fixture unchanged before upstream can perform the step. The first discrepancy saves the original failing prefix (`*.full.json`) and a deletion-minimal replay (`*.json`). Use `--replay FILE` **only with trusted scenarios**: these contain commands and filesystem edits. Shrinking tries short suffixes and chunk deletions down to one step. It checkpoints each reduction and preserves the failing step number, comparison field and affected state key. The oracle is printed first. Each run records every completed step in `KIND-SEED.full.refs.jsonl.gz` under `--artifacts` (default `mixed-failures`; for `--replay` specify an output directory to record). Each JSON line contains the step and both `oracle` and `mixed` ref maps, backing records including linked HEADs, reflogs and stash, and decoded reftable records. The reduced witness has a separate `KIND-SEED.refs.jsonl.gz`. Object-set differences include both sides' object type, reachability from refs, reflogs or index, and exact ref tips. A valid cache-tree row where only upstream invalidated it is accepted only after independently reconstructing the tree from index entries and checking its ID and stored object. The reverse direction remains a difference. Successful `fsck` output consisting solely of dangling-object lines is compared as a multiset. Clone and init share the upstream installation's template directory when available. Pack output is verified by upstream and compared by object IDs, not encoding. A server-info pack list is normalized only when it advertises exactly the indexed packs on disk. A different interleaving of background maintenance can make a failure non-reproducible.

The race log records start/end, command, output, exit and the expected result for each successful writer. Branch names and staged paths are unique; the linked recording branch advances by commits with predictable parents, trees, authors and dates. A second linked worktree pushes stashes; the full stash reflog must retain the accepted sequence. Each epoch pushes a fresh peer tip and fetches a frozen tip of the recording branch. Linux records whether the selected delayed calls were reached; `faults.py --sample N` also traces file and descriptor calls, selecting a syscall occurrence from a successful baseline, including reads. To interrupt another driver, use e.g. `--sample 10 --recipe 'add -A'` with an exact invocation from `mixed_steps.py`. This runs in a linked worktree with a protected stage in the main worktree. Linux alternates sampling mutation sites and all file/descriptor calls. Repeat a logged injection with `--command commit --site renameat:1` (substitute the recorded command, syscall and occurrence) instead of `--sample`. A peer lock must survive the kill unchanged. `--sample` reports missed injections separately and retries up to five times per kill on both platforms. Only actual kills with successful recovery count toward N. A missed explicit `--site` fails. Recovery checks a protected branch and stage before and after an upstream continuation.
