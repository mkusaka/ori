//! Bound the reader to one image and the writer to its checked base.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == (complete && (stable || detached)),
))]
#[inline]
pub(crate) fn readable(complete: bool, stable: bool, detached: bool) -> bool {
    complete && (stable || detached)
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires checked is Ok ==> publish.requires((absent,)),
    ensures checked is Err ==> ret == checked,
        checked is Ok ==> publish.ensures((absent,), ret),
))]
#[inline]
pub(super) fn install<E>(
    checked: Result<(), E>,
    absent: bool,
    publish: impl FnOnce(bool) -> Result<(), E>,
) -> Result<(), E> {
    checked?;
    publish(absent)
}
