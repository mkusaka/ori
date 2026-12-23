//! Finding commits that make the same change. Ported from patch-ids.c.

use crate::alloc::CommitRef;
use crate::diff::{DiffOptions, diff_flush_patch_id, diff_setup_done, diffcore_std};
use crate::hash::ObjectId;
use crate::hashmap::HashMap;
use crate::khash::oidhash;
use crate::repository::Repository;
use crate::tree_diff::{diff_root_tree_oid, diff_tree_oid};

/// Must be 0 or 1 parents.
fn patch_id_defined(commit: CommitRef) -> bool {
    commit.parents().is_none_or(|p| p.next.get().is_none())
}

/// `commit_patch_id()`: `None` if it is not defined or cannot be computed.
pub fn commit_patch_id(commit: CommitRef, options: &mut DiffOptions, diff_header_only: bool) -> Option<ObjectId> {
    if !patch_id_defined(commit) {
        return None;
    }
    match commit.parents() {
        Some(parent) => diff_tree_oid(Some(&parent.item.get().object.oid), Some(&commit.object.oid), b"", options),
        None => diff_root_tree_oid(&commit.object.oid, b"", options),
    }
    diffcore_std(options);
    diff_flush_patch_id(options, diff_header_only)
}

struct PatchId {
    commit: CommitRef,
    /// Computed when another commit has the same header-only patch ID.
    patch_id: Option<ObjectId>,
}

impl PatchId {
    /// `None` after reporting an error.
    fn full(&mut self, opt: &mut DiffOptions) -> Option<ObjectId> {
        if self.patch_id.is_none() {
            self.patch_id = commit_patch_id(self.commit, opt, false);
            if self.patch_id.is_none() {
                error!("Could not get patch ID for {}", self.commit.object.oid);
            }
        }
        self.patch_id
    }
}

/// `struct patch_ids`: a set of commits.
pub struct PatchIds {
    /// Hashed by the patch ID of only the headers.
    patches: HashMap<PatchId>,
    pub diffopts: DiffOptions,
}

impl PatchIds {
    /// `init_patch_ids()`
    pub fn new(r: &'static Repository) -> PatchIds {
        let mut diffopts = DiffOptions::new(r);
        diffopts.detect_rename = 0;
        diffopts.flags.recursive = true;
        diff_setup_done(&mut diffopts);
        PatchIds { patches: HashMap::new(256), diffopts }
    }

    /// `add_commit_patch_id()`: returns whether the commit was added.
    pub fn add(&mut self, commit: CommitRef) -> bool {
        let Some(header_only) = commit_patch_id(commit, &mut self.diffopts, true) else { return false };
        self.patches.add(oidhash(&header_only), PatchId { commit, patch_id: None });
        true
    }

    /// `patch_id_iter_first()` and `patch_id_iter_next()`: the commits in the set
    /// whose patch ID matches that of `commit`.
    ///
    /// When a patch ID cannot be computed, the commits count as different, to err
    /// on the side of safety.
    pub fn matches(&mut self, commit: CommitRef) -> Vec<CommitRef> {
        self.find(commit, false)
    }

    /// `has_commit_patch_id()`
    pub fn has(&mut self, commit: CommitRef) -> bool {
        !self.find(commit, true).is_empty()
    }

    /// The commits in the set whose header-only patch ID is that of `commit`;
    /// the comparison function that always matches in C.
    pub fn header_matches(&mut self, commit: CommitRef) -> Vec<CommitRef> {
        commit_patch_id(commit, &mut self.diffopts, true)
            .map_or_else(Vec::new, |header_only| self.patches.with_hash(oidhash(&header_only)))
            .into_iter()
            .map(|id| self.patches.get(id).commit)
            .collect()
    }

    fn find(&mut self, commit: CommitRef, first_only: bool) -> Vec<CommitRef> {
        let mut found = Vec::new();
        let Some(header_only) = commit_patch_id(commit, &mut self.diffopts, true) else { return found };
        let mut key = PatchId { commit, patch_id: None };
        for candidate in self.patches.with_hash(oidhash(&header_only)) {
            let candidate = self.patches.get_mut(candidate);
            let Some(id) = candidate.full(&mut self.diffopts) else { continue };
            if key.full(&mut self.diffopts) == Some(id) {
                found.push(candidate.commit);
                if first_only {
                    break;
                }
            }
        }
        found
    }
}
