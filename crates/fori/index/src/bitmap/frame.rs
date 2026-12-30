//! EWAH framing, before interpreting any run or allocating output words.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(verus_only)]
verus! {
    pub(super) open spec fn be(s: Seq<u8>, i: int) -> int {
        s[i] * 0x1000000 + s[i + 1] * 0x10000 + s[i + 2] * 0x100 + s[i + 3]
    }

    pub(super) open spec fn valid(s: Seq<u8>, limit: usize) -> bool {
        s.len() >= 8 && be(s, 0) <= limit && 0 < be(s, 4) && 12 + 8 * be(s, 4) <= s.len()
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret is Some <==> (*old(data))@.len() >= 4,
        ret is None ==> *final(data) == *old(data),
        ret is Some ==> ret->Some_0 == be((*old(data))@, 0) && (*final(data))@ == (*old(data))@.skip(4),
))]
#[inline]
pub(super) fn field(data: &mut &[u8]) -> Option<usize> {
    let (bytes, rest) = data.split_at_checked(4)?;
    let value =
        (bytes[0] as u32) * 0x1000000 + (bytes[1] as u32) * 0x10000 + (bytes[2] as u32) * 0x100 + bytes[3] as u32;
    *data = rest;
    Some(value as usize)
}

#[cfg_attr(verus_only, verus_verify)]
pub(super) struct Frame<'a> {
    pub(super) bits: usize,
    pub(super) words: usize,
    pub(super) encoded: &'a [u8],
    pub(super) last: [u8; 4],
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires (*old(data))@.len() <= usize::MAX,
    ensures ({
        let s = (*old(data))@;
        &&& (ret is Some <==> valid(s, limit))
        &&& ret is None ==> (*final(data))@ == s.skip(
            if s.len() < 4 { 0 } else if s.len() < 8 { 4 }
            else if be(s, 0) > limit || 8 + 8 * be(s, 4) > s.len() { 8 }
            else { 8 + 8 * be(s, 4) })
        &&& ret is Some ==> {
            let end = 8 + 8 * be(s, 4);
            let f = ret->Some_0;
            &&& f.bits == be(s, 0) && f.bits <= limit
            &&& f.words == be(s, 4) && f.words > 0
            &&& f.encoded@ == s.subrange(8, end)
            &&& f.last@ == s.subrange(end, end + 4)
            &&& (*final(data))@ == s.skip(end + 4)
        }
    }),
))]
#[inline]
pub(super) fn read<'a>(data: &mut &'a [u8], limit: usize) -> Option<Frame<'a>> {
    let bits = field(data)?;
    let words = field(data)?;
    #[cfg(verus_only)]
    proof! {
        let s = (*old(data))@;
        assert(s.skip(4)[0] == s[4]);
        assert(s.skip(4)[1] == s[5]);
        assert(s.skip(4)[2] == s[6]);
        assert(s.skip(4)[3] == s[7]);
        assert(words == be(s, 4));
        assert((*data)@ =~= s.skip(8));
    }
    if bits > limit || words == 0 {
        return None;
    }
    let (encoded, rest) = data.split_at_checked(words.checked_mul(8)?)?;
    *data = rest;
    let (trailer, tail) = rest.split_at_checked(4)?;
    let last = [trailer[0], trailer[1], trailer[2], trailer[3]];
    *data = tail;
    #[cfg(verus_only)]
    proof! {
        let s = (*old(data))@;
        let end = 8 + 8 * words;
        assert(encoded@ =~= s.subrange(8, end));
        assert(rest@ =~= s.skip(end));
        assert(last@ =~= s.subrange(end, end + 4));
        assert((*data)@ =~= s.skip(end + 4));
    }
    Some(Frame { bits, words, encoded, last })
}
