//! `git add`. Ported from builtin/add.c, which carries the notice "Copyright
//! (C) 2006 Linus Torvalds".

use crate::add_interactive::run_add_i;
use crate::add_patch::{AddPMode, InteractiveOptions, run_add_p};
use crate::advice::{Advice, advise_on_updating_sparse_paths};
use crate::apply::{APPLY_OPT_RECOUNT, ApplyState};
use crate::color::{GitColorbool, git_color_config};
use crate::config::{git_config_bool, repo_config};
use crate::diff::{DIFF_FORMAT_PATCH, DiffFile, git_diff_basic_config};
use crate::diff_lib::run_diff_files;
use crate::dir::*;
use crate::editor::launch_editor;
use crate::environment::git_default_config;
use crate::lockfile::{LOCK_DIE_ON_ERROR, LockFile};
use crate::merge_ll::has_conflict_markers;
use crate::object::{S_IFLNK, S_IFMT, S_IFREG};
use crate::odb::transaction::odb_transaction_commit_and_finalize_or_die;
use crate::parse_options::*;
use crate::parse_options_cb::*;
use crate::path::{file_exists, repo_git_path};
use crate::pathspec::*;
use crate::read_cache::*;
use crate::repository::{Repository, the_repository};
use crate::revision::{RevInfo, setup_revisions};
use crate::stdio;
use crate::submodule::{die_in_unpopulated_submodule, die_path_inside_submodule};
use crate::usage::{b, errno};
use crate::wrapper::{lstat, s_isreg, stat, unlink, xfopen_write};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const USAGE: &[&str] = &["git add [<options>] [--] <pathspec>..."];

/// The options that the helpers need.
struct Add {
    repo: &'static Repository,
    include_sparse: bool,
    ignore_add_errors: bool,
    warn_on_embedded_repo: bool,
    adviced_on_embedded_repo: bool,
}

impl Add {
    fn outside_of_sparse_checkout(&self, index: &IndexState, ce: &CacheEntry) -> bool {
        !self.include_sparse && (ce.skip_worktree() || !path_in_sparse_checkout(ce.name(), index))
    }

    fn chmod_pathspec(&self, pathspec: &Pathspec, flip: u8, show_only: bool) -> i32 {
        let index = self.repo.index();
        let mut ret = 0;
        for ce in (0..index.nr()).map(|i| index.ce(i)) {
            if self.outside_of_sparse_checkout(&index, &ce) || ce_path_match(&index, &ce, pathspec, None) == 0 {
                continue;
            }
            let err = match show_only {
                false => index.chmod_entry(&ce, flip),
                true if ce.mode() & S_IFMT == S_IFREG => 0,
                true => -1,
            };
            if err < 0 {
                ret = error!("cannot chmod {}x '{}'", char::from(flip), b(ce.name()));
            }
        }
        ret
    }

    fn renormalize_tracked_files(&self, pathspec: &Pathspec, flags: u32) -> i32 {
        let index = self.repo.index();
        let mut ret = 0;
        for ce in (0..index.nr()).map(|i| index.ce(i)) {
            if self.outside_of_sparse_checkout(&index, &ce) {
                continue;
            }
            if ce.stage() != 0 {
                continue; // do not touch unmerged paths
            }
            if !matches!(ce.mode() & S_IFMT, S_IFREG | S_IFLNK) {
                continue; // do not touch non blobs
            }
            if ce_path_match(&index, &ce, pathspec, None) != 0 {
                // C returns -1 for a file that cannot be added, and that is the exit status.
                ret |= -i32::from(!index.add_file_to_index(ce.name(), flags | ADD_CACHE_RENORMALIZE));
            }
        }
        ret
    }

