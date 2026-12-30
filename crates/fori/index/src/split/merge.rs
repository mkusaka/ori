//! Merge a named addition with the next surviving base row.
use std::cmp::Ordering;
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures
        ret == Some(true) <==> order == Ordering::Less || order == Ordering::Equal && added < base,
        ret == Some(false) <==> order == Ordering::Greater || order == Ordering::Equal && added > base,
        ret is None <==> order == Ordering::Equal && added == base,
))]
#[inline]
pub(super) fn addition_first(order: Ordering, added: u8, base: u8) -> Option<bool> {
    match order {
        Ordering::Less => Some(true),
        Ordering::Greater => Some(false),
        Ordering::Equal if added == base => None,
        Ordering::Equal => Some(added < base),
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures
        ret is Some <==> !empty && count < u32::MAX,
        ret is Some ==> (ret->Some_0).1 == count + 1 &&
            (ret->Some_0).0 == (if version == 2 && (intent || skip) { 3u32 } else { version }),
))]
#[inline]
pub(super) fn header(version: u32, count: u32, empty: bool, intent: bool, skip: bool) -> Option<(u32, u32)> {
    if empty {
        return None;
    }
    let next = if version == 2 && (intent || skip) { 3 } else { version };
    Some((next, count.checked_add(1)?))
}
