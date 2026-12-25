# Audit of the test harnesses

Question: do the harnesses hide real differences between ori and upstream, by normalisation,
filters, retries, reclassification or changed cases? Audited on `port/lead-fixes` (b836ff7)
with the build `ori-cand4`, on macOS. "Up/up" means that upstream was compared with itself.

`compat/audit/controls/run.py` repeats the negative controls.

## Differences that had been hidden

As found with `ori-cand4`. The orders and the translations are bugs. "gettext", "libcurl" and the
commit in the build options are equal since f2871ea and compared; "SHA-256: RUST" stays documented. The
orders of hash tables (6659234, `docs/iteration-order.tsv`), the lines of `GIT_TRACE` (844bf88) and the
three remarks about `--children` and `--parallel` below (0b102d8, c783655) are done.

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
| Several shared indexes | Their names are hashes over times | Only the first one read was compared strictly, a matter of chance: 14 of 24 repetitions of one line differed | Too wide and unstable, fixed in 18043fc: each strictly, ordered by content; 24 of 24 equal | index: owner in the older, in the newer of two shared indexes |
| Index: token of a file system monitor in FSMN (process number, time), and then the hash in EOIE | Clock, process | Up/up differs in 3 of 3 runs | Necessary, only the token | - |
| Damaged index: only its size | Position of the times unknown | - | Kept; rare | - |
| Names of reftables, `sharedindex.*`, `.merge_file_*` in conflict markers | Random or a hash over times | Up/up varies in every run | Narrow enough. Two tables with the same update range no longer replace each other | - |
| Prefix of the installation | Two directories | - | Necessary | - |
| Modification times | Clock | As above | Gap closed for files and directories: kept, set by the command, or set to another time (such as that of a commit). The times of two changes in one command are not told apart | other modification time, file written again, temporary file |
| Time at which the command started | The clock of file systems is a tick or more behind `clock_gettime()` on Linux | In a virtual machine new files seemed to be set to an old time | Fixed: taken from a file made just before | - |
| Times that a command sets to the current second | `utime()` with `time(NULL)`, as `commit-graph write --split` does for the layers, gives the start of the second, which is before the start of the command | "set to" with the second: equal only if both programs started in the same second | Fixed: a time without a fraction counts as set by the command from the second of its start on | - |
| Statuses of a line with `alarm()` | The signal ended the observer, whose child `git` went on with the output of the line open, until the limit of 600 s, or for good if the run was stopped before | The three known lines of `grep_loop` took 600 s and a processor each, and "timeout" was recorded as a status | Fixed: a line with `alarm()` is not observed; its own status is compared as before, but not those of other commands in it (`damaged`, `fmt_merge_msg`). What is left in the process group of a line is ended after the wait, and still reported, also if only one side leaves it | a process left behind, a process left in the group |
| The second in which the setup ended | An index written in the second of a file's time has suspect entries (`has_racy_timestamp()`), and the next command writes it again | The first command after a setup, always upstream's, differed from all later ones, of both programs: `status` twice with the untracked cache in `trace2` | Fixed: the first command starts in the next second. The suspect state itself is made with set times in `racy` | - |
| `--upstream` through a symlink, as in a worktree | The wrappers of upstream name the real directory in `GIT_TEXTDOMAINDIR`, the runner named the symlink to ori | 19 lines of `shell_scripts`, whose hooks print the environment | Fixed: the runner takes the real directory | - |
| Status of commands in the middle of a line, in pipes and in `$(...)` | Was not compared unless the line prints it: `compat/audit/statuses.py` lists 8,684 of 21,426 commands, in 4,082 of 13,117 lines | - | Gap closed: these lines run once more with observers in place of the programs. 5 commands are not observed (`$!`, `waits:`) | hidden exit status; all 12 lines of `scalar` that e7a84b2 and c0b724c changed |
| An end by SIGPIPE of such a command | `git log \| head -1` ends with 0 or SIGPIPE, depending on the time | Counted as 0 from the first version with observers (aaad525) up to 0d77fc6, for every observed command: also for those in the 5,918 of 7,597 observed lines that have no pipe, and for commands beside a pipe. **All runs with these versions hid it if one program alone ended by SIGPIPE there**; before aaad525 these statuses were not compared at all. The status of the whole line was never changed | Fixed: every status is recorded as it is. 0 and SIGPIPE are accepted only for a command whose output or errors go to a pipe, and the line is then in a class of its own, not "equal". `$(...)` is a pipe, too, though its reader does not end early. The test for a pipe missed one in 5 of about 25,000 lines, cause not known: the mark alone is no difference any more | ten with SIGPIPE, SIGTERM, SIGKILL and the mark |
| Time limits | 600 s for each run of a line, `alarm` and `--timeout` in lines | A loaded machine (load above 100 on 24 December). Up to 0d77fc6 a limit that both met in the run with one pipe or in that for the statuses, or that a line has itself, counted as equal, and nothing recorded it or the time of a run. Whether it happened in runs before cannot be told from their results | Fixed: "not run (time limit)", with one program or both, exit status not 0. The results have the seconds of each run and all statuses. Not seen: a loop in a line that gives up (`file_places`, `scalar`, `stderr_writes`), a limit after which git goes on | nine, in each run of a line |
| Processes left in the background, such as `git maintenance run --auto --detach` | They change the repository while it is read | The runner failed on a lock file that vanished; `maintenance.lock` was a false difference on macOS | Fixed: the runner waits for them. One that stays for 60 s is unexpected, also with both, and an error in a setup: the lock of maintenance that a setup had started stayed in the copies (`hook`). The pipe that they inherit has a number from 100 on; at 4 to 12 it changed what `GIT_TRACE=5` does | a process left behind |
| Files that change while the runner reads them | A process that nobody waits for | On Linux a lock file of a detached `git maintenance` vanished between `os.walk()` and `lstat()` and ended a run after 5174 cases. This rests on the traceback and the order of the results; it did not happen again in 50 tries | Fixed: an unexpected result of that line, and the run goes on with a new copy | files that come and go |
| Times in the header of `pubring.kbx` | GnuPG writes the time at which it made the file | Up/up differs in 3 of 3 runs on Linux | Necessary, only these 8 bytes | keybox: other times (not found, as intended), other flags, another key |
| Order of events in trace2 of a process that detaches | After `daemonize()` two processes write under the same session | Up/up varies. With each write delayed by a preloaded library, upstream and ori both produce all 10 orders, the same one for the same delays (`.work/runs-linux/trace2-order`). The text of one variant that only ori had shown, in 1 of 100 runs, was not kept | The case lets maintenance run in the foreground | - |
| Clock tick of Linux | A file written in the tick of an index update has the times of its entry | 8 lines differed in one run. All 8 without the wait, 100 runs each: every line has two results, only in whether an entry has the times of the file, and both programs give both (`.work/runs-linux/clock-tick`; how often each comes says nothing, as another comparison ran in the machine) | Such writes wait for 0.1 s; `racy` has the state itself, with fixed times | - |
| Extended attributes | `com.apple.provenance` is the system's | As above | Gap closed, all others are compared | extended attribute |
| Order of stdout against stderr | - | As above | Gap closed: if both have output and nothing else differs, both run again with one pipe for the two | stdout before stderr |
| Were not compared, are now: hard links, mode of the top directory, unreadable directories and files | - | Stable | Fixed | another hard link and others |
| `--processes`: nonce of a push certificate | Its first part is the time | - | Only the time is replaced. The hash is computed again as in C (HMAC with the key "<directory>:<time>" and the text of `receive.certNonceSeed`), and a wrong one is marked. A mask for all of it would have hidden that ori had the key and the text of the HMAC swapped (69984fa) | processes: wrong, short hash of a nonce |
| `--processes`: random names (keys and signatures, crontab, `git send-email`, shared indexes, `git refs migrate`) | `mkstemp()` | - | Only the random letters, with their exact number and alphabet. All places where the same name occurs are listed together, so that a program that uses another name in one place is seen | processes: another, short name of a key, header, directory, shared index; letter that no name of a key has |
| `--processes`: time to connect in errors of `git-remote-http` | curl | "after 0 ms" against "after 2 ms" | Only this number, in "Failed to connect to ... after ... ms" | processes: another time to connect (not found, as intended), another port in an error |
| `--processes`: the place that upstream was built for, in errors | `.work/upstream-install`; upstream runs in `.work/upstream` | "&lt;prefix&gt;-install/etc/gitconfig" against "&lt;prefix&gt;/etc/gitconfig" | Only this place, only of upstream | processes: the place of upstream from ori, another place beside upstream |
| `--processes`: `GIT_TRACE` of a line that starts `git merge-resolve`, `merge-octopus`, `merge-one-file` or `submodule` | Scripts of upstream, programs here (known-differences.md) | `git-sh-i18n--envsubst` against the commands that the script starts, 3 lines of `commit_walks` | These lines are left out, as before, now also if the line sends the events elsewhere, as `commit_walks` does. The commands of the scripts are compared by the events otherwise. Those of `git merge` with two heads there compared by hand: the same in the same order | The same three lines |
| `--processes`: session ids in the output of a hook | Clock, process | - | Only an id that a traced process really has, by what that process is | processes: another session, session without the parent |
| `--processes`: programs in `libexec/git-core` | Upstream runs in its build directory, where they are beside the others | - | Necessary | - |
| Tests that watch directories (`compat/events.tsv`) | macOS gives no events while `fseventsd` starts again, which happens by intention when it has grown too much | Forced, upstream and ori fail alike | Most lines of `scalar` and `scalar_clone` have a program that only listens, so that they do not depend on it. The other tests run again only if they are in that list, failed, and `fseventsd` started within their run (`compat/events.py`); after four such runs they are "not run", never equal. A line in which the monitor had no events is unexpected also if both sides fail alike | events: 6 for each of two runners, with made-up start times |
| Load of our runs on `fseventsd` | - | Counted, not measured at `fseventsd`: a full run of `compat/diff` (18473 cases) makes about 70,700 copies of its directories, about 17.1 million created entries and as many removed ones. The most are in `stash` (1.39 million), `checkout` (1.08), `add_patch` (1.07), `index` and `reset` (0.66 each). The official suite and `compat/faults` are not counted | Open: fewer jobs lower the rate, not the number | - |
| A control could be "found" because `mistake.py` itself had failed | - | Seen in two controls while they were written, none of them committed | Fixed: such a control is wrong, for all of them; what only the trace says must be found in the processes | - |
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
| b836ff7 `grep -v ^Died` (since replaced by a mail that is larger than a pipe: always SIGPIPE) | 1 of 41: status 2 with "Died", or SIGPIPE (141) without it | Justified, but the filter also hid the status. Ignoring SIGPIPE does not help: then "Died" and "Broken pipe" alternate (37 of 80). New line in `scripts` with a program that reads the message and fails: status and text are compared strictly |
| b5494e7 `pack.threads=1` in `pack_objects.setup` | Not measured | Not judged |
| 7e93b26 `known:git mailsplit` became `sed` | errno is not set | Matches the documented difference |
| `archive --exec='printf ...'` | SIGPIPE 5 of 10, 7 of 9, 8 of 8 upstream; ori the same | Agreed that it is a race. The command reads the request first (22 bytes): 40 of 40 equal, nothing is filtered |

