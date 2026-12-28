# Measuring fori

Use absolute paths to the pinned Git 2.98 (`$FORI_GIT`) and the candidate (`$FORI`).
From this directory, a fixture and plumbing check, **not** a speed result:

```sh
export FORI_BENCH=tiny
python3 test_measure.py
python3 bench.py --a "$FORI_GIT" --b "$FORI" --json samples.json
python3 join.py samples.json
python3 ab.py --a "$FORI_GIT" --b "$FORI_GIT"
python3 count.py --sizes small --a "$FORI_GIT" --b "$FORI" --json counts.json
```

Unset `FORI_BENCH` for real runs. `fori-ci/bench**` runs five independent
replicates per OS. The regular (small, Go) and kernel shards of a replicate
run separately. Immutable fetched packs are cached by shard, OS and Git base;
bump the workflow cache version when changing fixture revisions. Use a
case-sensitive volume for the kernel. `--cold` also drops Linux file caches
on a disposable runner. It requires sudo; don't use it on a shared machine.

`run.c` times spawn through wait4 from a small parent. Each pair randomizes
which arm starts first, reversing the order in the next pair. Setup, restoration,
output checks and the launcher build are outside the samples. Stock and
untracked-cache Git are compared to plain fori. Ratios are medians of paired
Git/fori wall ratios; group means weight each measured row equally. The interval
resamples jobs, then pairs within each job. Groups with exclusions are partial,
not passes. Do not interpret old pre-launcher RSS or a one-job interval as
release evidence. JSON retains diagnostics for invalid operations.

`count.py` creates local small and middle repositories. In both, `add-thousand`
adds paths whose blobs are already packed, while `add-thousand-new` writes new
blobs. Timing compares this pair on the synthetic small fixture; the downloaded
repositories have no guaranteed packed counterpart. Use `--ops head staged`
to select rows, `--previous counts.json --json next.json` for changes. CI checks
both binaries against the first parent's counts, when available. A change over
`limits.json`'s threshold fails unless that file changed. Compare like platforms,
compilers and tools. Linux uses Valgrind Cachegrind Ir and Memcheck heap allocation
counts in separate runs, plus strace process-tree calls and successful read/pread
family bytes. Darwin uses a trimmed mean of nine `/usr/bin/time -l` readings
and a separate DYLD probe for malloc/calloc/realloc, read/pread bytes, Unix and
Mach totals and selected libc file calls; named calls are not additive with
kernel totals. Use non-protected binaries. Neither backend counts mmap as reads.
Darwin counters include system work and can vary across individual invocations.

Dispatch **fori profile** with space-separated labels from `bench.py` (or push
`fori-ci/profile**` for the defaults). Linux records user CPU call stacks with
symbols and frame pointers. The summary filters to the candidate's comm, leaving
setup out of the ranking. The artifact includes raw data, text and the binary.
