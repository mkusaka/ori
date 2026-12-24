//! Checking that new commits are complete, by comparing their trees with those
//! of their parents. Ported from tree-verify.c.

use crate::alloc::CommitRef;
use crate::commit::{CommitList, RevSortOrder, list_count, list_iter, list_reverse, sort_in_topological_order};
use crate::hash::ObjectId;
use crate::object::{ObjectType, s_isdir, s_isgitlink};
use crate::odb::{OBJECT_INFO_SKIP_FETCH_OBJECT, ObjectInfo, WANT_CONTENT, WANT_SIZE, WANT_TYPE};
use crate::oidset::{KhOidMap, OidSet};
use crate::packfile::is_promisor_object;
use crate::repository::Repository;
use crate::trace2;
use crate::tree::base_name_compare;
use crate::tree_walk::{NameEntry, TreeDesc};
use std::cell::Cell;
use std::cmp::Ordering;

/// `enum tree_state`; a tree without one is not trusted.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum TreeState {
    Trusted,
    Expanded,
}

struct WorkItem<'a> {
    entry: NameEntry<'a>,
    parent_trees: Vec<ObjectId>,
}

/// The entries of a tree that still need to be verified.
#[derive(Default)]
struct WorkList<'a> {
    items: Vec<WorkItem<'a>>,
    has_subtrees: bool,
}

struct VerifyState {
    repo: &'static Repository,
    trees: KhOidMap<TreeState>,
    trusted_blobs: OidSet,
    trees_loaded: usize,
    blobs_checked: usize,
    exclude_promisor_objects: bool,
}

/// Merge-walk the work list against one base tree entry, recording
/// same-path parent subtrees as recursive comparison bases.
/// Returns the updated work-list cursor.
fn collect_subtree_bases(list: &mut WorkList<'_>, wi: usize, entry: &NameEntry<'_>) -> usize {
    for (i, item) in list.items.iter_mut().enumerate().skip(wi) {
        match base_name_compare(item.entry.path, item.entry.mode, entry.path, entry.mode) {
            Ordering::Greater => return i,
            Ordering::Less => {}
            Ordering::Equal => {
                if s_isdir(item.entry.mode) && s_isdir(entry.mode) {
                    item.parent_trees.push(entry.oid);
                }
                return i + 1;
            }
        }
    }
    list.items.len()
}

impl VerifyState {
    fn add_tree(&mut self, oid: &ObjectId, state: TreeState) {
        let known = self.trees.get_or_insert_with(*oid, || state);
        *known = state.max(*known);
    }

    fn is_promised(&self, oid: &ObjectId) -> bool {
        self.exclude_promisor_objects && is_promisor_object(self.repo, oid)
    }

    /// Report an object that could not be read, telling a missing object
    /// apart from one that exists but cannot be read, e.g. because it is
    /// corrupt.
    fn unreadable_object_error(&self, oid: &ObjectId, ty: &str) -> i32 {
        if !self.repo.objects().has_object(oid, 0) {
            return error!("missing {ty} object {}", oid);
        }
        error!("unable to read {ty} object {}", oid)
    }

    fn verify_blob(&mut self, oid: &ObjectId) -> i32 {
        if self.trusted_blobs.contains(oid) {
            return 0;
        }
        self.blobs_checked += 1;
        let mut oi = ObjectInfo::new(WANT_TYPE);
        if self.repo.objects().read_object_info(oid, Some(&mut oi), OBJECT_INFO_SKIP_FETCH_OBJECT).is_err() {
            return if self.is_promised(oid) { 0 } else { self.unreadable_object_error(oid, "blob") };
        }
        if oi.type_ != ObjectType::Blob {
            return error!("object {} is a {}, not a {}", oid, oi.type_.name(), "blob");
        }
        self.trusted_blobs.insert(*oid);
        0
    }

