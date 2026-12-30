//! EWAH frames count eight-byte words, including markers but not the trailer.
use super::stream;
#[cfg(verus_only)]
use super::{expand::value, frame::be};
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(verus_only)]
verus! {
    pub(super) open spec fn data(bytes: Seq<u8>, words: Seq<u64>) -> bool {
        &&& bytes.len() == words.len() * 8
        &&& forall|i: int| 0 <= i < words.len() ==>
            value(bytes.subrange(8*i, 8*i+8)) == #[trigger] words[i]
    }

    #[verifier::opaque]
    pub(super) open spec fn encoded(bytes: Seq<u8>, words: Seq<u64>, offset: int, last: int) -> bool
        decreases bytes.len(),
    {
        let control = value(bytes.take(8));
        let run = ((control >> 1) & 0xffff_ffff) as int;
        let n = (control >> 33) as int;
        let size = 8 + 8*n;
        &&& size <= bytes.len()
        &&& run + n <= words.len()
        &&& stream::group(words, control, words.subrange(run, run+n), words.skip(run+n))
        &&& data(bytes.subrange(8, size), words.subrange(run, run+n))
        &&& if size == bytes.len() { last == offset && run + n == words.len() }
            else { encoded(bytes.skip(size), words.skip(run+n), offset + 1 + n, last) }
    }

    proof fn prepend(block: Seq<u8>, words: Seq<u64>, control: u64, literals: Seq<u64>, tail: Seq<u64>,
        offset: int, rest: Seq<u8>, last: int)
        requires stream::group(words, control, literals, tail),
            block.len() == 8 + 8*literals.len(), value(block.take(8)) == control,
            data(block.skip(8), literals),
            if rest.len() == 0 { tail.len() == 0 && last == offset }
            else { encoded(rest, tail, offset + 1 + literals.len(), last) },
        ensures encoded(block + rest, words, offset, last),
    {
        reveal(encoded);
        let run = ((control >> 1) & 0xffff_ffff) as int;
        let size = block.len() as int;
        assert(words.skip(run).len() == words.len() - run);
        assert(words.subrange(run, run + literals.len()) =~= literals);
        assert forall|i: int| 0 <= i < tail.len() implies
            words.skip(run + literals.len())[i] == #[trigger] tail[i] by {
            assert(words.skip(run)[literals.len() + i] == (literals + tail)[literals.len() + i]);
        }
        assert(words.skip(run + literals.len()) =~= tail);
        assert((block + rest).take(8) =~= block.take(8));
        assert((block + rest).subrange(8, size) =~= block.skip(8));
        assert((block + rest).skip(size) =~= rest);
    }
}

#[cfg_attr(verus_only, verus_spec(
    requires forall|w: u64| #[trigger] bytes.requires((w,)),
        forall|w: u64, b: [u8; 8]| #[trigger] bytes.ensures((w,), b) ==> value(b@) == w,
    ensures final(out)@ == old(out)@ + final(out)@.skip(old(out)@.len() as int),
        data(final(out)@.skip(old(out)@.len() as int), words@),
))]
#[inline]
fn literals(out: &mut Vec<u8>, words: &[u64], bytes: &impl Fn(u64) -> [u8; 8]) {
    #[cfg(verus_only)]
    let start = out.len();
    let mut i = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant i <= words.len(), start == old(out)@.len(), out@.len() == start + 8*i,
            out@.take(start as int) == old(out)@,
            forall|j: int| 0 <= j < i ==> value(out@.subrange(start + 8*j, start + 8*j + 8)) == #[trigger] words@[j],
            forall|w: u64| #[trigger] bytes.requires((w,)),
            forall|w: u64, b: [u8; 8]| #[trigger] bytes.ensures((w,), b) ==> value(b@) == w,
        decreases words.len() - i,
    ))]
    while i < words.len() {
        let b = bytes(words[i]);
        out.extend_from_slice(&b);
        #[cfg(verus_only)]
        proof! { assert(out@.subrange(start + 8*i, start + 8*i + 8) =~= b@); }
        i += 1;
    }
}

