# P1 performance results

## Verdict

**Before/after speedup: inconclusive.** The final seven-run comparison below is a valid, stdout-checked *after-state* measurement against stock and tuned Git, but no valid pre-change run was obtained. Do not interpret the Ori/Git ratios as a speedup attributable to this change. The source corpus still has large measured gaps: the slowest Ori/Git-tuned ratios are `rev-list --count` (94.2×), `log --oneline -n 2000` (92.3×), and `cat-file --batch-check --batch-all-objects` (88.7×); `diff HEAD~10 --stat` is 56.5×. Conversely, the small corpus is generally in the same range, and Ori is faster on several of those tiny workloads. These are command-level results, not an end-to-end interactive workload.

## Method

- `bench/run.py` builds Ori in release mode and uses the pinned reference executable `.build/git-install/bin/git` (Git 2.56.0). Its source repository `.build/git` was at `a018953688f1b10bddf91bff8747068f5f4746a4`.
- Each corpus was cloned into separate, isolated `ori`, `git-stock`, and `git-tuned` working copies. A command is warmed once per side; then the sides are run round-robin for seven measured repetitions. The reported statistic is the median and the range is min–max, in seconds.
- Stock and tuned Git use the same reference binary and common `diff.algorithm=minimal` setting, so the diff-stat workload uses the same deterministic edit-script choice as Ori. The tuned Git copy additionally uses `core.untrackedCache=true`, `feature.manyFiles=true`, `index.version=4`, and `core.preloadIndex=true` (with the index rewritten as v4). Ori is not given Git-only tuning settings.
- Every command's stdout is compared byte-for-byte across Ori, stock Git, and tuned Git on warmup and timed runs. Final run: **0 stdout mismatches, 0 non-zero exits, 0 total errors**.
- Commands: `status`; `status --porcelain=v2 -uall`; `diff HEAD~10 --stat`; `log --oneline -n 2000`; `rev-list --count HEAD`; `ls-files`; `cat-file --batch-check --batch-all-objects`; `blame <corpus path>`; `grep -n -F the`.
- Corpora:
  - `git-source`, commit `a018953688f1b10bddf91bff8747068f5f4746a4`, cloned from the pinned Git source repository; blame path `COPYING`.
  - `small`, deterministic 10-commit fixture with 8 regular fixture files plus history and a 1,200-line `large.txt`; commit `528b797739ec4028d990cdcd6b1d0c9798bea7cc`; blame path `large.txt`.
  - `many-files`, deterministic 10-commit fixture with 5,000 regular fixture files plus history and a 6,000-line `large.txt`; commit `c41d9b3de60860c758f9fc0080acfdb79e7049fb`; blame path `large.txt`.

Machine: macOS 26.5.1, arm64, 16 CPUs. `uptime` load averages immediately before setup were `4.83, 9.09, 15.24`; after the run they were `7.68, 8.13, 12.16` (1, 5, and 15 minutes). The sustained load was elevated relative to the core count. Round-robin interleaving reduces drift bias, but the ranges—especially where broad—should be read with that external-load caveat.

## Final after-state measurements

All values are seconds: `median [minimum–maximum]`. The last column is `Ori median / tuned Git median`; values above 1 mean Ori took longer in this run. Ratios are descriptive only, not before/after claims.

