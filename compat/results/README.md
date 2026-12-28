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

## darwin-d3b8a8f3c841, linux-d3b8a8f3c841

The commit is adb16984 in the published history. Cases whose reason is not published yet are left out of these records (47 of
compat/diff, 4 of compat/wire with 8 of its areas, one script of compat/state); the numbers here are without them. They were run and have no
other result than the known one.

| Comparison | macOS 27.0 | Linux |
|---|---|---|
| Official suite, tests of the manifest that match | 125,481 of 125,533, 52 not run (t1517) | 127,961 of 128,013, 52 not run (t1517) |
| `compat/diff`, 24,454 cases | all equal or known | 4 unexpected, 2 equal apart from SIGPIPE, the others equal or known |
| the same with `--processes` | the lines that are not equal are explained | the same |
| the same in German | only messages that ori does not translate, and 3 times | not run |
| `compat/faults`, all parts | 1523 parts, 85,578 faults, no finding, none left uncompared | 1525 parts, 85,307 faults, 1 finding (a race of messages), none left uncompared |
| `compat/faults --listing`, 99 parts | 76 findings | 76 findings |
| `compat/state`, 945 scripts | 93 lines of findings, all known; every varying line is explained | the same |
| `compat/wire`, cases (1130 as client, 1130 as server, 286 both) | equal, but 4 where both programs wait for ever | the same, and 2 lines that vary with upstream alone |
| `compat/wire`, transport cases (2778 for each role) | equal | equal, but 3 times the order of messages |
| `compat/wire`, official scripts with both programs, forced protocol versions, GPG | no difference | no difference |
| `compat/fuzz`, 9,600 cases of seeds 1-200 | 45 not equal, each examined: no mistake of ori | not run |

- `--listing`: all are `git gc`, "failed to run repack" (or "prune") where upstream prints "(null)"; no status and no file differs.
- `compat/diff` on Linux: upstream has no memory for `pack-objects --window=1000000000` (two lines), one race of messages, and one case in which
  a file changes twice within one step of the clock, as often with upstream as with ori.
- `compat/faults` on Linux: the sequence of steps at the index depends on the second. 258 faults did not meet theirs again at first. 63 did when they were
  repeated (`again-round-1`, `again-contents-2` and further ones), and 195 with a harness that lets two steps wait (`again-actions`: all 1,074 faults of this sequence).
- `compat/faults` on macOS: 9 faults did not meet theirs at first; `again-round-1` has them.
- `compat/state`: the rare forms of the times in an index are in 123 runs of ori and 138 of upstream on Linux.

## Runs in GitHub Actions after d3b8a8f

These are not candidates, and their records are not kept here: they cover what was not run with d3b8a8f, and the changes since
(`rev-list --test-bitmap`, translated messages). The sources of ori are those of 8868cb89 in all of them.

| Run | What | Cases, each with one result | Not run | Not equal to upstream |
|---|---|---|---|---|
| 52176907924, Linux | official suite, tests of the manifest | 127,961 of 128,013 | 52 (t1517) | none |
| | `compat/diff` | 24,628 | none | 32 known, 3 only by SIGPIPE, 2 explained |
| | the same with `--processes` | 24,628 | none | 2 known, 6 only by SIGPIPE, 46 explained |
| | the same in German | 24,628 | none | 32 known, 1 only by SIGPIPE, 5 that vary with upstream alone |
| | `compat/fuzz`, seeds 1-200 | 9,600 | none | 156, each examined: no mistake of ori left |
| | `compat/faults` | 1,525 parts, 85,498 faults, 720 signals | none | 12 known, 2 races of the last message |
| | `compat/faults --listing` | 99 parts | none | the 76 messages of `git gc` that are known |
| | `compat/state` | 944 scripts | none | the 93 lines of findings that are known |
| | `compat/wire` | 21 units | none | 4 cases where both programs wait for ever |
| 52159867391, Linux | all of these, with another division into jobs | the same numbers of cases | none | the same, but for races |
| 52159875799, macOS 26 | official suite with a terminal, four lanes: the tests that need one | 568 | none | none |
| | the other tests of these scripts | 12,090 | 774, which upstream skips as well | none |
| 52159922133, macOS 26 | `compat/diff` | 24,628 | none | 32 known |
| | the same with `--processes` | 24,628 | none | 32 known, 5 documented, 1 that varies with upstream alone |
| | the same in German | 24,628 | none | 32 known |
| | `compat/fuzz`, seeds 1-200 | 9,600 | none | 112, each examined: no mistake of ori |
| | `compat/faults` | 1,523 parts, 85,578 faults, 720 signals | none; 35 faults did not meet their step again and were compared in a repetition on macOS 27 | 1 race of the last message |
| | `compat/faults --listing` | 99 parts | none | the 76 messages of `git gc` that are known |
| | `compat/state` | 944 scripts | none | 93 lines of findings that are known |
| | tests that need a terminal, four lanes | 568 | none | |
| 52159887282, macOS 26 on Intel | official suite, results compared one by one | 135,704 | 192 (t1517), and 50 scripts that upstream skips as well | none |
| 52159897959, macOS 26 on Intel | `compat/diff` | 24,628 | none | 30 known, 1 only by SIGPIPE, 5 explained |

- On Intel, three of the five lines that are explained have another text of libcurl: upstream was linked with that of Homebrew and ori with that of
  macOS. The other two are lines of the known differences whose output also depends on the machine. Of the tests of the official suite,
  2 fail with both programs.
- `compat/state` on macOS 26: the lines that vary beyond the known rules come from the time (dates, the second in which a file was written, which of several packs
  of one second is preferred, how often a test asks whether a daemon has ended) or from the order in which processes write. Both programs give both forms when the
  commands are repeated, but for one order of the messages of a failing clone (t0411), which was seen with ori only.
- The 35 faults of `compat/faults` belong to `git merge --autostash` with reftable, killed in a sequence of steps that depends on the second.
- The last job of run 52159922133 confirms the numbers: each step has as many results as the whole has cases, before and after the division.
- Before the two changes, 204 of 24,454 cases in German and 2 of the 9,600 cases of the fuzzer were not equal because of ori.
- `cat-file --batch-command` with a server that is cut off: `upload-pack` ends by SIGPIPE in 819 of 1,931 runs with upstream and in 757 of 1,696 with ori.
- `compat/state`: 38 and 40 lines vary in a way that these runs alone do not explain. 5 of them are in both runs: the order of a trace, the process ID in
  it, times in an index, and names of temporary packs.
