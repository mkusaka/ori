//! Merging trees into the index and the working tree. Ported from
//! unpack-trees.c.

use crate::advice::{Advice, advice_enabled};
use crate::attr::{GitAttrDirection, git_attr_set_direction};
use crate::cache_entry::{
    CE_ADDED, CE_CONFLICTED, CE_FSMONITOR_VALID, CE_HASHED, CE_MATCHED, CE_NEW_SKIP_WORKTREE, CE_REMOVE,
    CE_SKIP_WORKTREE, CE_STAGEMASK, CE_UNPACKED, CE_UPDATE, CE_UPDATE_IN_BASE, CE_VALID, CE_WT_REMOVE, CacheEntry,
    CeRef, ce_to_dtype, create_ce_flags,
};
use crate::cache_tree::{WRITE_TREE_REPAIR, WRITE_TREE_SILENT};
use crate::convert::CheckoutMetadata;
use crate::dir::{
    DIR_SHOW_IGNORED, DirStruct, PatternList, PatternMatch, get_sparse_checkout_patterns,
    path_in_cone_mode_sparse_checkout, read_directory, untracked_cache_invalidate_path,
};
use crate::entry::{Checkout, checkout_entry, enable_delayed_checkout, finish_delayed_checkout, unlink_entry};
use crate::environment::fspathcmp;
use crate::gettext::gettext;
use crate::object::{S_IFDIR, S_IFREG, create_ce_mode, s_isdir};
use crate::parallel_checkout::{
    get_parallel_checkout_configs, init_parallel_checkout, pc_queue_size, run_parallel_checkout,
};
use crate::path::file_exists;
use crate::pathspec::Pathspec;
use crate::progress::{Progress, start_delayed_progress};
use crate::promisor_remote::repo_has_promisor_remote;
use crate::read_cache::{
    ADD_CACHE_OK_TO_ADD, ADD_CACHE_OK_TO_REPLACE, CE_ENTRY_CHANGED, CE_MATCH_IGNORE_SKIP_WORKTREE,
    CE_MATCH_IGNORE_VALID, IndexState, SPLIT_INDEX_ORDERED, SparseIndexMode, make_empty_transient_cache_entry,
};
use crate::refs::repo_resolve_gitlink_ref;
use crate::repository::Repository;
use crate::setup::original_cwd;
use crate::submodule::{
    SUBMODULE_MOVE_HEAD_DRY_RUN, SUBMODULE_MOVE_HEAD_FORCE, should_update_submodules, submodule_from_ce,
    submodule_move_head,
};
use crate::submodule_config::repo_read_gitmodules;
use crate::symlinks::{LeadingPath, check_leading_path, invalidate_lstat_cache, remove_scheduled_dirs};
use crate::trace::performance_enter;
use crate::trace2;
use crate::tree::{df_name_compare, name_compare};
use crate::tree_walk::{
    NameEntry, TraverseInfo, TreeDesc, fill_tree_descriptor, make_traverse_path, traverse_path_len, traverse_trees,
};
use crate::usage::{b, errno, error_c, set_errno, warning_c};
use crate::wrapper::lstat;
use libc::stat as Stat;
use std::cell::{Cell, OnceCell, RefCell};
use std::cmp::Ordering;
use std::rc::Rc;

pub const MAX_UNPACK_TREES: usize = 8;

/// `enum unpack_trees_error_types`: errors, and warnings after `NbErrorTypes`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(usize)]
pub enum UnpackError {
    WouldOverwrite,
    NotUptodateFile,
    NotUptodateDir,
    CwdInTheWay,
    WouldLoseUntrackedOverwritten,
    WouldLoseUntrackedRemoved,
    BindOverlap,
    WouldLoseSubmodule,
    /// `NB_UNPACK_TREES_ERROR_TYPES`
    NbErrorTypes,
    SparseNotUptodateFile,
    SparseUnmergedFile,
    SparseOrphanedNotOverwritten,
}

const NB_ERROR_TYPES: usize = UnpackError::NbErrorTypes as usize;
const NB_WARNING_TYPES: usize = UnpackError::SparseOrphanedNotOverwritten as usize + 1;

/// Error messages expected by scripts out of plumbing commands such as
/// read-tree.  Non-scripted Porcelain is not required to use these messages and
/// in fact are encouraged to reword them to better suit their particular
/// situation better.  See how "git checkout" and "git merge" replaces them using
/// setup_unpack_trees_porcelain(), for example.
const UNPACK_PLUMBING_ERRORS: [&str; NB_WARNING_TYPES] = [
    "Entry '%s' would be overwritten by merge. Cannot merge.",
    "Entry '%s' not uptodate. Cannot merge.",
    "Updating '%s' would lose untracked files in it",
    "Refusing to remove '%s' since it is the current working directory.",
    "Untracked working tree file '%s' would be overwritten by merge.",
    "Untracked working tree file '%s' would be removed by merge.",
    "Entry '%s' overlaps with '%s'.  Cannot bind.",
    "Submodule '%s' cannot checkout new HEAD.",
    "",
    "Path '%s' not uptodate; will not remove from working tree.",
    "Path '%s' unmerged; will not remove from working tree.",
    "Path '%s' already present; will not overwrite with sparse update.",
];

/// `enum unpack_trees_reset_type`
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum UnpackReset {
    #[default]
    None,
    ProtectUntracked,
    OverwriteUntracked,
}

/// The entries of a path: that of the index if `merge` is set, followed by those
/// of the trees. For the result see [`oneway_merge`] and its siblings.
pub type MergeFn<'a> = Box<dyn Fn(&[Option<CeRef>], &UnpackTreesOptions<'_>) -> i32 + 'a>;

type Src = [Option<CeRef>; MAX_UNPACK_TREES + 1];
type Names<'a> = [Option<NameEntry<'a>>];

/// `struct unpack_trees_options`. A value can be used for one operation only.
pub struct UnpackTreesOptions<'a> {
    pub merge: bool,
    pub update: bool,
    pub preserve_ignored: bool,
    pub clone: bool,
    pub index_only: bool,
    pub trivial_merges_only: bool,
    pub verbose_update: bool,
    pub aggressive: bool,
    pub skip_unmerged: bool,
    pub initial_checkout: bool,
    pub diff_index_cached: bool,
    pub skip_sparse_checkout: Cell<bool>,
    pub quiet: bool,
    /// Set by a callback that fails because it knows enough.
    pub exiting_early: Cell<bool>,
    pub dry_run: bool,
    pub skip_cache_tree_update: bool,
    pub reset: UnpackReset,
    pub prefix: Option<Vec<u8>>,
    pub super_prefix: Option<Vec<u8>>,
    pub pathspec: Option<&'a Pathspec>,
    pub func: Option<MergeFn<'a>>,
    pub head_idx: usize,
    pub dst_index: Option<Rc<IndexState>>,
    pub src_index: Rc<IndexState>,
    pub meta: CheckoutMetadata,
    /// Used by read-tree debugging.
    pub debug_unpack: bool,

    /// Stands for a directory where another tree has a file, or the reverse.
    df_conflict_entry: OnceCell<CeRef>,
    nontrivial_merge: Cell<bool>,
    show_all_errors: Cell<bool>,
    merge_size: Cell<usize>,
    cache_bottom: Cell<usize>,
    msgs: [Option<Vec<u8>>; NB_WARNING_TYPES],
    /// The paths that each of the messages is about.
    unpack_rejects: RefCell<[Vec<Vec<u8>>; NB_WARNING_TYPES]>,
    result: RefCell<Rc<IndexState>>,
    pl: RefCell<Option<Rc<PatternList>>>,
    /// Taken out while in use.
    dir: RefCell<Option<DirStruct>>,
}

impl<'a> UnpackTreesOptions<'a> {
    pub fn new(src_index: Rc<IndexState>) -> UnpackTreesOptions<'a> {
        let result = RefCell::new(Rc::new(IndexState::new(src_index.repo)));
        UnpackTreesOptions {
            merge: false,
            update: false,
            preserve_ignored: false,
            clone: false,
            index_only: false,
            trivial_merges_only: false,
            verbose_update: false,
            aggressive: false,
            skip_unmerged: false,
            initial_checkout: false,
            diff_index_cached: false,
            skip_sparse_checkout: Cell::new(false),
            quiet: false,
            exiting_early: Cell::new(false),
            dry_run: false,
            skip_cache_tree_update: false,
            reset: UnpackReset::None,
            prefix: None,
            super_prefix: None,
            pathspec: None,
            func: None,
            head_idx: 0,
            dst_index: None,
            src_index,
            meta: CheckoutMetadata::default(),
            debug_unpack: false,
            df_conflict_entry: OnceCell::new(),
            nontrivial_merge: Cell::new(false),
            show_all_errors: Cell::new(false),
            merge_size: Cell::new(0),
            cache_bottom: Cell::new(0),
            msgs: Default::default(),
            unpack_rejects: RefCell::default(),
            result,
            pl: RefCell::default(),
            dir: RefCell::default(),
        }
    }

    /// The number of trees that are being merged.
    pub fn merge_size(&self) -> usize {
        self.merge_size.get()
    }

    /// Whether this is the entry that stands for a directory/file conflict.
    pub fn is_df_conflict(&self, ce: Option<&CeRef>) -> bool {
        matches!((ce, self.df_conflict_entry.get()), (Some(ce), Some(dfc)) if ce.is(dfc))
    }

    /// The entry unless there is none or a directory/file conflict.
    fn real<'c>(&self, ce: &'c Option<CeRef>) -> Option<&'c CeRef> {
        ce.as_ref().filter(|ce| !self.is_df_conflict(Some(ce)))
    }

    fn result(&self) -> Rc<IndexState> {
        self.result.borrow().clone()
    }

    fn discard_result(&self) -> Rc<IndexState> {
        self.result.replace(Rc::new(IndexState::new(self.src_index.repo)))
    }

    /// `ERRORMSG()`: a format of C, whose arguments are paths.
    fn message(&self, e: usize) -> &[u8] {
        self.msgs[e].as_deref().unwrap_or(UNPACK_PLUMBING_ERRORS[e].as_bytes())
    }

    /// `unpack_repo()`: all sources of the repository must match.
    fn repo(&self) -> &'static Repository {
        let repo = self.src_index.repo;
        if self.dst_index.as_ref().is_some_and(|dst| !std::ptr::eq(dst.repo, repo)) {
            BUG!("{} != o->dst_index->repo", "o->src_index->repo");
        }
        repo
    }

    fn super_prefixed(&self, path: &[u8]) -> Vec<u8> {
        [self.super_prefix.as_deref().unwrap_or_default(), path].concat()
    }
}

/// Fills paths into a message.
fn fill(format: &[u8], args: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut next = 0;
    let mut rest = format;
    while let Some(at) = rest.iter().position(|&c| c == b'%') {
        out.extend_from_slice(&rest[..at]);
        rest = &rest[at + 1..];
        // "%2$s" is what a translation can use to swap the paths.
        if let [n @ b'1'..=b'9', b'$', b's', after @ ..] = rest {
            out.extend_from_slice(args.get(usize::from(n - b'1')).copied().unwrap_or_default());
            rest = after;
        } else if let [b's', after @ ..] = rest {
            out.extend_from_slice(args.get(next).copied().unwrap_or_default());
            next += 1;
            rest = after;
        } else {
            out.push(b'%');
            rest = rest.strip_prefix(b"%").unwrap_or(rest);
        }
    }
    out.extend_from_slice(rest);
    out
}

fn error_with(format: &[u8], args: &[&[u8]]) -> i32 {
    error_c(format, &fill(format, args))
}

/// The message for the command, with or without the advice at its end. The
/// format has a place for the paths.
macro_rules! by_command {
    ($cmd:expr, $advise:expr, $checkout:literal $checkout_plain:literal $merge:literal $merge_plain:literal
     $other:literal $other_plain:literal) => {
        Some(match ($cmd, $advise) {
            ("checkout", true) => tr!($checkout).0,
            ("checkout", false) => tr!($checkout_plain).0,
            ("merge", true) => tr!($merge).0,
            ("merge", false) => tr!($merge_plain).0,
            (cmd, true) => tr!($other, cmd, cmd).0,
            (cmd, false) => tr!($other_plain, cmd).0,
        })
    };
}

