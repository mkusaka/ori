# fori: goal and architecture

Revision 1, Dec 29 2026. Joined from two designs made independently; changed after the first seven commands were compared and measured (see Revision 1). **Fixed** marks decisions of the owner. All else may change at a revision.

## Goal (fixed)

A Git client that safely shares the same `.git` with upstream Git, makes the same objects, references and worktrees from the
same operations, and is clearly faster in everyday work. It is compared with original Git 2.98.0; slower cases are shown too.

| Same as upstream | Free |
|---|---|
| IDs and contents of objects; references, reflogs, index entries, worktree, files of a merge or rebase under way | Compressed bytes, choice of deltas |
| Results of merge and rename detection | Text for people, progress, colours |
| Exit status, machine output, diffs that apply | Threads, processes, internal order |
| Locks, configuration, hooks and filters with what they can see | |

- **In:** SHA-1, SHA-256, references as files and as reftable, `gc`, `repack`, bitmaps, partial clones, sparse checkout, submodules, worktrees.
- **Out:** servers (a local path starts the installed Git), svn, cvs, p4, `send-email`, dumb HTTP.
- What is not implemented, or an extension that is unknown, fails before anything is changed. `fori` never runs upstream in place of itself; only the test wrapper does, and counts it apart.

**Finished** when, at one commit, on macOS and Linux, for both hashes and both reference backends:

1. every command and option in the fixed list has a result, with no unexplained difference of state, status or machine output;
2. random sequences by upstream and fori in turn and at the same time lose nothing, and upstream `fsck` is content;
3. **each group** below is at least 1.2 times as fast as Git (geometric mean, lower bound of the 95 % interval), and no operation in it is slower than 0.95. This is the least, not the aim; the owner may raise it after revision 1.

| Group | Operations |
|---|---|
| Looking | `status`, `diff`, `diff --cached`, `log`, `log -- path`, `show`, `blame`, `grep` |
| Asked by tools | `rev-parse`, `branch`, `for-each-ref`, `ls-files`, `cat-file --batch`, `merge-base` |
| Recording | `add`, `commit`, `commit -a`, `stash`, `restore`, `reset` |
| Moving and joining | `switch`, `merge`, `rebase`, `cherry-pick` |
| Worktrees | `worktree add`, `list`, `remove`; `status` in many at once; `add` and `commit` in many at once |
| Network | `clone` (whole, `--depth`, `--filter=blob:none`), `fetch` (nothing new, little, much), `push` (little, much) |
| Upkeep | `gc`, `repack`, writing the commit-graph |

- Each is measured in a small, a middle and a very large repository where that makes sense. A `clone` ends when the worktree is there.
- Network: the other end is upstream Git for both, on the same machine, at full speed and with limited rate and delay. The time of the other end is part of it and is shown apart, since fori cannot shorten it.
- Upkeep: size of the result and memory count too. A faster `repack` with a larger pack is no gain.
- Operations that are mostly the start of a program are measured many times in a row.

## Place and crates

`crates/fori/` is a cargo workspace of its own with its own lock file and CI, excluded from the workspace and the workflows of ori. No dependency on `gitcore`.

| Crate (`fori-…`) | Owns | Uses |
|---|---|---|
| `core` | IDs, hashes, paths, errors; files, locks, child processes, limits, injected faults | - |
| `odb` | Loose objects, packs, idx, MIDX, alternates; writing and receiving packs | core |
| `index` | Index and its extensions, edits | core |
| `refs` | Files, reftable, reflogs, transactions | core |
| `repo` | Discovery, configuration, attributes, ignore rules | core |
| `diff` | Trees, xdiff, renames, three-way merge | core, index |
| `work` | Scan of the worktree, filters, checkout | core, repo, index, diff |
| `history` | Revisions, commit-graph, reachability, bitmaps | core, odb, diff |
| `net` | Protocol, HTTP, ssh, credentials; a program of its own for HTTP | core, odb |
| `commands`, `fori` | One module for each command; command line | all |
| `watch` | The watcher, a program of its own (later) | core |

Network and watcher are not linked into the main program, to keep its start short.

## Rules of the core

1. **One driver per command owns the order**: effects, hooks, output, exit status. Workers only compute on what they are given.
2. **Read, decide, publish.** Decisions are functions without I/O. Before publishing, what they rest on is checked again under the lock.
3. **No common snapshot is assumed.** Index, references and packs each have their own lifetime. A missing pack means: look again, by ID.
4. Between two effects that can be seen, reads may be put together and ordered by place; results go back in the order of Git.
5. Objects are complete before something names them. In a pack, `.idx` comes last.
6. **The hash is a type, the reference backend is chosen per batch.** Both once, when the repository is opened. Options and output are not compiled twice.
7. Threads for files and CPU; `smol` for network and child processes (**fixed** for now). Async access to files is measured for each use (many small files, large files, cold cache, receiving while writing) against threads, and taken only where it wins. Small commands start neither threads nor a runtime. Extra threads are limited for all processes of a user.
8. Locks of others are never removed. After a kill, upstream can go on with what is there.

