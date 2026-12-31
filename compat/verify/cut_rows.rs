//! F132: compare the visited and replayed v4 rows with edits in source coordinates.
use super::{compressed, cut_order::{ordered, untouched}, cuts::{self, Cut, Prefix}, expanded_rows::Entry,
    mixed_rows::{self, allowed, placed, projected, readable}, plan::{self, Piece, Source},
    raw_selection::source, stat_words};
use vstd::prelude::*;

verus! {

// This description uses only input rows and cuts. A smudge is eligible
// exactly when no earlier range covered its original slot.
spec fn keep<'a>(rows: Seq<Entry<'a>>, done: Seq<Entry<'a>>, from: usize, end: usize) -> Seq<Entry<'a>> {
    if from < end { done + rows.subrange(from as int, end as int) } else { done }
}

spec fn edited<'a>(rows: Seq<Entry<'a>>, edits: Seq<Cut<Entry<'a>>>, n: int) -> (Seq<Entry<'a>>, usize)
    decreases n,
{
    if n <= 0 { (Seq::empty(), 0) }
    else {
        let (done, from) = edited(rows, edits, n-1);
        let c = edits[n-1];
        let prefix = keep(rows, done, from, c.range.start);
        let after = if c.range.end > from { c.range.end } else { from };
        let append = !c.smudge || untouched(edits, n-1, c.range.start);
        match c.entry {
            Some(e) if append => (prefix.push(e), after),
            _ => (prefix, after),
        }
    }
}

spec fn expected<'a>(rows: Seq<Entry<'a>>, edits: Seq<Cut<Entry<'a>>>) -> Seq<Entry<'a>> {
    let (done, from) = edited(rows, edits, edits.len() as int);
    keep(rows, done, from, rows.len() as usize)
}

// Beyond the latest start, the high-water mark describes exactly which
// original slots have already been covered, including overlapping cuts.
proof fn frontier<T>(edits: Seq<Cut<T>>, len: usize, n: int, slot: usize)
    requires ordered(edits, len), 0 <= n <= edits.len(),
        n > 0 ==> edits[n-1].range.start <= slot,
    ensures untouched(edits, n, slot) == (cuts::prefix(edits, n).2 <= slot),
    decreases n,
{
    if n > 0 {
        let c = edits[n-1];
        assert(c.range.start <= c.range.end <= len);
        frontier(edits, len, n-1, slot);
        let p = cuts::prefix(edits, n-1);
        if c.smudge && c.range.start < p.2 { assert(c.range.end <= p.2); }
    }
}

spec fn flat<'a>(rows: Seq<Entry<'a>>, pieces: Seq<Piece<Entry<'a>>>) -> Seq<Entry<'a>>
    decreases pieces.len(),
{
    if pieces.len() == 0 { Seq::empty() }
    else {
        let before = flat(rows, pieces.drop_last());
        match pieces.last().source {
            Source::Raw(r) => before + rows.subrange(r.start as int, r.end as int),
            Source::Changed(e) => before.push(e),
        }
    }
}

spec fn represents(rows: Seq<Entry>, pieces: Seq<Piece<Entry>>, image: Seq<Entry>) -> bool {
    &&& flat(rows, pieces) == image
    &&& forall|j: int| 0 <= j < pieces.len() ==> #[trigger] allowed(rows, pieces[j].source)
}

proof fn add(rows: Seq<Entry>, pieces: Seq<Piece<Entry>>, image: Seq<Entry>, p: Piece<Entry>)
    requires represents(rows, pieces, image), allowed(rows, p.source),
    ensures represents(rows, pieces.push(p), match p.source {
        Source::Raw(r) => image + rows.subrange(r.start as int, r.end as int),
        Source::Changed(e) => image.push(e),
    }),
{
    assert(pieces.push(p).drop_last() =~= pieces);
    assert forall|j: int| 0 <= j < pieces.push(p).len() implies
        #[trigger] allowed(rows, pieces.push(p)[j].source) by {
        if j < pieces.len() { assert(pieces.push(p)[j] == pieces[j]); }
    }
}

proof fn gap(rows: Seq<Entry>, p: Prefix<Entry>, done: Seq<Entry>, end: usize)
    requires represents(rows, p.0, done), done.len() == p.1, end <= rows.len(),
    ensures represents(rows, cuts::gap(p, end).0, keep(rows, done, p.2, end)),
        cuts::gap(p, end).1 == keep(rows, done, p.2, end).len(),
{
    if p.2 < end {
        add(rows, p.0, done, Piece { first: p.1 as usize, source: Source::Raw(p.2..end) });
    }
}

spec fn inputs(rows: Seq<Entry>, edits: Seq<Cut<Entry>>) -> bool {
    &&& rows.len() + edits.len() <= usize::MAX
    &&& ordered(edits, rows.len() as usize)
    &&& forall|i: int| 0 <= i < rows.len() ==> #[trigger] readable(rows[i])
    &&& forall|i: int| 0 <= i < edits.len() ==> match (#[trigger] edits[i]).entry {
        Some(e) => readable(e), None => true,
    }
}

