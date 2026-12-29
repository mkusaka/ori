# Command inventory

From Git 2.98.0 `git.c` (149 builtins) and `Makefile` (shell, Perl and
Python commands, instaweb, standalone programs and remote-curl aliases).
Sourced libraries and the separate GUI project are not commands in this list.

Run `python3 check_commands.py` here. `done` and `partly` must have exactly
one dispatch entry. `refused` and `out of scope` have none. Registration
alone is not evidence of compatibility. Owners replace pending notes with
specific refused options as they check each command.
See [When fori refuses a command](REFUSALS.md) for examples and next steps.

### Deliberate differences

- `prune` and `gc` protect active worktree state, including the tree named by
  `AUTO_MERGE` and objects that would otherwise become unreachable with it.
- Parallel checkout uses threads, not `checkout--worker` subprocesses.
- Deflate bytes can differ, as can checksums of compressed streams and packs.
  This does not change the IDs or contents of the stored objects.
- Index writes can retain valid cache-tree entries that Git invalidates.
  The cached tree must still describe the same staged entries.

### Platform limits

- `init` and `clone` refuse `init.defaultSubmodulePathConfig=true`.
  The `extensions.submodulePathConfig` layout requires gitdir mappings
  the client does not yet support; it will not silently create a legacy
  repository instead.

- On macOS `core.fsyncMethod` defaults to `writeout-only` (plain fsync);
  `fsync` requests a hardware flush. `batch` writes out private loose objects
  and flushes a temporary file before publication. Outside those batches it
  uses the hardware flush. Linux defaults to fsync and refuses explicit
  `writeout-only` because the pinned rustix lacks `sync_file_range`.
  Storage writers refuse unknown methods and `core.fsync` components.

- Index writes through the shared index writer refuse explicit
  `core.bigFileThreshold` and `core.ignoreStat=true`. A 64-bit file size in
  the worktree does not imply support for streaming every conversion.
- Shared repositories: `init` adjusts template and repository permissions;
  ordinary commits, nested references, reflogs, incremental repacks and new
  server advertisements honor `core.sharedRepository`. Shared repacks with
  deletion, non-incremental selection or multi-pack-index output and shared
  commit-graph and multi-pack-index writes are refused.
- Hardlinked aliases and sparse directory moves are refused by `mv`. The path
  checks can also refuse nonportable HFS/NTFS names even with relaxed
  protection settings. `read-tree` refuses to relax host protections,
  including removing an index path the host policy forbids. Forced
  `checkout-index` refuses a selected symlink and directory that alias by
  case or Unicode composition on macOS or with `core.ignoreCase`.
- `init` refuses reinitialization through a symlinked git directory,
  symlinked repository or template config, absolute object storage
  payloads, reference storage URIs and unsupported backend overrides.
  An external `GIT_OBJECT_DIRECTORY` cannot be empty or combined with
  sharing or an object storage payload.
- `working-tree-encoding` supports UTF-8, UTF-16/32 with BOM or explicit
  byte order and Latin-1. Input also handles ASCII and a strict Shift-JIS
  subset. Unsupported codecs are refused. Log and blame recoding does not
  imply support for encoded patch mail, replay or rebase.

### Notes and history output limits

These limitations apply in addition to the command rows below. They are
refusals, not instructions to invoke another Git client.

- `notes merge`: no non-UTF-8 strategy keys, custom commit encoding,
  nonstandard note paths, multiple bases, symbolic targets, verbose
  three-way/completion modes, configured conflict drivers or extra files
  during resolution. The same-target worktree guard runs before publication.
- `log --graph` draws commit lanes including octopus merges, colors,
  lane limits, line prefixes, boundaries and multiline patch/stat output.
  `--show-linear-break` is mutually exclusive with graph drawing.
  `--graph-indent` and `log.graphIndent` control visual roots; `--left-right`
  is available with graph drawing. `log -m` and `--diff-merges=separate`
  render per-parent patches. `log --diff-filter` selects final statuses after
  rename and copy detection; merge comparisons, rewrite breaking and
  whole-changeset pickaxe combinations remain unsupported.
  `log`, `show`, `whatchanged`: no remerge
  mode, attribute pathspecs outside worktree log without diff output,
  arbitrary `--decorate-refs` filters, mixed-object show, log count,
  or general reflog formatting beyond medium, reference, oneline and custom formats.
  `log --stdin` accepts revision lines only (16 MiB, up to 262144 revisions).
  `log --merge` takes literal paths and one merge head, without extra revisions,
  `--source`, patch output or follow. Reflog path filtering excludes attributes,
  grafts and shallow boundaries.
  `%(describe)` accepts one distinct option set per log format. Follow
  requires a single forward path. Search excludes follow and reverse. Perl patterns require a PCRE2 build. Not all
  date formats, pretty aliases, placeholders or revision flags are supported.
  Bloom statistics count the actual filters probed or computed by fori.
  The number of probes and recomputations can differ from Git.
- Tracing (partial): `GIT_TRACE`, `GIT_TRACE_SETUP`, `GIT_TRACE_PERFORMANCE`,
  `GIT_TRACE_PACKET` (transport and filter packets), `GIT_TRACE_REFS` (store creation,
  individual reads and transaction outcomes), `GIT_TRACE_CURL` (HTTP worker),
  `GIT_TRACE2`, `GIT_TRACE2_PERF` and `GIT_TRACE2_EVENT` are diagnostic
  streams. Trace2 destinations and selectors use system/global `trace2.*`
  settings or the corresponding environment variables. The command buffers
  records until it rules out refusal. External helpers write independently;
  cross-process order can differ. Timing, Rust source locations, internal
  dispatch, region coverage and child counts differ. In-process aliases and
  threaded checkout do not start Git children. Ancestors are reported only
  with readable Linux procfs. Signals, comprehensive ref iteration and some
  operation-specific metrics are not traced.
  `GIT_TRACE_WORKING_TREE_ENCODING` dumps clean conversion bytes, including
  re-encoded bytes only when actually produced. `GIT_TRACE_PACKFILE` records
  incoming fetch sideband pack bytes. `GIT_TRACE_FSMONITOR` is refused before
  dispatch. Like Git, the global `--trace` option is a usage error, not an
  enable switch.
- `diff` supports `GIT_EXTERNAL_DIFF`, `diff.external`, named `.command`
  drivers, trusted exit status, path counters, `--no-ext-diff` and
  `--output=<regular-file>` for repository comparisons. Textconv applies to
  porcelain patches, explicit `show --textconv` blobs and pickaxe, not stat-only
  output. Cache entries are notes keyed by stored blob IDs; cache writes are
  best effort, disabled outside a repository. No symbolic cache refs or
  per-directory driver attributes below the worktree root. Repository patches
  support `--color-moved`/`--color-moved-ws`, `-W`/`--function-context`,
  `--check`, `--ws-error-highlight` and `-I`/`--ignore-matching-lines` with
  byte-oriented regexes. Diff hunk labels support built-in drivers and
  `diff.<name>.funcname`/`xfuncname` via grep's POSIX translator. No custom
  labels combined with external diff or textconv, algorithm drivers,
  global `--attr-source` for diff or attribute pathspecs.
  `--binary` emits forward and reverse zlib literals instead of deltas.
  `-B` displays complete rewrites at the default threshold; no custom
  thresholds, rename from a broken pair or rewrite with hunk transforms.
  Unchanged sources for copies (`-C -C`)
  require recursive tree comparisons or forward staged comparisons.
  No formatted `diff-tree` ranges or NUL-separated pretty headings.
  `diff-tree -m`, `-c` and `--cc` handle single commits, without color,
  reverse, check, quiet, explicit exit checks, word diffs or pickaxe on merges.
  No octopus combined patch. Pickaxe excludes `--find-object`, external
  drivers, `--check` with `--pickaxe-all`, `--summary`, unsupported
  regex syntax and `-G` inputs larger than 1023 MiB. No non-UTF-8 pickaxe
  regular expressions. Word driver support is limited to built-in and
  supported byte regexes; root attribute files must be smaller than 16 MiB.
