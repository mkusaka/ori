//! Extension ranges are relative to the index body, excluding its trailer.
use std::ops::Range;
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_spec(ret =>
    requires (*old(data))@.len() <= body,
    ensures
        ret is Some <==> len <= (*old(data))@.len(),
        ret is None ==> *final(data) == *old(data),
        ret is Some ==> {
            &&& ret->Some_0.start == body - (*old(data))@.len()
            &&& ret->Some_0.end == ret->Some_0.start + len
            &&& ret->Some_0.end <= body
            &&& (*final(data))@ == (*old(data))@.skip(len as int)
        },
))]
#[inline]
pub(super) fn payload(data: &mut &[u8], body: usize, len: usize) -> Option<Range<usize>> {
    let start = body - data.len();
    let (_, rest) = data.split_at_checked(len)?;
    *data = rest;
    Some(start..body - rest.len())
}

#[cfg_attr(verus_only, verus_verify)]
pub(super) enum Failure {
    Invalid,
    SparsePayload,
}

// The monitor bitmap of a split index addresses the merged rows, not the delta.
#[cfg_attr(verus_only, verus_spec(ret =>
    ensures
        ret == Err(Failure::SparsePayload) <==> (!unnamed || link is Some) && sdir is Some && sdir->Some_0@.len() > 0,
        ret == Err(Failure::Invalid) <==> (unnamed && link is None) || (sparse && sdir is None) ||
            ((sdir is None || sdir->Some_0@.len() == 0) && link is Some && link->Some_0@.len() < width),
        ret is Ok <==> (!unnamed || link is Some) && (!sparse || sdir is Some) &&
            (sdir is None || sdir->Some_0@.len() == 0) && (link is None || width <= link->Some_0@.len()),
        ret is Ok ==> ret->Ok_0 == (link is None),
))]
#[inline]
pub(super) fn admit(
    unnamed: bool,
    sparse: bool,
    link: Option<&[u8]>,
    sdir: Option<&[u8]>,
    width: usize,
) -> Result<bool, Failure> {
    if unnamed && link.is_none() || sparse && sdir.is_none() {
        return Err(Failure::Invalid);
    }
    if matches!(sdir, Some(data) if !data.is_empty()) {
        return Err(Failure::SparsePayload);
    }
    match link {
        Some(data) if data.len() < width => Err(Failure::Invalid),
        Some(_) => Ok(false),
        None => Ok(true),
    }
}