/// Sets the list of user-friendly error messages to be used by the command
/// `cmd` (either merge or checkout), and lists the paths of all errors.
pub fn setup_unpack_trees_porcelain(opts: &mut UnpackTreesOptions<'_>, cmd: &str) {
    use UnpackError::*;
    let advise = advice_enabled(Advice::CommitBeforeMerge);
    let msgs = &mut opts.msgs;

    let msg = by_command!(
        cmd,
        advise,
        "Your local changes to the following files would be overwritten by checkout:\n%sPlease commit your changes or stash them before you switch branches."
        "Your local changes to the following files would be overwritten by checkout:\n%s"
        "Your local changes to the following files would be overwritten by merge:\n%sPlease commit your changes or stash them before you merge."
        "Your local changes to the following files would be overwritten by merge:\n%s"
        "Your local changes to the following files would be overwritten by {}:\n%sPlease commit your changes or stash them before you {}."
        "Your local changes to the following files would be overwritten by {}:\n%s"
    );
    msgs[WouldOverwrite as usize].clone_from(&msg);
    msgs[NotUptodateFile as usize] = msg;
    msgs[NotUptodateDir as usize] =
        Some(gettext(b"Updating the following directories would lose untracked files in them:\n%s").into());
    msgs[CwdInTheWay as usize] = Some(gettext(b"Refusing to remove the current working directory:\n%s").into());
    msgs[WouldLoseUntrackedRemoved as usize] = by_command!(
        cmd,
        advise,
        "The following untracked working tree files would be removed by checkout:\n%sPlease move or remove them before you switch branches."
        "The following untracked working tree files would be removed by checkout:\n%s"
        "The following untracked working tree files would be removed by merge:\n%sPlease move or remove them before you merge."
        "The following untracked working tree files would be removed by merge:\n%s"
        "The following untracked working tree files would be removed by {}:\n%sPlease move or remove them before you {}."
        "The following untracked working tree files would be removed by {}:\n%s"
    );
    msgs[WouldLoseUntrackedOverwritten as usize] = by_command!(
        cmd,
        advise,
        "The following untracked working tree files would be overwritten by checkout:\n%sPlease move or remove them before you switch branches."
        "The following untracked working tree files would be overwritten by checkout:\n%s"
        "The following untracked working tree files would be overwritten by merge:\n%sPlease move or remove them before you merge."
        "The following untracked working tree files would be overwritten by merge:\n%s"
        "The following untracked working tree files would be overwritten by {}:\n%sPlease move or remove them before you {}."
        "The following untracked working tree files would be overwritten by {}:\n%s"
    );
    // Special case: this refers to a pair of paths, we cannot easily display it
    // as a list.
    msgs[BindOverlap as usize] = Some(gettext(b"Entry '%s' overlaps with '%s'.  Cannot bind.").into());
    msgs[WouldLoseSubmodule as usize] = Some(gettext(b"Cannot update submodule:\n%s").into());
    msgs[SparseNotUptodateFile as usize] =
        Some(gettext(b"The following paths are not up to date and were left despite sparse patterns:\n%s").into());
    msgs[SparseUnmergedFile as usize] =
        Some(gettext(b"The following paths are unmerged and were left despite sparse patterns:\n%s").into());
    msgs[SparseOrphanedNotOverwritten as usize] = Some(
        gettext(b"The following paths were already present and thus not updated despite sparse patterns:\n%s").into(),
    );
    opts.show_all_errors.set(true);
}

/// Frees resources allocated by [`setup_unpack_trees_porcelain`].
pub fn clear_unpack_trees_porcelain(opts: &mut UnpackTreesOptions<'_>) {
    opts.msgs = Default::default();
    opts.discard_result();
}

fn do_add_entry(o: &UnpackTreesOptions<'_>, ce: CeRef, mut set: u32, clear: u32) -> bool {
    if set & CE_REMOVE != 0 {
        set |= CE_WT_REMOVE;
    }
    ce.replace_flags(ce.flags() & !(clear | CE_HASHED) | set);
    o.result().add_entry(ce, ADD_CACHE_OK_TO_ADD | ADD_CACHE_OK_TO_REPLACE)
}

fn add_entry(o: &UnpackTreesOptions<'_>, ce: &CacheEntry, set: u32, clear: u32) {
    let copy = o.result().dup_entry(ce);
    do_add_entry(o, copy, set, clear);
}

/// Reports the error about `path`, or remembers it for later. Returns -1.
fn add_rejected_path(o: &UnpackTreesOptions<'_>, e: UnpackError, path: &[u8]) -> i32 {
    if o.quiet {
        return -1;
    }
    if !o.show_all_errors.get() {
        return error_with(o.message(e as usize), &[&o.super_prefixed(path)]);
    }
    // Otherwise, insert in a list for future display by display_msgs()
    o.unpack_rejects.borrow_mut()[e as usize].push(path.to_vec());
    -1
}

/// Displays the messages of the given types; returns whether there are any.
fn display_msgs(o: &UnpackTreesOptions<'_>, types: std::ops::Range<usize>, show: &dyn Fn(&[u8], &[u8])) -> bool {
    let rejects: Vec<_> = o.unpack_rejects.borrow_mut()[types.clone()].iter_mut().map(std::mem::take).collect();
    let mut displayed = false;
    for (e, rejects) in types.zip(&rejects).filter(|(_, rejects)| !rejects.is_empty()) {
        displayed = true;
        let path: Vec<u8> = rejects.iter().flat_map(|r| [b"\t", &r[..], b"\n"].concat()).collect();
        let format = o.message(e);
        show(format, &fill(format, &[&o.super_prefixed(&path)]));
    }
    displayed
}

/// Displays all the error messages stored in a nice way.
fn display_error_msgs(o: &UnpackTreesOptions<'_>) {
    if display_msgs(o, 0..NB_ERROR_TYPES, &|format, msg| _ = error_c(format, msg)) {
        eprintf!(_("Aborting\n"));
    }
}

/// Displays all the warning messages stored in a nice way.
fn display_warning_msgs(o: &UnpackTreesOptions<'_>) {
    if display_msgs(o, NB_ERROR_TYPES + 1..NB_WARNING_TYPES, &warning_c) {
        eprintf!(_("After fixing the above paths, you may want to run `git sparse-checkout reapply`.\n"));
    }
}

fn check_submodule_move_head(
    ce: &CacheEntry,
    old_id: Option<&str>,
    new_id: Option<&str>,
    o: &UnpackTreesOptions<'_>,
) -> i32 {
    if submodule_from_ce(ce).is_none() {
        return 0;
    }
    let force = if o.reset != UnpackReset::None { SUBMODULE_MOVE_HEAD_FORCE } else { 0 };
    let flags = SUBMODULE_MOVE_HEAD_DRY_RUN | force;
    if submodule_move_head(
        ce.name(),
        o.super_prefix.as_deref(),
        old_id.map(str::as_bytes),
        new_id.map(str::as_bytes),
        flags,
    ) != 0
    {
        return add_rejected_path(o, UnpackError::WouldLoseSubmodule, ce.name());
    }
    0
}

/// Performs the loading of the repository's gitmodules file.  This function is
/// used by check_updates() to perform loading of the gitmodules file in two
/// different situations:
/// (1) before removing entries from the working tree if the gitmodules file has
///     been marked for removal.  This situation is specified by no `state`.
/// (2) before checking out entries to the working tree if the gitmodules file
///     has been marked for update.  This situation is specified by a `state`.
fn load_gitmodules_file(istate: &IndexState, state: Option<&Checkout>) {
    let Ok(pos) = istate.name_pos(b".gitmodules") else { return };
    let ce = istate.ce(pos);
    match state {
        None if ce.has(CE_WT_REMOVE) => repo_read_gitmodules(istate.repo, false),
        Some(state) if ce.has(CE_UPDATE) => {
            istate.repo.submodule_cache.clear();
            checkout_entry(&ce, state, None, None);
            repo_read_gitmodules(istate.repo, false);
        }
        _ => {}
    }
}

fn get_progress(o: &UnpackTreesOptions<'_>, istate: &IndexState) -> Option<Progress> {
    if !o.update || !o.verbose_update {
        return None;
    }
    let total = istate.entries().iter().filter(|ce| ce.has(CE_UPDATE | CE_WT_REMOVE)).count();
    Some(start_delayed_progress(o.repo(), tr!("Updating files"), total as u64))
}

fn report_collided_checkout(istate: &IndexState) {
    let mut list = Vec::new();
    for ce in istate.entries().iter().filter(|ce| ce.has(CE_MATCHED)) {
        list.push(ce.name().to_vec());
        ce.clear_flags(CE_MATCHED);
    }
    list.sort_by(|a, b| fspathcmp(a, b));
    if !list.is_empty() {
        warning!(
            "the following paths have collided (e.g. case-sensitive paths\n\
             on a case-insensitive filesystem) and only one from the same\n\
             colliding group is in the working tree:\n"
        );
        for name in &list {
            eprintf!("  '{}'\n", b(name));
        }
    }
}

/// Removes and writes files of the working tree as marked in the index. Returns
/// false after an error.
fn check_updates(o: &UnpackTreesOptions<'_>, istate: &Rc<IndexState>) -> bool {
    let repo = o.repo();
    performance_enter();
    if !o.update || o.dry_run {
        istate.remove_marked_entries(false);
        trace_performance_leave!("check_updates");
        return true;
    }
    let state = Checkout {
        istate: Some(istate.clone()),
        super_prefix: o.super_prefix.clone(),
        meta: o.meta.clone(),
        force: true,
        quiet: true,
        clone: o.clone,
        refresh_cache: true,
        ..Checkout::default()
    };
    if o.clone {
        // setup_collided_checkout_detection()
        for ce in istate.entries().iter() {
            ce.clear_flags(CE_MATCHED);
        }
    }

    let mut progress = get_progress(o, istate);
    let mut cnt = 0;

    // Start with clean cache to avoid using any possibly outdated info.
    invalidate_lstat_cache();

    git_attr_set_direction(GitAttrDirection::Checkout);

    if should_update_submodules() {
        load_gitmodules_file(istate, None);
    }

    for i in 0..istate.nr() {
        let ce = istate.ce(i);
        if ce.has(CE_WT_REMOVE) {
            cnt += 1;
            if let Some(progress) = &mut progress {
                progress.display(cnt);
            }
            unlink_entry(&ce, o.super_prefix.as_deref());
        }
    }

    istate.remove_marked_entries(false);
    remove_scheduled_dirs();

    if should_update_submodules() {
        load_gitmodules_file(istate, Some(&state));
    }

    if repo_has_promisor_remote(repo) {
        // Prefetch the objects that are to be checked out in the loop below.
        istate.prefetch_entries(&mut |ce| ce.has(CE_UPDATE));
    }

    let (pc_workers, pc_threshold) = get_parallel_checkout_configs();
    enable_delayed_checkout(&state);
    if pc_workers > 1 {
        init_parallel_checkout();
    }
    let mut errs = 0;
    let mut i = 0;
    while let Some(ce) = istate.get(i) {
        i += 1;
        if !ce.has(CE_UPDATE) {
            continue;
        }
        let last_pc_queue_size = pc_queue_size();
        if ce.has(CE_WT_REMOVE) {
            BUG!("both update and delete flags are set on {}", b(ce.name()));
        }
        ce.clear_flags(CE_UPDATE);
        errs |= checkout_entry(&ce, &state, None, None);
        if last_pc_queue_size == pc_queue_size() {
            cnt += 1;
            if let Some(progress) = &mut progress {
                progress.display(cnt);
            }
        }
    }
    if pc_workers > 1 {
        errs |= run_parallel_checkout(&state, pc_workers, pc_threshold, progress.as_mut(), &mut cnt);
    }
    if let Some(progress) = progress {
        progress.stop();
    }
    errs |= finish_delayed_checkout(&state, o.verbose_update);
    git_attr_set_direction(GitAttrDirection::Checkin);

    if o.clone {
        report_collided_checkout(istate);
    }

    trace_performance_leave!("check_updates");
    errs == 0
}

