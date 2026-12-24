//! Comparing the index with the work tree and with trees. Ported from diff-lib.c.

use crate::cache_entry::{CE_FSMONITOR_VALID, CE_VALID, CacheEntry, CeRef};
use crate::combine_diff::show_combined_diff;
use crate::commit::lookup_commit_reference;
use crate::commit_reach::repo_get_merge_bases;
use crate::diff::{
    CombineDiffParent, CombineDiffPath, DIFF_FORMAT_PATCH, DIFF_STATUS_MODIFIED, DiffAddRemove, DiffChange, DiffFlags,
    DiffOptions, diff_addremove, diff_can_quit_early, diff_change, diff_flush, diff_result_code, diff_same,
    diff_set_mnemonic_prefix, diff_setup_done, diff_unmerge, diffcore_fix_diff_index, diffcore_std,
};
use crate::hash::ObjectId;
use crate::object_name::repo_get_oid;
use crate::pathspec::ce_path_match;
use crate::read_cache::{CE_MATCH_RACY_IS_DIRTY, ce_mode_from_stat, fake_lstat};
use crate::refs::repo_resolve_gitlink_ref;
use crate::repository::{Repository, the_repository};
use crate::revision::{RevInfo, SetupRevisionOpt, setup_revisions};
use crate::submodule::{is_submodule_modified, set_diffopt_flags_from_submodule_config};
use crate::symlinks::has_symlink_leading_path;
use crate::trace::{getnanotime, performance_enter, performance_fl, performance_leave_fl};
use crate::tree::parse_tree_indirect;
use crate::tree_diff::diff_tree_oid;
use crate::tree_walk::TreeDesc;
use crate::unpack_trees::{UnpackTreesOptions, unpack_trees};
use crate::usage::{b, errno};
use crate::wrapper::{is_missing_file_error, lstat, s_isdir};
use libc::stat as Stat;
use std::cell::RefCell;
use std::rc::Rc;

/// report racily-clean paths as modified
pub const DIFF_RACY_IS_MODIFIED: u32 = 0o2;
/// Accepted by `run_diff_files()`, where it no longer has a meaning.
pub const DIFF_SILENT_ON_REMOVED: u32 = 0o1;

pub const DIFF_INDEX_CACHED: u32 = 0o1;
pub const DIFF_INDEX_MERGE_BASE: u32 = 0o2;

// diff-files

/// Has the work tree entity been removed?
///
/// `None` if it was removed from the work tree, the stat data if an entity to be
/// compared with the cache entry `ce` still exists (the latter includes the case where a directory that is not a
/// submodule repository exists for `ce` that is a submodule -- it is a submodule
/// that is not checked out), or an error number.
fn check_removed(ce: &CacheEntry) -> Result<Option<Stat>, i32> {
    if ce.has(CE_FSMONITOR_VALID) {
        return Ok(Some(fake_lstat(ce)));
    }

    let Some(st) = lstat(ce.name()) else {
        let err = errno();
        return if is_missing_file_error(err) { Ok(None) } else { Err(err) };
    };

    if has_symlink_leading_path(ce.name()) {
        return Ok(None);
    }
    // If ce is already a gitlink, we can have a plain
    // directory (i.e. the submodule is not checked out),
    // or a checked out submodule.  Either case this is not
    // a case where something was removed from the work tree,
    // so we will return the stat data.
    //
    // Otherwise, if the directory is not a submodule
    // repository, that means ce which was a blob turned into
    // a directory --- the blob was removed!
    if s_isdir(st.st_mode)
        && !ce.is_gitlink()
        && repo_resolve_gitlink_ref(the_repository(), ce.name(), b"HEAD").is_none()
    {
        return Ok(None);
    }
    Ok(Some(st))
}

fn perror(name: &[u8], err: i32) {
    eprintf!("{}: {}\n", b(name), crate::usage::strerror(err));
}

