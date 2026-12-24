//! Merging into the index and the working tree with one call. Ported from
//! merge-ort-wrappers.c.

use crate::alloc::{CommitRef, TreeRef};
use crate::hash::ObjectId;
use crate::lockfile::{LOCK_DIE_ON_ERROR, LockFile};
use crate::merge_ort::{
    MergeOptions, MergeResult, make_virtual_commit, merge_incore_nonrecursive, merge_incore_recursive,
    merge_switch_to_result,
};
use crate::object::ObjectType;
use crate::read_cache::{COMMIT_LOCK, SKIP_IF_UNCHANGED};
use crate::repository::Repository;
use crate::tag::deref_tag;
use crate::usage::b;

/// Sanity check on repo state; index must match head
fn unclean(opt: &MergeOptions, head: Option<TreeRef>) -> bool {
    let mut sb = Vec::new();
    if head.is_some() && opt.repo.index_has_changes(head, Some(&mut sb)) {
        error!("Your local changes to the following files would be overwritten by merge:\n  {}", b(&sb));
        return true;
    }
    false
}

/// Returns 1 for a clean merge, 0 for conflicts and -1 for errors.
pub fn merge_ort_nonrecursive(opt: &mut MergeOptions, head: TreeRef, merge: TreeRef, merge_base: TreeRef) -> i32 {
    if unclean(opt, Some(head)) {
        return -1;
    }
    if merge_base.object.oid == merge.object.oid {
        printf!("{}\n", tr!("Already up to date."));
        return 1;
    }
    let mut result = MergeResult::default();
    merge_incore_nonrecursive(opt, merge_base, head, merge, &mut result);
    merge_switch_to_result(opt, head, &mut result, true, opt.verbosity != 0);
    result.clean
}

/// Returns 1 for a clean merge, 0 for conflicts and -1 for errors.
pub fn merge_ort_recursive(
    opt: &mut MergeOptions,
    side1: CommitRef,
    side2: CommitRef,
    merge_bases: &[CommitRef],
) -> i32 {
    let head = side1.tree(opt.repo);
    if unclean(opt, head) {
        return -1;
    }
    let Some(head) = head else { die!("unable to read tree of commit {}", side1.object.oid) };
    let mut result = MergeResult::default();
    merge_incore_recursive(opt, merge_bases, side1, side2, &mut result);
    merge_switch_to_result(opt, head, &mut result, true, opt.verbosity != 0);
    result.clean
}

fn get_ref(repo: &'static Repository, oid: &ObjectId, name: &[u8]) -> Option<CommitRef> {
    let object = deref_tag(repo, repo.parse_object(oid), Some(name))?;
    if object.type_() == ObjectType::Tree {
        return Some(make_virtual_commit(repo, object.as_tree(), name));
    }
    object.as_commit().filter(|commit| commit.parse(repo) == 0)
}

/// Merges and writes the index; returns 0 for a clean merge, 1 for conflicts and
/// -1 for errors.
pub fn merge_ort_generic(opt: &mut MergeOptions, head: &ObjectId, merge: &ObjectId, merge_bases: &[ObjectId]) -> i32 {
    let repo = opt.repo;
    let head_commit = get_ref(repo, head, &opt.branch1);
    let next_commit = get_ref(repo, merge, &opt.branch2);
    let mut ca = Vec::new();
    for oid in merge_bases {
        let Some(base) = get_ref(repo, oid, oid.to_string().as_bytes()) else {
            return error!("Could not parse object '{}'", oid);
        };
        ca.insert(0, base);
    }
    let (Some(head_commit), Some(next_commit)) = (head_commit, next_commit) else {
        let oid = if head_commit.is_none() { head } else { merge };
        return error!("Could not parse object '{}'", oid);
    };

    let mut lock = LockFile::new();
    repo.hold_locked_index(&mut lock, LOCK_DIE_ON_ERROR);
    let clean = merge_ort_recursive(opt, head_commit, next_commit, &ca);
    if clean < 0 {
        lock.rollback();
        return clean;
    }
    if !repo.index().write_locked(&mut lock, COMMIT_LOCK | SKIP_IF_UNCHANGED) {
        return error!("Unable to write index.");
    }
    i32::from(clean == 0)
}
