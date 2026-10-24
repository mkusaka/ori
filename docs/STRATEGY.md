# ori — implementation and verification strategy

## Outcome and scope

**Goal:** A from-scratch Rust implementation of Git with drop-in CLI and
repository interoperability, optimized for real workflows. Linux and macOS
(Apple Silicon + Intel) are mandatory from the first supported release.
The **complete Git feature surface is the long-term scope**, not something
already delivered by the first code drop.

No `gitoxide` or `libgit2` in the implementation. Hashing and zlib crates are
allowed. No hidden subprocess delegation to the reference Git.

## Three contracts

1. **Pinned baseline**: exact upstream Git revision controls expected CLI
   behavior for each `ori` release.
2. **Repository interoperability**: declarative matrix of SHA-1/SHA-256,
   loose/pack, refs backends, index extensions, and read/write direction.
3. **Upstream tracking**: stable tags, `master`, `next`, planned breaking changes
   are compared in a non-blocking discovery lane, not automatically adopted.

## Definition of compatible

Each tested command's contract includes argv, cwd, env, stdin, stdout, stderr,
exit code, objects, refs, index, worktree state, hooks, helpers, and failure
atomicity when relevant. Byte-exact output is the default; only normalize
contractually permitted differences (e.g., generated fixture's absolute path).

`tests/e2e.py` currently compares CLI streams, exit status, refs, raw index,
working tree, and loose object *decompressed content*. The observability
coverage is deliberately limited. It **does not yet** assert hook/helper
traces, multi-command transaction recovery, rich index semantics, or wire
protocol transcripts. Those are required before claiming full compatibility.

## CI policy

- Every PR: `cargo fmt`, `clippy`, unit tests, and E2E against pinned Git on
  Ubuntu 24.04, macOS 15 Apple Silicon and macOS 15 Intel.
- Scheduled: current upstream `master` (planned extension: `maint`, `next`,
  `WITH_BREAKING_CHANGES`) in **discovery** mode; results never rewrite baselines
  or silently allow previously verified behavior to regress.
- Later: strict upstream `t/` tests with audited execution paths, since
  `GIT_TEST_INSTALLED` alone can silently fall back to the C implementation.
- Performance: separate cold/warm benchmark corpora comparing stock *and tuned*
  Git, including syscall count, CPU, p50/p95, resident memory, and cache costs.

## Sequence to a complete implementation

| Stage | Deliverable | Gate |
|---|---|---|
| M0 | Frozen baseline, isolated E2E, self-test and negative control | Same Git equals itself; wrong output fails |
| M1 | Objects + refs + initial plumbing | Loose and packed objects interoperable, failure cases understood |
| M2 | Index, pathspec, ignore, attributes, status, diff | Named porcelain contracts; racy metadata and untracked coverage |
| M3 | Writes: add, commit, checkout, merge/rebase/reset | Concurrency, crash injection, preservation of uncommitted edits |
| M4 | Remote protocols: clone/fetch/push, auth/SSH/HTTP | Git server interop, negotiation, rejection and retries |
| M5 | Remaining porcelain, plumbing, worktrees, submodules, config, tags | Individual contracts + native upstream test lanes |
| M6 | Optimization and full-scope compatibility review | Performance against tuned Git + OS matrix, no data loss |

**Parallel tracks from day one:** upstream compatibility monitoring, security,
OS portability, fuzzing/negative cases, performance recording. A command is
"verified" only when its relevant contract passes on both target OS families.

## First executable slice

`init` (limited), `hash-object` (blob), `cat-file` (common modes), `rev-parse`
(basic flags/revisions), `show-ref` (files backend) and packfile v2/v3 + index v2
reading. This is a meaningful partial implementation, **not a full Git CLI**.
Unsupported commands terminate with an explicit error and never invoke Git.

## Important limitations of the slice

- No `status`, `add`, `commit`, `checkout`, network operations, or general
  revision grammar yet.
- No `reftable`, alternate object directories, index v1, MIDX, promisor,
  fsmonitor, filters, symlink/pathspec full semantics, or full config parser.
- Pack files are read fully into memory for now; size limit 256 MiB/object.
- CLI parser and human diagnostics are only a partial approximation; e2e
  includes successful matching paths first, not full error-format parity.

## Non-negotiables for safe writer work

- Real Git-compatible external file locking: `.lock`, exclusive creation,
  rename and explicit sync/durability policy.
- Unknown repository extensions and unknown mandatory index extensions cannot
  silently be treated as supported.
- Actual Git and ori should be interleaved on the same *copy* of a repository
  in regression tests. The test oracle never runs destructive commands on a
  user's production repository.
- Maintain real bytes for non-UTF-8 paths and raw object contents.
- Review changes to fixture generation, normalizers, exception allowlists and
  baseline expectation with the same rigor as production code.

## Source references

- https://github.com/git/git/blob/master/t/README
- https://github.com/git/git/blob/master/t/test-lib.sh
- https://github.com/git/git/blob/master/builtin/commit.c
- https://github.com/git/git/blob/master/read-cache.c
- https://git-scm.com/docs/git-cat-file
- https://git-scm.com/docs/gitformat-pack
- https://git-scm.com/docs/gitformat-index
- https://git-scm.com/docs/BreakingChanges
- https://github.com/GitoxideLabs/gitoxide
