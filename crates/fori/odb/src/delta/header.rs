//! Delta headers contain two little-endian, seven-bit sizes.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(verus_only)]
verus! {
pub(super) open spec fn word(s: Seq<u8>, n: int) -> u64
    decreases n,
{
    if n <= 0 { 0 } else {
        word(s, n - 1) | (((s[n - 1] as u64) % 128) << (7 * (n - 1)))
    }
}

pub(super) open spec fn continued(s: Seq<u8>, n: int) -> bool {
    0 <= n <= s.len() && forall|i: int| 0 <= i < n ==> #[trigger] s[i] >= 128
}

pub(super) open spec fn read(s: Seq<u8>, result: Option<u64>, rest: Seq<u8>) -> bool {
    let n = s.len() - rest.len();
    &&& 0 <= n <= 10
    &&& rest =~= s.skip(n)
    &&& match result {
        Some(value) => {
            &&& n > 0
            &&& continued(s, n - 1)
            &&& s[n - 1] < 128
            &&& n == 10 ==> s[9] <= 1
            &&& value == word(s, n)
        },
        None => (n < 10 && n == s.len() && continued(s, n))
            || (n == 10 && continued(s, 9) && s[9] > 1),
    }
}
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures read((*old(input))@, ret, (*final(input))@),
))]
#[inline]
pub(super) fn size(input: &mut &[u8]) -> Option<u64> {
    // Keep the single-byte case out of the variable-shift loop.
    let (&first, tail) = input.split_first()?;
    *input = tail;
    let mut value = u64::from(first & 127);
    #[cfg(verus_only)]
    proof! {
        reveal_with_fuel(word, 2);
        assert((first & 127u8) as u64 == (0u64 | ((first as u64 % 128u64) << 0))) by (bit_vector);
    }
    if first < 128 {
        return Some(value);
    }
    let mut shift = 7u32;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            7 <= shift <= 63,
            shift % 7 == 0,
            continued((*old(input))@, shift as int / 7),
            (*input)@ == (*old(input))@.skip(shift as int / 7),
            value == word((*old(input))@, shift as int / 7),
        decreases 63 - shift,
    ))]
    loop {
        let (&part, rest) = input.split_first()?;
        *input = rest;
        #[cfg(verus_only)]
        proof! {
            let n = shift as int / 7;
            let s = (*old(input))@;
            assert(rest@ =~= s.skip(n + 1));
            assert(part == s[n]);
            reveal_with_fuel(word, 2);
        }
        // The tenth byte has room for one payload bit and no continuation.
        if shift == 63 && part > 1 {
            return None;
        }
        #[cfg(verus_only)]
        proof! {
            assert((part & 127u8) as u64 == (part as u64) % 128u64) by (bit_vector);
        }
        value |= u64::from(part & 127) << shift;
        if part < 128 {
            return Some(value);
        }
        shift += 7;
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures
        ret is Some ==> exists|source: u64, middle: Seq<u8>|
            #[trigger] read((*old(input))@, Some(source), middle) && source == (ret->Some_0).0 &&
            read(middle, Some((ret->Some_0).1), (*final(input))@),
        ret is None ==> read((*old(input))@, None, (*final(input))@) ||
            exists|source: u64, middle: Seq<u8>|
                #[trigger] read((*old(input))@, Some(source), middle) && read(middle, None, (*final(input))@),
))]
#[inline]
pub(super) fn sizes(input: &mut &[u8]) -> Option<(u64, u64)> {
    let source = size(input)?;
    let target = size(input)?;
    Some((source, target))
}