## compat/harness

| Item | Verdict | Control |
| --- | --- | --- |
| `report.py` ended with 0 whatever it found | Fixed: 1 for "different", "unsupported", "not-run" and problems | report: all 14 defects ended with 0 before |
| Timeouts, bail-outs, scripts that fail without a failed test, known breakages without a result, tests unknown to upstream | Were not shown. Now "problem" lines. In cand3: t1092 timed out in every lane, t1517 has 31 known breakages without a result | report |
| `t1517`, 13 tests in each lane that do not run with ori | They are second copies. The script makes its tests for each program in the exec path, without the suffix; upstream's build directory has ten scripts twice, as `git-submodule` and `git-submodule.sh`. ori is tested as installed, where each is there once, and passes that one test. They stay in the denominator as "not run" | - |
| Classes "environment", "display" | Narrow, listed test by test in `differences.tsv` | report |
| `--update` | Replaces results; now listed as "again" | - |
| A machine without processes left (24 December, 05:09 to 05:22) | Not noticed: tests that expect a failure pass, two sides fail alike. `compat/exhaustion.py` records the number; scripts that ran at more than 80 % of a limit, or without a record, are now a "problem". Runs made before have no record and so get one, too | report: 7 cases |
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
* So the server of the test takes 10 ms for each object if there is one request at a time: then one
  transfer ends in a turn. In the virtual machine for Linux, 301 walks of upstream alone had 8
  outcomes without this pause, 1 with it, and 4 (297, 2, 1 and 1 times) with it and three times as
  many busy processes as processors. While other tests were running, there had been 69 without it.
