//! `git rm`. Ported from builtin/rm.c, which carries the notice "Copyright (C)
//! Linus Torvalds 2006".

use crate::advice::{Advice, advice_enabled, advise_on_updating_sparse_paths};
use crate::cache_entry::CeRef;
use crate::config::repo_config;
use crate::dir::{
    MATCHED_RECURSIVELY, REMOVE_DIR_PURGE_ORIGINAL_CWD, is_empty_dir, path_in_sparse_checkout, remove_dir_recursively,
    remove_path,
};
use crate::environment::git_default_config;
use crate::gettext::Translated;
use crate::hash::ObjectId;
use crate::lockfile::{LOCK_DIE_ON_ERROR, LockFile};
use crate::object::{create_ce_mode, s_isgitlink};
use crate::object_name::repo_get_oid;
use crate::parse_options::*;
use crate::parse_options_cb::*;
use crate::path::file_exists;
use crate::pathspec::*;
use crate::read_cache::{COMMIT_LOCK, REFRESH_QUIET, REFRESH_UNMERGED, SKIP_IF_UNCHANGED};
use crate::repository::{Repository, the_repository};
use crate::setup::setup_work_tree;
use crate::stdio;
use crate::submodule::*;
use crate::tree_walk::get_tree_entry;
use crate::usage::{b, errno};
use crate::wrapper::{is_missing_file_error, lstat, s_isdir};
use std::cell::{Cell, RefCell};

const USAGE: &[&str] = &["git rm [-f | --force] [-n] [-r] [--cached] [--ignore-unmatch]\n       \
     [--quiet] [--pathspec-from-file=<file> [--pathspec-file-nul]]\n       \
     [--] [<pathspec>...]"];

struct Entry {
    name: Vec<u8>,
    is_submodule: bool,
}

/// The entry of `path`, or that of our side if there are conflicts.
fn get_entry(repo: &'static Repository, path: &[u8]) -> Option<(CeRef, bool)> {
    let index = repo.index();
    match index.name_pos(path) {
        Ok(pos) => Some((index.ce(pos), true)),
        Err(pos) => (pos..index.nr())
            .map(|pos| index.ce(pos))
            .take_while(|ce| ce.name() == path)
            .find(|ce| ce.stage() == 2)
            .map(|ce| (ce, false)),
    }
}

/// Returns whether there was an error.
fn print_error_files(files_list: &[&[u8]], main_msg: Translated, hints_msg: Translated) -> bool {
    if files_list.is_empty() {
        return false;
    }
    let mut err_msg = main_msg.0;
    for file in files_list {
        addf!(err_msg, "\n    {}", b(file));
    }
    if advice_enabled(Advice::RmHints) {
        err_msg.extend(hints_msg.0);
    }
    error!("{}", b(&err_msg));
    true
}

fn submodules_absorb_gitdir_if_needed(repo: &'static Repository, list: &[Entry]) {
    for Entry { name, .. } in list {
        let Some((ce, _)) = get_entry(repo, name) else { continue };
        if s_isgitlink(ce.mode()) && file_exists(name) && !is_empty_dir(name) && !submodule_uses_gitfile(name) {
            absorb_git_dir_into_superproject(name, None);
        }
    }
}

