//! Resolve the fixed fields and advance to the first name byte.
use super::{StatData, fixed, fixed::Failure, stat_words};
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_verify)]
pub(super) struct Header<'a> {
    pub(super) stat: StatData,
    pub(super) mode: u32,
    pub(super) id: &'a [u8],
    pub(super) bits: u16,
    pub(super) extra: u16,
}

#[cfg(verus_only)]
verus! {
    pub(super) open spec fn parsed(s: Seq<u8>, width: usize, result: Result<Header, Failure>, rest: Seq<u8>) -> bool {
        let at = 40 + width as int;
        if s.len() < at + 2 {
            result == Err(Failure::Truncated) && rest == s
        } else {
            let bits = fixed::word(s, at);
            let extended = bits & 0x4000 != 0;
            let end = at + if extended { 4int } else { 2int };
            if s.len() < end {
                result == Err(Failure::Truncated) && rest == s.skip(at + 2)
            } else {
                let extra = if extended { fixed::word(s, at + 2) } else { 0u16 };
                &&& rest == s.skip(end)
                &&& if extra & 0x9fff != 0 {
                    result == Err(Failure::Unsupported)
                } else {
                    &&& result is Ok
                    &&& result->Ok_0.bits == bits
                    &&& result->Ok_0.extra == extra
                    &&& result->Ok_0.id@ == s.subrange(40, at)
                    &&& stat_words::fields(s.take(40), 0, result->Ok_0.stat, result->Ok_0.mode)
                }
            }
        }
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires 42 + width <= usize::MAX,
        forall|a: [u8; 4]| #[trigger] decode.requires((a,)),
        forall|a: [u8; 4], n: u32| #[trigger] decode.ensures((a,), n) ==> n == stat_words::be(a@, 0),
    ensures parsed((*old(data))@, width, ret, (*final(data))@),
))]
#[inline(always)]
pub(super) fn read<'a>(
    data: &mut &'a [u8],
    width: usize,
    decode: impl Fn([u8; 4]) -> u32,
) -> Result<Header<'a>, Failure> {
    // Keep one bounds check for the stat words, ID and primary flags.
    if data.len() < 42 + width {
        return Err(Failure::Truncated);
    }
    let fields = fixed::split(data, width).ok_or(Failure::Truncated)?;
    *data = fields.tail;
    let (stat, mode) = stat_words::read(fields.stat, decode).ok_or(Failure::Truncated)?;
    let flags = fixed::read(data);
    #[cfg(verus_only)]
    proof! {
        let s = (*old(data))@;
        let i = 40 + width as int;
        assert(fixed::word(fields.tail@, 0) == fixed::word(s, i));
        if s.len() >= i + 4 {
            assert(fixed::word(fields.tail@, 2) == fixed::word(s, i + 2));
            assert(fields.tail@.skip(4) =~= s.skip(i + 4));
        }
        assert(fields.tail@.skip(2) =~= s.skip(i + 2));
    }
    let (bits, extra) = flags?;
    #[cfg(verus_only)]
    proof! { assert(0u16 & 0x9fff == 0) by (bit_vector); }
    Ok(Header { stat, mode, id: fields.id, bits, extra })
}