    /// Reads a tree object. Fails if the object exists
    /// but is not a tree, and gives `None` if the
    /// object could not be read.
    fn read_tree_object(&self, oid: &ObjectId) -> Result<Option<Vec<u8>>, ()> {
        let mut oi = ObjectInfo::new(WANT_TYPE | WANT_SIZE | WANT_CONTENT);
        if self.repo.objects().read_object_info(oid, Some(&mut oi), OBJECT_INFO_SKIP_FETCH_OBJECT).is_err() {
            return Ok(None);
        }
        if oi.type_ != ObjectType::Tree {
            error!("object {} is a {}, not a {}", oid, oi.type_.name(), "tree");
            return Err(());
        }
        Ok(oi.content)
    }

    /// List the entries of a tree that are not yet known to be trusted.
    fn list_untrusted_entries<'a>(&self, tree_oid: &ObjectId, tree_buf: &'a [u8]) -> WorkList<'a> {
        let mut list = WorkList::default();
        let mut desc = TreeDesc::new(tree_oid.algo(), tree_buf);
        while let Some(entry) = desc.next_entry() {
            if s_isgitlink(entry.mode) {
                continue;
            }
            if s_isdir(entry.mode) {
                if self.trees.contains_key(&entry.oid) {
                    continue;
                }
                list.has_subtrees = true;
            } else if self.trusted_blobs.contains(&entry.oid) {
                continue;
            }
            list.items.push(WorkItem { entry, parent_trees: Vec::new() });
        }
        list
    }

    /// Scan one trusted base tree: expand it if that has not happened yet,
    /// and collect its same-path subtrees as bases for untrusted subtrees.
    fn scan_base_tree(&mut self, base_oid: &ObjectId, list: &mut WorkList<'_>) -> i32 {
        let expanded = self.trees.get(base_oid) == Some(&TreeState::Expanded);
        if expanded && !list.has_subtrees {
            return 0;
        }
        let Ok(base_buf) = self.read_tree_object(base_oid) else { return -1 };
        let Some(base_buf) = base_buf else {
            return if self.is_promised(base_oid) { 0 } else { self.unreadable_object_error(base_oid, "tree") };
        };

        self.trees_loaded += 1;
        let mut desc = TreeDesc::new(base_oid.algo(), &base_buf);
        let mut wi = 0;
        while let Some(entry) = desc.next_entry() {
            if s_isgitlink(entry.mode) {
                continue;
            }
            // Same-path subtree as a base for an untrusted one.
            if list.has_subtrees {
                wi = collect_subtree_bases(list, wi, &entry);
            }
            // Expand: the base is trusted, so are its entries.
            if !expanded {
                if s_isdir(entry.mode) {
                    self.add_tree(&entry.oid, TreeState::Trusted);
                } else {
                    self.trusted_blobs.insert(entry.oid);
                }
            }
        }
        if !expanded {
            self.add_tree(base_oid, TreeState::Expanded);
        }
        0
    }

    /// Verify a tree against the trusted base trees, loading as little as
    /// possible:
    ///
    /// First list the entries that are not yet known to be trusted.  When
    /// the parent trees have been expanded before, only the changed entries
    /// remain.
    ///
    /// Then scan the trusted base trees (the same-path trees of the parent
    /// commits).  A base that has not been expanded yet is read so that its
    /// entries can be marked trusted; this often shows that listed entries
    /// are trusted after all.  An already expanded base is still read when
    /// there are untrusted subtrees, because its subtree at the same path is
    /// what lets the untrusted subtree skip its own unchanged entries in
    /// turn.
    ///
    /// Finally check that the remaining blobs exist, and recurse into the
    /// remaining subtrees with the same-path subtrees as their bases.
    fn verify_tree(&mut self, tree_oid: &ObjectId, trusted_bases: &[ObjectId], depth: i32) -> i32 {
        // Enforce core.maxTreeDepth like process_tree() in list_objects.rs,
        // so that the full and incremental checks reject the same trees.
        if depth > self.repo.settings().max_allowed_tree_depth {
            return error!("exceeded maximum allowed tree depth");
        }
        if self.trees.contains_key(tree_oid) {
            return 0;
        }
        let Ok(tree_buf) = self.read_tree_object(tree_oid) else { return -1 };
        let Some(tree_buf) = tree_buf else {
            // A missing tree that is promised can be fetched on demand,
            // so it is not an error, as in the full check.
            return if self.is_promised(tree_oid) { 0 } else { self.unreadable_object_error(tree_oid, "tree") };
        };

        self.trees_loaded += 1;
        let mut list = self.list_untrusted_entries(tree_oid, &tree_buf);

        // Scan the base trees, unless nothing is left to verify.
        if !list.items.is_empty() {
            for base in trusted_bases {
                if self.scan_base_tree(base, &mut list) != 0 {
                    return -1;
                }
            }
        }

        // Check the remaining entries in tree order.  Verifying a subtree
        // can show that later entries are trusted, which then makes them
        // cheap to skip.
        for item in &list.items {
            let ret = if s_isdir(item.entry.mode) {
                self.verify_tree(&item.entry.oid, &item.parent_trees, depth + 1)
            } else {
                self.verify_blob(&item.entry.oid)
            };
            if ret != 0 {
                return ret;
            }
        }
        self.add_tree(tree_oid, TreeState::Expanded);
        0
    }

    fn verify_commit_tree(&mut self, commit: CommitRef) -> i32 {
        let no_tree = |commit: CommitRef| error!("unable to load root tree for commit {}", commit.object.oid);
        // Parent trees are trusted: boundary parents are already
        // connected, and earlier incoming parents were verified
        // first due to the topological processing order.
        //
        // The revision walk skips missing parents that are promised
        // (see process_parents()), so do the same here.  Such a parent
        // contributes no base, which only means less of the new tree
        // can be skipped.
        let mut parent_trees = Vec::new();
        for parent in list_iter(commit.parents()) {
            if parent.parse_gently(self.repo, true) < 0 {
                if self.is_promised(&parent.object.oid) {
                    continue;
                }
                return error!("unable to parse commit {}", parent.object.oid);
            }
            let Some(tree_oid) = parent.tree_oid(self.repo) else { return no_tree(parent) };
            self.add_tree(&tree_oid, TreeState::Trusted);
            parent_trees.push(tree_oid);
        }
        match commit.tree_oid(self.repo) {
            Some(tree_oid) => self.verify_tree(&tree_oid, &parent_trees, 0),
            None => no_tree(commit),
        }
    }
}

