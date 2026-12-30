//! EWAH marker fields and bounds for index bitmaps.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_spec(ret =>
    requires run <= 0xffff_ffff, literals <= 0x7fff_ffff,
    ensures
        ret & 1 == if ones { 1u64 } else { 0u64 },
        (ret >> 1) & 0xffff_ffff == run as u64,
        ret >> 33 == literals as u64,
))]
#[inline]
pub(super) fn pack(run: usize, literals: usize, ones: bool) -> u64 {
    let word = (literals as u64) << 33 | (run as u64) << 1 | ones as u64;
    #[cfg(verus_only)]
    proof! {
        let r = run as u64;
        let l = literals as u64;
        let bit = ones as u64;
        assert({
            let w = (l << 33) | (r << 1) | bit;
            &&& w & 1 == bit
            &&& (w >> 1) & 0xffff_ffff == r
            &&& w >> 33 == l
        }) by (bit_vector) requires r <= 0xffff_ffffu64, l <= 0x7fff_ffffu64, bit <= 1u64;
    }
    word
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ({
        let run = ((word >> 1) & 0xffff_ffff) as int;
        let literals = (word >> 33) as int;
        &&& ret is Some <==> used + run + literals <= capacity && 8 * literals <= input@.len()
        &&& ret is Some ==> (ret->Some_0).0 == used + run
        &&& ret is Some ==> (ret->Some_0).1 == if word & 1 == 0 { 0u64 } else { u64::MAX }
        &&& ret is Some ==> (ret->Some_0).2@ == input@.take(8 * literals)
        &&& ret is Some ==> (ret->Some_0).3@ == input@.skip(8 * literals)
    }),
))]
#[inline]
pub(super) fn decode(word: u64, used: usize, capacity: usize, input: &[u8]) -> Option<(usize, u64, &[u8], &[u8])> {
    #[cfg(verus_only)]
    proof! {
        assert((word >> 1) & 0xffff_ffff <= 0xffff_ffffu64 && word >> 33 <= 0x7fff_ffffu64) by (bit_vector);
    }
    let run = ((word >> 1) & 0xffff_ffff) as usize;
    let literals = (word >> 33) as usize;
    let end = used.checked_add(run)?;
    if end.checked_add(literals)? > capacity {
        return None;
    }
    // Validate the entire literal payload before expanding even the run.
    if literals > input.len() / 8 {
        return None;
    }
    let size = literals * 8;
    let (bytes, rest) = input.split_at_checked(size)?;
    Some((end, if word & 1 == 0 { 0 } else { u64::MAX }, bytes, rest))
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == (bits + 63) / 64,
))]
#[inline]
pub(super) fn capacity(bits: usize) -> usize {
    bits / 64 + (!bits.is_multiple_of(64)) as usize
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == (marker == last && words@.len() == (bits + 63) / 64 &&
        (bits % 64 == 0 || words@.last() >> (bits % 64) == 0)),
))]
#[inline]
pub(super) fn complete(marker: usize, last: usize, words: &[u64], bits: usize) -> bool {
    if marker != last || words.len() != capacity(bits) {
        return false;
    }
    bits.is_multiple_of(64) || matches!(words.last(), Some(&word) if word >> (bits % 64) == 0)
}
