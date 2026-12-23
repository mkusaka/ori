# Audit of the test harnesses

Question: do the harnesses hide real differences between ori and upstream, by normalisation,
filters, retries, reclassification or changed cases? Audited on `port/lead-fixes` (b836ff7)
with the build `ori-cand4`, on macOS. "Up/up" means that upstream was compared with itself.

`compat/audit/controls/run.py` repeats the negative controls.

## Differences that had been hidden

As found with `ori-cand4`. The orders and the translations are bugs. "gettext", "libcurl" and the
commit in the build options are equal since f2871ea and compared; "SHA-256: RUST" stays documented.

| Difference | Reproduction | Hidden by |
| --- | --- | --- |
| Order of omitted and missing objects. Upstream prints them in the order of its hash table, the same in every run; ori sorts them (`rev_list.rs:848,852`, `repack.rs:378`), although `oidset::khash_order()` has the order of upstream and `fetch-pack` uses it | `git rev-list --objects --filter=blob:none --filter-print-omitted HEAD`; `git rev-list --objects --missing=print HEAD`; `git repack -a --drop-filtered --filter=blob:limit=100 --dry-run` | `\| sort` in `rev_list`, `rev_list_missing`, `repack`, added in the commits that ported the commands |
| Order of the messages about `.gitmodules` and `.gitattributes` blobs that are checked at the end (`fsck.rs:999`) | `git fsck`, `git index-pack --fsck-objects`, `git unpack-objects --strict` with many bad `.gitmodules`: cases `fsck_order` | No case |
| No translations. Upstream's build has gettext and 24 locales, ori has none | `LC_ALL=de_DE.UTF-8 git status` | `LC_ALL=C` everywhere; tests that need the locale is_IS are skipped. Only t0204.7 and .8 fail |
| `git version --build-options`, also in `git bugreport` and `git diagnose`: no "gettext" line, "no commit associated with this build", "SHA-256: RUST" | The command | Filters in `diagnose`, `diagnose.setup`, `scalar`. Only "libcurl" and "compiler info" are documented |
| Two more lines of `GIT_TRACE` ("resolved executable path", "resolved executable dir"), as in a build with `RUNTIME_PREFIX`; the reference is built without | `GIT_TRACE=1 git version` | Filters in `untested`, `notes` |
| Order of the messages of `git multi-pack-index verify` for objects of the same pack. Upstream's comes from the unstable `qsort()` of the C library | Change many offsets in a multi-pack-index and verify it | Sorted in `crates/gitcore/tests/packs.rs`; no case in `compat/diff` |
| Line numbers of C sources in traces | `GIT_TRACE=1 git ls-remote .` | `sed` in `untested`, `ls_remote` |

`git update-server-info` also orders new packs differently (`server_info.rs:144`), but
upstream compares heap addresses: up/up varies (1 of 12, 3 of 12, 2 of 12 runs).

## compat/diff/run.py

| Item | Reason | Evidence | Verdict | Control |
| --- | --- | --- | --- | --- |
| Index: only mode, name, flags, TREE, REUC, sdir were compared | Times and inodes | 399 sampled lines of 14 index-related case files: equal but for the token below | Too wide, narrowed: also size, uid, gid, presence of stat data, all flags, checksum, content of link, UNTR, FSMN, IEOT, EOIE | index: object name, size, owner, extensions, checksum |
| Index: a size of 0 equals any size | An entry changed in the second of the write gets size 0 | Depends on the clock | Necessary | - |
| Index: times | Clock | 162 sampled lines equal | Gap closed: each entry is compared with the file in the worktree: fresh, fresh without nanoseconds, old, no times, no file | index: times |
| Index: token of a file system monitor in FSMN (process number, time), and then the hash in EOIE | Clock, process | Up/up differs in 3 of 3 runs | Necessary, only the token | - |
| Damaged index: only its size | Position of the times unknown | - | Kept; rare | - |
| Names of reftables, `sharedindex.*`, `.merge_file_*` in conflict markers | Random or a hash over times | Up/up varies in every run | Narrow enough. Two tables with the same update range no longer replace each other | - |
| Prefix of the installation | Two directories | - | Necessary | - |
| Modification times | Clock | As above | Gap closed for files and directories: kept, set by the command, or set to another time (such as that of a commit). The times of two changes in one command are not told apart | other modification time, file written again, temporary file |
| Extended attributes | `com.apple.provenance` is the system's | As above | Gap closed, all others are compared | extended attribute |
| Order of stdout against stderr | - | As above | Gap closed: if both have output and nothing else differs, both run again with one pipe for the two | stdout before stderr |
| Were not compared, are now: hard links, mode of the top directory, unreadable directories and files | - | Stable | Fixed | another hard link and others |
| `known:` accepted any difference, even a panic | - | 17 lines, all documented | Too wide, narrowed: `cases/<name>.known` has the exact result | known difference: other message, other status |
| Failure of a setup was only seen in its last status | - | `packs.setup` had failed half-way | Fixed: "fatal: " on stderr stops the run | - |
| `GIT_PROGRESS_DELAY=1000` | Progress depends on the load | With 0, 138 of 139 sampled lines equal; the other one is the token below | Necessary; delayed progress is not tested | - |
| Upstream runs the setup; both use their own servers | - | ori as client of upstream's servers: 169 of 169 sampled lines equal | Interop covers the mixtures | - |
| `/usr/bin` in PATH | Tools | ori has no reference to upstream's build | A helper that ori lacks could be taken from the system; `compat/interop` guards against it | - |

