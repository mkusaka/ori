//! Select delta bytes without allocating from an untrusted target length.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures
        ret is Some <==> 0 < op < 128 && op as int <= input@.len(),
        ret is Some ==> (ret->Some_0).0@ == input@.take(op as int),
        ret is Some ==> (ret->Some_0).1@ == input@.skip(op as int),
))]
#[inline]
pub(super) fn literal(input: &[u8], op: u8) -> Option<(&[u8], &[u8])> {
    if op == 0 || op >= 128 {
        return None;
    }
    input.split_at_checked(usize::from(op))
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures
        ret.0 as int == op as int % 16,
        ret.1 as int == (op as int / 16) % 8,
))]
#[inline]
pub(super) fn masks(op: u8) -> (u8, u8) {
    #[cfg(verus_only)]
    proof! {
        assert(op & 15u8 == op % 16u8 && (op >> 4) & 7u8 == (op / 16u8) % 8u8) by (bit_vector);
    }
    (op & 15, (op >> 4) & 7)
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ({
        let n: int = if count == 0 { 65536 } else { count as int };
        (ret is Some <==> offset as int + n <= base@.len()) &&
        (ret is Some ==> (ret->Some_0)@ == base@.subrange(offset as int, offset as int + n))
    }),
))]
#[inline]
pub(super) fn copy(base: &[u8], offset: usize, count: usize) -> Option<&[u8]> {
    let count = if count == 0 { 65536 } else { count };
    let (_, tail) = base.split_at_checked(offset)?;
    let (data, _) = tail.split_at_checked(count)?;
    Some(data)
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == (written as int + length as int <= target as int),
))]
#[inline]
pub(super) fn fits(written: usize, length: usize, target: usize) -> bool {
    matches!(written.checked_add(length), Some(end) if end <= target)
}
