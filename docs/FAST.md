# The fast version: what we want

Draft, Dec 28 2026. It says what stage 5 of [PLAN.md](PLAN.md) is for and what is known so far. Nothing
of it is built. The numbers come from prototypes on a loaded M1 Max with macOS 27; they give
directions, not limits.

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

- `.git` in the standard format is the only truth. Other programs may read and write it at any time.
- Our own data is an addition. Deleted, stale or damaged, it never leads to a wrong result, and it can be made again from `.git`.
- The standard `.lock` files are respected. ori does not overwrite an update of another program with an index that it read before that update.
- A daemon is optional. Without it, or when it dies, results are the same.
- Seen from outside it behaves like upstream: output, exit status, files, order of hooks. Differences are listed.
- No check of integrity is dropped for speed. Start-up time and memory do not exceed those of upstream.

## Shape

    read     a view of index, refs and packs; what was read once stays the same version until the end
      |
    plan     what is to change; no I/O, so it can be tested and proved
      |
    commit   take the lock, check that the view is still current, write, rename
      |
    output   in the order of Git

- Files are accessed in batches: "stat these", "create this tree". Threads on macOS with `getattrlistbulk` where directories are dense; threads on Linux, with `io_uring` as a replaceable part.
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
Still to be done: TLS with ALPN, which decides about HTTP/2 with real servers; other servers as the peer; and reading, which copies at most 8 KiB
at a time and may slow down large packs. hyper needs a part of the tokio crate, not its runtime. HTTP/1.1 comes from hyper as well, so that there is one client.

**Without libcurl in the end.** Our own client replaces it: HTTP/1.1 and HTTP/2, TLS, proxies (HTTP and SOCKS), Basic, Bearer and Digest, client certificates,
`.netrc`, cookies, compression, the certificates of the system. NTLM and Kerberos come last; Kerberos uses the library of the system. libcurl is only a
bridge on the way, and it is removed when every item of a fixed list (the `http.*` settings of Git and what the official tests use) is done or
is listed as not supported. ssh stays a program of the user.

#### Joined by the client, with servers as they are

Nothing here needs a change of a server or an extension that is not in protocol 2 today:

- All wanted references and objects of a command in one request; missing objects of a partial clone collected first.
- Several remotes, submodules and worktrees: the same fetch is done once, requests to one host share a connection.
- Only the references that are needed are asked for (`ref-prefix`), and the answer is used by all commands that wait for it.
- Several references in one push. Separate pushes of the user are never joined: hooks and atomicity would change.
- Negotiation: larger and better chosen groups of "have", to save rounds.
- What a server offers (`want-ref`, bundles, packs at other addresses) is used, and never expected.

### Inflating while receiving

Upstream inflates the objects of a pack as they arrive, on one thread, and starts with the deltas when the whole pack is there. For those it
reads and inflates the data again. Ours does all of it at once:

    receive --> inflate in order --> hash whole objects        (several workers)
                     |           --> resolve deltas whose base is known (several workers)
                     |           --> write files of the new worktree
                     '--> write the pack, checksum of the pack

- **Finding the objects stays in order.** A pack does not say how long an object is when compressed; its end is only known once it has been inflated. So one worker inflates the stream. All that follows runs side by side.
- What has been inflated is kept, within a limit of memory, and not inflated again. A delta whose base is known is resolved at once; the base of an offset delta always comes earlier. Others wait for their base.
- Inflating and deflating take CPU time, they do not wait. The asynchronous side hands them to workers and awaits the result; they never run on the thread that serves connections.
- When too much is waiting, less is received. Memory does not grow with the pack.
- Objects become visible only after the checksum and all checks of today. Files that were written early are removed if anything fails; hooks and filters run after the checks.
- Objects in a pack that is on disk have known places, so they are inflated by several workers. The same holds for deflating in `add`, `commit` and `repack`: each object by itself.

### Results that are kept

Objects never change, so what is computed from their names alone stays right for ever: the difference of two trees, renames, merge bases, the
commits that touch a path. These results are stored beside `.git` and shared by all worktrees.

- The key has everything that the result depends on: names of objects, options, attributes, `replace` and grafts, version of the algorithm.
- They come from the planning functions, which have no I/O. That the stored result equals a new one is what is proved.
- A limit of size, a checksum for each entry; a damaged or missing entry is computed again.
- commit-graph, the index over several packs and the filters of changed paths are kept up to date in the background, in Git's own formats.

### Several questions at once

Ten calls of `git cat-file` took 187 ms, one call that answers ten questions 18 ms (15 runs, load about 280). However fast a command is, starting it stays.
Agents ask for status, diff, log and branches again and again, so there is a way to ask them together, over one view of the repository. It is an addition of
ori with a format of its own; the commands of Git stay as they are.

### Many new objects in one pack

