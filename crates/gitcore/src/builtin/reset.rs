//! `git reset`. Ported from builtin/reset.c.
//!
//! Copyright (c) 2007 Carlos Rica
//!
//! Based on git-reset.sh, which is
//!
//! Copyright (c) 2005, 2006 Linus Torvalds and Junio C Hamano

use crate::add_patch::{AddPMode, InteractiveOptions, run_add_p};
use crate::advice::{Advice, advice_enabled};
use crate::alloc::CommitRef;
use crate::branch::remove_branch_state;
use crate::cache_entry::{CE_INTENT_TO_ADD, CE_SKIP_WORKTREE};
use crate::commit::lookup_commit_reference;
use crate::config::repo_config;
use crate::convert::CheckoutMetadata;
use crate::diff::{DIFF_FORMAT_CALLBACK, DiffOptions, diff_flush, diffcore_std};
use crate::diff_lib::do_diff_cache;
use crate::diffcore::DiffFilepair;
use crate::dir::path_in_sparse_checkout;
use crate::environment::{DEFAULT_ABBREV, git_default_config};
use crate::gettext::translated;
use crate::hash::ObjectId;
use crate::lockfile::{LOCK_DIE_ON_ERROR, LockFile};
use crate::object_name::{repo_find_unique_abbrev, repo_get_oid, repo_get_oid_committish, repo_get_oid_treeish};
use crate::parse_options::*;
use crate::parse_options_cb::{
    opt_diff_interhunk_context, opt_diff_unified, opt_pathspec_file_nul, opt_pathspec_from_file, opt_quiet,
};
use crate::pathspec::{
    PATHSPEC_PREFER_FULL, PATHSPEC_PREFIX_ORIGIN, Pathspec, parse_pathspec, parse_pathspec_file,
    pathspec_needs_expanded_index,
};
use crate::pretty::{CmitFmt, pp_commit_easy};
use crate::read_cache::{
    ADD_CACHE_OK_TO_ADD, ADD_CACHE_OK_TO_REPLACE, COMMIT_LOCK, IndexState, REFRESH_IN_PORCELAIN, REFRESH_QUIET,
    set_object_name_for_intent_to_add_entry,
};
use crate::refs::{ActionOnErr, get_main_ref_store, repo_dwim_ref};
use crate::repository::{Repository, git_path_merge_head, the_repository};
use crate::setup::{setup_work_tree, verify_filename, verify_non_filename};
use crate::submodule::{git_default_submodule_config, opt_recurse_submodules_worktree_updater};
use crate::trace::getnanotime;
use crate::trace2;
use crate::tree::parse_tree_indirect;
use crate::tree_walk::{TreeDesc, fill_tree_descriptor};
use crate::unpack_trees::{UnpackReset, UnpackTreesOptions, oneway_merge, twoway_merge, unpack_trees};
use crate::usage::b;
use crate::wrapper::{access, getenv};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const REFRESH_INDEX_DELAY_WARNING_IN_MS: u64 = 2 * 1000;

const USAGE: &[&str] = &[
    "git reset [--mixed | --soft | --hard | --merge | --keep] [-q] [<commit>]",
    "git reset [-q] [<tree-ish>] [--] <pathspec>...",
    "git reset [-q] [--pathspec-from-file [--pathspec-file-nul]] [<tree-ish>]",
    "git reset --patch [<tree-ish>] [--] [<pathspec>...]",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum ResetType {
    Mixed,
    Soft,
    Hard,
    Merge,
    Keep,
    None,
}

impl ResetType {
    fn name(self) -> &'static str {
        match self {
            ResetType::Mixed => "mixed",
            ResetType::Soft => "soft",
            ResetType::Hard => "hard",
            ResetType::Merge => "merge",
            ResetType::Keep => "keep",
            ResetType::None => unreachable!(),
        }
    }
}

fn is_merge() -> bool {
    access(git_path_merge_head(the_repository()), libc::F_OK) == 0
}