There are no retries. `--again N` is new: it reruns upstream alone and only informs.

## compat/diff/cases

All filters at the end of lines (`sort`, `sed`, `grep`, `2>/dev/null`, `rm`) were removed from
261 lines, and these run with 3 repetitions of upstream: 184 were equal, 19 had a stable
difference (first table; one of the 19 is only the path of upstream's build), 58 vary in upstream itself (times,
process numbers, temporary names, throughput) and keep the filter.

| Item | Verdict |
| --- | --- |
| 69 lines | Filter removed, it had no reason. In 11 of them it hid a difference |
| `range_diff`: `sed '/^-- $/,$d'` | Removed: it dropped all patches after the first signature |
| `scalar:15`, `notes:71`, `untested:132` | Narrowed to the lines that differ |
| `packs.setup:16` | Wrong option: `thin.pack` was empty and 6 cases for thin packs tested nothing. Fixed |
| `hook:15-21` | The hook with a name that is not UTF-8 cannot be made on APFS: weaker on macOS |
| `2>/dev/null` after `git rev-parse` in `stash`, `find \| sort`, `rm` of files already shown | Kept, only inspection |

Changes of cases that had shown a difference:

| Change | Up/up | Verdict |
| --- | --- | --- |
| 716c3e1 names of unpacked files | Varies always | Justified |
| 6188d40 trailing data after a pack | index-pack 2 of 10, then 11 of 60; unpack-objects 6 of 60 | Justified |
| 6188d40, 92ec6d4 `fetch -j2`: sorted, `--no-tags` | FETCH_HEAD 6 of 10, 4 of 10. Sorted, without `--no-tags`: 7 of 50 pairs, and 3 results in 45 runs (38, 4, 3): a tag that both remotes have is noted for one or for both. With `--no-tags`: 0 of 50 (`harness-audit-raw.txt`) | Both justified |
| 92ec6d4 `push --progress` | Only the throughput | Justified |
| 7726809 `sort err` | Varies | Justified |
| c0331e2 `interactive.diffFilter=false` | 3 of 10, 6 of 10 | Justified (SIGPIPE) |
| b836ff7 OLDPWD | Installed upstream and ori are equal; the shell script around the build's git prints the line, and so does a script around ori's | Justified |
| b836ff7 `receive.autogc`, autoDetach=false | Without it 0 of 41 pairs at first, then 8 of 50 under more load: `maintenance.lock` of the detached process is still there or not (`harness-audit-raw.txt`) | Justified |
| None yet: `receive_pack`, `receive.shallowUpdate` with `unpackLimit 1` and progress | 18 of 80 pairs: "Resolving deltas" comes in one packet of the sideband or in two | Not changed: a difference of just this kind is not one of ori |
| b836ff7 `grep -v ^Died` | 1 of 41: status 2 with "Died", or SIGPIPE (141) without it | Justified, but the filter also hid the status. Ignoring SIGPIPE does not help: then "Died" and "Broken pipe" alternate (37 of 80). New line in `scripts` with a program that reads the message and fails: status and text are compared strictly |
| b5494e7 `pack.threads=1` in `pack_objects.setup` | Not measured | Not judged |
| 7e93b26 `known:git mailsplit` became `sed` | errno is not set | Matches the documented difference |
| `archive --exec='printf ...'` | SIGPIPE 5 of 10, 7 of 9, 8 of 8 upstream; ori the same | Agreed that it is a race. The command reads the request first (22 bytes): 40 of 40 equal, nothing is filtered |

