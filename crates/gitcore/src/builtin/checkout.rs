//! `git checkout`, `git switch` and `git restore`. Ported from
//! builtin/checkout.c.

use crate::add_patch::{AddPMode, InteractiveOptions, run_add_p};
use crate::advice::{Advice, advice_enabled, detach_advice};
use crate::alloc::{CommitRef, ObjectRef, TreeRef};
use crate::branch::{
    CreateBranch, REMOVE_BRANCH_STATE_PRESERVE_CONFLICT_LABELS, REMOVE_BRANCH_STATE_VERBOSE, create_branch,
    die_if_checked_out, remove_branch_state, validate_branchname, validate_new_branchname,
};
use crate::cache_entry::{CE_MATCHED, CE_REMOVE, CE_UPDATE, CE_WT_REMOVE, CePool, CeRef, create_ce_flags};
use crate::cache_tree::{WRITE_TREE_REPAIR, WRITE_TREE_SILENT};
use crate::checkout::unique_tracking_name;
use crate::commit::lookup_commit_reference_gently;
use crate::config::{KeyValueInfo, config_error_nonbool, git_config_bool, git_config_push_parameter, repo_config};
use crate::convert::CheckoutMetadata;
use crate::diff::{DIFF_FORMAT_NAME_STATUS, DiffFlags, diff_setup_done, handle_ignore_submodules_arg};
use crate::diff_lib::run_diff_index;
use crate::dir::{no_wildcard, report_path_error};
use crate::entry::{
    Checkout, CheckoutCounter, checkout_entry, enable_delayed_checkout, finish_delayed_checkout, unlink_entry,
};
use crate::environment::{BranchTrack, DEFAULT_ABBREV, print_sha1_ellipsis};
use crate::gettext::Translated;
use crate::hash::ObjectId;
use crate::hook::{RunHooksOpt, run_hooks_opt};
use crate::lockfile::{LOCK_DIE_ON_ERROR, LockFile};
use crate::merge::read_merge_labels;
use crate::merge_ll::{LlMergeFile, LlMergeOptions, LlMergeResult, ll_merge};
use crate::object::{ObjectType, create_ce_mode, s_isdir};
use crate::object_name::{INTERPRET_BRANCH_LOCAL, repo_find_unique_abbrev, repo_get_oid_committish, repo_get_oid_mb};
use crate::pager::isatty;
use crate::parallel_checkout::{get_parallel_checkout_configs, init_parallel_checkout, run_parallel_checkout};
use crate::parse_options::*;
use crate::parse_options_cb::{
    opt_diff_interhunk_context, opt_diff_unified, opt_force, opt_pathspec_file_nul, opt_pathspec_from_file, opt_quiet,
    parse_opt_tracking_mode,
};
use crate::pathspec::{PATHSPEC_PREFIX_ORIGIN, Pathspec, ce_path_match, parse_pathspec, parse_pathspec_file};
use crate::pretty::{CmitFmt, pp_commit_easy};
use crate::read_cache::{
    ADD_CACHE_OK_TO_ADD, ADD_CACHE_OK_TO_REPLACE, COMMIT_LOCK, IndexState, REFRESH_QUIET, make_transient_cache_entry,
};
use crate::refs::{
    ActionOnErr, LogRefsConfig, REF_ISSYMREF, REF_NO_DEREF, check_refname_format, copy_branchname, get_main_ref_store,
    refs_parse_log_all_ref_updates_config, repo_dwim_ref, should_autocreate_reflog,
};
use crate::remote::{AheadBehindFlags, branch_get, format_tracking_info};
use crate::repository::{Repository, the_repository};
use crate::revision::{ALL_REV_FLAGS, RevInfo, UNINTERESTING, setup_revisions};
use crate::sequencer::{StashApplyResult, StashLabels, apply_autostash_ref, create_autostash_ref};
use crate::setup::{check_filename, verify_non_filename};
use crate::stdio::exit;
use crate::submodule::{git_default_submodule_config, opt_recurse_submodules_worktree_updater};
use crate::symlinks::remove_scheduled_dirs;
use crate::trace2;
use crate::tree::{ReadTree, parse_tree_indirect, read_tree};
use crate::tree_walk::TreeDesc;
use crate::unpack_trees::{
    UnpackReset, UnpackTreesOptions, clear_unpack_trees_porcelain, oneway_merge, setup_unpack_trees_porcelain,
    twoway_merge, unpack_trees,
};
use crate::usage::b;
use crate::wrapper::getenv;
use crate::wt_status::wt_status_get_state;
use crate::xdiff_interface::{conflict_style_name, git_xmerge_config, parse_conflict_style_name, read_mmblob};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// `struct checkout_opts`
struct CheckoutOpts {
    patch_mode: Cell<bool>,
    patch_context: Cell<i32>,
    patch_interhunk_context: Cell<i32>,
    auto_advance: Cell<bool>,
    quiet: Cell<bool>,
    /// -1 if not given.
    merge: Cell<i32>,
    force: Cell<bool>,
    force_detach: Cell<bool>,
    implicit_detach: bool,
    writeout_stage: Cell<u32>,
    overwrite_ignore: Cell<bool>,
    ignore_skipworktree: Cell<bool>,
    ignore_other_worktrees: Cell<bool>,
    show_progress: Cell<Option<bool>>,
    count_checkout_paths: Cell<bool>,
    overlay_mode: Cell<Option<bool>>,
    dwim_new_local_branch: Cell<bool>,
    discard_changes: Cell<bool>,
    accept_ref: bool,
    accept_pathspec: bool,
    switch_branch_doing_nothing_is_ok: bool,
    only_merge_on_switching_branches: bool,
    can_switch_when_in_progress: bool,
    orphan_from_empty_tree: bool,
    empty_pathspec_ok: bool,
    /// -1 stands for off by default, -2 for on by default.
    checkout_index: Cell<i32>,
    checkout_worktree: Cell<i32>,
    ignore_unmerged_opt: Cell<&'static str>,
    ignore_unmerged: Cell<bool>,
    pathspec_file_nul: Cell<bool>,
    pathspec_from_file: RefCell<OptString>,

    new_branch: RefCell<OptString>,
    new_branch_force: RefCell<OptString>,
    new_orphan_branch: RefCell<OptString>,
    new_branch_log: Cell<bool>,
    track: Cell<BranchTrack>,
    /// The only used part of `diff_options`.
    diff_flags: RefCell<DiffFlags>,
    conflict_style: Cell<i32>,

    branch_exists: Cell<bool>,
    prefix: Option<&'static [u8]>,
    pathspec: Pathspec,
    from_treeish: RefCell<OptString>,
    source_tree: Cell<Option<TreeRef>>,
}

impl CheckoutOpts {
    fn new(prefix: Option<&'static [u8]>) -> CheckoutOpts {
        CheckoutOpts {
            patch_mode: Cell::new(false),
            patch_context: Cell::new(-1),
            patch_interhunk_context: Cell::new(-1),
            auto_advance: Cell::new(true),
            quiet: Cell::new(false),
            merge: Cell::new(-1),
            force: Cell::new(false),
            force_detach: Cell::new(false),
            implicit_detach: false,
            writeout_stage: Cell::new(0),
            overwrite_ignore: Cell::new(true),
            ignore_skipworktree: Cell::new(false),
            ignore_other_worktrees: Cell::new(false),
            show_progress: Cell::new(None),
            count_checkout_paths: Cell::new(false),
            overlay_mode: Cell::new(None),
            dwim_new_local_branch: Cell::new(false),
            discard_changes: Cell::new(false),
            accept_ref: false,
            accept_pathspec: false,
            switch_branch_doing_nothing_is_ok: false,
            only_merge_on_switching_branches: false,
            can_switch_when_in_progress: false,
            orphan_from_empty_tree: false,
            empty_pathspec_ok: false,
            checkout_index: Cell::new(0),
            checkout_worktree: Cell::new(0),
            ignore_unmerged_opt: Cell::new(""),
            ignore_unmerged: Cell::new(false),
            pathspec_file_nul: Cell::new(false),
            pathspec_from_file: RefCell::default(),
            new_branch: RefCell::default(),
            new_branch_force: RefCell::default(),
            new_orphan_branch: RefCell::default(),
            new_branch_log: Cell::new(false),
            track: Cell::new(BranchTrack::Unspecified),
            diff_flags: RefCell::default(),
            conflict_style: Cell::new(-1),
            branch_exists: Cell::new(false),
            prefix,
            pathspec: Pathspec::default(),
            from_treeish: RefCell::default(),
            source_tree: Cell::new(None),
        }
    }

    fn has_new_branch(&self) -> bool {
        self.new_branch.borrow().is_some()
    }

    fn has_new_orphan_branch(&self) -> bool {
        self.new_orphan_branch.borrow().is_some()
    }

    fn overlay(&self) -> bool {
        self.overlay_mode.get() != Some(false)
    }

    fn merge(&self) -> bool {
        self.merge.get() != 0
    }

    fn show_progress(&self) -> bool {
        self.show_progress.get() == Some(true)
    }
}

const MERGE_WORKING_TREE_UNPACK_FAILED: i32 = -2;

#[derive(Default)]
struct BranchInfo {
    /// The short name used
    name: Option<Vec<u8>>,
    /// The full name of a real branch
    path: Option<Vec<u8>>,
    /// The named commit
    commit: Option<CommitRef>,
    /// The full name of the ref being checked out.
    refname: Option<Vec<u8>>,
    /// The object ID of the commit being checked out.
    oid: Option<ObjectId>,
}

impl BranchInfo {
    fn metadata(&self) -> CheckoutMetadata {
        CheckoutMetadata::new(self.refname.as_deref(), self.commit.map(|c| c.object.oid).or(self.oid).as_ref(), None)
    }