/// Has a file changed or has a submodule new commits or a dirty work tree?
///
/// Returns whether changes are detected. If the dirty_submodules
/// option is set, the caller does not only want to know if a submodule is
/// modified at all but wants to know all the conditions that are met (new
/// commits, untracked content and/or modified content), which are the second
/// value.
fn match_stat_with_submodule(diffopt: &DiffOptions, ce: &CacheEntry, st: &Stat, ce_option: u32) -> (bool, u32) {
    let mut changed = diffopt.repo.index().ie_match_stat(ce, st, ce_option) != 0;
    let mut dirty_submodule = 0;
    if ce.is_gitlink() {
        let mut flags = diffopt.flags;
        if !flags.override_submodule_config {
            set_diffopt_flags_from_submodule_config(&mut flags, ce.name());
        }
        if flags.ignore_submodules {
            changed = false;
        } else if !flags.ignore_dirty_submodules && (!changed || flags.dirty_submodules) {
            dirty_submodule = is_submodule_modified(ce.name(), flags.ignore_untracked_in_submodules);
        }
    }
    (changed, dirty_submodule)
}

/// Is the path outside of the directory of `--relative`?
fn is_outside_prefix(diffopt: &DiffOptions, name: &[u8]) -> bool {
    let prefix = diffopt.prefix.as_deref().unwrap_or_default();
    !name.starts_with(&prefix[..diffopt.prefix_length.min(prefix.len())])
}

fn combine_diff_path(path: &[u8], mode: u32) -> CombineDiffPath {
    let oid = the_repository().hash_algo().null_oid();
    let parent = CombineDiffParent { status: 0, mode: 0, oid, path: None };
    CombineDiffPath { path: path.to_vec(), mode, oid, parent: vec![parent.clone(), parent] }
}

fn add_remove(
    diffopt: &mut DiffOptions,
    addremove: u8,
    mode: u32,
    oid: &ObjectId,
    valid: bool,
    ce: &CacheEntry,
    dirty_submodule: u32,
) {
    diff_addremove(
        diffopt,
        &DiffAddRemove { addremove, mode, oid, oid_valid: valid, fullpath: ce.name(), dirty_submodule },
    );
}