/// Returns whether there are changes that would be lost.
fn check_local_mod(repo: &'static Repository, list: &[Entry], head: Option<&ObjectId>, index_only: bool) -> bool {
    // Items in list are already sorted in the cache order,
    // so we could do this a lot more efficiently by using
    // tree_desc based traversal if we wanted to, but I am
    // lazy, and who cares if removal of files is a tad
    // slower than the theoretical maximum speed?
    let [mut files_staged, mut files_cached, mut files_local] = [const { Vec::<&[u8]>::new() }; 3];
    let index = repo.index();
    for Entry { name, .. } in list {
        let Some((ce, merged)) = get_entry(repo, name) else { continue };
        // Skip unmerged entries except for populated submodules
        // that could lose history when removed.
        if !merged && (!s_isgitlink(ce.mode()) || is_empty_dir(name)) {
            continue;
        }

        let Some(st) = lstat(name) else {
            if !is_missing_file_error(errno()) {
                warning_errno!("failed to stat '{}'", b(name));
            }
            // It already vanished from the working tree
            continue;
        };
        // if a file was removed and it is now a
        // directory, that is the same as ENOENT as
        // far as git is concerned; we do not track
        // directories unless they are submodules.
        if s_isdir(st.st_mode) && !s_isgitlink(ce.mode()) {
            continue;
        }

        // "rm" of a path that has changes need to be treated
        // carefully not to allow losing local changes
        // accidentally.  A local change could be (1) file in
        // work tree is different since the index; and/or (2)
        // the user staged a content that is different from
        // the current commit in the index.
        //
        // In such a case, you would need to --force the
        // removal.  However, "rm --cached" (remove only from
        // the index) is safe if the index matches the file in
        // the work tree or the HEAD commit, as it means that
        // the content being removed is available elsewhere.

        // Is the index different from the file in the work tree?
        // If it's a submodule, is its work tree modified?
        let local_changes = index.ie_match_stat(&ce, &st, 0) != 0
            || s_isgitlink(ce.mode())
                && bad_to_remove_submodule(
                    name,
                    SUBMODULE_REMOVAL_DIE_ON_ERROR | SUBMODULE_REMOVAL_IGNORE_IGNORED_UNTRACKED,
                ) != 0;

        // Is the index different from the HEAD commit?  By
        // definition, before the very initial commit,
        // anything staged in the index is treated by the same
        // way as changed from the HEAD.
        let staged_changes = head
            .and_then(|head| get_tree_entry(repo, head, name))
            .is_none_or(|(oid, mode)| ce.mode() != create_ce_mode(mode) || ce.oid() != oid);

        // If the index does not match the file in the work
        // tree and if it does not match the HEAD commit
        // either, (1) "git rm" without --cached definitely
        // will lose information; (2) "git rm --cached" will
        // lose information unless it is about removing an
        // "intent to add" entry.
        if local_changes && staged_changes {
            if !index_only || !ce.intent_to_add() {
                files_staged.push(name);
            }
        } else if !index_only {
            if staged_changes {
                files_cached.push(name);
            }
            if local_changes {
                files_local.push(name);
            }
        }
    }
    let hint = || tr!("\n(use --cached to keep the file, or -f to force removal)");
    let mut errs = print_error_files(
        &files_staged,
        trn!(
            files_staged.len() as u64,
            "the following file has staged content different from both the\nfile and the HEAD:",
            "the following files have staged content different from both the\nfile and the HEAD:"
        ),
        tr!("\n(use -f to force removal)"),
    );
    errs |= print_error_files(
        &files_cached,
        trn!(
            files_cached.len() as u64,
            "the following file has changes staged in the index:",
            "the following files have changes staged in the index:"
        ),
        hint(),
    );
    errs |= print_error_files(
        &files_local,
        trn!(
            files_local.len() as u64,
            "the following file has local modifications:",
            "the following files have local modifications:"
        ),
        hint(),
    );
    errs
}