    fn name(&self) -> &[u8] {
        self.name.as_deref().unwrap_or_default()
    }
}

fn post_checkout_hook(old_commit: Option<CommitRef>, new_commit: Option<CommitRef>, changed: bool) -> i32 {
    let r = the_repository();
    // "new_commit" can be NULL when checking out from the index before
    // a commit exists.
    let hex = |commit: Option<CommitRef>| {
        commit.map_or_else(|| r.hash_algo().null_oid(), |c| c.object.oid).to_string().into_bytes()
    };
    let args = vec![hex(old_commit), hex(new_commit), if changed { b"1" } else { b"0" }.to_vec()];
    run_hooks_opt(Some(r), "post-checkout", RunHooksOpt { args, ..RunHooksOpt::force_serial() })
}

/// Handles a tree object and determines if we need to recurse into the
/// tree or skip it.
fn try_update_sparse_directory(
    index: &IndexState,
    oid: &ObjectId,
    base: &[u8],
    pathname: &[u8],
    overlay_mode: bool,
) -> ReadTree {
    if !index.is_sparse() {
        return ReadTree::Recurse;
    }
    let Ok(pos) = index.name_pos_sparse(&[base, pathname, b"/"].concat()) else { return ReadTree::Recurse };
    let old = index.ce(pos);
    if !old.is_sparse_dir() {
        return ReadTree::Recurse;
    }
    if *oid == old.oid() {
        // Tree content already matches; no need to descend.
        ReadTree::Continue
    } else if !overlay_mode {
        // In non-overlay mode (e.g., restore --staged), replace the
        // sparse directory OID directly since files not present in
        // the source tree should be removed anyway.
        old.set_oid(oid);
        old.set_flags(CE_UPDATE);
        ReadTree::Continue
    } else {
        ReadTree::Recurse
    }
}

/// Updates the index with the given tree's info for all args, expanding
/// wildcards.
fn read_tree_some(tree: TreeRef, pathspec: &Pathspec, overlay_mode: bool) {
    let r = the_repository();
    let index = r.index();
    read_tree(r, tree, pathspec, &mut |oid, base, pathname, mode| {
        if s_isdir(mode) {
            return try_update_sparse_directory(&index, oid, base, pathname, overlay_mode);
        }
        let ce = index.make_empty_entry(&[base, pathname].concat());
        ce.set_oid(oid);
        ce.replace_flags(create_ce_flags(0) | CE_UPDATE);
        ce.set_mode(create_ce_mode(mode));

        // If the entry is the same as the current index, we can leave the old
        // entry in place. Whether it is UPTODATE or not, checkout_entry will
        // do the right thing.
        if let Ok(pos) = index.name_pos_sparse(ce.name()) {
            let old = index.ce(pos);
            if ce.mode() == old.mode() && !old.intent_to_add() && ce.oid() == old.oid() {
                old.set_flags(CE_UPDATE);
                return ReadTree::Continue;
            }
        }
        index.add_entry(ce, ADD_CACHE_OK_TO_ADD | ADD_CACHE_OK_TO_REPLACE);
        ReadTree::Continue
    });
}

/// The entries from `pos` on with the name of the first of them.
fn same_name_entries(index: &IndexState, pos: usize) -> Vec<CeRef> {
    let entries = &index.entries()[pos..];
    entries.iter().take_while(|ce| ce.name() == entries[0].name()).cloned().collect()
}

fn missing_version(stage: u32, name: &[u8]) -> i32 {
    if stage == 2 {
        error!("path '{}' does not have our version", b(name))
    } else {
        error!("path '{}' does not have their version", b(name))
    }
}

fn check_stage(stage: u32, stages: &[CeRef], overlay_mode: bool) -> i32 {
    if !overlay_mode || stages.iter().any(|ce| ce.stage() == stage) {
        return 0;
    }
    missing_version(stage, stages[0].name())
}

fn check_stages(wanted: u32, stages: &[CeRef]) -> i32 {
    let seen = stages.iter().fold(0, |seen, ce| seen | 1 << ce.stage());
    if wanted & seen != wanted {
        return error!("path '{}' does not have all necessary versions", b(stages[0].name()));
    }
    0
}

fn checkout_stage(
    stage: u32,
    stages: &[CeRef],
    state: &Checkout,
    nr_checkouts: &CheckoutCounter,
    overlay_mode: bool,
) -> i32 {
    if let Some(ce) = stages.iter().find(|ce| ce.stage() == stage) {
        return checkout_entry(ce, state, None, Some(nr_checkouts));
    }
    if !overlay_mode {
        unlink_entry(&stages[0], None);
        return 0;
    }
    missing_version(stage, stages[0].name())
}

struct CheckoutMergedData {
    conflict_style: i32,
    renormalize: bool,
    /// Of the base, ours and theirs.
    labels: [Vec<u8>; 3],
}

impl CheckoutMergedData {
    /// `checkout_merged_prepare()`
    fn new(conflict_style: i32) -> CheckoutMergedData {
        let r = the_repository();
        CheckoutMergedData {
            conflict_style,
            renormalize: r.config_get_bool("merge.renormalize").unwrap_or(false),
            labels: read_merge_labels(r).unwrap_or_else(|| [&b"base"[..], b"ours", b"theirs"].map(<[u8]>::to_vec)),
        }
    }
}

fn checkout_merged(
    stages: &[CeRef],
    state: &Checkout,
    nr_checkouts: &CheckoutCounter,
    ce_mem_pool: &CePool,
    data: &CheckoutMergedData,
) -> i32 {
    let r = the_repository();
    let path = stages[0].name();
    let mut threeway = [r.hash_algo().null_oid(); 3];
    let mut mode = 0;
    for ce in stages.iter().take_while(|ce| ce.stage() != 0) {
        threeway[ce.stage() as usize - 1] = ce.oid();
        if ce.stage() == 2 {
            mode = create_ce_mode(ce.mode());
        }
    }
    if threeway[1].is_null() || threeway[2].is_null() {
        return error!("path '{}' does not have necessary versions", b(path));
    }

    let [ancestor, ours, theirs] = [0, 1, 2]
        .map(|i| LlMergeFile { content: read_mmblob(r.objects(), &threeway[i]), label: Some(&data.labels[i]) });
    let ll_opts = LlMergeOptions {
        renormalize: data.renormalize,
        conflict_style: data.conflict_style,
        ..LlMergeOptions::default()
    };
    let (merge_status, result_buf) = ll_merge(path, ancestor, ours, theirs, state.istate.as_deref(), &ll_opts);
    match merge_status {
        LlMergeResult::BinaryConflict => {
            warning!("Cannot merge binary files: {} ({} vs. {})", b(path), "ours", "theirs");
        }
        LlMergeResult::Error => return error!("path '{}': cannot merge", b(path)),
        LlMergeResult::Ok | LlMergeResult::Conflict => {}
    }

    // NEEDSWORK:
    // There is absolutely no reason to write this as a blob object
    // and create a phony cache entry.  This hack is primarily to get
    // to the write_entry() machinery that massages the contents to
    // work-tree format and writes out which only allows it for a
    // cache entry.  The code in write_entry() needs to be refactored
    // to allow us to feed a <buffer, size, mode> instead of a cache
    // entry.  Such a refactoring would help merge_recursive as well
    // (it also writes the merge result to the object database even
    // when it may contain conflicts).
    let Some(oid) = r.objects().write_object(&result_buf, ObjectType::Blob) else {
        die!("Unable to add merge result for '{}'", b(path));
    };
    let Some(ce) = make_transient_cache_entry(mode, &oid, path, 2, Some(ce_mem_pool)) else {
        die!("make_cache_entry failed for path '{}'", b(path));
    };
    checkout_entry(&ce, state, None, Some(nr_checkouts))
}

fn mark_ce_for_checkout_overlay(index: &IndexState, ce: &CeRef, ps_matched: &mut [u8], opts: &CheckoutOpts) {
    ce.clear_flags(CE_MATCHED);
    if !opts.ignore_skipworktree.get() && ce.skip_worktree() {
        return;
    }
    if opts.source_tree.get().is_some() && !ce.has(CE_UPDATE) {
        // "git checkout tree-ish -- path", but this entry
        // is in the original index but is not in tree-ish
        // or does not match the pathspec; it will not be
        // checked out to the working tree.  We will not do
        // anything to this entry at all.
        return;
    }
    // Either this entry came from the tree-ish we are
    // checking the paths out of, or we are checking out
    // of the index.
    //
    // If it comes from the tree-ish, we already know it
    // matches the pathspec and could just stamp
    // CE_MATCHED to it from update_some(). But we still
    // need ps_matched and read_tree (and
    // eventually tree_entry_interesting) cannot fill
    // ps_matched yet. Once it can, we can avoid calling
    // match_pathspec() for _all_ entries when
    // opts->source_tree != NULL.
    if ce_path_match(index, ce, &opts.pathspec, Some(ps_matched)) != 0 {
        ce.set_flags(CE_MATCHED);
    }
}

fn mark_ce_for_checkout_no_overlay(index: &IndexState, ce: &CeRef, ps_matched: &mut [u8], opts: &CheckoutOpts) {
    ce.clear_flags(CE_MATCHED);
    if !opts.ignore_skipworktree.get() && ce.skip_worktree() {
        return;
    }
    if ce_path_match(index, ce, &opts.pathspec, Some(ps_matched)) != 0 {
        ce.set_flags(CE_MATCHED);
        if opts.source_tree.get().is_some() && !ce.has(CE_UPDATE) {
            // In overlay mode, but the path is not in
            // tree-ish, which means we should remove it
            // from the index and the working tree.
            ce.set_flags(CE_REMOVE | CE_WT_REMOVE);
        }
    }
}

