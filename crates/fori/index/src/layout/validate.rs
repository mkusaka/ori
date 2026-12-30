//! Row constraints shared by the directory table and compact scans.
use std::cmp::Ordering;
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret <= 3, ret as u16 == ((flags >> 12) & 3),
))]
#[inline]
pub(super) fn stage(flags: u16) -> u8 {
    #[cfg(verus_only)]
    proof! {
        assert((flags >> 12) & 3 <= 3u16) by (bit_vector);
    }
    ((flags >> 12) & 3) as u8
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == (order == Ordering::Less || order == Ordering::Equal &&
        (previous is None || 0 < ((previous->Some_0 >> 12) & 3) < ((current >> 12) & 3))),
))]
#[inline]
pub(super) fn ordered(order: Ordering, previous: Option<u16>, current: u16) -> bool {
    match order {
        Ordering::Less => true,
        Ordering::Equal => match previous {
            None => true,
            Some(old) => (stage(old) != 0) & (stage(old) < stage(current)),
        },
        Ordering::Greater => false,
    }
}

#[cfg_attr(verus_only, verus_verify)]
pub(super) enum Failure {
    Invalid,
    Depth,
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires start <= at < usize::MAX, byte == 0 || byte == 47,
    ensures
        ret == Err(Failure::Invalid) <==> byte == 0 || at == start,
        ret == Err(Failure::Depth) <==> byte != 0 && start < at && depth >= 128,
        ret is Ok <==> byte == 47 && start < at && depth < 128,
        ret is Ok ==> ret->Ok_0 == at + 1,
))]
#[inline]
pub(super) fn separator(start: usize, at: usize, byte: u8, depth: usize) -> Result<usize, Failure> {
    if byte == 0 || at == start {
        return Err(Failure::Invalid);
    }
    if depth >= 128 {
        return Err(Failure::Depth);
    }
    Ok(at + 1)
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == Some(true) <==> mode == 0o040000 && extra & 0x4000 != 0 && stage == 0 && slash,
        ret == Some(false) <==> mode != 0o040000 && !slash,
))]
#[inline]
pub(super) fn sparse(mode: u32, extra: u16, stage: u8, slash: bool) -> Option<bool> {
    if mode == 0o040000 {
        (extra & 0x4000 != 0 && stage == 0 && slash).then_some(true)
    } else {
        (!slash).then_some(false)
    }
}
