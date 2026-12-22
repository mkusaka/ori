//! The commit-graph file. Not ported yet: repositories are read as if they had
//! none, which upstream treats as equivalent apart from speed.

use crate::alloc::{CommitRef, TreeRef};
use crate::commit::{COMMIT_NOT_FROM_GRAPH, GENERATION_NUMBER_INFINITY};
use crate::hash::ObjectId;
use crate::repository::Repository;

/// `lookup_commit_in_graph()`
pub fn lookup_commit_in_graph(_r: &'static Repository, _oid: &ObjectId) -> Option<CommitRef> {
    None
}

/// `commit_graph_close()`
pub fn close_commit_graph(_odb: &crate::odb::Odb) {}

/// `parse_commit_in_graph()`
pub fn parse_commit_in_graph(_r: &'static Repository, _item: CommitRef) -> bool {
    false
}

/// `load_commit_graph_info()`
pub fn load_commit_graph_info(_r: &'static Repository, _item: CommitRef) {}

/// `commit_graph_position()`
pub fn commit_graph_position(_c: CommitRef) -> u32 {
    COMMIT_NOT_FROM_GRAPH
}

/// `commit_graph_generation()`
pub fn commit_graph_generation(_c: CommitRef) -> u64 {
    GENERATION_NUMBER_INFINITY
}

/// `get_commit_tree_in_graph()`
pub fn get_commit_tree_in_graph(_r: &'static Repository, c: CommitRef) -> Option<TreeRef> {
    BUG!("get_commit_tree_in_graph called from non-commit-graph commit {}", c.object.oid)
}
