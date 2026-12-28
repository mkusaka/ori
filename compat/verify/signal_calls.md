# Signal and child call review (U05 and U13)

Run `python3 -B compat/verify/signal_calls.py` on either host. The table starts
at the 16 callbacks in the files of `docs/signal-handlers.tsv`, not at the
code installing them. Default/ignored dispositions, atexit, the parent and
HTTP's deferred work are not callbacks. The fork row starts immediately after
`fork` and ends at the first parent-only mask restore. The middle column
records source calls including both cfgs and branches; the last gives the
crate edges followed **in this context**. `-` means none. Review changes to
both columns together. Local closures are scanned in place. Include iterator
and converter destruction and the three built-in trace targets by hand.

This is partial. Source matching assumes rustfmt layout. It cannot resolve
arbitrary traits, macros, aliases, implicit panics, destructors or function
pointers. In particular, diagnostics, formatting, repository access and
standard library internals on already unsafe branches are not expanded to
leaves by hand. The optional `--ir` command in the script lists compiler
callees per gitcore root, even below those branches, and rejects unexpected
external child dependencies, but only prints undefined Rust symbols. It does not
link dependencies or see through indirect calls. It reports extra edges, for example from the exit-only half
of `cleanup_children`, not necessarily executed calls. HTTP lives outside
that library. Use a fresh target per platform. Keep the source check even
with IR: it covers the fork return, non-native cfgs and inlined sites.

## System interface

Compare against POSIX.1-2017 XSH 2.4.3 (including corrections), Linux
`signal-safety(7)` and Darwin `sigaction(2)`/`signal(3)`. `SAFE` is the
reviewed POSIX subset here, not a union of all functions that happen to be
reentrant on one host. No extra safety is inferred from a Darwin or
Linux manual being silent. `EXCEPT` gives the reason for each non-list
source symbol; a finding there is **not** permission to use it. `errno` is
thread-local (`__error` on Darwin, `__errno_location` on Linux); the two
returning job-control handlers save and restore it. Fatal chains assume
termination; preservation if a chained handler returns is open. Wait-status
macros are arithmetic. Do not infer safety of a Rust API from the final
syscall alone. Assume native lock-free pointer, 32/64-bit and byte atomics
on the reviewed arm64 targets.

**Shared exception, U05 and U13:** `wrapper::handle_nonblock` calls
`poll(fd, POLLOUT, -1)` through the `xwrite` EAGAIN retry. This is flagged separately, not accepted by the common safe
list. The Linux `signal-safety(7)` listing is not evidence about Darwin.
The terminal diagnostic path (`write_err` → `write_in_full`) could block
indefinitely on nonblocking stderr. `child_die` normally has a blocking
notification pipe and writes eight bytes, but neither the source inventory
nor the IR proves EAGAIN unreachable. The compiler check reports `poll` as
a reviewed exception, not a clean child dependency. Platform guarantees
and progress remain open.

## Handler paths and lifetime assumptions

* Progress and fast-import set static flags; daemon's child callback is
  empty. HTTP records the signal or chains, using static atomics. `pop`
  reads a static array, checks the signal number and zero depth, and uses
  `n-1`; `push_raw` checks capacity. Bounds panic edges remain in IR. This
  is not a proof of serialisation of concurrent stack updates.
* Tempfile and reftable walk leaked nodes. The handler sets its flag before
  reading paths; withdrawal clears the pointer before testing the flag, all
  SeqCst. Thus either the handler sees withdrawal or reclamation is skipped.
  The reftable warning path is exit-only. Fetch's pack names and nodes are
  leaked. Process cleanup and parallel PID arrays also use leaked storage
  and atomic fields. `cleanup_children(true)` never invokes the exit
  callback or trace macro. Lifetime alone does not guarantee a coherent
  snapshot across generations, ownership changes or descriptor reuse.
* Terminal settings are static, initialized before publication by `save_term`;
  assume no other writer or overlapping save while restoring. Messages live
  in static OnceLocks; `get` does not initialize. Job-control masks, actions
  and termios temporaries are on the stack. `write_in_full` assumes a write
  count never exceeds its buffer. `OnceLock`, errno access and compiler
  panic edges are not formally certified for asynchronous reentry.
* **Findings:** clone and worktree read permanent OnceLock paths but copy
  paths and directory entries, allocate, use directory streams and can
  reenter mutable TLS caches. Darwin precomposition can use iconv and die.
  Clone can issue a formatted warning. Trace2's SIGPIPE path and pager's
  successful wait with tracing enabled can format and allocate, borrow TLS
  recursively (panic), convert time and enter diagnostic code. Target
  initialization normally precedes installation; even initialized SID reads
  clone a Vec. SIGPIPE sets `tr2_dst::IN_SIGNAL` to bypass the write mutex;
  the pager path need not do so. Write-error handling can initialize debug
  settings, lock, and call `strerror`. `wait_or_whine(true)` itself skips
  error reporting and child-list clearing. Borrow checks, OnceLock, mutexes and
  panics are those of this implementation: an interrupted borrow of the same
  cell ends the process before the cleanup is through.

## Fork child

`spawn` prepares strings, pointer arrays, the directory and masks in the
parent. `prepare_cmd` requires a nonempty command; the shell slot and
command precede the null terminator in `c_array`. Thus both exec indexes
exist; pipe and notify indexes are fixed array accesses. `child_die` copies
two four-byte integers into an eight-byte stack buffer and calls `xwrite`
then `_exit`; no formatting, unwinding or normal return is intended. No
source allocation or lock was found on the child branch. The compiler still
emits bounds/precondition panic dependencies, and generic `io::Error` drop
and OS-function machinery via `last_os_error`. The expected raw OS error
is not a boxed custom error. Reachability of these fallback edges and the
runtime implementations on both targets remain open; absence of a direct
allocator symbol is not a proof of no allocation.