/// Returns false if the entry stays as it was.
fn apply_sparse_checkout(istate: &IndexState, ce: &CeRef, o: &UnpackTreesOptions<'_>) -> bool {
    let was_skip_worktree = ce.skip_worktree();
    if ce.has(CE_NEW_SKIP_WORKTREE) {
        ce.set_flags(CE_SKIP_WORKTREE);
    } else {
        ce.clear_flags(CE_SKIP_WORKTREE);
    }
    let skip_worktree = ce.skip_worktree();
    if was_skip_worktree != skip_worktree {
        ce.set_flags(CE_UPDATE_IN_BASE);
        istate.mark_fsmonitor_invalid(ce);
        istate.mark_changed(CE_ENTRY_CHANGED);
    }

    match (was_skip_worktree, skip_worktree) {
        // This is perfectly normal. Move on;
        (false, false) => {}
        // Merge strategies may set CE_UPDATE|CE_REMOVE outside checkout area as a
        // result of ce_skip_worktree() shortcuts in verify_absent() and
        // verify_uptodate(). Make sure they don't modify worktree if they are
        // already outside checkout area
        (true, true) => {
            ce.clear_flags(CE_UPDATE);
            // By default, when CE_REMOVE is on, CE_WT_REMOVE is also on to get
            // that file removed from both index and worktree. If that file is
            // already outside worktree area, don't bother remove it.
            if ce.has(CE_REMOVE) {
                ce.clear_flags(CE_WT_REMOVE);
            }
        }
        (false, true) => {
            // If CE_UPDATE is set, verify_uptodate() must be called already also
            // stat info may have lost after merged_entry() so calling
            // verify_uptodate() again may fail
            if !ce.has(CE_UPDATE) && verify_uptodate_1(ce, o, UnpackError::SparseNotUptodateFile) != 0 {
                ce.clear_flags(CE_SKIP_WORKTREE);
                return false;
            }
            ce.set_flags(CE_WT_REMOVE);
            ce.clear_flags(CE_UPDATE);
        }
        (true, false) => {
            // verify_absent_sparse()
            if verify_absent_1(ce, UnpackError::SparseOrphanedNotOverwritten, AbsentChecking::CompletelyAbsent, o) != 0
            {
                return false;
            }
            ce.set_flags(CE_UPDATE);
        }
    }
    true
}

/// Returns the number of entries of the same path.
fn warn_conflicted_path(istate: &IndexState, i: usize, o: &UnpackTreesOptions<'_>) -> usize {
    let ce = istate.ce(i);
    add_rejected_path(o, UnpackError::SparseUnmergedFile, ce.name());
    // Find out how many higher stage entries are at same path
    istate.entries()[i..].iter().take_while(|other| other.same_name(&ce)).count()
}

fn call_unpack_fn(src: &[Option<CeRef>], o: &UnpackTreesOptions<'_>) -> i32 {
    let Some(func) = &o.func else { BUG!("no function to merge the entries") };
    func(src, o).min(0)
}

fn mark_ce_used(ce: &CeRef, o: &UnpackTreesOptions<'_>) {
    ce.set_flags(CE_UNPACKED);
    let cache = o.src_index.entries();
    let bottom = o.cache_bottom.get();
    if cache.get(bottom).is_some_and(|c| c.is(ce)) {
        let used = cache[bottom..].iter().take_while(|c| c.has(CE_UNPACKED)).count();
        o.cache_bottom.set(bottom + used);
    }
}

fn mark_all_ce_unused(istate: &IndexState) {
    for ce in istate.entries().iter() {
        ce.clear_flags(CE_UNPACKED | CE_ADDED | CE_NEW_SKIP_WORKTREE);
    }
}

fn locate_in_src_index(ce: &CacheEntry, o: &UnpackTreesOptions<'_>) -> usize {
    o.src_index.name_pos(ce.name()).unwrap_or_else(|pos| pos)
}

/// We call unpack_index_entry() with an unmerged cache entry only in diff-index,
/// and it wants a single callback.  Skip the other unmerged entry with the same
/// name.
fn mark_ce_used_same_name(ce: &CacheEntry, o: &UnpackTreesOptions<'_>) {
    let mut pos = locate_in_src_index(ce, o);
    while let Some(next) = o.src_index.get(pos).filter(|next| next.same_name(ce)) {
        mark_ce_used(&next, o);
        pos += 1;
    }
}

fn next_cache_entry(o: &UnpackTreesOptions<'_>) -> Option<CeRef> {
    let cache = o.src_index.entries();
    let bottom = o.cache_bottom.get();
    let pos = bottom + cache.get(bottom..)?.iter().position(|ce| !ce.has(CE_UNPACKED))?;
    o.cache_bottom.set(pos);
    Some(cache[pos].clone())
}

fn add_same_unmerged(ce: &CacheEntry, o: &UnpackTreesOptions<'_>) {
    let Err(mut pos) = o.src_index.name_pos(ce.name()) else {
        die!("programming error in a caller of mark_ce_used_same_name");
    };
    while let Some(next) = o.src_index.get(pos).filter(|next| next.same_name(ce)) {
        add_entry(o, &next, 0, 0);
        mark_ce_used(&next, o);
        pos += 1;
    }
}

fn unpack_index_entry(ce: &CeRef, o: &UnpackTreesOptions<'_>) -> i32 {
    let mut src = Src::default();
    src[0] = Some(ce.clone());
    mark_ce_used(ce, o);
    if ce.stage() != 0 && o.skip_unmerged {
        add_entry(o, ce, 0, 0);
        return 0;
    }
    let ret = call_unpack_fn(&src, o);
    if ce.stage() != 0 {
        mark_ce_used_same_name(ce, o);
    }
    ret
}

fn switch_cache_bottom(o: &UnpackTreesOptions<'_>, parent: &TraverseInfo<'_>, name: &[u8]) -> usize {
    if o.diff_index_cached {
        return 0;
    }
    let ret = o.cache_bottom.get();
    match find_cache_pos(o, parent, name) {
        CachePos::At(_) => {}
        CachePos::Below(pos) => o.cache_bottom.set(pos),
        CachePos::None => o.cache_bottom.set(o.src_index.nr()),
    }
    ret
}

fn restore_cache_bottom(o: &UnpackTreesOptions<'_>, bottom: usize) {
    if !o.diff_index_cached {
        o.cache_bottom.set(bottom);
    }
}

fn are_same_oid(a: &Option<NameEntry<'_>>, b: &Option<NameEntry<'_>>) -> bool {
    matches!((a, b), (Some(a), Some(b)) if !a.oid.is_null() && a.oid == b.oid)
}

/// The number of index entries if so.
fn all_trees_same_as_cache_tree(
    o: &UnpackTreesOptions<'_>,
    dirmask: u64,
    names: &Names<'_>,
    info: &TraverseInfo<'_>,
) -> usize {
    if !o.merge || dirmask != (1 << names.len()) - 1 || !names[1..].iter().all(|n| are_same_oid(&names[0], n)) {
        return 0;
    }
    match &names[0] {
        Some(name) => cache_tree_matches_traversal(o, name, info),
        None => 0,
    }
}

fn cache_tree_matches_traversal(o: &UnpackTreesOptions<'_>, name: &NameEntry<'_>, info: &TraverseInfo<'_>) -> usize {
    o.src_index.cache_tree.borrow().as_ref().map_or(0, |it| it.matches_traversal(name, info))
}

fn index_pos_by_traverse_info(o: &UnpackTreesOptions<'_>, path: &[u8], info: &TraverseInfo<'_>) -> usize {
    let mut name = make_traverse_path(Some(info), path);
    name.push(b'/');
    let pos = match o.src_index.name_pos(&name) {
        Ok(pos) => {
            if !o.src_index.is_sparse() || !o.src_index.ce(pos).skip_worktree() {
                BUG!("This is a directory and should not exist in index");
            }
            pos
        }
        Err(pos) => pos,
    };
    let cache = o.src_index.entries();
    if !cache.get(pos).is_some_and(|ce| ce.name().starts_with(&name))
        || (pos > 0 && cache[pos - 1].name().starts_with(&name))
    {
        BUG!("pos {} doesn't point to the first entry of {} in index", pos, b(&name));
    }
    pos
}

/// Fast path if we detect that all trees are the same as cache-tree at this path.
/// We'll walk these trees in an iterative loop using cache-tree/index instead of
/// ODB since we already know what these trees contain.
fn traverse_by_cache_tree(o: &UnpackTreesOptions<'_>, pos: usize, nr_entries: usize, nr_names: usize) -> i32 {
    if !o.merge {
        BUG!("We need cache-tree to do this optimization");
    }
    if nr_entries + pos > o.src_index.nr() {
        return error!("corrupted cache-tree has entries not present in index");
    }

    // Do what unpack_callback() and unpack_single_entry() normally do. But we walk
    // all paths in an iterative loop instead.
    //
    // D/F conflicts and higher stage entries are not a concern because cache-tree
    // would be invalidated and we would never get here in the first place.
    let mut src = Src::default();
    for i in pos..pos + nr_entries {
        let ce = o.src_index.ce(i);
        let tree_ce = make_empty_transient_cache_entry(ce.name(), None);
        tree_ce.set_mode(ce.mode());
        tree_ce.set_oid(&ce.oid());
        src[0] = Some(ce.clone());
        src[1..=nr_names].fill(Some(tree_ce));
        let rc = call_unpack_fn(&src, o);
        if rc < 0 {
            return rc;
        }
        mark_ce_used(&ce, o);
    }
    if o.debug_unpack {
        printf!(
            "Unpacked {} entries from {} to {} using cache-tree\n",
            nr_entries,
            b(o.src_index.ce(pos).name()),
            b(o.src_index.ce(pos + nr_entries - 1).name())
        );
    }
    0
}

fn traverse_trees_recursive(
    o: &UnpackTreesOptions<'_>,
    dirmask: u64,
    df_conflicts: u64,
    names: &Names<'_>,
    info: &TraverseInfo<'_>,
) -> i32 {
    let repo = o.repo();
    // Find first entry with a real name
    let Some(p) = names.iter().flatten().next() else { BUG!("no entry has a name") };
    let nr_entries = all_trees_same_as_cache_tree(o, dirmask, names, info);
    if nr_entries > 0 {
        let pos = index_pos_by_traverse_info(o, p.path, info);
        if df_conflicts != 0 {
            BUG!("Wrong condition to get here buddy");
        }

        // All entries up to 'pos' must have been processed (i.e. marked
        // CE_UNPACKED) at this point. But to be safe, save and restore
        // cache_bottom anyway to not miss unprocessed entries before 'pos'.
        let bottom = o.cache_bottom.get();
        let ret = traverse_by_cache_tree(o, pos, nr_entries, names.len());
        o.cache_bottom.set(bottom);
        return ret;
    }

    let mut newinfo = TraverseInfo {
        traverse_path: Vec::new(),
        prev: Some(info),
        name: p.path,
        mode: p.mode,
        pathlen: info.pathlen + p.path.len() + 1,
        pathspec: info.pathspec,
        df_conflicts: info.df_conflicts | df_conflicts,
        show_all_errors: info.show_all_errors,
    };

    // Fetch the tree from the ODB for each peer directory in the n commits.
    //
    // For 2- and 3-way traversals, we try to avoid hitting the ODB twice for the
    // same OID.  This should yield a nice speed up in checkouts and merges when
    // the commits are similar.
    //
    // We don't bother doing the full O(n^2) search for larger n, because wider
    // traversals don't happen that often and we avoid the search setup.
    //
    // When 2 peer OIDs are the same, we just share the tree.
    let mut bufs = Vec::with_capacity(names.len());
    let mut buf_of: Vec<usize> = Vec::with_capacity(names.len());
    for i in 0..names.len() {
        if i > 0 && are_same_oid(&names[i], &names[i - 1]) {
            buf_of.push(buf_of[i - 1]);
        } else if i > 1 && are_same_oid(&names[i], &names[i - 2]) {
            buf_of.push(buf_of[i - 2]);
        } else {
            let oid = names[i].as_ref().filter(|_| dirmask & 1 << i != 0).map(|n| &n.oid);
            buf_of.push(bufs.len());
            bufs.push(fill_tree_descriptor(repo, oid));
        }
    }
    let descs: Vec<TreeDesc<'_>> = bufs.iter().map(|buf| TreeDesc::new(repo.hash_algo(), buf)).collect();
    let t: Vec<TreeDesc<'_>> = buf_of.iter().map(|&i| descs[i]).collect();

    let bottom = switch_cache_bottom(o, info, p.path);
    let ret = traverse_trees(repo, &t, &mut newinfo, &mut |mask, dirmask, names, info| {
        unpack_callback(o, mask, dirmask, names, info)
    });
    restore_cache_bottom(o, bottom);
    ret
}