## Where the two designs differed

| Question | Decided | Why | Looked at again |
|---|---|---|---|
| Few or many crates | Eleven or so | Workers own directories; builds run in parallel | Revision 1 |
| SHA-1/files first, or both kinds | SHA-1/files first, then SHA-256/reftable **before the borders are fixed** | A small first step, without finding out too late | Revision 1 |
| SHA-1 | `sha1dc` | 1,695 against 502 MB/s, collisions detected | IDs compared with a second crate in tests |
| `add`: hash before the lock | As Git at first; then before the lock for files **without filters**, checked again under it | Locked for 0.3 ms instead of 4.9 s with 60 MB. Filters can see the lock | Revision 1 |
| `add` while the index is locked | Fails at once, as Git. Waiting is an option (**fixed**) | Exit status is part of the goal | - |
| Network library | `hyper` on `smol`, and `rustls`, not libcurl | Wish of the owner; HTTP/2 worked in the prototype. Proxies and ways to log in are the risk | Revision 2 |
| Many new objects as one pack | Loose, as Git; tried later | Changes what `gc` and `prune` do | Revision 3 |
| Watcher | Interface from the start; the watcher after the local commands. Git's own FSMonitor is used if configured | Largest gain in large repositories, but every other part has to be right first | Revision 2 |

## Rust (fixed)

- **No `unsafe`.** Every crate has `#![forbid(unsafe_code)]`. System calls go through safe interfaces such as `rustix`. If a measurement shows a large gain that needs `unsafe` (`mmap`, `getattrlistbulk`, `clonefile`),
  it may go into one small crate, `fori-sys`, with a safe interface, a reason for each block, its measurement and a review. The owner is told. That crate does not exist until then.
- **Written as Rust, not translated from C.** Ownership instead of global state, `Result` instead of codes and `die`, enums and `match` instead of flags, iterators and slices, small modules with narrow visibility. No `unwrap` on data from outside.
  Copied algorithms are brought into this form too, as long as results stay the same.
- **Types carry what is known**: hash, checked path, checked name of a reference, a lock that is held, an object that is stored. A wrong order of steps does not compile.
- **Abstractions without a cost.** Generics and borrowed views in inner loops, no allocation, copy or dynamic call per path or object. `dyn` is right at the outer borders, where it keeps the program small.
  That it costs nothing is shown: allocations, instructions, size of the program and start-up are counted in CI.
- An abstraction is added when it has a second user or keeps a rule, not in advance.
- `clippy` and `rustfmt` without warnings; exceptions have a reason beside them.

## Revision 1

The first seven commands (`rev-parse`, `status`, `add`, `diff --cached`, `commit`, `cat-file`, `index-pack`) work for both hashes and both reference backends.
Receiving a pack is 2.3 times as fast as Git. `status` in large repositories (0.6) and `cat-file --batch` (0.4) are slower. The code shows why:
an index is decoded three times in one `status`, one file that has to be looked at again makes everything be looked at again, and an object is looked up twice and copied for each answer.
So the crates stay as they are, and **what they hand each other changes: ranges of one image and batches with their order, instead of single paths and IDs.**

| Border | Stays | Changes |
|---|---|---|
| `core` | `HashKind`, `Id`, `RepoPath`, locks owned by path, temporary files | One header for objects without a heap string; limits of threads for all processes of a user |
| `odb` | Buffers of the caller, streams for large objects | `Reader`: one lookup gives header, then body; batches answer by the order of the request, errors included; `probe` for the presence of many IDs; abbreviations with collisions |
| `index` | Owned bytes, lending cursor, sorted edits, rules of stat | `Image`: opened once, gives slots, directory ranges and racy slots while it is checked; one splice writes edits and the cache-tree together |
| `refs` | Names, expected values, typed transactions, one dynamic call per batch | Pages of rows in flat memory with target, resolved ID and peeled value; no map, nothing resolved twice |
| `repo` | Trust before local configuration, `Layout`, `Storage` | `Policies`: every setting parsed once; one environment for hooks and filters |
| `diff` | Trees as iterators, text, the plan of a merge | Reading and storing trees are two traits; HEAD against the index is one ordered merge without a temporary tree |
| `work` | Files relative to open directories, no links followed, stable reads | The scan gives pages of facts by slot, in order, to a consumer |
| `history`, `net` | Positions, walks; packets, our own adapter of `hyper` to `smol` | Pages of commits; a session that checks the format of hashes; a received pack goes through received, verified, installed |
| `commands` | One driver per command | The kind of repository is chosen once, for a session with one store of each kind |

### Effects

