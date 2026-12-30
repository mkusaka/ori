//! Read one bounded EWAH frame, leaving the next bitmap in the input.
use super::{expand, frame};
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(verus_only)]
verus! {
    // Defined only for complete groups. Frame and expansion checks decide validity.
    pub(super) open spec fn unpack(bytes: Seq<u8>) -> Seq<u64>
        decreases bytes.len(),
    {
        if bytes.len() < 8 { Seq::empty() } else {
            let control = expand::value(bytes.take(8));
            let run = ((control >> 1) & 0xffff_ffff) as nat;
            let count = (control >> 33) as nat;
            let size = 8 + 8 * count as int;
            let fill = if control & 1 == 0 { 0u64 } else { u64::MAX };
            if size > bytes.len() { Seq::empty() } else {
                Seq::new(run, |_: int| fill) +
                Seq::new(count, |i: int| expand::value(bytes.subrange(8 + 8*i, 16 + 8*i))) +
                unpack(bytes.skip(size))
            }
        }
    }

    proof fn word<F: Fn(&[u8]) -> Option<u64>>(read: F, bytes: Seq<u8>, w: u64)
        requires expand::exact(read), bytes.len() == 8, expand::decoded(read, bytes, w),
        ensures expand::value(bytes) == w,
    {
        let s = choose|s: &[u8]| s@ == bytes && #[trigger] read.ensures((s,), Some(w));
        assert(s@.len() == 8);
    }

    proof fn group<F: Fn(&[u8]) -> Option<u64>>(read: F, input: Seq<u8>, start: int, end: int,
        control: u64, prior: Seq<u64>, prev: int, out: Seq<u64>)
        requires expand::exact(read), 0 <= start < end <= input.len(),
            expand::block(read, input, start, end, control, prior, prev, out),
        ensures prior + unpack(input.skip(start)) == out + unpack(input.skip(end)),
    {
        let bytes = input.skip(start);
        let run = ((control >> 1) & 0xffff_ffff) as nat;
        let count = (control >> 33) as nat;
        let size = 8 + 8 * count as int;
        let fill = if control & 1 == 0 { 0u64 } else { u64::MAX };
        let runs = Seq::new(run, |_: int| fill);
        let literals = Seq::new(count, |i: int| expand::value(bytes.subrange(8 + 8*i, 16 + 8*i)));
        word(read, input.subrange(start, start+8), control);
        assert(bytes.take(8) =~= input.subrange(start, start+8));
        assert(bytes.skip(size) =~= input.skip(end));
        let payload = input.subrange(start+8, end);
        let base = prior.len() + run;
        assert forall|i: int| 0 <= i < out.len() implies #[trigger] out[i] == (prior + runs + literals)[i] by {
            if i < prior.len() {
                assert(out.take(prior.len() as int)[i] == prior[i]);
            } else if i >= base {
                let j = i - base;
                assert(0 <= j < count);
                let chunk = payload.subrange(8*j, 8*j+8);
                assert(expand::decoded(read, chunk, out[base + j]));
                word(read, chunk, out[i]);
                assert(chunk =~= bytes.subrange(8+8*j, 16+8*j));
            }
        }
        assert(out =~= prior + runs + literals);
        assert(prior + unpack(bytes) =~= out + unpack(input.skip(end)));
    }

    // Induct backwards over the production loop's consumed prefix, keeping
    // the unconsumed suffix at the right of the equation.
    proof fn prefix<F: Fn(&[u8]) -> Option<u64>>(read: F, input: Seq<u8>, used: int,
        out: Seq<u64>, position: int)
        requires expand::exact(read), 0 <= used <= input.len(),
            expand::stream(read, input, used, out, position),
        ensures unpack(input) == out + unpack(input.skip(used)),
        decreases used,
    {
        if used == 0 {
            assert(input.skip(0) =~= input);
            assert(out + unpack(input) =~= unpack(input));
        } else {
            let start = 8 * position;
            let (control, prior, prev) = choose|c: u64, p: Seq<u64>, i: int|
                #[trigger] expand::block(read, input, start, used, c, p, i, out) &&
                expand::stream(read, input, start, p, i);
            prefix(read, input, start, prior, prev);
            group(read, input, start, used, control, prior, prev, out);
        }
    }

    pub(super) open spec fn end(s: Seq<u8>) -> int { 8 + 8 * frame::be(s, 4) }

    pub(super) open spec fn consumed(s: Seq<u8>, limit: usize) -> int {
        if s.len() < 4 { 0 } else if s.len() < 8 { 4 }
        else if frame::be(s, 0) > limit || end(s) > s.len() { 8 }
        else if frame::be(s, 4) == 0 || end(s) + 4 > s.len() { end(s) }
        else { end(s) + 4 }
    }

    pub(super) open spec fn accepted(s: Seq<u8>, limit: usize) -> bool {
        frame::valid(s, limit) && expand::fits(s.subrange(8, end(s)), Seq::empty(), 0, 0,
            frame::be(s, 0) as usize, frame::be(s, end(s)) as usize)
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires (*old(data))@.len() <= usize::MAX,
        forall|b: [u8; 4]| #[trigger] trailer.requires((b,)),
        forall|b: [u8; 4], n: u32| #[trigger] trailer.ensures((b,), n) ==> frame::be(b@, 0) == n,
        forall|s: &[u8]| s@.len() == 8 ==> #[trigger] read.requires((s,)),
        expand::exact(read),
    ensures ({
        let s = (*old(data))@;
        &&& (ret is Some <==> accepted(s, limit))
        &&& (*final(data))@ == s.skip(consumed(s, limit))
        &&& frame::valid(s, limit) ==> (*final(data))@ == s.skip(end(s) + 4)
        &&& ret is Some ==> (ret->Some_0)@ == unpack(s.subrange(8, end(s)))
    }),
))]
#[inline]
pub(super) fn bitmap(
    data: &mut &[u8],
    limit: usize,
    trailer: impl Fn([u8; 4]) -> u32,
    read: impl Fn(&[u8]) -> Option<u64>,
) -> Option<Vec<u64>> {
    let frame::Frame { bits, words, encoded, last } = frame::read(data, limit)?;
    let position = trailer(last) as usize;
    #[cfg(verus_only)]
    proof! {
        let s = (*old(data))@;
        let at = end(s);
        assert(last@[0] == s[at]);
        assert(last@[1] == s[at+1]);
        assert(last@[2] == s[at+2]);
        assert(last@[3] == s[at+3]);
        assert(position == frame::be(s, at));
    }
    let out = expand::expand(encoded, words, bits, position, read)?;
    #[cfg(verus_only)]
    proof! {
        prefix(read, encoded@, encoded@.len() as int, out@, position as int);
        assert(out@ + unpack(encoded@.skip(encoded@.len() as int)) =~= out@);
    }
    Some(out)
}