* Everything is compared strictly, also the order of messages and requests, the size of unfinished
  files and the content of finished objects. Ori runs five times. If one of these runs is not like
  that of upstream, upstream alone runs again, in blocks of 20 up to 300 times. If there is still none
  like it, more than half of 25 runs of ori have to be like one of upstream, and all of them, without
  exception, have to stay within what upstream does: exit code and output, and for each message,
  request and file the lowest and the highest number in a run of upstream (`outside()`).
  This rule alone would not do: without the pause, 3 of 301 runs of upstream itself break it.
* "upstream varies" or "ours varies", the counts and the differences are printed, also if the test
  passes (`.config/nextest.toml`). What is left: a wrong order in fewer than half of the runs of ori,
  with the same messages and requests as upstream has, passes if upstream never has it, and is printed.
* Controls, `failed_walks_are_told_apart`: the walker of ori, changed to stop at once or to fetch
  all other objects, is noticed, also if only one of four runs is like that; the same program without
  the change is not.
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
| `--parallel` from 0b102d8 to fd0eeaf | Counted, but one pattern of the accepted races was empty and accepted every message. Fixed in fd0eeaf. An accepting pattern that matches the empty string now stops each tool at its start (`compat/patterns.py`), and `--controls` has a writer that fails with an unknown message |

