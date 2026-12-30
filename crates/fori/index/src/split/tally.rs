//! Split writer decisions at the current base and logical rows.
use super::merge;
use std::cmp::Ordering;
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_verify)]
pub(super) enum Step {
    Add,
    Delete,
    Match,
}

// A recreated name must be added separately, never matched to its deleted slot.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires !removed ==> order.requires(()),
    ensures removed ==> ret == Step::Delete,
        !removed ==> exists|cmp: Ordering| #[trigger] order.ensures((), cmp) && ({
            &&& ret == Step::Add <==> cmp == Ordering::Less || cmp == Ordering::Equal && stage < base
            &&& ret == Step::Delete <==> cmp == Ordering::Greater || cmp == Ordering::Equal && stage > base
            &&& ret == Step::Match <==> cmp == Ordering::Equal && stage == base
        }),
))]
#[inline]
pub(super) fn step(removed: bool, order: impl FnOnce() -> Ordering, stage: u8, base: u8) -> Step {
    if removed {
        return Step::Delete;
    }
    match merge::addition_first(order(), stage, base) {
        Some(true) => Step::Add,
        Some(false) => Step::Delete,
        None => Step::Match,
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret is Some <==> count < u32::MAX && (!addition || added < u32::MAX),
        ret is Some ==> (ret->Some_0).0 == count + 1 &&
            (ret->Some_0).1 == added + if addition { 1int } else { 0int },
))]
#[inline]
pub(super) fn increment(count: u32, added: u32, addition: bool) -> Option<(u32, u32)> {
    let count = count.checked_add(1)?;
    let added = if addition { added.checked_add(1)? } else { added };
    Some((count, added))
}