- `--no-index`: no cached/staged or root comparisons, attribute pathspecs,
  ambiguous directory rename candidates, directory copies, custom directory
  rename thresholds, descent past 256 levels, or devices other than `/dev/null`.
  Standalone parsing shares the repository output options, without an index.
- `range-diff`: no non-UTF-8 series, binary patches,
  duplicate fanout notes, large assignments or merge patches other than
  first-parent. `format-patch --range-diff` requires a base and a cover
  letter for multi-patch comparisons. No encoded or folded mail headers.
- Other command paths exercised by history fixtures are governed by their
  own rows, including `cat-file` mailmap toggles, signed and octopus merges,
  submodule helpers and `rev-list` options. Global `--shallow-file` is not
  supported by the argument parser.

| Command | Status | Refusals or notes |
|---|---|---|
| `add` | partly | Literal and wildcard paths, intent, chmod, refresh, renormalization, embedded repositories, interactive selection, split/edit/search and revisit patch hunks, manual file navigation, single-file edit. Split-index writes, in-cone additions and --sparse for materialized paths. No attribute pathspecs, interactive sparse staging, sparse-directory file conflicts or --sparse intent and pattern expansion on a collapsed index. |
| `am` | partly | mbox and Maildir, applypatch hooks, --no-verify, three-way fallback for edits, rebase-apply state, continue, skip, abort. Limited am config and unborn branch recovery. |
| `annotate` | partly | Same options and limitations as blame, with -c rendering and historical file revision order. |
| `apply` | partly | Text, binary and symlink changes, sequential edits, index/cached, intent-to-add, reverse, check, reject, stats, include/exclude, whitespace rules and three-way edits. No submodules, filters, or three-way symlink or overlapping edits. |
| `archimport` | out of scope |  |
| `archive` | partly | Tar, tgz, ZIP, prefix, literal paths, absolute --mtime dates, export-ignore and basic export-subst; local upload-archive remote. Synchronous external smudge filters on regular files in local worktree tar/tgz archives. No filters in ZIP or bare archives, combined filter/export-subst, other conversions or remote SSH. Deflate differs by zlib implementation: compare gzip headers and tar bytes, ZIP headers, order, metadata and unpacked content except compressed sizes and dependent offsets. Tar and level 0 compared byte for byte. |
| `backfill` | partly | One promisor, up to 50000 missing blobs, revision ranges, --stdin (one revision per line, 1 MiB), pathspecs, sparse, edges and first-parent. No --min-batch-size, missing trees, attribute pathspecs or complex filters; bounded walk. |
| `bisect` | partly | Checkout, --no-checkout or bare, custom terms, log, start, reset, next with both boundaries, first-parent, merge bases, DAG weighting and skip ranges. Canonical replay including CRLF, run, --reset-when-found original/found and visualize/view via log, gitk or tig. No restart, path limits, sparse/recursive checkout or arbitrary replay scripts. |
| `blame` | partly | Ranges, renames, moves and copies, reverse, ignored revisions (including .git-blame-ignore-revs and line markers), porcelain and incremental, commit metadata encoding via i18n settings or --encoding. Textconv and its cache for dirty or historical regular files, not symlinks. With converters, no ranges, --contents or bare repositories. No external filters. |
| `branch` | partly | Lists, tracking (`--set-upstream-to`), worktree checks, description, create, delete, rename and copy. Handles same-name and nested (`m` to `m/m` and back) renames and rejects symbolic source branches as Git does. Refuses recursive branch creation (including `submodule.recurse` with `submodule.propagateBranches`) before updating the superproject because child repositories are not preflighted together. Missing: `--delete-merged` and `--dry-run`. Does not match Git’s errors for obsolete `--set-upstream` or conflicting `--list -d`. |
| `bugreport` | partly | Exclusive questionnaire, fori system info, known hooks, explicit editor, output directory, local-time suffix and optional diagnostics. No implicit editor, unsupported strftime directives, directory components in suffixes, diagnostics without suffix or outside a repository. |
| `bundle` | partly | v2/v3 headers, simple ranges and refs, list-heads, verify and unbundle. Local clone and fetch, including incremental fetch. No filtered bundles. Deflate and dependent pack checksums can differ by zlib implementation. Compare header bytes and unpacked objects, check upstream verify and fresh fetch; packed fixture compared byte for byte. |
| `cat-file` | partly | Object reads, batch, batch-command, all objects (--unordered permits store order), --filter=blob:none, blob:limit, object:type and --no-filter, recheck new alternates on a missing full ID. Protocol v2 remote-object-info (full IDs, up to 10,000, native upload transports only; unavailable transports fail the batch without replay). Commit/tag mailmap rewriting, mapped sizes and ordered `mailmap` batch-command toggles. No git:// or HTTPS object-info, compatObjectFormat repositories, textconv, combined filters, separate filter operands or symlink following. |
| `check-attr` | partly | Explicit names and `--all` in declaration order, `--cached`, tree sources, stdin, object modes; limited revision syntax and diagnostics. |
| `check-ignore` | partly | Worktree and global rules, tracked pathspecs, verbose/nonmatching, quiet, stdin and NUL; limited pathspec magic. |
| `check-mailmap` | partly | Contacts and stdin, worktree .mailmap; no extra file or blob. |
| `check-ref-format` | partly | Normalization, one-level names, refspec patterns and branch names; previous-checkout shorthand requires a repository. |
| `checkout` | partly | Branches, detach, orphan, merge and path checkout. Branch checkout clears merge and single-pick state but refuses an active sequencer or merge autostash. Recreating conflicts with `-m` and paths is refused. `-p` for regular text against the index or HEAD (without unstaged changes for HEAD). Sparse branch checkout as for `switch`, sparse path checkout as for `restore`. No null object IDs. Recursive branch and path checkout as for `switch` and `restore`. |
| `checkout--worker` | refused | Internal upstream helper. `checkout.workers` limits scoped threads in fori, not child processes. File and index results are the compatibility target; there are no Trace2 worker child events. |
| `checkout-index` | partly | Paths, all files, force, refresh, numbered stages and --ignore-skip-worktree-bits. No refresh during sparse checkout, prefix, temporary output or stdin. Forced batches containing a symbolic link aliasing a selected directory are refused before checkout on macOS or with core.ignoreCase. |
| `cherry` | partly | Patch equivalence, explicit revisions, limit, verbose and abbreviation. No message re-encoding. |
| `cherry-pick` | partly | Single commits, ranges, private replay, changing attributes, ort/recursive with -Xours/theirs/no-renames and recovery with named todo locks; no unborn HEAD or signing |
| `clean` | partly | Untracked files, dry run, force, empty directories, ignore modes, basename exclusions (`-e`, `--exclude`, `*` and `?`) and indexed skip-worktree ignore files. Interactive selection, filtering, confirmation and quit operate on the checked plan. No color, complex command-line exclusions, hardlinks or nested repository removal. |
| `clone` | partly | One `--shallow-since` (absolute date) or `--shallow-exclude` (ref), not combined with other depth options. Explicit `--bundle-uri` with local files or plain HTTP, single bundles and one-level lists (max 64 entries, 1 MiB list, 1 GiB downloads, same-origin HTTP children; creationToken updates during fetch). Opt-in `transfer.bundleURI` also reads same-origin plain HTTP v2 advertisements. No nested lists or explicit bundle seeding with depth, filter or mirror. Local, full bundles, SSH, smart HTTP (see `remote-http`) and explicitly allowed ext::, bare, mirror, branch, depth and shallow sources, blob:none and numeric blob:limit, separate git directory, GIT_WORK_TREE and recursive checkout. Ordinary local `--shared`, `--reference` and `--reference-if-able` clones can borrow same-format object stores; local copies inherit plain alternate paths. No `--dissociate`, remote references, quoted alternates, partial or shallow references. Recursive clone stages a new directory, propagates `--single-branch` and reference storage, supports bounded parallel `--jobs`, `--remote-submodules`, `--also-filter-submodules`, `clone.filterSubmodules` and `submodule.stickyRecursiveClone`, and refuses inherited repository-local environment overrides, separate gitdirs and existing destinations. Verbose mode is local only. |
| `column` | partly | Plain, row, column, dense, raw modes, command configuration, padding and borders. Does not measure wide or combining characters accurately. |
| `commit` | partly | Staged, all, literal paths, include, amend, editor, template, reuse, fixup (including amend/reword), squash, trailer policies and signing. Verbose editor diffs and cleanup modes, dry-run tree preparation, interactive and patch selection for ordinary files. Interactive rebase edit stops and single-head merge completion supported. Partial dry runs, private sparse indexes, paths requiring sparse expansion, external trailer commands and other sequencer states refused. |
| `commit-graph` | partly | Write and verify whole and split graphs, corrected dates, changed paths with filter budgets, layer expiry and header diagnostics. Split writes can build on alternate chains without retiring borrowed layers. Limited expiry date syntax; no shared-permission writes. |
| `commit-tree` | partly | Signing limited to configured signature backends; no abbreviated long flags |
| `config` | partly | Legacy and subcommand queries, typed lists (including color and optional paths), scope/origin, editor and locked edits including sections. Supports `includeIf` worktree, worktree/i and hostname patterns, standard input and blob queries, URL matching, expiry dates, comments and `--no-fixed-value`. Approximate date conversion is partial. No non-regular file edits. |
| `count-objects` | partly | Verbose, human-readable, alternates and garbage. No abbreviated options. |
| `credential` | partly | Fill, approve, reject, capability, configured helpers, askpass. HTTP(S) host scopes support one leading wildcard label, without port or path. No terminal prompting or other wildcard scopes; limited URL normalization, 1 MiB records. Invalid URL diagnostics redact input. |
| `credential-cache` | partly | Get, store, erase, exit, capability, --timeout and --socket. Requires same-user socket, absolute path, 1 MiB records; limited long socket names. |
| `credential-cache--daemon` | partly | Private Unix socket, expiration, capabilities, --debug. No stale socket takeover, SIGHUP policy or signal cleanup. |
| `credential-store` | partly | Get, store and erase; --file, HOME and XDG lookup and lock timeout. Rejects NUL and input records or stored lines over 1 MiB. |
| `cvsexportcommit` | out of scope |  |
| `cvsimport` | out of scope |  |
| `cvsserver` | out of scope |  |
| `daemon` | out of scope |  |
| `describe` | partly | Tags, refs, distance and abbreviation; --long/--no-long, --match/--exclude, --contains via name-rev, --dirty and --broken via native worktree comparison. Blob names use their first path in a reverse walk from HEAD. Same revision, submodule and conversion limits as those commands. |
| `diagnose` | partly | Stats and explicit all-mode ZIP (top-level Git files, hooks, info, logs, objects/info). Standard worktree layout only; no alternates. No link traversal for archive members. Limits: 8 MiB pack listing, 64 MiB metadata, 16,384 entries, 64 directory levels. System details and compressed bytes differ by build. |
| `diff` | partly | --max-depth only in raw/name modes comparing trees. --attr-source=<tree> for two named blobs in the same directory without --check, --word-diff or --line-prefix. Worktree, index, trees and blobs; raw, names, stats, patches, context, whitespace, renames/copies, binary, conflicts and exit status. Refreshes clean stat changes. Dirty gitlinks, --ignore-submodules, short/log patches, combined gitlink conflicts and inline `--submodule=diff` on populated or retained children (no colour, custom prefixes or deep recursion; no refresh in retained repositories). Child index refresh refuses external or redirected gitdirs; `--no-optional-locks` permits read-only comparisons. Directory stats by changes, lines or files, cumulative and threshold options. Pickaxe `-S`, `--pickaxe-regex`, `-G` on supported byte patterns. Explicit and implicit `--no-index`: files, directories, pathspecs, stdin and named pipes. Standalone also supports patch indicators, colors, word diffs, ignored lines, checks and stat formats; refuses ambiguous directory renames, directory copies and special files. Repository `--word-diff` (plain, porcelain, color), `--color-words`, byte word regexes and selected built-in language patterns; whitespace coloring uses core.whitespace and attributes. Word/whitespace attribute lookup limited to global, root and info rules. Custom source/destination prefixes except with inline submodule diff. Combined output and stats for a result and two parent trees (no custom src/dst prefixes, color or exit checks). Supports `--line-prefix`, `--output-indicator-*`, `--check`, moved coloring, function context, `--pickaxe-all`, `--find-copies-harder` on tree pairs and ignoring matching lines. `--diff-filter=` for queued non-patch output, not combined or `--no-index` comparisons. No `--find-object` or pickaxe summary. |
| `diff-files` | partly | Tracked worktree changes, stat-only changes, gitlinks and combined conflict patches. No explicit stage selection. |
| `diff-index` | partly | Tree against worktree or cached index, including unmerged entries. `-m` uses indexed content for missing paths. Same output options and driver limits as diff. |
| `diff-pairs` | partly | NUL raw input, copy and rename scores, explicit flush, raw/patch/names/stats, abbreviation and exit status. No renewed rename detection, custom drivers or other diff flags; fields limited to 1 MiB. |
| `diff-tree` | partly | --max-depth only in raw/name modes comparing trees. Single commit, root, tree pairs and ranges, recursive or top-level; formatted -s and single-commit pretty headings, notes, summary, directory stats and separate or combined merge patches. Pickaxe as for diff. Batch --stdin for commits and tree pairs supports raw/name output, -r, -z, --root, --always and --no-commit-id. Batch pathspecs and `--format=%s` are supported, including `-s`; no formatted ranges, patch or positional revisions with --stdin. |
| `difftool` | partly | File pairs via configured or external tool, --rotate-to, --skip-to, GUI, prompt, tool names and trust options. Outside a repository, --no-index with two regular files and a configured tool. No directory diff, repository --no-index, special files, unmerged paths or advanced diff options. |
| `difftool--helper` | partly | External-diff path batches and directory pairs, configured commands, extcmd, GUI/tool selection, prompt and trust-exit-code. Limited built-in launchers; automatic tool discovery refused. |
| `fast-export` | partly | Named revisions, two-dot ranges, --all/--branches/--tags/--remotes, --end-of-options, --first-parent, --full-tree, --no-data, --show-original-ids, --reference-excluded-parents, --mark-tags, --use-done-feature, --import-marks=, --import-marks-if-exists=, --export-marks=, --signed-commits=/--signed-tags= (abort, strip or verbatim with warning variants), --reencode=abort/no/yes (UTF-8 for supported encodings), --tag-of-filtered-object=abort/drop/rewrite and one --refspec src:dst (full refs, empty source for deletion). Literal paths after -- from the root; no merge simplification or --first-parent with paths. Accepts --no-renames; no rename/copy detection, --progress, --fake-missing-tagger, --anonymize or --anonymize-map. |
| `fast-import` | partly | Private incremental pack, marks and aliases, blobs, commits, merges, resets, tags, notes with fanout, tree edits, cat-blob/ls/get-mark, checkpoints, done, force and RFC2822 dates via the shared identity parser. No arbitrary one-level names, unsafe stream filenames, signature policies other than verbatim import, pack splitting, edge lists, alternate mark rewrites or unpack-limit conversion. No end-of-import statistics. Limits: 1 MiB command, 64 MiB message, 128 path components, 128 tag links and 128 MiB parent objects. Stream syntax errors stop at the last checkpoint. |
| `fetch` | partly | Local, full/incremental bundles, SSH, git:// via a configured proxy only, smart HTTP (see `remote-http`) and explicitly allowed ext::, --all, --multiple with named remotes, --append, configured upload-pack, refspecs, negotiation, depth (including a single `--shallow-since` absolute date or `--shallow-exclude` ref), shallow source filtering, --update-shallow, tags, prune, atomic, --write-commit-graph, blob:none, numeric blob:limit, --no-filter and --refetch. Ordinary non-promisor fetches check stored links from new tips before skipping transfer or updating refs. `transfer.connectivityCheck` supports incremental and auto verification; deepening and promisor fetches keep their specialized checks. No bundle URI lists or general remote helpers. Recursive yes/on-demand fetch, config and per-module policies, parallel children, retained repositories and new gitlinks outside configured refspecs. All participating downloads stage before publication. No recursive shallow/filter/prune or remote HEAD override. Disable with `--no-recurse-submodules`. |
| `fetch-pack` | partly | Named tips, --all, --stdin, depth, keep, lock and --diag-url for local, SSH and unescaped git/file URLs. No stateless RPC. |
| `filter-branch` | partly | Single local branch, identity or `--prune-empty`, `-f` for the same target’s backup. Requires explicit warning suppression (`FILTER_BRANCH_SQUELCH_WARNING=1`), ordinary complete history, no unrelated backups. No shell filters, ranges, tag rewrites, whole-branch deletion or checkout changes. |
| `fmt-merge-msg` | partly | Head reduction, grouped titles, annotated tags, destination patterns and shortlog credits. No branch descriptions, signature trust threshold, or more than 128 candidates. |
| `for-each-ref` | partly | Paged listing, stdin patterns, sort, count, points-at, merged/contains, peeling, upstream and push tracking, object and mailmap identity atoms, sanitized subjects, message lines, conditionals and shell quoting. No Perl, Python or Tcl quoting, alignment, trailers or `push:remotename`/`push:remoteref`. |
| `for-each-repo` | partly | Only registered commands; no aliases, leading global options in child, non-UTF-8 keys or installation-prefix expansion |
| `format-patch` | partly | Numbered series, stdout or files, `format.numbered`, positive start numbers, extra headers, To/Cc lists, From override, signoff, `--always`, stats, signatures, cover letter, range-diff commentary, reroll count and selected notes. `--ignore-if-in-upstream` compares two endpoints using patch IDs. Supports `--ignore-submodules`, attached `-o` directories and `--pretty=mboxrd`. Graph output only for a single non-root patch on stdout. `--no-binary` emits a binary difference notice. Multipart `--attach` and `--inline` on stdout with optional custom boundaries, numbered filenames or suffixes. Binary patches use literal blocks. ASCII mail headers fold at 78 columns; UTF-8 subjects and authors support Q-encoding and `format.encodeEmailHeaders`. Output filenames use the first subject line, configurable suffix and `format.filenameMaxLength` (no truncated serial numbers or basenames over 255 bytes). No multipart range commentary, multipart graph, multipart From override, non-UTF-8 mail or per-parent merge mail. |
| `format-rev` | partly | Text and revs, NUL input/output, reference, oneline, %N with default or selected notes and basic pretty fields. No colors, decorations, layout, signatures or other named formats. |
| `fsck` | partly | Full, strict, connectivity, unreachable, lost-found, promisor packs and loose, ref, tree and identity diagnostics. `--name-objects` labels missing objects and broken links from refs, reflogs and worktree indexes. |
| `fsck-objects` | partly | Same as `fsck` |
| `fsmonitor--daemon` | refused | No daemon-management subcommand. Reads an existing Git daemon socket or hooks v1/v2. `fori.watch=true` starts the separate `fori-watch` when Git FSMonitor is not configured. |
| `gc` | partly | Auto, prune, aggressive, cruft, detach, locks, `--keep-largest-pack` and `gc.bigPackThreshold`. No filtered repacks, rerere cache cleanup, stale worktree cleanup or cruft size limits. |
| `get-tar-commit-id` | partly | Extract commit ID from the initial global PAX comment of a Git tar stream. |
| `grep` | partly | Worktree (including materialized skipped files), index, trees and no-index; fixed, restricted POSIX and optional static PCRE2. Cached search walks collapsed directories without expanding the index; recursive gitlinks within them and very large logical traversals are refused. Recursive worktree, cached and tree search in active populated submodules (depth 32). Tree search follows renamed active modules by name and stages missing promised blobs before installation. Supports -O in the worktree, --textconv for tracked paths or rev:path, promised blobs in non-recursive tree searches and custom function patterns. Refuses historical gitlinks without active mappings, complex colon paths and ambiguous regex semantics. |
| `hash-object` | partly | Files, stdin, stdin-paths and writes; --path applies supported clean conversions even to virtual paths. |
| `help` | partly | Overview, Git 2.98.0 builtin -h synopses (not full option bodies), lists, guides, interfaces, documented configuration keys and completions, configured HTML browser, immediate or show-only spelling correction. No manual viewer, default browser, delayed or interactive correction. Suggestions limited to names up to 255 bytes. |
| `history` | partly | Fixup with staged changes, dry-run, head or branches and empty policy. No merge, signed or encoded commits, sparse or unmerged index, descendant conflicts, reedit-message or other operations. |
| `hook` | partly | Serial run and list, including configured hooks outside repositories. No parallel execution; custom event names restricted to ASCII letters, digits and hyphen. |
| `http-backend` | out of scope |  |
| `http-fetch` | out of scope |  |
| `http-push` | out of scope |  |
| `imap-send` | out of scope |  |
| `index-pack` | partly | File and streaming stdin, --pack_header on stdin, --report-end-of-input, streaming alternate shallow file (except connectivity status), fix-thin, strict, --verify, reverse index, size limit and connectivity status; not all options. Explicit `--keep` is persistent. Temporary transport guards only mark newly received packs, never existing ones. |
| `init` | partly | Templates, bare, shared, hash and ref formats, relative files:// object payloads, reinitialization, separate git directories. No non-files object storage. GIT_OBJECT_DIRECTORY is supported for ordinary init, not empty paths, shared mode or custom storage payloads. |
| `init-db` | partly | Same as `init` |
| `instaweb` | refused | No local web server launcher. |
| `interpret-trailers` | partly | Parse, add, position, replace, aliases and unfolding; no in-place edits or command trailers. |
| `last-modified` | partly | One tip, exclusions, literal paths, recursive/tree/depth and count limits, NUL output. No pathspec magic, wildcards, trees 128 levels deep, or other revision options. |
| `log` | partly | Streaming walks, --stdin with pseudo-options and paths after --, --no-walk with paths in default order, named/custom formats, dates, decorations, patches (including short, log and inline submodule patches), stats, follow, notes, mailmap, encoding and formatted reflog walks. Combined grep/author/committer patterns, `--all-match`, grep inversion, case folding, `-S`/`-G`, implicit root and exclusion paths. Root display config, first-parent patches and explicit merge-diff off/first-parent modes. Graph lanes and linear breaks. Textconv for patches and pickaxe. `--show-signature`, `log.showSignature`, signed merge tags and `%G` fields via configured verifiers. No search with follow/reverse. Decoration filters, merge-diff modes, source tracking and pretty padding are incomplete. |
| `ls-files` | partly | Staged, cached, unmerged, deleted, modified, untracked, sparse, split (including alternate index location), --resolve-undo, --debug, exclude-standard, -X/--exclude-from, attributes, tags, NUL, formats and error-unmatch. Supports --eol for stage-zero worktrees (not recursive, bare, unmerged or --format), and global --[no-]literal-pathspecs, --[no-]glob-pathspecs and --icase-pathspecs for ls-files only. Collapsed untracked directories with --directory --no-empty-directory --exclude-standard and non-selective paths only. Explicit recursive cached/stage listing of active populated submodules (depth 32); no recursive sparse directories, unmerged gitlinks, attribute pathspecs, exclusions, formats, abbreviation or colon module names. No negated exclude files combined with standard excludes. |
| `ls-remote` | partly | Local, bundles, SSH, smart HTTP (see `remote-http`) and explicitly allowed ext::, patterns, symrefs, refname and version ordering. `ls-remote`, `fetch` and `clone` send `--server-option` or ordered `remote.<name>.serverOption` defaults on v2; explicit options fail on legacy wire protocols. No object sort keys or configured version suffixes. |
| `ls-tree` | partly | Absolute paths, pathspec magic beyond top or literal, abbreviated long flags. Recursive listings honor `core.maxTreeDepth`. |
| `mailinfo` | partly | Single-part text, Q/B and transfer decoding, scissors and in-body headers. Converts supported legacy encoded words and message text to UTF-8 without recoding patches. No multipart, flowed or legacy output encoding. |
| `mailsplit` | partly | mbox, Maildir, bare messages, mboxrd, CR and numbering. Partial diagnostics. |
| `maintenance` | partly | Run, auto, detach, is-needed, register and unregister. Incremental-repack on local non-partial repositories. Explicit standalone `rerere-gc` supports `--auto`, including sampling stale variants and skipping a locked `MERGE_RR`, but not detach. No scheduler or prefetch; GC, incremental-repack and loose-object tasks must run individually. |
| `merge` | partly | Two heads, ort (including recursive spelling) and ours, unborn branches, branch merge options, detached HEAD and suppressDest messages, unrelated histories, autostash including squash and restore conflicts, ignored files, partially staged backups and conflict cache trees. Supports compact summaries, scissors conflict messages and continuation, tip signature verification and signed tags on clean immediate merges. Checks embedded or populated child commit ancestry for gitlink fast-forwards and conflicts. Clean octopus folds with independent heads; configured low-level drivers for two-head worktree merges. Sparse checkout supports plain fast-forwards on a full index matching HEAD and dirty overwrite preflight. No divergent sparse merge publication, collapsed or split sparse index, or materialized excluded paths. No recursive checkout, submodule resolution search output, modified child ancestry, conflicting octopus folds, recursive driver overrides or pending signed-tag merges. |
| `merge-base` | partly | Two or many commits, all bases, ancestor test, octopus and fork-point. No independent mode. |
| `merge-file` | partly | Paths and object IDs, ordered input errors, missing/non-blob diagnostics, conflict counts; marker size limited to 65535 |
| `merge-index` | partly | External merge programs, -a/-o/-q and single-path git-merge-one-file. No other Git helpers or sparse index. |
| `merge-octopus` | partly | Independent regular paths, fast-forward and simple clean merges, up to 64 remotes. No multiple bases per head, overlapping edits, auto-resolution or conflicts. |
| `merge-one-file` | partly | Direct one-, two- and three-sided merges including cacheinfo additions, deletions and textual conflicts. No sparse checkout, conversions, binary content merges or nonregular worktree edits. |
| `merge-ours` | partly | Same index limits as diff-index --cached --quiet HEAD |
| `merge-recursive` | partly | Two commit heads, explicit or computed bases; --ours/--theirs, --no-renames, --subtree. No tree arguments, other strategy options, verbosity 5 for multiple bases or sparse indexes. |
| `merge-recursive-ours` | partly | Same as merge-recursive. |
| `merge-recursive-theirs` | partly | Same as merge-recursive. |
| `merge-resolve` | partly | One explicit base, HEAD and one remote, clean simple or content merges. No multi-base, conflicting or special-path merges, automatic mode or attribute changes, or automatic merges reusing an existing side. |
| `merge-subtree` | partly | As merge-recursive with implicit subtree shift. |
| `merge-tree` | partly | Write-tree, stdin, explicit base and directory renames; no trivial-merge or custom drivers |
| `mergetool` | partly | Tool names, configured trusted custom commands on one regular 100644 root-level conflict, GUI selection, backup and staging. Refuses hard-linked destinations; retains a recovery copy on signal. No automatic launchers, prompts, multiple or nested paths, deletes, links, submodules, sparse index, conversion, hideResolved, writeToTemp, keepTemporaries, existing backups, orderfile or automatic rerere selection. |
| `mktag` | partly | --strict and --no-strict; unknown fsck messages and abbreviated flags refused |
| `mktree` | partly | Line and NUL input, batch and missing objects; diagnostics differ. |
| `multi-pack-index` | partly | Write (including --stdin-packs and bitmap replacement), verify, expire and repack with --batch-size. No incremental chains or shared writes. |
| `mv` | partly | Single tracked file or symlink, directory destinations, dry run, force and verbose. Checks both names against sparse patterns, including paths absent from the worktree. --sparse supports individual materialized files and cone transitions, keeping local edits when moving a dirty file out of cone. Case-only aliases require core.ignoreCase, ASCII case folding and a single link. Populated directory moves preserve staged blobs and unstaged edits. With a full index, --sparse moves wholly skipped directories into the cone or regular-file directories out of it (dirty leaves preserved, -f for skipped index overwrite). No multiple sources, directory display options, mixed, filtered or untracked outgoing trees, submodules, dirty skipped sources or collapsed sparse indexes. |
| `name-rev` | partly | Explicit revisions and ref filters; no `--all` or `--stdin`. |
| `notes` | partly | Flat and fanout notes trees: list, show (including treeish), get-ref, add, append, edit, copy (including `--stdin`), remove and prune. Merge supports fast-forward, manual conflict worktrees (`--commit`/`--abort`), ours, theirs, union and cat_sort_uniq. A conflicting merge into a ref already being resolved in another worktree is rejected before creating a second partial merge or printing progress. Refuses multiple merge bases, configured conflict styles/default drivers, extra resolution files, verbose three-way merges, `copy --for-rewrite` (multi-ref selection and combination), non-note entries, duplicate notes paths, symbolic notes refs and pruning partial clones. |
| `p4` | out of scope |  |
| `pack-objects` | partly | Object lists with path hints, revisions, --unpacked, --incremental, thin packs, shallow protocol revisions (--shallow --revs --stdout with explicit IDs), nested --include-tag, progress, compressed run reuse. No bitmap, delta islands or pack-size splitting options. |
| `pack-redundant` | partly | Deprecated opt-in `--i-still-use-this`; named packs or `--all`, stdin object exclusions, `--alt-odb`, `--verbose`. Read-only, ordinary local pack indexes. |
| `pack-refs` | partly | All, auto, pruning, include/exclude patterns and negations. Reftable compacts the current stack. |
| `patch-id` | partly | Streaming stable, unstable and verbatim including binary patches; malformed input parity incomplete. |
| `pickaxe` | partly | Same as `blame` |
| `prune` | partly | Expiry, tips, dry-run, verbose and `--exclude-promisor-objects` in complete stores. Unlike Git, prune (including `-n` and pruning by `gc`) protects active operations in any worktree. For `AUTO_MERGE` this adds exactly the tree and the objects reachable only through it; unrelated unreachable objects are still candidates. `ORIG_HEAD` alone does not prevent expiry. No shallow or partial clones, sequencer state or recent-object hooks. |
| `prune-packed` | partly | Dry-run and removal of loose duplicates against verified local packs. Noncanonical pack names retained. Only empty fanout directories from which this invocation removed an object are eligible for removal, after rechecking the directory identity. |
| `pull` | partly | Fetch and single-head merge, clean octopus merge or linear rebase, ff-only, autostash, unborn branch (including explicit signature verification), partial-clone fast-forward and explicit current-branch destination. Recursive fast-forward pull previews child checkout using staged packs. Recursive rebase supports parent-only changes; child replay, recursive non-fast-forward merge, interactive pull and rebase-merges are refused. |
| `push` | partly | Local, SSH, smart HTTP (see `remote-http`) and explicitly allowed ext::, leases, --force-if-includes, atomic, explicit nonrecursive --mirror, tags, delete, porcelain, pre-push, push options, remote hook diagnostics, proc-receive rewrites and tracking (including uniquely matched push URLs). Shallow senders announce their boundary; the receiver decides whether to allow new roots. Remote groups preflight each member, then continue past individual failures; no group atomicity, nested groups or custom group receiver. Single nonrecursive pushes batch missing blobs from promisor remotes. No multiple URLs per remote, negotiation or missing-tree retrieval. Recursive check, on-demand and only inspect outgoing gitlinks and preflight child pushes. `--no-recurse-submodules` overrides configuration. Separate receiving servers do not form a single atomic transaction. |
| `quiltimport` | partly | Series in `patches/` or configured paths, `-n`, `--author`, `--patches`, `--series`, `--keep-non-patch`. Regular mail patches with default strip or `-p1`, existing HEAD and root worktree. No interactive author prompt, custom strip levels, sparse index, signed commits or recovery directory on failure. |
| `range-diff` | partly | Two ranges (including `^!` and `^-n`), symmetric range or base and two tips, paired text patches, default and selected notes, context, creation factor, side selection and summary. Pathspecs, first-parent merge patches, color, dual-color and `--stat`. No duplicate fanout notes, binary diffs or large unmatched sets. |
| `read-tree` | partly | Single tree, empty, index merges of up to three trees and two-tree worktree updates. No --prefix, multi-tree --reset or dry-run worktree updates. Without `-i` or `-u`, single-tree `-m` refuses replacements needing worktree verification; two- and three-tree `-m` verify replaced tracked paths when absent or stat-clean (including racy files without conversion). No sparse or recursive worktree verification, special flags or gitlink replacement in that mode. Recursive worktree updates with `-u` follow active gitlinks as for `switch`; `--no-recurse-submodules` overrides configuration. Sparse `-mu` can reapply changed patterns to clean paths in a full index matching the requested tree. No three-tree worktree update, collapsed sparse update, recursive sparse update or sparse update replacing staged paths. |
| `rebase` | partly | Linear replay with implicit tracking upstream, explicit branch or detached target, patch equivalence and empty policies, root reordering and rewording, rescheduled obstructed picks, ort/recursive strategy options, interactive noop/pick/edit/drop/break/exec/fixup (-c/-C)/reword/squash, exec reload and fast-forward recovery, staged edit amendments, multi-commit squash/fixup with one editor, initial fold conflict recovery, verbose diffstats, skipped and folded post-rewrite mappings, rerere-aware abort/skip, abort from a temporary branch, autosquash, update-refs, autostash, single fork/join with label/reset/merge (-c/-C), linear tail and conflict recovery on either branch; no nested merges or apply backend start |
| `receive-pack` | out of scope |  |
| `reflog` | partly | Show (including `--all` without linked worktrees, `--branches`, message grep and path filtering), list, exists, write, drop, delete by ordinal or absolute date, and expire including reachability, rewrite, updateref and `--stale-fix`. Refuses explicit cross-worktree expiry. Expiry accepts fixed-length compound durations (seconds through weeks); refuses compound cutoffs before the epoch. No arbitrary date expressions or full log options. |
| `refs` | partly | List (same formats and stdin patterns as `for-each-ref`), exists, create, update, delete, rename, optimize, verify and migrate. Repository discovery refuses alternate backend URIs in `extensions.refStorage`, `GIT_REF_STORAGE_FORMAT` or `GIT_REFERENCE_BACKEND` and conflicting environment overrides before accessing refs. Alternate roots require separate storage and worktree lock routing; falling back to the local store could overwrite unrelated refs. The same limitation applies to initialization, clone and migration with a storage payload. No custom fsck severity or migration with linked worktrees, shared modes or transaction hooks. |
| `remote` | partly | List, get-url, set-url, add (including -f and mirror mappings), remove, update (including remote groups), set-head (explicit, auto, delete), rename including unborn remote HEAD. No migration from legacy remote files or edits across shared or custom tracking mappings. |
| `remote-ext` | partly | Explicit capabilities/connect, service expansion and initial git request. No remote debugging trace. |
| `remote-fd` | refused | No transport over caller-supplied file descriptors. |
| `remote-ftp` | out of scope |  |
| `remote-ftps` | out of scope |  |
| `remote-http` | partly | Standalone `remote-http URL` offers HTTP or HTTPS `get` only: the same URL, new filename in the current directory, up to 1 GiB. No general remote-helper transport. `clone`, `fetch`, `ls-remote`, `push` and protocol v2 `remote-object-info` use the sibling `fori-http` for smart plain HTTP. Build the sibling with `-p fori-net --features plain-http --bin fori-http`; HTTP is refused without it. Discovery and fetch support v0/v1/v2; receive-pack uses v0/v1 even with v2 configured. HTTP/1.1 keep-alive, redirects, Basic (including helpers and askpass), helper-provided Bearer and stateful token continuation, HTTP proxies, cookie files, extra headers, `http.postBuffer` and low-speed settings. No automatic Expect handshake for Basic. `clone`, `fetch`, `ls-remote` and `push` also support [HTTPS](BUILD.md#https-settings) through the additional `fori-tls` sibling. System trust by default, PEM roots and client identity, TLS 1.2/1.3 and HTTP CONNECT. No downgrade, encrypted keys, TLS proxies or SOCKS over TLS. No dumb HTTP, WebDAV, HTTP/2, Digest, Negotiate, NTLM, SOCKS5, packfile URIs, custom service or address-family selection. Cross-origin discovery drops origin headers and credentials; cross-origin POST redirects are refused. HTTP request bodies and aggregate non-pack response metadata limited to 64 MiB each; incoming packs stream separately. `http.curloptResolve` supports a numeric address per host:port. No URL queries or fragments, wildcard/multiple-address resolution or unrecognized `http.*` settings. URLs, helper fields and credential challenges are limited to 64 KiB each. At most 128 extra headers; no Host, Content-Length, Transfer-Encoding or Proxy-Authorization overrides. Plain HTTP proxies without a path (Basic proxy auth) or `socks4://localhost/path` (Unix socket, IPv4, no auth), HTTP/1.1, and proactive auth none/auto/basic; no empty auth. Cookie paths cannot be `-` or start with `~`; jars are limited to 1 MiB and 1024 entries. Object-info requires v2 and an advertising server, with at most 10000 full OIDs. No `--negotiate-only` over HTTP. Single `--shallow-since` or `--shallow-exclude` supported. |
| `remote-https` | refused | No standalone `remote-https` command. For HTTPS transport see `remote-http`. |
| `repack` | partly | Incremental, all, loosen, geometric, cruft, `--keep-pack`, MIDX and pack bitmap replacement. Bitmap selection uses commit dates, merge windows and `pack.preferBitmapTips` namespaces; closures are computed in batches of 64, reusing a remapped old closure only after proving it on the new graph. Retirement checks v2 pack and index digests, entry CRCs, headers and bases, installed producer receipts and selected IDs. V1 and sources being loosened receive full object verification. Full `-ad` includes verified `.tmp-<number>-<checksum>` pairs but leaves `.tmp-<number>-pack-*` publication files alone. Unindexed packs prevent follow-up loose expiration. No named exclusions with geometric, shallow repositories, promisor repacks or size limits. |
| `replace` | partly | List (pattern, short/medium/long), set, force, delete one revision or multiple distinct full object IDs, and graft. Grafting retains mergetags only when their tagged objects are still named parents. No edit, convert-graft-file, symbolic writes or custom base outside refs/ directories. |
| `replay` | partly | In-core --onto, --advance, --revert, --contained, --ref, --ref-action, --linearize with revisions, two-dot ranges, exclusions and ^!. No additional revision options, encoded commits, custom merge drivers, renormalization or replay of merge commits without --linearize. |
| `repo` | partly | Info keys, all, selected keys, lines and nul. Structure table/lines/nul, immediate progress. No structure for shallow, partial or replacement history; delayed progress and tie ordering across paths incomplete. |
| `request-pull` | partly | Commit and tag requests, local:remote, advertised object checks, branch descriptions, shortlog, diffstat and -p. Same revision, remote, shortlog and diff limits as native drivers; no non-UTF-8 commit encodings. |
| `rerere` | partly | Record on commit, stash conflict recording and reuse, autoupdate, status, remaining, forget, clear, lock timeout and gc (day counts, N.days.ago, now, never). Diff and replay through text or configured low-level merge drivers. No attribute pathspecs, binary or union replay. |
| `reset` | partly | Soft, mixed, hard, keep, merge and path resets. --pathspec-from-file and --pathspec-file-nul up to 64 MiB. `-p` for regular text against HEAD or a specified tree. Sparse reset with skip bits and sparse-index conversion, hard reset of an unborn worktree, cleanup of cherry-pick/revert heads and completed standard sequencer journals. Recursive hard, merge and keep resets preflight active child worktrees before publication. Hard reset reapplies sparsity to materialized tracked leaves with unchanged tree entries. A full reset saves the merge autostash. No null object IDs, changed materialized excluded files, custom or oversized journals, unmerged sparse index or recursive stash reset. |
| `restore` | partly | Worktree, staged, source, ours and theirs. `-p` for regular text from the index. Existing gitlink directories stay in place unless recursion requests a child worktree update. In-cone restores skip absent excluded entries. No changed collapsed source directories, sparse-index additions or conflicts, materialized skipped entries, recursive sparse restore, null object IDs, populated gitlink-to-directory replacement, recursive filters or attribute pathspecs. |
| `rev-list` | partly | --bisect, --bisect-vars and --bisect-all without paths or other output features. Orders, ranges, limits, counts, sides, path simplification, glob paths, objects (including explicit tree/blob tips), --stdin with pseudo-options and paths after --, --no-walk with paths in default order and full quiet connectivity. `--children` for ordinary forward commit walks without path filtering or rewritten ancestry; --header and --parents without combined object walks; --parents refuses paths, shallow history, grafts and --simplify-merges. `--missing=allow-any/print/print-info`, `--quiet` and `--missing-only` for unfiltered default-order object walks without paths, counts or sides. With --objects --filter-provided-objects: one blob:none, blob:limit or object:type filter. Incremental connectivity for commit ranges; quiet full, incremental and auto (default cutoff 1000 or decimal `auto=N`) checks accept `--exclude-promisor-objects` only without configured promisors or marked packs. No combined filters, exempt tips or filtered stdin. |
| `rev-parse` | partly | Layout, standalone environment, --shared-index-path and gitdir queries, shell quoting, verification, typed abbreviation resolution and --disambiguate, symbolic refs, index and tree paths (including `--revs-only` for one tree:path), ancestry, ranges, upstream, push and message searches. Numeric, timestamp and simple relative reflog selectors; incomplete approxidate and option coverage. |
| `revert` | partly | Single commits, ranges, ort/recursive with -Xours/theirs/no-renames and recovery with named todo locks; no signing |
| `rm` | partly | Literal and wildcard paths, recursive, cached, dry run, force and resolving a missing conflicted file by removal. --sparse supports excluded paths and whole collapsed directories. Without --sparse, skip-worktree entries and paths outside the active sparse patterns remain protected even with -f. Excluded pathspecs report sparse advice or honor --ignore-unmatch. Mixed selections update only included paths unless --sparse is set. Forced removal also supports populated regular-file conflicts outside sparse indexes. Mixed gitlink conflicts and unforced populated file conflicts refused. |
| `send-email` | out of scope |  |
| `send-pack` | partly | Local and SSH, --stdin, --helper-status, atomic, thin packs. Receive reports distinguish unpack failure from per-ref rejection. No stateless RPC. |
| `sh-i18n--envsubst` | partly | Lists ASCII variable references and streams allowlisted substitutions. No unrestricted expansion, as upstream. |
| `shell` | out of scope |  |
| `shortlog` | partly | Author/committer, summary, format, `-w` with tab stops and Unicode column widths, and stdin (including .mailmap outside a repository). No trailer or custom format grouping; indentation limited to 16384 columns. |
| `show` | partly | Single object or ordered list of commits, blob, tree, nested tags, notes, log formats and two-parent combined patches. No mixed-object list, pickaxe or octopus combined patch. |
| `show-branch` | partly | Up to 26 named revisions, local/remote enumeration, --list, --merge-base, --topics, --sparse, --no-name, --more, date/topological order and explicit color. Supports --independent, --current and -g/--reflog[=count[,index]]. No reflog date base, glob expansion or abbreviated object names. |
| `show-index` | partly | v1 and v2; no abbreviated --object-format |
| `show-ref` | partly | Selection, peeling, verification, exists, abbreviation and exclude-existing. No combined short flags. |
| `sparse-checkout` | partly | Init, set, add, disable, list, check-rules, reapply; cone clean (-n/-f/-v) for entirely skipped directories without tracked files on disk or nested repositories; cone sparse-index conversion on stored trees. Preserves full-index conflicts and populated submodules. No fetching missing promised blobs, non-cone sparse index, collapsed conflicts, gitlink directory creation/removal, absent or skipped intent entries, assume-valid edits or linked worktree migration. Reapply retains present intent-to-add entries as dirty. Sparse conversion refuses split/monitor/untracked/undo extensions, empty subtrees, depth >=100 and expansions over 256 MiB of logical path budget. |
| `stage` | partly | Same as `add` |
| `stash` | partly | Push, staged, untracked, all, keep-index, paths, list (count, `%gd`, `-p`, `--cc`), show (including `-u`, `--only-untracked`, `stash.show*` defaults), apply, pop, drop, clear, branch, create, store, export and import. `-p` for regular text, including staged content changes and `--no-keep-index`; no staged additions, deletions or mode changes in patch mode. Push accepts --pathspec-from-file and --pathspec-file-nul up to 64 MiB. No temporary-index hooks. Sparse stash apply handles dirty overwrite refusal with an unchanged full index only; no sparse stash publication. |
| `status` | partly | Long, short, porcelain v1/v2, rename detection, tracking, stash, gitlinks, traditional ignored files and columns. Verbose patches and non-attribute pathspecs. Long merge, rebase, am, bisect, cherry-pick and revert progress with todo summaries; unusual mixed operation states limited. No materialized sparse directories or split-index monitor reuse. |
| `stripspace` | partly | Strip, strip-comments and comment-lines; option parser limited to full spellings and short options. |
| `submodule` | partly | Add existing child repositories at top level, including --name, branch and force, or clone an explicitly permitted local repository (bare or worktree) at its default branch or a named local branch with origin tracking. Add and update accept `--ref-storage-format` for fresh clones. No index overlap, active path configuration, ignored paths without force, converted or modified manifest. Recursive foreach, status and sync (default layout, depth 32), active paths, init, top-level set-branch/set-url. Summary with --cached, --files, --for-status, limits, type changes and revisions; no modified replacement blobs or encoded subjects. Deinit supports absorbed flat tracked regular files and empty directories; no implicit absorption, untracked, nested or special paths. Absorbgitdirs migrates embedded leaf repositories under ordinary or already absorbed parents; no linked, shared or embedded nested layouts. Update registers already-current populated paths, checks out one gitlink or --remote tracking ref (including --no-fetch), or clones fresh local bare or worktree sources (explicit file permission, --init --recursive for nested clones, no attribute conversion). Fresh clones check out the pinned commit even for merge/rebase strategies; populated children already at the pinned commit need no merge or rebase unless forced; --init --filter supports blob:none and blob:limit (local clones record the filter but copy all objects). Update --jobs and submodule.fetchJobs limit concurrent source inspections (up to 32); publication is serial. Up to 32 populated children can fetch missing commits or --remote tips with transport permission; all sibling fetches and checkouts are preflighted before publication in index order. Supports --force for a fetched checkout. Non-recursive reconnect requires a retained gitdir with the target present, an empty or absent worktree, standard storage and no operation in progress. No recursive, shallow, partial, obstructed or filtered fetch transitions, simultaneous registration and existing checkout, merge/rebase in populated children requiring a transition or arbitrary recursive updates. Status reports conflicted gitlinks once per path. No updates to unmerged entries, attribute or magic selection, or other operations. |
| `submodule--helper` | partly | As submodule add, init/status, summary, sync, update, deinit, absorbgitdirs, foreach, set-branch and set-url, plus mapped fresh local clone without checkout, default gitdir and populated get-default-remote lookup through mapped children (depth 32); no URL rewriting or other operations. |
| `svn` | out of scope |  |
| `switch` | partly | Branches, creation, detach, orphan, tracking, discard and merge. Sparse branches with consistent skip bits, including collapsed indexes. Recursive checkout preflights active child trees before updating detached HEADs, including retained and removed worktrees. No sparse merge/orphan, materialized excluded files, recursive sparse/partial/filtered checkout, recursive orphan/merge, or replacement of populated gitlinks by files or directories. |
| `symbolic-ref` | partly | Read, shorten, set and delete symbolic refs. Refuses writes to unrecognized one-level names such as `TEST_SYMREF`: arbitrary files at repository root are not safe reference destinations. No combined short options. |
| `tag` | partly | Create, delete, list, sign and verify with configured OpenPGP, SSH or X.509 programs. Attached -m and -F values and -a/-f prefixes supported. Plain listing supports `--column`, `column.ui` and `column.tag`; formatted or sorted column output is refused because it uses a different renderer. Honors `gpg.minTrustLevel`; no signed-tag editor reuse. |
| `unpack-file` | partly | Single blob; command help pending |
| `unpack-objects` | partly | Verification including strict .gitmodules, temporary --shallow-file boundaries, dry-run and loose install; no recovery mode. |
| `update-index` | partly | Index-info, cacheinfo, stdin, refresh (including --ignore-submodules), force-remove, chmod on regular paths, flags, index version, resolve-undo and cache toggles. Split-index reads, --split-index, --no-split-index, shared-base replacement thresholds and expiry. Split with sparse directories or FSMN, combined split and refresh/again, and edits requiring sparse expansion are refused. Mixed operations limited. |
| `update-ref` | partly | Update, delete, compare-and-swap, quoted and NUL stdin, explicit start/prepare/commit/abort with streaming replies. No batch updates. Refuses `core.preferSymlinkRefs=true` before consuming input: the files writer only stages textual symrefs under the reference lock. Refuses foreign worktree reftable updates: the upstream qualified key can become invisible on lookup, and stripping its prefix would change stored bytes. Unsupported names in a running stdin transaction fail rather than replaying consumed input. |
| `update-server-info` | partly | Honors sharedRepository permissions; ordering of newly discovered packs may differ |
| `upload-archive` | out of scope |  |
| `upload-archive--writer` | out of scope |  |
| `upload-pack` | out of scope |  |
| `url-parse` | partly | Component extraction and validation of ASCII URLs, including scp forms. Percent escapes, non-ASCII and characters requiring escaping unsupported. |
| `var` | partly | Author and committer identities, editor, pager, paths and listing; installation-specific defaults may differ. |
| `verify-commit` | partly | Verbose payload, raw provider status and `gpg.minTrustLevel`. Verifies replacement contents when replacement refs are enabled. No built-in key management. |
| `verify-pack` | partly | Pack, index and reverse index checks, verbose, stats and explicit hash format. No abbreviated long options. |
| `verify-tag` | partly | `--format` and `tag -v --format` render tag, refname, object, type, objectname and objecttype from the verified object only. Other atoms requiring separate lookups are refused before verification. Supports raw provider status and `gpg.minTrustLevel`. |
| `version` | partly | --build-options reports fori's backends and sizes, not the installed Git's. Does not advertise fsmonitor--daemon (watcher client only). |
| `web--browse` | partly | Configured custom commands and explicit paths for synchronous Unix browsers. No automatic discovery, background or platform-specific launchers. |
| `whatchanged` | partly | Requires --i-still-use-this as upstream. Same limits as log; alias override refused |
| `worktree` | partly | Add, list (human, verbose and porcelain), lock, unlock, remove, prune, move and repair, including relative links and explicitly identified copies. Add inherits sparse patterns and configuration, including collapsed indexes. No sparse orphan, missing or nonregular sparse patterns, split plus collapsed indexes or repair of unrelated registrations. |
| `write-tree` | partly | Cache tree and prefix. No missing-ok or ignore-cache-tree. |
