//! The commit-graph file. Not ported yet: repositories are read as if they had
//! none, which upstream treats as equivalent apart from speed.

use crate::alloc::CommitRef;
use crate::hash::ObjectId;
use crate::repository::Repository;

/// `lookup_commit_in_graph()`
pub fn lookup_commit_in_graph(_r: &'static Repository, _oid: &ObjectId) -> Option<CommitRef> {
    None
}

/// `commit_graph_close()`
pub fn close_commit_graph(_odb: &crate::odb::Odb) {}