## compat/harness

| Item | Verdict | Control |
| --- | --- | --- |
| `report.py` ended with 0 whatever it found | Fixed: 1 for "different", "unsupported", "not-run" and problems | report: all 14 defects ended with 0 before |
| Timeouts, bail-outs, scripts that fail without a failed test, known breakages without a result, tests unknown to upstream | Were not shown. Now "problem" lines. In cand3: t1092 timed out in every lane, t1517 has 31 known breakages without a result | report |
| Classes "environment", "display" | Narrow, listed test by test in `differences.tsv` | report |
| `--update` | Replaces results; now listed as "again" | - |
| Matching by title and occurrence | Sound | "one of two tests with the same title fails" |
| Skipped with upstream too | GPG 321, GPG2 95, GPGSM 33, TTY 132 tests are not evaluated. 86 commands in a terminal by hand: no difference that upstream alone does not show | - |
| Templates and Perl modules are upstream's in all lanes | ori's own are not tested by the suite; compared by hand: equal but for paths; `Git/SVN` is missing | - |

## crates/githttp/tests/http.rs: `http_fetch`

First the test compared everything that a failed walk does, and failed now and then. Then
(508d90b, f5dddae) it left out the requests after the missing object, their "got" lines and
files, and compared only the common beginning of both lists. That was too wide: an ori that
stops at once, or that goes on with the whole graph, passed. 860 walks of upstream against
another server had not varied.

* Upstream does vary with the server of the test: 1000 walks of upstream alone had 5 outcomes
  (981, 10, 7, 1 and 1 times). In 18 of them only the order of the messages differs ("got" of one
  object before or after the "walk" of a commit); in one the walk got two more objects. Raw results:
  `harness-audit-raw.txt`; repeat them with the ignored test `failed_walks_of_upstream`.
  The cause is in `http-walker.c`: while it waits for one object it goes on with those that are
  queued, and what is done depends on the turns of `curl_multi_perform()`.
* Now everything is compared strictly, with one request at a time also the order of messages and
  requests and the size of unfinished files, which had not been compared before. Only if there is a
  difference, upstream alone is run again, in blocks of 20 up to 300 times, and one of these runs has
  to be exactly like that of ori. "upstream varies", the counts and the difference are printed then,
  also if the test passes (`.config/nextest.toml`).
* In the virtual machine for Linux upstream varies far more: 301 runs had 69 outcomes, 38 of them
  once, so that one of eight right runs is like no other. If the first run of ori is not found, 20
  further ones follow, of which more than half have to be like one of upstream's. A walker that is
  wrong in most runs still fails, one that is wrong in fewer would pass; the count is printed.
* What is left: an outcome that ori has always and upstream in 1 of 100 runs would pass, but be
  printed in every run. One that upstream has in 1 of 1000 runs can fail without a fault of ori.
* Controls, `failed_walks_are_told_apart`: the walker of ori, changed to stop at once or to fetch
  all other objects, is noticed; the same program without the change is not.
* Waiting for open connections in `take_log()` is justified and hides nothing.

## Rust tests, compat/interop

* Without upstream the tests say "SKIPPED" and pass. Now they fail if `ORI_WORK` is set but has no upstream.
* No retries in nextest. `fsmonitor_daemon.rs` repeats only if a trace shows lost events, then fails.
* Weak, not changed: 88 uses of `from_utf8_lossy` hide which invalid byte was printed;
  `compare_damage()` in `packs.rs` returns early on a message of ori; `shallow.rs`, `index.rs`,
  `commit_graph.rs`, `packs.rs` sort (the output of libraries, not of commands).
* `compat/interop` has its own controls, a guard against other programs and explicit rules. `self_test.py --controls` finds all
  mistakes, also with the stricter `index()` that it shares with `compat/diff`.