fn checkout_worktree(opts: &CheckoutOpts, info: &BranchInfo) -> i32 {
    let r = the_repository();
    let index = r.index();
    let (nr_checkouts, nr_unmerged) = (CheckoutCounter::default(), CheckoutCounter::default());
    let mut errs = 0;
    let state = Checkout {
        force: true,
        refresh_cache: true,
        istate: Some(index.clone()),
        meta: info.metadata(),
        ..Checkout::default()
    };

    let ce_mem_pool = CePool::default();
    let (pc_workers, pc_threshold) = get_parallel_checkout_configs();

    enable_delayed_checkout(&state);

    if pc_workers > 1 {
        init_parallel_checkout();
    }

    let merged_data = opts.merge().then(|| CheckoutMergedData::new(opts.conflict_style.get()));
    let mut pos = 0;
    while let Some(ce) = index.get(pos) {
        pos += 1;
        if !ce.has(CE_MATCHED) {
            continue;
        }
        if ce.stage() == 0 {
            errs |= checkout_entry(&ce, &state, None, Some(&nr_checkouts));
            continue;
        }
        let stages = same_name_entries(&index, pos - 1);
        if opts.writeout_stage.get() != 0 {
            errs |= checkout_stage(opts.writeout_stage.get(), &stages, &state, &nr_checkouts, opts.overlay());
        } else if let Some(data) = &merged_data {
            errs |= checkout_merged(&stages, &state, &nr_unmerged, &ce_mem_pool, data);
        }
        pos += stages.len() - 1;
    }

    if pc_workers > 1 {
        errs |= run_parallel_checkout(&state, pc_workers, pc_threshold, None, &mut 0);
    }
    index.remove_marked_entries(true);
    remove_scheduled_dirs();
    errs |= finish_delayed_checkout(&state, opts.show_progress());

    if opts.count_checkout_paths.get() {
        let (nr_checkouts, nr_unmerged) = (nr_checkouts.get(), nr_unmerged.get());
        if nr_unmerged != 0 {
            let line =
                trn!(nr_unmerged as u64, "Recreated {} merge conflict", "Recreated {} merge conflicts", nr_unmerged);
            eprintf!("{}\n", line);
        }
        if let Some(tree) = opts.source_tree.get() {
            let abbrev = repo_find_unique_abbrev(r, &tree.object.oid, DEFAULT_ABBREV.get());
            let line =
                trn!(nr_checkouts as u64, "Updated {} path from {}", "Updated {} paths from {}", nr_checkouts, abbrev);
            eprintf!("{}\n", line);
        } else if nr_unmerged == 0 || nr_checkouts != 0 {
            let line = trn!(
                nr_checkouts as u64,
                "Updated {} path from the index",
                "Updated {} paths from the index",
                nr_checkouts
            );
            eprintf!("{}\n", line);
        }
    }

    errs
}

fn checkout_paths(opts: &CheckoutOpts, new_branch_info: &BranchInfo) -> i32 {
    let r = the_repository();
    let patch_mode = opts.patch_mode.get();
    let (to_index, to_worktree) = (opts.checkout_index.get() != 0, opts.checkout_worktree.get() != 0);

    trace2::cmd_mode(if patch_mode { "patch" } else { "path" });

    let updating_paths = |option: &str| die!("'{}' cannot be used with updating paths", option);
    if opts.track.get() != BranchTrack::Unspecified {
        updating_paths("--track");
    }
    if opts.new_branch_log.get() {
        updating_paths("-l");
    }
    if opts.ignore_unmerged.get() && patch_mode {
        updating_paths(opts.ignore_unmerged_opt.get());
    }
    if opts.force_detach.get() {
        updating_paths("--detach");
    }

    if opts.merge() && patch_mode {
        die!("options '{}' and '{}' cannot be used together", "--merge", "--patch");
    }

    if opts.ignore_unmerged.get() && opts.merge() {
        die!("options '{}' and '{}' cannot be used together", opts.ignore_unmerged_opt.get(), "-m");
    }

    if let Some(new_branch) = opts.new_branch.borrow().as_ref() {
        die!("Cannot update paths and switch to branch '{}' at the same time.", b(new_branch));
    }

    if !to_worktree && !to_index {
        die!("neither '{}' or '{}' is specified", "--staged", "--worktree");
    }

    if !to_worktree && opts.from_treeish.borrow().is_none() {
        die!("'{}' must be used when '{}' is not specified", "--worktree", "--source");
    }

    // Reject --staged option to the restore command when combined with
    // merge-related options. Use the accept_ref flag to distinguish it
    // from the checkout command, which does not accept --staged anyway.
    //
    // `restore --ours|--theirs --worktree --staged` could mean resolving
    // conflicted paths to one side in both the worktree and the index,
    // but does not currently.
    //
    // `restore --merge|--conflict=<style>` already recreates conflicts
    // in both the worktree and the index, so adding --staged would be
    // meaningless.
    if !opts.accept_ref && to_index {
        if opts.writeout_stage.get() != 0 {
            die!("'{}' or '{}' cannot be used with {}", "--ours", "--theirs", "--staged");
        }
        if opts.merge() {
            die!("'{}' or '{}' cannot be used with {}", "--merge", "--conflict", "--staged");
        }
    }

    // recreating unmerged index entries and writing out data from
    // unmerged index entries would make no sense when checking out
    // of a tree-ish.
    let source_tree = opts.source_tree.get();
    if (opts.merge() || opts.writeout_stage.get() != 0) && source_tree.is_some() {
        die!("'{}', '{}', or '{}' cannot be used when checking out of a tree", "--merge", "--ours", "--theirs");
    }

    if patch_mode {
        let interactive_opts = InteractiveOptions {
            context: opts.patch_context.get(),
            interhunkcontext: opts.patch_interhunk_context.get(),
            auto_advance: opts.auto_advance.get(),
        };

        // Since rev can be in the form of `<a>...<b>` (which is not
        // recognized by diff-index), we will always replace the name
        // with the hex of the commit (whether it's in `...` form or
        // not) for the run_add_interactive() machinery to work
        // properly. However, there is special logic for the HEAD case
        // so we mustn't replace that.  Also, when we were given a
        // tree-object, new_branch_info->commit would be NULL, but we
        // do not have to do any replacement, either.
        let rev = new_branch_info.name.clone().map(|rev| match new_branch_info.commit {
            Some(commit) if rev != b"HEAD" => commit.object.oid.to_string().into_bytes(),
            _ => rev,
        });
        let mode = match (to_index, to_worktree) {
            (true, true) => AddPMode::Checkout,
            (true, false) => AddPMode::Reset,
            (false, _) => AddPMode::Worktree,
        };
        return i32::from(run_add_p(r, mode, &interactive_opts, rev.as_deref(), &opts.pathspec, 0) != 0);
    }

    let mut lock_file = LockFile::new();
    r.hold_locked_index(&mut lock_file, LOCK_DIE_ON_ERROR);
    r.read_index_preload(Some(&opts.pathspec), 0);
    let index = r.index();

    if let Some(tree) = source_tree {
        read_tree_some(tree, &opts.pathspec, opts.overlay());
    }
    if opts.merge() {
        index.unmerge(&opts.pathspec, CE_MATCHED);
    }

    // Make sure all pathspecs participated in locating the paths
    // to be checked out.
    let mut ps_matched = vec![0; opts.pathspec.nr()];
    let mark = if opts.overlay() { mark_ce_for_checkout_overlay } else { mark_ce_for_checkout_no_overlay };
    for pos in 0..index.nr() {
        mark(&index, &index.ce(pos), &mut ps_matched, opts);
    }

    if report_path_error(&ps_matched, &opts.pathspec) != 0 {
        return 1;
    }

    // Any unmerged paths?
    let mut errs = 0;
    let mut pos = 0;
    while let Some(ce) = index.get(pos) {
        pos += 1;
        if !ce.has(CE_MATCHED) || ce.stage() == 0 {
            continue;
        }
        let stages = same_name_entries(&index, pos - 1);
        if opts.ignore_unmerged.get() {
            if !opts.quiet.get() {
                warning!("path '{}' is unmerged", b(ce.name()));
            }
        } else if opts.writeout_stage.get() != 0 {
            errs |= check_stage(opts.writeout_stage.get(), &stages, opts.overlay());
        } else if opts.merge() {
            errs |= check_stages(1 << 2 | 1 << 3, &stages);
        } else {
            errs = 1;
            error!("path '{}' is unmerged", b(ce.name()));
        }
        pos += stages.len() - 1;
    }
    if errs != 0 {
        return 1;
    }

    // Now we are committed to check them out
    if to_worktree {
        errs |= checkout_worktree(opts, new_branch_info);
    } else {
        index.remove_marked_entries(true);
    }

    // Allow updating the index when checking out from the index.
    // This is to save new stat info.
    if to_index || to_worktree && source_tree.is_none() {
        if !index.write_locked(&mut lock_file, COMMIT_LOCK) {
            die!("unable to write new index file");
        }
    } else {
        // NEEDSWORK: if --worktree is not specified, we
        // should save stat info of checked out files in the
        // index to avoid the next (potentially costly)
        // refresh. But it's a bit tricker to do...
        lock_file.rollback();
    }

    let head = get_main_ref_store(r).resolve_ref_unsafe(b"HEAD", 0).ok();
    let head = head.and_then(|head| lookup_commit_reference_gently(r, &head.oid, true));

    errs | post_checkout_hook(head, head, false)
}

