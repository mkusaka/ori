# fori

A fast Git client in Rust that shares the same `.git` with upstream Git 2.98.0. It is being built; it is **not ready for repositories you care about**.

| Document | What it says |
|---|---|
| [HANDOFF.md](HANDOFF.md), [RESUME.md](RESUME.md) | Priorities and setup on a fresh clone |
| [STATUS.md](STATUS.md) | What works, what was measured, what is being checked now, what is known to be wrong |
| [PLAN.md](PLAN.md) | What comes next and why, open decisions, when it is finished |
| [DESIGN.md](DESIGN.md) | Goal, architecture, order of changes on disk |
| [COMMANDS.md](COMMANDS.md) | Every command of upstream and what fori supports of it |
| [BUILD.md](BUILD.md) | Building, static linking on Linux, licences of what is linked |
| [tests/compat](tests/compat/README.md), [bench](bench/README.md) | How it is compared and measured |

Rules that do not change:

- What fori does not support is refused before anything is changed. It never runs upstream Git in place of itself.
- No `unsafe` in any crate (`#![forbid(unsafe_code)]`).
- Every claim here names the commit and the run it comes from. "Passed" in the official tests counts apart what fori did alone.

Licence: GPL-2.0-only, except for the independent MIT-licensed `fori-tls` program. HTTPS clone, fetch, ls-remote and push require [both transport helpers](BUILD.md#http-and-tls-siblings). fori has its own workspace, lock file and workflows (`.github/workflows/fori*.yml`).
