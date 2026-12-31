//! F134–135: frame the actual mixed-row records and finish the append.
use super::{compressed, expanded_rows::{Entry, clean}, output, records,
    restart_rows::{history, preserve, prior, replay}, splice_records::{advance, boundary, built, chain, complete},
    splice_restarts, stat_words, table};
use vstd::prelude::*;

verus! {

// The writer records a whole block at its first row. The history advances
// one decoded field at a time, even inside a long raw copy.
proof fn blocks(rows: Seq<Entry>, empty: &[u8], width: usize, origin: usize, bytes: Seq<u8>,
    end: int, marks: Seq<u32>, data: Seq<u8>, all: Seq<u32>)
    requires history(rows, empty, width, origin, bytes, end, marks, data),
        marks.len() <= all.len() == rows.len() <= u32::MAX, all.take(marks.len() as int) == marks,
    ensures built(all, width, data, marks.len() as int),
    decreases marks.len(),
{
    reveal_with_fuel(history, 2);
    if marks.len() == 0 {
        reveal(chain);
        if width > 0 { vstd::arithmetic::div_mod::lemma_small_mod(0, width as nat); }
        return;
    }
    let i = marks.len()-1;
    let before = prior(data, width, i);
    assert(all.take(i) =~= marks.drop_last());
    blocks(rows, empty, width, origin, bytes, origin + marks[i], marks.drop_last(), before, all);
    assert(all[i] == marks[i]);
    advance(all, width, i as usize, 1, before, data);
}

pub(super) open spec fn schedule(count: usize, requested: usize, width: usize) -> bool {
    let blocks = if requested < count { requested as int } else { count as int };
    &&& (width == 0) == (count <= 1 || requested <= 1)
    &&& width > 0 ==> width == (count - 1) / blocks + 1
}

// The payload starts eight bytes into the suffix returned by row replay.
fn inspect(tail: &[u8], marks: &[u32], observed: &[u32], data: &[u8], requested: usize, extensions: &[u8],
    decode: impl Fn([u8; 4]) -> u32)
    requires forall|a: [u8; 4]| #[trigger] decode.requires((a,)),
        forall|a: [u8; 4], v: u32| #[trigger] decode.ensures((a,), v) ==> v == stat_words::be(a@, 0),
        observed@ == marks@, marks.len() <= u32::MAX, marks.len() > 1, requested > 1,
        complete(marks@, requested, data@), data.len() > 0,
        tail.len() == 12 + data.len() + extensions.len(),
        table::be(tail@, 4) == data.len()+4, table::be(tail@, 8) == 1,
        tail@.subrange(12, 12 + data.len()) == data@,
        tail@.skip(12 + data.len()) == extensions@,
{
    let len = decode([tail[4], tail[5], tail[6], tail[7]]) as usize;
    assert(len == data.len()+4);
    let payload = &tail[8..8+len];
    assert(payload@.skip(4) =~= data@);
    assert(table::be(payload@, 0) == 1);
    let recovered = splice_restarts::read(payload, marks, observed, requested);
    assert(recovered is Some);
    assert(tail@.skip(8+len) == extensions@);
}

pub(super) enum Failure { Offset, Table, Late(usize) }

pub(super) fn seal(out: &mut Vec<u8>, origin: usize, rows: &[Entry], empty: &[u8], width: usize,
    requested: usize, marks: &[u32], pairs: &[u8], extensions: &[u8], late: Result<(), usize>,
    decode: impl Fn([u8; 4]) -> u32 + Copy, find: impl Fn(&[u8]) -> Option<usize> + Copy)
    -> (result: Result<(), Failure>)
    requires origin + 12 <= old(out).len(), marks.len() == rows.len() <= u32::MAX,
        schedule(rows.len(), requested, width), clean(rows@),
        history(rows@, empty, width, origin, old(out)@, old(out).len() as int, marks@, pairs@),
        forall|i: int| 0 <= i < rows.len() ==> #[trigger] rows@[i].stage <= 3,
        forall|a: [u8; 4]| #[trigger] decode.requires((a,)),
        forall|a: [u8; 4], v: u32| #[trigger] decode.ensures((a,), v) ==> v == stat_words::be(a@, 0),
        forall|s: &[u8]| #[trigger] find.requires((s,)),
        forall|s: &[u8], v: Option<usize>| #[trigger] find.ensures((s,), v) ==> compressed::first(s@, v),
    ensures old(out).len() <= final(out).len(), final(out)@.take(old(out).len() as int) == old(out)@,
        result == if pairs.len()+4 > u32::MAX { Err(Failure::Table) }
            else { match late { Ok(()) => Ok(()), Err(e) => Err(Failure::Late(e)) } },
        result is Ok ==> final(out)@.skip(final(out).len()-extensions.len()) == extensions@,
{
    let last = out.len();
    proof {
        assert(marks@.take(marks.len() as int) =~= marks@);
        blocks(rows@, empty, width, origin, out@, last as int, marks@, pairs@, marks@);
        if width > 0 {
            assert(boundary(width, rows.len() as int, rows.len() as int) == rows.len());
            reveal_with_fuel(chain, 2);
            assert(pairs.len() >= 8);
        }
        assert(complete(marks@, requested, pairs@));
    }
    let written = records::write(pairs, out);
    let ghost framed = out@;
    if written.is_some() { out.extend_from_slice(extensions); }
    assert(out@.take(last as int) =~= old(out)@);
    proof { preserve(rows@, empty, width, origin, old(out)@, last as int, marks@, pairs@, out@); }
    let mut observed = Vec::new();
    let tail = replay(out, rows, rows.len(), empty, origin, width, Ghost(last as int),
        Ghost(marks@), Ghost(pairs@), &mut observed, decode, find);
    if written.is_none() { return Err(Failure::Table); }
    assert(tail@.skip(framed.len()-last) =~= extensions@);
    if pairs.is_empty() {
        assert(tail@ =~= extensions@);
    } else {
        assert(tail@.take(4) =~= seq![b'I', b'E', b'O', b'T']);
        assert(tail@.subrange(12, 12+pairs.len()) =~= framed.skip(last+12));
        inspect(tail, marks, &observed, pairs, requested, extensions, decode);
    }
    assert(out@.skip(framed.len() as int) =~= extensions@);
    match late { Ok(()) => Ok(()), Err(e) => Err(Failure::Late(e)) }
}

// No failure may publish a partial offset vector or discard a caller byte.
pub(super) fn finish(out: &mut Vec<u8>, origin: usize, marks: Vec<u32>, status: Result<(), Failure>)
    -> (r: Result<Vec<u32>, Failure>)
    requires origin <= old(out).len(),
    ensures match status {
        Ok(()) => r == Ok(marks) && final(out)@ == old(out)@,
        Err(e) => r == Err(e) && final(out)@ == old(out)@.take(origin as int),
    },
{
    output::finish(out, origin, status)?;
    Ok(marks)
}
}
