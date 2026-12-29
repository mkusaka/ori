# Plan

Where things stand is in [STATUS.md](STATUS.md). The goal is fixed in [DESIGN.md](DESIGN.md). Points are in order of importance; those of one stage are worked on at the same time.

## Now

1. **Nothing gets lost.** First reproduce the six interrupted reference migrations in [the checkpoint](STATUS.md#december-29-checkpoint). Finish the long runs of simultaneous writers, kills and random series at the newest commit. Extend the pairs that are stopped at chosen places, and the kills, to every place where a command writes, not to random ones. Errors of the disk (full, input/output) at every write.
2. **`gc` and `repack` at 1.2.** Measure the rewritten way, see which phase takes the rest (walk, copy, index, sync).
3. **Operations close to Git's speed:** writing many files at once (`worktree add`, `clone`), `add` with a sparse index, `cherry-pick` and `revert`, `show` and `log` of a few commits, `reset` in small repositories.
4. **More done by fori alone:** options that are refused today, most used first; every case of upstream's test suite is either passed alone or has its reason written down.

## Then

5. **Revision 2 of the design.** One review of the structure is done. Every change on disk goes through a few typed places; duplicated work becomes one piece; `commands`, about four fifths of the time to build, is prepared to be cut into several crates.
6. **All conditions at one commit,** on macOS and Linux, four kinds, speed with 95 % intervals.
7. **HTTPS** through the separate helper program, see [Decided on the way](#decided-on-the-way).
8. **Before a release:** notices of all licences (among them PCRE2, the Unicode tables and glibc, which Linux programs contain), installation, a warning about what is not supported.

## Later

- Proofs for the parts on which everything rests: locks and references, retirement of packs, the index.
- New objects as one pack instead of loose files; waiting for the lock of the index as an option.

## Open decisions

None.

## Decided on the way

| Decision | Reason |
|---|---|
| `https://` is done by a separate program without code from Git, under its own licence, with `rustls` and `ring` | The usual providers of cryptography for `rustls` have licences that do not go with GPL-2.0-only. Chosen by the owner over libcurl and over leaving HTTPS out |
| fori never adds a `.keep` to a pack that others can see already | Another program may have decided on that pack before |
| An entry of a reflog is removed only if its place and bytes are the same under the lock | Entries can be added meanwhile |
| A command made of others asks all of them whether they can do it before the first change | No half-done work before a refusal |
| `checkout.workers` means threads, not processes; no trace events for what did not happen | The result is the same |
| Bytes of deflate, choice and order of deltas are not compared | They depend on the zlib in use; contents and IDs are compared |
| No shortcut through bitmaps when packs are retired | They do not show links to objects outside the pack |
| Linux programs are static | 0.2 ms for every start |
