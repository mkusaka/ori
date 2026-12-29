//! Select traversal roots, not the older objects reachable from them.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_spec(ret =>
    requires !live && age <= expiry ==> tip.requires(()),
    ensures
        live ==> ret == None,
        !live && age > expiry ==> ret == Some(id),
        !live && age <= expiry ==> tip.ensures((), ret.is_some()),
        ret.is_some() ==> ret == Some(id),
))]
#[inline]
pub(super) fn root<T: Copy, F: FnOnce() -> bool>(id: T, age: u32, expiry: u64, live: bool, tip: F) -> Option<T> {
    (!live && (u64::from(age) > expiry || tip())).then_some(id)
}

#[test]
fn tips_are_consulted_only_for_unmarked_objects_at_or_below_the_cutoff() {
    let unexpected = || panic!("unexpected tip lookup");
    assert_eq!(root(7, 10, 10, true, unexpected), None);
    assert_eq!(root(7, 11, 10, false, unexpected), Some(7));
    assert_eq!(root(7, 10, 10, false, || false), None);
    assert_eq!(root(7, 10, 10, false, || true), Some(7));
}