    fn check_embedded_repo(&mut self, path: &[u8]) {
        if !self.warn_on_embedded_repo {
            return;
        }
        // Drop trailing slash for aesthetics
        let Some(name) = path.strip_suffix(b"/") else { return };

        warning!("adding embedded git repository: {}", b(name));
        if !self.adviced_on_embedded_repo {
            crate::advise_if_enabled!(
                Advice::AddEmbeddedRepo,
                // Upstream does not translate this one, although it is marked by N_().
                raw "You've added another git repository inside your current repository.\n\
                 Clones of the outer repository will not contain the contents of\n\
                 the embedded repository and will not know how to obtain it.\n\
                 If you meant to add a submodule, use:\n\
                 \n\
                 \tgit submodule add <url> {}\n\
                 \n\
                 If you added this path by mistake, you can remove it from the\n\
                 index with:\n\
                 \n\
                 \tgit rm --cached {}\n\
                 \n\
                 See \"git help submodule\" for more information.",
                b(name),
                b(name)
            );
            self.adviced_on_embedded_repo = true;
        }
    }

    fn add_files(&mut self, dir: &DirStruct, flags: u32) -> bool {
        let index = self.repo.index();
        let mut ok = true;
        if !dir.ignored.is_empty() {
            eprintf!(_("The following paths are ignored by one of your .gitignore files:\n"));
            for name in &dir.ignored {
                eprintf!("{}\n", b(name));
            }
            crate::advise_if_enabled!(Advice::AddIgnoredFile, "Use -f if you really want to add them.");
            ok = false;
        }

        let mut matched_sparse_paths = Vec::new();
        for name in &dir.entries {
            if !self.include_sparse && !path_in_sparse_checkout(name, &index) {
                matched_sparse_paths.push(name.clone());
                continue;
            }
            if index.add_file_to_index(name, flags) {
                self.check_embedded_repo(name);
            } else {
                if !self.ignore_add_errors {
                    die!("adding files failed");
                }
                ok = false;
            }
        }

        if !matched_sparse_paths.is_empty() {
            advise_on_updating_sparse_paths(&matched_sparse_paths);
            ok = false;
        }
        ok
    }
}

/// Drops the entries that do not match; returns which items were seen.
fn prune_directory(index: &IndexState, dir: &mut DirStruct, pathspec: &Pathspec, prefix: usize) -> Vec<u8> {
    let mut seen = vec![0; pathspec.nr()];
    dir.entries.retain(|entry| dir_path_match(index, entry, pathspec, prefix, Some(&mut seen)) != 0);
    add_pathspec_matches_against_index(pathspec, index, &mut seen, PsSkipWorktreeAction::Ignore);
    seen
}

fn refresh(index: &IndexState, verbose: bool, pathspec: &Pathspec) -> bool {
    let flags = REFRESH_IGNORE_SKIP_WORKTREE | if verbose { REFRESH_IN_PORCELAIN } else { REFRESH_QUIET };
    let mut seen = vec![0; pathspec.nr()];
    let header_msg = tr!("Unstaged changes after refreshing the index:");
    index.refresh(flags, Some(pathspec), Some(&mut seen), Some(&header_msg.0));

    let mut skip_worktree_seen = None;
    let mut only_match_skip_worktree = Vec::new();
    for (i, item) in pathspec.items.iter().enumerate().filter(|(i, _)| seen[*i] == 0) {
        let skipped = skip_worktree_seen.get_or_insert_with(|| find_pathspecs_matching_skip_worktree(pathspec, index));
        if skipped[i] == 0 && path_in_sparse_checkout(&item.original, index) {
            die!("pathspec '{}' did not match any files", b(&item.original));
        }
        only_match_skip_worktree.push(item.original.clone());
    }

    if !only_match_skip_worktree.is_empty() {
        advise_on_updating_sparse_paths(&only_match_skip_worktree);
        return false;
    }
    true
}

