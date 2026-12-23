//! Listing the objects of a range of commits. Ported from list-objects.c.

use crate::alloc::{BlobRef, CommitRef, ObjectRef, TagRef, TreeRef};
use crate::blob::lookup_blob;
use crate::commit::list_iter;
use crate::list_objects_filter::{Filter, LOFR_DO_SHOW, LOFR_MARK_SEEN, LOFR_SKIP_TREE, Situation, filter_object};
use crate::object::{s_isdir, s_isgitlink};
use crate::odb::{ODB_HAS_OBJECT_FETCH_PROMISOR, ODB_HAS_OBJECT_RECHECK_PACKED};
use crate::oidset::OidSet;
use crate::packfile::{has_object_pack, is_promisor_object};
use crate::repository::the_repository;
use crate::revision::{
    NOT_USER_GIVEN, RevInfo, SEEN, SHOWN, UNINTERESTING, mark_tree_uninteresting, mark_trees_uninteresting_sparse,
};
use crate::tree::lookup_tree;
use crate::tree_walk::{Interesting, TreeDesc, tree_entry_interesting};
use crate::usage::b;

/// What is told about the objects: `show_commit_fn` and `show_object_fn` with
/// their `show_data`.
pub trait ShowObjects {
    fn show_commit(&mut self, revs: &mut RevInfo, commit: CommitRef);
    fn show_object(&mut self, revs: &mut RevInfo, obj: ObjectRef, name: &[u8]);
}

/// Collects the commits of a walk that lists no other objects.
impl ShowObjects for Vec<CommitRef> {
    fn show_commit(&mut self, _: &mut RevInfo, commit: CommitRef) {
        self.push(commit);
    }

    fn show_object(&mut self, _: &mut RevInfo, obj: ObjectRef, _: &[u8]) {
        BUG!("unexpected object {}", obj.oid);
    }
}

struct TraversalContext<'a> {
    revs: &'a mut RevInfo,
    show: &'a mut dyn ShowObjects,
    filter: Option<Filter>,
    depth: i32,
}

