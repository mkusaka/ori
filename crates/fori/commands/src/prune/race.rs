//! A planned candidate is not permission to unlink a different generation.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_spec(ret =>
    requires checked is Ok ==> unlink.requires(()),
    ensures checked is Err ==> ret == checked,
        checked is Ok ==> unlink.ensures((), ret),
))]
#[inline]
pub(super) fn after_stamp<E>(checked: Result<(), E>, unlink: impl FnOnce() -> Result<(), E>) -> Result<(), E> {
    checked?;
    unlink()
}

/// A copy moved aside is removed only if it is still the checked one.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires unchanged ==> unlink.requires(()), !unchanged ==> restore.requires(()),
    ensures unchanged ==> unlink.ensures((), ret), !unchanged ==> restore.ensures((), ret),
))]
#[inline]
pub(crate) fn moved<T>(unchanged: bool, unlink: impl FnOnce() -> T, restore: impl FnOnce() -> T) -> T {
    if unchanged { unlink() } else { restore() }
}