pub fn interactive_add(
    repo: &'static Repository,
    args: &[Vec<u8>],
    prefix: Option<&[u8]>,
    patch: bool,
    interactive_opts: &InteractiveOptions,
) -> i32 {
    let flags = PATHSPEC_PREFER_FULL | PATHSPEC_SYMLINK_LEADING_PATH | PATHSPEC_PREFIX_ORIGIN;
    let pathspec = parse_pathspec(0, flags, prefix, args);
    let ret = if patch {
        run_add_p(repo, AddPMode::Add, interactive_opts, None, &pathspec, 0)
    } else {
        run_add_i(repo, &pathspec, interactive_opts)
    };
    i32::from(ret != 0)
}

fn edit_patch(repo: &'static Repository, args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>) -> i32 {
    let file = repo_git_path(repo, "ADD_EDIT.patch");

    repo_config(Some(repo), &mut |var, value, kvi| git_diff_basic_config(var, value, kvi));
    repo.read_index();

    let mut rev = RevInfo::new(repo, prefix);
    rev.diffopt.context = 7;

    setup_revisions(args, &mut rev, None);
    rev.diffopt.output_format = DIFF_FORMAT_PATCH;
    rev.diffopt.use_color = GitColorbool::Never;
    rev.diffopt.flags.ignore_dirty_submodules = true;
    rev.diffopt.file = DiffFile::Stream(Rc::new(RefCell::new(xfopen_write(&file, false))));
    rev.diffopt.close_file = true;
    run_diff_files(&mut rev, 0);

    if launch_editor(&file, None, &[]) != 0 {
        die!("editing patch failed");
    }

    let Some(st) = stat(&file) else { die_errno!("could not stat '{}'", b(&file)) };
    if st.st_size == 0 {
        die!("empty patch. aborted");
    }

    let Some(mut state) = ApplyState::new(repo, None) else { die!("could not initialize apply state") };
    state.cached = true;
    if !state.check_options(false) {
        die!("could not check apply state");
    }
    if state.apply_all_patches(std::slice::from_ref(&file), APPLY_OPT_RECOUNT) != 0 {
        die!("could not apply '{}'", b(&file));
    }

    unlink(&file);
    0
}

fn add_resolved_files(index: &IndexState, pathspec: &Pathspec, flags: u32) -> bool {
    let unmerged = (0..index.nr()).map(|i| index.ce(i)).filter(|ce| ce.stage() != 0);
    let matching = unmerged.filter(|ce| pathspec.nr() == 0 || ce_path_match(index, ce, pathspec, None) != 0);
    let mut unmerged_paths: Vec<Vec<u8>> = matching.map(|ce| ce.name().to_vec()).collect();
    unmerged_paths.dedup();

    let mut unresolved_paths = Vec::new();
    for path in &unmerged_paths {
        if lstat(path).is_some_and(|st| s_isreg(st.st_mode)) && has_conflict_markers(Some(index), path) {
            addf!(unresolved_paths, "\t{}\n", b(path));
        }
    }
    if !unresolved_paths.is_empty() {
        die!("the following paths still have conflict markers:\n{}", b(&unresolved_paths));
    }

    let mut ok = true;
    for path in &unmerged_paths {
        if lstat(path).is_none() {
            if errno() != libc::ENOENT {
                die_errno!("cannot lstat: '{}'", b(path));
            }
            index.remove_file_with_flags(path, flags);
        } else if !index.add_file_to_index(path, flags) {
            if flags & ADD_CACHE_IGNORE_ERRORS == 0 {
                die!("updating file '{}' failed", b(path));
            }
            ok = false;
        }
    }
    ok
}

