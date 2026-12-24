# Points that are not verified

What the comparison with upstream has not shown, either way. A point leaves this list only with evidence that is
named in the commit. Known differences are in [known-differences.md](known-differences.md), the limits of the
harnesses in [harness-audit.md](harness-audit.md).

| Point | What is known | What is missing |
|---|---|---|
| `git fsmonitor--daemon` when `fseventsd` of macOS restarts | Six daemons, three of each program, answered for three hours without such a restart | A restart while the daemons of the candidate run. `fseventsd` is never restarted for a test |
| `git merge-one-file` on a file system that takes a part of a `write()` | Full volumes with APFS and HFS+ are compared | Such a file system |
| `compat/diff` on macOS: the mark "writes to a pipe" is missing for a command now and then, with either program | Four lines of 24,381, with equal statuses, output and files | The cause |
| The pack that `git repack` of t5319 made in one run of ori, bitmap of test 97 | Upstream makes the same pack | The bitmap for this pack was not compared directly |
| Processes that end without a record in `compat/state` | None where the parent saw a normal end | Whether the last records of a process that was killed are complete: the recorder cannot note this loss |
| t9902, tests 206, 221, 222 and 249: marks of racy index entries | The time of the commands fits | The time of the file itself is not recorded |
| t5411, test 95, on Linux with one processor: how often the last line of `receive-pack` misses the output | Both programs give both results. The order of the steps at the end is the same in 40 traces: `push` does not wait for this line. It is missing in 122 of 300 runs with upstream and 210 of 300 with ori. Most of the gap comes from `push`: ori uses more processor time there. A delay added to upstream raises its count to 152–192 of 300 | Whether the time before the end of `push` or the end itself decides it. An earlier 436 of 500 with ori was not seen again |
