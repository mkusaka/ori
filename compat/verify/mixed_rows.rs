//! F131: project a v4 splice plan and replay one history across all pieces.
use super::{appended_rows::{Failure, finish, seal}, block, compressed, expanded_rows::{Entry, clean}, plan::{self, Piece, Source},
    raw_range, raw_selection::source, restart_rows::{history, one}, stat_words, visit};
use vstd::prelude::*;

verus! {

pub(super) open spec fn readable(e: Entry) -> bool {
    &&& e.stage <= 3
    &&& forall|j: int| 0 <= j < e.path.len() ==> #[trigger] e.path@[j] != 0
}

pub(super) open spec fn allowed(rows: Seq<Entry>, s: Source<Entry>) -> bool {
    match s {
        Source::Raw(r) => r.start < r.end <= rows.len(),
        Source::Changed(e) => readable(e),
    }
}

pub(super) open spec fn valid(rows: Seq<Entry>, pieces: Seq<Piece<Entry>>, count: usize) -> bool {
    &&& plan::valid(pieces, count)
    &&& count <= u32::MAX
    &&& forall|i: int| 0 <= i < rows.len() ==> #[trigger] readable(rows[i])
    &&& forall|j: int| 0 <= j < pieces.len() ==> #[trigger] allowed(rows, pieces[j].source)
}

spec fn next(pieces: Seq<Piece<Entry>>, count: usize, n: int) -> int {
    if n == pieces.len() { count as int } else { pieces[n].first as int }
}

pub(super) open spec fn placed(rows: Seq<Entry>, image: Seq<Entry>, p: Piece<Entry>) -> bool {
    &&& p.first + plan::width(p.source) <= image.len()
    &&& match p.source {
        Source::Raw(r) => image.subrange(p.first as int, p.first + (r.end - r.start)) ==
            rows.subrange(r.start as int, r.end as int),
        Source::Changed(e) => image[p.first as int] == e,
    }
}

pub(super) open spec fn projected(rows: Seq<Entry>, pieces: Seq<Piece<Entry>>, image: Seq<Entry>, n: int) -> bool {
    &&& forall|j: int| 0 <= j < n ==> #[trigger] placed(rows, image, pieces[j])
    &&& forall|i: int| 0 <= i < image.len() ==> #[trigger] readable(image[i])
}

spec fn added(rows: Seq<Entry>, before: Seq<Entry>, image: Seq<Entry>, s: Source<Entry>) -> bool {
    match s {
        Source::Raw(r) => image == before + rows.subrange(r.start as int, r.end as int),
        Source::Changed(e) => image == before.push(e),
    }
}

proof fn grow(rows: Seq<Entry>, pieces: Seq<Piece<Entry>>, count: usize, n: int,
    before: Seq<Entry>, image: Seq<Entry>)
    requires valid(rows, pieces, count), 0 <= n < pieces.len(), before.len() == pieces[n].first,
        projected(rows, pieces, before, n), added(rows, before, image, pieces[n].source),
    ensures image.len() == next(pieces, count, n+1), projected(rows, pieces, image, n+1),
{
    let p = pieces[n];
    assert(plan::cell(pieces, count, n));
    assert(allowed(rows, p.source));
    if let Source::Raw(r) = p.source {
        assert(image.skip(p.first as int) =~= rows.subrange(r.start as int, r.end as int));
    }
    assert(placed(rows, image, p));
    assert forall|j: int| 0 <= j < n implies #[trigger] placed(rows, image, pieces[j]) by {
        let q = pieces[j];
        assert(placed(rows, before, q));
        assert(allowed(rows, q.source));
        if let Source::Raw(r) = q.source {
            let end = q.first + (r.end - r.start);
            assert(image.subrange(q.first as int, end) =~= before.subrange(q.first as int, end));
        }
    }
    assert forall|i: int| 0 <= i < image.len() implies #[trigger] readable(image[i]) by {
        if i < before.len() { assert(readable(before[i])); }
        else if let Source::Raw(r) = p.source {
            let j = r.start + (i - before.len());
            assert(image[i] == rows[j]);
            assert(readable(rows[j]));
        }
    }
}

proof fn trace<'a, F: FnMut(Vec<Entry<'a>>, usize, &Source<Entry<'a>>) -> Result<Vec<Entry<'a>>, ()>>(
    rows: Seq<Entry<'a>>, pieces: Seq<Piece<Entry<'a>>>, count: usize, n: int,
    initial: Vec<Entry<'a>>, emit: F, image: Vec<Entry<'a>>)
    requires valid(rows, pieces, count), initial.len() == 0, 0 <= n <= pieces.len(),
        visit::done(pieces, n, initial, emit, image),
        forall|v: Vec<Entry<'a>>, first: usize, s: &Source<Entry<'a>>, w: Vec<Entry<'a>>|
            #[trigger] emit.ensures((v, first, s), Ok(w)) ==> added(rows, v@, w@, *s),
    ensures image.len() == next(pieces, count, n), projected(rows, pieces, image@, n),
    decreases n,
{
    if n == 0 {
        if pieces.len() > 0 { assert(plan::cell(pieces, count, 0)); }
        return;
    }
    let p = pieces[n-1];
    let prior = choose|v: Vec<Entry<'a>>| visit::done(pieces, n-1, initial, emit, v) &&
        #[trigger] emit.ensures((v, p.first, &p.source), Ok(image));
    trace(rows, pieces, count, n-1, initial, emit, prior);
    grow(rows, pieces, count, n-1, prior@, image@);
}