| Time limits and steps that were not reached again, up to 26116f6 | A command under a fault that met the limit on both sides was "like upstream", without a finding and with exit status 0; a fault whose step was not reached in five tries was only counted in the text; a limit of a command that follows ended the tool, and the pair had no record; "goes on" after a signal could be slowness; the wait for processes left behind ended in silence. Now each of them is "not compared", with side, command and duration in the record, the other steps go on, and the exit status is not 0. `--controls` has each case on one side and on both |
| Attempts before an equal one | Were not recorded. Now they are |
| Random names, up to a06c5b6 | The name of GNU sed's temporary file within a message, and the process number in `fast_import_crash_<PID>`, were compared: 22 findings on Linux that were none. The text of that report was not compared at all, and two files whose names differ only in what is random counted as one. Now both names are left out in this form only, the report is compared but for process numbers, time and pack name, and the files are counted |
| Steps that depend on the second, up to 6f1a7a2 | Whether an index with racy entries is written again depends on the second. The first recording was made in the second in which the setup ended, or a second began during it, and then its steps were not reached again: on Linux 691 of 989 faults of `pull-rebase` with files and 1281 of 1567 with reftable were "not compared" (never equal). A step at the same number and with the same name counted as reached although other steps at the index were before it. Now nothing starts in the second of the setup; what is faulted are the steps that most recordings of both programs have; they are looked for ten times instead of five, from the same part of a second; the steps at the index before them must be the same; sequences that only show when a second begins during the run are looked for, and faulted if both programs have them, "not compared" if one has them alone; another exit status then is a finding. `--controls` has programs for each of these |
| Sequences that show only when a second begins during the run, e1de7c8 | Were looked for by eight starts at different parts of a second. For `merge-autostash` the start must hit about 0.04 of a second, which is not the same for both programs: of two complete runs on Linux one found the second sequence, with 130 of its faults "not compared", and the other found none and ended with status 0. Now the observer holds the command at one step until the next second has begun, once for each step at the index, and faults in such a sequence are made with the same hold. The number of sequences found and faulted is always printed; `--sequences NAME=N` makes fewer than N "not compared". `--only` runs named faults, those that were not compared in a run, or one sequence, and says how many of how many. `--controls` has programs for each |
| Names in messages, up to 6f1a7a2 | `info/refs_XXXXXX` and `objects/info/packs_XXXXXX` were compared within messages: findings that were none |
| Controls and starts that depended on chance, up to 6f1a7a2 | The writers of "limit of a parallel writer" and "unexpected" failed at some calls only, so that a run could pass without one; now it is the first call. The time of the writers began before their worktrees were made. The script that ignores SIGINT was written while other threads started processes, which Linux can refuse with "Text file busy" |
| Faults on reads, up to 1111a6a | The plan has none: opendir, readdir, open for reading and read are not steps, and nothing changes a repository while a command reads it, except in `--parallel`. So its 1523 parts say nothing about either. That 19fe155 lists all loose references of a directory before it reads the first, where upstream reads each within the loop, was found by a call trace, not by this plan: all of its parts for 19fe155 were run, and none has a finding from it. Now `--listing` has parts of its own (`listing.tsv`, counted apart). There these calls are steps, each fails with EIO and with EACCES, and a command is held at each of them, the same one by kind and name for both programs, while upstream's git changes, deletes, creates or packs references. The order of the steps is compared. It finds the difference in 19fe155 both by the order and by the values that are shown. `--controls --listing` has a program that reads after the loop and one that says nothing about what it cannot read. Not covered: reads of objects, packs, the index, worktrees and reflogs; a change between an open and its read, which cannot be seen because references are replaced and not written; for reftable only `for-each-ref`. Both programs must see the names of a directory in the same order: copies made with `cp` keep it on APFS (60 of 60), and on Linux on ext4 and tmpfs (20 of 20 each) |
| `git gc` when repack or prune fails | Only errors on reads reach it: upstream then names the command from arguments that it has cleared, "(null)", ori says "repack" or "prune" (known-differences.md). Exactly this line is recorded as "known", everything else being equal, and counted apart; `--controls` has 16 cases with one further difference, which stay findings |
| Failures of the parallel writers | Were counted for both programs together, and "File exists" of `update-ref` not at all. Now all are counted for each side |

