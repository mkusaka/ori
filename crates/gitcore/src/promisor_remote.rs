//! Fetching missing objects of partial clones. To be ported from
//! promisor-remote.c.

use crate::hash::ObjectId;
use crate::repository::Repository;

/// `repo_has_promisor_remote()`. Reads the configuration, so that a partial clone
/// is never mistaken for a complete repository.
pub fn repo_has_promisor_remote(r: &'static Repository) -> bool {
    if r.repository_format_partial_clone.get().is_some() {
        return true;
    }
    let mut found = false;
    r.config().iterate(&mut |key, _, _| {
        found |= key.starts_with(b"remote.") && (key.ends_with(b".promisor") || key.ends_with(b".partialclonefilter"));
        0
    });
    found
}

/// `promisor_remote_get_direct()`
pub fn promisor_remote_get_direct(_r: &'static Repository, oids: &[ObjectId]) {
    die!("not ported: fetching {} missing objects from a promisor remote", oids.len())
}
