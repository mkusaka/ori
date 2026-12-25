# Raw results of candidate builds

One directory for each candidate, named after the system and the commit of the
build, written by `compat/harness/archive.py` and never changed afterwards:

- `<lane>.jsonl.gz`: the result of every test of the official suite, as recorded;
- `<lane>.meta.json`: commit, hash of the binary, system; `updated` lists scripts
  that were run again with the same binary because they had reached the time limit;
- `report.txt`: the evaluation against the fixed manifest, with every test that
  does not match;
- `comparisons.tar.gz`: the output of `compat/diff/run.py -v` for each case file;
- `faults.tar.gz`, `wire.tar.gz`: records and logs of `compat/faults` and `compat/wire`;
- `commits.txt`: the commits of the binary and of each harness, `sha256.txt` the installed files.

## darwin-99ce1c2f3e1f

`t1092` reached the limit of 1800 s in all lanes, without a failure up to there, and
was run again with 7200 s. The comparisons `stash` (empty log) and `trees` had not
finished; both ended without a difference and are in `comparisons-later.tar.gz`. The 15 unexpected differences of the comparisons are in `cherry_pick`,
`fetch`, `packs`, `receive_pack`, `reset`, `scripts` and `worktree`; they were
attributed to the cases, not to ori, which the audit of the harness has yet to
confirm.

## darwin-d32ccc58381c, linux-d32ccc58381c

| Comparison | macOS | Linux |
|---|---|---|
| Official suite, tests of the manifest that match | 125,481 of 125,533, 52 not run (t1517) | 127,961 of 128,013, 52 not run (t1517) |
| `compat/diff`, 24,424 cases | 24,367 equal, 56 known, 1 unexpected | 24,364 equal, 56 known, 2 equal apart from SIGPIPE, 2 unexpected |
| the same with `--processes` | 24,351 equal, 2 known, 1 equal apart from SIGPIPE, 70 unexpected | not run |
| `compat/faults`, all parts | 1523 parts, 85,578 faults, no finding, 12 known | 1525 parts, 85,498 faults, no finding, 12 known, 1 not compared |
| `compat/faults --listing`, 99 parts | 76 findings | 76 findings |
| `compat/wire`, cases (1134 as client, 1134 as server, 286 both) | 2549 equal, 4 where both programs wait for ever, 1 order of messages | not run |
| `compat/wire`, transport cases (2786 for each role) | 5571 equal, 1 mark of the runner | not run |
| `compat/wire`, official scripts with both programs, forced protocol versions, GPG | no difference | not run |

What is unexpected or found has a cause in each case:

- `compat/diff`: on macOS one more keep-alive line of a slow upstream; on Linux upstream has no memory for `pack-objects --window=1000000000`.
- `--processes`: 54 known lines whose processes differ for the reason that makes them known, 15 lines with a documented difference
  of messages, and one race in which `pack-objects` of the server ends normally or by SIGPIPE with either program.
- `--listing`: all are `git gc`, "failed to run repack" (or "prune") where upstream prints "(null)"; no status and no file differs.
- `compat/faults` on Linux: upstream did not end within 180 s after one KILL in `git submodule add` (sha256, reftable), so this one says nothing.
