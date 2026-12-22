//! Local stand-ins for functions of modules that are being ported elsewhere.
//! Each one dies when it would have to do its work. To be replaced by the real
//! ones and removed.

use crate::hash::ObjectId;
use crate::repository::Repository;
use crate::usage::b;

/// object-name.c
pub fn repo_get_oid_treeish(_r: &'static Repository, name: &[u8]) -> Option<ObjectId> {
    die!("not ported: resolving the tree-ish '{}'", b(name))
}