The runs of `--parallel` made with the empty pattern:

- Five logs of 23 and 24 December (macOS) were read again with the patterns of fd0eeaf: 28 blocks. A
  pattern covers all failures of the writers: 76 with upstream (10 blocks), 84 with ori (10 blocks) and
  106 with both mixed (8 blocks); 0 are not covered. The logs belong to older builds and say nothing
  about the release candidate.
- Every other run since 0b102d8, without a log: failures of the writers not checked.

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

## compat/state (port/wave3-index, 7ab5fbc)

Read completely; own mistakes were put into made-up runs, into copies of the recorded runs
(`.work/state/316fd2e`, 145 scripts, t0000 to t1460) and into real files. The scripts and a copy of the
harness are in `.work/runs/state-audit`. "Missed" means: nothing is reported, or the class is
"nondeterministic", which the summary only counts. Nothing is fixed here; the owner has the list.

| Rule | Mistake that is missed | Better |
| --- | --- | --- |
| Order of children: ignored if the moved process overlaps any other, in upstream's run or in ori's | ori starts children at the same time and swapped where upstream runs them one after the other (`self_test.py` even expects this). Commands swapped while a daemon runs | Only pairs that change places, and only if these two overlap in upstream. Report if only one side overlaps |
| Processes | ori runs a program that is not observed, such as the system's git; another directory of the program; another current directory of a child (recorded, not compared) | Report `observed`, program and `cwd`, with an exception for the scripts that are programs in ori |
| A path is reported at the first test that differs, and again only after it was equal | Everything after a harmless difference: all object names in the index of t0027 set to zero from test 200 on, in every run of ori (226 places). The same is found in t0020 | Compare again whenever either side changes, and classify each |
| "Nondeterministic": the same lines as upstream has in either run, as a multiset | Events in another order, in every file that contains times: t0610, second half first. In t0500, without a second run of upstream, it is found | If the normal forms of upstream's runs are equal, ori must be equal; otherwise only orders that upstream has |
| "Nondeterministic": words that vary in upstream | Any word: `(null)` in place of a hash | The same shape: hexadecimal of the same length, number |
| Objects with names that vary | A wrong commit of the same type and size, e.g. with another parent. The content is not even stored, so the 12 objects of t1410 cannot be checked later | Store the content, with times as `<now>` and names replaced by those of the normal forms |
| Marks of racy entries: "proven" or "nondeterministic" for every script | An ori that never sets the size to 0: the clock is forced only for upstream | Run ori with `tick` and `tock` as well and compare with upstream under the same clock |
| tar | Times, owners, the commit in the header, and tracked files named `._*`: silently equal, also for `git archive -o`. For stdout the bytes are compared | Only for tar files that Git did not write, or if upstream varies |
| zip | Time, comment with the commit, compression: silently equal, although the text says "that contain the time of the clock" | Only if upstream varies |
| Packets | One packet `a\nb` for two; the text `0000` for a flush | Mark the start of each packet |
| Bytes that are not UTF-8 | The byte ff for the text `\xff` | Compare the bytes if nothing was replaced |
| Reftable: only refs and logs are shown, the raw bytes are not kept | Wrong checksum, positions in the footer all 0 | Check the footer; keep the raw hash as for packs |
| Loose objects | Another compression level | Keep the raw hash |
| multi-pack-index, `.mtimes` | Wrong checksum | Check it |
| Not compared and not in NORMALISED | Modification times, extended attributes; order of stdout against stderr | State it, or compare as `compat/diff` does |

Rules that are right: positive controls for order, stdout, missing events, members of tar files, racy
marks that upstream always has, and destroyed blocks. A wrong object of another size is only "not
repeated", which is listed. `proofs.py` gives the claimed results for upstream, and the same ones for ori
(`ori-fbe6847`; 25 runs instead of 200). But it proves only t0021 and t0411: the class "proven" for the racy
entry of t0027.45 comes from `racy()` alone. Rules of `differences.tsv` are narrow, except:

* `git help -a --no-verbose`, `--exec-path`, `--man-path`: any output passes, although the reason says "nothing else".
* `gettext`, `libcurl`, `built from commit` in the build options are equal since f2871ea and can go.
* `t0204-*` hides the whole script and is obsolete once translations are installed.

