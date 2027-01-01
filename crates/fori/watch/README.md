# Worktree monitoring

Monitoring is optional. Without it, fori checks the worktree locally. With it,
`status`, worktree `diff`, `add -u`, `add -A` and `commit -a` ask once for
changes since a saved cursor. A monitor reports events, not whether a file is
clean. The client still compares HEAD and the index.

## Choose a provider

- `core.fsmonitor=true` uses an existing Git FSMonitor daemon. Start it with
  upstream Git. If the socket is unavailable, fori scans the worktree; it
  does not start Git or implement `fsmonitor--daemon` management commands.
- A hook configured in `core.fsmonitor` uses Git's hook protocol. Set
  `core.fsmonitorHookVersion` to 1 or 2 to select it explicitly. Otherwise
  fori tries version 2 first and can negotiate version 1. Both Git providers
  share the index's FSMN extension with upstream Git.
- With no Git provider enabled, `fori.watch=true` opts into the separate
  `fori-watch` program. Install it beside `fori`. The first client starts it;
  it exits after five idle minutes. No private cursor is written to the index.

To try the private provider without changing repository configuration, run
this command twice in an ordinary clean worktree without a Git provider:

```sh
FORI_TRACE_WATCH=1 fori -c fori.watch=true status --porcelain=v2
```

The diagnostic goes to stderr. `empty reuse=true` means an empty interval
and previous evidence let the client skip worktree probes. The diagnostic
`watch private partial` means the command limits tracked probes and untracked
listings. `reuse=false` can still take the partial path. For a reference scan,
disable both providers and the untracked cache:

```sh
fori -c fori.watch=false -c core.fsmonitor=false -c core.untrackedCache=false status --porcelain=v2
```

## Private provider limits

The per-user socket, lock and client evidence live in a uid-owned mode-0700
directory under `/tmp`. Both peers check credentials. A temporary cookie in
the worktree's Git directory must be seen in the event stream before a
cursor can advance. This requires the Git directory and worktree to be on
the same device. The journal retains up to 256 KiB per subscription for up
to 256 subscriptions. Readers do not consume each other's events.

macOS uses one FSEvents stream on APFS and watches for `fseventsd` exit.
Linux uses inotify on recognized local mounts; directory topology changes
require a fresh subscription. Unsupported mounts, lost coverage, overflow,
root replacement, service restarts and missed deadlines cause a full scan.
The private provider saves a cursor, an index image, and the top-level paths
that were not established as clean. Status and ordinary whole-tree staging
check those paths, reported changes, and paths added, removed or changed in
the index. This also handles a new index written by another client. Tracked
probes use component prefixes; untracked listings cover entire affected
top-level paths so directory collapsing and file/directory replacements
are handled the same way as in a full scan.

A rule or policy change, a non-ASCII event name, a broad interval, or any
missing evidence falls back to a full scan. Racy entries are rechecked;
conflicts, sparse checkouts and known hard-linked tracked files are not
eligible for reuse. The macOS event service still has to deliver all changes
before the cookie. Keep monitoring opt-in.
