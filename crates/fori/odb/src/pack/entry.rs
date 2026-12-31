//! Pack entry size and backward OFS distance, shared by streaming and buffered reads.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_verify)]
pub(super) const SIZE_BYTES: usize = 10;

#[cfg(verus_only)]
verus! {
    #[verifier::prophetic]
    pub(super) open spec fn reader<S, F: Fn(&mut S) -> Option<u8>>(byte: F, view: spec_fn(S) -> Seq<u8>) -> bool {
        &&& forall|s: &mut S| #[trigger] byte.requires((s,))
        &&& forall|s: &mut S, r: Option<u8>| #[trigger] byte.ensures((s,), r) ==> {
            let data = view(*s);
            if data.len() == 0 { r is None && view(*final(s)) == data }
            else { r == Some(data[0]) && view(*final(s)) == data.skip(1) }
        }
    }

    pub(super) open spec fn more(s: Seq<u8>, shift: int, size: u64) -> (Option<u64>, Seq<u8>)
        decreases s.len(),
    {
        if s.len() == 0 { (None, s) } else {
            let digit = s[0] as u64 % 128;
            let rest = s.skip(1);
            let next = size | (digit << shift);
            if shift >= 64 || (shift == 60 && digit > 15) { (None, rest) }
            else if s[0] < 128 { (Some(next), rest) }
            else { more(rest, shift+7, next) }
        }
    }

    pub(super) open spec fn sized(s: Seq<u8>) -> (Option<(u8, u64)>, Seq<u8>) {
        if s.len() == 0 { (None, s) } else {
            let low = s[0] as u64 % 16;
            let (n, rest) = if s[0] < 128 { (Some(low), s.skip(1)) } else { more(s.skip(1), 4, low) };
            (match n { Some(v) => Some(((s[0] / 16) % 8, v)), None => None }, rest)
        }
    }

    pub(super) open spec fn distance(s: Seq<u8>, acc: int) -> (Option<u64>, Seq<u8>)
        decreases s.len(),
    {
        if s.len() == 0 { (None, s) } else {
            let n = acc * 128 + s[0] as int % 128;
            let rest = s.skip(1);
            if n > u64::MAX { (None, rest) }
            else if s[0] < 128 { (Some(n as u64), rest) }
            else { distance(rest, n+1) }
        }
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires reader(byte, view@),
    ensures (ret, view@(*final(input))) == sized(view@(*old(input))),
))]
#[inline(always)]
pub(super) fn size<S>(
    input: &mut S,
    byte: impl Fn(&mut S) -> Option<u8>,
    #[cfg(verus_only)] view: Ghost<FnSpec<(S,), Seq<u8>>>,
) -> Option<(u8, u64)> {
    let first = byte(input)?;
    let mut size = u64::from(first & 15);
    #[cfg(verus_only)]
    proof! {
        assert((first & 15u8) == first % 16u8 && ((first >> 4) & 7u8) == (first / 16u8) % 8u8) by (bit_vector);
    }
    let mut b = first;
    let mut shift = 4u32;
    #[cfg_attr(verus_only, verus_spec(
        invariant reader(byte, view@), 4 <= shift <= 67, shift % 7 == 4,
            sized(view@(*old(input))) == {
                let (value, rest) = if b < 128 { (Some(size), view@(*input)) }
                    else { more(view@(*input), shift as int, size) };
                (match value { Some(n) => Some(((first / 16) % 8, n)), None => None }, rest)
            },
        decreases view@(*input).len(),
    ))]
    while b >= 128 {
        b = byte(input)?;
        #[cfg(verus_only)]
        proof! {
            let digit = (b & 127u8) as u64;
            reveal_with_fuel(more, 2);
            assert((b & 127u8) as u64 == (b as u64) % 128u64) by (bit_vector);
            assert(shift <= 57 || shift == 60 || shift == 67);
            assert(digit < 128);
            if shift < 64 {
                assert((digit > (u64::MAX >> shift)) == (shift == 60 && digit > 15)) by (bit_vector)
                    requires digit < 128u64, shift <= 57u32 || shift == 60u32;
            }
        }
        // Four bits remain in byte ten. Read byte eleven before rejecting a continued ten.
        if shift >= 64 || u64::from(b & 127) > (u64::MAX >> shift) {
            return None;
        }
        size |= u64::from(b & 127) << shift;
        shift += 7;
    }
    Some(((first >> 4) & 7, size))
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires reader(byte, view@),
    ensures ({
        let (d, rest) = distance(view@(*old(input)), 0);
        &&& view@(*final(input)) == rest
        &&& (ret is Some <==> d is Some && 0 < d->Some_0 && d->Some_0 + 12 <= offset)
        &&& ret is Some ==> 12 <= ret->Some_0 < offset && ret->Some_0 + d->Some_0 == offset
    }),
))]
#[inline(always)]
pub(super) fn ofs<S>(
    offset: u64,
    input: &mut S,
    byte: impl Fn(&mut S) -> Option<u8>,
    #[cfg(verus_only)] view: Ghost<FnSpec<(S,), Seq<u8>>>,
) -> Option<u64> {
    let first = byte(input)?;
    let mut value = u64::from(first & 127);
    #[cfg(verus_only)]
    proof! {
        reveal_with_fuel(distance, 2);
        assert((first & 127u8) == first % 128u8) by (bit_vector);
    }
    let mut b = first;
    #[cfg_attr(verus_only, verus_spec(
        invariant reader(byte, view@),
            distance(view@(*old(input)), 0) == if b < 128 { (Some(value), view@(*input)) }
                else { distance(view@(*input), value+1) },
        decreases view@(*input).len(),
    ))]
    while b >= 128 {
        b = byte(input)?;
        #[cfg(verus_only)]
        proof! {
            reveal_with_fuel(distance, 2);
            assert((b & 127u8) == b % 128u8) by (bit_vector);
        }
        value = value.checked_add(1)?.checked_mul(128)?.checked_add(u64::from(b & 127))?;
    }
    base(offset, value)
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret is Some <==> distance > 0 && distance + 12 <= offset,
        ret is Some ==> 12 <= ret->Some_0 < offset && ret->Some_0 + distance == offset,
))]
#[inline(always)]
fn base(offset: u64, distance: u64) -> Option<u64> {
    if distance == 0 {
        return None;
    }
    let pos = offset.checked_sub(distance)?;
    (pos >= 12).then_some(pos)
}
