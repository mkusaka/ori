//! F55: splice piece coverage and projection from logical to physical rows.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/splice/plan.rs"]
mod plan;
use plan::{Piece, Source};
use vstd::prelude::*;

verus! {
proof fn ordered<T>(pieces: Seq<Piece<T>>, count: usize, i: int, j: int)
    requires plan::valid(pieces, count), 0 <= i < j < pieces.len(),
    ensures pieces[i].first < pieces[j].first,
    decreases j - i,
{
    assert(plan::cell(pieces, count, i));
    if i+1 < j { ordered(pieces, count, i+1, j); }
}

fn partition<T>(pieces: &[Piece<T>], count: usize, n: usize, i: usize, j: usize)
    requires plan::valid(pieces@, count), i < j < pieces.len(),
{
    let a = plan::before(pieces[i].first, n);
    let b = plan::before(pieces[j].first, n);
    proof { ordered(pieces@, count, i as int, j as int); }
    assert(b ==> a);
}

fn overlap(next: usize, a: usize, b: usize, n: usize)
    requires next <= a <= n < b,
{
    let after = plan::advance(next, a, b, false).unwrap();
    let smudge = plan::advance(after, n, n + 1, true);
    let edit = plan::advance(after, n, n + 1, false);
    assert(smudge is None && edit == Some(b));
}

fn insert<T: Copy>(start: usize, end: usize, changed: T)
    requires start < end, end - start < usize::MAX,
{
    let mut pieces = Vec::new();
    let mut count = 0;
    plan::push(&mut pieces, &mut count, Source::Changed(changed)).unwrap();
    plan::push(&mut pieces, &mut count, Source::Raw(start..end)).unwrap();
    assert(count == 1 + end - start);
    assert(pieces@[0].first == 0 && pieces@[1].first == 1);
    assert(plan::valid(pieces@, count));
}

spec fn contains<T>(p: Piece<T>, n: usize) -> bool {
    p.first <= n < p.first + plan::width(p.source)
}

fn locate<T: Copy>(pieces: &[Piece<T>], count: usize, n: usize, split: usize, rows: &[T])
    requires plan::valid(pieces@, count), n < count, split <= pieces.len(),
        forall|j: int| 0 <= j < pieces.len() ==> (#[trigger] pieces@[j].first <= n <==> j < split),
        forall|j: int| 0 <= j < pieces.len() ==> match #[trigger] pieces@[j].source {
            Source::Raw(r) => r.end <= rows.len(),
            Source::Changed(_) => true,
        },
{
    assert(plan::cell(pieces@, count, 0));
    let p = plan::select(pieces, split).unwrap();
    let i = split - 1;
    assert(plan::cell(pieces@, count, i as int));
    assert(contains(*p, n));
    assert forall|j: int| 0 <= j < pieces.len() && contains(#[trigger] pieces@[j], n) implies j == i by {
        assert(plan::cell(pieces@, count, j));
        if j < i { assert(pieces@[j+1].first <= n); }
    }
    let row = |k: usize| -> (r: Result<T, ()>)
        requires k < rows.len(),
        ensures r == Ok(rows@[k as int]),
        { Ok(rows[k]) };
    let entry = plan::entry(p, n, row).unwrap();
    proof {
        match &p.source {
            Source::Raw(r) => assert(entry == rows@[r.start + (n - p.first)]),
            Source::Changed(e) => assert(entry == *e && n == p.first),
        }
    }
}
}