What the recorder does not see, tried with a small program: output by `dprintf`, `perror`, `pwrite`, `send` or a copy of the
descriptor; output, status and existence of a child made by `fork()` without exec, so also what a
detached process prints; everything while no descriptor is free (the record is dropped without a
mark); output and end of programs that are not copies (shells, hooks, test-tool). It does see stdio, `write`,
`writev`, `posix_spawn`, `system` and `popen` as processes, and the status after `return` from `main` if the parent is observed.
By its construction it does not record input, environment, or data sent to children by pipes. Differences
between upstream and ori in these calls are reported; what both do not record is not.

Real data: none of the holes hides a real difference in these 145 scripts. Of 145 later differences that were not
reported, 98 are marks of racy entries and 14 have equal texts; the others are rules, times in `access.log` and in names, and the split index of
t0090, where every result of ori is also one of upstream. Of 72 swaps of processes,
67 overlap in upstream; 5, all in t0410, only in ori. The one looked at (t0410.18) is a pipeline whose short
processes just missed each other in upstream, so a stricter rule should look at all runs of upstream. Both "observed" mismatches are the merge
scripts. All 13 silently equal files are tar files, traces and packets with other times or packet ends.

### Again at 11025d1

The owner changed the rules (1b15339) and the recorder (11025d1). The same mistakes in copies of recorded data and in
files are found now, except modification times and extended attributes, which are listed as not compared; so are
zeroed names in the index of t1091 and t1701 and changed contents of objects in recordings of the new recorder
(run 763b4dd). Commits and tags made for the test, whose time is that of the run, are told apart by parent, tree,
name, time zone, message, a time before the run and a missing or second signature. Not told apart:

| Mistake | Better |
| --- | --- |
| Author, committer or tagger time in the future (1 hour), as every time after the start is `<now>` | Only up to the time of the snapshot |
| An empty signature, one of SSH in place of PGP, and the text of a signature in a message | Keep the kind, and that it is not empty. That a signature is valid is only tested by the scripts |

Both are closed in b50bd1c, according to its owner. That commit also judges marks of racy entries only in the test where
they begin to differ. In t0021 and t1701 this drops marks without a report: `fresh()` looks at all lines of the index, also
at those that a rule explains, finds that not all are marks, and returns nothing. Fixed in 9f415ff, of which the audit only read the change; its owner ran the reproduction.

### Limits of the rules marked "proven"

A rule should accept only forms that upstream itself was seen to give, listed one by one, with the test named. Most have the
forms in `differences.tsv` or are shown by `proofs.py`. The following accept more, because what they allow depends on threads, on
processes that run beside each other or on names made from such results; there are too many forms to list them. A wrong result of
these kinds in these places would not be reported:

| Rule | What it accepts beyond the forms that were seen |
| --- | --- |
| t0052.8 | Every mix of the lines of seven threads. The lines of each must be complete and in their order |
| t5540 (`access.log`, trace of `git push`), t5550, t5551 (`access.log`) | Every order of the requests that `git http-push` and `git http-fetch` have at the same time; in t5540 and t5550 also another number of requests answered with 401. The requests themselves are compared |
| t5541, t5551, t5559, t5564, t5700.20 (traces) | Every division of the same body into chunks, or into frames and records of TLS; in t5700.20 also every mixture of the lines of two programs |
| t5411.32/.38/.51/.57/.95 | Which of three named messages about the end of the hook come, and how often |
| t5514.13, t5526, t5616.24/.35/.36, t5710.8/.9/.11/.13/.16/.17 | Every order of the lines that two processes write to one file. The lines are compared |
| t5319, t5326, t5327, t5616.17 | Every name of a pack, and what contains it, where the pack depends on the number of threads; the order of `rev-list --use-bitmap-index` and of `cat-file --unordered`, as sets. The bitmaps of t5326.265 and .267 are compared with the results of a proof |
| t5334 | Every order of whole commits in `cat-file --unordered` |
| t0021 (`bug.log`), t2082.5 (`delayed.log`), t1091 (warnings of `read-tree`) | How often a block of the filter's log or the same warning comes, not only once or twice |
| t0021, t0027, t1092, t1701, t3600 (marks in the index) | Each named entry can be marked as racy or not, on its own; not every combination was seen. That ori always or never marks one of them would not be reported, except in t0027, where the recorded times decide |
| The times and the inode in an index, on Linux (`stamped()` in `compare.py`, no rule) | Each entry can have those of its file or not, on its own, if upstream alone had both. That ori always has only one of both would not be reported |
| Signatures | The numbers of a signature and, for `ssh-keygen`, of the key. That a signature is good is only tested where the test verifies it |

