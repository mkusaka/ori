//! Name boundaries in the on-disk index and the expanded v4 name arena.
use std::ops::Range;
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures
        ret is Some <==> start as int + len <= names@.len(),
        ret is Some ==> (ret->Some_0)@ == names@.subrange(start as int, start as int + len),
))]
#[inline]
pub(super) fn path(names: &[u8], start: usize, len: usize) -> Option<&[u8]> {
    let (_, tail) = names.split_at_checked(start)?;
    let (name, _) = tail.split_at_checked(len)?;
    Some(name)
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Failure {
    Invalid,
    Limit,
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires keep <= previous, used <= limit,
    ensures ({
        let len = keep as int + suffix;
        &&& ret == Err(Failure::Limit) <==> len <= usize::MAX && used + len > limit
        &&& ret is Ok <==> previous <= used && used + len <= limit
        &&& ret is Ok ==> (ret->Ok_0).1 == len
        &&& ret is Ok ==> (ret->Ok_0).0.start == used - previous
        &&& ret is Ok ==> (ret->Ok_0).0.end == used - previous + keep
        &&& ret is Ok ==> (ret->Ok_0).0.end <= used
    }),
))]
#[inline]
pub(super) fn expanded(
    used: usize,
    previous: usize,
    keep: usize,
    suffix: usize,
    limit: usize,
) -> Result<(Range<usize>, usize), Failure> {
    let len = keep.checked_add(suffix).ok_or(Failure::Invalid)?;
    if len > limit.saturating_sub(used) {
        return Err(Failure::Limit);
    }
    let start = used.checked_sub(previous).ok_or(Failure::Invalid)?;
    Ok((start..start + keep, len))
}

#[cfg(verus_only)]
verus! {
pub(super) open spec fn aligned(s: Seq<u8>, header: usize, len: usize, end: int) -> bool {
    &&& len < end <= len + 8
    &&& (header + end) % 8 == 0
    &&& end <= s.len()
    &&& forall|i: int| len <= i < end ==> #[trigger] s[i] == 0
}
}

/// A plain row always has a terminator, even if its name ends on an eight-byte boundary.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires header + data@.len() <= usize::MAX,
    ensures ({
        let end = len + (8 - (header + len) % 8);
        &&& ret is Some <==> aligned(data@, header, len, end)
        &&& ret is Some ==> (ret->Some_0)@ == data@.skip(end)
    }),
))]
#[inline]
pub(super) fn next(data: &[u8], header: usize, len: usize) -> Option<&[u8]> {
    let (_, tail) = data.split_at_checked(len)?;
    let pad = 8 - ((header + len) % 8);
    let (padding, next) = tail.split_at_checked(pad)?;
    #[cfg(verus_only)]
    proof! {
        assert(padding@ =~= data@.subrange(len as int, len + pad));
        assert(next@ =~= data@.skip(len + pad));
    }
    let mut i = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            i <= padding@.len() == pad,
            len + pad <= data@.len(),
            padding@ == data@.subrange(len as int, len + pad),
            pad == 8 - (header + len) % 8,
            forall|j: int| len <= j < len + i ==> #[trigger] data@[j] == 0,
        decreases padding@.len() - i,
    ))]
    while i < padding.len() {
        #[cfg(verus_only)]
        proof! { assert(padding@[i as int] == data@[len + i]); }
        if padding[i] != 0 {
            return None;
        }
        i += 1;
    }
    Some(next)
}
