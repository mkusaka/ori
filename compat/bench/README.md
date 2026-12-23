# Performance comparison with upstream

`bench.py` runs the same work with an optimised upstream build and an optimised
build of ori, on the same machine, the same repositories, the same configuration
(including the default `core.fsync`) and the same state of the caches.

    bench.py repos                      build the repositories, once, with upstream
    bench.py run --ori DIR LABEL [workload...]
    bench.py run --ori DIR --cold LABEL [workload...]
    bench.py report LABEL...

The criteria below, `criteria.json` and `workloads.py` were written before the
first measurement. Workloads may be added; existing ones and the criteria must
not be changed to fit a result.

Upstream is `make install` of the build of `compat/upstream/build.sh`. Move its
`share/locale` away afterwards: the binary that the other comparisons use looks for
translations there.

## Criteria

A workload is at parity in a session if all of this holds:

- Both implementations succeed in every run, write the same standard output
  and leave the same state, as printed by the workload's check, which upstream runs.
- Both ask for the same number of fsyncs of each kind (from trace2, in a run that
  is not timed). A faster result with fewer fsyncs is a failure.
- For the wall-clock p50 and p95, CPU time and maximum resident size, the ratio
  ori / upstream is at most the limit in `criteria.json`, or the difference is
  below the absolute floor there. For p50 and CPU time the upper end of the 95 %
  bootstrap interval of the ratio counts, not the ratio.
- The disk use of the repository afterwards is within the limit.

Parity is claimed for a workload only if it holds in three sessions of the same
two builds. Sessions are never merged, and there is no overall average: the report
lists every workload, those that were not run included.

A session is valid only if the load of the machine was below the limit when every
workload started. `--dev` measures anyway; the report marks such a session as
invalid. So it does with sessions of fewer runs than `criteria.json` says, with
`--locks` (the sampling takes CPU time), or with other criteria. A workload does
not count if its definition was another one.

What a command leaves running, such as a detached `git maintenance run --auto`, is
waited for before the next run. Its time is recorded (`detached`), but not judged.

## States of the cache

- Warm: some runs that are not counted come first.
- Cold: the repository is on a disk image that is detached and attached again
  before each run, which empties the cache for its files. The programs themselves
  stay cached. Dropping all caches needs root on macOS and is not done.

## Not measured here

- Numbers of system calls: needs `dtruss` with root on macOS; `strace -c` in the
  Linux lane.
- How long locks are held: `--locks` samples the existence of the lock files in
  runs of their own; the resolution is that of the sampling loop, which is recorded.
