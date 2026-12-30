//! Ordering keys for index partition searches.
use std::cmp::Ordering;
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == (order == Ordering::Less || order == Ordering::Equal && actual < stage),
))]
#[inline]
pub(crate) fn before(order: Ordering, actual: u8, stage: u8) -> bool {
    // Keep the stage tie-break branchless in the binary search loop.
    matches!(order, Ordering::Less) | (matches!(order, Ordering::Equal) & (actual < stage))
}

// Compare with dir followed by a virtual slash. Use the native slice comparison
// for the common span instead of comparing a chained iterator byte by byte.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires forall|prefix: &[u8]| prefix@ == name@.take(if n < name@.len() { n as int } else { name@.len() as int })
        ==> #[trigger] compare.requires((prefix,)),
    ensures exists|prefix: &[u8], order: Ordering|
        prefix@ == name@.take(if n < name@.len() { n as int } else { name@.len() as int }) &&
        #[trigger] compare.ensures((prefix,), order) &&
        ret == if order != Ordering::Equal { order }
            else if name@.len() <= n || name@[n as int] < 47 { Ordering::Less }
            else if name@[n as int] > 47 || name@.len() > n + 1 { Ordering::Greater }
            else { Ordering::Equal },
))]
#[inline]
pub(super) fn directory(name: &[u8], n: usize, compare: impl FnOnce(&[u8]) -> Ordering) -> Ordering {
    let (head, tail) = name.split_at(n.min(name.len()));
    match compare(head) {
        Ordering::Equal => match tail.first() {
            None => Ordering::Less,
            Some(&byte) if byte < b'/' => Ordering::Less,
            Some(&b'/') if tail.len() == 1 => Ordering::Equal,
            Some(_) => Ordering::Greater,
        },
        order => order,
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires n < name@.len() && name@[n as int] == 47 ==> forall|prefix: &[u8]|
        prefix@ == name@.take(n as int) ==> #[trigger] matches.requires((prefix,)),
    ensures
        n >= name@.len() || name@[n as int] != 47 ==> !ret,
        n < name@.len() && name@[n as int] == 47 ==> exists|prefix: &[u8]|
            prefix@ == name@.take(n as int) && #[trigger] matches.ensures((prefix,), ret),
))]
#[inline]
pub(super) fn below(name: &[u8], n: usize, matches: impl FnOnce(&[u8]) -> bool) -> bool {
    matches!(name.get(n), Some(b'/')) && matches(&name[..n])
}