/// `run_diff_files()`: compares the index with the work tree.
pub fn run_diff_files(revs: &mut RevInfo, option: u32) {
    let ce_option = if option & DIFF_RACY_IS_MODIFIED != 0 { CE_MATCH_RACY_IS_DIRTY } else { 0 };
    let start = getnanotime();
    let istate = revs.diffopt.repo.index();
    let null_oid = the_repository().hash_algo().null_oid();

    if revs.diffopt.max_depth_valid {
        die!("max-depth is not supported for worktree diffs");
    }

    diff_set_mnemonic_prefix(&mut revs.diffopt, b"i/", b"w/");

    istate.refresh_fsmonitor();

    let diff_unmerged_stage = u32::try_from(revs.max_count).unwrap_or(2);
    let entries = istate.nr();
    let mut i = 0;
    while i < entries {
        let mut ce = istate.ce(i);
        i += 1;

        if diff_can_quit_early(&revs.diffopt) {
            break;
        }

        // NEEDSWORK:
        // Here we filter with pathspec but the result is further
        // filtered out when --relative is in effect.  To end-users,
        // a pathspec element that matched only to paths outside the
        // current directory is like not matching anything at all;
        // the handling of ps_matched[] here may become problematic
        // if/when we add the "--error-unmatch" option to "git diff".
        if ce_path_match(&istate, &ce, &revs.prune_data, revs.ps_matched.as_deref_mut()) == 0 {
            continue;
        }

        if is_outside_prefix(&revs.diffopt, ce.name()) {
            continue;
        }

        if ce.stage() != 0 {
            let mut num_compare_stages = 0;

            let wt_mode = match check_removed(&ce) {
                Ok(Some(st)) => ce_mode_from_stat(revs.repo, Some(&ce), u32::from(st.st_mode)),
                Ok(None) => 0,
                Err(err) => {
                    perror(ce.name(), err);
                    continue;
                }
            };

            // Allocate space for two parents, which will come from
            // index stages #2 and #3, if present. Below we'll fill
            // these from (stage - 2).
            let mut dpath = combine_diff_path(ce.name(), wt_mode);

            i -= 1;
            while i < entries {
                let nce = istate.ce(i);
                if !ce.same_name(&nce) {
                    break;
                }

                // Stage #2 (ours) is the first parent,
                // stage #3 (theirs) is the second.
                let stage = nce.stage();
                if stage >= 2 {
                    num_compare_stages += 1;
                    let parent = &mut dpath.parent[stage as usize - 2];
                    parent.oid = nce.oid();
                    parent.mode = ce_mode_from_stat(revs.repo, Some(&nce), nce.mode());
                    parent.status = DIFF_STATUS_MODIFIED;
                }

                // diff against the proper unmerged stage
                if stage == diff_unmerged_stage {
                    ce = nce;
                }
                i += 1;
            }

            if revs.combine_merges && num_compare_stages == 2 {
                show_combined_diff(&mut dpath, revs);
                continue;
            }

            // Show the diff for the 'ce' if we found the one
            // from the desired stage.
            let pair = diff_unmerge(&mut revs.diffopt, ce.name());
            if wt_mode != 0
                && let Some(pair) = pair
            {
                pair.two.mode.set(wt_mode);
            }
            if ce.stage() != diff_unmerged_stage {
                continue;
            }
        }

        let find_copies_harder = revs.diffopt.flags.find_copies_harder;
        if ce.uptodate() || ce.skip_worktree() {
            if find_copies_harder {
                diff_same(&mut revs.diffopt, ce.mode(), &ce.oid(), ce.name());
            }
            continue;
        }

        // When CE_VALID is set (via "update-index --assume-unchanged"
        // or via adding paths while core.ignorestat is set to true),
        // the user has promised that the working tree file for that
        // path will not be modified.  When CE_FSMONITOR_VALID is true,
        // the fsmonitor knows that the path hasn't been modified since
        // we refreshed the cached stat information.  In either case,
        // we do not have to stat to see if the path has been removed
        // or modified.
        let (changed, dirty_submodule, newmode);
        if ce.flags() & (CE_VALID | CE_FSMONITOR_VALID) != 0 {
            (changed, dirty_submodule, newmode) = (false, 0, ce.mode());
        } else {
            let st = match check_removed(&ce) {
                Ok(Some(st)) => st,
                Ok(None) => {
                    let oid = ce.oid();
                    add_remove(&mut revs.diffopt, b'-', ce.mode(), &oid, !oid.is_null(), &ce, 0);
                    continue;
                }
                Err(err) => {
                    perror(ce.name(), err);
                    continue;
                }
            };
            if revs.diffopt.ita_invisible_in_index && ce.intent_to_add() {
                let mode = ce_mode_from_stat(revs.repo, Some(&ce), u32::from(st.st_mode));
                add_remove(&mut revs.diffopt, b'+', mode, &null_oid, false, &ce, 0);
                continue;
            }

            (changed, dirty_submodule) = match_stat_with_submodule(&revs.diffopt, &ce, &st, ce_option);
            newmode = ce_mode_from_stat(revs.repo, Some(&ce), u32::from(st.st_mode));
        }

        if !changed && dirty_submodule == 0 {
            ce.mark_uptodate();
            istate.mark_fsmonitor_valid(&ce);
            if find_copies_harder {
                diff_same(&mut revs.diffopt, newmode, &ce.oid(), ce.name());
            }
            continue;
        }
        let old_oid = ce.oid();
        let new_oid = if changed { null_oid } else { old_oid };
        diff_change(
            &mut revs.diffopt,
            &DiffChange {
                old_mode: ce.mode(),
                new_mode: newmode,
                old_oid: &old_oid,
                new_oid: &new_oid,
                old_oid_valid: !old_oid.is_null(),
                new_oid_valid: !new_oid.is_null(),
                fullpath: ce.name(),
                old_dirty_submodule: 0,
                new_dirty_submodule: dirty_submodule,
            },
        );
    }
    diffcore_std(&mut revs.diffopt);
    diff_flush(&mut revs.diffopt);
    performance_fl(file!(), line!(), getnanotime() - start, Some(format_args!("diff-files")));
}

// diff-index

/// The object ID and mode to compare with, and the state of the submodule. `None`
/// if there is nothing in the work tree.
fn get_stat_data(
    ce: &CacheEntry,
    cached: bool,
    match_missing: bool,
    diffopt: &DiffOptions,
) -> Option<(ObjectId, u32, u32)> {
    let unchanged = (ce.oid(), ce.mode(), 0);
    if cached || ce.uptodate() {
        return Some(unchanged);
    }
    let Some(st) = check_removed(ce).ok()? else { return match_missing.then_some(unchanged) };
    let (changed, dirty_submodule) = match_stat_with_submodule(diffopt, ce, &st, 0);
    if changed {
        let mode = ce_mode_from_stat(diffopt.repo, Some(ce), u32::from(st.st_mode));
        return Some((the_repository().hash_algo().null_oid(), mode, dirty_submodule));
    }
    Some((unchanged.0, unchanged.1, dirty_submodule))
}

