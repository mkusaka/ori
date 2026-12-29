//! A copy field stores only the selected bytes, in increasing significance.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(verus_only)]
verus! {
pub(crate) open spec fn width(mask: u8) -> int {
    (mask & 1 != 0) as int + (mask & 2 != 0) as int
    + (mask & 4 != 0) as int + (mask & 8 != 0) as int
}

pub(crate) open spec fn value(bytes: Seq<u8>, mask: u8) -> int {
    let i = (mask & 1 != 0) as int;
    let j = i + (mask & 2 != 0) as int;
    let k = j + (mask & 4 != 0) as int;
    (if mask & 1 != 0 { bytes[0] as int } else { 0 })
    + (if mask & 2 != 0 { bytes[i] as int * 256 } else { 0 })
    + (if mask & 4 != 0 { bytes[j] as int * 65536 } else { 0 })
    + (if mask & 8 != 0 { bytes[k] as int * 16777216 } else { 0 })
}
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures
        ret is Some <==> !present || input@.len() > 0,
        ret is Some ==> (ret->Some_0).0 == if present { input@[0] } else { 0 },
        ret is Some ==> (ret->Some_0).1@ == input@.skip(present as int),
))]
#[inline]
fn selected(input: &[u8], present: bool) -> Option<(u8, &[u8])> {
    if !present {
        return Some((0, input));
    }
    let (&byte, rest) = input.split_first()?;
    Some((byte, rest))
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures
        ret is Some <==> width(mask) <= input@.len(),
        ret is Some ==> (ret->Some_0).0 as int == value(input@, mask),
        ret is Some ==> (ret->Some_0).1@ == input@.skip(width(mask)),
))]
#[inline]
fn field(input: &[u8], mask: u8) -> Option<(usize, &[u8])> {
    let (a, input) = selected(input, mask & 1 != 0)?;
    let (b, input) = selected(input, mask & 2 != 0)?;
    let (c, input) = selected(input, mask & 4 != 0)?;
    let (d, rest) = selected(input, mask & 8 != 0)?;
    let value = u32::from(a) + u32::from(b) * 0x100 + u32::from(c) * 0x10000 + u32::from(d) * 0x1000000;
    Some((value as usize, rest))
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures
        ret is Some <==> width(masks.0) + width(masks.1) <= input@.len(),
        ret is Some ==> (ret->Some_0).0 as int == value(input@, masks.0),
        ret is Some ==> (ret->Some_0).1 as int == value(input@.skip(width(masks.0)), masks.1),
        ret is Some ==> (ret->Some_0).2@ == input@.skip(width(masks.0) + width(masks.1)),
))]
#[inline]
pub(super) fn decode(input: &[u8], masks: (u8, u8)) -> Option<(usize, usize, &[u8])> {
    let (offset, input) = field(input, masks.0)?;
    let (count, rest) = field(input, masks.1)?;
    Some((offset, count, rest))
}