pub fn cmd_rm(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let repo = the_repository();
    repo_config(Some(repo), &mut |var, value, kvi| git_default_config(var, value, kvi));

    let [show_only, index_only, recursive, ignore_unmatch, include_sparse, pathspec_file_nul] =
        [const { Cell::new(false) }; 6];
    let [quiet, force] = [const { Cell::new(0) }; 2];
    let pathspec_from_file = RefCell::<OptString>::default();
    let options = [
        opt_dry_run(&show_only, "dry run"),
        opt_quiet(&quiet, "do not list removed files"),
        opt_bool(0, "cached", &index_only, "only remove from the index"),
        opt_force(&force, "override the up-to-date check", PARSE_OPT_NOCOMPLETE),
        opt_bool(b'r', "", &recursive, "allow recursive removal"),
        opt_bool(0, "ignore-unmatch", &ignore_unmatch, "exit with a zero status even if nothing matched"),
        opt_bool(0, "sparse", &include_sparse, "allow updating entries outside of the sparse-checkout cone"),
        opt_pathspec_from_file(&pathspec_from_file),
        opt_pathspec_file_nul(&pathspec_file_nul),
    ];
    parse_options(&mut args, prefix, &options, USAGE, 0);
    let (index_only, include_sparse, force) = (index_only.get(), include_sparse.get(), force.get() != 0);

    let mut pathspec = parse_pathspec(0, PATHSPEC_PREFER_CWD, prefix, &args);
    if let Some(file) = &*pathspec_from_file.borrow() {
        if pathspec.nr() != 0 {
            die!("'{}' and pathspec arguments cannot be used together", "--pathspec-from-file");
        }
        pathspec = parse_pathspec_file(0, PATHSPEC_PREFER_CWD, prefix, file, pathspec_file_nul.get());
    } else if pathspec_file_nul.get() {
        die!("the option '{}' requires '{}'", "--pathspec-file-nul", "--pathspec-from-file");
    }

    if pathspec.nr() == 0 {
        die!("No pathspec was given. Which files should I remove?");
    }

    if !index_only {
        setup_work_tree(repo);
    }

    repo.settings_mut().command_requires_full_index = false;
    let mut lock_file = LockFile::new();
    repo.hold_locked_index(&mut lock_file, LOCK_DIE_ON_ERROR);
    repo.read_index();

    let index = repo.index();
    index.refresh(REFRESH_QUIET | REFRESH_UNMERGED, Some(&pathspec), None, None);

    let mut seen = vec![0; pathspec.nr()];
    if pathspec_needs_expanded_index(&index, &pathspec) {
        index.ensure_full_index();
    }

    let mut list: Vec<Entry> = Vec::new();
    for i in 0..index.nr() {
        let ce = index.ce(i);
        if !include_sparse && (ce.skip_worktree() || !path_in_sparse_checkout(ce.name(), &index)) {
            continue;
        }
        if ce_path_match(&index, &ce, &pathspec, Some(&mut seen)) == 0 {
            continue;
        }
        let is_submodule = s_isgitlink(ce.mode());
        list.push(Entry { name: ce.name().to_vec(), is_submodule });
        if is_submodule && !is_staging_gitmodules_ok(&index) {
            die!("please stage your changes to .gitmodules or stash them to proceed");
        }
    }

    let mut ret = 0;
    let mut skip_worktree_seen = None;
    let mut only_match_skip_worktree = Vec::new();
    for (i, item) in pathspec.items.iter().enumerate() {
        if seen[i] == 0 {
            if ignore_unmatch.get() {
                continue;
            }
            let matches_skip_worktree = || {
                skip_worktree_seen.get_or_insert_with(|| find_pathspecs_matching_skip_worktree(&pathspec, &index))[i]
                    != 0
            };
            if include_sparse || !{ matches_skip_worktree }() {
                die!("pathspec '{}' did not match any files", b(&item.original));
            }
            only_match_skip_worktree.push(item.original.clone());
        }
        if !recursive.get() && i32::from(seen[i]) == MATCHED_RECURSIVELY {
            let original = if item.original.is_empty() { &b"."[..] } else { &item.original };
            die!("not removing '{}' recursively without -r", b(original));
        }
    }
    if !only_match_skip_worktree.is_empty() {
        advise_on_updating_sparse_paths(&only_match_skip_worktree);
        ret = 1;
    }
    if seen.iter().all(|&seen| seen == 0) {
        stdio::exit(ret);
    }

    if !index_only {
        submodules_absorb_gitdir_if_needed(repo, &list);
    }

    // If not forced, the file, the index and the HEAD (if exists)
    // must match; but the file can already been removed, since
    // this sequence is a natural "novice" way:
    //
    //	rm F; git rm F
    //
    // Further, if HEAD commit exists, "diff-index --cached" must
    // report no changes unless forced.
    if !force && check_local_mod(repo, &list, repo_get_oid(repo, b"HEAD").as_ref(), index_only) {
        stdio::exit(1);
    }

    // First remove the names from the index: we won't commit
    // the index unless all of them succeed.
    for Entry { name, .. } in &list {
        if quiet.get() == 0 {
            printf!("rm '{}'\n", b(name));
        }
        index.remove_file(name);
    }

    if show_only.get() {
        lock_file.rollback();
        return 0;
    }

    // Then, unless we used "--cached", remove the filenames from
    // the workspace. If we fail to remove the first one, we
    // abort the "git rm" (but once we've successfully removed
    // any file at all, we'll go ahead and commit to it all:
    // by then we've already committed ourselves and can't fail
    // in the middle)
    if !index_only {
        let (mut removed, mut gitmodules_modified) = (false, false);
        let flag = if force { REMOVE_DIR_PURGE_ORIGINAL_CWD } else { 0 };
        for Entry { name, is_submodule } in &list {
            if *is_submodule {
                if remove_dir_recursively(name, flag) != 0 {
                    die!("could not remove '{}'", b(name));
                }
                removed = true;
                gitmodules_modified |= remove_path_from_gitmodules(name) == 0;
            } else if remove_path(name) == 0 {
                removed = true;
            } else if !removed {
                die_errno!("git rm: '{}'", b(name));
            }
        }
        if gitmodules_modified {
            stage_updated_gitmodules(&index);
        }
    }

    if !index.write_locked(&mut lock_file, COMMIT_LOCK | SKIP_IF_UNCHANGED) {
        die!("Unable to write new index file");
    }
    ret
}
