# ori

**ori** is an experimental, from-scratch Git-compatible CLI in Rust.

Target: keep Git's repository ecosystem and command semantics while allowing a
faster implementation. **Linux and macOS (ARM64 + x86_64) are both in the
initial required platform matrix.** Windows is deferred.

> Development status: partial prototype. Not a replacement for Git. Do not use
> to modify important repositories. Only tested code paths may be assumed to
> work; most Git features remain planned. This repository is intended as the
> foundation for a complete implementation, not evidence of completed parity.

## Build / run

Requirements: Rust 1.99.1 (pinned in `rust-toolchain.toml`), cargo-nextest,
Python 3.10+, official Git.

```sh
cargo build --workspace
cargo nextest run --workspace

# Examples (only limited modes are implemented)
./target/debug/ori init -q -b main demo
cd demo
printf 'hello\n' | ../target/debug/ori hash-object -w --stdin
../target/debug/ori cat-file -t ce013625030ba8dba906f756967f9e9ca394464a
```

Initial handlers: `init`, `hash-object`, `cat-file`, `rev-parse`, `show-ref`.
Raw Git object data and pack/index parsing are implemented independently of
Git/libgit2/gitoxide. Hashing and compression crates are reused.

### Differential E2E vs Git

```sh
# First verify the test runner itself using Git vs Git + injected bad output.
python3 tests/e2e.py --self-test

# Compare the Rust executable with the local Git in isolated, generated repos.
python3 tests/e2e.py \
  --candidate target/debug/ori \
  --git "$(command -v git)" \
  --report compat/reports/local.json
```

E2E runs from independently copied seed repositories. It compares raw stdout,
stderr, exit codes, and repository state (objects, refs, index, worktree).
Only a declared absolute-path normalizer is used for `rev-parse --show-toplevel`.
JSON reports record exact binary fingerprints.

The pinned upstream baseline is v2.56.0; the workflow builds it from source.
`compat/targets.lock.toml` tracks the commit and required OS runners.
`compat/features.toml` tracks what is and is not implemented.

## Critical distinction

**A passing local run is not a verified contract.** A feature counts as
verified only when its contract passes on Linux and both macOS runners against
the pinned Git build in CI.

See [the HTML strategy](docs/strategy.html) and [docs/STRATEGY.md](docs/STRATEGY.md) for full scope, architecture,
compatibility gates, safety, profiling and upstream tracking.