fn project<'a>(rows: &[Entry<'a>], pieces: &[Piece<Entry<'a>>], count: usize) -> (image: Vec<Entry<'a>>)
    requires valid(rows@, pieces@, count),
    ensures image.len() == count, projected(rows@, pieces@, image@, pieces.len() as int), clean(image@),
        forall|i: int| 0 <= i < image.len() ==> #[trigger] image@[i].stage <= 3,
{
    let emit = |v: Vec<Entry<'a>>, first: usize, s: &Source<Entry<'a>>| -> (r: Result<Vec<Entry<'a>>, ()>)
        requires allowed(rows@, *s),
        ensures r is Ok, r is Ok ==> added(rows@, v@, r->Ok_0@, *s),
    {
        let mut w = v;
        match s {
            Source::Raw(range) => {
                let part = &rows[range.start..range.end];
                w.extend_from_slice(part);
                assert(part@ =~= rows@.subrange(range.start as int, range.end as int));
                assert(w@ =~= v@ + part@);
            },
            Source::Changed(e) => w.push(*e),
        }
        Ok(w)
    };
    proof {
        assert forall|v: Vec<Entry<'a>>, i: int| 0 <= i < pieces.len() implies
            #[trigger] emit.requires((v, pieces@[i].first, &pieces@[i].source)) by {
            assert(allowed(rows@, pieces@[i].source));
        }
    }
    let initial = Vec::new();
    let result = visit::visit(pieces, initial, emit);
    proof {
        if result is Err {
            let i = choose|i: int| 0 <= i < pieces.len() && #[trigger] visit::stopped(pieces@, i, initial, emit, ());
            let p = pieces@[i];
            let prior = choose|v: Vec<Entry<'a>>| visit::done(pieces@, i, initial, emit, v) &&
                #[trigger] emit.ensures((v, p.first, &p.source), Err(()));
            assert(false);
        }
    }
    let image = result.unwrap();
    proof {
        trace(rows@, pieces@, count, pieces.len() as int, initial, emit, image);
        assert forall|i: int| 0 <= i < image.len() implies #[trigger] image@[i].stage <= 3 by {
            assert(readable(image@[i]));
        }
        assert forall|i: int, j: int| 0 <= i < image.len() && 0 <= j < image@[i].path.len() implies
            #[trigger] image@[i].path@[j] != 0 by { assert(readable(image@[i])); }
    }
    image
}

