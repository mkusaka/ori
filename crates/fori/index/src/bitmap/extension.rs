//! Append a version 2 FSMN extension. Both byte counts end at the same cursor.
use super::encode;
#[cfg(verus_only)]
use super::{expand::value, frame::be, stream};
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(verus_only)]
verus! {
    pub(super) open spec fn wire(s: Seq<u8>, token: Seq<u8>, words: Seq<u64>) -> bool {
        let start = 17 + token.len() as int;
        &&& start <= s.len()
        &&& s.take(4) == seq![b'F', b'S', b'M', b'N']
        &&& be(s, 4) == s.len() - 8
        &&& be(s, 8) == 2
        &&& s.subrange(12, start-5) == token
        &&& s[start-5] == 0
        &&& be(s, start-4) == s.len() - start
        &&& encode::frame(s.skip(start), words)
    }

    pub(super) open spec fn oversized(token: Seq<u8>, words: Seq<u64>) -> bool {
        stream::bits(words) > u32::MAX || 29 + token.len() + 16 * words.len() > u32::MAX
    }
}

#[cfg_attr(verus_only, verus_spec(
    ensures final(out)@ == old(out)@ + seq![b'F', b'S', b'M', b'N', 0u8, 0, 0, 0, 0, 0, 0, 2]
        + token@ + seq![0u8, 0, 0, 0, 0],
))]
#[inline]
fn header(out: &mut Vec<u8>, token: &[u8]) {
    let fixed = [b'F', b'S', b'M', b'N', 0, 0, 0, 0, 0, 0, 0, 2];
    let tail = [0; 5];
    out.extend_from_slice(&fixed);
    out.extend_from_slice(token);
    out.extend_from_slice(&tail);
    #[cfg(verus_only)]
    proof! {
        assert(fixed@ =~= seq![b'F', b'S', b'M', b'N', 0u8, 0, 0, 0, 0, 0, 0, 2]);
        assert(tail@ =~= seq![0u8, 0, 0, 0, 0]);
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires 4 <= start <= old(out)@.len(),
        forall|n: u32| #[trigger] field.requires((n,)),
        forall|n: u32, b: [u8; 4]| #[trigger] field.ensures((n,), b) ==> be(b@, 0) == n,
    ensures (ret is Some <==> old(out)@.len() - start <= u32::MAX),
        final(out)@.len() == old(out)@.len(),
        final(out)@.take(start-4) == old(out)@.take(start-4),
        forall|i: int| 0 <= i < old(out)@.len() && !(start-4 <= i < start) ==>
            #[trigger] final(out)@[i] == old(out)@[i],
        ret is Some ==> be(final(out)@, start-4) == old(out)@.len() - start,
))]
#[inline]
fn patch(out: &mut [u8], start: usize, field: impl Fn(u32) -> [u8; 4]) -> Option<()> {
    let len = u32::try_from(out.len() - start).ok()?;
    let b = field(len);
    out.get_mut(start - 4..start)?.copy_from_slice(&b);
    #[cfg(verus_only)]
    proof! {
        assert(out@.take(start-4) =~= old(out)@.take(start-4));
        assert(out@[start-4] == b@[0]);
        assert(out@[start-3] == b@[1]);
        assert(out@[start-2] == b@[2]);
        assert(out@[start-1] == b@[3]);
    }
    Some(())
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires base + 17 <= start <= old(out)@.len(),
        forall|n: u32| #[trigger] field.requires((n,)),
        forall|n: u32, b: [u8; 4]| #[trigger] field.ensures((n,), b) ==> be(b@, 0) == n,
    ensures (ret is Some <==> old(out)@.len() - base - 8 <= u32::MAX),
        final(out)@.len() == old(out)@.len(),
        final(out)@.take(base + 4) == old(out)@.take(base + 4),
        ret is Some ==> ({
            &&& final(out)@.subrange(base + 8, start - 4) == old(out)@.subrange(base + 8, start - 4)
            &&& final(out)@.skip(start as int) == old(out)@.skip(start as int)
            &&& be(final(out)@, base + 4) == old(out)@.len() - base - 8
            &&& be(final(out)@, start - 4) == old(out)@.len() - start
        }),
))]
#[inline]
fn finish(out: &mut [u8], base: usize, start: usize, field: impl Fn(u32) -> [u8; 4] + Copy) -> Option<()> {
    patch(out, base + 8, field)?;
    patch(out, start, field)?;
    #[cfg(verus_only)]
    proof! {
        assert(out@.take(base+4) =~= old(out)@.take(base+4));
        assert(out@.subrange(base+8, start-4) =~= old(out)@.subrange(base+8, start-4));
        assert(out@.skip(start as int) =~= old(out)@.skip(start as int));
    }
    Some(())
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires forall|w: u64| #[trigger] bytes.requires((w,)),
        forall|w: u64, b: [u8; 8]| #[trigger] bytes.ensures((w,), b) ==> value(b@) == w,
        forall|n: u32| #[trigger] field.requires((n,)),
        forall|n: u32, b: [u8; 4]| #[trigger] field.ensures((n,), b) ==> be(b@, 0) == n,
    ensures ret is None ==> final(out)@ == old(out)@,
        ret is Some ==> final(out)@.len() >= old(out)@.len() + 17 + token.len(),
        final(out)@.take(old(out)@.len() as int) == old(out)@,
        exists|w: Seq<u64>| #[trigger] stream::trimmed(dirty@, w) &&
            (ret is Some ==> wire(final(out)@.skip(old(out)@.len() as int), token@, w)) &&
            (ret is None ==> oversized(token@, w)),
))]
#[inline]
pub(super) fn write(
    out: &mut Vec<u8>,
    token: &[u8],
    dirty: &[u64],
    field: impl Fn(u32) -> [u8; 4] + Copy,
    bytes: impl Fn(u64) -> [u8; 8],
) -> Option<()> {
    let base = out.len();
    header(out, token);
    let start = out.len();
    let written = encode::write(out, dirty, field, bytes);
    #[cfg(verus_only)]
    proof! {
        assert(start <= out@.len());
        assert(out@.take(base as int) =~= old(out)@);
        assert(out@.take(base+4) =~= old(out)@ + seq![b'F', b'S', b'M', b'N']);
        assert(out@.subrange(base+8, start-4) =~= out@.take(start as int).subrange(base+8, start-4));
        assert(out@.subrange(base+8, start-4) =~= seq![0u8, 0, 0, 2] + token@ + seq![0u8]);
        let body = out@.skip(start as int);
        let w = choose|w: Seq<u64>| #[trigger] stream::trimmed(dirty@, w) &&
            (written is Some <==> stream::bits(w) <= u32::MAX) &&
            (written is Some ==> encode::frame(body, w) && out@.len() - start <= 20 + 16 * w.len());
        if written is None || out@.len() - base - 8 > u32::MAX {
            assert(oversized(token@, w));
        }
    }
    if written.is_none() || finish(out, base, start, field).is_none() {
        #[cfg(verus_only)]
        proof! { assert(out@.take(base as int) =~= old(out)@); }
        out.truncate(base);
        return None;
    }
    #[cfg(verus_only)]
    proof! {
        let s = out@.skip(base as int);
        let offset = 17 + token.len() as int;
        assert(out@.take(base as int) =~= old(out)@);
        assert(s.take(4) =~= out@.take(base+4).skip(base as int));
        assert(s.take(4) =~= seq![b'F', b'S', b'M', b'N']);
        assert(s.subrange(8, offset-4) =~= out@.subrange(base+8, start-4));
        assert(s.subrange(8, offset-4) =~= seq![0u8, 0, 0, 2] + token@ + seq![0u8]);
        let middle = s.subrange(8, offset-4);
        assert(s[8] == middle[0]);
        assert(s[9] == middle[1]);
        assert(s[10] == middle[2]);
        assert(s[11] == middle[3]);
        assert(s[offset-5] == middle.last());
        assert(s.subrange(12, offset-5) =~= middle.subrange(4, middle.len()-1));
        assert(be(s, 4) == be(out@, base + 4));
        assert(be(s, 8) == 2);
        assert(s.subrange(12, offset-5) =~= token@);
        assert(s[offset-5] == 0);
        assert(be(s, offset-4) == be(out@, start-4));
        assert(s.skip(offset) =~= out@.skip(start as int));
    }
    Some(())
}