#[cfg_attr(verus_only, verus_spec(
    requires forall|w: u64| #[trigger] bytes.requires((w,)),
        forall|w: u64, b: [u8; 8]| #[trigger] bytes.ensures((w,), b) ==> value(b@) == w,
    ensures final(out)@.take(old(out)@.len() as int) == old(out)@,
        final(out)@.len() == old(out)@.len() + 8 + 8 * words.len(), ({
            let block = final(out)@.skip(old(out)@.len() as int);
            value(block.take(8)) == control && data(block.skip(8), words@)
        }),
))]
#[inline]
fn append(out: &mut Vec<u8>, control: u64, words: &[u64], bytes: &impl Fn(u64) -> [u8; 8]) {
    let b = bytes(control);
    out.extend_from_slice(&b);
    literals(out, words, bytes);
    #[cfg(verus_only)]
    proof! {
        let at = old(out)@.len() as int;
        assert(out@.take(at) =~= old(out)@);
        assert(out@.skip(at).take(8) =~= b@);
        assert(out@.skip(at).skip(8) =~= out@.skip(at + 8));
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires input.len() <= (u32::MAX + 63) / 64,
        forall|w: u64| #[trigger] bytes.requires((w,)),
        forall|w: u64, b: [u8; 8]| #[trigger] bytes.ensures((w,), b) ==> value(b@) == w,
    ensures ret is Some, ({
        let (count, last) = ret->Some_0;
        let body = final(out)@.skip(old(out)@.len() as int);
        &&& last < count <= 2 * input.len() + 1
        &&& body.len() == 8 * count
        &&& final(out)@ == old(out)@ + body
        &&& encoded(body, input@, 0, last as int)
    }),
))]
#[inline]
fn body(out: &mut Vec<u8>, input: &[u64], bytes: impl Fn(u64) -> [u8; 8]) -> Option<(u32, u32)> {
    let start = out.len();
    let mut words = input;
    #[cfg_attr(verus_only, verus_spec(
        invariant start == old(out)@.len(), start <= out.len(), old(out)@ == out@.take(start as int),
            (out.len() - start) % 8 == 0,
            input.len() <= (u32::MAX + 63) / 64, words.len() <= input.len(),
            out.len() - start <= 16 * (input.len() - words.len()),
            forall|w: u64| #[trigger] bytes.requires((w,)),
            forall|w: u64, b: [u8; 8]| #[trigger] bytes.ensures((w,), b) ==> value(b@) == w,
            forall|rest: Seq<u8>, last: int| rest.len() > 0 && #[trigger] encoded(rest, words@, (out.len() - start) / 8, last) ==>
                encoded(out@.skip(start as int) + rest, input@, 0, last),
        decreases words.len(),
    ))]
    loop {
        let marker = (out.len() - start) / 8;
        let (control, literal, tail) = stream::next(words)?;
        #[cfg(verus_only)]
        let at = out.len();
        append(out, control, literal, &bytes);
        #[cfg(verus_only)]
        proof! {
            let block = out@.skip(at as int);
            let run = ((control >> 1) & 0xffff_ffff) as int;
            assert(words@.skip(run).len() == words.len() - run);
            assert(words.len() == run + literal.len() + tail.len());
            assert forall|rest: Seq<u8>, last: int| rest.len() > 0 && #[trigger] encoded(rest, tail@, (out.len() - start) / 8, last) implies
                encoded(out@.skip(start as int) + rest, input@, 0, last) by {
                assert(rest.len() > 0);
                prepend(block, words@, control, literal@, tail@, marker as int, rest, last);
                assert(encoded(block + rest, words@, marker as int, last));
                assert(out@.skip(start as int) + rest =~= out@.take(at as int).skip(start as int) + (block + rest));
            }
        }
        if tail.is_empty() {
            #[cfg(verus_only)]
            proof! {
                let block = out@.skip(at as int);
                prepend(block, words@, control, literal@, tail@, marker as int, Seq::empty(), marker as int);
                assert(block + Seq::empty() =~= block);
                assert(out@.skip(start as int) =~= out@.take(at as int).skip(start as int) + block);
                assert(encoded(block, words@, marker as int, marker as int));
                assert(encoded(out@.skip(start as int), input@, 0, marker as int));
                assert(out@ =~= old(out)@ + out@.skip(start as int));
            }
            let count = u32::try_from((out.len() - start) / 8).ok()?;
            return Some((count, u32::try_from(marker).ok()?));
        }
        words = tail;
    }
}

