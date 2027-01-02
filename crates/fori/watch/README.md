# Worktree monitoring

Without a trusted provider, fori checks the worktree locally. A provider
reports events, not whether a file is clean. The client still compares HEAD
and the index.

- `core.fsmonitor=true` uses an existing Git FSMonitor daemon. Start it with
  upstream Git. If the socket is unavailable, fori scans the worktree; it
  does not start Git or implement `fsmonitor--daemon` management commands.
- A hook configured in `core.fsmonitor` uses Git's hook protocol. Set
  `core.fsmonitorHookVersion` to 1 or 2 to select it explicitly. Otherwise
  fori tries version 2 first and can negotiate version 1. Both Git providers
  share the index's FSMN extension with upstream Git.

## Private provider

`fori.watch=true` starts the separate watcher when Git FSMonitor is not
configured. It is off by default. Install the watcher beside the client.

Programs such as databases and linkers can keep a file mapped for writing.
They can change it without a notification until they close the mapping.
Do not enable this option for repositories that track such files. Git's
monitor has the same limit.

The per-user socket, lock and evidence live in a uid-owned mode-0700
directory under `/tmp`. Both peers check credentials. A temporary cookie in
the subscribed Git directory must be seen in the stream before advancing.
The Git directory and worktree must be on the same device. The daemon exits
after five minutes without accepting a connection. Readers do not consume
each other's events. The journal retains at most 256 KiB per subscription
for up to 256 subscriptions.

macOS uses one FSEvents stream on APFS and watches for `fseventsd` exit.
Linux uses inotify on recognized local mounts. Directory creation and moves
invalidate topology rather than guessing what happened before subscription.
Unsupported mounts, event loss, overflow, watch exhaustion, root replacement,
service restarts and missed deadlines cannot produce a reusable suffix.

The witness holds a cursor, a sealed index fingerprint, component
fingerprints, and unresolved paths. Equal index images need no table read;
changed components are checked alongside reported and previously dirty
paths. Ambiguity falls back to a full scan.