| Corpus | Command | Ori | Git stock | Git tuned | Ori / tuned |
|---|---|---:|---:|---:|---:|
| git-source | status | 0.179 [0.174–0.213] | 0.024 [0.023–0.025] | 0.016 [0.016–0.017] | 11.4× |
| git-source | status-porcelain-v2-uall | 0.187 [0.174–0.192] | 0.024 [0.022–0.026] | 0.024 [0.022–0.025] | 7.9× |
| git-source | diff-head-10-stat | 2.637 [2.557–2.699] | 0.047 [0.045–0.047] | 0.047 [0.045–0.060] | 56.5× |
| git-source | log-oneline-2000 | 2.266 [2.124–2.278] | 0.025 [0.024–0.026] | 0.025 [0.024–0.026] | 92.3× |
| git-source | rev-list-count | 2.139 [2.076–2.293] | 0.022 [0.022–0.024] | 0.023 [0.021–0.023] | 94.2× |
| git-source | ls-files | 0.183 [0.170–0.213] | 0.008 [0.008–0.010] | 0.008 [0.008–0.010] | 22.9× |
| git-source | cat-file-batch-check-all-objects | 41.081 [40.161–42.184] | 0.473 [0.449–1.581] | 0.463 [0.443–1.515] | 88.7× |
| git-source | blame | 1.855 [1.773–1.926] | 0.146 [0.140–0.170] | 0.146 [0.138–0.167] | 12.7× |
| git-source | grep-common-word | 0.319 [0.311–0.637] | 0.266 [0.132–0.273] | 0.272 [0.219–0.302] | 1.2× |
| small | status | 0.007 [0.006–0.009] | 0.009 [0.009–0.010] | 0.009 [0.009–0.012] | 0.8× |
| small | status-porcelain-v2-uall | 0.007 [0.006–0.008] | 0.009 [0.008–0.013] | 0.008 [0.008–0.009] | 0.8× |
| small | diff-head-10-stat | 0.008 [0.007–0.010] | 0.008 [0.007–0.010] | 0.007 [0.007–0.009] | 1.0× |
| small | log-oneline-2000 | 0.008 [0.007–0.009] | 0.008 [0.007–0.009] | 0.008 [0.007–0.009] | 0.9× |
| small | rev-list-count | 0.006 [0.006–0.008] | 0.007 [0.007–0.007] | 0.007 [0.007–0.008] | 0.9× |
| small | ls-files | 0.005 [0.005–0.005] | 0.006 [0.006–0.008] | 0.006 [0.006–0.006] | 0.8× |
| small | cat-file-batch-check-all-objects | 0.008 [0.007–0.011] | 0.011 [0.009–0.013] | 0.011 [0.009–0.012] | 0.8× |
| small | blame | 0.068 [0.066–0.069] | 0.012 [0.011–0.013] | 0.011 [0.010–0.013] | 6.3× |
| small | grep-common-word | 0.005 [0.005–0.006] | 0.007 [0.007–0.008] | 0.007 [0.007–0.009] | 0.7× |
| many-files | status | 0.157 [0.136–0.397] | 0.016 [0.015–0.017] | 0.014 [0.013–0.015] | 11.3× |
| many-files | status-porcelain-v2-uall | 0.170 [0.130–0.183] | 0.016 [0.015–0.018] | 0.015 [0.014–0.016] | 11.0× |
| many-files | diff-head-10-stat | 0.792 [0.733–1.322] | 0.016 [0.014–0.019] | 0.015 [0.015–0.020] | 51.6× |
| many-files | log-oneline-2000 | 0.017 [0.014–0.018] | 0.008 [0.008–0.009] | 0.008 [0.008–0.008] | 2.2× |
| many-files | rev-list-count | 0.006 [0.006–0.006] | 0.007 [0.007–0.007] | 0.007 [0.007–0.008] | 0.8× |
| many-files | ls-files | 0.153 [0.126–0.159] | 0.008 [0.008–0.009] | 0.008 [0.007–0.009] | 19.2× |
| many-files | cat-file-batch-check-all-objects | 0.216 [0.206–0.234] | 0.212 [0.208–0.536] | 0.218 [0.214–0.509] | 1.0× |
| many-files | blame | 0.324 [0.311–0.336] | 0.018 [0.018–0.021] | 0.018 [0.018–0.021] | 18.0× |
| many-files | grep-common-word | 0.147 [0.105–0.149] | 0.169 [0.116–0.303] | 0.284 [0.124–0.309] | 0.5× |

## Profiling and changes

Separate, unreported macOS `sample` runs (2 seconds each, 10 ms sample interval) were taken on the source corpus for the three slowest relative commands and the diff workload. They confirmed that the measured work happened in the Ori process:

- `log` and `rev-list`: stacks repeatedly passed through commit traversal (`reachable_commits` / history walking), `Repository::read_object_depth`, packed-object lookup (`find_packed_in_files`), pack extraction (`unpack_at_file`), and zlib decode. This points to repeated object/pack work during history traversal.
- `cat-file --batch-check --batch-all-objects`: batch emission repeatedly called `read_object_depth` and the packed-object lookup/extraction path. The sampled process reached about 952 MiB physical footprint during the snapshot; the repository cache is deliberately bounded.
- `diff`: the dominant stack was `ori_core::diff::compute_ops_inner` through the minimal/Myers diff and comparison-key construction, called while evaluating changed paths.

The changes focus on those paths and the related measured workloads: cache repository metadata and pack/index/object reads; use a bounded expanded-object cache (512 MiB, documented with a `ponytail:` comment); make tree-entry lookup resolve an object ID without loading unrelated blobs (used by blame); avoid quadratic line splitting; cache repeated short-ID work; and reduce repeated status/worktree scans. CLI output/ordering details were also adjusted where the benchmark exposed observable differences. These code changes and behavior fixes passed the targeted upstream suite below; the samples explain the remaining bottlenecks, not a quantified speedup.

## Baseline limitation

A release build from the starting branch commit `46db5dd4d1d374dab0724eb777042f43fe8cc0df` was tried with the same harness, corpora, commands, and seven-run configuration. It did not produce a valid baseline: the starting binary failed warmup stdout parity for `status` and `diff`, did not accept `status --porcelain=v2 -uall` (exit 129), and timed out at 120 seconds on source-corpus `log`, `rev-list`, `cat-file`, and `blame`. The baseline attempt produced no completed JSON result and exceeded the outer 60-minute run limit. Earlier exploratory runs of the pre-change binary were likewise incomplete or non-parity. Therefore no before/after timing or causal performance claim is reported; presenting those partial or invalid numbers as a baseline would be misleading.

## Validation

- Final benchmark: 7 measured runs per side, 1 warmup per side; zero mismatches and exits.
- Targeted upstream scripts (`t1006-cat-file.sh`, `t4052-stat-output.sh`, `t4217-log-limit.sh`, `t7508-status.sh`, `t7810-grep.sh`, `t7815-grep-binary.sh`, `t8006-blame-textconv.sh`, `t8009-blame-vs-topicbranches.sh`, `t8011-blame-split-file.sh`): **375/826** tests passed; baseline **368**; **365** above the null-candidate floor; no baseline regressions.
- `cargo fmt --all --check`: passed.
- `cargo clippy --workspace --all-targets -- -D warnings`: passed.
- `cargo nextest run --workspace --no-fail-fast`: **335/335** passed.
- `git diff --check`: passed.
