# Points that are not verified

What the comparison with upstream has not shown, either way. A point leaves this list only with evidence that is
named in the commit. Known differences are in [known-differences.md](known-differences.md), the limits of the
harnesses in [harness-audit.md](harness-audit.md).

| Point | What is known | What is missing |
|---|---|---|
| `git fsmonitor--daemon` when `fseventsd` of macOS restarts | One restart was seen (Dec 25 2026, 03:20:34) with three daemons of each program. All six went on, and `git status` was right in every comparison up to 300 s after it. One daemon of ori got no events any more: each request waited for the limit of 1 s and then looked at all files. The system log shows why: the library of macOS failed to register this process with the new `fseventsd` (`re-registering with server failed`, port 0). Two programs of macOS, `filecoordinationd` and `syspolicyd`, failed in the same way at the same restart. Upstream makes the same calls and has no way to notice this either | The same failure with a daemon of upstream: it was not hit in this one restart. `fseventsd` is never restarted for a test |
| `git merge-one-file` on a file system that takes a part of a `write()` | Full volumes with APFS and HFS+ are compared | Such a file system |
| `compat/diff` on macOS: the mark "writes to a pipe" is missing for a command now and then, with either program | Four lines of 24,381, with equal statuses, output and files | The cause |
| The pack that `git repack` of t5319 made in one run of ori, bitmap of test 97 | Upstream makes the same pack | The bitmap for this pack was not compared directly |
| Processes that end without a record in `compat/state` | None where the parent saw a normal end | Whether the last records of a process that was killed are complete: the recorder cannot note this loss |
| t9902, tests 206, 221, 222 and 249: marks of racy index entries | The time of the commands fits | The time of the file itself is not recorded |
| t5411, test 95, on Linux with one processor: how often the last line of `receive-pack` misses the output | Both programs give both results. The order of the steps at the end is the same in 40 traces: `push` does not wait for this line. It is missing in 122 of 300 runs with upstream and 210 of 300 with ori. Most of the gap comes from `push`: ori uses more processor time there. A delay added to upstream raises its count to 152–192 of 300 | Whether the time before the end of `push` or the end itself decides it. An earlier 436 of 500 with ori was not seen again |
| t7450, test 48, parallel clones of nested submodules: how often each result comes | Every result was seen with both programs. On Linux the order of the steps is the same, and the result depends on which of two processes creates `.git/modules/hippo` first: upstream 237 and ori 247 of 300 runs for the helper of the second clone. The first clone is complete in 49 and 37 of 300 | On macOS the first clone is complete more often with ori: 25 against 8 of 1000. The times there were not measured, and Linux does not show this |
