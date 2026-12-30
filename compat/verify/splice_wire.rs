//! F118: read a splice's actual FSMN bytes using the output count.
use super::{expand, frame, fsmn, membership, monitor, plan, slot, splice_monitor, splice_records, splice_table, stream, unique};
use plan::Piece;
use splice_monitor::{expected, placed, ready};
use vstd::prelude::*;

verus! {
spec fn minimal(w: Seq<u64>) -> bool {
    let n = stream::bits(w);
    &&& n == 0 <==> w.len() == 0
    &&& n > 0 ==> slot::present(w, (n-1) as usize)
    &&& forall|q: usize| q >= n ==> !#[trigger] slot::present(w, q)
}

proof fn tail(words: Seq<u64>, i: int, top: int)
    requires 0 <= i == words.len() - 1, stream::high(words[i], top),
    ensures forall|q: usize| q >= i * 64 + top ==> !#[trigger] slot::present(words, q),
{
    assert forall|q: usize| q >= i * 64 + top implies !#[trigger] slot::present(words, q) by {
        if q / 64 == i {
            let b = q % 64;
            let t = top as usize;
            let w = words[i];
            assert(w & (1u64 << b) == 0) by (bit_vector) requires t <= b < 64, w >> t == 0;
        }
    }
}

// A word-count bound alone would allow a set padding bit in the last
// word. Locate the highest set bit before assuming a u32 length exists.
fn bounded(dirty: &[u64], count: u32)
    requires ready(dirty@, count as int),
    ensures forall|w: Seq<u64>| #[trigger] stream::trimmed(dirty@, w) ==>
        stream::bits(w) <= count && minimal(w),
{
    let words = stream::trim(dirty);
    if words.len() > 0 {
        let last = words[words.len() - 1];
        let zeros = last.leading_zeros();
        proof {
            let i = words.len() as int - 1;
            let top = 64 - zeros;
            assert(stream::high(last, top));
            let k = (top - 1) as usize;
            assert(last & (1u64 << k) != 0) by (bit_vector) requires k < 64, (last >> k) & 1 != 0;
            let q = i * 64 + k;
            assert(q <= u32::MAX);
            assert(q / 64 == i && q % 64 == k);
            assert(slot::present(words@, q as usize));
            membership(dirty@, words@, q as usize);
            assert(q < count);
            assert(stream::bits(words@) == q + 1);
            tail(words@, i, top);
        }
    }
    proof {
        assert(minimal(words@));
        assert forall|w: Seq<u64>| #[trigger] stream::trimmed(dirty@, w) implies
            stream::bits(w) <= count && minimal(w) by {
            unique(dirty@, words@, w);
        }
    }
}

proof fn restored(input: Seq<u64>, dirty: Seq<u64>, decoded: Seq<u64>, p: Piece<bool>)
    requires placed(input, dirty, p), stream::trimmed(dirty, decoded),
    ensures placed(input, decoded, p),
{
    assert forall|q: usize| p.first <= q < p.first + plan::width(p.source) implies
        #[trigger] slot::present(decoded, q) == expected(input, p.source, q - p.first) by {
        membership(dirty, decoded, q);
    }
}

// Keep F120's arbitrary-byte framing case independent of pair generation.
#[derive(Clone, Copy)]
enum Table<'a> {
    Supplied(&'a [u8]),
    Generate { offsets: &'a [u32], caps: &'a [usize], requested: usize },
}

spec fn admissible(table: Table, pieces: Seq<Piece<bool>>, count: usize, at_cut: bool) -> bool {
    match table {
        Table::Supplied(data) => data.len() + 4 <= u32::MAX && (data.len() == 0 || at_cut),
        Table::Generate { offsets, caps, .. } => at_cut && splice_records::inputs(pieces, count, offsets@, caps@),
    }
}

spec fn oversized(table: Table, records: Seq<u8>) -> bool {
    match table {
        Table::Generate { offsets, requested, .. } =>
            splice_records::complete(offsets@, requested, records) && records.len() + 4 > u32::MAX,
        _ => false,
    }
}

// The first record occupies the extension prefix up to the monitor.
spec fn emitted(before: Seq<u8>, cut: usize, offsets: Seq<u32>, requested: usize) -> bool {
    let s = before.skip(cut as int);
    &&& splice_table::leading(s)
    &&& 8 + super::sections::length(s) == s.len()
    &&& s.len() > 12
    &&& super::table::be(s, 8) == 1
    &&& splice_records::complete(offsets, requested, s.skip(12))
}

