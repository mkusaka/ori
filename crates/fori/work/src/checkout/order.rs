//! Decisions at the boundaries between verified observations and file effects.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_spec(ret =>
    requires checked is Ok ==> next.requires(()),
    ensures checked is Err ==> ret == Err(checked->Err_0),
        checked is Ok ==> next.ensures((), ret),
))]
#[inline]
pub(super) fn after<E, T>(checked: Result<(), E>, next: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
    checked?;
    next()
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == ((!local || published) && (opened || (published && deletion))),
))]
#[inline]
pub(super) fn release(local: bool, published: bool, opened: bool, deletion: bool) -> bool {
    (!local || published) && (opened || (published && deletion))
}