fn show_local_changes(head: ObjectRef, flags: &DiffFlags) {
    // I think we want full paths, even if we're in a subdirectory.
    let mut rev = RevInfo::new(the_repository(), None);
    rev.diffopt.flags = *flags;
    rev.diffopt.output_format |= DIFF_FORMAT_NAME_STATUS;
    rev.diffopt.flags.recursive = true;
    diff_setup_done(&mut rev.diffopt);
    rev.add_pending_object(Some(head), b"");
    run_diff_index(&mut rev, 0);
}

fn describe_detached_head(msg: Translated, commit: CommitRef) {
    let r = the_repository();
    let mut sb = Vec::new();
    if commit.parse(r) == 0 {
        pp_commit_easy(CmitFmt::Oneline, commit, &mut sb);
    }
    let ellipsis = if print_sha1_ellipsis() { "..." } else { "" };
    let abbrev = repo_find_unique_abbrev(r, &commit.object.oid, DEFAULT_ABBREV.get());
    eprintf!("{} {}{} {}\n", msg, abbrev, ellipsis, b(&sb));
}

/// Returns the exit code.
fn reset_tree(tree: TreeRef, o: &CheckoutOpts, writeout_error: &mut bool, info: &BranchInfo) -> i32 {
    let r = the_repository();
    let index = r.index();
    let force = o.force.get();
    let mut opts = UnpackTreesOptions::new(index.clone());
    opts.update = true;
    opts.reset = if force { UnpackReset::OverwriteUntracked } else { UnpackReset::ProtectUntracked };
    opts.preserve_ignored = !force && !o.overwrite_ignore.get();
    opts.merge = true;
    opts.func = Some(Box::new(oneway_merge));
    opts.verbose_update = o.show_progress();
    opts.dst_index = Some(index);
    opts.meta = CheckoutMetadata::new(info.refname.as_deref(), info.commit.map(|c| c.object.oid).as_ref(), None);
    if tree.parse(r) < 0 {
        return 128;
    }
    let buffer = tree.buffer().unwrap_or_default();
    match unpack_trees(&[TreeDesc::new(r.hash_algo(), &buffer)], &opts) {
        -2 => {
            // We return 0 nevertheless, as the index is all right
            // and more importantly we have made best efforts to
            // update paths in the work tree, and we cannot revert
            // them.
            *writeout_error = true;
            0
        }
        0 => 0,
        _ => 128,
    }
}

fn setup_branch_path(branch: &mut BranchInfo) {
    let r = the_repository();
    let name = branch.name.take().unwrap_or_default();

    // If this is a ref, resolve it; otherwise, look up the OID for our
    // expression.  Failure here is okay.
    (branch.oid, branch.refname) = match repo_dwim_ref(r, &name, false).1 {
        Some((oid, refname)) => (Some(oid), Some(refname)),
        None => (repo_get_oid_committish(r, &name).or(branch.oid), None),
    };

    let mut buf = Vec::new();
    copy_branchname(r, &mut buf, &name, INTERPRET_BRANCH_LOCAL);
    branch.path = Some([b"refs/heads/", buf.as_slice()].concat());
    branch.name = Some(buf);
}

fn init_topts(
    index: &Rc<IndexState>,
    show_progress: bool,
    overwrite_ignore: bool,
    quiet: bool,
) -> UnpackTreesOptions<'static> {
    let mut topts = UnpackTreesOptions::new(index.clone());
    topts.dst_index = Some(index.clone());

    setup_unpack_trees_porcelain(&mut topts, "checkout");

    topts.initial_checkout = index.is_unborn();
    topts.update = true;
    topts.merge = true;
    topts.quiet = quiet;
    topts.verbose_update = show_progress;
    topts.func = Some(Box::new(twoway_merge));
    topts.preserve_ignored = !overwrite_ignore;
    topts
}

fn merge_working_tree(
    opts: &CheckoutOpts,
    old_branch_info: &BranchInfo,
    new_branch_info: &BranchInfo,
    quiet: bool,
    writeout_error: &mut bool,
) -> i32 {
    let r = the_repository();
    let mut lock_file = LockFile::new();
    r.hold_locked_index(&mut lock_file, LOCK_DIE_ON_ERROR);
    r.read_index_preload(None, 0);
    let index = r.index();
    let empty_tree = r.hash_algo().empty_tree();

    index.resolve_undo_clear();
    let new_tree = if opts.has_new_orphan_branch() && opts.orphan_from_empty_tree {
        if new_branch_info.commit.is_some() {
            BUG!("'switch --orphan' should never accept a commit as starting point");
        }
        parse_tree_indirect(r, empty_tree).unwrap_or_else(|| BUG!("unable to read empty tree"))
    } else {
        let commit = new_branch_info.commit.unwrap_or_else(|| BUG!("no commit to switch to"));
        let Some(tree) = commit.tree(r) else {
            lock_file.rollback();
            return error!("unable to read tree ({})", commit.object.oid);
        };
        tree
    };
    if opts.discard_changes.get() {
        let ret = reset_tree(new_tree, opts, writeout_error, new_branch_info);
        if ret != 0 {
            lock_file.rollback();
            return ret;
        }
    } else {
        index.refresh(REFRESH_QUIET, None, None, None);

        if index.is_unmerged() {
            lock_file.rollback();
            error!("you need to resolve your current index first");
            return 1;
        }

        // 2-way merge to the new branch
        let mut topts = init_topts(&index, opts.show_progress(), opts.overwrite_ignore.get(), quiet);
        topts.meta = new_branch_info.metadata();

        let old_commit_oid = old_branch_info.commit.map_or(*empty_tree, |c| c.object.oid);
        let Some(tree) = parse_tree_indirect(r, &old_commit_oid) else {
            die!("unable to parse commit {}", old_commit_oid);
        };
        if new_tree.parse(r) < 0 {
            exit(128);
        }
        let buffers = [tree, new_tree].map(|tree| tree.buffer().unwrap_or_default());
        let trees: Vec<_> = buffers.iter().map(|buf| TreeDesc::new(r.hash_algo(), buf)).collect();
        let ret = unpack_trees(&trees, &topts);
        clear_unpack_trees_porcelain(&mut topts);
        if ret == -1 {
            lock_file.rollback();
            return MERGE_WORKING_TREE_UNPACK_FAILED;
        }
    }

    if !index.cache_tree_fully_valid() {
        index.cache_tree_update(WRITE_TREE_SILENT | WRITE_TREE_REPAIR);
    }

    if !index.write_locked(&mut lock_file, COMMIT_LOCK) {
        die!("unable to write new index file");
    }

    if let Some(commit) = new_branch_info.commit.filter(|_| !opts.discard_changes.get() && !opts.quiet.get()) {
        show_local_changes(commit.obj(), &opts.diff_flags.borrow());
    }

    0
}

fn report_tracking(new_branch_info: &BranchInfo) {
    let mut sb = Vec::new();
    if let Some(branch) = branch_get(new_branch_info.name.as_deref())
        && format_tracking_info(branch, &mut sb, AheadBehindFlags::Full, true)
    {
        printf!("{}", b(&sb));
    }
}

fn update_refs_for_switch(
    opts: &CheckoutOpts,
    old_branch_info: &BranchInfo,
    new_branch_info: &mut BranchInfo,
    merge_conflicts: bool,
) {
    let r = the_repository();
    let refs = get_main_ref_store(r);
    let quiet = opts.quiet.get();
    let force_detach = opts.force_detach.get();
    let new_branch = opts.new_branch.borrow().clone();
    let resets = opts.new_branch_force.borrow().is_some();

    if let Some(new_branch) = &new_branch {
        if let Some(orphan) = opts.new_orphan_branch.borrow().as_ref() {
            let log_all_ref_updates = match r.config_get_string("core.logallrefupdates") {
                Some(value) => refs_parse_log_all_ref_updates_config(Some(&value)),
                None => LogRefsConfig::None,
            };
            let refname = [b"refs/heads/", orphan.as_slice()].concat();
            if opts.new_branch_log.get() && !should_autocreate_reflog(log_all_ref_updates, &refname) {
                let mut err = Vec::new();
                if refs.create_reflog(&refname, &mut err) != 0 {
                    eprintf!(_("Can not do reflog for '{}': {}\n"), b(orphan), b(&err));
                    return;
                }
            }
        } else {
            // Not fatal: the error and hint have already been
            // shown, and like "push -u" and "clone" we finish
            // the switch instead of leaving HEAD on the old
            // branch with the worktree already updated.
            let how = CreateBranch {
                force: resets,
                clobber_head_ok: resets,
                reflog: opts.new_branch_log.get(),
                quiet,
                track: opts.track.get(),
                dry_run: false,
            };
            create_branch(r, new_branch, new_branch_info.name(), &how);
        }
        new_branch_info.name = Some(new_branch.clone());
        setup_branch_path(new_branch_info);
    }

    let new_name = new_branch_info.name();
    let msg = getenv("GIT_REFLOG_ACTION").unwrap_or_else(|| {
        let old_desc = match (&old_branch_info.name, old_branch_info.commit) {
            (Some(name), _) => name.clone(),
            (None, Some(commit)) => commit.object.oid.to_string().into_bytes(),
            (None, None) => b"(invalid)".to_vec(),
        };
        xstrfmt!("checkout: moving from {} to {}", b(&old_desc), b(new_name))
    });

    match &new_branch_info.path {
        None if new_name == b"HEAD" && !force_detach => {} // Nothing to do.
        // Switch branches.
        Some(path) if !force_detach => {
            if refs.update_symref(b"HEAD", path, Some(&msg)) < 0 {
                die!("unable to update HEAD");
            }
            if !quiet {
                let name = b(new_name);
                let line = if old_branch_info.path.as_ref() == Some(path) {
                    if resets { tr!("Reset branch '{}'\n", name) } else { tr!("Already on '{}'\n", name) }
                } else if new_branch.is_some() {
                    if opts.branch_exists.get() {
                        tr!("Switched to and reset branch '{}'\n", name)
                    } else {
                        tr!("Switched to a new branch '{}'\n", name)
                    }
                } else {
                    tr!("Switched to branch '{}'\n", name)
                };
                eprintf!("{}", line);
            }
            if let Some(old) = old_branch_info.path.as_ref().filter(|_| old_branch_info.name.is_some())
                && !refs.ref_exists(old)
                && refs.reflog_exists(old)
            {
                refs.delete_reflog(old);
            }
        }
        // No longer on any branch.
        _ => {
            let commit = new_branch_info.commit.unwrap_or_else(|| BUG!("no commit to detach HEAD at"));
            refs.update_ref(Some(&msg), b"HEAD", &commit.object.oid, None, REF_NO_DEREF, ActionOnErr::Die);
            if !quiet {
                if old_branch_info.path.is_some() && advice_enabled(Advice::DetachedHead) && !force_detach {
                    detach_advice(new_name);
                }
                describe_detached_head(tr!("HEAD is now at"), commit);
            }
        }
    }
    let mut flags = 0;
    if !quiet {
        flags |= REMOVE_BRANCH_STATE_VERBOSE;
    }
    if merge_conflicts {
        flags |= REMOVE_BRANCH_STATE_PRESERVE_CONFLICT_LABELS;
    }
    remove_branch_state(r, flags);
    if !quiet && !force_detach && (new_branch_info.path.is_some() || new_name == b"HEAD") {
        report_tracking(new_branch_info);
    }
}

