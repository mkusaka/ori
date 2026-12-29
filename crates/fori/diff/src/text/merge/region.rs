//! Half-open line coordinates for connected changes and their postimages.
use std::ops::Range;
#[cfg(verus_only)]
use vstd::prelude::*;

/// An insertion at the current boundary belongs to this component too.
#[cfg_attr(verus_only, verus_spec(ret =>
    ensures
        ret == (edit.start <= *old(end)),
        *final(end) == if ret && edit.end > *old(end) { edit.end } else { *old(end) },
))]
#[inline]
pub(super) fn extend(end: &mut usize, edit: &Range<usize>) -> bool {
    if edit.start > *end {
        return false;
    }
    *end = (*end).max(edit.end);
    true
}

/// Advance over unchanged context, then use the last edit's two end coordinates
/// as the anchor for the unchanged tail. With no edit the entire span is context.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires
        prev <= base.start <= base.end,
        cursor + (base.start - prev) <= usize::MAX,
        last is None ==> cursor + (base.end - prev) <= usize::MAX,
        last is Some ==> {
            let (old_end, new_end) = last->Some_0;
            &&& base.start <= old_end <= base.end
            &&& cursor + (base.start - prev) <= new_end
            &&& new_end + (base.end - old_end) <= usize::MAX
        },
    ensures
        cursor <= ret.start <= ret.end,
        ret.start - cursor == base.start - prev,
        last is None ==> ret.end - ret.start == base.end - base.start,
        last is Some ==> ret.end - (last->Some_0).1 == base.end - (last->Some_0).0,
))]
#[inline]
pub(super) fn project(prev: usize, cursor: usize, base: &Range<usize>, last: Option<(usize, usize)>) -> Range<usize> {
    let start = cursor + (base.start - prev);
    let end = match last {
        Some((old_end, new_end)) => new_end + (base.end - old_end),
        None => start + (base.end - base.start),
    };
    start..end
}

/// Refinement diffs are relative to the enclosing conflict, not the whole file.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires part.start <= part.end <= block.end - block.start,
    ensures
        block.start <= ret.start <= ret.end <= block.end,
        ret.start - block.start == part.start,
        ret.end - ret.start == part.end - part.start,
))]
#[inline]
pub(super) fn absolute(block: &Range<usize>, part: &Range<usize>) -> Range<usize> {
    block.start + part.start..block.start + part.end
}