pub fn cmd_add(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let repo = the_repository();
    let ignore_add_errors = Cell::new(false);
    repo_config(Some(repo), &mut |var, value, kvi| {
        if var == b"add.ignoreerrors" || var == b"add.ignore-errors" {
            ignore_add_errors.set(git_config_bool(var, value));
            return 0;
        }
        if git_color_config(var, value, git_config_bool) < 0 {
            return -1;
        }
        git_default_config(var, value, kvi)
    });

    let [show_only, add_interactive, patch_interactive, edit_interactive, take_worktree_changes, add_renormalize] =
        [const { Cell::new(false) }; 6];
    let [add_resolved, intent_to_add, refresh_only, ignore_missing, include_sparse, pathspec_file_nul] =
        [const { Cell::new(false) }; 6];
    let [warn_on_embedded_repo, auto_advance] = [const { Cell::new(true) }; 2];
    let [verbose, ignored_too] = [const { Cell::new(0) }; 2];
    let [context, interhunkcontext, addremove_explicit] = [const { Cell::new(-1) }; 3];
    let [chmod_arg, pathspec_from_file] = [const { RefCell::<OptString>::new(None) }; 2];
    let options = [
        opt_dry_run(&show_only, "dry run"),
        opt_verbose(&verbose, "be verbose"),
        opt_group(""),
        opt_bool(b'i', "interactive", &add_interactive, "interactive picking"),
        opt_bool(b'p', "patch", &patch_interactive, "select hunks interactively"),
        opt_bool(0, "auto-advance", &auto_advance, "auto advance to the next file when selecting hunks interactively"),
        opt_diff_unified(&context),
        opt_diff_interhunk_context(&interhunkcontext),
        opt_bool(b'e', "edit", &edit_interactive, "edit current diff and apply"),
        opt_force(&ignored_too, "allow adding otherwise ignored files", 0),
        opt_bool(b'u', "update", &take_worktree_changes, "update tracked files"),
        opt_bool(0, "renormalize", &add_renormalize, "renormalize EOL of tracked files (implies -u)"),
        opt_bool(0, "resolved", &add_resolved, "add conflict-resolved tracked files"),
        opt_bool(b'N', "intent-to-add", &intent_to_add, "record only the fact that the path will be added later"),
        opt_bool(b'A', "all", &addremove_explicit, "add changes from all tracked and untracked files"),
        opt_callback(
            0,
            "ignore-removal",
            "",
            "ignore paths removed in the working tree (same as --no-all)",
            |_, arg, unset| {
                bug_on_opt_arg(arg);
                // if we are told to ignore, we are not adding removals
                addremove_explicit.set(i32::from(unset));
                0
            },
        )
        .flags(PARSE_OPT_NOARG),
        opt_bool(0, "refresh", &refresh_only, "don't add, only refresh the index"),
        opt_bool(0, "ignore-errors", &ignore_add_errors, "just skip files which cannot be added because of errors"),
        opt_bool(0, "ignore-missing", &ignore_missing, "check if - even missing - files are ignored in dry run"),
        opt_bool(0, "sparse", &include_sparse, "allow updating entries outside of the sparse-checkout cone"),
        opt_string(0, "chmod", &chmod_arg, "(+|-)x", "override the executable bit of the listed files"),
        opt_hidden_bool(0, "warn-embedded-repo", &warn_on_embedded_repo, "warn when adding an embedded repository"),
        opt_pathspec_from_file(&pathspec_from_file),
        opt_pathspec_file_nul(&pathspec_file_nul),
    ];
    parse_options(&mut args, prefix, &options, USAGE, PARSE_OPT_KEEP_ARGV0);

    repo.settings_mut().command_requires_full_index = false;

    if context.get() < -1 {
        die!("'{}' cannot be negative", "--unified");
    }
    if interhunkcontext.get() < -1 {
        die!("'{}' cannot be negative", "--inter-hunk-context");
    }

    let (show_only, refresh_only) = (show_only.get(), refresh_only.get());
    let pathspec_from_file = pathspec_from_file.borrow();
    if patch_interactive.get() || add_interactive.get() {
        if show_only {
            die!("options '{}' and '{}' cannot be used together", "--dry-run", "--interactive/--patch");
        }
        if pathspec_from_file.is_some() {
            die!("options '{}' and '{}' cannot be used together", "--pathspec-from-file", "--interactive/--patch");
        }
        let opts = InteractiveOptions {
            context: context.get(),
            interhunkcontext: interhunkcontext.get(),
            auto_advance: auto_advance.get(),
        };
        // Not returned: a write that failed, e.g. to a pager that ended early, is not an error here.
        stdio::exit(interactive_add(repo, &args[1..], prefix, patch_interactive.get(), &opts));
    }
    for (given, name) in [
        (context.get() != -1, "--unified"),
        (interhunkcontext.get() != -1, "--inter-hunk-context"),
        (!auto_advance.get(), "--no-auto-advance"),
    ] {
        if given {
            die!("the option '{}' requires '{}'", name, "--interactive/--patch");
        }
    }

    if edit_interactive.get() {
        if pathspec_from_file.is_some() {
            die!("options '{}' and '{}' cannot be used together", "--pathspec-from-file", "--edit");
        }
        return edit_patch(repo, args, prefix);
    }
    args.remove(0);

    let (take_worktree_changes, add_resolved) = (take_worktree_changes.get(), add_resolved.get());
    let (addremove_explicit, ignore_add_errors) = (addremove_explicit.get(), ignore_add_errors.get());
    let mut addremove = match addremove_explicit {
        0.. => addremove_explicit != 0,
        _ => !take_worktree_changes, // "-u" was given but not "-A"
    };

    die_for_incompatible_opts(&[
        (take_worktree_changes, "-u/--update"),
        (addremove_explicit > 0, "-A/--all"),
        (add_resolved, "--resolved"),
    ]);

    if !show_only && ignore_missing.get() {
        die!("the option '{}' requires '{}'", "--ignore-missing", "--dry-run");
    }

    let chmod_flip = chmod_arg.borrow().as_deref().map(|arg| match arg {
        [flip @ (b'-' | b'+'), b'x'] => *flip,
        _ => die!("--chmod param '{}' must be either -x or +x", b(arg)),
    });

    let add_new_files = !take_worktree_changes && !refresh_only && !add_renormalize.get() && !add_resolved;
    let require_pathspec = !(take_worktree_changes || addremove_explicit > 0 || add_resolved);

    let mut lock_file = LockFile::new();
    repo.hold_locked_index(&mut lock_file, LOCK_DIE_ON_ERROR);

    // Check the "pathspec '%s' did not match any files" block
    // below before enabling new magic.
    let pathspec_flags = PATHSPEC_PREFER_FULL | PATHSPEC_SYMLINK_LEADING_PATH;
    let mut pathspec = parse_pathspec(0, pathspec_flags, prefix, &args);
    if let Some(file) = &*pathspec_from_file {
        if pathspec.nr() != 0 {
            die!("'{}' and pathspec arguments cannot be used together", "--pathspec-from-file");
        }
        pathspec = parse_pathspec_file(0, pathspec_flags, prefix, file, pathspec_file_nul.get());
    } else if pathspec_file_nul.get() {
        die!("the option '{}' requires '{}'", "--pathspec-file-nul", "--pathspec-from-file");
    }

    if require_pathspec && pathspec.nr() == 0 {
        eprintf!(_("Nothing specified, nothing added.\n"));
        crate::advise_if_enabled!(Advice::AddEmptyPathspec, "Maybe you wanted to say 'git add .'?");
        lock_file.rollback();
        return 0;
    }

    if !take_worktree_changes && !add_resolved && addremove_explicit < 0 && pathspec.nr() != 0 {
        // Turn "git add pathspec..." to "git add -A pathspec..."
        addremove = true;
    }

    let flag = |set, flag| if set { flag } else { 0 };
    let flags = flag(verbose.get() != 0, ADD_CACHE_VERBOSE)
        | flag(show_only, ADD_CACHE_PRETEND)
        | flag(intent_to_add.get(), ADD_CACHE_INTENT)
        | flag(ignore_add_errors, ADD_CACHE_IGNORE_ERRORS)
        | flag(!(addremove || take_worktree_changes), ADD_CACHE_IGNORE_REMOVAL);

    repo.read_index_preload(Some(&pathspec), 0);
    let index = repo.index();

    die_in_unpopulated_submodule(&index, prefix);
    die_path_inside_submodule(&index, &pathspec);

    let mut dir = DirStruct::default();
    let mut seen = None;
    if add_new_files {
        // Set up the default git porcelain excludes
        if ignored_too.get() == 0 {
            dir.flags |= DIR_COLLECT_IGNORED;
            dir.setup_standard_excludes();
        }

        // This picks up the paths that are not tracked
        let baselen = fill_directory(&mut dir, &index, &pathspec);
        if pathspec.nr() != 0 {
            seen = Some(prune_directory(&index, &mut dir, &pathspec, baselen));
        }
    }

    let mut exit_status = 0;
    if refresh_only {
        exit_status = i32::from(!refresh(&index, verbose.get() != 0, &pathspec));
    } else {
        if pathspec.nr() != 0 {
            let seen = seen.unwrap_or_else(|| {
                find_pathspecs_matching_against_index(&pathspec, &index, PsSkipWorktreeAction::Ignore)
            });

            // file_exists() assumes exact match
            pathspec.guard(
                PATHSPEC_FROMTOP | PATHSPEC_LITERAL | PATHSPEC_GLOB | PATHSPEC_ICASE | PATHSPEC_EXCLUDE | PATHSPEC_ATTR,
            );

            let mut skip_worktree_seen = None;
            let mut only_match_skip_worktree = Vec::new();
            for (i, item) in pathspec.items.iter().enumerate() {
                if item.magic & PATHSPEC_EXCLUDE != 0 || seen[i] != 0 {
                    continue;
                }
                if !include_sparse.get()
                    && skip_worktree_seen
                        .get_or_insert_with(|| find_pathspecs_matching_skip_worktree(&pathspec, &index))[i]
                        != 0
                {
                    only_match_skip_worktree.push(item.original.clone());
                    continue;
                }

                // Don't complain at 'git add .' on empty repo
                let path = &item.match_;
                if path.is_empty() || item.magic & (PATHSPEC_GLOB | PATHSPEC_ICASE) == 0 && file_exists(path) {
                    continue;
                }
                if !ignore_missing.get() {
                    die!("pathspec '{}' did not match any files", b(&item.original));
                }
                if dir.is_excluded(&index, path, &mut { libc::DT_UNKNOWN }) {
                    dir.add_ignored(&index, path);
                }
            }

            if !only_match_skip_worktree.is_empty() {
                advise_on_updating_sparse_paths(&only_match_skip_worktree);
                exit_status = 1;
            }
        }

        let transaction = repo.objects().transaction_begin_or_die(0);
        let mut add = Add {
            repo,
            include_sparse: include_sparse.get(),
            ignore_add_errors,
            warn_on_embedded_repo: warn_on_embedded_repo.get(),
            adviced_on_embedded_repo: false,
        };

        let mut ps_matched = vec![0; pathspec.nr()];
        exit_status |= if add_resolved {
            i32::from(!add_resolved_files(&index, &pathspec, flags))
        } else if add_renormalize.get() {
            add.renormalize_tracked_files(&pathspec, flags)
        } else {
            i32::from(add_files_to_cache(
                repo,
                prefix,
                Some(&pathspec),
                Some(&mut ps_matched),
                add.include_sparse,
                flags,
                ignored_too.get() != 0,
            ))
        };

        if take_worktree_changes
            && !add_renormalize.get()
            && !ignore_add_errors
            && report_path_error(&ps_matched, &pathspec) != 0
        {
            stdio::exit(128);
        }

        if add_new_files {
            exit_status |= i32::from(!add.add_files(&dir, flags));
        }

        if let Some(flip) = chmod_flip.filter(|_| pathspec.nr() != 0) {
            exit_status |= add.chmod_pathspec(&pathspec, flip, show_only);
        }
        odb_transaction_commit_and_finalize_or_die(Some(transaction));
    }

    if !index.write_locked(&mut lock_file, COMMIT_LOCK | SKIP_IF_UNCHANGED) {
        die!("unable to write new index file");
    }
    exit_status
}