fn describe_one_orphan(sb: &mut Vec<u8>, commit: CommitRef) {
    let r = the_repository();
    addf!(*sb, "  {} ", repo_find_unique_abbrev(r, &commit.object.oid, DEFAULT_ABBREV.get()));
    if commit.parse(r) == 0 {
        pp_commit_easy(CmitFmt::Oneline, commit, sb);
    }
    sb.push(b'\n');
}

const ORPHAN_CUTOFF: usize = 4;

fn suggest_reattach(commit: CommitRef, revs: &mut RevInfo) {
    let mut last = None;
    let mut sb = Vec::new();
    let mut lost = 0;
    while let Some(c) = revs.get_revision() {
        if lost < ORPHAN_CUTOFF {
            describe_one_orphan(&mut sb, c);
        }
        last = Some(c);
        lost += 1;
    }
    match lost.saturating_sub(ORPHAN_CUTOFF) {
        0 => {}
        1 => last.into_iter().for_each(|c| describe_one_orphan(&mut sb, c)),
        more => addf!(sb, "{}", trn!(more as u64, " ... and {} more.\n", " ... and {} more.\n", more)),
    }

    eprintf!(
        "{}",
        trn!(
            lost as u64,
            "Warning: you are leaving {} commit behind, not connected to\nany of your branches:\n\n{}\n",
            "Warning: you are leaving {} commits behind, not connected to\nany of your branches:\n\n{}\n",
            lost,
            b(&sb)
        )
    );

    if advice_enabled(Advice::DetachedHead) {
        eprintf!(
            "{}",
            trn!(
                lost as u64,
                "If you want to keep it by creating a new branch, this may be a good time\nto do so with:\n\n \
                 git branch <new-branch-name> {}\n\n",
                "If you want to keep them by creating a new branch, this may be a good time\nto do so with:\n\n \
                 git branch <new-branch-name> {}\n\n",
                repo_find_unique_abbrev(the_repository(), &commit.object.oid, DEFAULT_ABBREV.get())
            )
        );
    }
}

/// We are about to leave commit that was at the tip of a detached
/// HEAD.  If it is not reachable from any ref, this is the last chance
/// for the user to do so without resorting to reflog.
fn orphaned_commit_warning(old_commit: CommitRef, new_commit: Option<CommitRef>) {
    let r = the_repository();
    let object = old_commit.obj();
    let mut revs = RevInfo::new(r, None);
    setup_revisions(Vec::new(), &mut revs, None);

    object.clear_flags(UNINTERESTING);
    revs.add_pending_object(Some(object), object.oid.to_string().as_bytes());

    get_main_ref_store(r).for_each_ref(&mut |ref_| {
        revs.add_pending_oid(ref_.name, &ref_.oid, UNINTERESTING);
        0
    });
    if let Some(new_commit) = new_commit {
        revs.add_pending_oid(b"HEAD", &new_commit.object.oid, UNINTERESTING);
    }

    if !revs.prepare_walk() {
        die!("internal error in revision walk");
    }
    if !object.has(UNINTERESTING) {
        suggest_reattach(old_commit, &mut revs);
    } else {
        describe_detached_head(tr!("Previous HEAD position was"), old_commit);
    }

    // Clean up objects used, as they will be reused.
    r.parsed_objects.clear_commit_marks(ALL_REV_FLAGS);
}

fn switch_branches(opts: &CheckoutOpts, new_branch_info: &mut BranchInfo) -> i32 {
    let r = the_repository();
    let mut writeout_error = false;
    let mut do_merge = true;

    trace2::cmd_mode("branch");

    let mut old_branch_info = BranchInfo::default();
    if let Ok(head) = get_main_ref_store(r).resolve_ref_unsafe(b"HEAD", 0) {
        old_branch_info.commit = lookup_commit_reference_gently(r, &head.oid, true);
        if head.flags & REF_ISSYMREF != 0 {
            old_branch_info.name = head.name.strip_prefix(b"refs/heads/").map(<[u8]>::to_vec);
            old_branch_info.path = Some(head.name);
        }
    }

    if opts.has_new_orphan_branch() && opts.orphan_from_empty_tree {
        if new_branch_info.name.is_some() {
            BUG!("'switch --orphan' should never accept a commit as starting point");
        }
        new_branch_info.commit = None;
        new_branch_info.name = Some(b"(empty)".to_vec());
    }

    if new_branch_info.name.is_none() {
        new_branch_info.name = Some(b"HEAD".to_vec());
        new_branch_info.commit = old_branch_info.commit;
        let Some(commit) = new_branch_info.commit else { die!("You are on a branch yet to be born") };
        commit.parse_or_die();

        if opts.only_merge_on_switching_branches {
            do_merge = false;
        }
    }

    let stash_label_base = old_branch_info.name.clone().or_else(|| {
        old_branch_info.commit.map(|c| repo_find_unique_abbrev(r, &c.object.oid, DEFAULT_ABBREV.get()).into_bytes())
    });
    let mut autostash_res = None;

    if do_merge {
        let merge = opts.merge();
        let mut ret = merge_working_tree(opts, &old_branch_info, new_branch_info, merge, &mut writeout_error);
        if ret == MERGE_WORKING_TREE_UNPACK_FAILED && merge {
            let autostash_msg = xstrfmt!("autostash while switching to '{}'", b(new_branch_info.name()));
            create_autostash_ref(r, b"CHECKOUT_AUTOSTASH_HEAD", Some(&autostash_msg), true);
            ret = merge_working_tree(opts, &old_branch_info, new_branch_info, false, &mut writeout_error);
            if opts.conflict_style.get() >= 0 {
                let style = conflict_style_name(opts.conflict_style.get());
                git_config_push_parameter(&xstrfmt!("merge.conflictStyle={}", style));
            }
            let labels = StashLabels {
                ours: new_branch_info.name.as_deref(),
                theirs: Some(b"local"),
                base: stash_label_base.as_deref(),
            };
            autostash_res = Some(apply_autostash_ref(r, b"CHECKOUT_AUTOSTASH_HEAD", labels, Some(&autostash_msg)));
        }
        if ret != 0 {
            return if ret < 0 { 1 } else { ret };
        }
    }

    if !opts.quiet.get()
        && old_branch_info.path.is_none()
        && let Some(old_commit) = old_branch_info.commit
        && new_branch_info.commit != Some(old_commit)
    {
        orphaned_commit_warning(old_commit, new_branch_info.commit);
    }

    let conflicts = autostash_res == Some(StashApplyResult::Conflict);
    if conflicts && !opts.quiet.get() {
        eprintf!("\n");
    }

    update_refs_for_switch(opts, &old_branch_info, new_branch_info, conflicts);

    if autostash_res.is_some() {
        r.index().discard();
        r.read_index();

        if let Some(commit) = new_branch_info.commit.filter(|_| !opts.quiet.get()) {
            printf!(_("The following paths have local changes:\n"));
            show_local_changes(commit.obj(), &opts.diff_flags.borrow());
        }
    }

    let ret = post_checkout_hook(old_branch_info.commit, new_branch_info.commit, true);
    i32::from(ret != 0 || writeout_error)
}

fn git_checkout_config(opts: &CheckoutOpts, var: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo) -> i32 {
    match var {
        b"diff.ignoresubmodules" => {
            let Some(value) = value else { return config_error_nonbool(var) };
            handle_ignore_submodules_arg(&mut opts.diff_flags.borrow_mut(), value);
            0
        }
        b"checkout.guess" => {
            opts.dwim_new_local_branch.set(git_config_bool(var, value));
            0
        }
        _ if var.starts_with(b"submodule.") => git_default_submodule_config(var, value),
        _ => git_xmerge_config(var, value, kvi),
    }
}

