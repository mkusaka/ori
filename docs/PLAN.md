# Plan

Decided on Dec 25 2026. It replaces the earlier order (performance, proofs, design).

## Two implementations

| | Faithful version | Fast version |
|---|---|---|
| What it is | The structure and the processing of Git 2.98.0 in C, moved to Rust as they are: the present code | Split off from the finished faithful version. Design and algorithms may change, for performance |
| Seen from outside | Like upstream | Like upstream |
| Use | The reference inside this repository. Not published as a command | Published as `ori` |
| Licence | GPL-2.0-only | GPL-2.0-only |

The name of the faithful version and the division into crates are decided when the
fast version is split off (stage 5).

## Stages

Phase 1, full compatibility with the fixed list of tests, goes on unchanged and comes
first. A stage begins when the conditions of the one before it are met. The conditions
of earlier stages stay in force. What cannot be met is written down with its reason and
never counted as done.

| Stage | Work | Done when |
|---|---|---|
| 1. Proofs | The properties of [verification.md](verification.md) that the fast version needs too: specifications, reading and writing of formats, parts without I/O that both can use. For locks, replaced files, references and `gc` that is the specification as a state machine. Proofs about code that the fast version replaces are postponed; [the list](verification.md#postponed) has them with their reasons. Those about `unsafe` blocks come last. `unsafe` that stands in the way of a proof, and only that, may be removed here already | None of the 87 properties is `unproved` unless it is in the list of postponed ones. Each of the others is `proved` with its negative control, or `partial` with its bounds and the reason why no more is possible. Rates are given for all 87, for `proved`, `partial` and postponed separately |
| 2. Less `unsafe` | Every block is examined by the rules below. Each function keeps its counterpart in C ([porting-map.tsv](porting-map.tsv)) | Every entry of [unsafe.tsv](unsafe.tsv) is removed or has a recorded reason to stay, and new blocks outside of the files that need them are refused by the compiler |
| 3. Check again | All proofs with their negative controls, and the whole final check of phase 1 from the start, with one build of one commit, on macOS and Linux | Both hold for this commit. The faithful version is then finished |
| 4. Tests from outside, following upstream | Tests of the behaviour seen from outside that do not depend on the internals, so that they can judge the fast version. A way to follow new versions of upstream: the changes between two versions, assigned to our functions by the porting map, with a new fixed list of tests for each version | The tests find deliberately built-in faults, run against upstream, the faithful version and any other program in the same way, and the way to follow upstream has been carried out once with a real change of version |
| 5. Fast version | Split off; then performance and large changes of the design, only there. The faithful version is the reference for comparisons | Limits for time, memory and system calls are fixed before the first measurement and are met; the tests of stage 4 and of phase 1 pass with one build |

Changed on Dec 28 2026: until then stage 1 was to cover all 87 properties on the present code. A proof ends with the code that it is about, and
the fast version (draft: `docs/FAST.md` on the branch `docs/fast-version`) replaces the index in memory, transactions, caches and walks. Specifications last longer, so they come first.

No check and no guarantee of integrity is given up for speed or for a smaller number.

## Does this block have to be unsafe?

This is asked for every entry of [unsafe.tsv](unsafe.tsv), including those that
look obvious. A block is removed unless a reason to keep it is shown; that C does
the same, or that the present comment is correct, is no reason. In this order:

1. Can safe Rust or the standard library do it with the same result (`IsTerminal`
   for `isatty`, `try_clone` for `dup`, `parent_id` for `getppid`)?
2. Can other types or ownership do it, with the C function still recognisable
   (indexes instead of pointers, `Arc`, `Mutex`, `OnceLock`, scoped threads)?
3. Can one small safe function hold it for all its callers?
4. Can a maintained general crate do it? This moves the `unsafe` and does not
   remove it, so it is counted separately, with the crate as a trust boundary.

What is kept gets a recorded reason: which of the four were tried, and why each
fails (behaviour, order of system calls, signal safety, or a measured cost that is
not acceptable). "Faster" without a measurement is no reason. Code outside of the
files that need it is then compiled with `unsafe_code` denied, so that no new block
comes in unnoticed.

The number of blocks alone is no goal: no check gets weaker, and behaviour, order of
system calls and errors stay as they are.