Storing 3,000 new files as loose objects took 3.8 s, of which hashing was 0.2 s. As one pack it took 0.8 instead of 1.8 s of CPU time (3 runs with Git 2.39.1; the elapsed
time varied too much to tell). When `add` or `commit` brings many objects, they go into a pack, which other programs read as well. That the files in `.git` differ from upstream's then is listed as a difference.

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
- On macOS async by itself adds nothing to that: files are never "ready later" there, threads do the work. In batches it costs nothing either, so files can use the same interface as the network.
- Each file as a task of its own is slower than one by one where the operation is short.
- On Linux `io_uring` can go further, because the kernel takes whole batches. Not measured.

### Collecting requests

As a dataloader does: code asks for one object or file, and requests that come up together are carried out together. This makes batches
without every caller having to build them.

- **No waiting by the clock.** A batch goes out when no task can go on without an answer, or when it is full. For the network: while a request is under way the next batch is collected.
- Equal requests are joined. Answers are kept only for what cannot change (objects by their name). The state of files and references is read again.
- Within a batch the order is free: objects by their place in the pack, files by directory. Results and errors go back to the one who asked, and output stays in the order of Git.
- Where the whole list is known in advance (`checkout`, `status`), it is handed over as a list. A task for each file would cost more than `lstat` itself.
- What depends on an answer cannot be collected with it: walking trees goes level by level, a delta needs its base. Known next steps are asked for ahead.
- Nobody waits for a batch while holding a lock that another member of the batch needs.
- The collector is small and has a specification: every request is answered exactly once, with the same result as if it had been asked alone, and none waits for ever.

### System calls

What was measured: small savings are lost in the noise; doing without the work is what counts. In this order:

1. Not at all: caches that are known to be valid, configuration and index read once, no program started for work that can be done in the process.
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

| # | Work | Known so far | Taken if |
|---|---|---|---|
| 1 | Measuring: time per part, counts of system calls, time that locks are waited for and held (trace2, off by default; OpenTelemetry stays outside) | trace2 is ported | - |
| 2 | `status`: the untracked cache, then listing and `lstat` in one step, in parallel | 87 % of the time was the walk for untracked files (12,492 files). `getattrlistbulk` is 1.1 to 3.6 times as fast as `lstat` and listing | 20 % faster than configured Git, small repositories at most 5 % slower |
| 3 | `worktree add`: write files in parallel and build the index directly | 12,000 files: upstream with 4 workers 2.5 s, direct 1.7 s, cloned directories with all contents checked 1.1 s | 20 % faster up to the end of the first `status` |
| 4 | `add`: read and hash before the lock is taken | Upstream holds `index.lock` meanwhile | Lock held for half the time, no update lost to ori |
| 5 | `fetch` and `clone`: work while receiving, one connection for many requests | Upstream checks connectivity and writes files after the pack has been received and indexed | 20 % faster to a finished worktree, with a local server and with delays added |
| 6 | Kept results, and several questions in one call | See above | Repeated `diff`, `log` and `merge-base` 20 % faster; ten questions in less than the time of two commands |
| 7 | One daemon per user that watches all worktrees in use | Upstream starts one per worktree. If events are lost, everything is scanned | Less CPU, memory and total time with many worktrees |
| 8 | `io_uring`; an index of history by segments | Not measured | It is the largest part of a real workload |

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
| Mutation tests | Tests and specifications themselves | Every mutant of new code is caught by a test or a proof, or it is recorded why it changes nothing |
| Comparison with Git, injected faults | What is seen from outside, and whether the real system behaves as the proofs assume | As in Phase 1, and with Git and ori at work on the same repository at once |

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

1. **150 worktrees, `status` in all of them at once.** Measured for a small repository only (see below). Missing: a large one, worktrees on different commits, and with changes.
2. After `status`, `add` and `worktree add`: does the shape pay off? Otherwise the design is reconsidered before other commands move.
3. How much of a tree do agents really read?
4. Linux: nothing above has been measured there.
5. The licence: GPL-2.0-only. Another one would need an implementation written without sight of Git and of the faithful version.
6. Which proofs of the faithful version are still worth it. Specifications can be used again; proofs of code that will be replaced cannot.
7. Is hyper on ritsu fast enough for packs of several GB, or is a client of our own needed?
8. Limits for the commands of every day. The 20 % and 5 % above are proposals.

### 150 worktrees: first measurement

1,000 files, all worktrees on one commit and unchanged, Git 2.98.0 with the untracked cache filled, 8 runs, load about 230. Medians:

| | Until all are done | CPU time of all |
|---|---|---|
| `status`, 150 at once | 0.91 s | 3.3 s |
| `status`, at most 32 at once | 0.97 s | 3.3 s |
| `status`, at most 8 at once | 1.3 s | 3.3 s |
| `git version`, 150 at once | 0.62 s | 1.4 s |

- **About 40 % of the CPU time is starting the program.** Several questions in one call, and a quicker start, count most here.
- In one trace of 16 ms, 7 ms passed before the index had been read, 4.6 ms went into comparing the index with the tree of HEAD, 3.5 ms into `lstat`, 0.9 ms into untracked files. The comparison with HEAD is the same work in all 150: a case for kept results.
- Limiting how many run at once saved no CPU time and made it slower. The shared limit of threads has to show its use with large repositories, where each command starts more threads.
