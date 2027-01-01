//! Admission to visible reference changes; filesystem effects are supplied by callers.
use std::ops::Range;
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_spec(ret =>
    requires ready is Ok ==> next.requires(()),
    ensures ready is Err ==> ret == ready,
        ready is Ok ==> next.ensures((), ret),
))]
#[inline]
pub(crate) fn after<E>(ready: Result<(), E>, next: impl FnOnce() -> Result<(), E>) -> Result<(), E> {
    ready?;
    next()
}

#[cfg_attr(verus_only, verus_verify)]
pub(crate) enum SegmentError {
    Missing,
    MovedBase,
    Bounds,
}

// The caller found the matching names in the latest list, not the old snapshot.
#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret is Ok <==> start is Some && (!base || start == Some(0))
        && start->Some_0 + count <= latest,
    ret is Ok ==> ret->Ok_0.start == start->Some_0 && ret->Ok_0.end == start->Some_0 + count,
))]
pub(crate) fn segment(
    start: Option<usize>,
    count: usize,
    latest: usize,
    base: bool,
) -> Result<Range<usize>, SegmentError> {
    let start = start.ok_or(SegmentError::Missing)?;
    if base && start != 0 {
        return Err(SegmentError::MovedBase);
    }
    let end = start.checked_add(count).ok_or(SegmentError::Bounds)?;
    if end > latest {
        return Err(SegmentError::Bounds);
    }
    Ok(start..end)
}
