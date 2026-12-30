//! Candidate bytes are appended after a caller-owned prefix.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_spec(ret =>
    requires n < rows@.len() ==> offset.requires((&rows@[n as int],)),
    ensures ret is Some <==> n <= rows@.len(),
        n == rows@.len() ==> ret == Some(end),
        n < rows@.len() ==> ret->Some_0 <= u32::MAX && offset.ensures((&rows@[n as int],), ret->Some_0 as u32),
))]
#[inline]
pub(crate) fn boundary<T>(rows: &[T], end: usize, n: usize, offset: impl FnOnce(&T) -> u32) -> Option<usize> {
    if n == rows.len() {
        return Some(end);
    }
    Some(offset(rows.get(n)?) as usize)
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires start <= end,
    ensures ret == end - start,
))]
#[inline]
pub(super) fn position(start: usize, end: usize) -> usize {
    end - start
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires start <= end,
    ensures ret is Some <==> end - start <= u32::MAX,
        ret is None ==> final(offsets)@ == old(offsets)@,
        ret is Some ==> final(offsets)@ == old(offsets)@.push((end - start) as u32),
))]
#[inline]
pub(super) fn mark(offsets: &mut Vec<u32>, start: usize, end: usize) -> Option<()> {
    offsets.push(u32::try_from(position(start, end)).ok()?);
    Some(())
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret is Some <==> from <= to <= source@.len(),
        ret is None ==> final(out)@ == old(out)@,
        ret is Some ==> final(out)@ == old(out)@ + source@.subrange(from as int, to as int),
))]
#[inline]
pub(super) fn copy(out: &mut Vec<u8>, source: &[u8], from: usize, to: usize) -> Option<()> {
    out.extend_from_slice(source.get(from..to)?);
    Some(())
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires start <= old(out)@.len(),
    ensures ret == result,
        ret is Ok ==> final(out)@ == old(out)@,
        ret is Err ==> final(out)@ == old(out)@.take(start as int),
))]
#[inline]
pub(super) fn finish<E>(out: &mut Vec<u8>, start: usize, result: Result<(), E>) -> Result<(), E> {
    if result.is_err() {
        out.truncate(start);
    }
    result
}