impl TraversalContext<'_> {
    fn show_object(&mut self, obj: ObjectRef, name: &[u8]) {
        if !self.revs.unpacked || !has_object_pack(self.revs.repo, &obj.oid) {
            self.show.show_object(self.revs, obj, name);
        }
    }

    /// Asks the filter, and does as it says.
    fn filter_object(&mut self, situation: Situation, obj: ObjectRef, path: &[u8], filename: usize) -> u8 {
        let r = filter_object(self.revs.repo, situation, obj, path, filename, self.filter.as_mut());
        if r & LOFR_MARK_SEEN != 0 {
            obj.set_flags(SEEN);
        }
        if r & LOFR_DO_SHOW != 0 {
            self.show_object(obj, path);
        }
        r
    }

    fn process_blob(&mut self, blob: BlobRef, path: &mut Vec<u8>, name: &[u8]) {
        let obj = blob.obj();
        if !self.revs.blob_objects || obj.has(UNINTERESTING | SEEN) {
            return;
        }

        // Pre-filter known-missing objects when explicitly requested.
        // Otherwise, a missing object error message may be reported
        // later (depending on other filtering criteria).
        //
        // Note that this "--exclude-promisor-objects" pre-filtering
        // may cause the actual filter to report an incomplete list
        // of missing objects.
        let flags = ODB_HAS_OBJECT_RECHECK_PACKED | ODB_HAS_OBJECT_FETCH_PROMISOR;
        if self.revs.exclude_promisor_objects
            && !the_repository().objects().has_object(&obj.oid, flags)
            && is_promisor_object(self.revs.repo, &obj.oid)
        {
            return;
        }

        let pathlen = path.len();
        path.extend_from_slice(name);
        self.filter_object(Situation::Blob, obj, path, pathlen);
        path.truncate(pathlen);
    }

    fn process_tree_contents(&mut self, tree: TreeRef, base: &mut Vec<u8>) {
        let r = self.revs.repo;
        let mut match_ =
            if self.revs.diffopt.pathspec.items.is_empty() { Interesting::AllEntries } else { Interesting::EntryNot };
        let buffer = tree.buffer().unwrap_or_default();
        let mut desc = TreeDesc::new(tree.object.oid.algo(), &buffer);
        while let Some(entry) = desc.next_entry() {
            if match_ != Interesting::AllEntries {
                match_ = tree_entry_interesting(r, &entry, base, &self.revs.diffopt.pathspec);
                match match_ {
                    Interesting::AllEntriesNot => break,
                    Interesting::EntryNot => continue,
                    _ => {}
                }
            }
            if s_isdir(entry.mode) {
                let t = lookup_tree(r, &entry.oid).unwrap_or_else(|| {
                    die!("entry '{}' in tree {} has tree mode, but is not a tree", b(entry.path), tree.object.oid)
                });
                t.object.set_flags(NOT_USER_GIVEN);
                self.depth += 1;
                self.process_tree(t, base, entry.path);
                self.depth -= 1;
            } else if !s_isgitlink(entry.mode) {
                let blob = lookup_blob(r, &entry.oid).unwrap_or_else(|| {
                    die!("entry '{}' in tree {} has blob mode, but is not a blob", b(entry.path), tree.object.oid)
                });
                blob.object.set_flags(NOT_USER_GIVEN);
                self.process_blob(blob, base, entry.path);
            }
        }
    }

    fn process_tree(&mut self, tree: TreeRef, base: &mut Vec<u8>, name: &[u8]) {
        let obj = tree.obj();
        let baselen = base.len();
        if !self.revs.tree_objects || obj.has(UNINTERESTING | SEEN) {
            return;
        }
        if self.revs.include_check_obj.clone().is_some_and(|include| !include(obj)) {
            return;
        }
        if self.depth > self.revs.repo.settings().max_allowed_tree_depth {
            die!(raw "exceeded maximum allowed tree depth");
        }

        let failed_parse = tree.parse_gently(the_repository(), true) != 0;
        if failed_parse {
            // Pre-filter known-missing tree objects when explicitly
            // requested.  This may cause the actual filter to report
            // an incomplete list of missing objects.
            if self.revs.ignore_missing_links
                || self.revs.exclude_promisor_objects && is_promisor_object(self.revs.repo, &obj.oid)
            {
                return;
            }
            if !self.revs.do_not_die_on_missing_objects {
                die!(raw "bad tree object {}", obj.oid);
            }
        }

        base.extend_from_slice(name);
        let r = self.filter_object(Situation::BeginTree, obj, base, baselen);
        if !base.is_empty() {
            base.push(b'/');
        }
        if r & LOFR_SKIP_TREE != 0 {
            trace_printf!("Skipping contents of tree {}...\n", b(base));
        } else if !failed_parse {
            self.process_tree_contents(tree, base);
        }
        self.filter_object(Situation::EndTree, obj, base, baselen);
        base.truncate(baselen);
        tree.free_buffer();
    }

    fn process_tag(&mut self, tag: TagRef, name: &[u8]) {
        self.filter_object(Situation::Tag, tag.obj(), name, 0);
    }

    fn traverse_non_commits(&mut self, base: &mut Vec<u8>) {
        assert!(base.is_empty());
        // Nothing is added meanwhile.
        for pending in std::mem::take(&mut self.revs.pending) {
            let obj = pending.item;
            let name = pending.name.as_deref().unwrap_or_default();
            let path = pending.path.as_deref().unwrap_or_default();
            if obj.has(UNINTERESTING | SEEN) {
                continue;
            }
            if let Some(tag) = obj.as_tag() {
                self.process_tag(tag, name);
            } else if let Some(tree) = obj.as_tree() {
                self.depth = 0;
                self.process_tree(tree, base, path);
            } else if let Some(blob) = obj.as_blob() {
                self.process_blob(blob, base, path);
            } else {
                die!("unknown pending object {} ({})", obj.oid, b(name));
            }
        }
    }

    fn do_traverse(&mut self) {
        let mut csp = Vec::new(); // callee's scratch pad
        while let Some(commit) = self.revs.get_revision() {
            let obj = commit.obj();
            let r = filter_object(self.revs.repo, Situation::Commit, obj, b"", 0, self.filter.as_mut());

            // an uninteresting boundary commit may not have its tree
            // parsed yet, but we are not going to show them anyway
            if self.revs.tree_objects
                && !(self.revs.do_not_die_on_missing_objects && self.revs.missing_commits.contains(&obj.oid))
            {
                if let Some(tree) = commit.tree(the_repository()) {
                    tree.object.set_flags(NOT_USER_GIVEN);
                    self.revs.add_pending_object(Some(tree.obj()), b"");
                } else if obj.parsed() {
                    die!("unable to load root tree for commit {}", obj.oid);
                }
            }

            if r & LOFR_MARK_SEEN != 0 {
                obj.set_flags(SEEN);
            }
            if r & LOFR_DO_SHOW != 0 {
                self.show.show_commit(self.revs, commit);
            }

            if self.revs.tree_blobs_in_commit_order {
                self.traverse_non_commits(&mut csp);
            }
        }
        self.traverse_non_commits(&mut csp);
    }
}

