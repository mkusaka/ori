//! Freshening a descriptor is insufficient if its name has been unlinked.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_spec(ret =>
    requires refreshed ==> named.requires(()),
    ensures !refreshed ==> !ret,
        refreshed ==> named.ensures((), ret),
))]
#[inline]
pub(super) fn reused(refreshed: bool, named: impl FnOnce() -> bool) -> bool {
    refreshed && named()
}
