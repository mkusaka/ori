# The fast version: what we want

> Historical draft. See [fori’s current design](../crates/fori/DESIGN.md) for implementation decisions and [the experiments](../proto/fast/README.md) for prototype code.

Draft, Dec 28 2026. It says what stage 5 of [PLAN.md](PLAN.md) is for and what is known so far. Nothing
of it is part of ori. The numbers come from prototypes on a loaded M1 Max with macOS 27; they give
directions, not limits. **Decided** are the goal, the scope and the conditions. All else is a proposal.

## Goal

**A Git client that is compatible, very fast, and held in place by proofs, fuzzing, property-based tests
and mutation tests.**

Speed and assurance belong together: large changes of data structures and algorithms are possible because
a wrong one is caught. Neither is given up for the other.

What fast means, in this order:

1. The commands of every day take as little time as possible: `status`, `add`, `commit`, `diff`, `log`, `switch`, `fetch`.
2. Many worktrees of one repository, used at the same time by many agents and tools, do not make the machine slow. The same work is not done again for each of them.
3. Cost follows what has changed, not the number of files or the length of the history.
4. Fast without configuration: what is safe is used by itself.

## Scope: the client and all that it depends on

| | Parts |
|---|---|
| In | The commands of a client, and **every program of Git that they start**: `index-pack`, `pack-objects`, `unpack-objects`, `rev-list`, `gc`, `repack`, `maintenance`, `commit-graph`, `multi-pack-index`, `submodule--helper`, the merge programs, credential and remote helpers, `fsmonitor--daemon`, ... |
| In, as the other end | `upload-pack`, `receive-pack` and `upload-archive`, which `clone`, `fetch`, `push` and `archive` start for a local path. Over ssh the same programs answer to others, so their input counts as hostile |
| Out for now | What only a server runs: `http-backend`, `daemon`, `shell`, `gitweb` |
| Not ours | ssh, GnuPG, the editor, the pager, hooks and filters of the user. How they are started is ours |

The exact list is taken from a recording of what the official tests of the client start, not from memory.
Where the new core can do the work in the same process it does so, unless the start of the program can be seen from
outside (hooks, trace2, configuration such as `uploadpack.packObjectsHook`).

### How we get there

Proposed: **a new core from scratch, with the faithful code behind it until it is no longer needed.** Data structures, reading,
planning and committing are designed anew, without following the C sources. Commands move to the new core one by one,
what they depend on with them. What has not moved runs on the faithful code, so every command works from the first day.
**At the end nothing in scope runs on the faithful code**; it stays as the reference for comparisons. The first three commands
decide whether this way is kept (see Open).

**One implementation owns a whole command.** Which one is chosen before anything is changed. The faithful code keeps the index,
references, configuration and the open transaction in memory; if both wrote in one process, the one with the older index
would undo the other's update although both took the lock. Until a command has moved completely, the two share only pure functions with
clear inputs and results. A part that still needs the faithful code to change something runs it as a program of its own.

## What may change

| Free | Fixed |
|---|---|
| All structures in memory: index, trees, refs, history | Files in `.git` as other programs see them |
| Our own files beside them: state of the worktree, history, inflated objects | They can be deleted at any time |
| Algorithms, order of work, threads, processes | Output, exit status, order of hooks |

Candidates: paths in one block of memory with offsets instead of a string for each entry; an index that is read only where it is
needed, with changes as a layer on top; the state of files as a tree by directory; history as segments.

## What it is compared with

Git with its own means switched on, not Git as installed:

    core.untrackedCache=true
    checkout.workers=4

With the untracked cache alone, `git status` in a repository of 12,492 files went from 161 to 34 ms.
What ori adds has to be faster than that.

## Conditions

- `.git` in the standard format is the only truth about the repository. Other programs may read and write it at any time. Results also depend on the worktree, configuration outside of it, the environment, and filters and hooks.
- Our own data is an addition. Deleted, stale or damaged, it never leads to a wrong result, and it can be made again from `.git`.
- The standard `.lock` files are respected. ori does not overwrite an update of another program with an index that it read before that update.
- A daemon is optional. Without it, or when it dies, results are the same.
- Seen from outside it behaves like upstream: output, exit status, files, order of hooks. Differences are listed.
- No check of integrity is dropped for speed. Start-up time does not exceed that of upstream. Memory has limits of its own for one command, for many at once, and for a daemon; they are fixed before the measurement that decides.

## Shape

    read     a view of index, refs and packs; what was read once stays the same version until the end
      |
    plan     what is to change; no I/O, so it can be tested and proved
      |
    commit   take the lock, check that the view is still current, write, rename
      |
    output   in the order of Git

