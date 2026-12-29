# fori

An independent Rust client for the same `.git` format as [Git 2.98.0](../../compat/upstream/BASE). Command support is partial. Use disposable repositories.

**Do not use fori on important data.** The latest repairs are not confirmed on Linux yet. See [open safety problems](STATUS.md#open-safety-problems) and [repairs already made](STATUS.md#safety-repairs), including the stash object fix in `eb1851f7`.

Direct `git://` connections are supported. HTTPS clone, fetch, ls-remote and push require [both transport helpers](BUILD.md#http-and-tls-siblings).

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

- Refuse unsupported operations before changing anything. Never substitute upstream Git for the client.
- No `unsafe` in any crate (`#![forbid(unsafe_code)]`).
- Cite the commit and run for measurements. Count [passes by fori alone](tests/official/README.md) separately from assisted passes.

Licence: GPL-2.0-only, except for the independent MIT-licensed `fori-tls` program. fori has its own workspace, lock file and [workflows](../../.github/workflows).
