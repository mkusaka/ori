//! F56: original-coordinate edits, untouched spans and output ordinals.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/splice/plan.rs"]
mod plan;
#[path = "../../crates/fori/index/src/splice/cuts.rs"]
mod cuts;
use cuts::Cut;
use plan::Source;
use vstd::prelude::*;

verus! {
// Count physical references, not equal-valued entries supplied by edits.
spec fn copies<T>(pieces: Seq<plan::Piece<T>>, n: usize) -> int
    decreases pieces.len(),
{
    if pieces.len() == 0 { 0 }
    else {
        copies(pieces.drop_last(), n) + match pieces.last().source {
            Source::Raw(r) => if r.start <= n < r.end { 1int } else { 0int },
            Source::Changed(_) => 0int,
        }
    }
}

spec fn untouched<T>(c: Seq<Cut<T>>, i: int, n: usize) -> bool
    decreases i,
{
    i <= 0 || (untouched(c, i-1, n) && !(c[i-1].range.start <= n < c[i-1].range.end))
}

spec fn ordered<T>(c: Seq<Cut<T>>, len: usize) -> bool {
    forall|i: int| 0 <= i < c.len() ==> {
        let cut = #[trigger] c[i];
        &&& cut.range.start <= cut.range.end <= len
        &&& cut.smudge ==> cut.range.end == cut.range.start + 1
        &&& i > 0 ==> c[i-1].range.start <= cut.range.start
    }
}

proof fn add<T>(v: Seq<plan::Piece<T>>, p: plan::Piece<T>, n: usize)
    ensures copies(v.push(p), n) == copies(v, n) + match p.source {
        Source::Raw(r) => if r.start <= n < r.end { 1int } else { 0int },
        Source::Changed(_) => 0int,
    },
{
    assert(v.push(p).drop_last() =~= v);
}

proof fn gap<T>(p: cuts::Prefix<T>, end: usize, n: usize)
    ensures copies(cuts::gap(p, end).0, n) == copies(p.0, n) + if p.2 <= n < end { 1int } else { 0int },
{
    if p.2 < end {
        add(p.0, plan::Piece { first: p.1 as usize, source: Source::Raw(p.2..end) }, n);
    }
}

proof fn coverage<T>(c: Seq<Cut<T>>, len: usize, i: int, n: usize)
    requires ordered(c, len), 0 <= i <= c.len(), n < len,
    ensures ({
        let p = cuts::prefix(c, i);
        &&& copies(p.0, n) == if n < p.2 && untouched(c, i, n) { 1int } else { 0int }
        &&& n >= p.2 ==> untouched(c, i, n)
        &&& i > 0 && n >= c[i-1].range.start ==> copies(p.0, n) == 0
    }),
    decreases i,
{
    if i > 0 {
        coverage(c, len, i-1, n);
        let p = cuts::prefix(c, i-1);
        let cut = c[i-1];
        gap(p, cut.range.start, n);
        let q = cuts::gap(p, cut.range.start);
        if let Some(e) = cut.entry {
            add(q.0, plan::Piece { first: q.1 as usize, source: Source::Changed(e) }, n);
        }
    }
}

fn check<T: Copy>(input: &[Cut<T>], len: usize, n: usize)
    requires ordered(input@, len), len + input.len() <= usize::MAX, n < len,
{
    let plain = |_: &Source<T>| -> (b: bool) ensures !b, { false };
    let (pieces, count, extended) = cuts::build(input, len, plain).unwrap();
    proof {
        let i = input@.len() as int;
        coverage(input@, len, i, n);
        gap(cuts::prefix(input@, i), len, n);
        assert(copies(pieces@, n) == if untouched(input@, i, n) { 1int } else { 0int });
        assert(plan::valid(pieces@, count));
        assert(!extended);
    }
}
}