/// Compares the traverse-path to the cache entry without actually having to
/// generate the textual representation of the traverse path.
///
/// NOTE! This *only* compares up to the size of the traverse path itself - the
/// caller needs to do the final check for the cache entry having more data at the
/// end!
fn do_compare_entry_piecewise(ce: &CacheEntry, info: Option<&TraverseInfo<'_>>, name: &[u8], mode: u32) -> Ordering {
    let mut pathlen = 0;
    if let Some(info) = info.filter(|info| info.pathlen > 0) {
        let cmp = do_compare_entry_piecewise(ce, info.prev, info.name, info.mode);
        if cmp.is_ne() {
            return cmp;
        }
        pathlen = info.pathlen;
    }
    // If ce is shorter then we must have previously hit "name == directory" entry
    match ce.name().get(pathlen..) {
        Some(ce_name) => df_name_compare(ce_name, S_IFREG, name, mode),
        None => Ordering::Less,
    }
}

/// `strncmp()` of the name and the path of the level.
fn compare_traverse_path(ce: &CacheEntry, info: &TraverseInfo<'_>) -> Ordering {
    let name = ce.name();
    name[..name.len().min(info.pathlen)].cmp(&info.traverse_path)
}

/// No `info` stands for the root.
fn do_compare_entry(ce: &CacheEntry, info: Option<&TraverseInfo<'_>>, name: &[u8], mode: u32) -> Ordering {
    // If we have not precomputed the traverse path, it is quicker to avoid doing
    // so.  But if we have precomputed it, it is quicker to use the precomputed
    // version.
    let Some(info) = info.filter(|info| info.traverse_path.len() == info.pathlen) else {
        return do_compare_entry_piecewise(ce, info, name, mode);
    };
    compare_traverse_path(ce, info).then_with(|| {
        let ce_mode = if ce.is_sparse_dir() { S_IFDIR } else { S_IFREG };
        df_name_compare(&ce.name()[info.pathlen..], ce_mode, name, mode)
    })
}

fn compare_entry(ce: &CacheEntry, info: &TraverseInfo<'_>, n: &NameEntry<'_>) -> Ordering {
    do_compare_entry(ce, Some(info), n.path, n.mode).then_with(|| {
        let len = traverse_path_len(Some(info), n.path.len());
        // At this point, we know that we have a prefix match. If ce is a sparse
        // directory, then allow an exact match. This only works when the input
        // name is a directory, since ce->name ends in a directory separator.
        if ce.is_sparse_dir() && ce.namelen() == len + 1 {
            return Ordering::Equal;
        }
        // Even if the beginning compared identically, the ce should compare as
        // bigger than a directory leading up to it!
        if ce.namelen() > len { Ordering::Greater } else { Ordering::Equal }
    })
}

fn ce_in_traverse_path(ce: &CacheEntry, info: &TraverseInfo<'_>) -> bool {
    // If ce (blob) is the same name as the path (which is a tree we will be
    // descending into), it won't be inside it.
    info.pathlen == 0 || (do_compare_entry(ce, info.prev, info.name, info.mode).is_eq() && info.pathlen < ce.namelen())
}

/// An entry of a tree; transient if there is no index that it belongs to.
fn create_ce_entry(
    info: &TraverseInfo<'_>,
    n: &NameEntry<'_>,
    stage: u32,
    istate: Option<&IndexState>,
    is_sparse_directory: bool,
) -> CeRef {
    let mut name = make_traverse_path(Some(info), n.path);
    if is_sparse_directory {
        name.push(b'/');
    }
    let ce = match istate {
        Some(istate) => istate.make_empty_entry(&name),
        None => make_empty_transient_cache_entry(&name, None),
    };
    ce.set_mode(create_ce_mode(n.mode));
    ce.replace_flags(create_ce_flags(stage) | if is_sparse_directory { CE_SKIP_WORKTREE } else { 0 });
    ce.set_oid(&n.oid);
    ce
}

/// Determines whether the path specified by `p` should be unpacked as a new
/// sparse directory in a sparse index. A new sparse directory 'A/':
/// - must be outside the sparse cone.
/// - must not already be in the index (i.e., no index entry with name 'A/'
///   exists).
/// - must not have any child entries in the index (i.e., no index entry
///   'A/<something>' exists).
fn entry_is_new_sparse_dir(o: &UnpackTreesOptions<'_>, info: &TraverseInfo<'_>, p: &NameEntry<'_>) -> bool {
    if !s_isdir(p.mode) {
        return false;
    }
    // If the path is inside the sparse cone, it can't be a sparse directory.
    let dirpath = [&info.traverse_path[..], p.path, b"/"].concat();
    if path_in_cone_mode_sparse_checkout(&dirpath, &o.src_index) {
        return false;
    }
    match o.src_index.name_pos_sparse(&dirpath) {
        // Path is already in the index, not a new sparse dir
        Ok(_) => false,
        // If the dir has child entries in the index, the first would be at the
        // position the sparse directory would be inserted. If the entry at this
        // position is inside the dir, not a new sparse dir.
        Err(pos) => !o.src_index.get(pos).is_some_and(|ce| ce.name().starts_with(&dirpath)),
    }
}

/// Note that traverse_by_cache_tree() duplicates some logic in this function
/// without actually calling it. If you change the logic here you may need to check
/// and change there as well.
fn unpack_single_entry(
    o: &UnpackTreesOptions<'_>,
    mask: u64,
    dirmask: u64,
    src: &mut Src,
    names: &Names<'_>,
    info: &TraverseInfo<'_>,
    is_new_sparse_dir: &mut bool,
) -> i32 {
    let mut conflicts = info.df_conflicts | dirmask;
    let merge = usize::from(o.merge);
    *is_new_sparse_dir = false;
    if mask == dirmask && src[0].is_none() {
        // If we're not in a sparse index, we can't unpack a directory without
        // recursing into it, so we return.
        if !o.src_index.is_sparse() {
            return 0;
        }
        // If the directory is completely missing from the index but would otherwise
        // be a sparse directory, we should unpack it. If not, we'll return and
        // continue recursively traversing the tree.
        *is_new_sparse_dir = names.iter().flatten().next().is_some_and(|p| entry_is_new_sparse_dir(o, info, p));
        if !*is_new_sparse_dir {
            return 0;
        }
    }

    // When we are unpacking a sparse directory, then this isn't necessarily a
    // directory-file conflict.
    if mask == dirmask && (*is_new_sparse_dir || src[0].as_ref().is_some_and(|ce| ce.is_sparse_dir())) {
        conflicts = 0;
    }

    // Ok, we've filled in up to any potential index entry in src[0], now do the
    // rest.
    let result = o.result();
    for (i, name) in names.iter().enumerate() {
        let bit = 1 << i;
        if conflicts & bit != 0 {
            src[i + merge] = o.df_conflict_entry.get().cloned();
            continue;
        }
        let Some(name) = name.as_ref().filter(|_| mask & bit != 0) else { continue };
        let stage = match (i + 1).cmp(&o.head_idx) {
            _ if !o.merge => 0,
            Ordering::Less => 1,
            Ordering::Equal => 2,
            Ordering::Greater => 3,
        };
        // If the merge bit is set, then the cache entries are discarded in the
        // following block.  In this case, construct "transient" cache_entries, as
        // they are not stored in the index.  otherwise construct the cache entry
        // from the index aware logic.
        let istate = (!o.merge).then_some(&*result);
        src[i + merge] = Some(create_ce_entry(info, name, stage, istate, bit & dirmask != 0));
    }

    if o.merge {
        return call_unpack_fn(src, o);
    }
    for ce in src[..names.len()].iter().flatten().filter(|ce| !o.is_df_conflict(Some(ce))) {
        if !do_add_entry(o, ce.clone(), 0, 0) {
            return -1;
        }
    }
    0
}

/// Returns -1.
fn unpack_failed(o: &UnpackTreesOptions<'_>, message: Option<&str>) -> i32 {
    o.discard_result();
    if let Some(message) = message.filter(|_| !o.quiet && !o.exiting_early.get()) {
        error!("{}", message);
    }
    -1
}

/// Where a name is in the index.
enum CachePos {
    At(usize),
    /// The name is a directory, of which this is the first entry.
    Below(usize),
    None,
}

/// The tree traversal is looking at name `p`.  If we have a matching entry, return
/// it.  If name `p` is a directory in the index, do not return anything, as we
/// will want to match it when the traversal descends into the directory.
fn find_cache_pos(o: &UnpackTreesOptions<'_>, info: &TraverseInfo<'_>, p: &[u8]) -> CachePos {
    let cache = o.src_index.entries();
    let pfxlen = info.pathlen;
    for pos in o.cache_bottom.get()..cache.len() {
        let ce = &cache[pos];
        if ce.has(CE_UNPACKED) {
            // cache_bottom entry is already unpacked, so we can never match it;
            // don't check it again.
            if pos == o.cache_bottom.get() {
                o.cache_bottom.set(pos + 1);
            }
            continue;
        }
        if !ce_in_traverse_path(ce, info) {
            // Check if we can skip future cache checks (because we're already past
            // all possible entries in the traverse path).
            if compare_traverse_path(ce, info).is_gt() {
                break;
            }
            continue;
        }
        let ce_name = &ce.name()[pfxlen..];
        let ce_slash = ce_name.iter().position(|&c| c == b'/');
        let ce_len = ce_slash.unwrap_or(ce_name.len());
        match name_compare(p, &ce_name[..ce_len]) {
            // Exact match; if we have a directory we need to delay returning it.
            Ordering::Equal => return if ce_slash.is_some() { CachePos::Below(pos) } else { CachePos::At(pos) },
            Ordering::Greater => continue, // keep looking
            Ordering::Less => {}
        }
        // ce_name sorts after p->path; could it be that we have files under
        // p->path directory in the index? E.g.  ce_name == "t-i", and p->path ==
        // "t"; we may have "t/a" in the index.
        if p.len() < ce_len && ce_name.starts_with(p) && ce_name[p.len()] < b'/' {
            continue; // keep looking
        }
        break;
    }
    CachePos::None
}

/// Given a sparse directory entry 'ce', compares its name to
/// info->traverse_path + p->path + '/'.
fn sparse_dir_matches_path(ce: &CacheEntry, info: &TraverseInfo<'_>, p: &NameEntry<'_>) -> bool {
    assert!(ce.is_sparse_dir() && ce.name().ends_with(b"/"));
    ce.namelen() == info.pathlen + p.path.len() + 1
        && ce.name().strip_prefix(&info.traverse_path[..]).is_some_and(|rest| rest.starts_with(p.path))
}