fn reset_index(ref_: Option<&[u8]>, oid: &ObjectId, reset_type: ResetType, quiet: bool) -> i32 {
    let r = the_repository();
    let mut opts = UnpackTreesOptions::new(r.index());
    opts.head_idx = 1;
    opts.dst_index = Some(r.index());
    opts.func = Some(Box::new(oneway_merge));
    opts.merge = true;
    opts.meta = CheckoutMetadata::new(ref_, Some(oid), None);
    opts.verbose_update = !quiet;
    match reset_type {
        ResetType::Keep | ResetType::Merge => {
            opts.update = true;
            opts.preserve_ignored = false; // FIXME: !overwrite_ignore
        }
        ResetType::Hard => {
            opts.update = true;
            opts.reset = UnpackReset::OverwriteUntracked;
            opts.skip_cache_tree_update = true;
        }
        ResetType::Mixed => {
            opts.reset = UnpackReset::ProtectUntracked;
            opts.skip_cache_tree_update = true;
            // but opts.update=0, so working tree not updated
        }
        ResetType::Soft | ResetType::None => BUG!("invalid reset_type passed to reset_index"),
    }

    r.read_index_unmerged();

    let mut buffers = Vec::new();
    if reset_type == ResetType::Keep {
        let Some(head_oid) = repo_get_oid(r, b"HEAD") else {
            return error!("You do not have a valid HEAD.");
        };
        buffers.push(fill_tree_descriptor(r, Some(&head_oid)));
        opts.func = Some(Box::new(twoway_merge));
    }
    buffers.push(fill_tree_descriptor(r, Some(oid)));

    let desc: Vec<_> = buffers.iter().map(|buf| TreeDesc::new(r.hash_algo(), buf)).collect();
    if unpack_trees(&desc, &opts) != 0 {
        return -1;
    }

    if matches!(reset_type, ResetType::Mixed | ResetType::Hard) {
        let Some(tree) = parse_tree_indirect(r, oid) else {
            return error!("unable to read tree ({})", oid);
        };
        r.index().prime_cache_tree(r, tree);
    }
    0
}

fn print_new_head_line(commit: CommitRef) {
    let mut buf = Vec::new();
    printf!(
        _("HEAD is now at {}"),
        repo_find_unique_abbrev(the_repository(), &commit.object.oid, DEFAULT_ABBREV.get())
    );
    pp_commit_easy(CmitFmt::Oneline, commit, &mut buf);
    if !buf.is_empty() {
        printf!(" {}", b(&buf));
    }
    printf!("\n");
}

fn update_index_from_diff(index: &IndexState, p: &DiffFilepair, intent_to_add: bool) {
    let one = &p.one;
    let path = one.path.borrow();
    let is_in_reset_tree = one.mode.get() != 0 && !one.oid.get().is_null();

    if !is_in_reset_tree && !intent_to_add {
        index.remove_file(&path);
        return;
    }

    let Some(ce) = index.make_entry(one.mode.get(), &one.oid.get(), &path, 0, 0) else {
        die!("make_cache_entry failed for path '{}'", b(&**path));
    };

    // If the file 1) corresponds to an existing index entry with
    // skip-worktree set, or 2) does not exist in the index but is
    // outside the sparse checkout definition, add a skip-worktree bit
    // to the new index entry. Note that a sparse index will be expanded
    // if this entry is outside the sparse cone - this is necessary
    // to properly construct the reset sparse directory.
    if match index.name_pos(&path) {
        Ok(pos) => index.ce(pos).skip_worktree(),
        Err(_) => !path_in_sparse_checkout(&path, index),
    } {
        ce.set_flags(CE_SKIP_WORKTREE);
    }
    if !is_in_reset_tree {
        ce.set_flags(CE_INTENT_TO_ADD);
        set_object_name_for_intent_to_add_entry(&ce);
    }
    index.add_entry(ce, ADD_CACHE_OK_TO_ADD | ADD_CACHE_OK_TO_REPLACE);
}

fn read_from_tree(pathspec: &Pathspec, tree_oid: &ObjectId, intent_to_add: bool) {
    let r = the_repository();
    let index = r.index();
    let mut opt = DiffOptions::new(r);
    // C starts with zeros here instead of repo_diff_setup(): pairs are broken, which may fetch their blobs
    opt.break_opt = 0;
    opt.pathspec = pathspec.clone();
    opt.output_format = DIFF_FORMAT_CALLBACK;
    let callback_index = index.clone();
    opt.format_callback = Some(Rc::new(move |queue, _| {
        queue.iter().for_each(|p| update_index_from_diff(&callback_index, p, intent_to_add));
    }));
    opt.flags.override_submodule_config = true;
    opt.flags.recursive = true;

    if pathspec.nr() != 0 && pathspec_needs_expanded_index(&index, pathspec) {
        index.ensure_full_index();
    }

    do_diff_cache(tree_oid, &mut opt);
    diffcore_std(&mut opt);
    diff_flush(&mut opt);
}