type ShowEdgeFn<'a> = dyn FnMut(CommitRef) + 'a;

fn show_edge_once(commit: CommitRef, show_edge: &mut ShowEdgeFn<'_>) {
    if !commit.object.has(SHOWN) {
        commit.object.set_flags(SHOWN);
        show_edge(commit);
    }
}

fn mark_edge_parents_uninteresting(commit: CommitRef, revs: &RevInfo, show_edge: &mut ShowEdgeFn<'_>) {
    for parent in list_iter(commit.parents()).filter(|parent| parent.object.has(UNINTERESTING)) {
        mark_tree_uninteresting(revs.repo, parent.tree(the_repository()));
        if revs.edge_hint {
            show_edge_once(parent, show_edge);
        }
    }
}

fn add_edge_parents(commit: CommitRef, revs: &RevInfo, show_edge: &mut ShowEdgeFn<'_>, set: &mut OidSet) {
    for parent in list_iter(commit.parents()) {
        let Some(tree) = parent.tree(the_repository()) else { continue };
        set.insert(tree.object.oid);
        if !parent.object.has(UNINTERESTING) {
            continue;
        }
        tree.object.set_flags(UNINTERESTING);
        if revs.edge_hint {
            show_edge_once(parent, show_edge);
        }
    }
}

pub fn mark_edges_uninteresting(revs: &RevInfo, show_edge: &mut ShowEdgeFn<'_>, sparse: bool) {
    if sparse {
        let mut set = OidSet::default();
        for commit in list_iter(revs.commits.get()) {
            let Some(tree) = commit.tree(the_repository()) else {
                die!("unable to load root tree for commit {}", commit.object.oid);
            };
            if commit.object.has(UNINTERESTING) {
                tree.object.set_flags(UNINTERESTING);
            }
            set.insert(tree.object.oid);
            add_edge_parents(commit, revs, show_edge, &mut set);
        }
        mark_trees_uninteresting_sparse(revs.repo, &set);
    } else {
        for commit in list_iter(revs.commits.get()) {
            if commit.object.has(UNINTERESTING) {
                mark_tree_uninteresting(revs.repo, commit.tree(the_repository()));
                if revs.edge_hint_aggressive {
                    show_edge_once(commit, show_edge);
                }
                continue;
            }
            mark_edge_parents_uninteresting(commit, revs, show_edge);
        }
    }

    if revs.edge_hint_aggressive {
        for commit in revs.cmdline.iter().filter_map(|entry| entry.item?.as_commit()) {
            if commit.object.has(UNINTERESTING) {
                mark_tree_uninteresting(revs.repo, commit.tree(the_repository()));
                show_edge_once(commit, show_edge);
            }
        }
    }
}

/// `traverse_commit_list_filtered()`: `omitted` receives the objects that the
/// filter of the revisions leaves out.
pub fn traverse_commit_list_filtered(revs: &mut RevInfo, show: &mut dyn ShowObjects, omitted: Option<&mut OidSet>) {
    let mut omitted = omitted;
    let filter = Filter::new(&revs.filter, omitted.as_deref_mut().map(std::mem::take));
    let mut ctx = TraversalContext { revs, show, filter, depth: 0 };
    ctx.do_traverse();
    if let (Some(filter), Some(omitted)) = (ctx.filter, omitted) {
        *omitted = filter.finish();
    }
}

pub fn traverse_commit_list(revs: &mut RevInfo, show: &mut dyn ShowObjects) {
    traverse_commit_list_filtered(revs, show, None);
}