What can be seen from outside goes through types with private constructors in `commands/src/effects/`. A driver chooses the order; it has no other way to do these things:

- **Index:** `Image` → plan → locked → checked (every racy entry that stays was compared) → published, or closed for a hook, read again, then published.
- **Branch:** a move has the old value that is expected, a stored commit, the line of the reflog and the state files that go with it: prepared → moved → finished. An expected value is never dropped to make a move succeed.
- **Hooks:** one variant per hook, with its arguments and whether it can refuse.
- **Sequences** (`rebase`, `cherry-pick`, `revert`): one machine of steps that stops for conflicts and edits, keeps its state in the files of Git, and checks it again when it goes on.
- **Received objects:** private until they are verified and what they need is there; then installed; only then a reference may name them.

A failure says which step was the last to be finished. There is no rollback across files, as in Git.

### Watcher

`status`, `diff` with the worktree, `add -u` and `commit -a` ask one interface once: "what has changed since this token?" The answer is *everything* or *these paths and directories, up to this token*.
It never says "clean". Today it always says *everything*; Git's own FSMonitor and our watcher come behind it. A gap, a restart, a time limit or another configuration means *everything*.

### Order of the changes

1. Effects sealed · 2. One session, pages of references, policies · 3. Reader of objects · 4. Scan by slots · 5. HEAD against the index directly, one splice.
New interfaces come beside the old ones, users move, the old ones go. Every step keeps the comparison for the four kinds equal.

Not changed now: hashing before the lock in `add`, the number of crates, scheduling. TLS is open: the usual providers of cryptography for `rustls` have licences that do not go with GPL-2.0-only.

## Primitives

`sha1dc`, `sha1` (checksums of our own files), `sha2`, `zlib-rs`, `crc32fast`, `memchr`, `rustix`, `nix` (closing a file with its error), `signal-hook`, `regex` (names of functions), `jiff` (time zones), `encoding_rs`, `smol`, `hyper`, `rustls`. Each behind a small function of ours.
For measurements any crate may be tried locally. What is published has a licence that goes with GPL-2.0-only. Code copied from Git or ori says from where, in one line.

## Tests

- **State is compared after each operation** with upstream in an equal repository: all objects, references, reflogs, index, worktree, exit status, machine output, what hooks and filters were given; then `fsck`.
- Upstream and fori in turn and at the same time in one repository; random sequences; damaged files.
- A kill and each error of the system at every step that publishes something, from the first writing command on.
- Official tests through the wrapper, as information: they compare text too.
- Speed: Git and fori in turn on the same machine, at least 20 pairs in each of five jobs, ratio with its interval. If undecided, it is reported so. Git plain, and with untracked cache and watcher. System calls, bytes and files looked at are counted as well.
- Proofs when a part has come to rest: locks, references, splicing the index, readers of foreign bytes.

## Order

| Stage | Work | Question at its end |
|---|---|---|
| **0. Thin line**, one worker and one reviewer | `rev-parse`, `status --porcelain=v2 -z`, `add`, `diff --cached --raw -z`, `commit`, `cat-file`, `index-pack`; with hooks, a filter, a lock held by others, broken packs; first SHA-1/files, then SHA-256/reftable; comparison and benchmark in CI | No unexplained difference, nothing lost beside upstream, and faster? |
| **Revision 1** (done) | Borders between crates are fixed; rewriting allowed | The types hold for all four kinds. The time goes into decoding, looking up and copying the same thing again |
| **1. Local**, in parallel | index/add/status · diff/merge · refs/commit/branch/tag · history/log | |
| **2. Local, second part, and network** | switch/worktree/stash · rebase/cherry-pick · fetch/clone/push · watcher | |
| **Revision 2** | | Are merges and checkout exact? Which reads are repeated? Does the watcher pay? |
| **3. Upkeep and the rest** | repack/gc/bitmaps · submodules/partial/sparse · remaining commands · tests and speed | |
| **Revision 3** | | Is an object ever lost by `gc`? What stays slower than Git? |
| **4. Finish** | Remaining differences, proofs, tuning | The three conditions above |

## Way of working

- One Claude Code session leads: design, borders, division, taking in, pushing. It does not write large parts itself. `pi` workers implement, each with its own directories, in the same worktree; about four at first. Only the leading session commits, and only the paths that fori changed.
- A goal for a worker is a command whose output shows that it is reached.
- To `main`: small commits after build, lint and tests of the touched part. Borders, root manifest and lock file only by the leading session.
- Heavy tests and speed: a branch cut from `main` at intervals, in Actions. What breaks is repaired or taken back before new work in that part.
- Another worker reviews locks, references, deletion and readers of foreign bytes.
- After each revision this file is changed first, then the code.
- `main` is shared with the session working on ori: rebase before pushing, never touch its files or changes.
- Defects of upstream that are not reported do not appear in commits, logs or documents.
