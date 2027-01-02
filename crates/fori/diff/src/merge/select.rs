//! Resolve an uncontested three-way tree entry before content or rename processing.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(not(verus_only))]
#[inline]
pub(super) fn trivial<T: Eq + Copy>(stages: [T; 3]) -> Option<T> {
    select(stages, |a, b| a == b)
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires forall|a: T, b: T| #[trigger] equal.requires((a, b)),
        forall|a: T, b: T, r: bool| #[trigger] equal.ensures((a, b), r) ==> (r <==> a == b),
    ensures ({
        let base = stages@[0];
        let ours = stages@[1];
        let theirs = stages@[2];
        &&& (ours == theirs || base == theirs) ==> ret == Some(ours)
        &&& base == ours ==> ret == Some(theirs)
        &&& ret is None <==> ours != theirs && base != theirs && base != ours
        &&& ret is Some ==> ret->Some_0 == ours || ret->Some_0 == theirs
    }),
))]
#[inline]
pub(super) fn select<T: Copy>(stages: [T; 3], equal: impl Fn(T, T) -> bool) -> Option<T> {
    let [base, ours, theirs] = stages;
    if equal(ours, theirs) || equal(base, theirs) {
        Some(ours)
    } else if equal(base, ours) {
        Some(theirs)
    } else {
        None
    }
}