fn setup_new_branch_info_and_source_tree(
    new_branch_info: &mut BranchInfo,
    opts: &CheckoutOpts,
    mut rev: ObjectId,
    arg: &[u8],
) {
    let r = the_repository();
    // treat '@' as a shortcut for 'HEAD'
    new_branch_info.name = Some(if arg == b"@" { b"HEAD".to_vec() } else { arg.to_vec() });
    setup_branch_path(new_branch_info);

    let path = new_branch_info.path.as_deref().filter(|path| check_refname_format(path, 0));
    match path.and_then(|path| get_main_ref_store(r).read_ref(path)) {
        Some(branch_rev) => rev = branch_rev,
        None => new_branch_info.path = None, // not an existing branch
    }

    new_branch_info.commit = lookup_commit_reference_gently(r, &rev, true);
    let (tree, oid) = match new_branch_info.commit {
        None => (parse_tree_indirect(r, &rev), rev), // not a commit
        Some(commit) => {
            commit.parse_or_die();
            (commit.tree(r), commit.object.oid)
        }
    };
    if tree.is_none() {
        die!("unable to read tree ({})", oid);
    }
    opts.source_tree.set(tree);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CheckoutCommand {
    Checkout,
    Switch,
    Restore,
}

fn advise_disambiguating_remotes(which_command: CheckoutCommand, branch: &[u8], matched_remote_names: &[Vec<u8>]) {
    let cmdname = match which_command {
        CheckoutCommand::Checkout => "checkout",
        CheckoutCommand::Switch => "switch",
        CheckoutCommand::Restore => BUG!("command <3> should not reach advise_disambiguating_remotes"),
    };

    advise!("Branch name '{}' appears in multiple remotes:", b(branch));
    for name in matched_remote_names {
        advise!("  {}", b(name));
    }
    advise!(
        "If you meant to check out a remote tracking branch on <remote>,\n\
         you can do so by fully qualifying the name with the --track option:\n\
         \n    git {} --track <remote>/{}\n\
         \n\
         If you'd like to always have checkouts of an ambiguous name prefer\n\
         one remote, e.g. the 'origin' remote, consider setting\n\
         checkout.defaultRemote=origin in your config.",
        cmdname,
        b(branch)
    );
}

fn parse_remote_branch(
    arg: &[u8],
    could_be_checkout_paths: bool,
    which_command: CheckoutCommand,
) -> Option<(Vec<u8>, ObjectId)> {
    let found = unique_tracking_name(the_repository(), arg);
    let num_matches = found.remote_names.len();

    if found.unique.is_some() && could_be_checkout_paths {
        die!(
            "'{}' could be both a local file and a tracking branch.\n\
             Please use -- (and optionally --no-guess) to disambiguate",
            b(arg)
        );
    }

    if found.unique.is_none() && num_matches > 1 {
        if advice_enabled(Advice::CheckoutAmbiguousRemoteBranchName) {
            advise_disambiguating_remotes(which_command, arg, &found.remote_names);
        }
        die!("'{}' matched multiple ({}) remote tracking branches", b(arg), num_matches);
    }

    found.unique
}

/// Returns the number of consumed arguments.
fn parse_branchname_arg(
    argv: &[Vec<u8>],
    dwim_new_local_branch_ok: bool,
    which_command: CheckoutCommand,
    new_branch_info: &mut BranchInfo,
    opts: &CheckoutOpts,
) -> usize {
    let r = the_repository();
    let argc = argv.len();
    let mut has_dash_dash = false;

    // case 1: git checkout <ref> -- [<paths>]
    //
    //   <ref> must be a valid tree, everything after the '--' must be
    //   a path.
    //
    // case 2: git checkout -- [<paths>]
    //
    //   everything after the '--' must be paths.
    //
    // case 3: git checkout <something> [--]
    //
    //   (a) If <something> is a commit, that is to
    //       switch to the branch or detach HEAD at it.  As a special case,
    //       if <something> is A...B (missing A or B means HEAD but you can
    //       omit at most one side), and if there is a unique merge base
    //       between A and B, A...B names that merge base.
    //
    //   (b) If <something> is _not_ a commit, either "--" is present
    //       or <something> is not a path, no -t or -b was given,
    //       and there is a tracking branch whose name is <something>
    //       in one and only one remote (or if the branch exists on the
    //       remote named in checkout.defaultRemote), then this is a
    //       short-hand to fork local <something> from that
    //       remote-tracking branch.
    //
    //   (c) Otherwise, if "--" is present, treat it like case (1).
    //
    //   (d) Otherwise :
    //       - if it's a reference, treat it like case (1)
    //       - else if it's a path, treat it like case (2)
    //       - else: fail.
    //
    // case 4: git checkout <something> <paths>
    //
    //   The first argument must not be ambiguous.
    //   - If it's *only* a reference, treat it like case (1).
    //   - If it's only a path, treat it like case (2).
    //   - else: fail.
    if argc == 0 {
        return 0;
    }

    if !opts.accept_pathspec {
        if argc > 1 {
            die!("only one reference expected");
        }
        has_dash_dash = true; // helps disambiguate
    }

    match argv.iter().position(|arg| opts.accept_pathspec && arg == b"--") {
        Some(0) => return 1,             // case (2)
        Some(1) => has_dash_dash = true, // case (3) or (1)
        Some(n) => {
            die!(Q_(n as u64, "only one reference expected, {} given.", "only one reference expected, {} given."), n)
        }
        None => {}
    }
    opts.count_checkout_paths.set(!opts.quiet.get() && !has_dash_dash);

    let mut arg = if argv[0] == b"-" { b"@{-1}".to_vec() } else { argv[0].clone() };

    let rev = repo_get_oid_mb(r, &arg).or_else(|| {
        // Either case (3) or (4), with <something> not being
        // a commit, or an attempt to use case (1) with an
        // invalid ref.
        //
        // It's likely an error, but we need to find out if
        // we should auto-create the branch, case (3).(b).
        let mut recover_with_dwim = dwim_new_local_branch_ok;

        let could_be_checkout_paths = !has_dash_dash && check_filename(opts.prefix, &arg);

        if !has_dash_dash && !no_wildcard(&arg) {
            recover_with_dwim = false;
        }

        // Accept "git checkout foo", "git checkout foo --"
        // and "git switch foo" as candidates for dwim.
        if !(argc == 1 && !has_dash_dash) && !(argc == 2 && has_dash_dash) && opts.accept_pathspec {
            recover_with_dwim = false;
        }

        if recover_with_dwim
            && let Some((remote, oid)) = parse_remote_branch(&arg, could_be_checkout_paths, which_command)
        {
            // DWIMmed to create local branch, case (3).(b)
            *opts.new_branch.borrow_mut() = Some(std::mem::replace(&mut arg, remote));
            return Some(oid);
        }
        if has_dash_dash {
            die!("invalid reference: {}", b(&arg));
        }
        None
    });
    let Some(rev) = rev else { return 0 };

    // we can't end up being in (2) anymore, eat the argument
    setup_new_branch_info_and_source_tree(new_branch_info, opts, rev, &arg);

    if !has_dash_dash {
        // case (3).(d) -> (1)
        // Do not complain the most common case
        //	git checkout branch
        // even if there happen to be a file called 'branch';
        // it would be extremely annoying.
        if argc > 1 {
            verify_non_filename(r, opts.prefix, &arg);
        }
        return 1;
    }
    if opts.accept_pathspec { 2 } else { 1 }
}

fn switch_unborn_to_new_branch(opts: &CheckoutOpts) -> i32 {
    trace2::cmd_mode("unborn");

    let new_branch = opts.new_branch.borrow();
    let Some(new_branch) = new_branch.as_ref() else { die!("You are on a branch yet to be born") };
    let branch_ref = [b"refs/heads/", new_branch.as_slice()].concat();
    let status = get_main_ref_store(the_repository()).update_symref(b"HEAD", &branch_ref, Some(b"checkout -b"));
    if !opts.quiet.get() {
        eprintf!(_("Switched to a new branch '{}'\n"), b(new_branch));
    }
    status
}

fn die_expecting_a_branch(branch_info: &BranchInfo) -> ! {
    let name = branch_info.name();
    let code = match repo_dwim_ref(the_repository(), name, false) {
        (1, Some((_, ref_))) => {
            if let Some(ref_) = ref_.strip_prefix(b"refs/tags/") {
                die_message!("a branch is expected, got tag '{}'", b(ref_))
            } else if let Some(ref_) = ref_.strip_prefix(b"refs/remotes/") {
                die_message!("a branch is expected, got remote branch '{}'", b(ref_))
            } else {
                die_message!("a branch is expected, got '{}'", b(&ref_))
            }
        }
        _ if branch_info.commit.is_some() => die_message!("a branch is expected, got commit '{}'", b(name)),
        // This case should never happen because we already die() on
        // non-commit, but just in case.
        _ => die_message!("a branch is expected, got '{}'", b(name)),
    };

    if advice_enabled(Advice::SuggestDetachingHead) {
        advise!("If you want to detach HEAD at the commit, try again with the --detach option.");
    }

    exit(code)
}

/// die if attempting to checkout an existing branch that is in use
/// in another worktree, unless ignore-other-wortrees option is given.
/// The check is bypassed when the branch is already the current one,
/// as it will not make things any worse.
fn die_if_switching_to_a_branch_in_use(opts: &CheckoutOpts, full_ref: &[u8]) {
    if opts.ignore_other_worktrees.get() {
        return;
    }
    if let Ok(head) = get_main_ref_store(the_repository()).resolve_ref_unsafe(b"HEAD", 0)
        && (head.flags & REF_ISSYMREF == 0 || head.name != full_ref)
    {
        die_if_checked_out(full_ref, true);
    }
}

fn checkout_branch(opts: &CheckoutOpts, new_branch_info: &mut BranchInfo) -> i32 {
    let r = the_repository();
    let (new_branch, force_detach) = (opts.has_new_branch(), opts.force_detach.get());
    let noop_switch = new_branch_info.name.is_none() && !new_branch && !force_detach;
    let not_with = |a: &str, with: &str| die!("'{}' cannot be used with '{}'", a, with);

    if opts.pathspec.nr() != 0 {
        die!("paths cannot be used with switching branches");
    }

    if opts.patch_mode.get() {
        die!("'{}' cannot be used with switching branches", "--patch");
    }

    if opts.overlay_mode.get().is_some() {
        die!("'{}' cannot be used with switching branches", "--[no]-overlay");
    }

    if opts.writeout_stage.get() != 0 {
        if noop_switch {
            die!("'{}' needs the paths to check out", "--ours/--theirs");
        }
        die!("'{}' cannot be used with switching branches", "--ours/--theirs");
    }

    if opts.force.get() && opts.merge() {
        not_with("-f", "-m");
    }

    if opts.discard_changes.get() && opts.merge() {
        not_with("--discard-changes", "--merge");
    }

    if force_detach && new_branch {
        not_with("--detach", "-b/-B/--orphan");
    }

    let track = opts.track.get() != BranchTrack::Unspecified;
    if opts.has_new_orphan_branch() {
        if track {
            not_with("--orphan", "-t");
        }
        if opts.orphan_from_empty_tree && new_branch_info.name.is_some() {
            die!("'{}' cannot take <start-point>", "--orphan");
        }
    } else if force_detach {
        if track {
            not_with("--detach", "-t");
        }
    } else if !track {
        opts.track.set(r.cfg().branch_track.get());
    }

    if new_branch_info.name.is_some() && new_branch_info.commit.is_none() {
        die!("Cannot switch branch to a non-commit '{}'", b(new_branch_info.name()));
    }

    if noop_switch && !opts.switch_branch_doing_nothing_is_ok {
        die!("missing branch or commit argument");
    }

    if !opts.implicit_detach
        && !force_detach
        && !new_branch
        && new_branch_info.name.is_some()
        && new_branch_info.path.is_none()
    {
        die_expecting_a_branch(new_branch_info);
    }

    if !opts.can_switch_when_in_progress {
        die_if_some_operation_in_progress();
    }

    // "git checkout <branch>"
    if let Some(path) = new_branch_info.path.as_ref().filter(|_| !force_detach && !new_branch) {
        die_if_switching_to_a_branch_in_use(opts, path);
    }

    // "git checkout -B <branch>"
    if let Some(name) = opts.new_branch_force.borrow().as_ref() {
        die_if_switching_to_a_branch_in_use(opts, &[b"refs/heads/", name.as_slice()].concat());
    }

    if new_branch_info.commit.is_none()
        && new_branch
        && let Ok(head) = get_main_ref_store(r).resolve_ref_unsafe(b"HEAD", 0)
        && head.flags & REF_ISSYMREF != 0
        && head.oid.is_null()
    {
        return switch_unborn_to_new_branch(opts);
    }
    switch_branches(opts, new_branch_info)
}

fn common_options(opts: &CheckoutOpts) -> Vec<Opt<'_>> {
    vec![
        opt_quiet(&opts.quiet, "suppress progress reporting"),
        opt_recurse_submodules_worktree_updater("checkout", "control recursive updating of submodules"),
        opt_bool(0, "progress", &opts.show_progress, "force progress reporting"),
        opt_bool(b'm', "merge", &opts.merge, "perform a 3-way merge with the new branch"),
        opt_callback(0, "conflict", "style", "conflict style (merge, diff3, or zdiff3)", |_, arg, unset| {
            // parse_opt_conflict()
            let Some(arg) = arg.filter(|_| !unset) else {
                opts.conflict_style.set(-1);
                return 0;
            };
            opts.conflict_style.set(parse_conflict_style_name(arg).unwrap_or(-1));
            if opts.conflict_style.get() < 0 {
                return error!("unknown conflict style '{}'", b(arg));
            }
            // --conflict overrides a previous --no-merge
            if opts.merge.get() == 0 {
                opts.merge.set(-1);
            }
            0
        }),
    ]
}

