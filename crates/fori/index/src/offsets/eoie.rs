//! EOIE covers extension headers in wire order, skipping their payloads.
use crate::stat_words::bytes;
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(verus_only)]
verus! {
    pub(super) open spec fn span(s: Seq<u8>) -> int {
        8 + crate::stat_words::be(s, 4)
    }

    pub(super) open spec fn complete(s: Seq<u8>) -> bool
        decreases s.len(),
    {
        s.len() == 0 || (s.len() >= 8 && span(s) <= s.len() && complete(s.skip(span(s))))
    }

    #[verifier::prophetic]
    pub(super) open spec fn fold<T, F: Fn(T, &[u8]) -> T>(s: Seq<u8>, state: T, step: F, result: T) -> bool
        decreases s.len(),
    {
        if s.len() == 0 { state == result }
        else {
            &&& s.len() >= 8 && span(s) <= s.len()
            &&& exists|h: &[u8], next: T| h@ == s.take(8) && #[trigger] step.ensures((state, h), next)
                && fold(s.skip(span(s)), next, step, result)
        }
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires forall|v: T, h: &[u8]| h@.len() == 8 ==> #[trigger] step.requires((v, h)),
    ensures ret is Some <==> complete(input@),
        ret is Some ==> fold(input@, initial, step, ret->Some_0),
))]
#[inline]
pub(super) fn scan<T>(input: &[u8], initial: T, step: impl Fn(T, &[u8]) -> T) -> Option<T> {
    let mut data = input;
    let mut state = initial;
    #[cfg_attr(verus_only, verus_spec(
        invariant complete(input@) == complete(data@),
            forall|v: T, h: &[u8]| h@.len() == 8 ==> #[trigger] step.requires((v, h)),
            forall|r: T| #[trigger] fold(data@, state, step, r) ==> fold(input@, initial, step, r),
        decreases data@.len(),
    ))]
    while !data.is_empty() {
        let (header, tail) = data.split_at_checked(8)?;
        let size =
            (header[4] as u32) * 0x1000000 + (header[5] as u32) * 0x10000 + (header[6] as u32) * 256 + header[7] as u32;
        let (_, rest) = tail.split_at_checked(size as usize)?;
        let next = step(state, header);
        #[cfg(verus_only)]
        proof! {
            assert(rest@ =~= data@.skip(span(data@)));
            assert forall|r: T| #[trigger] fold(rest@, next, step, r) implies fold(input@, initial, step, r) by {
                assert(step.ensures((state, header), next));
                assert(fold(data@, state, step, r));
            }
        }
        state = next;
        data = rest;
    }
    #[cfg(verus_only)]
    proof! { assert(fold(data@, state, step, state)); }
    Some(state)
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret is Some <==> start <= end <= old(out)@.len() && end - start <= u32::MAX && digest@.len() + 4 <= u32::MAX,
        ret is None ==> final(out)@ == old(out)@,
        ret is Some ==> ({
            let i = old(out)@.len() as int;
            &&& final(out)@.take(i) == old(out)@
            &&& final(out)@.subrange(i, i+4) == seq![b'E', b'O', b'I', b'E']
            &&& crate::stat_words::be(final(out)@, i+4) == digest@.len() + 4
            &&& crate::stat_words::be(final(out)@, i+8) == end - start
            &&& final(out)@.skip(i+12) == digest@
            &&& final(out)@.len() == i + 12 + digest@.len()
        }),
))]
#[inline]
pub(super) fn write(out: &mut Vec<u8>, start: usize, end: usize, digest: &[u8]) -> Option<()> {
    if end > out.len() {
        return None;
    }
    let offset = u32::try_from(end.checked_sub(start)?).ok()?;
    let size = u32::try_from(digest.len()).ok()?.checked_add(4)?;
    let [a, b, c, d] = bytes(size);
    let [e, f, g, h] = bytes(offset);
    out.extend_from_slice(&[b'E', b'O', b'I', b'E', a, b, c, d, e, f, g, h]);
    out.extend_from_slice(digest);
    #[cfg(verus_only)]
    proof! {
        let i = old(out)@.len() as int;
        assert(out@.take(i) =~= old(out)@);
        assert(out@.subrange(i, i+4) =~= seq![b'E', b'O', b'I', b'E']);
        assert(out@.skip(i+12) =~= digest@);
    }
    Some(())
}
