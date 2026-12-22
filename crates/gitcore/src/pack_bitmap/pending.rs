//! Stand-ins for what reachability bitmaps use of revision.c, list-objects.c
//! and list-objects-filter-options.c, which are not ported yet. Walks die. To be
//! replaced by the real ones and removed.

use crate::alloc::{CommitRef, ObjectRef};
use crate::object::{ObjectArray, ObjectType, add_object_array};
use crate::repository::{Repository, the_repository};

pub const SEEN: u32 = 1 << 0;
pub const UNINTERESTING: u32 = 1 << 1;
const SHOWN: u32 = 1 << 3;
pub const BOUNDARY: u32 = 1 << 5;
const ADDED: u32 = 1 << 7;
const TOPO_WALK_EXPLORED: u32 = 1 << 23;
const TOPO_WALK_INDEGREE: u32 = 1 << 24;

/// `struct list_objects_filter_options`
#[derive(Clone, Debug, Default)]
pub enum ListObjectsFilterOptions {
    #[default]
    Disabled,
    BlobNone,
    BlobLimit(u64),
    TreeDepth(u64),
    SparseOid,
    ObjectType(ObjectType),
    Combine(Vec<ListObjectsFilterOptions>),
}

type IncludeCheck<T> = Option<Box<dyn FnMut(T) -> bool>>;

/// The part of `struct rev_info` that concerns bitmaps.
pub struct RevInfo {
    pub repo: &'static Repository,
    pub pending: ObjectArray,
    /// Whether a pathspec limits the commits.
    pub prune: bool,
    pub filter: ListObjectsFilterOptions,
    pub unpacked: bool,
    pub ignore_missing_links: bool,
    pub boundary: bool,
    pub tag_objects: bool,
    pub tree_objects: bool,
    pub blob_objects: bool,
    pub include_check: IncludeCheck<CommitRef>,
    pub include_check_obj: IncludeCheck<ObjectRef>,
}

impl RevInfo {
    /// `repo_init_revisions()`
    pub fn new(repo: &'static Repository) -> RevInfo {
        RevInfo {
            repo,
            pending: Vec::new(),
            prune: false,
            filter: ListObjectsFilterOptions::Disabled,
            unpacked: false,
            ignore_missing_links: false,
            boundary: false,
            tag_objects: false,
            tree_objects: false,
            blob_objects: false,
            include_check: None,
            include_check_obj: None,
        }
    }

    pub fn add_pending_object(&mut self, obj: ObjectRef, name: &[u8]) {
        add_object_array(obj, Some(name), &mut self.pending);
    }

    /// `prepare_revision_walk()`
    pub fn prepare_walk(&mut self) -> i32 {
        die!("not ported: walking revisions (revision.c)")
    }

    /// `traverse_commit_list()`
    pub fn traverse_commit_list(
        &mut self,
        _show_commit: &mut dyn FnMut(CommitRef),
        _show_object: &mut dyn FnMut(ObjectRef, &[u8]),
    ) {
        die!("not ported: listing objects (list-objects.c)")
    }
}

/// `reset_revision_walk()`
pub fn reset_revision_walk() {
    the_repository().parsed_objects.clear_flags(SEEN | ADDED | SHOWN | TOPO_WALK_EXPLORED | TOPO_WALK_INDEGREE);
}