// The visitor's output agrees with a random lookup anywhere in the same piece.
fn agree<'a>(rows: &[Entry<'a>], pieces: &[Piece<Entry<'a>>], count: usize, j: usize, q: usize)
    requires valid(rows@, pieces@, count), j < pieces.len(),
        pieces@[j as int].first <= q < pieces@[j as int].first + plan::width(pieces@[j as int].source),
{
    let image = project(rows, pieces, count);
    let piece = &pieces[j];
    assert(placed(rows@, image@, *piece));
    assert(allowed(rows@, piece.source));
    let row = |i: usize| -> (r: Result<Entry<'a>, ()>)
        requires i < rows.len(),
        ensures r == Ok(rows@[i as int]),
    { Ok(rows[i]) };
    let result = plan::entry(piece, q, row);
    proof {
        if let Source::Raw(r) = &piece.source {
            let i = choose|i: usize| r.start <= i < r.end && i - r.start == q - piece.first &&
                #[trigger] row.ensures((i,), result);
            let part = rows@.subrange(r.start as int, r.end as int);
            assert(part[q - piece.first] == rows@[i as int]);
            assert(part[q - piece.first] == image@[q as int]);
        }
        assert(result == Ok(image@[q as int]));
    }
}

// A bytewise witness for slice equality at the start of each raw piece.
fn same(a: &[u8], b: &[u8]) -> (yes: bool)
    ensures yes == (a@ == b@),
{
    if a.len() != b.len() { return false; }
    let mut i = 0;
    while i < a.len()
        invariant i <= a.len() == b.len(), forall|j: int| 0 <= j < i ==> #[trigger] a@[j] == b@[j],
        decreases a.len() - i,
    {
        if a[i] != b[i] { return false; }
        i += 1;
    }
    assert(a@ =~= b@);
    true
}

fn emit<'a>(bytes: &[u8], rows: &[Entry<'a>], offsets: &[u32], cut: usize, old_starts: &[usize],
    empty: &'a [u8], pieces: &[Piece<Entry<'a>>], count: usize, width: usize, image: &[Entry<'a>],
    origin: usize, out: &mut Vec<u8>) -> (r: Option<(Vec<u32>, Vec<u8>)>)
    requires source(bytes@, rows@, offsets@, cut, old_starts@, empty),
        valid(rows@, pieces@, count), old(out).len() == origin + 12, image.len() == count,
        projected(rows@, pieces@, image@, pieces.len() as int),
    ensures old(out).len() <= final(out).len(), final(out)@.take(old(out).len() as int) == old(out)@,
        r is None ==> final(out).len() - origin + cut > u32::MAX,
        r is Some ==> r->Some_0.0.len() == count &&
            history(image@, empty, width, origin, final(out)@, final(out).len() as int, r->Some_0.0@, r->Some_0.1@),
{
    assert(out@.take(old(out).len() as int) =~= old(out)@);
    let mut marks = Vec::new();
    let mut pairs = Vec::new();
    let mut i = 0usize;
    proof {
        reveal(history);
        if pieces.len() > 0 { assert(plan::cell(pieces@, count, 0)); }
    }
    while i < pieces.len()
        invariant i <= pieces.len(), valid(rows@, pieces@, count), image.len() == count,
            projected(rows@, pieces@, image@, pieces.len() as int),
            source(bytes@, rows@, offsets@, cut, old_starts@, empty),
            marks.len() == next(pieces@, count, i as int), out.len() >= old(out).len() == origin + 12,
            out@.take(old(out).len() as int) == old(out)@,
            history(image@, empty, width, origin, out@, out.len() as int, marks@, pairs@),
        decreases pieces.len() - i,
    {
        let p = &pieces[i];
        proof {
            assert(plan::cell(pieces@, count, i as int));
            assert(placed(rows@, image@, *p));
            assert(allowed(rows@, p.source));
        }
        match &p.source {
            Source::Raw(r) => {
                let prior = if r.start == 0 { empty } else { rows[r.start-1].path };
                let prev = if p.first == 0 { empty } else { image[p.first-1].path };
                let equal = same(prior, prev);
                if !raw_range::write(bytes, rows, offsets, cut, old_starts, empty, r.start, r.end,
                    image, width, equal, origin, out, &mut marks, &mut pairs) {
                    assert(out@.take(old(out).len() as int) =~= old(out)@);
                    return None;
                }
            },
            Source::Changed(e) => {
                assert(image@[p.first as int] == *e);
                if !one(image, origin, width, empty, out, &mut marks, &mut pairs) {
                    return None;
                }
            },
        }
        assert(out@.take(old(out).len() as int) =~= old(out)@);
        i += 1;
    }
    Some((marks, pairs))
}

pub(super) fn check<'a>(bytes: &[u8], rows: &[Entry<'a>], offsets: &[u32], cut: usize, old_starts: &[usize],
    empty: &'a [u8], pieces: &[Piece<Entry<'a>>], count: usize, requested: usize,
    out: &mut Vec<u8>, header: &[u8], extensions: &[u8], late: Result<(), usize>,
    decode: impl Fn([u8; 4]) -> u32 + Copy, find: impl Fn(&[u8]) -> Option<usize> + Copy)
    -> (result: (Vec<Entry<'a>>, Result<Vec<u32>, Failure>))
    requires source(bytes@, rows@, offsets@, cut, old_starts@, empty),
        valid(rows@, pieces@, count), header.len() == 12,
        forall|a: [u8; 4]| #[trigger] decode.requires((a,)),
        forall|a: [u8; 4], v: u32| #[trigger] decode.ensures((a,), v) ==> v == stat_words::be(a@, 0),
        forall|s: &[u8]| #[trigger] find.requires((s,)),
        forall|s: &[u8], v: Option<usize>| #[trigger] find.ensures((s,), v) ==> compressed::first(s@, v),
    ensures result.0.len() == count, projected(rows@, pieces@, result.0@, pieces.len() as int),
        result.1 is Err ==> final(out)@ == old(out)@,
        result.1 is Ok ==> result.1->Ok_0.len() == count && late is Ok &&
            final(out)@.take(old(out).len()+12) == old(out)@ + header@ &&
            final(out)@.skip(final(out).len()-extensions.len()) == extensions@,
        result.1 is Err && result.1->Err_0 is Late ==> late == Err(result.1->Err_0->Late_0),
{
    let image = project(rows, pieces, count);
    let width = block::width(count, requested);
    let origin = out.len();
    out.extend_from_slice(header);
    assert(out@ =~= old(out)@ + header@);
    let Some((marks, pairs)) = emit(bytes, rows, offsets, cut, old_starts, empty, pieces, count, width,
        &image, origin, out) else {
        assert(out@.take(origin as int) =~= old(out)@);
        return (image, finish(out, origin, Vec::new(), Err(Failure::Offset)));
    };
    let ghost body = out@;
    assert(body.take(origin+12) == old(out)@ + header@);
    let status = seal(out, origin, &image, empty, width, requested, &marks, &pairs, extensions, late, decode, find);
    assert(out@.take(origin+12) =~= body.take(origin+12));
    assert(out@.take(origin as int) =~= old(out)@);
    (image, finish(out, origin, marks, status))
}
}
