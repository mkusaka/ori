//! F120: derive framing for the acceleration records around the monitor.
use super::{eoie, eoie_headers::{headers, stream}, records, sections, stat_words};
use super::splice_table::{Around, framed, neighbors, suffix, valid};
use vstd::prelude::*;

verus! {

pub(super) fn blocks(out: &mut Vec<u8>, data: &[u8], a: Around)
    requires valid(old(out)@, a), data.len() + 4 <= u32::MAX,
        data.len() > 0 ==> a.cut == old(out)@.len(),
    ensures valid(final(out)@, a),
        final(out)@.take(old(out)@.len() as int) == old(out)@,
        data.len() == 0 ==> final(out)@ == old(out)@,
        data.len() > 0 ==> final(out)@.len() == a.cut + 12 + data.len() &&
            final(out)@.subrange(a.cut as int, a.cut + 4) == seq![b'I', b'E', b'O', b'T'] &&
            stat_words::be(final(out)@, a.cut + 4) == data.len() + 4 &&
            final(out)@.skip(a.cut + 12) == data@ &&
            stat_words::be(final(out)@, a.cut + 8) == 1,
{
    records::write(data, out).unwrap();
    proof {
        if data.len() > 0 {
            let s = out@.skip(a.cut as int);
            assert(sections::tag(s) == [b'I', b'E', b'O', b'T']);
            assert(sections::length(s) == data.len() + 4);
            reveal_with_fuel(neighbors, 2);
            assert(neighbors(s));
        } else {
            assert(out@.take(old(out)@.len() as int) =~= old(out)@);
        }
    }
}

pub(super) proof fn join(s: Seq<u8>, tail: Seq<u8>)
    requires neighbors(s), eoie::complete(tail),
    ensures eoie::complete(s + tail), headers(s + tail) == headers(s) + headers(tail),
        neighbors(tail) ==> neighbors(s + tail),
    decreases s.len(),
{
    reveal_with_fuel(headers, 2);
    reveal_with_fuel(eoie::complete, 2);
    reveal_with_fuel(neighbors, 2);
    if s.len() == 0 {
        assert(s + tail =~= tail);
        assert(headers(s) + headers(tail) =~= headers(tail));
    } else {
        let n = eoie::span(s);
        assert(n == 8 + sections::length(s));
        assert(eoie::span(s + tail) == n);
        assert(sections::tag(s + tail) == sections::tag(s));
        assert((s + tail).take(8) =~= s.take(8));
        assert((s + tail).skip(n) =~= s.skip(n) + tail);
        join(s.skip(n), tail);
        assert(headers(s + tail) =~= headers(s) + headers(tail));
    }
}

// The empty sparse marker contributes a header but no payload.
proof fn after(t: Seq<u8>, sparse: bool, last: Seq<u8>)
    requires suffix(t, sparse), neighbors(last), eoie::complete(last),
    ensures suffix(t + last, sparse), eoie::complete(t + last),
{
    if sparse {
        join(t.skip(8), last);
        assert(sections::tag(t + last) == sections::tag(t));
        assert(eoie::span(t + last) == 8);
        assert((t + last).skip(8) =~= t.skip(8) + last);
    } else { join(t, last); }
}

proof fn covered(prefix: Seq<u8>, wire: Seq<u8>, tail: Seq<u8>, sparse: bool)
    requires neighbors(prefix), framed(wire), suffix(tail, sparse),
    ensures eoie::complete(prefix + wire + tail),
        headers(prefix + wire + tail) == headers(prefix) + wire.take(8) + headers(tail),
{
    after(tail, sparse, Seq::empty());
    assert(tail + Seq::empty() =~= tail);
    assert(eoie::span(wire + tail) == wire.len());
    assert((wire + tail).take(8) =~= wire.take(8));
    assert((wire + tail).skip(wire.len() as int) =~= tail);
    assert(eoie::complete(wire + tail));
    join(prefix, wire + tail);
    assert(prefix + wire + tail =~= prefix + (wire + tail));
    assert(headers(prefix + wire + tail) =~= headers(prefix) + wire.take(8) + headers(tail));
}

fn append(out: &mut Vec<u8>, cut: usize, digest: &[u8])
    requires cut <= old(out)@.len(), cut <= u32::MAX, digest.len() + 4 <= u32::MAX,
    ensures ({
        let end = old(out)@.len() as int;
        let last = final(out)@.skip(end);
        &&& final(out)@.take(end) == old(out)@
        &&& final(out)@.len() == end + 12 + digest.len()
        &&& stat_words::be(final(out)@, end + 8) == cut
        &&& final(out)@.skip(end + 12) == digest@
        &&& neighbors(last) && eoie::complete(last)
        &&& super::splice_table::restart(last) is None
    }),
{
    let end = out.len();
    eoie::write(out, 0, cut, digest).unwrap();
    proof {
        let last = out@.skip(end as int);
        assert(sections::tag(last) == [b'E', b'O', b'I', b'E']);
        assert(sections::length(last) == digest.len() + 4);
        reveal_with_fuel(super::retained_rows::find, 3);
        reveal_with_fuel(neighbors, 2);
        reveal_with_fuel(eoie::complete, 2);
    }
}

pub(super) fn seal(out: &mut Vec<u8>, base: usize, a: Around, digest: &[u8])
    requires base <= old(out)@.len(), valid(old(out)@.take(base as int), a),
        framed(old(out)@.skip(base as int)), a.digest == Some(digest),
    ensures final(out)@.len() == old(out)@.len() + a.tail.len() + 12 + digest.len(),
        final(out)@.take(old(out)@.len() as int) == old(out)@,
        suffix(final(out)@.skip(old(out)@.len() as int), a.sparse),
        super::splice_table::restart(final(out)@.skip(old(out)@.len() as int)) ==
            super::splice_table::restart(a.tail@),
        stat_words::be(final(out)@, old(out)@.len() + a.tail.len() + 8) == a.cut,
        final(out)@.skip(old(out)@.len() + a.tail.len() + 12) == digest@,
{
    let ghost prefix = out@.take(base as int).skip(a.cut as int);
    let ghost wire = out@.skip(base as int);
    out.extend_from_slice(a.tail);
    assert(out@ =~= old(out)@ + a.tail@);
    let end = out.len();
    let (_, input) = out.as_slice().split_at(a.cut);
    proof {
        covered(prefix, wire, a.tail@, a.sparse);
        assert(input@ =~= prefix + wire + a.tail@);
    }
    let scanned = stream(input).unwrap();
    assert(scanned@ == headers(prefix) + wire.take(8) + headers(a.tail@));
    append(out, a.cut, digest);
    proof {
        let last = out@.skip(end as int);
        after(a.tail@, a.sparse, last);
        after(a.tail@, a.sparse, Seq::empty());
        assert(a.tail@ + Seq::empty() =~= a.tail@);
        super::splice_table::concatenate(a.tail@, last);
        assert(out@.take(end as int) == old(out)@ + a.tail@);
        assert(out@ =~= out@.take(end as int) + last);
        assert((old(out)@ + a.tail@) + last =~= old(out)@ + (a.tail@ + last));
        assert(out@.skip(old(out)@.len() as int) =~= a.tail@ + last);
        assert(out@.take(old(out)@.len() as int) =~= old(out)@);
    }
}
}