- **This shape does not fit every command.** Reading can have effects too: filters and hooks run in the middle, see locks and half-done states, and cannot be run twice. For each command it is written down first what it observes, what it changes, in which order, and what may be left out, moved or repeated.
- A view of index, refs and packs together is not consistent by itself. What has to be read again under the lock is listed for each command.
- Files are accessed in batches: "stat these", "create this tree". Threads on macOS with `getattrlistbulk` where directories are dense; threads on Linux.
- The layer that does I/O is asynchronous for files, network and programs alike, so that reading, receiving, computing and writing overlap. Files are handed over in batches, never one by one (see below).
- Planning stays made of ordinary functions without I/O. They are easier to prove. A command that has little to do does its few reads directly and starts neither a runtime nor threads.
- Receiving, inflating, resolving deltas and writing run as a pipeline with limits on items and bytes.
- The number of threads is limited for all commands of a user together. 150 commands with 4 threads each would be 600.
- Commands move to this shape one by one. What has not moved yet runs on the code of the faithful version in the same binary. Falling back is only allowed before the first side effect.
- The boundary for worktrees ("list the changes", "create a tree", "give me the hashes") is wide enough to put a virtual file system behind it later.

## Means

### Network

Git sends HTTP requests with libcurl, which can already speak HTTP/2, and waits with `select`. Every program that it starts makes connections
of its own. A single fetch is a few requests that need each other's answers, so multiplexing does little for it. The gains are elsewhere:

| Where | What |
|---|---|
| Several remotes and submodules on one host | One process and one connection, with the requests as streams of HTTP/2, instead of a program and a TLS handshake for each |
| A pack that arrives | Inflating, resolving deltas and checking begin while it is received; files are written as soon as their objects are there |
| Partial clones | Missing objects are collected and asked for together, ahead of their use, while other work goes on |
| Bundles and packs at other addresses | Downloaded side by side, continued after an interruption |
| Many commands in a short time | The daemon keeps connections open, and joins fetches of the same remote |

**Runtime: [ritsu](https://github.com/mkusaka/ritsu) first, smol as the alternative.** ritsu has specifications that are checked by machine (Verus,
verus-tla, Loom, Miri), which is what we want here, and it has epoll, kqueue, `io_uring` for files, HTTP/1.1, and TLS by rustls. It is experimental, and slower than smol in its own measurements of starting tasks, which does not matter for a few connections. It stays
behind a small interface of ours, so that it can be replaced.