## compat/faults/run.py (6d452d4)

| Item | Verdict |
| --- | --- |
| Selection with `--every N`: every N-th step of ori, and the same step (operation, path, how often) of upstream | Right: numbers would not match, because the number of writes differs. Steps that only upstream has never get a fault, but the comparison of the steps reports them |
| Writes are left out of the comparison of steps | Justified by stdio. A write without a counterpart is only judged by itself ("without a counterpart" is printed) |
| A violation that upstream shares at the same step is dropped | Justified, but only shown with `-v`: its number should always be printed |
| Messages under a fault | Not compared, and not said in the description. Gap |
| Content of files that are left | Not compared, only the names. Gap, except for what fsck and the references show |
| `--children`: upstream runs up to 5 times until one run is equal to that of ori | Sound in principle. But ori runs once, and that upstream had to be repeated is not printed: a result that upstream has rarely and ori always is accepted in silence. Print the number of runs |
| `--children`, signal to the group: messages are not compared | Too wide, but hid nothing: with the messages, 87 signals (29 children, format files) gave no finding. Upstream varied in 4 of them (filter with TERM and HUP, clone-pack with TERM and INT), which the repeated runs settle. Remove the exception |
| `--parallel`: "nothing may fail for another reason than a lock" | Not checked: errors are printed, not counted |

## compat/bench

`bench.py` could claim parity wrongly. Fixed, and tried with implementations that fail, do
nothing, or are upstream itself:

| Item | Now |
| --- | --- |
| A script that failed with both implementations in the same way was at parity | Every script and check must end with 0 |
| The detached `git maintenance run --auto` of commits, merges and fetches was not waited for: it could disturb the next timed run, often that of the other implementation, and its fsyncs were counted or not by chance | Waited for by an inherited pipe; its time is recorded |
| Only the last 100,000 bytes of a check were compared, so HEAD and the tree were missing if many files differed | Hash of everything |
| `--resume` with another build put results of two builds into one session | Refused |
| A session with `--runs 1`, one with `--locks`, and the same label given three times counted | They do not count |
| The order of the implementations was the same in all sessions | Depends on the label |

The criteria and workloads are unchanged. The counts of fsyncs are what each implementation says
about itself in trace2; on Linux `strace -c` should confirm them. The upstream build has no
translations (`share/locale` moved away), which can only make upstream faster. No valid session
exists yet: the load of the machine is far above the limit.

## compat/linux (port/linux, 1d80eca)

Image, packages, compiler and virtual machine are pinned, nothing of the host is visible, there is
no network and no other Git. Upstream's reference must exist before ori runs, and
the manifest cannot be written twice. Skips of upstream there are those of the platform or of the
scope (Windows, case-insensitive files, SVN, EXPENSIVE, root); GPG, GPGSM and TTY do run, unlike on macOS.
Packages could still enable HTTP2 (1 test), PERLJSON (1), HIGHLIGHT (3) and AUTOIDENT (1).

| Item | Now |
| --- | --- |
| `manifest/generate.py` ignored time-outs, bail-outs and missing results of upstream: these tests would have left the denominator | Refused. For macOS it still writes the same manifest |
| Failures of upstream leave the denominator as well | Listed: each has to be checked alone before the manifest is committed. On macOS it is only t5324.23 with SHA-256 |
| `lane.sh build` set neither the commit nor the translations | Set |

Known differences on Linux: `<name>.known` is common and recorded on macOS. `--record-known` on
Linux writes `<name>.linux.known` with only those entries that are different there; they take
precedence on Linux only. Candidates are `plumbing` (text of `errno`) and `diagnose` (CPU, zlib). Look at
each before it is committed. The code for extended attributes on Linux has not run yet.

## Not looked at, or only in part

* The official suite was not run again with `ori-cand4`; numbers of tests are from cand3.
* `compat/diff` was not run completely with the stricter comparison: `packs` and `archive`
  completely, 399 lines of 14 case files, 169 with mixed servers, and all changed lines.
* The Rust tests were read and compiled, not run. `compat/faults`: only `--controls` and the
  signals to the group were run.
* Windows was not looked at.
* `b5494e7` (`pack.threads=1`) was not measured.
