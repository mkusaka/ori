# Resume fori on a fresh clone

Start at the repository root on macOS or Linux. Read [HANDOFF.md](HANDOFF.md) before testing. Use a disposable repository for concurrent work.

## Build and smoke test

Use Bash, Python, rustup and native build tools. Match the [CI toolchain](../../.github/workflows/fori.yml). Run Cargo inside `crates/fori` so it reads the [target configuration](.cargo/config.toml).

```bash
set -e
export RUSTUP_TOOLCHAIN=1.100.1
rustup toolchain install "$RUSTUP_TOOLCHAIN" --component rustfmt,clippy
cd crates/fori
python3 check_commands.py
python3 ci/check.py
cargo fmt --all --check
cargo build --locked -p fori
host=$(rustc -vV | awk '/^host:/ {print $2}')
export FORI_BINARY="$PWD/target/$host/debug/fori"
"$FORI_BINARY" version
```

Set `FORI_GIT` to the absolute path of the [pinned Git executable](../../compat/upstream/BASE) (Git 2.98.0). For a source build see [dependencies](ci/upstream.sh) and the [build script](../../compat/upstream/build.sh). Keep the same shell.

```bash
"$FORI_GIT" version
python3 tests/compat/run.py --upstream "$FORI_GIT" --fori "$FORI_BINARY" --filter '^first$'
```

Check each [hash and reference combination](tests/compat/run.py). See [BUILD.md](BUILD.md) for the HTTP and TLS helpers and dynamic builds for Linux interposition. Run Clippy and focused tests for affected packages. Leave long mixed runs and benchmarks to CI.

## CI backlog

Names below omit `fori-ci/`. Treat them as used even if the branch was deleted. These are lookup keys, not passing results. Check the head commit before comparing jobs. Do not repeat an older request if an integrated run already covers it.

| Check | Used or replaced names | Inspect next |
|---|---|---|
| [Integration](../../.github/workflows/fori-branches.yml) | `check-integrated-1` and `check-integrated-2` cancelled | `check-integrated-3` for overlap, helper and compatibility checks |
| [Writer sites](../../.github/workflows/fori-mixed.yml) | `mixed-effects-1` through `mixed-effects-4`; the last was cancelled | `mixed-effects-5` for nonempty baselines and recovery |
| [Concurrent writers and kills](../../.github/workflows/fori-mixed.yml) | `mixed-10` has the stash failure | `mixed-11` for receipts and object connectivity |
| [Random series](tests/compat/mixed_jobs.py) | `mixed-series-1` | `mixed-series-2` for state differences and refusals |
| [Upkeep](../../.github/workflows/fori-upkeep.yml) | `upkeep-6` failed the random check; `upkeep-7` cancelled | `upkeep-8` for retention and paired samples |
| [Upstream tests](../../.github/workflows/fori-official.yml) | `official-daily-1` | `official-integrated-1` for comparable parts and native counts |
| [Search](../../.github/workflows/fori-search.yml), [watcher](../../.github/workflows/fori-watch.yml) and [benchmarks](../../.github/workflows/fori-bench.yml) | Check existing runs before requesting more | `search-integrated-1`, `watch-6`, `bench-integrated-1` |

Inspect the matching [workflows](../../.github/workflows) and run history before choosing a fresh trigger. The default mixed push does not include writer-site injection or random series. Those use `mixed-effects-` and `mixed-series-` respectively.

```bash
gh run list --branch fori-ci/mixed-11 --json databaseId,headSha,status,conclusion
# Set RUN and JOB from the matching run and job list.
gh run view "$RUN" --json headSha,jobs
gh api --allow-escape-sequences "repos/{owner}/{repo}/actions/jobs/$JOB/logs"
```