fn show_new_file(revs: &mut RevInfo, new_file: &CacheEntry, cached: bool, match_missing: bool) {
    if new_file.is_sparse_dir() {
        diff_tree_oid(None, Some(&new_file.oid()), new_file.name(), &mut revs.diffopt);
        return;
    }

    // New file in the index: it might actually be different in
    // the working tree.
    let Some((oid, mode, dirty_submodule)) = get_stat_data(new_file, cached, match_missing, &revs.diffopt) else {
        return;
    };
    add_remove(&mut revs.diffopt, b'+', mode, &oid, !oid.is_null(), new_file, dirty_submodule);
}

fn show_modified(
    revs: &mut RevInfo,
    old_entry: &CacheEntry,
    new_entry: &CacheEntry,
    cached: bool,
    match_missing: bool,
) {
    assert_eq!(old_entry.is_sparse_dir(), new_entry.is_sparse_dir());
    let old_oid = old_entry.oid();

    // If both are sparse directory entries, then expand the
    // modifications to the file level. If only one was a sparse
    // directory, then they appear as an add and delete instead of
    // a modification.
    if new_entry.is_sparse_dir() {
        diff_tree_oid(Some(&old_oid), Some(&new_entry.oid()), new_entry.name(), &mut revs.diffopt);
        return;
    }

    let Some((oid, mode, dirty_submodule)) = get_stat_data(new_entry, cached, match_missing, &revs.diffopt) else {
        add_remove(&mut revs.diffopt, b'-', old_entry.mode(), &old_oid, true, old_entry, 0);
        return;
    };

    if revs.combine_merges && !cached && (oid != old_oid || old_oid != new_entry.oid()) {
        let mut p = combine_diff_path(new_entry.name(), mode);
        for (parent, entry) in p.parent.iter_mut().zip([new_entry, old_entry]) {
            parent.status = DIFF_STATUS_MODIFIED;
            parent.mode = entry.mode();
            parent.oid = entry.oid();
        }
        show_combined_diff(&mut p, revs);
        return;
    }

    let oldmode = old_entry.mode();
    if mode != oldmode || oid != old_oid || dirty_submodule != 0 {
        diff_change(
            &mut revs.diffopt,
            &DiffChange {
                old_mode: oldmode,
                new_mode: mode,
                old_oid: &old_oid,
                new_oid: &oid,
                old_oid_valid: true,
                new_oid_valid: !oid.is_null(),
                fullpath: old_entry.name(),
                old_dirty_submodule: 0,
                new_dirty_submodule: dirty_submodule,
            },
        );
    } else if revs.diffopt.flags.find_copies_harder {
        diff_same(&mut revs.diffopt, mode, &oid, old_entry.name());
    }
}

/// This gets a mix of an existing index and a tree, one pathname entry
/// at a time. The index entry may be a single stage-0 one, but it could
/// also be multiple unmerged entries.
fn do_oneway_diff(o: &UnpackTreesOptions<'_>, revs: &mut RevInfo, mut idx: Option<&CeRef>, tree: Option<&CeRef>) {
    // i-t-a entries do not actually exist in the index (if we're
    // looking at its content)
    if o.index_only && revs.diffopt.ita_invisible_in_index && idx.is_some_and(|idx| idx.intent_to_add()) {
        idx = None;
        if tree.is_none() {
            return; // nothing to diff..
        }
    }

    // if the entry is not checked out, don't examine work tree
    let cached = o.index_only || idx.is_some_and(|idx| idx.has(CE_VALID) || idx.skip_worktree());

    let match_missing = revs.match_missing;

    match (idx, tree) {
        (Some(idx), _) if cached && idx.stage() != 0 => {
            if let Some(pair) = diff_unmerge(&mut revs.diffopt, idx.name())
                && let Some(tree) = tree
            {
                pair.one.fill(&tree.oid(), true, tree.mode());
            }
        }
        // Something added to the tree?
        (Some(idx), None) => show_new_file(revs, idx, cached, match_missing),
        // Something removed from the tree?
        (None, Some(tree)) if tree.is_sparse_dir() => {
            diff_tree_oid(Some(&tree.oid()), None, tree.name(), &mut revs.diffopt);
        }
        (None, Some(tree)) => {
            add_remove(&mut revs.diffopt, b'-', tree.mode(), &tree.oid(), true, tree, 0);
        }
        // Show difference between old and new
        (Some(idx), Some(tree)) => show_modified(revs, tree, idx, cached, match_missing),
        (None, None) => {}
    }
}