fn common_switch_branch_options(opts: &CheckoutOpts) -> Vec<Opt<'_>> {
    let modes = [BranchTrack::Never, BranchTrack::Explicit, BranchTrack::Inherit];
    vec![
        opt_bool(b'd', "detach", &opts.force_detach, "detach HEAD at named commit"),
        opt_callback(
            b't',
            "track",
            "(direct|inherit)",
            "set branch tracking configuration",
            parse_opt_tracking_mode(&opts.track, modes),
        )
        .flags(PARSE_OPT_OPTARG),
        opt_force(&opts.force, "force checkout (throw away local modifications)", PARSE_OPT_NOCOMPLETE),
        opt_string(0, "orphan", &opts.new_orphan_branch, "new-branch", "new unborn branch"),
        opt_bool(0, "overwrite-ignore", &opts.overwrite_ignore, "update ignored files (default)")
            .flags(PARSE_OPT_NOCOMPLETE),
        opt_bool(
            0,
            "ignore-other-worktrees",
            &opts.ignore_other_worktrees,
            "do not check if another worktree is using this branch",
        ),
    ]
}

fn checkout_path_options(opts: &CheckoutOpts) -> Vec<Opt<'_>> {
    vec![
        opt_set_int(b'2', "ours", &opts.writeout_stage, "checkout our version for unmerged files", 2)
            .flags(PARSE_OPT_NONEG),
        opt_set_int(b'3', "theirs", &opts.writeout_stage, "checkout their version for unmerged files", 3)
            .flags(PARSE_OPT_NONEG),
        opt_bool(b'p', "patch", &opts.patch_mode, "select hunks interactively"),
        opt_diff_unified(&opts.patch_context),
        opt_diff_interhunk_context(&opts.patch_interhunk_context),
        opt_bool(
            0,
            "ignore-skip-worktree-bits",
            &opts.ignore_skipworktree,
            "do not limit pathspecs to sparse entries only",
        ),
        opt_pathspec_from_file(&opts.pathspec_from_file),
        opt_pathspec_file_nul(&opts.pathspec_file_nul),
    ]
}

const CHECKOUT_USAGE: &[&str] =
    &["git checkout [<options>] <branch>", "git checkout [<options>] [<branch>] -- <file>..."];
const SWITCH_BRANCH_USAGE: &[&str] = &["git switch [<options>] [<branch>]"];
const RESTORE_USAGE: &[&str] = &["git restore [<options>] [--source=<branch>] <file>..."];