fn reflog_message(action: &str, rev: Option<&[u8]>) -> Vec<u8> {
    match (getenv("GIT_REFLOG_ACTION"), rev) {
        (Some(rla), _) => xstrfmt!("{}: {}", b(&rla), action),
        (None, Some(rev)) => xstrfmt!("reset: moving to {}", b(rev)),
        (None, None) => xstrfmt!("reset: {}", action),
    }
}

fn die_if_unmerged_cache(reset_type: ResetType) {
    if is_merge() || the_repository().index().is_unmerged() {
        die!("Cannot do a {} reset in the middle of a merge.", translated(reset_type.name()));
    }
}

/// Returns the paths and the revision.
fn parse_args<'a>(mut args: &'a [Vec<u8>], prefix: Option<&[u8]>, patch_mode: bool) -> (Pathspec, &'a [u8]) {
    let r = the_repository();
    let mut rev = &b"HEAD"[..];
    // Possible arguments are:
    //
    // git reset [-opts] [<rev>]
    // git reset [-opts] <tree> [<paths>...]
    // git reset [-opts] <tree> -- [<paths>...]
    // git reset [-opts] -- [<paths>...]
    // git reset [-opts] <paths>...
    //
    // At this point, args points immediately after [-opts].
    if let Some(first) = args.first() {
        if first == b"--" {
            args = &args[1..]; // reset to HEAD, possibly with paths
        } else if args.get(1).is_some_and(|arg| arg == b"--") {
            rev = first;
            args = &args[2..];
        }
        // Otherwise, args[0] could be either <rev> or <paths> and
        // has to be unambiguous. If there is a single argument, it
        // can not be a tree
        else if match args.len() {
            1 => repo_get_oid_committish(r, first),
            _ => repo_get_oid_treeish(r, first),
        }
        .is_some()
        {
            // Ok, args[0] looks like a commit/tree; it should not
            // be a filename.
            verify_non_filename(r, prefix, first);
            rev = first;
            args = &args[1..];
        } else {
            // Otherwise we treat this as a filename
            verify_filename(r, prefix, first, true);
        }
    }

    // treat '@' as a shortcut for 'HEAD'
    if rev == b"@" {
        rev = b"HEAD";
    }
    let flags = PATHSPEC_PREFER_FULL | if patch_mode { PATHSPEC_PREFIX_ORIGIN } else { 0 };
    (parse_pathspec(0, flags, prefix, args), rev)
}

fn reset_refs(rev: &[u8], oid: &ObjectId) -> i32 {
    let r = the_repository();
    let refs = get_main_ref_store(r);
    let old_orig = repo_get_oid(r, b"ORIG_HEAD");
    let orig = repo_get_oid(r, b"HEAD");
    if let Some(orig) = &orig {
        let msg = reflog_message("updating ORIG_HEAD", None);
        refs.update_ref(Some(&msg), b"ORIG_HEAD", orig, old_orig.as_ref(), 0, ActionOnErr::Msg);
    } else if old_orig.is_some() {
        refs.delete_ref(None, b"ORIG_HEAD", old_orig.as_ref(), 0);
    }
    let msg = reflog_message("updating HEAD", Some(rev));
    refs.update_ref(Some(&msg), b"HEAD", oid, orig.as_ref(), 0, ActionOnErr::Msg)
}

fn reset_mixed(pathspec: &Pathspec, oid: &ObjectId, intent_to_add: bool, quiet: bool, no_refresh: bool) {
    let r = the_repository();
    read_from_tree(pathspec, oid, intent_to_add);
    r.index().updated_skipworktree.set(true);
    if no_refresh || r.work_tree().is_none() {
        return;
    }
    let t_begin = getnanotime();
    let flags = if quiet { REFRESH_QUIET } else { REFRESH_IN_PORCELAIN };
    r.index().refresh(flags, None, None, Some(&tr!("Unstaged changes after reset:").0));
    let t_delta_in_ms = (getnanotime() - t_begin) / 1_000_000;
    if !quiet && advice_enabled(Advice::ResetNoRefreshWarning) && t_delta_in_ms > REFRESH_INDEX_DELAY_WARNING_IN_MS {
        advise!(
            "It took {:.2} seconds to refresh the index after reset.  You can use\n'--no-refresh' to avoid this.",
            t_delta_in_ms as f64 / 1000.0
        );
    }
}