fn find_cache_entry(o: &UnpackTreesOptions<'_>, info: &TraverseInfo<'_>, p: &NameEntry<'_>) -> Option<CeRef> {
    let pos = match find_cache_pos(o, info, p.path) {
        CachePos::At(pos) => return Some(o.src_index.ce(pos)),
        CachePos::Below(pos) => pos,
        CachePos::None => return None,
    };
    // Check for a sparse-directory entry named "path/".
    //
    // Due to lexicographic sorting and sparse directory entries ending with a
    // trailing slash, our path as a sparse directory (e.g "subdir/") and our path
    // as a file (e.g. "subdir") might be separated by other paths (e.g.
    // "subdir-").
    let cache = o.src_index.entries();
    for ce in cache.get(..=pos)?.iter().rev() {
        let rest = ce.name().strip_prefix(&info.traverse_path[..])?.strip_prefix(p.path)?;
        if !rest.starts_with(b"/") {
            return None;
        }
        if ce.is_sparse_dir() && sparse_dir_matches_path(ce, info, p) {
            return Some(ce.clone());
        }
    }
    None
}

fn debug_path(info: &TraverseInfo<'_>) {
    if let Some(prev) = info.prev {
        debug_path(prev);
        if !prev.name.is_empty() {
            printf!("/");
        }
    }
    printf!("{}", b(info.name));
}

fn debug_unpack_callback(mask: u64, dirmask: u64, names: &Names<'_>, info: &TraverseInfo<'_>) {
    printf!("* unpack mask {}, dirmask {}, cnt {} ", mask, dirmask, names.len());
    debug_path(info);
    printf!("\n");
    for (i, n) in names.iter().enumerate() {
        let (mode, path) = n.as_ref().map_or((0, &b"(missing)"[..]), |n| (n.mode, n.path));
        printf!("ent#{} {:06o} {}\n", i, mode, b(path));
    }
}

fn unpack_sparse_callback(
    o: &UnpackTreesOptions<'_>,
    mask: u64,
    dirmask: u64,
    names: &Names<'_>,
    info: &TraverseInfo<'_>,
) -> i32 {
    assert!(o.merge);
    let mut src = Src::default();
    // Unlike in 'unpack_callback', where src[0] is derived from the index when
    // merging, src[0] is a transient cache entry derived from the first tree
    // provided. Create the temporary entry as if it came from a non-sparse index.
    if let Some(name) = names[0].as_ref().filter(|n| !n.oid.is_null()) {
        let ce = create_ce_entry(info, name, 0, None, dirmask & 1 != 0);
        ce.set_flags(CE_SKIP_WORKTREE | CE_NEW_SKIP_WORKTREE);
        src[0] = Some(ce);
    }

    // 'unpack_single_entry' assumes that src[0] is derived directly from the index,
    // rather than from an entry in 'names'. This is *not* true when merging a
    // sparse directory, in which case names[0] is the "index" source entry. To
    // match the expectations of 'unpack_single_entry', shift past the "index" tree
    // (i.e., names[0]) and adjust 'names', 'mask', and 'dirmask' accordingly.
    let ret = unpack_single_entry(o, mask >> 1, dirmask >> 1, &mut src, &names[1..], info, &mut false);
    if ret >= 0 { mask as i32 } else { -1 }
}

/// Note that traverse_by_cache_tree() duplicates some logic in this function
/// without actually calling it. If you change the logic here you may need to check
/// and change there as well.
fn unpack_callback(
    o: &UnpackTreesOptions<'_>,
    mask: u64,
    dirmask: u64,
    names: &Names<'_>,
    info: &TraverseInfo<'_>,
) -> i32 {
    let mut src = Src::default();
    // Find first entry with a real name (we could use "mask" too)
    let Some(p) = names.iter().flatten().next() else { BUG!("no entry has a name") };
    if o.debug_unpack {
        debug_unpack_callback(mask, dirmask, names, info);
    }

    // Are we supposed to look at the index too?
    if o.merge {
        loop {
            let ce = if o.diff_index_cached { next_cache_entry(o) } else { find_cache_entry(o, info, p) };
            let Some(ce) = ce else { break };
            match compare_entry(&ce, info, p) {
                Ordering::Less => {
                    if unpack_index_entry(&ce, o) < 0 {
                        return unpack_failed(o, None);
                    }
                    continue;
                }
                Ordering::Equal => {
                    // If we skip unmerged index entries, we'll skip this entry *and*
                    // the tree entries associated with it!
                    if ce.stage() != 0 && o.skip_unmerged {
                        add_same_unmerged(&ce, o);
                        return mask as i32;
                    }
                    src[0] = Some(ce);
                }
                Ordering::Greater => {}
            }
            break;
        }
    }

    let mut is_new_sparse_dir = false;
    if unpack_single_entry(o, mask, dirmask, &mut src, names, info, &mut is_new_sparse_dir) != 0 {
        return -1;
    }

    let index_ce = src[0].as_ref().filter(|_| o.merge);
    if let Some(ce) = index_ce {
        if ce.stage() != 0 {
            mark_ce_used_same_name(ce, o);
        } else {
            mark_ce_used(ce, o);
        }
    }

    // Now handle any directories..
    if dirmask != 0 {
        let is_sparse_dir = src[0].as_ref().is_some_and(|ce| ce.is_sparse_dir());
        // special case: "diff-index --cached" looking at a tree
        if o.diff_index_cached && names.len() == 1 && dirmask == 1 {
            // Everything under the name matches; skip the entire hierarchy.
            // diff_index_cached codepath special cases D/F conflicts in such a way
            // that it does not do any look-ahead, so this is safe.
            let matches = cache_tree_matches_traversal(o, p, info);
            if matches > 0 {
                // Only increment the cache_bottom if the directory isn't a sparse
                // directory index entry (if it is, it was already incremented) in
                // 'mark_ce_used()'
                if !is_sparse_dir {
                    o.cache_bottom.set(o.cache_bottom.get() + matches);
                }
                return mask as i32;
            }
        }

        // is_sparse_directory_entry()
        let is_sparse_directory_entry =
            is_sparse_dir && src[0].as_ref().is_some_and(|ce| sparse_dir_matches_path(ce, info, p));
        if !is_sparse_directory_entry
            && !is_new_sparse_dir
            && traverse_trees_recursive(o, dirmask, mask & !dirmask, names, info) < 0
        {
            return -1;
        }
    }
    mask as i32
}

/// The state of `clear_ce_flags()`.
struct ClearCeFlags<'a> {
    istate: &'a IndexState,
    /// The current path including the trailing slash.
    prefix: Vec<u8>,
    select_mask: u32,
    clear_mask: u32,
    pl: &'a PatternList,
    progress: Option<Progress>,
}

impl ClearCeFlags<'_> {
    fn display_progress(&mut self, n: usize) {
        if let Some(progress) = &mut self.progress {
            progress.display(n as u64);
        }
    }

    /// `clear_ce_flags_dir()`: whole directory matching. The last component of
    /// the prefix starts at `basename`, without a slash at the end.
    fn dir(
        &mut self,
        start: usize,
        end: usize,
        basename: usize,
        default_match: PatternMatch,
        progress_nr: usize,
    ) -> usize {
        let orig_ret = self.pl.path_matches(&self.prefix, basename, &mut { libc::DT_DIR }, self.istate);
        self.prefix.push(b'/');

        // If undecided, use matching result of parent dir in defval
        let ret = if orig_ret == PatternMatch::Undecided { default_match } else { orig_ret };

        let nr = self.istate.entries()[start..end].iter().take_while(|ce| ce.name().starts_with(&self.prefix)).count();
        let rc = if self.pl.use_cone_patterns && orig_ret == PatternMatch::MatchedRecursive {
            for ce in &self.istate.entries()[start..start + nr] {
                ce.clear_flags(self.clear_mask);
            }
            nr
        } else if self.pl.use_cone_patterns && orig_ret == PatternMatch::NotMatched {
            nr
        } else {
            self.entries(start, start + nr, ret, progress_nr)
        };
        self.prefix.pop();
        rc
    }

    /// `clear_ce_flags_1()`: finds every entry between the two positions that
    /// matches according to the patterns, and clears `clear_mask` on those.
    /// Returns the number of traversed entries.
    ///
    /// If `select_mask` is non-zero, only entries whose flags have one of those
    /// bits enabled are traversed.
    fn entries(&mut self, start: usize, end: usize, default_match: PatternMatch, mut progress_nr: usize) -> usize {
        // Process all entries that have the given prefix and meet select_mask
        // condition
        let mut pos = start;
        while pos < end {
            let ce = self.istate.ce(pos);
            self.display_progress(progress_nr);
            if self.select_mask != 0 && !ce.has(self.select_mask) {
                pos += 1;
                progress_nr += 1;
                continue;
            }
            let Some(name) = ce.name().strip_prefix(&self.prefix[..]) else { break };

            // If it's a directory, try whole directory match first
            let basename = self.prefix.len();
            if let Some(len) = name.iter().position(|&c| c == b'/') {
                self.prefix.extend_from_slice(&name[..len]);
                let mut processed = self.dir(pos, end, basename, default_match, progress_nr);
                // clear_c_f_dir eats a whole dir already?
                if processed == 0 {
                    self.prefix.push(b'/');
                    processed = self.entries(pos, end, default_match, progress_nr);
                }
                pos += processed;
                progress_nr += processed;
                self.prefix.truncate(basename);
                continue;
            }

            // Non-directory
            let mut ret = self.pl.path_matches(ce.name(), basename, &mut ce_to_dtype(&ce), self.istate);
            if ret == PatternMatch::Undecided {
                ret = default_match;
            }
            if matches!(ret, PatternMatch::Matched | PatternMatch::MatchedRecursive) {
                ce.clear_flags(self.clear_mask);
            }
            pos += 1;
            progress_nr += 1;
        }
        self.display_progress(progress_nr);
        pos - start
    }
}

fn clear_ce_flags(istate: &IndexState, select_mask: u32, clear_mask: u32, pl: &PatternList, show_progress: bool) {
    let repo = istate.repo;
    let nr = istate.nr();
    let progress = show_progress.then(|| start_delayed_progress(repo, tr!("Updating index flags"), nr as u64));
    let label = format!("clear_ce_flags(0x{select_mask:08x},0x{clear_mask:08x})");
    trace2::region_enter("unpack_trees", &label, Some(repo));
    let mut state = ClearCeFlags { istate, prefix: Vec::new(), select_mask, clear_mask, pl, progress };
    state.entries(0, nr, PatternMatch::NotMatched, 0);
    trace2::region_leave("unpack_trees", &label, Some(repo));
    if let Some(progress) = state.progress {
        progress.stop();
    }
}

/// Sets/clears CE_NEW_SKIP_WORKTREE according to $GIT_DIR/info/sparse-checkout.
fn mark_new_skip_worktree(
    pl: &PatternList,
    istate: &IndexState,
    select_flag: u32,
    skip_wt_flag: u32,
    show_progress: bool,
) {
    // 1. Pretend the narrowest worktree: only unmerged entries are checked out
    for ce in istate.entries().iter() {
        if select_flag != 0 && !ce.has(select_flag) {
            continue;
        }
        if ce.stage() == 0 && !ce.has(CE_CONFLICTED) {
            ce.set_flags(skip_wt_flag);
        } else {
            ce.clear_flags(skip_wt_flag);
        }
    }

    // 2. Widen worktree according to sparse-checkout file. Matched entries will
    // have skip_wt_flag cleared (i.e. "in")
    clear_ce_flags(istate, select_flag, skip_wt_flag, pl, show_progress);
}

fn populate_from_existing_patterns(o: &UnpackTreesOptions<'_>) {
    match get_sparse_checkout_patterns() {
        None => o.skip_sparse_checkout.set(true),
        Some(pl) => *o.pl.borrow_mut() = Some(Rc::new(pl)),
    }
}