/// `checkout_main()`. `options` returns the option table.
fn checkout_main(
    mut args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    mut opts: CheckoutOpts,
    options: impl FnOnce(&CheckoutOpts) -> Vec<Opt<'_>>,
    which_command: CheckoutCommand,
) -> i32 {
    let r = the_repository();
    let usagestr = match which_command {
        CheckoutCommand::Checkout => CHECKOUT_USAGE,
        CheckoutCommand::Switch => SWITCH_BRANCH_USAGE,
        CheckoutCommand::Restore => RESTORE_USAGE,
    };
    // create-branch option (either b or c)
    let cb_option = if which_command == CheckoutCommand::Switch { 'c' } else { 'b' };

    repo_config(Some(r), &mut |var, value, kvi| git_checkout_config(&opts, var, value, kvi));
    if r.has_git_dir() {
        r.settings_mut().command_requires_full_index = false;
    }

    let parseopt_flags = if opts.accept_pathspec && opts.accept_ref { PARSE_OPT_KEEP_DASHDASH } else { 0 };
    let argc = parse_options(&mut args, prefix, &options(&opts), usagestr, parseopt_flags);
    let mut argv = &args[..argc];

    let patch_mode = opts.patch_mode.get();
    for (value, name) in [(&opts.patch_context, "--unified"), (&opts.patch_interhunk_context, "--inter-hunk-context")] {
        if value.get() < -1 {
            die!("'{}' cannot be negative", name);
        }
    }

    if !patch_mode {
        let requires = |name: &str| die!("the option '{}' requires '{}'", name, "--patch");
        if opts.patch_context.get() != -1 {
            requires("--unified");
        }
        if opts.patch_interhunk_context.get() != -1 {
            requires("--inter-hunk-context");
        }
        if !opts.auto_advance.get() {
            requires("--no-auto-advance");
        }
    }

    if opts.show_progress.get().is_none() {
        opts.show_progress.set(Some(!opts.quiet.get() && isatty(2)));
    }

    // --conflicts implies --merge
    if opts.merge.get() == -1 {
        opts.merge.set(i32::from(opts.conflict_style.get() >= 0));
    }

    if opts.force.get() {
        opts.discard_changes.set(true);
        opts.ignore_unmerged_opt.set("--force");
        opts.ignore_unmerged.set(true);
    }

    let given = [&opts.new_branch, &opts.new_branch_force, &opts.new_orphan_branch];
    if given.iter().filter(|name| name.borrow().is_some()).count() > 1 {
        die!(
            "options '-{}', '-{}', and '{}' cannot be used together",
            cb_option,
            cb_option.to_ascii_uppercase(),
            "--orphan"
        );
    }

    if opts.overlay_mode.get() == Some(true) && patch_mode {
        die!("options '{}' and '{}' cannot be used together", "-p", "--overlay");
    }

    let given = opts.checkout_index.get() >= 0 || opts.checkout_worktree.get() >= 0;
    for flag in [&opts.checkout_index, &opts.checkout_worktree] {
        if flag.get() < 0 {
            flag.set(if given { 0 } else { -flag.get() - 1 });
        }
    }
    // convenient shortcut: "git restore --staged [--worktree]" equals
    // "git restore --staged [--worktree] --source HEAD"
    if opts.from_treeish.borrow().is_none() && opts.checkout_index.get() != 0 {
        *opts.from_treeish.borrow_mut() = Some(b"HEAD".to_vec());
    }

    // From here on, new_branch will contain the branch to be checked out,
    // and new_branch_force and new_orphan_branch will tell us which one of
    // -b/-B/-c/-C/--orphan is being used.
    for other in [&opts.new_branch_force, &opts.new_orphan_branch] {
        if other.borrow().is_some() {
            opts.new_branch.replace(other.borrow().clone());
        }
    }

    // --track without -c/-C/-b/-B/--orphan should DWIM
    if opts.track.get() != BranchTrack::Unspecified && !opts.has_new_branch() {
        let Some(argv0) = argv.first().filter(|arg| *arg != b"--") else { die!("--track needs a branch name") };
        let argv0 = argv0.strip_prefix(b"refs/").unwrap_or(argv0);
        let argv0 = argv0.strip_prefix(b"remotes/").unwrap_or(argv0);
        let name = argv0.iter().position(|&c| c == b'/').map(|slash| &argv0[slash + 1..]);
        let Some(name) = name.filter(|name| !name.is_empty()) else {
            die!("missing branch name; try -{}", cb_option);
        };
        *opts.new_branch.borrow_mut() = Some(name.to_vec());
    }

    // Extract branch name from command line arguments, so
    // all that is left is pathspecs.
    //
    // Handle
    //
    //  1) git checkout <tree> -- [<paths>]
    //  2) git checkout -- [<paths>]
    //  3) git checkout <something> [<paths>]
    //
    // including "last branch" syntax and DWIM-ery for names of
    // remote branches, erroring out for invalid or ambiguous cases.
    let mut new_branch_info = BranchInfo::default();
    let from_treeish = opts.from_treeish.borrow().clone();
    if !argv.is_empty() && opts.accept_ref {
        let dwim_ok = !patch_mode
            && opts.dwim_new_local_branch.get()
            && opts.track.get() == BranchTrack::Unspecified
            && !opts.has_new_branch();
        let n = parse_branchname_arg(argv, dwim_ok, which_command, &mut new_branch_info, &opts);
        argv = &argv[n..];
    } else if let Some(from_treeish) = from_treeish.filter(|_| !opts.accept_ref) {
        let Some(rev) = repo_get_oid_mb(r, &from_treeish) else {
            die!("could not resolve '{}'", b(&from_treeish));
        };
        setup_new_branch_info_and_source_tree(&mut new_branch_info, &opts, rev, &from_treeish);
    }

    if !argv.is_empty() {
        opts.pathspec = parse_pathspec(0, if patch_mode { PATHSPEC_PREFIX_ORIGIN } else { 0 }, prefix, argv);

        if opts.pathspec.nr() == 0 {
            die!("invalid path specification");
        }

        // Try to give more helpful suggestion.
        // new_branch && argc > 1 will be caught later.
        if let Some(new_branch) = opts.new_branch.borrow().as_ref()
            && argv.len() == 1
            && new_branch_info.commit.is_none()
        {
            die!("'{}' is not a commit and a branch '{}' cannot be created from it", b(&argv[0]), b(new_branch));
        }

        if opts.force_detach.get() {
            die!("git checkout: --detach does not take a path argument '{}'", b(&argv[0]));
        }
    }

    if let Some(file) = opts.pathspec_from_file.take() {
        if opts.pathspec.nr() != 0 {
            die!("'{}' and pathspec arguments cannot be used together", "--pathspec-from-file");
        }

        if opts.force_detach.get() {
            die!("options '{}' and '{}' cannot be used together", "--pathspec-from-file", "--detach");
        }

        if patch_mode {
            die!("options '{}' and '{}' cannot be used together", "--pathspec-from-file", "--patch");
        }

        opts.pathspec = parse_pathspec_file(0, 0, prefix, &file, opts.pathspec_file_nul.get());
    } else if opts.pathspec_file_nul.get() {
        die!("the option '{}' requires '{}'", "--pathspec-file-nul", "--pathspec-from-file");
    }

    opts.pathspec.recursive = true;

    if opts.pathspec.nr() != 0 {
        let modes = [opts.writeout_stage.get() != 0, opts.force.get(), opts.merge()];
        if modes.into_iter().filter(|given| *given).count() > 1 {
            die!(
                "git checkout: --ours/--theirs, --force and --merge are incompatible when\n\
                 checking out of the index."
            );
        }
    } else if opts.accept_pathspec && !opts.empty_pathspec_ok && !patch_mode {
        // patch mode is special
        die!("you must specify path(s) to restore");
    }

    if let Some(new_branch) = opts.new_branch.borrow().as_ref() {
        let mut buf = Vec::new();
        opts.branch_exists.set(if opts.new_branch_force.borrow().is_some() {
            validate_branchname(new_branch, &mut buf)
        } else {
            validate_new_branchname(new_branch, &mut buf, false)
        });
    }

    if patch_mode || opts.pathspec.nr() != 0 {
        checkout_paths(&opts, &new_branch_info)
    } else {
        checkout_branch(&opts, &mut new_branch_info)
    }
}

pub fn cmd_checkout(args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    // For "git checkout -b <branch>", the user expects
    // the same behavior as 'git switch -c <branch>'.
    let creates = args.len() == 3 && args[1] == b"-b";
    let opts = CheckoutOpts {
        dwim_new_local_branch: Cell::new(true),
        switch_branch_doing_nothing_is_ok: !creates,
        only_merge_on_switching_branches: creates,
        accept_ref: true,
        accept_pathspec: true,
        implicit_detach: true,
        can_switch_when_in_progress: true,
        empty_pathspec_ok: true,
        checkout_index: Cell::new(-2),    // default on
        checkout_worktree: Cell::new(-2), // default on
        ..CheckoutOpts::new(prefix)
    };
    fn options(opts: &CheckoutOpts) -> Vec<Opt<'_>> {
        let mut options = vec![
            opt_string(b'b', "", &opts.new_branch, "branch", "create and checkout a new branch"),
            opt_string(b'B', "", &opts.new_branch_force, "branch", "create/reset and checkout a branch"),
            opt_bool(b'l', "", &opts.new_branch_log, "create reflog for new branch"),
            opt_bool(0, "guess", &opts.dwim_new_local_branch, "second guess 'git checkout <no-such-branch>' (default)"),
            opt_bool(0, "overlay", &opts.overlay_mode, "use overlay mode (default)"),
            opt_bool(
                0,
                "auto-advance",
                &opts.auto_advance,
                "auto advance to the next file when selecting hunks interactively",
            ),
        ];
        options.extend(common_options(opts));
        options.extend(common_switch_branch_options(opts));
        options.extend(checkout_path_options(opts));
        options
    }
    checkout_main(args, prefix, opts, options, CheckoutCommand::Checkout)
}

pub fn cmd_switch(args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let opts = CheckoutOpts {
        dwim_new_local_branch: Cell::new(true),
        accept_ref: true,
        only_merge_on_switching_branches: true,
        orphan_from_empty_tree: true,
        ..CheckoutOpts::new(prefix)
    };
    fn options(opts: &CheckoutOpts) -> Vec<Opt<'_>> {
        let mut options = vec![
            opt_string(b'c', "create", &opts.new_branch, "branch", "create and switch to a new branch"),
            opt_string(b'C', "force-create", &opts.new_branch_force, "branch", "create/reset and switch to a branch"),
            opt_bool(0, "guess", &opts.dwim_new_local_branch, "second guess 'git switch <no-such-branch>'"),
            opt_bool(0, "discard-changes", &opts.discard_changes, "throw away local modifications"),
        ];
        options.extend(common_options(opts));
        options.extend(common_switch_branch_options(opts));
        options
    }
    checkout_main(args, prefix, opts, options, CheckoutCommand::Switch)
}

pub fn cmd_restore(args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let opts = CheckoutOpts {
        accept_pathspec: true,
        overlay_mode: Cell::new(Some(false)),
        checkout_index: Cell::new(-1),    // default off
        checkout_worktree: Cell::new(-2), // default on
        ignore_unmerged_opt: Cell::new("--ignore-unmerged"),
        ..CheckoutOpts::new(prefix)
    };
    fn options(opts: &CheckoutOpts) -> Vec<Opt<'_>> {
        let mut options = vec![
            opt_string(b's', "source", &opts.from_treeish, "<tree-ish>", "which tree-ish to checkout from"),
            opt_bool(b'S', "staged", &opts.checkout_index, "restore the index"),
            opt_bool(b'W', "worktree", &opts.checkout_worktree, "restore the working tree (default)"),
            opt_bool(0, "ignore-unmerged", &opts.ignore_unmerged, "ignore unmerged entries"),
            opt_bool(0, "overlay", &opts.overlay_mode, "use overlay mode"),
        ];
        options.extend(common_options(opts));
        options.extend(checkout_path_options(opts));
        options
    }
    checkout_main(args, prefix, opts, options, CheckoutCommand::Restore)
}

fn die_if_some_operation_in_progress() {
    let state = wt_status_get_state(the_repository(), false);
    if state.merge_in_progress {
        die!("cannot switch branch while merging\nConsider \"git merge --quit\" or \"git worktree add\".");
    }
    if state.am_in_progress {
        die!(
            "cannot switch branch in the middle of an am session\nConsider \"git am --quit\" or \"git worktree add\"."
        );
    }
    if state.rebase_interactive_in_progress || state.rebase_in_progress {
        die!("cannot switch branch while rebasing\nConsider \"git rebase --quit\" or \"git worktree add\".");
    }
    if state.cherry_pick_in_progress {
        die!("cannot switch branch while cherry-picking\nConsider \"git cherry-pick --quit\" or \"git worktree add\".");
    }
    if state.revert_in_progress {
        die!("cannot switch branch while reverting\nConsider \"git revert --quit\" or \"git worktree add\".");
    }
    if state.bisect_in_progress {
        warning!("you are switching branch while bisecting");
    }
}
