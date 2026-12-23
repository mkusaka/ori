# Raw results of candidate builds

One directory for each candidate, named after the system and the commit of the
build, written by `compat/harness/archive.py` and never changed afterwards:

- `<lane>.jsonl.gz`: the result of every test of the official suite, as recorded;
- `<lane>.meta.json`: commit, hash of the binary, system; `updated` lists scripts
  that were run again with the same binary because they had reached the time limit;
- `report.txt`: the evaluation against the fixed manifest, with every test that
  does not match;
- `comparisons.tar.gz`: the output of `compat/diff/run.py -v` for each case file.

## darwin-99ce1c2f3e1f

`t1092` reached the limit of 1800 s in all lanes, without a failure up to there, and
was run again with 7200 s. The comparisons `stash` (empty log) and `trees` had not
finished; both ended without a difference and are in `comparisons-later.tar.gz`. The 15 unexpected differences of the comparisons are in `cherry_pick`,
`fetch`, `packs`, `receive_pack`, `reset`, `scripts` and `worktree`; they were
attributed to the cases, not to ori, which the audit of the harness has yet to
confirm.