fn update_sparsity_for_prefix(prefix: &[u8], istate: &IndexState) {
    if !istate.is_sparse() {
        return;
    }
    let len = prefix.iter().rposition(|&c| c != b'/').map_or(0, |i| i + 1);
    if len == 0 {
        BUG!("Invalid prefix passed to update_sparsity_for_prefix");
    }
    let ce_prefix = [&prefix[..len], b"/"].concat();

    // If the prefix points to a sparse directory or a path inside a sparse
    // directory, the index should be expanded. This is accomplished in one of two
    // ways:
    // - if the prefix is inside a sparse directory, it will be expanded by the
    //   'ensure_full_index(...)' call in 'index_name_pos(...)'.
    // - if the prefix matches an existing sparse directory entry,
    //   'index_name_pos(...)' will return its index position, triggering the
    //   'ensure_full_index(...)' below.
    if !path_in_cone_mode_sparse_checkout(&ce_prefix, istate) && istate.name_pos(&ce_prefix).is_ok() {
        istate.ensure_full_index();
    }
}

/// The new index before anything is added.
fn prepare_result(o: &UnpackTreesOptions<'_>, repo: &'static Repository) -> Rc<IndexState> {
    let (src, result) = (&o.src_index, IndexState::new(repo));
    result.initialized.set(true);
    result.timestamp.set(src.timestamp.get());
    result.version.set(src.version.get());
    let split_index = src.split_index.borrow().clone();
    if let Some(split_index) = split_index {
        if o.dst_index.as_ref().is_some_and(|dst| Rc::ptr_eq(dst, src)) {
            // o->dst_index (and thus o->src_index) will be discarded and
            // overwritten with the result at the end of this function, so just use
            // src_index's split_index to avoid having to create a new one.
            *result.split_index.borrow_mut() = Some(split_index);
            result.mark_changed(src.cache_changed.get() & SPLIT_INDEX_ORDERED);
        } else {
            result.init_split_index();
        }
    }
    result.oid.set(src.oid.get());
    result.file_stat.set(src.file_stat.get());
    result.fsmonitor_last_update.borrow_mut().clone_from(&src.fsmonitor_last_update.borrow());
    result.fsmonitor_has_run_once.set(src.fsmonitor_has_run_once.get());

    if !src.initialized.get() && !repo.settings().command_requires_full_index && result.is_sparse_index_allowed(0) {
        result.sparse_index.set(SparseIndexMode::Collapsed);
    }
    let result = Rc::new(result);
    o.result.replace(result.clone());
    result
}

/// An entry could not be unpacked.
struct ReturnFailed;