Public keys that a test makes with `ssh-keygen` are not told apart in arguments if they have the same type and comment, see
`NORMALISED` in `compare.py`.

### An index was not always read again

Until 993bc1c the recorder kept the text of an index as long as the file itself did not change, unless it was younger than 50 ms.
The text also says whether the entries have the times, the inode and the size of the files in the work tree, which change
without the index. A test that writes such a file after a slower program so had another text than after a faster one: with
d32ccc5 all 9 items of t4018 on Linux and those of t4041, t4060, t7064 and t7506 on macOS, always "not repeated"; none of them came again
with the new recorder. It could not hide a difference between the programs
in the index itself, but one in what a program does with the files later was reported as this. Now each snapshot reads each index.

## Complete run of compat/diff with fbe6847

The case files as they were at the build of fbe6847, with every variant, for that build against upstream dec13ab on macOS
(`.work/runs/diff-fbe6847`, ended on 2026-12-24). **This is not a result of a release candidate**: many fixes came later.

| Class | Lines |
| --- | --- |
| Equal | 21,542 |
| Documented in `docs/known-differences.md`, exactly as recorded | 20 |
| Unexpected | 30 |
| All | 21,592 |

| Unexpected | Lines | Cause | Later |
| --- | --- | --- | --- |
| `rev_list`, `rev_list_missing` | 16 | Order of omitted and missing objects | Equal with 6974a9d |
| `fsck_order` | 3 | Order of the messages about `.gitmodules` | Equal with 6974a9d |
| `repack` | 2 | Order of omitted objects | Equal with c3807d5 |
| `am -i` without a terminal | 4 | Real, fixed in ff67746 | Equal with c3807d5 |
| `merge`, `git merge-one-file` | 2 | Real, order of two messages | Equal with c3807d5 |
| `receive_pack` with a new shallow root | 2 | Race of the case: upstream differs from itself in 4 of 5 runs | Case changed |
| `remote_helpers`, `git remote-ext x cat` | 1 | Race of the case, in both programs | Case changed |

The run was started again three times (exhausted processes, a stray signal, a fault of the harness); `NOTES` in its directory says
which records were kept. The lines before the third start ran with a harness that did not wait for maintenance in the
background, so that a lock left in a prepared copy could keep maintenance from running with both; that would not be seen.

### What the state still reduces or leaves out

Each file of the trash directory is in the state with kind, mode, number of links, a hash of its normal form and, where
that says less than the file, a hash of the bytes (class layout). A difference in the bytes alone is reported as well. Only these
have no hash of the bytes, or are not in the state:

| File or field | Shown instead | Reason |
| --- | --- | --- |
| Index: times, device, inode, owner of each entry; its checksum | Whether they are those of the file, which are not, or all 0; whether a size other than 0 is that of the file; whether the checksum is right | They are those of the run |
| Index: directories in the untracked cache, `info/exclude` | Likewise, with the size | The same |
| Index: exclude file outside the repository | Whether its times are 0, and the size | The same; its place is not in the index |
| Index: token of the fsmonitor extension | That there is one | Time and process of the daemon |
| Name of a shared index, also in the `link` extension | The hash of its normal form | Hash of a file with such times |
| Object with a time of the run or a signature, or with the name of such an object in it | Its contents with `<now>` and `<PGP SIGNATURE>`, under the name that follows from that | Another object in each run; two that agree in this are shown once |
| Such objects: compressed bytes | - | They contain the time |
| Push certificate as a blob: name of the key | `<>` | The test makes the key |
| Blob with only the output of `date`, or a trace: line about the place of the program | `<date>`, nothing | Time; only written by a build with `RUNTIME_PREFIX` |
| Reflog: times of the run | `<now>` | Time. The rest is compared byte for byte |
| `.mtimes`, if objects were made in the run | `<now>` in the order of the file, the pack, whether the checksum is right | Time |
| Commit-graph, if it has commits of the run | Commits sorted by the name that is shown, with tree, parents, generation, paths; `<now>`; whether offsets, fanout, order, table of chunks and checksum are right | Times and names |
| Reftable, if a log entry is of the run | All records, blocks and their restart points in number; whether restart points, indexes, lists of blocks by object, footer and CRC are right | Time. How well a block of logs could be compressed is not shown |
| Random part of the names of reftables and temporary files | The hash of the contents | Random numbers |
| `objects/XX` for objects with other names | The first digits of the name that is shown | See above |
| `loose-object-idx`: order of the lines after the first | Sorted | Upstream writes them in the order of a hash table; readers put them into one |

