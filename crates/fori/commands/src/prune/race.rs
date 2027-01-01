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