proof fn written(before: Seq<u8>, cut: usize, data: Seq<u8>, offsets: Seq<u32>, requested: usize)
    requires data.len() > 0, before.len() == cut + 12 + data.len(),
        before.subrange(cut as int, cut + 4) == seq![b'I', b'E', b'O', b'T'],
        super::stat_words::be(before, cut + 4) == data.len() + 4,
        super::stat_words::be(before, cut + 8) == 1,
        before.skip(cut + 12) == data, splice_records::complete(offsets, requested, data),
    ensures emitted(before, cut, offsets, requested),
{
    let s = before.skip(cut as int);
    assert(super::sections::tag(s) == [b'I', b'E', b'O', b'T']);
    assert(s.skip(12) =~= data);
}

fn readback(index: Option<&[u8]>, offsets: &[u32], observed: &[u32], requested: usize,
    Ghost(before): Ghost<Seq<u8>>, cut: usize) -> (answer: Option<Vec<usize>>)
    requires offsets.len() == observed.len() <= u32::MAX, offsets.len() > 1, requested > 1,
        emitted(before, cut, offsets@, requested), splice_table::selected(before, cut, index),
    ensures super::splice_restarts::recovered(offsets@, observed@, requested, answer),
{
    let payload = index.unwrap();
    proof {
        let s = before.skip(cut as int);
        assert(payload@ =~= s.skip(8));
        assert(payload@.skip(4) =~= s.skip(12));
        assert(super::table::be(payload@, 0) == 1);
    }
    super::splice_restarts::read(payload, offsets, observed, requested)
}

fn persist(pieces: &[Piece<bool>], count: u32, input: &[u64], mut out: Vec<u8>, token: &[u8],
    around: splice_table::Around, table: Table,
    field: impl Fn(u32) -> [u8; 4] + Copy, bytes: impl Fn(u64) -> [u8; 8],
    find: impl Fn(&[u8]) -> Option<usize>, trailer: impl Fn([u8; 4]) -> u32,
    read: impl Fn(&[u8]) -> Option<u64>) -> (result: Result<Vec<u64>, Vec<u8>>)
    requires plan::valid(pieces@, count as usize), splice_table::valid(out@, around),
        admissible(table, pieces@, count as usize, around.cut == out.len()),
        token.len() <= 65535, forall|i: int| 0 <= i < token.len() ==> #[trigger] token@[i] != 0,
        forall|w: u64| #[trigger] bytes.requires((w,)),
        forall|w: u64, b: [u8; 8]| #[trigger] bytes.ensures((w,), b) ==> expand::value(b@) == w,
        forall|n: u32| #[trigger] field.requires((n,)),
        forall|n: u32, b: [u8; 4]| #[trigger] field.ensures((n,), b) ==> frame::be(b@, 0) == n,
        forall|b: [u8; 4]| #[trigger] trailer.requires((b,)),
        forall|b: [u8; 4], n: u32| #[trigger] trailer.ensures((b,), n) ==> frame::be(b@, 0) == n,
        forall|s: &[u8]| s@.len() == 8 ==> #[trigger] read.requires((s,)), expand::exact(read), fsmn::search(find),
    ensures match result {
        Err(data) => oversized(table, data@),
        Ok(rows) => {
            &&& forall|j: int| 0 <= j < pieces.len() ==> #[trigger] placed(input@, rows@, pieces@[j])
            &&& forall|q: usize| q >= count ==> !#[trigger] slot::present(rows@, q)
            &&& rows.len() == 0 || rows@.last() != 0
            &&& stream::bits(rows@) <= count && minimal(rows@)
        },
    },
{
    let dirty = splice_monitor::remap(pieces, count as usize, input);
    bounded(&dirty, count);
    match table {
        Table::Supplied(data) => super::splice_offsets::blocks(&mut out, data, around),
        Table::Generate { offsets, caps, requested } => {
            let data = splice_records::build(pieces, count as usize, offsets, caps, requested);
            if data.len() > (u32::MAX - 4) as usize { return Err(data); }
            super::splice_offsets::blocks(&mut out, &data, around);
            if !data.is_empty() {
                proof { written(out@, around.cut, data@, offsets@, requested); }
            }
        },
    }
    let ghost before = out@;
    let out = &mut out;
    let (decoded, index) = monitor(out, token, &dirty, count as usize, around, field, bytes, find, trailer, read);
    if let Table::Generate { offsets, requested, .. } = table {
        if count > 1 && requested > 1 {
            let starts = readback(index, offsets, offsets, requested, Ghost(before), around.cut);
            assert(starts is Some);
        } else {
            proof { reveal(splice_table::choice); }
            assert(before.len() == around.cut);
            assert(super::metadata::view(index) == splice_table::restart(around.tail@));
            assert(index is None <==> splice_table::restart(around.tail@) is None);
        }
    }
    proof {
        assert forall|j: int| 0 <= j < pieces.len() implies #[trigger] placed(input@, decoded@, pieces@[j]) by {
            restored(input@, dirty@, decoded@, pieces@[j]);
        }
        assert forall|q: usize| q >= count implies !#[trigger] slot::present(decoded@, q) by {
            membership(dirty@, decoded@, q);
        }
    }
    Ok(decoded)
}
}
