//! F121: block records across mixed splice pieces and clipped raw runs.
use super::{block, plan::{self, Piece, Source}, records};
use vstd::arithmetic::div_mod::{lemma_add_mod_noop_right, lemma_small_mod};
use vstd::prelude::*;

verus! {

// A pair covers a whole output block, even while we are still inside it.
// The preceding bytes must end at this block's first output ordinal.
#[verifier::opaque]
pub(super) open spec fn chain(offsets: Seq<u32>, width: usize, data: Seq<u8>, end: int) -> bool
    decreases data.len(),
{
    if end == 0 { data.len() == 0 } else {
        &&& width > 0 && data.len() >= 8
        &&& exists|first: usize| {
            let prior = data.take(data.len() - 8);
            let nr = records::count(width, offsets.len() as usize, first);
            &&& first < offsets.len()
            &&& first % width == 0
            &&& end == first + nr
            &&& records::record(prior, data, #[trigger] offsets[first as int] as usize, nr)
            &&& chain(offsets, width, prior, first as int)
        }
    }
}

pub(super) open spec fn boundary(width: usize, count: int, n: int) -> int {
    if width == 0 || n % (width as int) == 0 { n }
    else {
        let stop = n + width - n % (width as int);
        if stop < count { stop } else { count }
    }
}

pub(super) open spec fn built(offsets: Seq<u32>, width: usize, data: Seq<u8>, n: int) -> bool {
    if width == 0 { data.len() == 0 }
    else { chain(offsets, width, data, boundary(width, offsets.len() as int, n)) }
}

pub(super) proof fn advance(offsets: Seq<u32>, width: usize, start: usize, len: usize,
    before: Seq<u8>, after: Seq<u8>)
    requires built(offsets, width, before, start as int), offsets.len() <= u32::MAX,
        0 < len, start + len <= offsets.len(),
        width > 0 ==> len <= width - start % width,
        if width > 0 && start % width == 0 {
            records::record(before, after, offsets[start as int] as usize,
                records::count(width, offsets.len() as usize, start))
        } else { before == after },
    ensures built(offsets, width, after, start + len),
{
    if width == 0 { return; }
    let n = start + len;
    let count = offsets.len() as int;
    let r = start % width + len;
    let stop = start + width - start % width;
    lemma_add_mod_noop_right(len as int, start as int, width as int);
    if r == width {
        vstd::arithmetic::div_mod::lemma_mod_self_0(width as int);
        assert(n % (width as int) == 0 && n == stop);
    } else {
        lemma_small_mod(r as nat, width as nat);
        assert(n % (width as int) == r);
    }
    let end = boundary(width, count, n);
    assert(end == if stop < count { stop } else { count });
    if start % width == 0 {
        let nr = records::count(width, offsets.len() as usize, start);
        assert(end == start + nr);
        assert(after.take(after.len() - 8) == before);
        assert(chain(offsets, width, before, start as int));
        reveal_with_fuel(chain, 2);
        assert(chain(offsets, width, after, end));
    } else {
        assert(end == boundary(width, count, start as int));
    }
}

// caps bounds a raw run at an old restart. Any positive clipping is
// allowed, so the proof does not assume old and new blocks coincide.
fn piece(data: &mut Vec<u8>, offsets: &[u32], caps: &[usize], width: usize, first: usize, end: usize)
    requires first < end <= offsets.len() <= u32::MAX, caps.len() == offsets.len(),
        forall|i: int| 0 <= i < caps.len() ==> #[trigger] caps@[i] > 0,
        built(offsets@, width, old(data)@, first as int),
    ensures built(offsets@, width, final(data)@, end as int),
{
    let mut at = first;
    while at < end
        invariant first <= at <= end <= offsets.len() <= u32::MAX,
            caps.len() == offsets.len(),
            forall|i: int| 0 <= i < caps.len() ==> #[trigger] caps@[i] > 0,
            built(offsets@, width, data@, at as int),
        decreases end - at,
    {
        let ghost prior = data@;
        let available = (end - at).min(caps[at]);
        let offset = offsets[at] as usize;
        let (len, restart) = records::run(data, width, offsets.len(), at, available, offset).unwrap();
        assert(restart == (width > 0 && at % width == 0));
        proof { advance(offsets@, width, at, len, prior, data@); }
        at += len;
    }
}

pub(super) open spec fn inputs(pieces: Seq<Piece<bool>>, count: usize, offsets: Seq<u32>, caps: Seq<usize>) -> bool {
    &&& plan::valid(pieces, count)
    &&& offsets.len() == count <= u32::MAX
    &&& caps.len() == count
    &&& forall|i: int| 0 <= i < caps.len() ==> #[trigger] caps[i] > 0
}

pub(super) open spec fn complete(offsets: Seq<u32>, requested: usize, data: Seq<u8>) -> bool {
    if offsets.len() <= 1 || requested <= 1 { data.len() == 0 }
    else {
        let blocks = if requested < offsets.len() { requested as int } else { offsets.len() as int };
        let width = (offsets.len() - 1) / blocks + 1;
        chain(offsets, width as usize, data, offsets.len() as int)
    }
}

proof fn bound(pieces: Seq<Piece<bool>>, count: usize, i: int)
    requires plan::valid(pieces, count), 0 <= i < pieces.len(),
    ensures pieces[i].first + plan::width(pieces[i].source) <= count,
    decreases pieces.len() - i,
{
    assert(plan::cell(pieces, count, i));
    if i+1 < pieces.len() {
        bound(pieces, count, i+1);
        assert(plan::cell(pieces, count, i+1));
    }
}

pub(super) fn build(pieces: &[Piece<bool>], count: usize, offsets: &[u32], caps: &[usize], requested: usize)
    -> (result: Vec<u8>)
    requires inputs(pieces@, count, offsets@, caps@),
    ensures complete(offsets@, requested, result@),
        result@.len() == 0 <==> count <= 1 || requested <= 1,
{
    let mut data = Vec::new();
    let width = block::width(count, requested);
    let mut i = 0;
    let mut at = 0;
    proof {
        reveal_with_fuel(chain, 2);
        if width > 0 { lemma_small_mod(0, width as nat); }
        if pieces.len() > 0 { assert(plan::cell(pieces@, count, 0)); }
    }
    while i < pieces.len()
        invariant inputs(pieces@, count, offsets@, caps@),
            i <= pieces.len(),
            at == if i < pieces.len() { pieces@[i as int].first } else { count },
            built(offsets@, width, data@, at as int),
        decreases pieces.len() - i,
    {
        let p = &pieces[i];
        assert(plan::cell(pieces@, count, i as int));
        let len = match &p.source {
            Source::Changed(_) => 1,
            Source::Raw(r) => r.end - r.start,
        };
        let end = p.first + len;
        proof { bound(pieces@, count, i as int); }
        piece(&mut data, offsets, caps, width, p.first, end);
        at = end;
        i += 1;
    }
    if width > 0 {
        assert(boundary(width, count as int, count as int) == count);
        proof { reveal_with_fuel(chain, 2); }
        assert(data.len() >= 8);
    }
    data
}
}