/// The unpack_trees() interface is designed for merging, so
/// the different source entries are designed primarily for
/// the source trees, with the old index being really mainly
/// used for being replaced by the result.
///
/// For diffing, the index is more important, and we only have a
/// single tree.
///
/// This wrapper makes it all more readable, and takes care of all
/// the fairly complex unpack_trees() semantic requirements, including
/// the path matching, the type conflict cases etc.
fn oneway_diff(src: &[Option<CeRef>], o: &UnpackTreesOptions<'_>, revs: &mut RevInfo) -> i32 {
    let idx = src[0].as_ref();
    // Unpack-trees generates a DF/conflict entry if
    // there was a directory in the index and a tree
    // in the tree. From a diff standpoint, that's a
    // delete of the tree and a create of the file.
    let tree = src[1].as_ref().filter(|tree| !o.is_df_conflict(Some(tree)));

    // We should only see a NULL idx when the entry was present in the tree
    // but deleted in the idx. In which case it should be impossible
    // that a NULL tree was passed in (there would have been no entry at
    // all) or that we got a df conflict above (you need a directory and a
    // file to get such a conflict, which implies both sides are present).
    let Some(entry) = idx.or(tree) else { BUG!("oneway_diff with neither idx nor tree") };

    if is_outside_prefix(&revs.diffopt, entry.name()) {
        return 0;
    }

    if ce_path_match(&revs.diffopt.repo.index(), entry, &revs.prune_data, None) != 0 {
        do_oneway_diff(o, revs, idx, tree);
        if diff_can_quit_early(&revs.diffopt) {
            o.exiting_early.set(true);
            return -1;
        }
    }

    0
}

fn diff_cache(revs: &mut RevInfo, tree_oid: &ObjectId, tree_name: Option<&[u8]>, cached: bool) -> i32 {
    let Some(tree) = parse_tree_indirect(the_repository(), tree_oid) else {
        return match tree_name {
            Some(name) => error!(raw "bad tree object {}", b(name)),
            None => error!(raw "bad tree object {tree_oid}"),
        };
    };
    if revs.diffopt.max_depth_valid {
        die!("max-depth is not supported for index diffs");
    }
    revs.diffopt.pathspec.recursive = true;
    let pathspec = revs.diffopt.pathspec.clone();

    let istate = revs.diffopt.repo.index();
    let find_copies_harder = revs.diffopt.flags.find_copies_harder;
    let revs = RefCell::new(revs);

    let mut opts = UnpackTreesOptions::new(istate);
    opts.head_idx = 1;
    opts.index_only = cached;
    opts.diff_index_cached = cached && !find_copies_harder;
    opts.merge = true;
    opts.pathspec = Some(&pathspec);
    opts.func = Some(Box::new(|src, o| oneway_diff(src, o, &mut revs.borrow_mut())));

    let buffer = tree.buffer().unwrap_or_default();
    unpack_trees(&[TreeDesc::new(tree.object.oid.algo(), &buffer)], &opts)
}

/// `diff_get_merge_base()`: the only merge base of the pending commits, or of the
/// pending commit and HEAD.
pub fn diff_get_merge_base(revs: &RevInfo) -> ObjectId {
    let repo = the_repository();
    if revs.pending.iter().any(|entry| entry.item.flags() != 0) {
        die!("--merge-base does not work with ranges");
    }

    // This check must go after the loop above because A...B
    // ranges produce three pending commits, resulting in a
    // misleading error message.
    if revs.pending.is_empty() || revs.pending.len() > 2 {
        BUG!("unexpected revs->pending.nr: {}", revs.pending.len());
    }

    let mut oids: Vec<ObjectId> = revs.pending.iter().map(|entry| entry.item.oid).collect();
    if oids.len() == 1 {
        oids.push(repo_get_oid(repo, b"HEAD").unwrap_or_else(|| die!("unable to get HEAD")));
    }
    let children: Vec<_> = oids.iter().map(|oid| lookup_commit_reference(repo, oid)).collect();

    // Without a commit, there is no merge base. C does not check this.
    let merge_bases = match children[..] {
        [Some(one), Some(two)] => repo_get_merge_bases(repo, one, two),
        _ => Some(Vec::new()),
    };
    match merge_bases.as_deref() {
        None => crate::stdio::exit(128),
        Some([]) => die!("no merge base found"),
        Some([base]) => base.object.oid,
        Some(_) => die!("multiple merge bases found"),
    }
}

