//! Compact row coordinates: fixed fields stay in the body, v4 names live in the arena.
use super::{fixed, name};
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy)]
pub(crate) struct Span {
    pub offset: u32,
    pub(super) name: u32,
    pub(super) len: u32,
    pub(super) bits: u16,
    pub(super) extra: u16,
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret is Some <==> size <= u32::MAX,
        ret is Some ==> ret->Some_0 == if size * 8 <= u32::MAX { size * 8 } else { u32::MAX as int },
))]
#[inline]
pub(super) fn budget(size: usize) -> Option<usize> {
    if size > u32::MAX as usize {
        return None;
    }
    Some(size.saturating_mul(8).min(u32::MAX as usize))
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires offset <= u32::MAX, name + len <= u32::MAX,
    ensures ret.offset == offset, ret.name == name, ret.len == len, ret.bits == bits, ret.extra == extra,
))]
#[inline]
pub(super) fn span(offset: usize, name: usize, len: usize, bits: u16, extra: u16) -> Span {
    Span { offset: offset as u32, name: name as u32, len: len as u32, bits, extra }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret is Some <==> row.name + row.len <= names@.len(),
        ret is Some ==> ret->Some_0@ == names@.subrange(row.name as int, row.name + row.len),
))]
#[inline]
pub(super) fn path(row: Span, names: &[u8]) -> Option<&[u8]> {
    name::path(names, row.name as usize, row.len as usize)
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret is Some <==> row.offset + 40 + width <= bytes@.len(),
        ret is Some ==> ({
            let start = row.offset as int;
            &&& ret->Some_0.stat@ == bytes@.subrange(start, start + 40)
            &&& ret->Some_0.id@ == bytes@.subrange(start + 40, start + 40 + width)
            &&& ret->Some_0.tail@ == bytes@.skip(start + 40 + width)
        }),
))]
#[inline]
pub(super) fn fields(row: Span, bytes: &[u8], width: usize) -> Option<fixed::Fields<'_>> {
    let data = bytes.get(row.offset as usize..)?;
    let fields = fixed::split(data, width)?;
    #[cfg(verus_only)]
    proof! {
        let start = row.offset as int;
        assert(fields.stat@ =~= bytes@.subrange(start, start + 40));
        assert(fields.id@ =~= bytes@.subrange(start + 40, start + 40 + width));
        assert(fields.tail@ =~= bytes@.skip(start + 40 + width));
    }
    Some(fields)
}
