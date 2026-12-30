//! The object ID sits between ten stat words and the entry flags.
use super::flags;
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_verify)]
pub(super) struct Fields<'a> {
    pub(super) stat: &'a [u8],
    pub(super) id: &'a [u8],
    pub(super) tail: &'a [u8],
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret is Some <==> 40 + width <= row@.len(),
        ret is Some ==> ({
            let fields = ret->Some_0;
            &&& fields.stat@ == row@.take(40)
            &&& fields.id@ == row@.subrange(40, 40 + width)
            &&& fields.tail@ == row@.skip(40 + width)
        }),
))]
#[inline]
pub(super) fn split(row: &[u8], width: usize) -> Option<Fields<'_>> {
    let (stat, rest) = row.split_at_checked(40)?;
    let (id, tail) = rest.split_at_checked(width)?;
    Some(Fields { stat, id, tail })
}

#[cfg_attr(verus_only, verus_verify)]
pub(super) enum Failure {
    Truncated,
    Unsupported,
}

#[cfg(verus_only)]
verus! {
    pub(super) open spec fn word(s: Seq<u8>, i: int) -> u16 {
        (s[i] * 256 + s[i + 1]) as u16
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret is Ok <==> (*old(data))@.len() >= 2,
        ret is Ok ==> ret->Ok_0 == word((*old(data))@, 0) && (*final(data))@ == (*old(data))@.skip(2),
        ret is Err ==> ret == Err(Failure::Truncated) && *final(data) == *old(data),
))]
#[inline]
fn take(data: &mut &[u8]) -> Result<u16, Failure> {
    let (pair, rest) = data.split_at_checked(2).ok_or(Failure::Truncated)?;
    *data = rest;
    Ok((pair[0] as u16) * 256 + pair[1] as u16)
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ({
        let s = (*old(data))@;
        let extended = s.len() >= 2 && word(s, 0) & 0x4000 != 0;
        let extra = if extended { word(s, 2) } else { 0u16 };
        &&& (ret == Err(Failure::Truncated) <==> s.len() < 2 || extended && s.len() < 4)
        &&& (ret == Err(Failure::Unsupported) <==> s.len() >= 4 && extra & 0x9fff != 0)
        &&& (ret is Ok <==> s.len() >= 2 && (!extended || s.len() >= 4 && extra & 0x9fff == 0))
        &&& ret is Ok ==> ret == Ok((word(s, 0), extra))
        &&& (*final(data))@ == s.skip(if s.len() < 2 { 0 } else if extended && s.len() >= 4 { 4 } else { 2 })
    }),
))]
#[inline]
pub(super) fn read(data: &mut &[u8]) -> Result<(u16, u16), Failure> {
    let bits = take(data)?;
    let extra = if flags::extended(bits) {
        let extra = take(data)?;
        #[cfg(verus_only)]
        proof! {
            assert(extra == word((*old(data))@, 2));
            assert((*data)@ =~= (*old(data))@.skip(4));
        }
        if !flags::supported(extra) {
            return Err(Failure::Unsupported);
        }
        extra
    } else {
        #[cfg(verus_only)]
        proof! { assert(0u16 & 0x9fff == 0) by (bit_vector); }
        0
    };
    Ok((bits, extra))
}

#[cfg_attr(verus_only, verus_spec(
    ensures final(out)@ == old(out)@ + seq![(bits / 256) as u8, (bits % 256) as u8],
))]
#[inline]
fn push(out: &mut Vec<u8>, bits: u16) {
    out.extend_from_slice(&[(bits / 256) as u8, (bits % 256) as u8]);
}

#[cfg_attr(verus_only, verus_spec(
    ensures final(out)@ == old(out)@ + id@ + seq![(bits / 256) as u8, (bits % 256) as u8] +
        if extra != 0 { seq![(extra / 256) as u8, (extra % 256) as u8] } else { Seq::empty() },
))]
#[inline]
pub(super) fn write(out: &mut Vec<u8>, id: &[u8], bits: u16, extra: u16) {
    out.extend_from_slice(id);
    push(out, bits);
    if extra != 0 {
        push(out, extra);
    }
}
