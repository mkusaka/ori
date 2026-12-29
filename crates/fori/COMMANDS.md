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
| `add` | partly | Literal paths, intent, chmod, refresh, renormalization and embedded repositories. Interactive/patch/edit, general pathspec magic, split and sparse expansion refused. |
| `am` | refused |  |
| `annotate` | refused |  |
| `apply` | partly | Text hunks, reverse, check, reject, stats, regular files. No binary, three-way, symlink or submodule changes yet. |
| `archimport` | out of scope |  |
| `archive` | refused |  |
| `backfill` | refused |  |
| `bisect` | refused |  |
| `blame` | partly | Pending owner review |
| `branch` | partly | Lists, tracking (`--set-upstream-to`), worktree checks, description, create, delete, rename and copy. Missing: same-name rename (`-M main` on main), symbolic branch relocation, `--delete-merged` and `--dry-run`. Does not match Git’s errors for obsolete `--set-upstream` or conflicting `--list -d`. |
| `bugreport` | refused |  |
| `bundle` | refused |  |
| `cat-file` | partly | Object reads, batch and batch-command; no remote-object-info or textconv. |
| `check-attr` | partly | Explicit attribute names; no `--all` yet. |
| `check-ignore` | partly | Worktree patterns, verbose and stdin; limited pathspec magic. |
| `check-mailmap` | partly | Contacts and stdin, worktree .mailmap; no extra file or blob. |
| `check-ref-format` | partly | Normalization, one-level names, refspec patterns and branch names; previous-checkout shorthand requires a repository. |
| `checkout` | partly | Branches, detach, orphan, merge and path checkout. No sparse or recursive checkout. |
| `checkout--worker` | refused |  |
| `checkout-index` | partly | Paths, all files, force, refresh and numbered stages. No prefix, temporary output or stdin. |
| `cherry` | partly | Patch equivalence, explicit revisions, limit, verbose and abbreviation. No message re-encoding. |
| `cherry-pick` | partly | Single commits, ranges and recovery; no unborn HEAD or signing |
| `clean` | partly | Untracked files, dry run, force, directories and ignore modes. Interactive, exclusions, hardlinks and nested repository removal not supported. |
| `clone` | partly | Pending owner review |
| `column` | refused |  |
| `commit` | partly | Staged, all, literal paths, include, amend, message reuse, fixup, squash, simple trailers, signing and staged previews. Editor, interactive staging, complex trailer settings and sequencer states refused. |
| `commit-graph` | partly | Pending owner review |
| `commit-tree` | partly | Signing limited to configured signature backends; no abbreviated long flags |
| `config` | partly | Legacy and subcommand queries, typed values, scope/origin and locked edits including sections. No `--file -` or non-regular file edits. |
| `count-objects` | partly | Pending owner review |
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
| `diff` | partly | Pending owner review |
| `diff-files` | partly | Pending owner review |
| `diff-index` | partly | Pending owner review |
| `diff-pairs` | refused |  |
| `diff-tree` | partly | Pending owner review |
| `difftool` | refused |  |
| `difftool--helper` | refused |  |
| `fast-export` | refused |  |
| `fast-import` | refused |  |
| `fetch` | partly | Pending owner review |
| `fetch-pack` | partly | Pending owner review |
| `filter-branch` | refused |  |
| `fmt-merge-msg` | refused |  |
| `for-each-ref` | partly | Pending owner review |
| `for-each-repo` | refused |  |
| `format-patch` | refused |  |
| `format-rev` | refused |  |
| `fsck` | partly | Pending owner review |
| `fsck-objects` | partly | Same as `fsck` |
| `fsmonitor--daemon` | refused | No daemon-management subcommand. Reads an existing Git daemon socket or hooks v1/v2. `fori.watch=true` starts the separate `fori-watch` when Git FSMonitor is not configured. |
| `gc` | partly | Pending owner review |
| `get-tar-commit-id` | refused |  |
| `grep` | partly | Pending owner review |
| `hash-object` | partly | Files, stdin, stdin-paths and writes; no clean conversion for virtual paths. |
| `help` | refused |  |
| `history` | refused |  |
| `hook` | refused |  |
| `http-backend` | out of scope |  |
| `http-fetch` | out of scope |  |
| `http-push` | out of scope |  |
| `imap-send` | out of scope |  |
| `index-pack` | partly | File and streaming stdin, fix-thin, strict and reverse index; not all options. |
| `init` | partly | Pending owner review |
| `init-db` | partly | Same as `init` |
| `instaweb` | refused |  |
| `interpret-trailers` | partly | Parse, add, position, replace, aliases and unfolding; no in-place edits or command trailers. |
| `last-modified` | refused |  |
| `log` | partly | Pending owner review |
| `ls-files` | partly | Pending owner review |
| `ls-remote` | partly | Pending owner review |
| `ls-tree` | partly | Absolute paths, pathspec magic beyond top or literal, abbreviated long flags; depth limit 128 |
| `mailinfo` | refused |  |
| `mailsplit` | refused |  |
| `maintenance` | partly | Pending owner review |
| `merge` | partly | Two heads, ort and ours; no octopus, autostash or signed tags |
| `merge-base` | partly | Pending owner review |
| `merge-file` | partly | Paths and object IDs; marker size limited to 65535 |
| `merge-index` | refused |  |
| `merge-octopus` | refused |  |
| `merge-one-file` | refused |  |
| `merge-ours` | refused |  |
| `merge-recursive` | refused |  |
| `merge-recursive-ours` | refused |  |
| `merge-recursive-theirs` | refused |  |
| `merge-resolve` | refused |  |
| `merge-subtree` | refused |  |
| `merge-tree` | partly | Write-tree and stdin; no trivial-merge or custom drivers |
| `mergetool` | refused |  |
| `mktag` | partly | --strict and --no-strict; unknown fsck messages and abbreviated flags refused |
| `mktree` | partly | Line and NUL input, batch and missing objects; diagnostics differ. |
| `multi-pack-index` | partly | Pending owner review |
| `mv` | partly | Single tracked file or symlink, dry run, force and verbose. Multiple sources, directory moves, sparse entries and case-only moves refused. |
| `name-rev` | partly | Explicit revisions and ref filters; no `--all` or `--stdin`. |
| `notes` | partly | Flat notes trees: list, show, get-ref, add, append, edit, copy and remove. No merge, prune, fanout or symbolic notes refs. |
| `p4` | out of scope |  |
| `pack-objects` | partly | Object lists, revisions, thin packs, compressed run reuse. No bitmap or pack-size splitting options. |
| `pack-redundant` | refused |  |
| `pack-refs` | partly | All, auto, pruning, include/exclude patterns and negations. Reftable compacts the current stack. |
| `patch-id` | partly | Streaming stable, unstable and verbatim including binary patches; malformed input parity incomplete. |
| `pickaxe` | partly | Same as `blame` |
| `prune` | partly | Pending owner review |
| `prune-packed` | partly | Pending owner review |
| `pull` | partly | Pending owner review |
| `push` | partly | Pending owner review |
| `quiltimport` | refused |  |
| `range-diff` | refused |  |
| `read-tree` | partly | Single tree, empty, index merges and two-tree worktree updates. No three-tree worktree update or sparse checkout. |
| `rebase` | partly | Linear replay and recovery; no interactive, merge commits, autostash or apply backend |
| `receive-pack` | out of scope |  |
| `reflog` | partly | Show, list, exists, delete and expire including reachability, rewrite and updateref. No drop, stale-fix, arbitrary date expressions or full log options. |
| `refs` | partly | List, optimize, verify and migrate. No custom fsck severity or migration with linked worktrees, shared modes or transaction hooks. |
| `remote` | partly | Pending owner review |
| `remote-ext` | refused |  |
| `remote-fd` | refused |  |
| `remote-ftp` | out of scope |  |
| `remote-ftps` | out of scope |  |
| `remote-http` | refused |  |
| `remote-https` | refused |  |
| `repack` | partly | Pending owner review |
| `replace` | refused |  |
| `replay` | refused |  |
| `repo` | refused |  |
| `request-pull` | refused |  |
| `rerere` | partly | Record, reuse, autoupdate, status, remaining, forget, clear and gc; no diff or attribute pathspecs |
| `reset` | partly | Soft, mixed, hard, keep, merge and path resets. No patch, sparse or recursive submodule reset. |
| `restore` | partly | Worktree, staged, source, ours and theirs. No patch, sparse checkout or attribute pathspecs. |
| `rev-list` | partly | Pending owner review |
| `rev-parse` | partly | Layout, verification, abbreviation, symbolic refs, index and tree paths, ancestry, ranges, upstream, push and message searches. Date selectors and full option parsing not supported. |
| `revert` | partly | Single commits, ranges and recovery; no signing |
| `rm` | partly | Literal paths, recursive, cached, dry run and force. Sparse entries, submodules and unresolved entries refused. |
| `send-email` | out of scope |  |
| `send-pack` | partly | Pending owner review |
| `sh-i18n--envsubst` | refused |  |
| `shell` | out of scope |  |
| `shortlog` | partly | Author/committer, summary, format and stdin; no wrap or trailer grouping. |
| `show` | partly | Pending owner review |
| `show-branch` | refused |  |
| `show-index` | partly | v1 and v2; no abbreviated --object-format |
| `show-ref` | partly | Selection, peeling, verification, exists, abbreviation and exclude-existing. No combined short flags. |
| `sparse-checkout` | refused |  |
| `stage` | partly | Same as `add` |
| `stash` | partly | Push, staged, untracked, all, keep-index, paths, list, show, apply, pop, drop, clear, branch, create and store. No patch or temporary-index hooks. |
| `status` | partly | Long, short, porcelain v1/v2, rename detection, tracking, stash, gitlinks, traditional ignored files. Columns, verbose patches, pathspecs and long in-progress states refused. |
| `stripspace` | partly | Strip, strip-comments and comment-lines; option parser limited to full spellings and short options. |
| `submodule` | refused |  |
| `submodule--helper` | refused |  |
| `svn` | out of scope |  |
| `switch` | partly | Branches, creation, detach, orphan, tracking, discard and merge. No sparse or recursive checkout. |
| `symbolic-ref` | partly | Read, shorten, set and delete symbolic refs. No combined short options. |
| `tag` | partly | Create, delete, list, sign and verify with configured OpenPGP, SSH or X.509 programs. No custom trust threshold, signed-tag editor reuse or column layout. |
| `unpack-file` | partly | Single blob; command help pending |
| `unpack-objects` | partly | Verification, dry-run and loose install; no recovery mode. |
| `update-index` | partly | Index-info, cacheinfo, stdin, refresh, force-remove, flags and cache toggles. Explicit index version, split-index writes, partial undo and mixed operations limited. |
| `update-ref` | partly | Update, delete, compare-and-swap and implicit stdin transactions including NUL input. No explicit transaction phases or batch updates. |
| `update-server-info` | refused |  |
| `upload-archive` | out of scope |  |
| `upload-archive--writer` | out of scope |  |
| `upload-pack` | out of scope |  |
| `url-parse` | refused |  |
| `var` | partly | Author and committer identities, editor, pager, paths and listing; installation-specific defaults may differ. |
| `verify-commit` | partly | --raw, gpg.minTrustLevel |
| `verify-pack` | partly | Pending owner review |
| `verify-tag` | partly | --raw, --format, gpg.minTrustLevel |
| `version` | partly | Build details report fori backends; command help pending |
| `web--browse` | refused |  |
| `whatchanged` | partly | Requires --i-still-use-this as upstream. Same limits as log; alias override refused |
| `worktree` | partly | Add, list, lock, unlock, remove, prune, move and repair. No relative-link creation or sparse checkout. |
| `write-tree` | partly | Cache tree and prefix. No missing-ok or ignore-cache-tree. |