proof fn compile(rows: Seq<Entry>, edits: Seq<Cut<Entry>>, n: int)
    requires inputs(rows, edits), 0 <= n <= edits.len(),
    ensures ({
        let p = cuts::prefix(edits, n);
        let (done, from) = edited(rows, edits, n);
        &&& p.2 == from <= rows.len()
        &&& p.1 == done.len()
        &&& represents(rows, p.0, done)
    }),
    decreases n,
{
    if n == 0 { return; }
    compile(rows, edits, n-1);
    let p = cuts::prefix(edits, n-1);
    let c = edits[n-1];
    let (done, from) = edited(rows, edits, n-1);
    frontier(edits, rows.len() as usize, n-1, c.range.start);
    if c.smudge && c.range.start < from {
        assert(c.range.end <= from);
        return;
    }
    gap(rows, p, done, c.range.start);
    let q = cuts::gap(p, c.range.start);
    if let Some(e) = c.entry {
        add(rows, q.0, keep(rows, done, from, c.range.start),
            Piece { first: q.1 as usize, source: Source::Changed(e) });
    }
}

// Placement is measured at the production visitor's output coordinates.
proof fn agree(rows: Seq<Entry>, pieces: Seq<Piece<Entry>>, image: Seq<Entry>, n: int)
    requires plan::valid(pieces, image.len() as usize), image.len() <= u32::MAX,
        projected(rows, pieces, image, pieces.len() as int), 0 <= n <= pieces.len(),
    ensures flat(rows, pieces.take(n)) == image.take(if n == pieces.len() { image.len() as int }
        else { pieces[n].first as int }),
    decreases n,
{
    if n == 0 {
        if pieces.len() > 0 { assert(plan::cell(pieces, image.len() as usize, 0)); }
        assert(image.take(0) =~= Seq::empty());
        return;
    }
    agree(rows, pieces, image, n-1);
    let p = pieces[n-1];
    assert(plan::cell(pieces, image.len() as usize, n-1));
    assert(placed(rows, image, p));
    assert(pieces.take(n).drop_last() =~= pieces.take(n-1));
    assert(pieces.take(n).last() == p);
    let first = p.first as int;
    let end = first + plan::width(p.source);
    match p.source {
        Source::Raw(_) => assert(image.take(end) =~= image.take(first) + image.subrange(first, end)),
        Source::Changed(e) => assert(image.take(end) =~= image.take(first).push(e)),
    }
}

fn check<'a>(bytes: &[u8], rows: &[Entry<'a>], offsets: &[u32], cut: usize, old_starts: &[usize],
    empty: &'a [u8], edits: &[Cut<Entry<'a>>], requested: usize, out: &mut Vec<u8>,
    header: &[u8], extensions: &[u8], late: Result<(), usize>,
    extended: impl Fn(&Source<Entry<'a>>) -> bool,
    decode: impl Fn([u8; 4]) -> u32 + Copy, find: impl Fn(&[u8]) -> Option<usize> + Copy)
    requires source(bytes@, rows@, offsets@, cut, old_starts@, empty),
        inputs(rows@, edits@), header.len() == 12,
        forall|s: &Source<Entry<'a>>| #[trigger] extended.requires((s,)),
        forall|s: &Source<Entry<'a>>| #[trigger] extended.ensures((s,), true) ==> !extended.ensures((s,), false),
        forall|a: [u8; 4]| #[trigger] decode.requires((a,)),
        forall|a: [u8; 4], v: u32| #[trigger] decode.ensures((a,), v) ==> v == stat_words::be(a@, 0),
        forall|s: &[u8]| #[trigger] find.requires((s,)),
        forall|s: &[u8], v: Option<usize>| #[trigger] find.ensures((s,), v) ==> compressed::first(s@, v),
    ensures late is Err || expected(rows@, edits@).len() > u32::MAX ==> final(out)@ == old(out)@,
{
    let (pieces, count, _) = cuts::build(edits, rows.len(), extended).unwrap();
    proof {
        let n = edits.len() as int;
        compile(rows@, edits@, n);
        gap(rows@, cuts::prefix(edits@, n), edited(rows@, edits@, n).0, rows.len());
        assert(represents(rows@, pieces@, expected(rows@, edits@)));
        assert(count == expected(rows@, edits@).len());
    }
    if count > u32::MAX as usize { return; }
    let (image, result) = mixed_rows::check(bytes, rows, offsets, cut, old_starts, empty, &pieces, count,
        requested, out, header, extensions, late, decode, find);
    assert(result is Err ==> out@ == old(out)@);
    proof {
        agree(rows@, pieces@, image@, pieces.len() as int);
        assert(pieces@.take(pieces.len() as int) =~= pieces@);
        assert(image@.take(count as int) =~= image@);
        assert(image@ == expected(rows@, edits@));
    }
}
}
