//! Finding the remote-tracking branch for a new branch. Ported from checkout.c,
//! which carries no notice of its own.

use crate::hash::ObjectId;
use crate::object_name::repo_get_oid;
use crate::refspec::RefspecItem;
use crate::remote::repo_for_each_remote;
use crate::repository::Repository;

/// The remote-tracking branches that a branch name can stand for.
#[derive(Default)]
pub struct TrackingName {
    /// The full name of the only one, or that of `checkout.defaultRemote`.
    pub unique: Option<(Vec<u8>, ObjectId)>,
    /// The remotes that have such a branch.
    pub remote_names: Vec<Vec<u8>>,
}

pub fn unique_tracking_name(repo: &'static Repository, name: &[u8]) -> TrackingName {
    let default_remote = repo.config_get_string("checkout.defaultremote");
    let src = [b"refs/heads/", name].concat();
    let mut found = TrackingName::default();
    let mut default = None;
    repo_for_each_remote(repo, &mut |remote| {
        let mut query = RefspecItem { src: Some(src.clone()), ..RefspecItem::default() };
        if !remote.find_tracking(&mut query) {
            return 0;
        }
        let Some(dst) = query.dst else { return 0 };
        let Some(oid) = repo_get_oid(repo, &dst) else { return 0 };
        found.remote_names.push(remote.name.to_vec());
        if default_remote.as_deref() == Some(remote.name) {
            default = Some((dst.clone(), oid));
        }
        found.unique.get_or_insert((dst, oid));
        0
    });
    if found.remote_names.len() != 1 {
        found.unique = default;
    }
    found
}