pub fn cmd_reset(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let r = the_repository();
    let reset_type = Cell::new(ResetType::None);
    let quiet = Cell::new(0i32);
    let (no_refresh, patch_mode) = (Cell::new(false), Cell::new(false));
    let (pathspec_file_nul, intent_to_add) = (Cell::new(false), Cell::new(false));
    let pathspec_from_file = RefCell::new(OptString::None);
    let (context, interhunkcontext, auto_advance) = (Cell::new(-1), Cell::new(-1), Cell::new(true));
    let options = [
        opt_quiet(&quiet, "be quiet, only report errors"),
        opt_bool(0, "no-refresh", &no_refresh, "skip refreshing the index after reset"),
        opt_set(0, "mixed", &reset_type, "reset HEAD and index", ResetType::Mixed),
        opt_set(0, "soft", &reset_type, "reset only HEAD", ResetType::Soft),
        opt_set(0, "hard", &reset_type, "reset HEAD, index and working tree", ResetType::Hard),
        opt_set(0, "merge", &reset_type, "reset HEAD, index and working tree", ResetType::Merge),
        opt_set(0, "keep", &reset_type, "reset HEAD but keep local changes", ResetType::Keep),
        opt_recurse_submodules_worktree_updater("reset", "control recursive updating of submodules"),
        opt_bool(b'p', "patch", &patch_mode, "select hunks interactively"),
        opt_bool(0, "auto-advance", &auto_advance, "auto advance to the next file when selecting hunks interactively"),
        opt_diff_unified(&context),
        opt_diff_interhunk_context(&interhunkcontext),
        opt_bool(b'N', "intent-to-add", &intent_to_add, "record only the fact that removed paths will be added later"),
        opt_pathspec_from_file(&pathspec_from_file),
        opt_pathspec_file_nul(&pathspec_file_nul),
    ];

    repo_config(Some(r), &mut |var, value, ctx| {
        if var == b"submodule.recurse" {
            return git_default_submodule_config(var, value);
        }
        git_default_config(var, value, ctx)
    });

    let argc = parse_options(&mut args, prefix, &options, USAGE, PARSE_OPT_KEEP_DASHDASH);
    drop(options);
    let mut reset_type = reset_type.get();
    let (quiet, patch_mode, intent_to_add) = (quiet.get() != 0, patch_mode.get(), intent_to_add.get());
    let (mut pathspec, rev) = parse_args(&args[..argc], prefix, patch_mode);

    if let Some(file) = pathspec_from_file.borrow().as_deref() {
        if patch_mode {
            die!("options '{}' and '{}' cannot be used together", "--pathspec-from-file", "--patch");
        }
        if pathspec.nr() != 0 {
            die!("'{}' and pathspec arguments cannot be used together", "--pathspec-from-file");
        }
        pathspec = parse_pathspec_file(0, PATHSPEC_PREFER_FULL, prefix, file, pathspec_file_nul.get());
    } else if pathspec_file_nul.get() {
        die!("the option '{}' requires '{}'", "--pathspec-file-nul", "--pathspec-from-file");
    }
    let has_paths = pathspec.nr() != 0;

    let unborn = rev == b"HEAD" && repo_get_oid(r, b"HEAD").is_none();
    let oid = if unborn {
        // reset on unborn branch: treat as reset to empty tree
        *r.hash_algo().empty_tree()
    } else if !has_paths && !patch_mode {
        let Some(oid) = repo_get_oid_committish(r, rev) else {
            die!("Failed to resolve '{}' as a valid revision.", b(rev));
        };
        let Some(commit) = lookup_commit_reference(r, &oid) else {
            die!("Could not parse object '{}'.", b(rev));
        };
        commit.object.oid
    } else {
        let Some(oid) = repo_get_oid_treeish(r, rev) else {
            die!("Failed to resolve '{}' as a valid tree.", b(rev));
        };
        let Some(tree) = parse_tree_indirect(r, &oid) else {
            die!("Could not parse object '{}'.", b(rev));
        };
        tree.object.oid
    };

    if context.get() < -1 {
        die!("'{}' cannot be negative", "--unified");
    }
    if interhunkcontext.get() < -1 {
        die!("'{}' cannot be negative", "--inter-hunk-context");
    }

    r.settings_mut().command_requires_full_index = false;

    if patch_mode {
        if reset_type != ResetType::None {
            die!("options '{}' and '{}' cannot be used together", "--patch", "--{hard,mixed,soft}");
        }
        trace2::cmd_mode("patch-interactive");
        let interactive_opts = InteractiveOptions {
            context: context.get(),
            interhunkcontext: interhunkcontext.get(),
            auto_advance: auto_advance.get(),
        };
        return i32::from(run_add_p(r, AddPMode::Reset, &interactive_opts, Some(rev), &pathspec, 0) != 0);
    }
    if context.get() != -1 {
        die!("the option '{}' requires '{}'", "--unified", "--patch");
    }
    if interhunkcontext.get() != -1 {
        die!("the option '{}' requires '{}'", "--inter-hunk-context", "--patch");
    }
    if !auto_advance.get() {
        die!("the option '{}' requires '{}'", "--no-auto-advance", "--patch");
    }

    // git reset tree [--] paths... can be used to
    // load chosen paths from the tree into the index without
    // affecting the working tree nor HEAD.
    if has_paths {
        if reset_type == ResetType::Mixed {
            warning!("--mixed with paths is deprecated; use 'git reset -- <paths>' instead.");
        } else if reset_type != ResetType::None {
            die!("Cannot do {} reset with paths.", translated(reset_type.name()));
        }
    }
    if reset_type == ResetType::None {
        reset_type = ResetType::Mixed; // by default
    }

    trace2::cmd_mode(if has_paths { "path" } else { reset_type.name() });

    if reset_type != ResetType::Soft && (reset_type != ResetType::Mixed || r.work_tree().is_some()) {
        setup_work_tree(r);
    }

    if reset_type == ResetType::Mixed && r.is_bare() {
        die!("{} reset is not allowed in a bare repository", translated(reset_type.name()));
    }

    if intent_to_add && reset_type != ResetType::Mixed {
        die!("the option '{}' requires '{}'", "-N", "--mixed");
    }

    r.read_index();

    // Soft reset does not touch the index file nor the working tree
    // at all, but requires them in a good order.  Other resets reset
    // the index file to the tree object we are switching to.
    if matches!(reset_type, ResetType::Soft | ResetType::Keep) {
        die_if_unmerged_cache(reset_type);
    }

    if reset_type != ResetType::Soft {
        let mut lock = LockFile::new();
        r.hold_locked_index(&mut lock, LOCK_DIE_ON_ERROR);
        if reset_type == ResetType::Mixed {
            reset_mixed(&pathspec, &oid, intent_to_add, quiet, no_refresh.get());
        } else {
            let ref_ = repo_dwim_ref(r, rev, false).1.map(|(_, name)| name).filter(|name| name.starts_with(b"refs/"));
            let mut err = reset_index(ref_.as_deref(), &oid, reset_type, quiet);
            if reset_type == ResetType::Keep && err == 0 {
                err = reset_index(ref_.as_deref(), &oid, ResetType::Mixed, quiet);
            }
            if err != 0 {
                die!("Could not reset index file to revision '{}'.", b(rev));
            }
        }

        if !r.index().write_locked(&mut lock, COMMIT_LOCK) {
            die!("Could not write new index file.");
        }
    }

    let mut update_ref_status = 0;
    if !has_paths && !unborn {
        // Any resets without paths update HEAD to the head being
        // switched to, saving the previous head in ORIG_HEAD before.
        update_ref_status = reset_refs(rev, &oid);

        if reset_type == ResetType::Hard
            && update_ref_status == 0
            && !quiet
            && let Some(commit) = lookup_commit_reference(r, &oid)
        {
            print_new_head_line(commit);
        }
    }
    if !has_paths {
        remove_branch_state(r, 0);
    }

    r.index().discard();
    update_ref_status
}