Always with the hash of the bytes, but the normal form does not show everything, so that a rule for the class layout could hide it: packs, `.idx`,
`.rev`, `.bitmap`, multi-pack-indexes and `multi-pack-index-chain`, whose order and deltas may differ. `packs.py`, which uses nothing of ori and no
bitmap code of upstream, therefore checks that each says the right thing:

* pack and `.idx`: `git verify-pack` of upstream finds the objects of the index in the pack, with the CRCs and checksums; the names of the objects are shown;
* `.rev` and the chunk `RIDX`: the order is that of the offsets;
* multi-pack-index: names, packs, fanout, offsets against the `.idx` of the pack, `BTMP`, checksum; the layer below it;
* bitmap: checksum; the pack or multi-pack-index it names exists; the bits of each type; for each commit that was selected, its
  name, flags, number and digest of the objects, and that they are those that can be reached from it, by the contents of the objects;
  name-hash cache, lookup table, pseudo-merges. Only the choice of the bitmap against which one is stored, and how it is divided into words, is
  left to the hash of the bytes.

`self_test.py` changes bits in each of these files for SHA-1 and SHA-256 and makes the checksum right again: each is reported, also where the rules for
t5326 apply.

The marks of racy entries (size 0) of t0027 are only explained if, in the recording, an index had been written in the second of the file and was
written again later, and the file has a CRLF, without which `git add` cannot convert it to anything else. Whether it did convert to
something else at that moment is not recorded.

A run that reaches the time limit, ends without the plan of its tests or is not recorded completely, on one side or on both, was
recorded as such, but until this was corrected the class of the script could be "equal": the summary only named it beside the class, and only for the first
pair. Now it is "not run (cut short)", which is open, and later runs that were cut short explain nothing. All 1,928 other runs of the recordings of
316fd2e, 763b4dd and 0f6c64b that were looked at came to their end; the one that did not is t1517 of 316fd2e, whose verdict comes from a later recording.

Exit statuses and signals are compared as they are: 141, 143, 129 and an end by a signal are never taken for another one. Two rules name some, each for the
command that was proven: `git remote-http` below `git archive --remote` (t5003.83; upstream alone 0, 141 and signal 13), and the signal to the filter in
t0021.28 to .30, whose rule had also applied to .31 and .32. The end of a program that a shell started is only known if it called `exit()`. If a
signal ended it on both sides, which signal is not recorded; the summary lists these. In the first runs of 184 scripts of 763b4dd (without logs above 3 MB) these were `git rm -n` of t3600 only (.35, .36),
where the test closes the pipe.

Not compared: modification times, as they are those of the run, except by the index; extended attributes, access lists and file flags, which Git does
not set and macOS adds by itself; the number of links of a directory. Of contents above 4 MiB the first 64 KiB are kept and
the hash of all, so that a difference is reported but cannot be shown. Blobs above 1 MiB in packs are not looked through for times.

Left out before 8ce5d22, and therefore not confirmed by the recordings of 763b4dd until they are made again:

* reverse index, `BTMP`, order of the packs and bytes of a multi-pack-index: t5200, t5310, t5319, t5326, t5327, t5332, t5333, t5334, t5335, t5400, t5500, t5537, t5539;
* what the bitmaps say, of which only the bytes were compared, so only where these differ: t5300, t5304, t5310, t5311, t5319, t5320, t5326,
  t5327, t5332, t5333, t5334, t5335, t5500;
* files above 1 MiB, compared by hash and cut: t0021, t5004, t5300, t5351;
* input and output above 1 MiB, compared by size and checksum and cut: t1450, t5004, t5300, t5310, t5315, t5351, t5550.

For the last two an equal hash is a result; what is not confirmed is the class of a difference there. Above 4 MiB (t0021, t1450, t5004, t5300) this stays so.

## Not looked at, or only in part

* The official suite was not run again with `ori-cand4`; numbers of tests are from cand3.
* `compat/diff` was run completely with the stricter comparison for `ori-fbe6847` only; see above.
* The Rust tests were read and compiled, not run. `compat/faults`: only `--controls` and the
  signals to the group were run.
* `compat/exhaustion.py` was run on macOS only. `compat/state`, `compat/faults` and `compat/interop` do not
  use it by themselves, and `compat/manifest/generate.py` does not ask for it in the runs of upstream.
* Windows was not looked at.
* `b5494e7` (`pack.threads=1`) was not measured.