/// Fills the result from the trees and the index.
fn unpack_entries(
    t: &[TreeDesc<'_>],
    o: &UnpackTreesOptions<'_>,
    repo: &'static Repository,
) -> Result<(), ReturnFailed> {
    if !t.is_empty() {
        let prefix = o.prefix.as_deref().unwrap_or_default();
        let mut info = TraverseInfo::new(prefix);
        info.show_all_errors = o.show_all_errors.get();
        info.pathspec = o.pathspec;

        if o.prefix.is_some() {
            // Unpack existing index entries that sort before the prefix the tree is
            // spliced into.  Note that o->merge is always true in this case.
            while let Some(ce) = next_cache_entry(o).filter(|ce| !ce_in_traverse_path(ce, &info)) {
                if unpack_index_entry(&ce, o) < 0 {
                    return Err(ReturnFailed);
                }
            }
        }

        performance_enter();
        trace2::region_enter("unpack_trees", "traverse_trees", Some(repo));
        let ret = traverse_trees(repo, t, &mut info, &mut |mask, dirmask, names, info| {
            unpack_callback(o, mask, dirmask, names, info)
        });
        trace2::region_leave("unpack_trees", "traverse_trees", Some(repo));
        trace_performance_leave!("traverse_trees");
        if ret < 0 {
            return Err(ReturnFailed);
        }
    }

    // Any left-over entries in the index?
    while let Some(ce) = next_cache_entry(o).filter(|_| o.merge) {
        if unpack_index_entry(&ce, o) < 0 {
            return Err(ReturnFailed);
        }
    }
    Ok(())
}

fn unpack_trees_1(
    t: &[TreeDesc<'_>],
    o: &UnpackTreesOptions<'_>,
    repo: &'static Repository,
) -> Result<i32, ReturnFailed> {
    let result = prepare_result(o, repo);
    o.merge_size.set(t.len());
    mark_all_ce_unused(&o.src_index);

    // Sparse checkout loop #1: set NEW_SKIP_WORKTREE on existing entries
    let pl = o.pl.borrow().clone().filter(|_| !o.skip_sparse_checkout.get());
    if let Some(pl) = &pl {
        mark_new_skip_worktree(pl, &o.src_index, 0, CE_NEW_SKIP_WORKTREE, o.verbose_update);
    }

    if o.df_conflict_entry.set(make_empty_transient_cache_entry(b"", None)).is_err() {
        BUG!("o->df_conflict_entry is an output only field");
    }
    unpack_entries(t, o, repo)?;
    mark_all_ce_unused(&o.src_index);

    if o.trivial_merges_only && o.nontrivial_merge.get() {
        return Ok(unpack_failed(o, Some("Merge requires file-level merging")));
    }

    if let Some(pl) = &pl {
        // Sparse checkout loop #2: set NEW_SKIP_WORKTREE on entries not in loop #1
        // If they will have NEW_SKIP_WORKTREE, also set CE_SKIP_WORKTREE so
        // apply_sparse_checkout() won't attempt to remove it from worktree
        mark_new_skip_worktree(pl, &result, CE_ADDED, CE_SKIP_WORKTREE | CE_NEW_SKIP_WORKTREE, o.verbose_update);

        let mut warn = false;
        for i in 0..result.nr() {
            let ce = result.ce(i);
            // Entries marked with CE_ADDED in merged_entry() do not have
            // verify_absent() check (the check is effectively disabled because
            // CE_NEW_SKIP_WORKTREE is set unconditionally).
            //
            // Do the real check now because we have had correct
            // CE_NEW_SKIP_WORKTREE
            if ce.has(CE_ADDED) && verify_absent(&ce, UnpackError::SparseOrphanedNotOverwritten, o) != 0 {
                warn = true;
            }
            if !apply_sparse_checkout(&result, &ce, o) {
                warn = true;
            }
        }
        // Inability to sparsify or de-sparsify individual paths is not an error,
        // but just a warning.
        if warn && o.show_all_errors.get() {
            display_warning_msgs(o);
        }
    }

    let ret = if check_updates(o, &result) { 0 } else { -2 };
    let Some(dst) = &o.dst_index else {
        o.discard_result();
        return Ok(ret);
    };
    result.move_extensions(&o.src_index);
    if ret == 0 {
        if crate::parse::git_env_bool("GIT_TEST_CHECK_CACHE_TREE", false) && !result.cache_tree_verify() {
            return Ok(-1);
        }
        if !o.skip_cache_tree_update && !result.cache_tree_fully_valid() {
            result.cache_tree_update(WRITE_TREE_SILENT | WRITE_TREE_REPAIR);
        }
    }
    result.updated_workdir.set(true);
    drop(o.discard_result());
    match Rc::try_unwrap(result) {
        Ok(result) => dst.assign(result),
        Err(_) => BUG!("the new index is still in use"),
    }
    Ok(ret)
}

/// N-way merges trees into the index.  Returns 0 on success, -1 on failure to
/// manipulate the resulting index, -2 on failure to reflect the changes to the
/// work tree.
///
/// CE_ADDED, CE_UNPACKED and CE_NEW_SKIP_WORKTREE are used internally
pub fn unpack_trees(t: &[TreeDesc<'_>], o: &UnpackTreesOptions<'_>) -> i32 {
    let repo = o.repo();
    if t.len() > MAX_UNPACK_TREES {
        die!("unpack_trees takes at most {} trees", MAX_UNPACK_TREES);
    }
    if o.dir.borrow().is_some() {
        BUG!("o->internal.dir is for internal use only");
    }
    if o.pl.borrow().is_some() {
        BUG!("o->internal.pl is for internal use only");
    }

    performance_enter();
    trace2::region_enter("unpack_trees", "unpack_trees", Some(repo));

    if repo.settings().command_requires_full_index {
        o.src_index.ensure_full_index();
        if let Some(dst) = &o.dst_index {
            dst.ensure_full_index();
        }
    }

    if o.reset == UnpackReset::OverwriteUntracked && o.preserve_ignored {
        BUG!("UNPACK_RESET_OVERWRITE_UNTRACKED incompatible with preserved ignored files");
    }

    if !o.preserve_ignored {
        let mut dir = DirStruct::new(DIR_SHOW_IGNORED);
        dir.setup_standard_excludes();
        o.dir.replace(Some(dir));
    }

    if let Some(prefix) = &o.prefix {
        update_sparsity_for_prefix(prefix, &o.src_index);
    }

    if !repo.cfg().apply_sparse_checkout.get() || !o.update {
        o.skip_sparse_checkout.set(true);
    }
    if !o.skip_sparse_checkout.get() {
        populate_from_existing_patterns(o);
    }

    let ret = unpack_trees_1(t, o, repo).unwrap_or_else(|ReturnFailed| {
        if o.show_all_errors.get() {
            display_error_msgs(o);
        }
        mark_all_ce_unused(&o.src_index);
        let ret = unpack_failed(o, None);
        if o.exiting_early.get() { 0 } else { ret }
    });

    o.pl.take();
    o.dir.take();
    trace2::region_leave("unpack_trees", "unpack_trees", Some(repo));
    trace_performance_leave!("unpack_trees");
    ret
}

/// `enum update_sparsity_result`
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum UpdateSparsityResult {
    Success = 0,
    Warnings = 1,
    IndexUpdateFailures = -1,
    WorktreeUpdateFailures = -2,
}

/// Updates SKIP_WORKTREE bits according to sparsity patterns, and updates the
/// working directory to match.
///
/// CE_NEW_SKIP_WORKTREE is used internally.
pub fn update_sparsity(o: &UnpackTreesOptions<'_>, pl: Option<Rc<PatternList>>) -> UpdateSparsityResult {
    let repo = o.repo();
    let old_show_all_errors = o.show_all_errors.replace(true);
    o.discard_result();

    // Sanity checks
    if !o.update || o.index_only || o.skip_sparse_checkout.get() {
        BUG!("update_sparsity() is for reflecting sparsity patterns in working directory");
    }
    if !o.dst_index.as_ref().is_some_and(|dst| Rc::ptr_eq(dst, &o.src_index)) || o.func.is_some() {
        BUG!("update_sparsity() called wrong");
    }

    performance_enter();

    // If we weren't given patterns, use the recorded ones
    let pl = pl.unwrap_or_else(|| {
        populate_from_existing_patterns(o);
        o.pl.take().unwrap_or_else(|| {
            let use_cone_patterns = repo.cfg().core_sparse_checkout_cone.get();
            Rc::new(PatternList { use_cone_patterns, ..PatternList::default() })
        })
    });

    // Expand sparse directories as needed
    let istate = &o.src_index;
    istate.expand(Some(&pl));

    // Set NEW_SKIP_WORKTREE on existing entries.
    mark_all_ce_unused(istate);
    mark_new_skip_worktree(&pl, istate, 0, CE_NEW_SKIP_WORKTREE, o.verbose_update);

    // Then loop over entries and update/remove as needed
    let mut ret = UpdateSparsityResult::Success;
    let mut i = 0;
    while let Some(ce) = istate.get(i) {
        if ce.stage() != 0 {
            i += warn_conflicted_path(istate, i, o);
            ret = UpdateSparsityResult::Warnings;
            continue;
        }
        if !apply_sparse_checkout(istate, &ce, o) {
            ret = UpdateSparsityResult::Warnings;
        }
        i += 1;
    }

    if !check_updates(o, istate) {
        ret = UpdateSparsityResult::WorktreeUpdateFailures;
    }

    display_warning_msgs(o);
    o.show_all_errors.set(old_show_all_errors);
    trace_performance_leave!("update_sparsity");
    ret
}

// Here come the merge functions

fn reject_merge(ce: &CacheEntry, o: &UnpackTreesOptions<'_>) -> i32 {
    add_rejected_path(o, UnpackError::WouldOverwrite, ce.name())
}

fn same(a: Option<&CeRef>, b: Option<&CeRef>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            !(a.has(CE_CONFLICTED) || b.has(CE_CONFLICTED)) && a.mode() == b.mode() && a.oid() == b.oid()
        }
        _ => false,
    }
}

const IGNORE_CHEATS: u32 = CE_MATCH_IGNORE_VALID | CE_MATCH_IGNORE_SKIP_WORKTREE;

/// When a CE gets turned into an unmerged entry, we want it to be up-to-date.
fn verify_uptodate_1(ce: &CacheEntry, o: &UnpackTreesOptions<'_>, error_type: UnpackError) -> i32 {
    if o.index_only {
        return 0;
    }

    // CE_VALID and CE_SKIP_WORKTREE cheat, we better check again if this entry is
    // truly up-to-date because this file may be overwritten.
    let cheats = ce.has(CE_VALID) || ce.skip_worktree();
    if !cheats && (o.reset != UnpackReset::None || ce.uptodate()) {
        return 0;
    }

    if let Some(st) = lstat(ce.name()) {
        let changed = o.src_index.ie_match_stat(ce, &st, IGNORE_CHEATS);
        if submodule_from_ce(ce).is_some() {
            if check_submodule_move_head(ce, Some("HEAD"), Some(&ce.oid().to_string()), o) != 0 {
                return add_rejected_path(o, error_type, ce.name());
            }
            return 0;
        }
        // Historic default policy was to allow submodule to be out of sync wrt the
        // superproject index. If the submodule was not considered interesting
        // above, we don't care here.
        if changed == 0 || ce.is_gitlink() {
            return 0;
        }
        set_errno(0);
    }
    if errno() == libc::ENOENT {
        return 0;
    }
    add_rejected_path(o, error_type, ce.name())
}

fn verify_uptodate(ce: &CacheEntry, o: &UnpackTreesOptions<'_>) -> i32 {
    if !o.skip_sparse_checkout.get() && ce.skip_worktree() && ce.has(CE_NEW_SKIP_WORKTREE) {
        return 0;
    }
    verify_uptodate_1(ce, o, UnpackError::NotUptodateFile)
}

/// TODO: We should actually invalidate the result, not src_index [1]. But since
/// cache tree and untracked cache both are not copied to the result until
/// unpacking is complete, we invalidate them on src_index instead with the
/// assumption that they will be copied to dst_index at the end.
///
/// [1] src_index->cache_tree is also used in unpack_callback() so if we invalidate
/// the result, we need to update it to use the cache tree of the result as well.
fn invalidate_ce_path(ce: &CacheEntry, o: &UnpackTreesOptions<'_>) {
    o.src_index.cache_tree_invalidate_path(ce.name());
    untracked_cache_invalidate_path(&o.src_index, ce.name(), true);
}

/// Checks that checking out a directory is not going to overwrite any working
/// files in it. Returns the number of index entries below it or -1.
fn verify_clean_subdirectory(ce: &CacheEntry, o: &UnpackTreesOptions<'_>) -> i32 {
    // we are about to extract "ce->name"; we would not want to lose anything in
    // the existing directory there.
    if ce.is_gitlink() {
        let sub_head = repo_resolve_gitlink_ref(o.repo(), ce.name(), b"HEAD");
        // If we are not going to update the submodule, then we don't care.
        if sub_head == Some(ce.oid()) {
            return 0;
        }
        // verify_clean_submodule()
        let sub_head = sub_head.map(|oid| oid.to_string());
        return check_submodule_move_head(ce, sub_head.as_deref(), Some(&ce.oid().to_string()), o);
    }

    // First let's make sure we do not have a local modification in that directory.
    let mut path = ce.name().to_vec();
    path.push(b'/');
    let mut cnt = 0;
    let mut i = locate_in_src_index(ce, o);
    while let Some(ce2) = o.src_index.get(i).filter(|ce2| ce2.name().starts_with(&path)) {
        // ce2->name is an entry in the subdirectory to be removed.
        if ce2.stage() == 0 {
            if verify_uptodate(&ce2, o) != 0 {
                return -1;
            }
            add_entry(o, &ce2, CE_REMOVE, 0);
            invalidate_ce_path(ce, o);
            mark_ce_used(&ce2, o);
        }
        cnt += 1;
        i += 1;
    }

    // Do not lose a locally present file that is not ignored.
    let mut d = DirStruct::default();
    if o.dir.borrow().is_some() {
        d.setup_standard_excludes();
    }
    if read_directory(&mut d, &o.src_index, &path, None) != 0 {
        return add_rejected_path(o, UnpackError::NotUptodateDir, ce.name());
    }

    // Do not lose startup_info->original_cwd
    if original_cwd().is_some_and(|cwd| cwd == ce.name()) {
        return add_rejected_path(o, UnpackError::CwdInTheWay, ce.name());
    }
    cnt
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AbsentChecking {
    CompletelyAbsent,
    AnyDirectory,
}

/// `ce` is absent if `name` is only a leading part of its name.
fn check_ok_to_remove(
    name: &[u8],
    mut dtype: u8,
    ce: Option<&CeRef>,
    st: &Stat,
    error_type: UnpackError,
    absent_type: AbsentChecking,
    o: &UnpackTreesOptions<'_>,
) -> i32 {
    // It may be that the 'lstat()' succeeded even though target 'ce' was absent,
    // because there is an old entry that is different only in case..
    //
    // Ignore that lstat() if it matches: icase_exists() sees if we can find a
    // case-insensitive match in the index that also matches the stat information,
    // and assume it's that other file!
    if o.repo().ignore_case()
        && let Some(src) = o.src_index.file_exists(name, true)
        && o.src_index.ie_match_stat(&src, st, IGNORE_CHEATS) == 0
    {
        return 0;
    }

    if let Some(mut dir) = o.dir.take() {
        let excluded = dir.is_excluded(&o.src_index, name, &mut dtype);
        o.dir.replace(Some(dir));
        // The name is explicitly excluded, so it is Ok to overwrite it.
        if excluded {
            return 0;
        }
    }
    if s_isdir(u32::from(st.st_mode)) {
        // We are checking out path "foo" and found "foo/." in the working tree.
        // This is tricky -- if we have modified files that are in "foo/" we would
        // lose them.
        let Some(ce) = ce else { BUG!("a directory stands in the way of '{}'", b(name)) };
        return verify_clean_subdirectory(ce, o).min(0);
    }

    // If we only care about directories, then we can remove
    if absent_type == AbsentChecking::AnyDirectory {
        return 0;
    }

    // The previous round may already have decided to delete this path, which is in a
    // subdirectory that is being replaced with a blob.
    if o.result().file_exists(name, false).is_some_and(|ce| ce.has(CE_REMOVE)) {
        return 0;
    }
    add_rejected_path(o, error_type, name)
}

/// We do not want to remove or overwrite a working tree file that is not tracked,
/// unless it is ignored.
fn verify_absent_1(
    ce: &CeRef,
    error_type: UnpackError,
    absent_type: AbsentChecking,
    o: &UnpackTreesOptions<'_>,
) -> i32 {
    if o.index_only || !o.update {
        return 0;
    }

    if o.reset == UnpackReset::OverwriteUntracked {
        // Avoid nuking startup_info->original_cwd...
        if original_cwd().is_some_and(|cwd| cwd == ce.name()) {
            return add_rejected_path(o, UnpackError::CwdInTheWay, ce.name());
        }
        // ...but nuke anything else.
        return 0;
    }

    let move_head = || check_submodule_move_head(ce, Some(&ce.oid().to_string()), None, o);
    match check_leading_path(ce.name(), false) {
        LeadingPath::Missing => 0,
        LeadingPath::Other(len) => {
            let path = &ce.name()[..len];
            let Some(st) = lstat(path) else { return error_errno!(raw "cannot stat '{}'", b(path)) };
            if submodule_from_ce(ce).is_some() {
                return move_head();
            }
            check_ok_to_remove(path, libc::DT_UNKNOWN, None, &st, error_type, absent_type, o)
        }
        LeadingPath::Directory => {
            let Some(st) = lstat(ce.name()) else {
                if errno() != libc::ENOENT {
                    return error_errno!(raw "cannot stat '{}'", b(ce.name()));
                }
                return 0;
            };
            if submodule_from_ce(ce).is_some() {
                return move_head();
            }
            check_ok_to_remove(ce.name(), ce_to_dtype(ce), Some(ce), &st, error_type, absent_type, o)
        }
    }
}

fn verify_absent(ce: &CeRef, error_type: UnpackError, o: &UnpackTreesOptions<'_>) -> i32 {
    if !o.skip_sparse_checkout.get() && ce.has(CE_NEW_SKIP_WORKTREE) {
        return 0;
    }
    verify_absent_1(ce, error_type, AbsentChecking::CompletelyAbsent, o)
}

fn verify_absent_if_directory(ce: &CeRef, error_type: UnpackError, o: &UnpackTreesOptions<'_>) -> i32 {
    if !o.skip_sparse_checkout.get() && ce.has(CE_NEW_SKIP_WORKTREE) {
        return 0;
    }
    verify_absent_1(ce, error_type, AbsentChecking::AnyDirectory, o)
}

fn merged_entry(ce: &CeRef, old: Option<&CeRef>, o: &UnpackTreesOptions<'_>) -> i32 {
    let mut update = CE_UPDATE;
    let merge = o.result().dup_entry(ce);
    let moves_submodule = || submodule_from_ce(ce).is_some() && file_exists(ce.name());

    match old {
        None => {
            // New index entries. In sparse checkout, the following verify_absent()
            // will be delayed until after traverse_trees() finishes in
            // unpack_trees(), then:
            //
            //  - CE_NEW_SKIP_WORKTREE will be computed correctly
            //  - verify_absent() be called again, this time with correct
            //    CE_NEW_SKIP_WORKTREE
            //
            // verify_absent() call here does nothing in sparse checkout (i.e.
            // o->skip_sparse_checkout == 0)
            update |= CE_ADDED;
            merge.set_flags(CE_NEW_SKIP_WORKTREE);

            if verify_absent(&merge, UnpackError::WouldLoseUntrackedOverwritten, o) != 0 {
                return -1;
            }
            invalidate_ce_path(&merge, o);

            if moves_submodule() {
                let ret = check_submodule_move_head(ce, None, Some(&ce.oid().to_string()), o);
                if ret != 0 {
                    return ret;
                }
            }
        }
        Some(old) if !old.has(CE_CONFLICTED) => {
            // See if we can re-use the old CE directly? That way we get the
            // uptodate stat info.
            //
            // This also removes the UPDATE flag on a match; otherwise we will end up
            // overwriting local changes in the work tree.
            if same(Some(old), Some(&merge)) {
                merge.copy_from(old);
                update = 0;
            } else {
                if verify_uptodate(old, o) != 0 {
                    return -1;
                }
                // Migrate old flags over
                update |= old.flags() & (CE_SKIP_WORKTREE | CE_NEW_SKIP_WORKTREE);
                invalidate_ce_path(old, o);
            }

            if moves_submodule() {
                let ret = check_submodule_move_head(ce, Some(&old.oid().to_string()), Some(&ce.oid().to_string()), o);
                if ret != 0 {
                    return ret;
                }
            }
        }
        Some(old) => {
            // Previously unmerged entry left as an existence marker by
            // read_index_unmerged();
            if verify_absent_if_directory(&merge, UnpackError::WouldLoseUntrackedOverwritten, o) != 0 {
                return -1;
            }
            invalidate_ce_path(old, o);
        }
    }

    if do_add_entry(o, merge, update, CE_STAGEMASK) { 1 } else { -1 }
}

fn merged_sparse_dir(src: &[Option<CeRef>], o: &UnpackTreesOptions<'_>) -> i32 {
    let repo = o.repo();
    let Some(dir) = &src[0] else { BUG!("no sparse directory to merge") };
    // Create the tree traversal information for traversing into *only* the sparse
    // directory.
    let mut info = TraverseInfo::new(dir.name());
    info.show_all_errors = o.show_all_errors.get();
    info.pathspec = o.pathspec;

    // Get the tree descriptors of the sparse directory in each of the merging trees
    let bufs: Vec<Vec<u8>> = src
        .iter()
        .map(|ce| fill_tree_descriptor(repo, ce.as_ref().map(|ce| ce.oid()).filter(|oid| !oid.is_null()).as_ref()))
        .collect();
    let t: Vec<TreeDesc<'_>> = bufs.iter().map(|buf| TreeDesc::new(repo.hash_algo(), buf)).collect();
    traverse_trees(repo, &t, &mut info, &mut |mask, dirmask, names, info| {
        unpack_sparse_callback(o, mask, dirmask, names, info)
    })
}

fn deleted_entry(ce: &CeRef, old: Option<&CeRef>, o: &UnpackTreesOptions<'_>) -> i32 {
    // Did it exist in the index?
    let Some(old) = old else {
        return if verify_absent(ce, UnpackError::WouldLoseUntrackedRemoved, o) != 0 { -1 } else { 0 };
    };
    if verify_absent_if_directory(ce, UnpackError::WouldLoseUntrackedRemoved, o) != 0 {
        return -1;
    }
    if !old.has(CE_CONFLICTED) && verify_uptodate(old, o) != 0 {
        return -1;
    }
    add_entry(o, ce, CE_REMOVE, 0);
    invalidate_ce_path(ce, o);
    1
}

fn keep_entry(ce: &CeRef, o: &UnpackTreesOptions<'_>) -> i32 {
    add_entry(o, ce, 0, 0);
    if ce.stage() != 0 {
        invalidate_ce_path(ce, o);
    }
    1
}

/// The numbers are those of the cases in
/// Documentation/technical/trivial-merge.adoc.
pub fn threeway_merge(stages: &[Option<CeRef>], o: &UnpackTreesOptions<'_>) -> i32 {
    let ancestors = &stages[1..o.head_idx];
    let any_anc_missing = ancestors.iter().any(|ce| o.real(ce).is_none());
    let no_anc_exists = ancestors.iter().all(|ce| o.real(ce).is_none());

    let index = stages[0].as_ref();
    let df_conflict_head = o.is_df_conflict(stages[o.head_idx].as_ref());
    let df_conflict_remote = o.is_df_conflict(stages[o.head_idx + 1].as_ref());
    let head = o.real(&stages[o.head_idx]);
    let remote = o.real(&stages[o.head_idx + 1]);

    // First, if there's a #16 situation, note that to prevent #13 and #14.
    let (mut head_match, mut remote_match) = (false, false);
    if !same(remote, head) {
        head_match = ancestors.iter().any(|ce| same(ce.as_ref(), head));
        remote_match = ancestors.iter().any(|ce| same(ce.as_ref(), remote));
    }

    let reject = |index: &CeRef| {
        if index.is_sparse_dir() { merged_sparse_dir(&stages[..4], o) } else { reject_merge(index, o) }
    };

    // We start with cases where the index is allowed to match something other than
    // the head: #14(ALT) and #2ALT, where it is permitted to match the result
    // instead.
    // #14, #14ALT, #2ALT
    if let Some(remote) = remote
        && !df_conflict_head
        && head_match
        && !remote_match
    {
        if let Some(index) = index
            && !same(Some(index), Some(remote))
            && !same(Some(index), head)
        {
            return reject(index);
        }
        return merged_entry(remote, index, o);
    }
    // If we have an entry in the index cache, then we want to make sure that it
    // matches head.
    if let Some(index) = index
        && !same(Some(index), head)
    {
        return reject(index);
    }

    if let Some(head) = head {
        // #5ALT, #15
        if same(Some(head), remote) {
            return merged_entry(head, index, o);
        }
        // #13, #3ALT
        if !df_conflict_remote && remote_match && !head_match {
            return merged_entry(head, index, o);
        }
    }

    // #1
    if head.is_none() && remote.is_none() && any_anc_missing {
        return 0;
    }

    // Under the "aggressive" rule, we resolve mostly trivial cases that we
    // historically had git-merge-one-file resolve.
    if o.aggressive {
        let ce = index.or(head).or(remote).or_else(|| ancestors.iter().find_map(|ce| o.real(ce)));

        // Deleted in both.
        // Deleted in one and unchanged in the other.
        if (head.is_none() && remote.is_none())
            || (head.is_none() && remote.is_some() && remote_match)
            || (remote.is_none() && head.is_some() && head_match)
        {
            if let Some(index) = index {
                return deleted_entry(index, Some(index), o);
            }
            if let Some(ce) = ce
                && head.is_some()
                && verify_absent(ce, UnpackError::WouldLoseUntrackedRemoved, o) != 0
            {
                return -1;
            }
            return 0;
        }
        // Added in both, identically.
        if let Some(head) = head
            && no_anc_exists
            && remote.is_some()
            && same(Some(head), remote)
        {
            return merged_entry(head, index, o);
        }
    }

    // Handle "no merge" cases (see t/t1000-read-tree-m-3way.sh)
    if let Some(index) = index {
        // If we've reached the "no merge" cases and we're merging a sparse
        // directory, we may have an "edit/edit" conflict that can be resolved by
        // individually merging directory contents.
        if index.is_sparse_dir() {
            return merged_sparse_dir(&stages[..4], o);
        }
        // If we're not merging a sparse directory, ensure the index is up-to-date to
        // avoid files getting overwritten with conflict resolution files
        if verify_uptodate(index, o) != 0 {
            return -1;
        }
    }

    o.nontrivial_merge.set(true);

    // #2, #3, #4, #6, #7, #9, #10, #11.
    let mut count = 0;
    if (!head_match || !remote_match)
        && let Some(ce) = ancestors.iter().find_map(|ce| o.real(ce))
    {
        keep_entry(ce, o);
        count += 1;
    }
    if let Some(head) = head {
        count += keep_entry(head, o);
    }
    if let Some(remote) = remote {
        count += keep_entry(remote, o);
    }
    count
}

/// Two-way merge.
///
/// The rule is to "carry forward" what is in the index without losing information
/// across a "fast-forward", favoring a successful merge over a merge failure when
/// it makes sense.  For details of the "carry forward" rule, please see
/// `<Documentation/git-read-tree.adoc>`.
pub fn twoway_merge(src: &[Option<CeRef>], o: &UnpackTreesOptions<'_>) -> i32 {
    if o.merge_size() != 2 {
        return error!("Cannot do a twoway merge of {} trees", o.merge_size());
    }
    let (oldtree, newtree) = (o.real(&src[1]), o.real(&src[2]));

    let Some(current) = &src[0] else {
        return match (oldtree, newtree) {
            // deletion of the path was staged;
            (Some(oldtree), Some(newtree)) if !o.initial_checkout => {
                if same(Some(oldtree), Some(newtree)) {
                    1
                } else {
                    reject_merge(oldtree, o)
                }
            }
            (_, Some(newtree)) => merged_entry(newtree, None, o),
            (Some(oldtree), None) => deleted_entry(oldtree, None, o),
            (None, None) => BUG!("nothing to merge"),
        };
    };
    let index = Some(current);

    if current.has(CE_CONFLICTED) {
        if same(oldtree, newtree) || o.reset != UnpackReset::None {
            return match newtree {
                None => deleted_entry(current, index, o),
                Some(newtree) => merged_entry(newtree, index, o),
            };
        }
        return reject_merge(current, o);
    }
    match (oldtree, newtree) {
        (None, None) => return keep_entry(current, o), // 4 and 5
        (None, Some(newtree)) => {
            // 6 and 7
            if same(index, Some(newtree)) {
                return keep_entry(current, o);
            }
            // This case is a directory/file conflict across the sparse-index
            // boundary. When we are changing from one path to another via 'git
            // checkout', then we want to replace one entry with another via
            // merged_entry(). If there are staged changes, then we should reject the
            // merge instead.
            if current.is_sparse_dir() != newtree.is_sparse_dir() && current.stage() == 0 {
                return merged_entry(newtree, index, o);
            }
        }
        (Some(oldtree), Some(newtree)) => {
            // 14 and 15, 18 and 19
            if same(Some(oldtree), Some(newtree)) || same(index, Some(newtree)) {
                return keep_entry(current, o);
            }
            // 20 or 21
            if same(index, Some(oldtree)) {
                return merged_entry(newtree, index, o);
            }
        }
        (Some(oldtree), None) => {
            // 10 or 11
            if same(index, Some(oldtree)) {
                return deleted_entry(oldtree, index, o);
            }
        }
    }
    if current.is_sparse_dir() {
        // The sparse directories differ, but we don't know whether that's because of
        // two different files in the directory being modified (can be trivially
        // merged) or if there is a real file conflict. Merge the sparse directory by
        // OID to compare file-by-file.
        return merged_sparse_dir(&src[..3], o);
    }
    reject_merge(current, o)
}

/// Bind merge.
///
/// Keep the index entries at stage0, collapse stage1 but make sure stage0 does not
/// have anything there.
pub fn bind_merge(src: &[Option<CeRef>], o: &UnpackTreesOptions<'_>) -> i32 {
    if o.merge_size() != 1 {
        return error!("Cannot do a bind merge of {} trees", o.merge_size());
    }
    match (&src[0], &src[1]) {
        (Some(_), Some(_)) if o.quiet => -1,
        (Some(old), Some(a)) => error_with(
            o.message(UnpackError::BindOverlap as usize),
            &[&o.super_prefixed(a.name()), &o.super_prefixed(old.name())],
        ),
        (Some(old), None) => keep_entry(old, o),
        (None, Some(a)) => merged_entry(a, None, o),
        (None, None) => BUG!("nothing to merge"),
    }
}

/// One-way merge.
///
/// The rule is:
/// - take the stat information from stage0, take the data from stage1
pub fn oneway_merge(src: &[Option<CeRef>], o: &UnpackTreesOptions<'_>) -> i32 {
    if o.merge_size() != 1 {
        return error!("Cannot do a oneway merge of {} trees", o.merge_size());
    }
    let old = src[0].as_ref();
    let Some(a) = o.real(&src[1]) else {
        let Some(old) = old else { BUG!("nothing to merge") };
        return deleted_entry(old, Some(old), o);
    };
    let Some(old) = old.filter(|old| same(Some(old), Some(a))) else {
        return merged_entry(a, old, o);
    };

    let mut update = 0;
    if o.reset != UnpackReset::None
        && o.update
        && !old.uptodate()
        && !old.skip_worktree()
        && !old.has(CE_FSMONITOR_VALID)
        && lstat(old.name()).is_none_or(|st| o.src_index.ie_match_stat(old, &st, IGNORE_CHEATS) != 0)
    {
        update |= CE_UPDATE;
    }
    if o.update && old.is_gitlink() && should_update_submodules() && verify_uptodate(old, o) == 0 {
        update |= CE_UPDATE;
    }
    add_entry(o, old, update, CE_STAGEMASK);
    0
}

/// Merges worktree and untracked entries in a stash entry.
///
/// Ignore all index entries. Collapse remaining trees but make sure that they
/// don't have any conflicting files.
pub fn stash_worktree_untracked_merge(src: &[Option<CeRef>], o: &UnpackTreesOptions<'_>) -> i32 {
    if o.merge_size() != 2 {
        BUG!("invalid merge_size: {}", o.merge_size());
    }
    match (&src[1], &src[2]) {
        (Some(worktree), Some(_)) => {
            error!("worktree and untracked commit have duplicate entries: {}", b(&o.super_prefixed(worktree.name())))
        }
        (Some(ce), None) | (None, Some(ce)) => merged_entry(ce, None, o),
        (None, None) => BUG!("nothing to merge"),
    }
}