#[cfg(verus_only)]
verus! {
    proof fn field_at(s: Seq<u8>, at: int, b: [u8; 4])
        requires 0 <= at, at + 4 <= s.len(), s.subrange(at, at+4) == b@,
        ensures be(s, at) == be(b@, 0),
    {
        assert(s[at] == b@[0]);
        assert(s[at+1] == b@[1]);
        assert(s[at+2] == b@[2]);
        assert(s[at+3] == b@[3]);
    }

    pub(super) open spec fn frame(s: Seq<u8>, words: Seq<u64>) -> bool {
        let count = be(s, 4);
        let end = 8 + 8*count;
        &&& s.len() == end + 4
        &&& be(s, 0) == stream::bits(words)
        &&& 0 < count <= u32::MAX
        &&& be(s, end) < count
        &&& encoded(s.subrange(8, end), words, 0, be(s, end))
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires start == size + 4, start <= old(out)@.len(),
    ensures ret is Some, final(out)@.len() == old(out)@.len() + 4,
        final(out)@.take(size as int) == old(out)@.take(size as int),
        final(out)@.subrange(size as int, start as int) == length@,
        final(out)@.subrange(start as int, old(out)@.len() as int) == old(out)@.skip(start as int),
        final(out)@.skip(old(out)@.len() as int) == trailer@,
))]
#[inline]
fn finish(out: &mut Vec<u8>, size: usize, start: usize, length: [u8; 4], trailer: [u8; 4]) -> Option<()> {
    out.get_mut(size..start)?.copy_from_slice(&length);
    out.extend_from_slice(&trailer);
    #[cfg(verus_only)]
    proof! {
        assert(out@.take(size as int) =~= old(out)@.take(size as int));
        assert(out@.subrange(size as int, start as int) =~= length@);
        assert(out@.subrange(start as int, old(out)@.len() as int) =~= old(out)@.skip(start as int));
        assert(out@.skip(old(out)@.len() as int) =~= trailer@);
    }
    Some(())
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires forall|w: u64| #[trigger] bytes.requires((w,)),
        forall|w: u64, b: [u8; 8]| #[trigger] bytes.ensures((w,), b) ==> value(b@) == w,
        forall|n: u32| #[trigger] field.requires((n,)),
        forall|n: u32, b: [u8; 4]| #[trigger] field.ensures((n,), b) ==> be(b@, 0) == n,
    ensures ret is None ==> final(out)@ == old(out)@,
        final(out)@.len() >= old(out)@.len(),
        ret is Some ==> final(out)@.take(old(out)@.len() as int) == old(out)@,
        exists|w: Seq<u64>| #[trigger] stream::trimmed(input@, w) &&
            (ret is Some <==> stream::bits(w) <= u32::MAX) &&
            (ret is Some ==> frame(final(out)@.skip(old(out)@.len() as int), w) &&
                final(out)@.len() - old(out)@.len() <= 20 + 16 * w.len()),
))]
#[inline]
pub(super) fn write(
    out: &mut Vec<u8>,
    input: &[u64],
    field: impl Fn(u32) -> [u8; 4],
    bytes: impl Fn(u64) -> [u8; 8],
) -> Option<()> {
    let words = stream::trim(input);
    let bits = stream::length(words)?;
    let header = field(bits);
    let [a, b, c, d] = header;
    out.extend_from_slice(&[a, b, c, d, 0, 0, 0, 0]);
    let start = out.len();
    let size = start - 4;
    let (count, last) = body(out, words, bytes)?;
    let length = field(count);
    let trailer = field(last);
    finish(out, size, start, length, trailer)?;
    #[cfg(verus_only)]
    proof! {
        let s = out@.skip(old(out)@.len() as int);
        let end = 8 + 8 * count as int;
        assert(header@ =~= seq![a, b, c, d]);
        assert(out@.take(size as int) =~= old(out)@ + header@);
        assert(s.subrange(0, 4) =~= out@.take(size as int).skip(old(out)@.len() as int));
        assert(s.subrange(0, 4) =~= header@);
        assert(s.subrange(4, 8) =~= length@);
        assert(s.subrange(end, end+4) =~= trailer@);
        field_at(s, 0, header);
        field_at(s, 4, length);
        field_at(s, end, trailer);
        assert(s.subrange(8, end) =~= out@.subrange(start as int, out@.len() - 4));
        assert(encoded(s.subrange(8, end), words@, 0, last as int));
        assert(frame(s, words@));
    }
    Some(())
}
