//! Ported from checkout.c.

use crate::hash::ObjectId;
use crate::object_name::repo_get_oid;
use crate::refspec::RefspecItem;
use crate::remote::repo_for_each_remote;
use crate::repository::Repository;

/// What [`unique_tracking_name`] found.
#[derive(Default)]
pub struct TrackingName {
    /// The unique remote-tracking branch and its value.
    pub unique: Option<(Vec<u8>, ObjectId)>,
    /// The names of the remotes that have a match.
    pub remote_names: Vec<Vec<u8>>,
}

/// Checks if the branch name uniquely matches a branch name on a remote tracking
/// branch, or matches one of the remote that `checkout.defaultRemote` names.
pub fn unique_tracking_name(repo: &'static Repository, name: &[u8]) -> TrackingName {
    let default_remote = repo.config_get_string("checkout.defaultremote");
    let src_ref = [b"refs/heads/", name].concat();
    let mut found = TrackingName::default();
    let (mut first, mut default) = (None, None);
    repo_for_each_remote(repo, &mut |remote| {
        let mut query = RefspecItem { src: Some(src_ref.clone()), ..RefspecItem::default() };
        if remote.find_tracking(&mut query)
            && let Some(dst) = query.dst
            && let Some(oid) = repo_get_oid(repo, &dst)
        {
            if default_remote.as_deref() == Some(remote.name) {
                default = Some((dst.clone(), oid));
            }
            found.remote_names.push(remote.name.to_vec());
            first.get_or_insert((dst, oid));
        }
        0
    });
    found.unique = if found.remote_names.len() == 1 { first } else { default };
    found
}
