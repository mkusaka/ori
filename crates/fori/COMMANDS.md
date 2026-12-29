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
| `add` | partly | Literal and wildcard paths, intent, chmod, refresh, renormalization, embedded repositories, basic interactive selection, patch and single-file edit. Respects sparse-checkout rules; --sparse for materialized paths. Attribute pathspecs, split-index writes and sparse expansion refused. |
| `am` | partly | mbox series, rebase-apply state, continue, skip, abort. No three-way, applypatch hooks, Maildir or custom am config. |
| `annotate` | partly | Same options and limitations as blame, with -c rendering and historical file revision order. |
| `apply` | partly | Regular text and binary, sequential edits, index/cached, reverse, check, reject, stats, whitespace rules, three-way edits. No symlink patches, submodules, filters, or overlapping three-way edits. |
| `archimport` | out of scope |  |
| `archive` | partly | Tar, tgz, ZIP, prefix, literal paths, absolute --mtime dates, export-ignore and basic export-subst; local upload-archive remote. No remote SSH or conversion filters. Deflate differs by zlib implementation: compare gzip headers and tar bytes, ZIP headers, order, metadata and unpacked content except compressed sizes and dependent offsets. Tar and level 0 compared byte for byte. |
| `backfill` | partly | One promisor, up to 50000 missing blobs, revision ranges, pathspecs, sparse, edges and first-parent. No --stdin, --min-batch-size, missing trees, attribute pathspecs or complex filters; bounded walk. |
| `bisect` | refused |  |
| `blame` | partly | Ranges, renames, moves and copies, reverse, ignored revisions, porcelain and incremental; no textconv, ignored-line markers or external filters |
| `branch` | partly | Lists, tracking (`--set-upstream-to`), worktree checks, description, create, delete, rename and copy. Handles same-name and nested (`m` to `m/m`) renames and rejects symbolic source branches as Git does. Missing: `--delete-merged` and `--dry-run`. Does not match Git’s errors for obsolete `--set-upstream` or conflicting `--list -d`. |
| `bugreport` | refused |  |
| `bundle` | partly | v2/v3 headers, simple ranges and refs, list-heads, verify and unbundle. Local clone and fetch, including incremental fetch. No filtered bundles. Deflate and dependent pack checksums can differ by zlib implementation. Compare header bytes and unpacked objects, check upstream verify and fresh fetch; packed fixture compared byte for byte. |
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
| `clone` | partly | Local, full bundles and SSH, bare, mirror, branch, depth and shallow sources, blob:none, separate git directory, GIT_WORK_TREE and recursive checkout. No reference or alternate object stores. |
| `column` | partly | Plain, row, column, dense, raw modes, command configuration, padding and borders. Does not measure wide or combining characters accurately. |
| `commit` | partly | Staged, all, literal paths, include, amend, editor, template, reuse, fixup (including amend/reword), squash, trailer policies and signing. Verbose editor diffs and cleanup modes, dry-run tree preparation, interactive and patch selection for ordinary files. Partial dry runs, external trailer commands and sequencer states refused. |
| `commit-graph` | partly | Write and verify whole and split graphs, corrected dates, changed paths, layer expiry and header diagnostics. Limited expiry date syntax; no --max-new-filters or shared writes. |
| `commit-tree` | partly | Signing limited to configured signature backends; no abbreviated long flags |
| `config` | partly | Legacy and subcommand queries, typed lists (including color and optional paths), scope/origin, editor and locked edits including sections. Refuses `--expiry-date`/`--type=expiry-date` before output (no approximate-date conversion), `--file -`, `--blob`, URL matching and non-regular file edits. |
| `count-objects` | partly | Verbose, human-readable, alternates and garbage. No abbreviated options. |
| `credential` | partly | Fill, approve, reject, capability, configured helpers, askpass. No terminal prompting or wildcard URL scopes; limited URL normalization, 1 MiB records. Invalid URL diagnostics redact input. |
| `credential-cache` | partly | Get, store, erase, exit, capability, --timeout and --socket. Requires same-user socket, absolute path, 1 MiB records; limited long socket names. |
| `credential-cache--daemon` | partly | Private Unix socket, expiration, capabilities, --debug. No stale socket takeover, SIGHUP policy or signal cleanup. |
| `credential-store` | partly | Get, store and erase; --file, HOME and XDG lookup and lock timeout. Rejects NUL and input records or stored lines over 1 MiB. |
| `cvsexportcommit` | out of scope |  |
| `cvsimport` | out of scope |  |
| `cvsserver` | out of scope |  |
| `daemon` | out of scope |  |
| `describe` | partly | Tags, refs, distance and abbreviation; no `--dirty` or `--contains`. |
| `diagnose` | refused |  |
| `diff` | partly | Worktree, index, trees and blobs; raw, names, stats, patches, context, whitespace, renames/copies, binary, conflicts and exit status. Refreshes clean stat changes. Dirty gitlinks, --ignore-submodules and short/log submodule patches. No external diff or textconv drivers, no-index or pickaxe. |
| `diff-files` | partly | Tracked worktree changes, stat-only changes, gitlinks and combined conflict patches. No explicit stage selection. |
| `diff-index` | partly | Tree against worktree or cached index, including unmerged entries. Same output options and driver limits as diff. |
| `diff-pairs` | refused |  |
| `diff-tree` | partly | Single commit, root, tree pairs and ranges, recursive or top-level; formatted -s. No batch stdin or pickaxe. |
| `difftool` | refused |  |
| `difftool--helper` | refused |  |
| `fast-export` | refused |  |
| `fast-import` | partly | Private incremental pack, marks, blobs, commits, merges, resets, tags, flat notes, tree edits, cat-blob/ls/get-mark, checkpoints, done and force. No unsafe stream filenames, signed commits, automatic note fanout, RFC2822 dates, pack splitting, or alternate mark rewrites. Limits: 1 MiB command, 64 MiB message, 128 path components. Stream syntax errors stop at the last checkpoint. |
| `fetch` | partly | Local, full/incremental bundles and SSH, --all, configured upload-pack, refspecs, negotiation, depth, --update-shallow, tags, prune, atomic, blob:none. No bundle URI lists, remote helpers, commit graph writes or recursive submodules. |
| `fetch-pack` | partly | Named tips, --all, --stdin, depth, keep and lock. No stateless RPC. |
| `filter-branch` | refused |  |
| `fmt-merge-msg` | partly | Head reduction, grouped titles, annotated tags, destination patterns and shortlog credits. No branch descriptions, signature trust threshold, or more than 128 candidates. |
| `for-each-ref` | partly | Paged listing, sort, count, points-at, merged/contains, peeling, tracking, object and identity atoms and conditionals. No shell-language quoting modes. |
| `for-each-repo` | partly | Only registered commands; no aliases, leading global options in child, non-UTF-8 keys or installation-prefix expansion |
| `format-patch` | partly | Numbered text series, stdout or files, stats and signatures. No binary, MIME or folded headers. |
| `format-rev` | partly | Text and revs, NUL input/output, reference, oneline and basic pretty fields. No notes, colors, decorations, layout, signatures or other named formats. |
| `fsck` | partly | Full, strict, connectivity, unreachable, lost-found and loose, ref, tree and identity diagnostics. No --name-objects or partial clones. |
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
| `index-pack` | partly | File and streaming stdin, fix-thin, strict and reverse index; not all options. Explicit `--keep` is persistent. Temporary transport guards only mark newly received packs, never existing ones. |
| `init` | partly | Templates, bare, shared, hash and ref formats, reinitialization, separate git directories. No non-files object storage. |
| `init-db` | partly | Same as `init` |
| `instaweb` | refused |  |
| `interpret-trailers` | partly | Parse, add, position, replace, aliases and unfolding; no in-place edits or command trailers. |
| `last-modified` | partly | One tip, exclusions, literal paths, recursive/tree/depth and count limits, NUL output. No pathspec magic, wildcards, trees 128 levels deep, or other revision options. |
| `log` | partly | Streaming walks, named/custom formats, dates, decorations, patches, stats, follow, notes, mailmap, encoding and formatted reflog walks. No graph drawing, pickaxe or signature verification. |
| `ls-files` | partly | Staged, cached, unmerged, deleted, modified, untracked, sparse, exclude-standard, -X/--exclude-from, attributes, tags, NUL, formats and error-unmatch. No recursive submodules or negated exclude files combined with standard excludes. |
| `ls-remote` | partly | Local, bundles and SSH, patterns, symrefs, refname and version ordering. No object sort keys or configured version suffixes. |
| `ls-tree` | partly | Absolute paths, pathspec magic beyond top or literal, abbreviated long flags; depth limit 128 |
| `mailinfo` | partly | Single-part text, Q/B and transfer decoding, scissors and in-body headers. No multipart, flowed or charset conversion. |
| `mailsplit` | partly | mbox, Maildir, bare messages, mboxrd, CR and numbering. Partial diagnostics. |
| `maintenance` | partly | Run, auto, detach, is-needed, register and unregister. Incremental-repack on local non-partial repositories. No scheduler or prefetch; GC, incremental-repack and loose-object tasks must run individually. |
| `merge` | partly | Two heads, ort and ours, unrelated histories, autostash including squash, ignored files, strategy backups and conflict cache trees; no octopus or signed tags |
| `merge-base` | partly | Two or many commits, all bases, ancestor test, octopus and fork-point. No independent mode. |
| `merge-file` | partly | Paths and object IDs, ordered input errors, missing/non-blob diagnostics, conflict counts; marker size limited to 65535 |
| `merge-index` | partly | External merge programs, -a/-o/-q and single-path git-merge-one-file. No other Git helpers or sparse index. |
| `merge-octopus` | refused |  |
| `merge-one-file` | partly | Direct one-, two- and three-sided merges including cacheinfo additions, deletions and textual conflicts. No sparse checkout, conversions, binary content merges or nonregular worktree edits. |
| `merge-ours` | partly | Same index limits as diff-index --cached --quiet HEAD |
| `merge-recursive` | partly | Two commit heads, explicit or computed bases; --ours/--theirs, --no-renames, --subtree. No tree arguments, other strategy options, trace verbosity above 3 or sparse indexes. |
| `merge-recursive-ours` | partly | Same as merge-recursive. |
| `merge-recursive-theirs` | partly | Same as merge-recursive. |
| `merge-resolve` | refused |  |
| `merge-subtree` | partly | As merge-recursive with implicit subtree shift. |
| `merge-tree` | partly | Write-tree, stdin, explicit base and directory renames; no trivial-merge or custom drivers |
| `mergetool` | refused |  |
| `mktag` | partly | --strict and --no-strict; unknown fsck messages and abbreviated flags refused |
| `mktree` | partly | Line and NUL input, batch and missing objects; diagnostics differ. |
| `multi-pack-index` | partly | Write (including --stdin-packs and bitmap replacement), verify, expire and repack with --batch-size. No incremental chains or shared writes. |
| `mv` | partly | Single tracked file or symlink, directory destinations, dry run, force and verbose. Multiple sources, directory moves, sparse entries and case-only moves refused. |
| `name-rev` | partly | Explicit revisions and ref filters; no `--all` or `--stdin`. |
| `notes` | partly | Flat notes trees: list, show (including treeish), get-ref, add, append, edit, copy (including `--stdin`), remove and prune. Refuses merge, `copy --for-rewrite`, fanout, symbolic notes refs and pruning partial clones. |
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
| `range-diff` | partly | Two ranges, symmetric range or base and two tips, paired text patches, context, creation factor, side selection and summary. No merges, binary diffs, pathspecs, color or large unmatched sets. |
| `read-tree` | partly | Single tree, empty, index merges and two-tree worktree updates. No three-tree worktree update or sparse checkout. |
| `rebase` | partly | Linear replay with patch equivalence and empty policies, interactive pick/edit/drop/break/exec/fixup (-c/-C)/reword/squash, exec reload of HEAD and todo, autosquash, update-refs, autostash, single fork/join with label/reset/merge (-c/-C), linear tail and conflict recovery on either branch; no nested merges or apply backend start |
| `receive-pack` | out of scope |  |
| `reflog` | partly | Show, list, exists, delete and expire including reachability, rewrite and updateref. No drop, stale-fix, arbitrary date expressions or full log options. |
| `refs` | partly | List, optimize, verify and migrate. Repository discovery refuses alternate backend URIs in `extensions.refStorage`, `GIT_REF_STORAGE_FORMAT` or `GIT_REFERENCE_BACKEND` and conflicting environment overrides before accessing refs. No custom fsck severity or migration with linked worktrees, shared modes or transaction hooks. |
| `remote` | partly | List, get-url, set-url, add (including -f), remove, rename. No edits across shared or custom tracking mappings. |
| `remote-ext` | refused |  |
| `remote-fd` | refused |  |
| `remote-ftp` | out of scope |  |
| `remote-ftps` | out of scope |  |
| `remote-http` | refused |  |
| `remote-https` | refused |  |
| `repack` | partly | Incremental, all, loosen, geometric, cruft, MIDX and pack bitmap replacement. No shallow repositories, promisor repacks or size limits. |
| `replace` | partly | List (pattern, short/medium/long), set, force, single delete and graft. No edit, graft with mergetag, convert-graft-file, symbolic writes or custom base outside refs/ directories. |
| `replay` | refused |  |
| `repo` | partly | info: --keys, --all, selected keys, lines and nul. No structure. |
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
| `sparse-checkout` | partly | Init, set, add, disable, list, check-rules, reapply; cone sparse-index conversion on stored trees. No clean, non-cone sparse index, conflict/gitlink/intent/assume-valid edits or linked worktree migration. Sparse conversion refuses split/monitor/untracked/undo extensions, empty subtrees, depth >=100 and expansions over 256 MiB of logical path budget. |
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
| `url-parse` | partly | Component extraction and validation of ASCII URLs, including scp forms. Percent escapes, non-ASCII and characters requiring escaping unsupported. |
| `var` | partly | Author and committer identities, editor, pager, paths and listing; installation-specific defaults may differ. |
| `verify-commit` | partly | --raw, gpg.minTrustLevel |
| `verify-pack` | partly | Pack, index and reverse index checks, verbose, stats and explicit hash format. No abbreviated long options. |
| `verify-tag` | partly | --raw, --format, gpg.minTrustLevel |
| `version` | partly | Refuses --build-options: the watcher client is not Git's fsmonitor--daemon management backend; command help pending |
| `web--browse` | refused |  |
| `whatchanged` | partly | Requires --i-still-use-this as upstream. Same limits as log; alias override refused |
| `worktree` | partly | Add, list, lock, unlock, remove, prune, move and repair, including relative links. No sparse checkout or repair of unrelated registrations. |
| `write-tree` | partly | Cache tree and prefix. No missing-ok or ignore-cache-tree. |