/// `run_diff_index()`: compares the only pending object with the index and, unless
/// it is `DIFF_INDEX_CACHED`, the work tree.
pub fn run_diff_index(revs: &mut RevInfo, option: u32) {
    let cached = option & DIFF_INDEX_CACHED != 0;
    let istate = revs.diffopt.repo.index();

    if revs.pending.len() != 1 {
        BUG!("run_diff_index must be passed exactly one tree");
    }

    performance_enter();

    istate.refresh_fsmonitor();

    let (oid, name) = if option & DIFF_INDEX_MERGE_BASE != 0 {
        let oid = diff_get_merge_base(revs);
        (oid, Some(oid.to_string().into_bytes()))
    } else {
        (revs.pending[0].item.oid, revs.pending[0].name.clone())
    };

    if diff_cache(revs, &oid, name.as_deref(), cached) != 0 {
        crate::stdio::exit(128);
    }

    diff_set_mnemonic_prefix(&mut revs.diffopt, b"c/", if cached { b"i/" } else { b"w/" });
    diffcore_fix_diff_index(&mut revs.diffopt.queue);
    diffcore_std(&mut revs.diffopt);
    diff_flush(&mut revs.diffopt);
    performance_leave_fl(file!(), line!(), getnanotime(), Some(format_args!("diff-index")));
}

/// `do_diff_cache()`: queues the differences between a tree and the index.
pub fn do_diff_cache(tree_oid: &ObjectId, opt: &mut DiffOptions) {
    let mut revs = RevInfo::new(opt.repo, None);
    revs.prune_data = opt.pathspec.clone();
    std::mem::swap(&mut revs.diffopt, opt);
    if diff_cache(&mut revs, tree_oid, None, true) != 0 {
        crate::stdio::exit(128);
    }
    std::mem::swap(&mut revs.diffopt, opt);
}

/// `index_differs_from()`: whether the index differs from the tree of `def`.
pub fn index_differs_from(
    r: &'static Repository,
    def: &[u8],
    flags: Option<&DiffFlags>,
    ita_invisible_in_index: bool,
) -> bool {
    let mut rev = RevInfo::new(r, None);
    let opt = SetupRevisionOpt { def: Some(def.to_vec()), ..SetupRevisionOpt::default() };
    setup_revisions(Vec::new(), &mut rev, Some(&opt));
    rev.diffopt.flags.quick = true;
    rev.diffopt.flags.exit_with_status = true;
    if let Some(flags) = flags {
        rev.diffopt.flags.or(flags);
        // Now that flags are merged, honor override_submodule_config
        // and ignore_submodules from passed flags.
        if flags.override_submodule_config {
            rev.diffopt.flags.ignore_submodules = flags.ignore_submodules;
        }
    }
    rev.diffopt.ita_invisible_in_index = ita_invisible_in_index;
    run_diff_index(&mut rev, DIFF_INDEX_CACHED);
    rev.diffopt.flags.has_changes
}

/// `diff_result_code()`: the exit code, after dropping the objects of remerged
/// commits.
pub fn rev_result_code(revs: &mut RevInfo) -> i32 {
    if let Some(objdir) = revs.remerge_objdir.take() {
        objdir.destroy();
    }
    diff_result_code(&revs.diffopt)
}

/// `show_interdiff()`
pub fn show_interdiff(oid1: Option<&ObjectId>, oid2: Option<&ObjectId>, indent: usize, diffopt: &DiffOptions) {
    let mut opts = diffopt.copy();
    opts.output_format = DIFF_FORMAT_PATCH;
    let prefix = vec![b' '; indent];
    opts.output_prefix = Some(Rc::new(move |_| prefix.clone()));
    diff_setup_done(&mut opts);

    diff_tree_oid(oid1, oid2, b"", &mut opts);
    diffcore_std(&mut opts);
    diff_flush(&mut opts);
}
