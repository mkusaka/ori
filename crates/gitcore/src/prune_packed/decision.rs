//! Decisions for loose object files (not temporary files or directories).
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_verify)]
pub(crate) enum Action {
    Keep,
    Show,
    Delete,
}

#[cfg_attr(verus_only, verus_spec(r =>
    ensures (r is Delete) <==> (packed && !dry_run),
        (r is Show) <==> (packed && dry_run),
))]
pub(crate) fn duplicate(packed: bool, dry_run: bool) -> Action {
    if !packed {
        Action::Keep
    } else if dry_run {
        Action::Show
    } else {
        Action::Delete
    }
}

#[cfg_attr(verus_only, verus_spec(r =>
    ensures (r is Delete) <==> (!reachable && mtime <= expire && !dry_run),
        (r is Show) <==> (!reachable && mtime <= expire && dry_run),
))]
pub(crate) fn prune(reachable: bool, mtime: u64, expire: u64, dry_run: bool) -> Action {
    if reachable || mtime > expire {
        Action::Keep
    } else if dry_run {
        Action::Show
    } else {
        Action::Delete
    }
}