/// Verify trees of commits incrementally against their parents.
/// Returns 0 on success, or reports an error and returns -1.
pub fn verify_commits_incremental(
    repo: &'static Repository,
    commits: &Cell<CommitList>,
    exclude_promisor_objects: bool,
) -> i32 {
    let mut vs = VerifyState {
        repo,
        trees: KhOidMap::default(),
        trusted_blobs: OidSet::default(),
        trees_loaded: 0,
        blobs_checked: 0,
        exclude_promisor_objects,
    };

    // Ancestors must be verified before descendants so that parent
    // trees can be trusted without re-verification.  Sort explicitly
    // rather than relying on the caller's ordering.
    //
    // sort_in_topological_order() silently drops cycle members,
    // so explicitly check if the size has changed.
    let nr_before = list_count(commits.get());
    sort_in_topological_order(repo, commits, RevSortOrder::InGraphOrder);
    let ret = if list_count(commits.get()) < nr_before {
        error!("cycle detected in incoming commit graph")
    } else {
        commits.set(list_reverse(commits.get()));
        list_iter(commits.get()).map(|commit| vs.verify_commit_tree(commit)).find(|&ret| ret != 0).unwrap_or(0)
    };
    trace2::data_intmax("connectivity", Some(repo), "trees_loaded", vs.trees_loaded as i64);
    trace2::data_intmax("connectivity", Some(repo), "blobs_checked", vs.blobs_checked as i64);
    ret
}