**HTTP/2: hyper on ritsu, by `ritsu-compat`.** Its tests cover 50 streams at once, bodies beyond the flow control window, abandoned requests and shutdown.
TLS with ALPN, curl and nginx as the other end, and larger reads were added on Dec 28 2026. With the connection and its consumer on one worker, a download over HTTP/2 with TLS
reaches 0.90 to 1.00 of the throughput of Tokio ([ritsu's record](https://github.com/mkusaka/ritsu/blob/main/docs/receive.md)). hyper needs a part of the tokio crate, not its runtime. HTTP/1.1 comes from hyper as well, so that there is one client.

**Measured** (HEAD of ten repositories on github.com, protocol 2, 4 runs, same answers): ten programs one after another 13.8 s, ten at once 3.2 s, ten streams of one connection
0.96 s, with 1.1, 1.1 and 0.05 s of CPU time. Now and then one stream never got an answer, once in about 30 runs also with curl. So every request has a time limit
of its own and is asked again on a new connection where that is safe.

**Without libcurl in the end.** This is a goal of its own, not a means for speed. Our own client replaces it: HTTP/1.1 and HTTP/2, TLS, proxies (HTTP and SOCKS), Basic, Bearer and Digest, client certificates,
`.netrc`, cookies, compression, the certificates of the system. NTLM and Kerberos come last; Kerberos uses the library of the system. libcurl is only a
bridge on the way, and it is removed when every item of a fixed list (the `http.*` settings of Git and what the official tests use) is done or
is listed as not supported. ssh stays a program of the user.

#### Joined by the client, with servers as they are

Nothing here needs a change of a server or an extension that is not in protocol 2 today:

- All wanted references and objects of a command in one request; missing objects of a partial clone collected first.
- Several remotes and submodules: requests to one host share a connection if the user, credentials, proxy, TLS settings and extra headers are the same.
- Only the references that are needed are asked for (`ref-prefix`). This is a hint: a server may send more, so the client still selects.
- Joining the same fetch of several commands comes last. Depth, filter, tags, `FETCH_HEAD`, reflogs and hooks may all differ.
- Several references in one push. Separate pushes of the user are never joined: hooks and atomicity would change.
- Negotiation: larger and better chosen groups of "have", to save rounds.
- What a server offers (`want-ref`, bundles, packs at other addresses) is used, and never expected.

### Inflating while receiving

Upstream inflates the objects of a pack as they arrive, on one thread, and starts with the deltas when the whole pack is there. For those it
reads and inflates the data again. Ours does all of it at once:

    receive --> inflate in order --> hash whole objects        (several workers)
                     |           --> resolve deltas whose base is known (several workers)
                     |           --> prepare files of the new worktree, not visible yet
                     '--> write the pack, checksum of the pack

- **Finding the objects stays in order.** A pack does not say how long an object is when compressed; its end is only known once it has been inflated. So one worker inflates the stream. All that follows runs side by side.
- What has been inflated is kept within a limit of memory. Beyond it data is dropped and inflated again from the pack: a pack may name all its bases first and all deltas last. A delta whose base is known is resolved at once; the base of an offset delta always comes earlier. Others wait for their base.
- Inflating and deflating take CPU time, they do not wait. The asynchronous side hands them to workers and awaits the result; they never run on the thread that serves connections.
- When too much is waiting, less is received, but never so little that a base that others wait for cannot arrive. This is to be proved. A small record for each object remains.
- Objects become visible only after the checksum and all checks of today. In quarantine they are visible to certain hooks only, never to a cache or a daemon that others use.
- **Files are prepared in a directory that nobody else uses and appear after the checks.** To delete visible files after a failure is not enough: editors and watchers have seen them, and the user may have changed them. Only plain files are prepared; those with filters, symlinks, submodules and paths that collide wait for the usual checkout. Attributes and sparse patterns have to be known first.
- A missing object is only fetched where Git would do so: each request carries whether it may be missing, whether the network may be used, and from which remote.
- Objects in a pack that is on disk have known places, so they are inflated by several workers. The same holds for deflating in `add`, `commit` and `repack`: each object by itself.

Measured with packs of golang/go, 4 workers, the same checks for collisions, `verify-pack` and `fsck` passed. Seconds until the files of the
worktree are there (median, 2 to 4 runs; Git with 4 checkout workers):

| | Git 2.98.0 | Prototype |
|---|---|---|
| One commit, 31 MB, 13,372 files, as fast as possible | 3.2 | 1.7 |
| The same at 10 MB/s (3.1 s for the transfer alone) | 4.8 | 3.3 |
| 2,000 commits, 44 MB, at 50 MB/s | 5.9 (best 4.8) | 5.4 (best 5.1) |
| Pack and its index only, one commit, as fast as possible | 1.4 | 0.6 |
| Pack and its index only, 2,000 commits, at 50 MB/s | 3.1 | 1.4 |

- The pack is ready in about half the time. Writing files side by side with it saves the checkout on slow lines. For the third pack writing the files took most of the time and the gain is not certain.
- This prototype keeps everything in memory, writes the files where they are visible, and writes no index of the worktree. The real one has to do more.
- **A limit of memory costs next to nothing.** A second one drops data beyond a limit and makes it again from the pack: linux, 307 MB, took 8.7, 8.1 and 7.9 s with limits of 4,000, 512 and 128 MB, Git 25.1 s. The whole process used 1,812, 758 and 442 MB, Git 171 MB. golang/go with 2,000 commits:
  1.2 s with 128 MB, 1.3 s with 32 MB, Git 2.7 s. On Linux in CI: 2.8 to 3.8 s against 7.5 and 8.5 s. All index files were equal to Git's.

### Results that are kept

Objects never change, so what is computed from them alone stays right for ever. That is true of fewer results than it seems: with the same HEAD, an entry in `.git/shallow` changes
the history, and the same blob gives different files at two paths with different attributes. In this order:

1. Objects and parsed trees.
2. The difference of two fixed trees.
3. Merge bases, history of a path, renames.
4. Nothing that depends on a worktree, an index or an external filter.

- The key has everything that the result depends on: format of hashes, names of objects, options, `replace`, grafts, shallow boundary, limits and settings of renames, attributes and where they come from, version of the algorithm.
- A kept result must not hide that an object is missing, where Git would report or fetch it. A checksum finds damage, not a wrong or stale key; both are part of the specification.
- What Git already has comes first: the tree cache in the index, commit-graph, Bloom filters, the index over several packs. `status` compares the index with HEAD in about 0.2 ms by means of the tree cache.
- They come from the planning functions, which have no I/O. That the stored result equals a new one is what is proved.
- A limit of size, a checksum for each entry; a damaged or missing entry is computed again.
- commit-graph, the index over several packs and the filters of changed paths are kept up to date in the background, in Git's own formats.

### Several questions at once

Ten calls of `git cat-file` took 187 ms, one call that answers ten questions 18 ms (15 runs, load about 280). However fast a command is, starting it stays.
Agents ask for status, diff, log and branches again and again, so there is a way to ask them together, over one view of the repository. It is an addition of
ori with a format of its own; the commands of Git stay as they are.

### Many new objects in one pack: an option, not the default

Storing 3,000 new files as loose objects took 3.8 s, of which hashing was 0.2 s. As one pack it took 0.8 instead of 1.8 s of CPU time (3 runs with Git 2.39.1; the elapsed
time varied too much to tell).

**It can be seen from outside**, so the default stays with loose objects: `rev-list --unpacked` leaves the commit out, `prune` no longer removes an unreachable object, automatic `gc` starts at other times,
and `core.fsync` treats packs and loose objects differently. All but the last two were reproduced with Git 2.98.0. Before it is offered as an option, the cost of later `gc` and `repack` is measured too.

### Files at the same time

Measured with 6,000 files of 4 KB in 120 directories, on a heavily loaded machine (load about 300), so only the relations count. Median and, in
brackets, best time in ms:

| | One by one | 4 threads | 16 threads | Async, each file by itself | Async, in batches of 32 |
|---|---|---|---|---|---|
| Read, cached (19 runs) | 277 (169) | 121 (62) | 102 (46) | 272 (128) | 104 (63) |
| `lstat`, cached (19 runs) | 18 (14) | 12 (5) | 10 (6) | 36 (20) | 11 (5) |
| Read, not cached (6 runs) | 963 (734) | 655 (453) | 930 (711) | 502 (452) | 481 (400) |

Async used ritsu with 4 threads for files. It follows that:

- **Doing several operations at once is what helps**, about twice, cached or not.
- On macOS async by itself adds nothing to that: files are never "ready later" there, threads do the work. In batches it was as fast as 4 threads here, so files can use the same interface as the network.
- Each file as a task of its own is slower than one by one where the operation is short.
- On Linux `io_uring` did not help: slower than threads for `lstat`, and for reading only 1.1 to 1.2 times as fast with a cold cache, for about twice the CPU time (see below).

### Collecting requests

As a dataloader does: code asks for one object or file, and requests that come up together are carried out together. This makes batches
without every caller having to build them.

- **No waiting by the clock.** A batch goes out when its queue has been offered to all tasks that are ready once, when it is full, or when asked to. "When all tasks wait" is not enough: an unrelated task that goes on would hold it back for ever. For the network: while a request is under way the next batch is collected.
- Equal requests are joined if the conditions are equal too (may it be missing, may it be fetched, quarantine). If one of those who wait is cancelled, the others still get their answer. Answers are kept only for what cannot change (objects by their name). The state of files and references is read again.
- Within a batch the order is free: objects by their place in the pack, files by directory. Results and errors go back to the one who asked, and output stays in the order of Git.
- Where the whole list is known in advance (`checkout`, `status`), it is handed over as a list. A task for each file would cost more than `lstat` itself.
- What depends on an answer cannot be collected with it: walking trees goes level by level, a delta needs its base. Known next steps are asked for ahead.
- Nobody waits for a batch while holding a lock that another member of the batch needs.
- The collector is small and has a specification: every request is answered exactly once, with the same result as if it had been asked alone, and none waits for ever.

### System calls

What was measured: small savings are lost in the noise; doing without the work is what counts. In this order:

1. Not at all: libraries that a command does not need, caches that are known to be valid, configuration and index read once, no program started for work that can be done in the process.
2. Once for many: `getattrlistbulk`, `writev`, `io_uring`, one fsync for a group where the configuration allows it.
3. Cheaper: paths relative to an open directory, `statx` with only the fields needed, `mmap` or `pread` by measurement, `copy_file_range` and reflinks.

The number of system calls of each command is recorded and compared in CI. It is more stable than times.

### Abstractions without a cost

- Types carry what is known: SHA-1 or SHA-256, a checked path, a lock that is held. A wrong order of steps does not compile, and nothing is checked twice at run time.
- The kind of hash is chosen once at the start; the loops inside are compiled for each kind. No dynamic calls in inner loops, but there where it keeps the program small.
- Parsers return views into the file instead of copies.
- "Without a cost" is checked: instructions, size of the program and start-up time are measured, because code that is compiled many times costs both.

### Rust nightly

Used where a measurement shows a gain. Unstable in the nightly of Dec 16 2026, and of interest here:

| Feature | For |
|---|---|
| `portable_simd` | Searching and comparing bytes, with one source for arm64 and x86-64 |
| `allocator_api` | Standard collections in the memory of a command |
| `read_buf`, `core_io_borrowed_buf` | Reading without clearing the buffer first |
| `likely_unlikely`, `thread_local`, `write_all_vectored` | Inner loops, worker state, gathered writes |
| `-Z` options, such as building the standard library with our settings | Size and start-up |

- The nightly is fixed by date and changed on purpose. Each feature is behind a switch of the build, and **the program builds with stable Rust without them, with the same results**.
- Both builds pass all tests. Verus and Kani bring compilers of their own (now 1.100.1 and a beta), so proofs are made for the stable source; what only the nightly build has is compared with it by tests, fuzzing and Kani where it can read it.
- Features known to be incomplete or unsound (`generic_const_exprs`, `specialization`) are not used.

### Memory

- One block of memory for a command, given back as a whole at the end. Paths and entries of the index lie next to each other.
- Buffers for inflating and reading are used again. Inner loops do not allocate; tests count it.
- Large data is streamed with a limit; nothing grows with the size of a repository unless it has to.
- The allocator (that of the system, mimalloc and others) is chosen by measurement, for time, peak and the start of a program.
- The build: link-time optimisation, one unit of code, and optimisation with recorded profiles, each kept only if it helps.

## Work, in order

Changed after the measurements of Dec 28 2026: starting and "not looking at all" are worth more than looking faster.

| # | Work | Known so far | Taken if |
|---|---|---|---|
| 1 | **Quick start**, in the faithful version already: no frameworks and no libraries of Homebrew at the start | Tried in ori: 6.2 to 3.2 ms of CPU time, 14 to 7 ms until done. An empty program needs 1.6 ms | All tests of the daemon pass |
| 1b | **Fast checksums for our own files**, in the faithful version as well: SHA-1 of the system where Git allows it (`*_SHA1_UNSAFE`), collisions still looked for in objects | Tried in ori: `add` of one file in chromium 1.12 to 0.63 s, linux 0.14 to 0.09 s | Same bytes in all files, all tests pass |
| 2 | Measuring: time per part, bytes read and inflated, files looked at, programs started, locks waited for and held (trace2, off by default); some days of real use | trace2 is ported | - |
| 3 | For each command: what it observes and changes, and what may be moved or repeated | `add` cannot run filters before the lock: a filter saw the lock and other content was stored | Checked against Git |
| 4 | `status`, `diff`, `diff --cached` of small repositories: index read in place, configuration read once | 145 at once: 1.29 to 0.99 s and 2.2 to 0.8 s of CPU time. The prototype does not read configuration or ignore files | 20 % faster than configured Git |
| 5 | **One daemon per user that says what has changed** | 13,371 files, 20 at once: Git 0.60 s and 3.6 s of CPU time, nothing to look at 0.13 and 0.08 s. In chromium 4.8 s, with Git's own watcher 1.2 s, nothing to look at 0.05 s. These are limits; with a prototype of the daemon see below | Less CPU, memory and time with many worktrees, daemon included |
| 6 | Several questions in one call | 150 worktrees with four questions each 0.43 s, see below | Ten questions in less than the time of two commands |
| 7 | `worktree add`: write files in parallel and build the index directly | 12,000 files up to the end of the first `status`: upstream 2.1 s, direct 1.9 s, cloned directories with all contents checked 2.0 s; cloning uses about 1 instead of 125 MB of disk | 20 % faster, or the space is worth it |
| 8 | `add`: read and hash plain files without filters before the lock, check them again under it | 60 MB: locked for 0.3 ms instead of 4.9 s, see below | Lock held for half the time, no update lost to ori |
| 9 | `fetch` and `clone`: work while receiving, one connection for many requests | See above | 20 % faster to a finished worktree |
| 10 | Kept results; an index of history by segments | Not measured | It is the largest part of a real workload |

The daemon only watches at first. Limits for all commands and shared connections need other guarantees and come later, if at all. It has to notice lost events, know up to which
moment it has seen everything, leave no gap between the first scan and the start of watching, and start again with a full scan after a restart. If in doubt, everything is looked at.

Later, if agents turn out to read only a small part of a tree: files that appear when they are opened
(FUSE on Linux first, FSKit on macOS after that).

Cloning directories (`clonefile`) is an option that has to be switched on, because Apple advises against it for
directories. It uses a source that only ori writes, never a worktree of the user: ignored files would be copied too.

### Only after a measurement

Each of these may be right, but only once it is shown that the part it speeds up is a large one:

| Idea | To be shown first |
|---|---|
| SHA-1 and SHA-256 with instructions of the CPU | Share of hashing. The detection of collisions stays for everything that comes from outside |
| Inflating at once with a library made for it (libdeflate, zlib-rs) | Time for small objects, whose size is known |
| First page of `log` and `diff` before the rest is computed | Time to the first line, with the order of Git |
| Commands of a person on fast cores, background work on efficient ones | Waiting time while many agents are at work |
| SIMD beyond single functions | Share of the function; the plain version stays as the reference for the proof |
| Formats of our own for our additional data | That Git's formats or a simple file are the limit. Never for what `.git` holds |
| Lock-free structures | That waiting for a lock shows up at all. They need Loom and a proof of their own |

What people and agents really run decides the order of all this: some days of trace2 on the machine of the developer, counted as number of calls times
duration. The record holds paths and arguments and stays on that machine.

### Tried and rejected

- `clonefile` for each file: as slow as writing it.
- Listing and `lstat` in one step (`getattrlistbulk`) for `status` when the untracked cache is valid: 0.81 instead of 0.64 s for 20 worktrees with 13,371 files, and 4.6 instead of 2.9 s of CPU time, because the listing itself is not needed then.
- The same call without care for names that differ only in case: 13 files of linux were reported as deleted instead of changed.
- `FSEventStreamFlushSync` alone to learn of the latest changes: about 9 of 10 were not known yet. See below.
- `io_uring` for `lstat` of many files: 105 to 146 ms instead of 40 to 56 with 4 threads, and 1.5 to 2.6 times the CPU time.
- Rewriting `status` for large repositories without a watcher: with 13,371 files the prototype was at best a sixth faster than configured Git. `lstat` is nearly all of it.
- Keeping the comparison of the index with HEAD: Git's tree cache does it already.
- `openat` and other small savings of system calls: within the noise.
- More than 4 threads for files on APFS as the default: at most a little faster, for much more CPU time.
- `status` that never writes the index back: files with ambiguous times are read again each time, about 57 instead of 3 ms for 1,000 files.
- Setting file times into the past to save the first check: a change can be missed.
- Judging by its checksum alone whether an index has changed: with `index.skipHash` it is always zero.

## Learning from others

| Project | What we take | What we do not |
|---|---|---|
| gitoxide | Parallel checkout (4 threads were best), search of packs, one watcher shared by many users | - |
| Sapling | History as segments, as an addition to `.git` | Its `status` in `.git` mode, which calls Git |
| EdenFS | `status` from a journal of changes, hashes on request, replacing a daemon while it runs | A virtual file system as the default |
| Jujutsu | Build the new index first, read the current one again under the lock | A format of its own as the truth |
| Bun | Copying whole directories, inflating small data at once | Making a watcher again without covering the gap |
| libuv, Parcel watcher | One watcher for all paths, changes since a point in time | Ignoring lost events |
| ripgrep | Parallel walk of directories | Its ignore rules without a comparison with Git's |

Ideas are taken, not code, unless the licence has been checked. GPL-2.0-only cannot take code that is only under Apache-2.0.

## How it is held in place

**Proofs are used wherever they can be.** The new core is written so that it can be proved: pure functions apart from I/O, small
modules, explicit state, no global variables. A function without a proof is an exception with a written reason.

| Method | For | Passed when |
|---|---|---|
| Verus | Everything pure, without a limit on sizes: index, trees, ignore rules, deltas, history, plans. A fast function gives the result of a simple reference function | Proved |
| Kani | Reading of bytes, arithmetic, `unsafe`, code that Verus cannot take | Proved within bounds that are written down |
| Verus state machines, tied to the production functions | Locks, replacing files, references, `gc` beside other programs, a stop at any step | No update lost to ori, nothing half written becomes visible |
| Temporal logic (such as verus-tla) | Retries, waiting for threads and locks, the daemon | Who waits gets on in the end, under conditions that are written down |
| Loom | Threads within a process: queues, pools, shared caches | All interleavings of small cases. For large ones a random scheduler such as Shuttle |
| Miri | `unsafe` and the memory model | No undefined behaviour in the tests |
| Property-based tests | Sequences of operations on random repositories; writing and reading back; with and without caches | A failure is reduced to a small case, which stays as a test |
| Fuzzing, guided by coverage | All data from outside: packs, index, protocol, configuration, our own files | No crash, no reading beyond the end, no unbounded memory; differences from Git are explained |
| Mutation tests | Tests and specifications themselves, for the operators and files in a fixed list | Every mutant in the list is caught by a test or a proof, or it is recorded why it changes nothing |
| Comparison with Git, injected faults | What is seen from outside, and whether the real system behaves as the proofs assume | As in Phase 1, and with Git and ori at work on the same repository at once |

**What is proved first.** A pure function that is right helps little if it is given a stale index. In this order:

1. Data that has not been checked never becomes visible, and no update rests on a stale state.
2. A kept result is only used when all that it depends on is the same.
3. Collecting: what is answered together could have been answered one by one at some moment.
4. Deltas, readers, index and trees; then that cancelling and failing give everything back and nobody waits for ever.
5. The fast algorithms that a measurement has selected.

That ritsu is proved says nothing about what is built on it: requests, queues, cancelling and buffers of ori need a state machine of their own, tied to the code.

**Speed is guarded as well.** In CI the amounts that do not vary: system calls, bytes read, copied and inflated, files looked at, programs started. Times are compared on one machine in alternating order,
against Git, the faithful version and the last fast version, as median and p95; if they scatter too much, nothing is decided.

### Tools of our own

Where the tools do not reach, we extend Verus ourselves, as verus-tla does. The first candidate is **a model of what Git needs from a
file system**: creating a file exclusively, rename, link, fsync, several processes, a stop at any point. Every proof about locks
and references needs it. After that: byte formats that are proved to read back what they wrote.

- What exists is used first (vstd, state machines, verus-tla, Vest), and an extension is only made for a proof that needs it.
- An extension adds as few axioms as possible. Each is listed, and tested against the real macOS and Linux.
- It is kept apart from ori, so that others can use it.

### Rules

- The rules of [verification.md](verification.md) hold: the subject is the production code, every proof has a control that must fail, and a model alone proves nothing about the program.
- For each function in the new core it is listed whether it is proved, proved within bounds, or only tested, and why.
- "Proved" is said of these properties, not of the program. The operating system, the compiler, the solver and foreign libraries are assumed.
- A command moves to the new core only when all methods that apply to it have passed, and it is faster.

Repositories, at fixed commits: TypeScript (dense directories), nixpkgs (sparse ones), linux, firefox (500,000 files),
homebrew-core (long history), and one with fewer than 1,000 files.

## Open

1. The first decision comes earlier than three whole commands: one reading path, one change under a lock, and one asynchronous path, each from end to end. Small experiments before that: an index that another program changes meanwhile, a filter that watches, made-up orders of completion and cancelling.
2. After `status`, `add` and `worktree add`: does the shape pay off? Otherwise the design is reconsidered before other commands move.
3. How much of a tree do agents really read?
4. Linux: a watcher, and small repositories.
5. The licence: GPL-2.0-only. Another one would need an implementation written without sight of Git and of the faithful version.
6. Which proofs of the faithful version are still worth it. Specifications can be used again; proofs of code that will be replaced cannot.
7. Is hyper on ritsu fast enough for packs of several GB, or is a client of our own needed?
8. Limits for the commands of every day. The 20 % and 5 % above are proposals.

### `status` in many worktrees

All at once, nothing cached by ori, Git 2.98.0 with a valid untracked cache, `--no-optional-locks`, load about 70 to 120, medians, elapsed time and CPU time of all:

| | 145 worktrees, 1,000 files, unchanged (9 runs) | 20 worktrees, 13,371 files, different commits, half of them changed (14 runs) |
|---|---|---|
| Git | 1.29 s, 2.2 s | 0.60 s, 3.6 s |
| ori today | 1.19 s, 1.8 s | 0.66 s, 3.9 s |
| ori with the quick start | 1.06 s, 1.3 s | 0.64 s, 4.0 s |
| Prototype: `lstat` of files and directories | 0.99 s, 0.8 s | 0.51 s, 2.8 s |
| Prototype: told that nothing changed | 0.91 s, 0.5 s | 0.13 s, 0.08 s |

- **Small repositories: starting costs most. Large ones: `lstat`.** The two need different means.
- The prototypes read neither configuration nor ignore files, so they show what can be reached at most. The output of a third one that lists the directories was equal to Git's in all 20 worktrees.
- An earlier version of this section gave 3.3 s of CPU time for Git and called the comparison with HEAD repeated work. Both were wrong: the measurement had made the untracked cache invalid by using another `HOME`, and the comparison takes 0.2 ms.

### Very large repositories

linux (98,370 files, index of 11 MB) and chromium (526,624 files, 80 MB), one commit each, medians, load 40 to 110. `status` without changes by us:

| | linux (20 runs) | chromium |
|---|---|---|
| Git | 821 ms | 17 s (once) |
| Git, untracked cache | 189 ms | 4.8 s (4) |
| Git, untracked cache and its own watcher | 80 ms | 1.2 s (21) |
| Prototype, `lstat` with 8 threads | 162 ms | 5.0 s (4) |
| Prototype, told that nothing changed | 11 ms | 0.05 s (21) |

- **macOS remembers 263,168 files and directories here (`kern.maxvnodes`). Beyond that `lstat` becomes much slower.** Visiting linux worktrees in turn took 0.29 and 0.33 s each for one and two of them, 0.99 and 0.95 s for three and four, with 2.5 to 3 times the CPU time.
  The limit is shared by the whole machine, so many small worktrees reach it as well. No way of calling `lstat` helps; only not calling it does.
- **The comparison for a daemon is Git with its own watcher**, not Git without. In chromium 1.6 of 1.9 s of one such run were spent on untracked files. Why is not known yet.
- **A watcher needs a cookie**: a file that is created, and seen in the events, before the answer. 1,200 changes, in one directory or spread over 150 under one watcher: none was missed, median 2 to 3 ms, p95 12 to 22, at most 78. This test did not cover lost events or a restart of `fseventsd`.
- **Writing the index is most of `add` in chromium**: 0.63 of 0.99 s, nearly all of it the checksum. It takes 591 ms with the search for collisions and 34 ms with the SHA-1 of the system. Since `.git` stays the truth, the whole index has to be written each time, unless Git's split index is used.
- **History needs a commit-graph, more than new code.** linux, 1,531,081 commits, without file contents: `merge-base HEAD v5.0` 25 s without and 0.8 s with it, `log -5` of a file that rarely changes 6.9 and 1.2 s. It took 65 s to write. Filters of changed paths brought the latter to 0.6 s and took 9 minutes. A clone has neither by default.
- **Receiving linux** (307 MB, pack and its index only, both with fsync, 3 runs, equal index files): Git 15.2 s, prototype 4.9 s, about the same CPU time. The prototype needs 2.1 GB of memory, as it drops nothing.

### A daemon for all worktrees: prototype

One process watches all worktrees. `status` asks it what has changed since the last answer and looks only at that, at what was not clean before, and at what is new in the index. macOS, medians, load 60 to 100:

| | Git, untracked cache | With the daemon |
|---|---|---|
| linux, unchanged (9 runs) | 0.89 s (best 0.26), 1.8 s of CPU time | 0.09 s (best 0.04), 0.013 s |
| linux, one file changed (5) | 0.85 s, 1.7 s | 0.09 s, 0.014 s |
| 150 worktrees of 1,000 files at once (9) | 1.9 s, 3.9 s | 1.5 s, 0.7 s |
| The same, one file changed in each (5) | 2.3 s, 3.7 s | 1.5 s, 0.7 s |

- The daemon watched 151 worktrees with 8 MB of memory, needed about 0.5 ms of CPU time for an answer, which is not part of the table, and none while nobody asked.
- All these worktrees together are just beyond the limit of `kern.maxvnodes`, which explains the wide range for Git.
- **Compared with Git after random changes**: write, delete, rename, symlinks, permissions, ignore files, names that differ in case or in the form of Unicode, `add`, `commit`, `reset`, `checkout`, the daemon killed, its events stopped.
  After the last correction 11,414 comparisons with 21 seeds, 15 of them new, had no difference. With one path of each answer left out, or without the cookie, the test finds differences.
- **What it found on the way is what the real one has to get right.** In the daemon: `.gitignore` was taken for something inside of `.git`. In `status`: symlinks in the place of directories; a directory in the place of a tracked file; two entries of the index for one file on a disk that ignores case, as linux has them;
  the letters of a name on the disk and in the events; directories that may be listed but not entered, and the other way round. Some appeared only after several thousand comparisons.
- **The journal of the daemon is proved** with Verus, on the source that the daemon is built from: an answer has every change since the token, or says that everything has to be looked at. Five broken copies fail. That FSEvents delivers what happened before the cookie is an assumption.
  The mistake with `.gitignore` was outside of the proof: a proved part does not help if a change never reaches it.
- Not covered: filters, submodules, nested repositories, sparse checkouts, and a real restart of `fseventsd`. An earlier version of this text said that its end is noticed. It was not: the daemon could not read the name of that process. It now finds it and asks the system to be told of its end, but no restart has been tried.

### Several questions in one call: prototype

Branch, HEAD, the last ten commits and `status`, with the daemon (8 runs, load about 115):

| | Time | CPU time |
|---|---|---|
| One worktree, four commands of Git | 119 ms | 55 ms |
| One worktree, one call | 29 ms | 9 ms |
| 150 worktrees, only `status`, Git, all at once | 1.77 s | 2.3 s |
| 150 worktrees, only `status`, the prototype, all at once | 1.25 s | 0.6 s and 0.07 s in the daemon |
| 150 worktrees, all four questions, one call with 8 threads | **0.43 s** | 0.2 s and 0.06 s in the daemon |

### `add`: prototype

It reads, hashes and stores the files before it takes the lock. Under the lock it reads the index anew, looks whether the files are still the same, and puts the entries together. Plain files only, no filters; it drops the extensions of the index.

- **The index is locked for 0.3 ms instead of 4.9 s** while a file of 60 MB is added (7 runs).
- **41 at once**, one of them with 60 MB: with Git 40 fail because of the lock, with the prototype, which waits for it, none. Half and half: only those of Git fail. No entry was lost in any run (4 each), and `fsck` was content.
- **Proved** with Verus on the source it is built from: every entry of the index that was read under the lock is in the new one, unless this `add` is about the same path, and everything added is there. Three broken copies fail. That the order is right is not proved yet, nor that the lock keeps others away.
- Waiting for the lock differs from Git, which fails at once. It has to be an option, or be listed as a difference.

### Linux

CI of GitHub, 4 processors, linux with 98,000 files, Git 2.98.0. Two machines, arm64 and x86-64:

| `status` | Warm | Cold cache |
|---|---|---|
| Git, untracked cache | 67, 82 ms | 245, 299 ms |
| Prototype, `lstat` with 4 threads | 40, 56 ms | 361, 440 ms |
| Prototype, 16 threads | 40, 56 ms | 183, 238 ms |
| Prototype, best with `io_uring` | 112, 105 ms | 684, 804 ms |
| Prototype, told that nothing changed | 6, 5 ms | 28, 30 ms |

- **No sudden slowness with several worktrees**: one, two or three in turn took the same time each.
- With a cold cache more threads than processors help, with a warm one they do not.
- Starting is cheap: an empty program 0.3 ms, Git 0.5, **ori 0.8**. The main reason is known: the program holds 22,421 addresses that are adjusted at each start (Git 4,553), which writes to about 110 more pages.
  Linked for a fixed address ori needs 0.60 instead of 0.78 ms. The price is that the program itself is always loaded at the same address, which makes attacks easier, so fewer such addresses are better; they are spread over the whole program. A more compact list of them (`relr`) did not help. An empty Rust program needs 0.1 ms more than one in C.
