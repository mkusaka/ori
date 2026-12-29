# Command inventory

From Git 2.98.0 `git.c` (149 builtins) and `Makefile` (shell, Perl and
Python commands, instaweb, standalone programs and remote-curl aliases).
Sourced libraries and the separate GUI project are not commands in this list.

Run `python3 check_commands.py` here. `done` and `partly` must have exactly
one dispatch entry. `refused` and `out of scope` have none. Registration
alone is not evidence of compatibility. Owners replace pending notes with
specific refused options as they check each command.

| Command | Status | Refusals or notes |
|---|---|---|
| `add` | partly | Literal and wildcard paths, intent, chmod, refresh, renormalization, embedded repositories, basic interactive selection, patch and single-file edit. Attribute pathspecs, split-index writes and sparse expansion refused. |
| `am` | partly | mbox series, rebase-apply state, continue, skip, abort. No three-way, applypatch hooks, Maildir or custom am config. |
| `annotate` | refused |  |
| `apply` | partly | Regular text and binary, sequential edits, index/cached, reverse, check, reject, stats, whitespace rules, three-way edits. No symlink patches, submodules, filters, or overlapping three-way edits. |
| `archimport` | out of scope |  |
| `archive` | partly | Tar, tgz, ZIP, prefix, literal paths, export-ignore and basic export-subst; local upload-archive remote. Local deflate bytes may differ; no remote SSH or conversion filters. |
| `backfill` | refused |  |
| `bisect` | refused |  |
| `blame` | partly | Ranges, renames, moves and copies, reverse, ignored revisions, porcelain and incremental; no textconv, ignored-line markers or external filters |
| `branch` | partly | Lists, tracking (`--set-upstream-to`), worktree checks, description, create, delete, rename and copy. Handles same-name and nested (`m` to `m/m`) renames and rejects symbolic source branches as Git does. Missing: `--delete-merged` and `--dry-run`. Does not match Git’s errors for obsolete `--set-upstream` or conflicting `--list -d`. |
| `bugreport` | refused |  |
| `bundle` | partly | v2/v3 headers, simple ranges and refs, list-heads, verify and unbundle. No filtered bundles or transport integration. |
| `cat-file` | partly | Object reads, batch and batch-command; no remote-object-info or textconv. |
| `check-attr` | partly | Explicit names and `--all` in declaration order, `--cached`, tree sources, stdin, object modes; limited revision syntax and diagnostics. |
| `check-ignore` | partly | Worktree and global rules, tracked pathspecs, verbose/nonmatching, quiet, stdin and NUL; limited pathspec magic. |
| `check-mailmap` | partly | Contacts and stdin, worktree .mailmap; no extra file or blob. |
| `check-ref-format` | partly | Normalization, one-level names, refspec patterns and branch names; previous-checkout shorthand requires a repository. |
| `checkout` | partly | Branches, detach, orphan, merge and path checkout. No sparse or recursive checkout. |
| `checkout--worker` | refused |  |
| `checkout-index` | partly | Paths, all files, force, refresh and numbered stages. No prefix, temporary output or stdin. |
| `cherry` | partly | Patch equivalence, explicit revisions, limit, verbose and abbreviation. No message re-encoding. |
| `cherry-pick` | partly | Single commits, ranges, private replay, changing attributes and recovery; no unborn HEAD or signing |
| `clean` | partly | Untracked files, dry run, force, empty directories, ignore modes and indexed skip-worktree ignore files. Interactive, exclusions, hardlinks and nested repository removal not supported. |
| `clone` | partly | Local and SSH, bare, mirror, branch, depth and shallow sources, blob:none, separate git directory, GIT_WORK_TREE and recursive checkout. No reference or alternate object stores. |
| `column` | partly | Pending owner review |
| `commit` | partly | Staged, all, literal paths, include, amend, editor, template, reuse, fixup, squash, simple trailers, signing and previews. Interactive and patch selection for ordinary files. Complex trailer settings, alternate cleanup modes and sequencer states refused. |
| `commit-graph` | partly | Write and verify whole and split graphs, corrected dates, changed paths and header diagnostics. No --expire-time, --max-new-filters or shared writes. |
| `commit-tree` | partly | Signing limited to configured signature backends; no abbreviated long flags |
| `config` | partly | Legacy and subcommand queries, typed values, scope/origin and locked edits including sections. Refuses color and expiry-date types before output. No `--file -` or non-regular file edits. |
| `count-objects` | partly | Verbose, human-readable, alternates and garbage. No abbreviated options. |
| `credential` | refused |  |
| `credential-cache` | refused |  |
| `credential-cache--daemon` | refused |  |
| `credential-store` | refused |  |
| `cvsexportcommit` | out of scope |  |
| `cvsimport` | out of scope |  |
| `cvsserver` | out of scope |  |
| `daemon` | out of scope |  |
| `describe` | partly | Tags, refs, distance and abbreviation; no `--dirty` or `--contains`. |
| `diagnose` | refused |  |
| `diff` | partly | Worktree, index, trees and blobs; raw, names, stats, patches, context, whitespace, renames/copies, binary, conflicts and exit status. Refuses external diff and textconv drivers, no-index and pickaxe. |
| `diff-files` | partly | Tracked worktree changes, stat-only changes, gitlinks and combined conflict patches. No explicit stage selection. |
| `diff-index` | partly | Tree against worktree or cached index, including unmerged entries. Same output options and driver limits as diff. |
| `diff-pairs` | refused |  |
| `diff-tree` | partly | Single commit, root, tree pairs and ranges, recursive or top-level; formatted -s. No batch stdin or pickaxe. |
| `difftool` | refused |  |
| `difftool--helper` | refused |  |
| `fast-export` | refused |  |
| `fast-import` | refused |  |
| `fetch` | partly | Local and SSH, --all, configured upload-pack, refspecs, negotiation, depth, --update-shallow, tags, prune, atomic, blob:none. No bundles, remote helpers, commit graph writes or recursive submodules. |
| `fetch-pack` | partly | Named tips, --all, --stdin, depth, keep and lock. No stateless RPC. |
| `filter-branch` | refused |  |
| `fmt-merge-msg` | refused |  |
| `for-each-ref` | partly | Paged listing, sort, count, points-at, merged/contains, peeling, tracking, object and identity atoms and conditionals. No shell-language quoting modes. |
| `for-each-repo` | partly | Only registered commands; no aliases, leading global options in child, non-UTF-8 keys or installation-prefix expansion |
| `format-patch` | partly | Numbered text series, stdout or files, stats and signatures. No binary, MIME or folded headers. |
| `format-rev` | refused |  |
| `fsck` | partly | Full, strict, connectivity, unreachable, lost-found and tree/identity diagnostics. No --name-objects or partial clones. |
| `fsck-objects` | partly | Same as `fsck` |
| `fsmonitor--daemon` | refused | No daemon-management subcommand. Reads an existing Git daemon socket or hooks v1/v2. `fori.watch=true` starts the separate `fori-watch` when Git FSMonitor is not configured. |
| `gc` | partly | Auto, prune, aggressive, cruft, detach and locks. No filtered repacks, rerere cache cleanup, stale worktree cleanup or special pack tuning. |
| `get-tar-commit-id` | partly | Extract commit ID from the initial global PAX comment of a Git tar stream. |
| `grep` | partly | Worktree, index, trees and no-index; fixed, restricted POSIX and optional static PCRE2. Refuses submodules, custom function drivers and ambiguous regex semantics |
| `hash-object` | partly | Files, stdin, stdin-paths and writes; no clean conversion for virtual paths. |
| `help` | partly | Command overview, builtin usage, guides, interfaces and configured HTML browser. Manuals, default browser and full config catalog refused. |
| `history` | refused |  |
| `hook` | partly | Serial run and list; no parallel execution, custom event names restricted to ASCII letters, digits and hyphen |
| `http-backend` | out of scope |  |
| `http-fetch` | out of scope |  |
| `http-push` | out of scope |  |
| `imap-send` | out of scope |  |
| `index-pack` | partly | File and streaming stdin, fix-thin, strict and reverse index; not all options. |
| `init` | partly | Templates, bare, shared, hash and ref formats, reinitialization, separate git directories. No non-files object storage. |
| `init-db` | partly | Same as `init` |
| `instaweb` | refused |  |
| `interpret-trailers` | partly | Parse, add, position, replace, aliases and unfolding; no in-place edits or command trailers. |
| `last-modified` | refused |  |
| `log` | partly | Streaming walks, named/custom formats, dates, decorations, patches, stats, follow, notes, mailmap, encoding and formatted reflog walks. No graph drawing, pickaxe or signature verification. |
| `ls-files` | partly | Staged, cached, unmerged, deleted, modified, untracked, sparse, exclude-standard, attributes, tags, NUL, formats and error-unmatch. No recursive submodules. |
| `ls-remote` | partly | Local and SSH, patterns, symrefs, refname and version ordering. No object sort keys or configured version suffixes. |
| `ls-tree` | partly | Absolute paths, pathspec magic beyond top or literal, abbreviated long flags; depth limit 128 |
| `mailinfo` | partly | Single-part text, Q/B and transfer decoding, scissors and in-body headers. No multipart, flowed or charset conversion. |
| `mailsplit` | partly | mbox, Maildir, bare messages, mboxrd, CR and numbering. Partial diagnostics. |
| `maintenance` | partly | Run, auto, detach, register and unregister. No scheduler, prefetch, incremental-repack or combined GC and loose-object tasks. |
| `merge` | partly | Two heads, ort and ours, autostash, ignored files and strategy backups; no octopus, squash with autostash or signed tags |
| `merge-base` | partly | Two or many commits, all bases, ancestor test, octopus and fork-point. No independent mode. |
| `merge-file` | partly | Paths and object IDs, ordered input errors and conflict counts; marker size limited to 65535 |
| `merge-index` | partly | External merge programs, -a/-o/-q and single-path git-merge-one-file. No other Git helpers or sparse index. |
| `merge-octopus` | refused |  |
| `merge-one-file` | partly | Clean text merge of three matching index stages, regular files only. No conversion, sparse checkout, additions, deletions, mode changes, binaries or conflicts. |
| `merge-ours` | partly | Same index limits as diff-index --cached --quiet HEAD |
| `merge-recursive` | refused |  |
| `merge-recursive-ours` | refused |  |
| `merge-recursive-theirs` | refused |  |
| `merge-resolve` | refused |  |
| `merge-subtree` | refused |  |
| `merge-tree` | partly | Write-tree, stdin, explicit base and directory renames; no trivial-merge or custom drivers |
| `mergetool` | refused |  |
| `mktag` | partly | --strict and --no-strict; unknown fsck messages and abbreviated flags refused |
| `mktree` | partly | Line and NUL input, batch and missing objects; diagnostics differ. |
| `multi-pack-index` | partly | Write (including --stdin-packs and bitmap replacement), verify, expire and repack. No incremental chains or shared writes. |
| `mv` | partly | Single tracked file or symlink, directory destinations, dry run, force and verbose. Multiple sources, directory moves, sparse entries and case-only moves refused. |
| `name-rev` | partly | Explicit revisions and ref filters; no `--all` or `--stdin`. |
| `notes` | partly | Flat notes trees: list, show, get-ref, add, append, edit, copy and remove. No merge, prune, fanout or symbolic notes refs. |
| `p4` | out of scope |  |
| `pack-objects` | partly | Object lists, revisions, thin packs, nested --include-tag, progress, compressed run reuse. No bitmap or pack-size splitting options. |
| `pack-redundant` | refused |  |
| `pack-refs` | partly | All, auto, pruning, include/exclude patterns and negations. Reftable compacts the current stack. |
| `patch-id` | partly | Streaming stable, unstable and verbatim including binary patches; malformed input parity incomplete. |
| `pickaxe` | partly | Same as `blame` |
| `prune` | partly | Expiry, tips, dry-run and verbose. No shallow or partial clones, sequencer state or recent-object hooks. |
| `prune-packed` | partly | Dry-run and removal against verified local pack and loose-object packs. Noncanonical pack names retained. |
| `pull` | partly | Fetch and single-head merge or linear rebase, ff-only, autostash, unborn branch (including explicit destination). No interactive pull, rebase-merges or populated submodules. |
| `push` | partly | Local and SSH, leases, atomic, tags, delete, porcelain, pre-push, remote hook diagnostics and tracking. No multiple URLs, negotiation, partial or shallow push. |
| `quiltimport` | refused |  |
| `range-diff` | refused |  |
| `read-tree` | partly | Single tree, empty, index merges and two-tree worktree updates. No three-tree worktree update or sparse checkout. |
| `rebase` | partly | Linear replay, interactive pick/edit/drop/break/exec/fixup/reword/squash, autosquash, update-refs, autostash, single fork/join with label/reset/merge -C and recovery; no nested merges or apply backend start |
| `receive-pack` | out of scope |  |
| `reflog` | partly | Show, list, exists, delete and expire including reachability, rewrite and updateref. No drop, stale-fix, arbitrary date expressions or full log options. |
| `refs` | partly | List, optimize, verify and migrate. No custom fsck severity or migration with linked worktrees, shared modes or transaction hooks. |
| `remote` | partly | List, get-url, set-url, add (including -f), remove, rename. No edits across shared or custom tracking mappings. |
| `remote-ext` | refused |  |
| `remote-fd` | refused |  |
| `remote-ftp` | out of scope |  |
| `remote-ftps` | out of scope |  |
| `remote-http` | refused |  |
| `remote-https` | refused |  |
| `repack` | partly | Incremental, all, loosen, geometric, cruft, MIDX and bitmaps. No shallow repositories, special pack layouts or size limits. |
| `replace` | refused |  |
| `replay` | refused |  |
| `repo` | refused |  |
| `request-pull` | refused |  |
| `rerere` | partly | Record on commit, reuse, autoupdate, status, remaining, forget, clear and gc; no diff or attribute pathspecs |
| `reset` | partly | Soft, mixed, hard, keep, merge and path resets. No patch, sparse or recursive submodule reset. |
| `restore` | partly | Worktree, staged, source, ours and theirs. No patch, sparse checkout or attribute pathspecs. |
| `rev-list` | partly | Orders, ranges, limits, counts, sides, path simplification, glob paths, objects, stdin and full quiet connectivity. No incremental connectivity or object filters. |
| `rev-parse` | partly | Layout, standalone environment and gitdir queries, shell quoting, verification, abbreviation, symbolic refs, index and tree paths, ancestry, ranges, upstream, push and message searches. Numeric, timestamp and simple relative reflog selectors; incomplete approxidate and option coverage. |
| `revert` | partly | Single commits, ranges and recovery; no signing |
| `rm` | partly | Literal paths, recursive, cached, dry run and force. Sparse entries, submodules and unresolved entries refused. |
| `send-email` | out of scope |  |
| `send-pack` | partly | Local and SSH, --stdin, --helper-status, atomic, thin packs. No stateless RPC. |
| `sh-i18n--envsubst` | refused |  |
| `shell` | out of scope |  |
| `shortlog` | partly | Author/committer, summary, format and stdin; no wrap or trailer grouping. |
| `show` | partly | Single commit, blob, tree, nested tags, notes, log formats and two-parent combined patches. No multiple-object list or octopus combined patch. |
| `show-branch` | refused |  |
| `show-index` | partly | v1 and v2; no abbreviated --object-format |
| `show-ref` | partly | Selection, peeling, verification, exists, abbreviation and exclude-existing. No combined short flags. |
| `sparse-checkout` | partly | Full-index init, set, add, disable, list, check-rules and plain reapply. No clean, --sparse-index, reapply options, conflict/gitlink/intent/assume-valid edits, linked worktree migration or sparse index writes |
| `stage` | partly | Same as `add` |
| `stash` | partly | Push, staged, untracked, all, keep-index, paths, list, show, apply, pop, drop, clear, branch, create and store. No patch or temporary-index hooks. |
| `status` | partly | Long, short, porcelain v1/v2, rename detection, tracking, stash, gitlinks, traditional ignored files and columns. Verbose patches and non-attribute pathspecs. Long in-progress states refused. |
| `stripspace` | partly | Strip, strip-comments and comment-lines; option parser limited to full spellings and short options. |
| `submodule` | partly | Recursive foreach and status (default layout, depth 32; no describe --contains), top-level set-branch, set-url, init and unpopulated sync. No populated or recursive sync, active pathspec, sparse directory or unmerged entries, or other operations. |
| `submodule--helper` | partly | As submodule init/status, sync, foreach, set-branch and set-url, plus default gitdir and direct populated get-default-remote lookup; no nested remote lookup, URL rewriting or other operations |
| `svn` | out of scope |  |
| `switch` | partly | Branches, creation, detach, orphan, tracking, discard and merge. No sparse or recursive checkout. |
| `symbolic-ref` | partly | Read, shorten, set and delete symbolic refs. No combined short options. |
| `tag` | partly | Create, delete, list, sign and verify with configured OpenPGP, SSH or X.509 programs. No custom trust threshold, signed-tag editor reuse or column layout. |
| `unpack-file` | partly | Single blob; command help pending |
| `unpack-objects` | partly | Verification including strict .gitmodules, dry-run and loose install; no recovery mode. |
| `update-index` | partly | Index-info, cacheinfo, stdin, refresh, force-remove, flags, index version, resolve-undo and cache toggles. Split-index writes, sparse expansion and mixed operations limited. |
| `update-ref` | partly | Update, delete, compare-and-swap, quoted and NUL stdin, explicit start/prepare/commit/abort with streaming replies. No batch updates. |
| `update-server-info` | partly | No sharedRepository permission adjustment; ordering of newly discovered packs may differ |
| `upload-archive` | out of scope |  |
| `upload-archive--writer` | out of scope |  |
| `upload-pack` | out of scope |  |
| `url-parse` | refused |  |
| `var` | partly | Author and committer identities, editor, pager, paths and listing; installation-specific defaults may differ. |
| `verify-commit` | partly | --raw, gpg.minTrustLevel |
| `verify-pack` | partly | Pack, index and reverse index checks, verbose, stats and explicit hash format. No abbreviated long options. |
| `verify-tag` | partly | --raw, --format, gpg.minTrustLevel |
| `version` | partly | Refuses --build-options: the watcher client is not Git's fsmonitor--daemon management backend; command help pending |
| `web--browse` | refused |  |
| `whatchanged` | partly | Requires --i-still-use-this as upstream. Same limits as log; alias override refused |
| `worktree` | partly | Add (configured or explicit relative paths), list, lock, unlock, remove, prune, move and repair. No relative-link move or repair, or sparse checkout. |
| `write-tree` | partly | Cache tree and prefix. No missing-ok or ignore-cache-tree. |
